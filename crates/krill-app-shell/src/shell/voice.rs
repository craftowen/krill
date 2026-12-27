//! 데스크톱 Shell 음성 받아쓰기 제어기(세션 채팅·봇 채팅·그룹 채팅 컴포저 공통).
//!
//! - Pipito가 실행 중(`VoiceConnectionStatus::Ready`)일 때만 컴포저에 마이크 버튼(`composer-voice-mic`)을
//!   표시하고 단축키를 활성화하며, 녹음·변환·완료 상태는 화면 하단 중앙 Pipito 스타일
//!   플로팅 필(`render_voice_floating_pill`)로 표시한다.
//! - 오디오 장치 열기(`AudioRecorder::start_with_level`)·종료 드레인(`stop`/`cancel`)·변환(`transcribe_wav`)을
//!   모두 백그라운드 스레드에서 실행해 메인 UI 스레드 블로킹을 0ms로 유지한다.
//! - 설정된 단축키(기본 `Alt+Shift+Space`)와 녹음 중 `Escape` 취소를 지원하며,
//!   마지막 받아쓰기 원문을 기억해 전송 전 수정 시 `VoiceRequest::Feedback`을 자동 전송한다.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable as _, FontWeight, KeyDownEvent, MouseButton,
    SharedString, Task, Window, deferred, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::input::TextareaState;
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _};
use krill_app_core::i18n::catalog::settings as stext;
use krill_app_core::platform::audio::{AudioLevelHandle, AudioPcmTap, AudioRecorder, StoppedAudio};
use krill_app_core::ui;
use krill_app_core::voice::{self, VoiceCall, VoiceStreamClient};
use krill_proto::voice::{
    DEFAULT_DESKTOP_SHORTCUT, VoiceConnectionStatus, VoiceTargetKind, VoiceTranscribeResult,
};

use super::bot_group_chat::GroupRoomKey;
use super::chat::ChatKey;
use super::{PaneId, Shell};

const VOICE_STATUS_TTL: Duration = Duration::from_secs(5);
const VOICE_TICK_INTERVAL: Duration = Duration::from_millis(60);
const VOICE_STREAM_FEED_INTERVAL: Duration = Duration::from_millis(180);
const VOICE_MAX_DURATION: Duration = Duration::from_secs(60);
const VOICE_FLASH_DONE: Duration = Duration::from_millis(900);
const VOICE_FLASH_CANCEL: Duration = Duration::from_millis(650);
const VOICE_FLASH_FAIL: Duration = Duration::from_millis(1600);
const BAR_SHAPES: [f32; 5] = [0.5, 0.85, 1.0, 0.75, 0.45];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum VoiceComposerTarget {
    Chat(ChatKey),
    Group(GroupRoomKey),
}

impl VoiceComposerTarget {
    fn rpc_target(&self) -> (VoiceTargetKind, String) {
        match self {
            Self::Chat(key) => (VoiceTargetKind::Session, key.1.0.to_string()),
            Self::Group(key) => (VoiceTargetKind::GroupChat, key.group_id.clone()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoiceFinishKind {
    Done,
    Cancel,
    Fail,
}

pub(super) enum VoicePhase {
    Idle,
    /// 백그라운드 스레드에서 마이크 입력을 여는 중(UI에는 0ms에 녹음 플로팅 필 표시).
    Starting {
        session_id: u64,
        target: VoiceComposerTarget,
        started_at: Instant,
        level: AudioLevelHandle,
        aborted: Arc<AtomicBool>,
    },
    Recording {
        session_id: u64,
        target: VoiceComposerTarget,
        started_at: Instant,
        recorder: AudioRecorder,
        level: AudioLevelHandle,
    },
    Transcribing {
        session_id: u64,
        target: VoiceComposerTarget,
    },
    Finished {
        kind: VoiceFinishKind,
        label: SharedString,
    },
}

enum StreamCmd {
    AttachTap(AudioPcmTap),
    Finish {
        stopped: StoppedAudio,
        reply: mpsc::Sender<Result<VoiceTranscribeResult, String>>,
    },
    Cancel,
}

pub(super) struct VoiceStreamHandle {
    tx: mpsc::Sender<StreamCmd>,
}

impl VoiceStreamHandle {
    fn spawn(kind: VoiceTargetKind, tid: String, fallback_call: VoiceCall) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<StreamCmd>();
        let spawned = thread::Builder::new()
            .name("krill-voice-stream".to_owned())
            .stack_size(256 * 1024)
            .spawn(move || {
                run_voice_stream_worker(kind, &tid, &fallback_call, &rx);
            });
        spawned.ok().map(|_| Self { tx })
    }

    fn attach_tap(&self, tap: AudioPcmTap) {
        self.tx.send(StreamCmd::AttachTap(tap)).ok();
    }

    fn finish(self, stopped: StoppedAudio) -> Result<VoiceTranscribeResult, String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(StreamCmd::Finish {
                stopped,
                reply: reply_tx,
            })
            .map_err(|_| {
                krill_app_core::i18n::catalog::settings::VOICE_STREAM_STOPPED
                    .get()
                    .to_owned()
            })?;
        reply_rx
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| {
                krill_app_core::i18n::catalog::settings::VOICE_TRANSCRIBE_TIMEOUT
                    .get()
                    .to_owned()
            })?
    }

    fn cancel(self) {
        self.tx.send(StreamCmd::Cancel).ok();
    }
}

fn run_voice_stream_worker(
    kind: VoiceTargetKind,
    tid: &str,
    fallback_call: &VoiceCall,
    rx: &mpsc::Receiver<StreamCmd>,
) {
    let mut client = if let Ok(c) =
        VoiceStreamClient::start(None, Some(kind), Some(tid.to_owned()), None, 16_000)
    {
        Some(c)
    } else {
        // 구버전 Pipito(<= v0.4.13) 또는 구버전 krilld: 릴레이 워밍업 후 배치 폴백 경로 사용.
        voice::send_warm(fallback_call, Some(kind), Some(tid.to_owned())).ok();
        None
    };
    let mut tap: Option<AudioPcmTap> = None;
    let mut sent_bytes: usize = 0;

    loop {
        let cmd = if client.is_some() && tap.is_some() {
            match rx.recv_timeout(VOICE_STREAM_FEED_INTERVAL) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let (Some(c), Some(t)) = (client.as_mut(), tap.as_ref()) {
                        let chunk = t.read_s16le_since(&mut sent_bytes);
                        if !chunk.is_empty()
                            && c.feed(&chunk).is_err()
                            && let Some(failed) = client.take()
                        {
                            failed.cancel();
                        }
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        } else {
            rx.recv().ok()
        };

        match cmd {
            Some(StreamCmd::AttachTap(t)) => {
                tap = Some(t);
            }
            Some(StreamCmd::Finish { stopped, reply }) => {
                let res = if let Some(c) = client.take() {
                    let tail = stopped.tail_s16le(sent_bytes);
                    match c.finish(&tail) {
                        Ok(out) => Ok(out),
                        Err(_) => voice::transcribe_wav(
                            fallback_call,
                            &stopped.into_wav(),
                            Some(kind),
                            Some(tid.to_owned()),
                            None,
                        )
                        .map_err(|e| e.to_string()),
                    }
                } else {
                    voice::transcribe_wav(
                        fallback_call,
                        &stopped.into_wav(),
                        Some(kind),
                        Some(tid.to_owned()),
                        None,
                    )
                    .map_err(|e| e.to_string())
                };
                reply.send(res).ok();
                return;
            }
            Some(StreamCmd::Cancel) | None => {
                if let Some(c) = client.take() {
                    c.cancel();
                }
                return;
            }
        }
    }
}

pub(super) struct ShellVoiceState {
    pub(super) phase: VoicePhase,
    pub(super) next_session_id: u64,
    pub(super) smoothed_level: f32,
    pub(super) wave_tick: u32,
    pub(super) mic_mouse_down_at: Option<Instant>,
    pub(super) pipito_ready: bool,
    pub(super) status_checked_at: Option<Instant>,
    pub(super) status_loading: bool,
    pub(super) status_gen: u64,
    pub(super) shortcut: String,
    pub(super) shortcut_loaded: bool,
    pub(super) error: Option<SharedString>,
    pub(super) last_dictated: HashMap<VoiceComposerTarget, String>,
    pub(super) call: Option<VoiceCall>,
    pub(super) stream: Option<VoiceStreamHandle>,
    pub(super) ticker: Option<Task<()>>,
    pub(super) open_task: Option<Task<()>>,
    pub(super) task: Option<Task<()>>,
    pub(super) flash_task: Option<Task<()>>,
}

impl Default for ShellVoiceState {
    fn default() -> Self {
        Self {
            phase: VoicePhase::Idle,
            next_session_id: 0,
            smoothed_level: 0.0,
            wave_tick: 0,
            mic_mouse_down_at: None,
            pipito_ready: false,
            status_checked_at: None,
            status_loading: false,
            status_gen: 0,
            shortcut: DEFAULT_DESKTOP_SHORTCUT.to_owned(),
            shortcut_loaded: false,
            error: None,
            last_dictated: HashMap::new(),
            call: None,
            stream: None,
            ticker: None,
            open_task: None,
            task: None,
            flash_task: None,
        }
    }
}

impl ShellVoiceState {
    pub(super) fn is_pipito_ready(&self) -> bool {
        self.pipito_ready
    }

    pub(super) fn is_active_dictation(&self) -> bool {
        matches!(
            self.phase,
            VoicePhase::Starting { .. }
                | VoicePhase::Recording { .. }
                | VoicePhase::Transcribing { .. }
        )
    }

    pub(super) fn mark_pipito_unavailable(&mut self) -> bool {
        self.status_checked_at = Some(Instant::now());
        let was_ready = self.pipito_ready;
        self.pipito_ready = false;
        was_ready
    }

    fn cancel_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.cancel();
        }
    }

    /// Detaches any in-flight `open_task` so an already-constructed `AudioRecorder` inside the
    /// future runs its background cancel path instead of dropping synchronously on the UI thread.
    pub(super) fn detach_open_task(&mut self) {
        if let Some(task) = self.open_task.take() {
            task.detach();
        }
    }
    fn caller(&self) -> VoiceCall {
        self.call
            .clone()
            .unwrap_or_else(|| voice::daemon_voice_call(None))
    }

    pub(super) fn is_recording_for(&self, target: &VoiceComposerTarget) -> bool {
        matches!(
            &self.phase,
            VoicePhase::Starting { target: t, .. } | VoicePhase::Recording { target: t, .. }
                if t == target
        )
    }

    pub(super) fn is_transcribing_for(&self, target: &VoiceComposerTarget) -> bool {
        matches!(&self.phase, VoicePhase::Transcribing { target: t, .. } if t == target)
    }

    pub(super) fn is_busy_elsewhere(&self, target: &VoiceComposerTarget) -> bool {
        match &self.phase {
            VoicePhase::Idle | VoicePhase::Finished { .. } => false,
            VoicePhase::Starting { target: t, .. }
            | VoicePhase::Recording { target: t, .. }
            | VoicePhase::Transcribing { target: t, .. } => t != target,
        }
    }

    pub(super) fn rebind_target(
        &mut self,
        old_target: &VoiceComposerTarget,
        new_target: &VoiceComposerTarget,
    ) {
        if let Some(dictated) = self.last_dictated.remove(old_target) {
            self.last_dictated
                .entry(new_target.clone())
                .or_insert(dictated);
        }
        match &mut self.phase {
            VoicePhase::Starting { target, .. }
            | VoicePhase::Recording { target, .. }
            | VoicePhase::Transcribing { target, .. }
                if target == old_target =>
            {
                *target = new_target.clone();
            }
            _ => {}
        }
    }

    fn mark_mic_mouse_down(&mut self) {
        self.mic_mouse_down_at = Some(Instant::now());
    }

    fn take_mic_mouse_down_consumed(&mut self) -> bool {
        self.mic_mouse_down_at
            .take()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    }

    pub(super) fn step_level_smoothing(&mut self, raw: f32) {
        let clamped = if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // Pipito overlay.html: 즉시 상승하고 부드럽게 감쇠해 음절을 깜빡임 없이 따라간다.
        self.smoothed_level = if clamped > self.smoothed_level {
            clamped
        } else {
            self.smoothed_level * 0.7 + clamped * 0.3
        };
    }
}

impl Shell {
    /// 테스트에서 모의 `VoiceCall`이 주입되지 않은 경우 불필요한 백그라운드 호출을 생략하는 경량 래퍼.
    pub(super) fn maybe_ensure_voice_status_synced(&mut self, cx: &mut Context<Self>) {
        if cfg!(not(test)) || self.voice.call.is_some() {
            self.ensure_voice_status_synced(cx);
        }
    }

    /// 데몬에서 Pipito 실행 상태(`VoiceConnectionStatus::Ready`)와 최신 `desktop_shortcut`을
    /// 비동기로 동기화한다(`VOICE_STATUS_TTL` 디바운스, UI 스레드 비차단).
    pub(super) fn ensure_voice_status_synced(&mut self, cx: &mut Context<Self>) {
        self.sync_voice_status(false, false, cx);
    }

    /// TTL을 무시하고 즉시 Pipito 상태와 미로드 단축키를 비동기 재조회한다(진행 중 요청이 있으면 취소·대체).
    pub(super) fn refresh_voice_status_now(&mut self, cx: &mut Context<Self>) {
        self.sync_voice_status(true, true, cx);
    }

    /// TTL을 무시하되 이미 진행 중인 조회가 없을 때만 비동기 재조회한다(창 활성화 복귀용).
    pub(super) fn refresh_voice_status_if_idle(&mut self, cx: &mut Context<Self>) {
        self.sync_voice_status(true, false, cx);
    }

    fn sync_voice_status(&mut self, force: bool, preempt_in_flight: bool, cx: &mut Context<Self>) {
        let status_due = force
            || self
                .voice
                .status_checked_at
                .is_none_or(|at| at.elapsed() >= VOICE_STATUS_TTL);
        if !status_due {
            return;
        }
        if self.voice.status_loading && !preempt_in_flight {
            return;
        }
        let need_shortcut = !self.voice.shortcut_loaded;
        self.voice.status_loading = true;
        self.voice.status_gen = self.voice.status_gen.wrapping_add(1);
        let generation = self.voice.status_gen;
        let call = self.voice.caller();
        cx.spawn(async move |this, cx| {
            let (status_res, cfg_res) = cx
                .background_executor()
                .spawn(async move {
                    let status_res = voice::fetch_status(&call);
                    let cfg_res = if need_shortcut {
                        Some(voice::fetch_config(&call))
                    } else {
                        None
                    };
                    (status_res, cfg_res)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.voice.status_gen != generation {
                    return;
                }
                this.voice.status_loading = false;
                this.voice.status_checked_at = Some(Instant::now());
                let mut changed = false;
                let next_ready = matches!(
                    status_res,
                    Ok(info) if info.status == VoiceConnectionStatus::Ready
                );
                if this.voice.pipito_ready != next_ready {
                    this.voice.pipito_ready = next_ready;
                    changed = true;
                }
                if let Some(Ok(cfg)) = cfg_res {
                    this.voice.shortcut_loaded = true;
                    if !cfg.desktop_shortcut.trim().is_empty()
                        && this.voice.shortcut != cfg.desktop_shortcut
                    {
                        this.voice.shortcut = cfg.desktop_shortcut;
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 창 키 입력이 설정된 음성 받아쓰기 단축키와 일치하면 포커스된 컴포저에서 녹음을 토글한다.
    /// Pipito가 준비(`Ready`)되지 않았으면 키 입력을 가로채지 않고 `false`를 반환한다.
    pub(super) fn handle_voice_shortcut(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.maybe_ensure_voice_status_synced(cx);
        if !voice::matches_shortcut(&ev.keystroke, &self.voice.shortcut) {
            return false;
        }
        // 이미 녹음(또는 마이크 열기) 중이면 반복 키(is_held)만 삼키고 새 입력으로 중지·변환한다.
        if let VoicePhase::Starting { target, .. } | VoicePhase::Recording { target, .. } =
            &self.voice.phase
        {
            if ev.is_held {
                return true;
            }
            let target = target.clone();
            self.stop_voice_dictation(&target, false, window, cx);
            return true;
        }
        if matches!(self.voice.phase, VoicePhase::Transcribing { .. }) {
            return true;
        }
        // Pipito가 실행 중이 아니면 단축키를 소비하지도, 녹음을 시작하지도, 토스트를 띄우지도 않는다.
        if !self.voice.is_pipito_ready() {
            return false;
        }
        // 키 반복(is_held)을 무시해 단축키를 누르고 있어도 녹음이 끊기지 않게 한다.
        if ev.is_held {
            return true;
        }
        if let Some(target) = self.focused_voice_target(window, cx) {
            self.start_voice_dictation(target, window, cx);
            return true;
        }
        false
    }

    /// 녹음(또는 마이크 열기) 중일 때 Escape 키로 즉시 취소한다.
    pub(super) fn cancel_active_voice_dictation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = match &self.voice.phase {
            VoicePhase::Starting { target, .. } | VoicePhase::Recording { target, .. } => {
                target.clone()
            }
            _ => return false,
        };
        self.stop_voice_dictation(&target, true, window, cx);
        true
    }

    pub(super) fn focused_voice_target(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<VoiceComposerTarget> {
        // 1. 포커스된 그룹 채팅 컴포저 우선
        for (key, room) in &self.bot_ui.group_chat.rooms {
            if let Some((input, _)) = &room.composer
                && input.read(cx).focus_handle(cx).is_focused(window)
            {
                return Some(VoiceComposerTarget::Group(key.clone()));
            }
        }
        // 2. 포커스된 세션/봇 채팅 컴포저
        for (key, (input, _)) in &self.chat.inputs {
            if input.read(cx).focus_handle(cx).is_focused(window) {
                return Some(VoiceComposerTarget::Chat(key.clone()));
            }
        }
        // 3. 활성 칸이 채팅 모드(또는 그룹 채팅)면 그 칸을 기본 대상으로 삼는다.
        if let Some(pane) = self.layout.focused() {
            if self.is_pane_chat_view(pane, cx)
                && let Some(key) = self.chat_key(pane)
                && self.chat.inputs.contains_key(&key)
            {
                return Some(VoiceComposerTarget::Chat(key));
            }
            if self.focused_bot_group().is_some()
                && let Some(target) = self.layout.group_pane(pane)
            {
                let key = GroupRoomKey {
                    host: self.layout.host(pane).clone(),
                    group_id: target.group_id.clone(),
                    thread_id: target.thread_id.clone(),
                };
                if self
                    .bot_ui
                    .group_chat
                    .rooms
                    .get(&key)
                    .is_some_and(|r| r.composer.is_some())
                {
                    return Some(VoiceComposerTarget::Group(key));
                }
            }
        }
        None
    }

    fn toggle_voice_for_target(
        &mut self,
        target: &VoiceComposerTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.voice.is_recording_for(target) {
            self.stop_voice_dictation(target, false, window, cx);
        } else if matches!(
            self.voice.phase,
            VoicePhase::Idle | VoicePhase::Finished { .. }
        ) {
            self.start_voice_dictation(target.clone(), window, cx);
        }
    }

    fn start_voice_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.voice.ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(VOICE_TICK_INTERVAL).await;
                let keep_going = this
                    .update_in(cx, |this, window, cx| match &this.voice.phase {
                        VoicePhase::Starting {
                            target,
                            started_at,
                            level,
                            ..
                        }
                        | VoicePhase::Recording {
                            target,
                            started_at,
                            level,
                            ..
                        } => {
                            if started_at.elapsed() >= VOICE_MAX_DURATION {
                                let t = target.clone();
                                this.stop_voice_dictation(&t, false, window, cx);
                                false
                            } else {
                                let raw = level.get();
                                this.voice.step_level_smoothing(raw);
                                cx.notify();
                                true
                            }
                        }
                        VoicePhase::Transcribing { .. } => {
                            this.voice.wave_tick = this.voice.wave_tick.wrapping_add(1);
                            cx.notify();
                            true
                        }
                        VoicePhase::Idle | VoicePhase::Finished { .. } => false,
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn show_voice_flash(
        &mut self,
        kind: VoiceFinishKind,
        label: impl Into<SharedString>,
        duration: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.voice.ticker = None;
        self.voice.smoothed_level = 0.0;
        self.voice.phase = VoicePhase::Finished {
            kind,
            label: label.into(),
        };
        self.voice.flash_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(duration).await;
            this.update(cx, |this, cx| {
                if matches!(this.voice.phase, VoicePhase::Finished { .. }) {
                    this.voice.phase = VoicePhase::Idle;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn start_voice_dictation(
        &mut self,
        target: VoiceComposerTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.voice.is_pipito_ready() {
            return;
        }
        if !matches!(
            self.voice.phase,
            VoicePhase::Idle | VoicePhase::Finished { .. }
        ) {
            return;
        }
        self.voice.flash_task = None;
        self.voice.detach_open_task();
        self.voice.ticker = None;
        self.voice.cancel_stream();
        self.voice.error = None;
        self.voice.smoothed_level = 0.0;
        self.voice.wave_tick = 0;

        self.voice.next_session_id = self.voice.next_session_id.wrapping_add(1);
        let session_id = self.voice.next_session_id;
        let level = AudioLevelHandle::new();
        let aborted = Arc::new(AtomicBool::new(false));
        let started_at = Instant::now();

        let (kind, tid) = target.rpc_target();
        let warm_call = self.voice.caller();
        if self.voice.call.is_none() {
            // 마이크 오픈과 병렬로 Pipito 실시간 스트리밍 세션을 시작(릴레이 워밍업 포함)한다.
            self.voice.stream = VoiceStreamHandle::spawn(kind, tid, warm_call);
        } else {
            cx.background_executor()
                .spawn(async move {
                    voice::send_warm(&warm_call, Some(kind), Some(tid)).ok();
                })
                .detach();
        }

        // 0ms에 즉시 플로팅 필을 표시하고, 실제 마이크 장치 열기는 백그라운드 스레드에서 진행한다.
        self.voice.phase = VoicePhase::Starting {
            session_id,
            target,
            started_at,
            level: level.clone(),
            aborted: Arc::clone(&aborted),
        };
        self.start_voice_ticker(window, cx);
        cx.notify();

        let level_bg = level;
        let aborted_bg = aborted;
        self.voice.open_task = Some(cx.spawn_in(window, async move |this, cx| {
            let open_res = cx
                .background_executor()
                .spawn(async move {
                    if aborted_bg.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    let res = AudioRecorder::start_with_level(level_bg);
                    if aborted_bg.load(Ordering::Acquire) {
                        if let Ok(rec) = res {
                            rec.cancel();
                        }
                        return Ok(None);
                    }
                    res.map(Some)
                })
                .await;

            let mut open_res = Some(open_res);
            let mut stale_recorder: Option<AudioRecorder> = None;
            this.update_in(cx, |this, window, cx| {
                let Some(res) = open_res.take() else {
                    return;
                };
                let matches_starting = matches!(
                    &this.voice.phase,
                    VoicePhase::Starting { session_id: cur, .. } if *cur == session_id
                );
                if !matches_starting {
                    if let Ok(Some(rec)) = res {
                        stale_recorder = Some(rec);
                    }
                    return;
                }
                match res {
                    Ok(Some(recorder)) => {
                        let prev = std::mem::replace(&mut this.voice.phase, VoicePhase::Idle);
                        if let VoicePhase::Starting {
                            session_id,
                            target,
                            started_at,
                            level,
                            ..
                        } = prev
                        {
                            if let Some(stream) = &this.voice.stream {
                                stream.attach_tap(recorder.pcm_tap());
                            }
                            this.voice.phase = VoicePhase::Recording {
                                session_id,
                                target,
                                started_at,
                                recorder,
                                level,
                            };
                            cx.notify();
                        } else {
                            this.voice.phase = prev;
                            stale_recorder = Some(recorder);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        this.voice.cancel_stream();
                        if voice::is_pipito_unavailable_error(&err) {
                            this.voice.mark_pipito_unavailable();
                        }
                        let localized = krill_app_core::i18n::cached_notice(&err);
                        this.notice = Some(localized.clone());
                        this.voice.error = Some(SharedString::from(localized));
                        this.show_voice_flash(
                            VoiceFinishKind::Fail,
                            stext::VOICE_PILL_FAILED.get(),
                            VOICE_FLASH_FAIL,
                            window,
                            cx,
                        );
                    }
                }
            })
            .ok();

            if let Some(Ok(Some(rec))) = open_res {
                stale_recorder = Some(rec);
            }
            if let Some(rec) = stale_recorder {
                cx.background_executor()
                    .spawn(async move {
                        rec.cancel();
                    })
                    .detach();
            }
        }));
    }

    pub(super) fn stop_voice_dictation(
        &mut self,
        expected: &VoiceComposerTarget,
        cancel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev = std::mem::replace(&mut self.voice.phase, VoicePhase::Idle);
        match prev {
            VoicePhase::Starting {
                session_id,
                target,
                started_at,
                level,
                aborted,
            } => {
                if &target != expected {
                    self.voice.phase = VoicePhase::Starting {
                        session_id,
                        target,
                        started_at,
                        level,
                        aborted,
                    };
                    return;
                }
                aborted.store(true, Ordering::Release);
                self.voice.cancel_stream();
                self.voice.ticker = None;
                self.voice.detach_open_task();
                self.voice.error = None;
                if cancel {
                    self.show_voice_flash(
                        VoiceFinishKind::Cancel,
                        stext::VOICE_PILL_CANCELLED.get(),
                        VOICE_FLASH_CANCEL,
                        window,
                        cx,
                    );
                } else {
                    self.show_voice_flash(
                        VoiceFinishKind::Fail,
                        stext::VOICE_PILL_NO_SPEECH.get(),
                        VOICE_FLASH_FAIL,
                        window,
                        cx,
                    );
                }
            }
            VoicePhase::Recording {
                session_id,
                target,
                started_at,
                recorder,
                level,
            } => {
                if &target != expected {
                    self.voice.phase = VoicePhase::Recording {
                        session_id,
                        target,
                        started_at,
                        recorder,
                        level,
                    };
                    return;
                }
                self.voice.ticker = None;
                if cancel {
                    self.voice.cancel_stream();
                    cx.background_executor()
                        .spawn(async move {
                            recorder.cancel();
                        })
                        .detach();
                    self.voice.error = None;
                    self.show_voice_flash(
                        VoiceFinishKind::Cancel,
                        stext::VOICE_PILL_CANCELLED.get(),
                        VOICE_FLASH_CANCEL,
                        window,
                        cx,
                    );
                    return;
                }
                // 즉시 변환 중 상태로 전환하고, recorder.stop_raw()(비동기 큐 해제)와 스트리밍 마무리를 백그라운드에서 실행한다.
                self.voice.phase = VoicePhase::Transcribing {
                    session_id,
                    target: target.clone(),
                };
                self.voice.error = None;
                self.voice.smoothed_level = 0.0;
                self.voice.wave_tick = 0;
                self.start_voice_ticker(window, cx);
                cx.notify();

                let (kind, tid) = target.rpc_target();
                let call = self.voice.caller();
                let stream = self.voice.stream.take();
                self.voice.task = Some(cx.spawn_in(window, async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            let stopped = match recorder.stop_raw() {
                                Ok(s) => s,
                                Err(err) => {
                                    if let Some(s) = stream {
                                        s.cancel();
                                    }
                                    return Err(err);
                                }
                            };
                            if let Some(s) = stream {
                                s.finish(stopped)
                            } else {
                                voice::transcribe_wav(
                                    &call,
                                    &stopped.into_wav(),
                                    Some(kind),
                                    Some(tid),
                                    None,
                                )
                                .map_err(|e| e.to_string())
                            }
                        })
                        .await;
                    this.update_in(cx, |this, window, cx| {
                        this.finish_voice_transcription(session_id, res, window, cx);
                    })
                    .ok();
                }));
            }
            other => {
                self.voice.phase = other;
            }
        }
    }

    pub(super) fn finish_voice_transcription(
        &mut self,
        session_id: u64,
        res: Result<krill_proto::voice::VoiceTranscribeResult, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live_target = match &self.voice.phase {
            VoicePhase::Transcribing {
                session_id: cur,
                target,
            } if *cur == session_id => target.clone(),
            _ => return,
        };
        match res {
            Ok(out) => {
                let text = out.text.trim().to_owned();
                if !out.silence && !text.is_empty() {
                    if self.insert_voice_text(&live_target, &text, window, cx) {
                        self.voice.last_dictated.insert(live_target, text);
                        self.show_voice_flash(
                            VoiceFinishKind::Done,
                            stext::VOICE_PILL_DONE.get(),
                            VOICE_FLASH_DONE,
                            window,
                            cx,
                        );
                    } else {
                        self.show_voice_flash(
                            VoiceFinishKind::Fail,
                            stext::VOICE_PILL_FAILED.get(),
                            VOICE_FLASH_FAIL,
                            window,
                            cx,
                        );
                    }
                } else {
                    self.show_voice_flash(
                        VoiceFinishKind::Fail,
                        stext::VOICE_PILL_NO_SPEECH.get(),
                        VOICE_FLASH_FAIL,
                        window,
                        cx,
                    );
                }
            }
            Err(err) => {
                if voice::is_pipito_unavailable_error(&err) {
                    self.voice.mark_pipito_unavailable();
                }
                let msg = krill_app_core::i18n::cached_notice(&err);
                self.notice = Some(msg.clone());
                self.voice.error = Some(SharedString::from(msg));
                self.show_voice_flash(
                    VoiceFinishKind::Fail,
                    stext::VOICE_PILL_FAILED.get(),
                    VOICE_FLASH_FAIL,
                    window,
                    cx,
                );
            }
        }
    }

    /// 받아쓰기 대상 입력칸이 지금 포커스 칸에 실제로 보이는지.
    fn is_voice_target_active(&self, target: &VoiceComposerTarget, cx: &gpui::App) -> bool {
        let Some(pane) = self.layout.focused() else {
            return false;
        };
        match target {
            VoiceComposerTarget::Chat(key) => {
                self.layout.file(pane).is_none()
                    && self.is_pane_chat_view(pane, cx)
                    && self.chat_key(pane).as_ref() == Some(key)
            }
            VoiceComposerTarget::Group(key) => {
                self.layout.file(pane).is_none()
                    && self.layout.host(pane) == &key.host
                    && self.layout.group_pane(pane).is_some_and(|gp| {
                        gp.group_id == key.group_id && gp.thread_id == key.thread_id
                    })
            }
        }
    }

    pub(super) fn insert_voice_text(
        &mut self,
        target: &VoiceComposerTarget,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // 모달·대시보드가 열려 있거나 대상이 다른 칸/터미널 보기면 글만 넣고 포커스는 옮기지 않는다.
        let should_focus = !self.has_blocking_overlay()
            && self.dashboard.is_none()
            && self.is_voice_target_active(target, cx);
        let input: Option<Entity<TextareaState>> = match target {
            VoiceComposerTarget::Chat(key) => {
                self.chat.inputs.get(key).map(|(input, _)| input.clone())
            }
            VoiceComposerTarget::Group(key) => self
                .bot_ui
                .group_chat
                .rooms
                .get(key)
                .and_then(|r| r.composer.as_ref().map(|(input, _)| input.clone())),
        };
        let Some(input) = input else {
            return false;
        };
        let updated = input.update(cx, |state, cx| {
            let cur = state.value().to_string();
            let next = if cur.is_empty() {
                text.to_owned()
            } else if cur.ends_with(char::is_whitespace) {
                format!("{cur}{text}")
            } else {
                format!("{cur} {text}")
            };
            state.set_value(next.clone(), window, cx);
            if should_focus {
                state.focus(window, cx);
            }
            next
        });
        if let VoiceComposerTarget::Group(key) = target
            && let Some(room) = self.bot_ui.group_chat.rooms.get_mut(key)
        {
            room.draft = updated;
        }
        true
    }

    /// 전송 직전 호출: 직전 받아쓰기 텍스트와 다르면 비동기로 `VoiceRequest::Feedback`을 전송한다.
    pub(super) fn notify_voice_sent(
        &mut self,
        target: &VoiceComposerTarget,
        final_text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(before) = self.voice.last_dictated.remove(target) else {
            return;
        };
        let after = final_text.trim().to_owned();
        if after.is_empty() || after == before.trim() {
            return;
        }
        let (kind, tid) = target.rpc_target();
        let call = self.voice.caller();
        cx.background_executor()
            .spawn(async move {
                voice::send_feedback(&call, before, after, Some(kind), Some(tid)).ok();
            })
            .detach();
    }

    /// 세션/봇 채팅 컴포저 및 그룹 채팅 컴포저에서 공유하는 마이크 버튼 렌더러.
    ///
    /// Pipito가 준비(`Ready`)되지 않았고 진행 중인 녹음·변환도 없으면 `None`을 반환해
    /// 마이크 버튼과 빈 여백을 아예 렌더링하지 않는다.
    pub(super) fn render_voice_composer_control(
        &self,
        id_suffix: &str,
        target: VoiceComposerTarget,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.voice.is_pipito_ready() && !self.voice.is_active_dictation() {
            return None;
        }
        let is_rec = self.voice.is_recording_for(&target);
        let is_busy = self.voice.is_transcribing_for(&target);
        let busy_elsewhere = self.voice.is_busy_elsewhere(&target);
        let is_disabled = disabled || is_busy || busy_elsewhere;

        let tooltip_prefix = if is_rec {
            stext::VOICE_STOP_TOOLTIP.get()
        } else {
            stext::VOICE_START_TOOLTIP.get()
        };
        let shortcut_tip = format!(
            "{} ({})",
            tooltip_prefix,
            voice::display_shortcut(&self.voice.shortcut)
        );
        let down_target = target.clone();
        let click_target = target;

        let mut btn = Button::new(SharedString::from(format!("voice-mic-{id_suffix}")))
            .debug_selector(|| "composer-voice-mic".into())
            .icon(Icon::default().data(ui::icons::MIC_SVG))
            .tooltip(shortcut_tip)
            .xsmall()
            .disabled(is_disabled);

        if is_rec {
            btn = btn.rounded_full().custom(
                ButtonCustomVariant::new(cx)
                    .color(ui::VOICE_PILL_RED.opacity(0.16))
                    .foreground(ui::VOICE_PILL_RED)
                    .hover(ui::VOICE_PILL_RED.opacity(0.24))
                    .active(ui::VOICE_PILL_RED.opacity(0.32)),
            );
        } else {
            btn = btn.ghost();
        }

        Some(
            btn.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if is_disabled {
                        return;
                    }
                    cx.stop_propagation();
                    this.voice.mark_mic_mouse_down();
                    this.toggle_voice_for_target(&down_target, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if is_disabled {
                    return;
                }
                if matches!(ev, ClickEvent::Mouse(_)) && this.voice.take_mic_mouse_down_consumed() {
                    return;
                }
                this.toggle_voice_for_target(&click_target, window, cx);
            }))
            .into_any_element(),
        )
    }

    /// 화면 하단 중앙에 띄우는 Pipito 스타일 다크 캡슐 음성 플로팅 필 오버레이.
    ///
    /// 바깥 컨테이너는 클릭 통과(hit-test 없음), 캡슐 자체만 `.occlude()`로 이벤트를 수용한다.
    pub(super) fn render_voice_floating_pill(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pill = match &self.voice.phase {
            VoicePhase::Idle => return None,
            VoicePhase::Starting {
                target, started_at, ..
            }
            | VoicePhase::Recording {
                target, started_at, ..
            } => {
                let elapsed = started_at.elapsed();
                let secs = elapsed.as_secs();
                let timer_text = format!("{}:{:02}", secs / 60, secs % 60);
                // 1초 주기로 부드럽게 맥동하는 빨간 녹음 점
                let pulse_ms = u16::try_from(elapsed.as_millis() % 1000).unwrap_or(0);
                let pulse_phase = f32::from(pulse_ms) / 1000.0;
                let dot_alpha =
                    0.35 + 0.65 * (0.5 + 0.5 * (pulse_phase * std::f32::consts::TAU).cos());
                let shown = self.voice.smoothed_level;

                let cancel_target = target.clone();
                let stop_target = target.clone();

                let bars = div()
                    .flex()
                    .items_center()
                    .gap(px(2.5))
                    .h(px(16.))
                    .children(BAR_SHAPES.iter().enumerate().map(|(idx, &shape)| {
                        let height = 4.0 + shown * shape * 12.0;
                        let color = if idx % 2 == 1 {
                            ui::VOICE_PILL_JADE_SOFT
                        } else {
                            ui::VOICE_PILL_FG
                        };
                        div().w(px(3.)).h(px(height)).rounded(px(2.)).bg(color)
                    }));

                div()
                    .id("voice-floating-pill-recording")
                    .debug_selector(|| "composer-voice-recording".into())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .h(px(36.))
                    .min_w(px(196.))
                    .max_w(px(360.))
                    .px(px(14.))
                    .rounded_full()
                    .bg(ui::VOICE_PILL_BG)
                    .border_1()
                    .border_color(ui::VOICE_PILL_BORDER)
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(ui::VOICE_PILL_RED.opacity(dot_alpha)),
                            )
                            .child(
                                div()
                                    .text_size(ui::TEXT_SM)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::VOICE_PILL_FG)
                                    .whitespace_nowrap()
                                    .child(stext::VOICE_PILL_LISTENING.get()),
                            )
                            .child(
                                div()
                                    .text_size(ui::TEXT_SM)
                                    .font_family(ui::FONT_MONO)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::VOICE_PILL_FG.opacity(0.9))
                                    .whitespace_nowrap()
                                    .child(timer_text),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(bars)
                            .child(
                                Button::new("voice-pill-cancel")
                                    .debug_selector(|| "composer-voice-cancel".into())
                                    .icon(IconName::Close)
                                    .tooltip(stext::VOICE_CANCEL_TOOLTIP.get())
                                    .xsmall()
                                    .rounded_full()
                                    .custom(
                                        ButtonCustomVariant::new(cx)
                                            .color(ui::TRANSPARENT)
                                            .foreground(ui::VOICE_PILL_FG.opacity(0.78))
                                            .hover(ui::VOICE_PILL_CONTROL_HOVER)
                                            .active(ui::VOICE_PILL_CONTROL_BG),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.stop_voice_dictation(&cancel_target, true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("voice-pill-stop")
                                    .debug_selector(|| "composer-voice-stop".into())
                                    .icon(Icon::default().data(ui::icons::STOP_SQUARE_SVG))
                                    .tooltip(stext::VOICE_STOP_TOOLTIP.get())
                                    .xsmall()
                                    .rounded_full()
                                    .custom(
                                        ButtonCustomVariant::new(cx)
                                            .color(ui::VOICE_PILL_RED)
                                            .foreground(ui::VOICE_PILL_FG)
                                            .hover(ui::VOICE_PILL_RED.opacity(0.86))
                                            .active(ui::VOICE_PILL_RED.opacity(0.72)),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.stop_voice_dictation(&stop_target, false, window, cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            VoicePhase::Transcribing { .. } => {
                let tick = f32::from(u16::try_from(self.voice.wave_tick % 1024).unwrap_or(0));
                let bars = div()
                    .flex()
                    .items_center()
                    .gap(px(2.5))
                    .h(px(16.))
                    .children((0_u8..5).map(|idx| {
                        let phase = tick * 0.42 - f32::from(idx) * 0.72;
                        let wave = 0.5 + 0.5 * phase.sin();
                        let height = 5.5 + wave * 7.5;
                        let alpha = 0.35 + wave * 0.65;
                        div()
                            .w(px(3.))
                            .h(px(height))
                            .rounded(px(2.))
                            .bg(ui::VOICE_PILL_JADE.opacity(alpha))
                    }));

                let dot_alpha = 0.45 + 0.55 * (0.5 + 0.5 * (tick * 0.35).cos());
                div()
                    .id("voice-floating-pill-transcribing")
                    .debug_selector(|| "composer-voice-transcribing".into())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .h(px(36.))
                    .min_w(px(176.))
                    .max_w(px(340.))
                    .px(px(14.))
                    .rounded_full()
                    .bg(ui::VOICE_PILL_BG)
                    .border_1()
                    .border_color(ui::VOICE_PILL_DONE_BORDER)
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .size(px(10.))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(ui::VOICE_PILL_JADE.opacity(dot_alpha)),
                            )
                            .child(
                                div()
                                    .text_size(ui::TEXT_SM)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ui::VOICE_PILL_FG)
                                    .whitespace_nowrap()
                                    .child(stext::VOICE_PILL_TRANSCRIBING.get()),
                            ),
                    )
                    .child(bars)
                    .into_any_element()
            }
            VoicePhase::Finished { kind, label } => {
                let (border_color, icon_el, text_color) = match kind {
                    VoiceFinishKind::Done => (
                        ui::VOICE_PILL_DONE_BORDER,
                        div()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::BOLD)
                            .text_color(ui::VOICE_PILL_JADE)
                            .child("✓")
                            .into_any_element(),
                        ui::VOICE_PILL_FG,
                    ),
                    VoiceFinishKind::Cancel => (
                        ui::VOICE_PILL_CANCEL_BORDER,
                        div()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::BOLD)
                            .text_color(ui::VOICE_PILL_FG.opacity(0.75))
                            .child("✕")
                            .into_any_element(),
                        ui::VOICE_PILL_FG.opacity(0.85),
                    ),
                    VoiceFinishKind::Fail => (
                        ui::VOICE_PILL_FAIL_BORDER,
                        div()
                            .size(px(15.))
                            .rounded_full()
                            .bg(ui::VOICE_PILL_RED)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(ui::TEXT_XS)
                            .font_weight(FontWeight::BOLD)
                            .text_color(ui::VOICE_PILL_FG)
                            .child("!")
                            .into_any_element(),
                        ui::VOICE_PILL_FAIL_TEXT,
                    ),
                };

                div()
                    .id("voice-floating-pill-finished")
                    .debug_selector(|| "composer-voice-finished".into())
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .h(px(36.))
                    .min_w(px(140.))
                    .max_w(px(340.))
                    .px(px(14.))
                    .rounded_full()
                    .bg(ui::VOICE_PILL_BG)
                    .border_1()
                    .border_color(border_color)
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(7.))
                    .child(icon_el)
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text_color)
                            .whitespace_nowrap()
                            .child(label.clone()),
                    )
                    .into_any_element()
            }
        };

        Some(
            deferred(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(ui::STATUS_BAR_HEIGHT + ui::SPACE_3)
                    .flex()
                    .justify_center()
                    .child(pill),
            )
            .with_priority(10)
            .into_any_element(),
        )
    }

    pub(super) fn render_chat_voice_control(
        &self,
        pane: PaneId,
        key: &ChatKey,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.render_voice_composer_control(
            &format!("chat-{}", pane.get()),
            VoiceComposerTarget::Chat(key.clone()),
            disabled,
            cx,
        )
    }

    pub(super) fn render_group_voice_control(
        &self,
        pane: PaneId,
        key: &GroupRoomKey,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.render_voice_composer_control(
            &format!("group-{}", pane.get()),
            VoiceComposerTarget::Group(key.clone()),
            disabled,
            cx,
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::shell::tests::{open, state_path};
    use gpui::TestAppContext;

    #[gpui::test]
    fn stop_voice_dictation_during_starting_detaches_open_task_for_background_cleanup(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = open(cx, state_path("voice-starting-detach-open-task"));
        let target = VoiceComposerTarget::Chat((
            krill_app_core::hosts::HostId::Local,
            krill_proto::SessionId(42),
        ));
        let aborted = Arc::new(AtomicBool::new(false));
        let background_cleanup_ran = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        cx.update(|window, cx| {
            view.update(cx, |s, cx| {
                s.voice.phase = VoicePhase::Starting {
                    session_id: 1,
                    target: target.clone(),
                    started_at: Instant::now(),
                    level: AudioLevelHandle::new(),
                    aborted: Arc::clone(&aborted),
                };
                let aborted_task = Arc::clone(&aborted);
                let cleanup_flag = Arc::clone(&background_cleanup_ran);
                s.voice.open_task = Some(cx.spawn(async move |_, cx| {
                    release_rx.await.ok();
                    if aborted_task.load(Ordering::Acquire) {
                        cx.background_executor()
                            .spawn(async move {
                                cleanup_flag.store(true, Ordering::Release);
                            })
                            .detach();
                    }
                }));

                s.stop_voice_dictation(&target, true, window, cx);
                assert!(s.voice.open_task.is_none());
                assert!(aborted.load(Ordering::Acquire));
                assert!(matches!(
                    s.voice.phase,
                    VoicePhase::Finished {
                        kind: VoiceFinishKind::Cancel,
                        ..
                    }
                ));
            });
        });

        release_tx.send(()).ok();
        cx.run_until_parked();

        assert!(
            background_cleanup_ran.load(Ordering::Acquire),
            "detached open_task must complete and run background recorder cleanup instead of dropping synchronously on the UI thread"
        );
        view.read_with(cx, |s, _| {
            assert!(matches!(
                s.voice.phase,
                VoicePhase::Finished {
                    kind: VoiceFinishKind::Cancel,
                    ..
                }
            ));
        });
    }

    #[gpui::test]
    fn completed_voice_dictation_does_not_steal_focus_when_switched_to_terminal_view(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = open(cx, state_path("voice-terminal-view-no-focus-steal"));
        let session = krill_proto::SessionId(77);
        let key = (krill_app_core::hosts::HostId::Local, session);
        let target = VoiceComposerTarget::Chat(key.clone());

        cx.update(|window, cx| {
            view.update(cx, |s, cx| {
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, session);
                s.layout.set_chat_view(pane, true);
                let input = s.ensure_chat_input(key.clone(), window, cx);
                assert!(s.is_voice_target_active(&target, cx));

                // Switch pane back to Terminal view and focus the terminal handle.
                s.layout.set_chat_view(pane, false);
                window.focus(&s.focus, cx);
                assert!(s.focus.is_focused(window));
                assert!(!s.is_voice_target_active(&target, cx));

                assert!(s.insert_voice_text(&target, "dictated words", window, cx));
                assert_eq!(input.read(cx).value().as_ref(), "dictated words");
                assert!(
                    s.focus.is_focused(window),
                    "inserting completed dictation while in Terminal view must not steal terminal focus"
                );
                assert!(!input.read(cx).focus_handle(cx).is_focused(window));
            });
        });
    }
}
