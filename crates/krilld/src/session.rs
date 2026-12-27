//! 세션 하나 = PTY 리더 스레드 하나 + 엔진(Term·파서).
//!
//! - 리더는 절대 잠들어 모으지 않는다. 직전 read가 PTY 한 번 분량(1,024B)으로 꽉 찼을 때만 최대
//!   [`SPIN`] 동안 다시 읽어 묶는다(ARCHITECTURE §4.2, perf-first #1).
//! - DEC 2026 sync는 vte가 알려 주는 마감 시각을 `poll` 타임아웃으로 한 번만 건다. 폴링 없음(perf-first #7).
//!   강등된 세션의 grid 캐시 정리 시각(OWE-1114)도 같은 타임아웃에 함께 건다.
//! - 엔진 호출은 세션 단위 `catch_unwind`로 감싼다(CONVENTIONS P4). panic한 묶음은 Gap으로 기록하고 엔진을
//!   새로 만든 뒤 계속 읽는다. 다른 세션 스레드와 PTY는 영향이 없다.
//! - 질의 응답은 krilld만 한다(AGENTS 3, MK-020). 엔진이 만든 응답을 리더가 엔진 잠금 안에서 바로 PTY에 쓴다.
//!   앱이 붙어 있지 않아도 답한다.
//! - 읽은 원본은 엔진 결과와 상관없이 세그먼트 저장소에 넘긴다([`Recorder`], MK-024). EOF에서 봉인한다.
//! - 화면 전송(MK-023): 엔진이 바뀔 때마다 화면 revision을 올리고, 원본은 디스크에 넘긴 뒤 메모리 링([`RING`])에
//!   넣고 구독자를 깨운다([`Tap`]). 깨우기만 하고 기다리지 않는다. 디스크에 먼저 쓰므로 링에서 밀려난 원본은
//!   (기록했다면) 디스크에 있다.
//! - krilld 간 인계([`crate::rejoin`]): [`Handoff`]가 읽기 경계에서 세그먼트를 봉인하고 리더를 주차한다. 실패하면 같은 엔진으로 재개한다.
//!   멈춘 리더는 세션을 닫힌 것으로 알리지 않는다(세션은 다음 krilld가 이어 읽는다).
//! - 숨긴 세션 강등(MK-035): 화면 구독자([`Viewer`])가 없는 채로 [`PARK_GRACE`]가 지나면 엔진의 핫 스크롤백·파서
//!   버퍼를 돌려준다(화면·모드는 유지). 구독자가 생기면 바로 다시 쌓는다. 버린 행은 세그먼트 콜드 페이지로 읽으므로
//!   디스크에 기록하지 않는 세션은 강등하지 않는다.

mod capture_since;
mod handoff;
mod history_view;
pub(crate) use handoff::Handoff;
mod input;
#[cfg(test)]
pub(crate) fn input_tests_is_report(bytes: &[u8]) -> bool {
    input::is_non_typing_terminal_report(bytes)
}
mod park;
pub(crate) use park::purge_soon;
mod recovery;
#[cfg(windows)]
mod windows;

use std::collections::VecDeque;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::holder::WinSize;
use krill_proto::screen::{Cell, Revision, Screen, Seq};
#[cfg(unix)]
use rustix::event::{PollFd, PollFlags, Timespec, poll};
#[cfg(unix)]
use rustix::io::{Errno, read, write};

use crate::appearance::Appearance;
use crate::holder::Master;
use crate::os::BorrowedFd;
#[cfg(unix)]
use crate::os::{AsFd, OwnedFd};
use crate::store::{AsyncRecorder, Piece, Recorder, Store};
use crate::term::{Engine, Feed};

/// macOS PTY master의 read 한 번 최대 크기(perf-first 실측).
#[cfg(unix)]
const PTY_CHUNK: usize = 1_024;
/// 슬레이브가 모두 닫힌 master의 read 오류.
#[cfg(unix)]
const PTY_EOF: Errno = Errno::IO;
/// 엔진에 한 번에 넣는 최대 바이트.
const BATCH: usize = 64 * 1_024;
/// 꽉 찬 read 뒤 다시 읽는 시간(perf-first 실측 범위 5~20µs의 가운데).
// ponytail: 고정 상수. tokio AsyncFd 위 효과는 미측정(perf-first 미확인) — 런타임을 바꾸면 다시 잰다.
#[cfg(unix)]
const SPIN: Duration = Duration::from_micros(10);
/// 세션마다 메모리에 두는 최근 원본(원본 스트림 구독자의 큐). 넘게 밀린 구독자는 디스크에서 읽는다.
// ponytail: 고정 256KiB 비압축(세션 10개 2.5MB). 메모리가 빠듯하면 zstd 링(ARCHITECTURE §3) 또는 크기 축소.
pub(crate) const RING: usize = 256 * 1_024;
/// Post-burst idle baseline retained in `Out.ring` for active disk-backed sessions; parked
/// disk-backed sessions drain to 0 bytes so idle sessions do not pin 256–512 KiB rings.
const RING_IDLE_BASELINE: usize = 16 * 1_024;
/// 화면 구독자가 모두 떠난 뒤 강등까지 기다리는 시간. 탭을 오가는 동안 강등·복원이 반복되지 않게 한다.
pub const PARK_GRACE: Duration = Duration::from_secs(10);

/// Handoff preparation parks readers until it commits or rolls back.
static HALTED: AtomicBool = AtomicBool::new(false);
/// 리더가 master와 함께 poll하는 파이프(읽는 쪽, 쓰는 쪽). [`halt`]가 한 바이트를 쓰고 아무도 읽지 않아 모든 리더의
/// poll이 깨어 있는 채로 남는다. 프로세스에 하나.
#[cfg(unix)]
static HALT: OnceLock<(OwnedFd, OwnedFd)> = OnceLock::new();

#[cfg(unix)]
fn halt_pipe() -> io::Result<&'static (OwnedFd, OwnedFd)> {
    if let Some(p) = HALT.get() {
        return Ok(p);
    }
    let pipe = pty::halt_pipe()?;
    Ok(HALT.get_or_init(|| pipe))
}

/// Unix PTY master 제어(termios). Windows 파이프·holder Resize는 `windows` 모듈이 맡는다.
#[cfg(unix)]
pub(crate) mod pty {
    use std::io;
    use std::os::fd::OwnedFd;

    use krill_proto::holder::WinSize;
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

    pub(super) fn halt_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let (r, w) = io::pipe()?;
        let reader = OwnedFd::from(r);
        nonblocking(&reader)?;
        Ok((reader, w.into()))
    }

    pub(super) fn nonblocking(master: &OwnedFd) -> io::Result<()> {
        fcntl_setfl(master, fcntl_getfl(master)? | OFlags::NONBLOCK)?;
        Ok(())
    }

    pub(crate) fn size(master: &OwnedFd) -> io::Result<WinSize> {
        let size = rustix::termios::tcgetwinsize(master)?;
        Ok(WinSize {
            cols: size.ws_col,
            rows: size.ws_row,
        })
    }

    pub(super) fn resize(master: &OwnedFd, size: WinSize) -> io::Result<()> {
        rustix::termios::tcsetwinsize(
            master,
            rustix::termios::Winsize {
                ws_col: size.cols,
                ws_row: size.rows,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )?;
        Ok(())
    }
}

/// Prepare readers to park after recording queued bytes and sealing their segments.
/// The scoped [`Handoff`] resumes them on failure; commit leaves them parked until process exit.
#[cfg_attr(
    windows,
    expect(
        clippy::unnecessary_wraps,
        reason = "Unix halt can fail creating/writing its wake pipe"
    )
)]
pub(crate) fn halt() -> io::Result<()> {
    HALTED.store(true, Ordering::SeqCst);
    #[cfg(unix)]
    {
        let (_, w) = halt_pipe()?;
        write(w, &[0])?;
    }
    wake_halt();
    Ok(())
}

/// Repeat cancellation to cover a worker entering `ReadFile` after the first cancellation.
pub(crate) fn wake_halt() {
    #[cfg(windows)]
    windows::halt();
}

/// 엔진이 panic해서 화면에 반영하지 못한 원본 바이트 구간(`start`는 세션 시작부터 읽은 바이트 수).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub start: u64,
    pub len: u64,
}

/// 엔진과 그 화면의 revision·반영한 원본 끝. 같은 잠금 안에서만 바뀌어 캡처가 일관된 셋을 얻는다.
struct Live {
    engine: Engine,
    revision: u64,
    history_epoch: u64,
    seq: u64,
    /// 원본 수신 시각. 화면 변화·sync flush·resize와 무관하게 원본 바이트만 갱신한다.
    last_output: Instant,
    /// 완료 뒤 미전송 프롬프트도 보호하는 입력 시각.
    input_since_done: bool,
    last_input_ns: u64,
    /// 인간(인터랙티브) 입력 시각. 마우스·포커스 리포트와 자동화 입력은 갱신하지 않는다(Draft Wait).
    last_human_input_ns: u64,
    done_ns: u64,
    /// 화면 구독자 수([`Viewer`]).
    viewers: usize,
    /// 구독자가 0이 될 때마다 올린다. 강등 타이머는 자기가 본 값과 같을 때만 강등한다.
    epoch: u64,
    /// 강등된 상태([`Engine::demote`]).
    parked: bool,
    /// 엔진에 적용했지만 아직 기록기에 넘기지 않은 창 크기. 리더가 다음 원본 앞에 기록한다(엔진과 같은 순서).
    resized: Option<WinSize>,
    /// 엔진의 현재 크기. panic 복구 때 엔진을 다시 만드는 데 쓴다. 시작 크기가 아니라
    /// 마지막 리사이즈 크기여야 화면 격자가 PTY 크기와 어긋나지 않는다(K-19).
    size: WinSize,
}

/// 구독자가 기다리는 것: 원본 링과 변경 알림.
struct Out {
    /// 최근 원본. 맨 앞 바이트의 seq는 `end - ring.len()`.
    ring: VecDeque<u8>,
    end: u64,
    /// 마지막으로 알린 화면 revision. 리더는 디스크 기록 전에 먼저 올리므로(`reveal`) `end`보다 앞설 수 있다.
    revision: u64,
    closed: bool,
    /// publish·wake 세대. 잠금 밖에서 대기 조건을 평가하는 동안 지난 알림을 놓치지 않는다.
    generation: u64,
}

/// [`Tap::wait`]이 돌려주는 세션 상태.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pulse {
    pub revision: u64,
    pub end: u64,
    pub closed: bool,
}

type Captured = (Arc<Screen>, Revision, Seq, krill_proto::term_modes::Modes);

struct Shared {
    id: SessionId,
    clients: Mutex<crate::attach::roles::Clients>,
    /// Serializes high-level composer/prompt turns (model/effort slash commands and automated
    /// prompt submissions) per session.
    ///
    /// Lock ordering invariant: `composer_turn` is ALWAYS acquired OUTSIDE `input -> clients -> live`,
    /// NEVER while holding any of them. Raw human terminal input (`write_human_input`) and
    /// `Interrupt` (`Esc`/`Ctrl+C`) must NEVER acquire `composer_turn`.
    composer_turn: Mutex<()>,
    /// 사용자 입력 프레임 하나를 끝까지 쓰는 동안 쥔다(프레임끼리 섞이지 않게). `clients`와 따로 둬 입력이 막혀도
    /// 새 연결·역할·크기 요청은 막히지 않는다(OWE-579).
    input: Mutex<input::State>,
    /// PTY 쓰기(질의 응답·알림)는 모두 `live` 잠금 안에서 해서 서로 섞이지 않는다.
    live: Mutex<Live>,
    capture: Mutex<Option<Captured>>,
    history_access: Mutex<()>,
    gaps: Mutex<Vec<Gap>>,
    master: Master,
    #[cfg(windows)]
    holder: Option<Arc<crate::holder::Holder>>,
    /// PTY 입력 쓰기 스레드(daemon-02). 질의 응답은 큐에 넣기만 하고, 입력은 완료·취소를 기다린다.
    #[cfg(windows)]
    writer: windows::Writer,
    reader: Mutex<Option<JoinHandle<io::Result<()>>>>,
    look: Arc<Appearance>,
    out: Mutex<Out>,
    changed: Condvar,
    /// 화면 구독자 전용 알림(revision·종료·wake). 디스크 기록 전 revision 알림이 원본 구독자를 헛깨우지 않는다.
    shown: Condvar,
    paused: AtomicBool,
    /// 링 밖 원본을 읽을 디스크 저장소(기록하지 않는 세션은 `None`).
    store: Option<Arc<Store>>,
}

impl Shared {
    /// 엔진에 반영한 화면을 디스크 기록보다 먼저 화면 구독자에게 알린다. 원본 링·`end`는 [`Self::publish`]가 기록 뒤에 민다.
    fn reveal(&self, revision: u64) {
        let mut out = lock(&self.out);
        if revision <= out.revision {
            return;
        }
        out.revision = revision;
        out.generation = out.generation.wrapping_add(1);
        drop(out);
        self.shown.notify_all();
    }

    /// 엔진 변경을 알린다. `bytes`는 방금 디스크에 넘긴 원본.
    fn publish(&self, bytes: &[u8], revision: u64, closed: bool) {
        let mut out = lock(&self.out);
        let shown = revision > out.revision || closed;
        let held = out.ring.len();
        let over = (held + bytes.len()).saturating_sub(RING);
        out.ring.drain(..over.min(held));
        out.ring.extend(
            bytes
                .get(bytes.len().saturating_sub(RING)..)
                .unwrap_or_default(),
        );
        out.end += bytes.len() as u64;
        out.revision = out.revision.max(revision);
        out.closed |= closed;
        out.generation = out.generation.wrapping_add(1);
        drop(out);
        self.changed.notify_all();
        if shown {
            self.shown.notify_all();
        }
    }

    /// Shrinks `Out.ring` after post-burst quiesce or parking so burst-grown capacities
    /// (256–512 KiB) are returned to the allocator. Disk-backed sessions safely drop backlog
    /// beyond the idle baseline (0 when parked); non-recording sessions only reclaim slack capacity.
    fn quiesce_ring(&self, parked: bool) {
        let mut out = lock(&self.out);
        if self.store.is_some() {
            let keep = if parked { 0 } else { RING_IDLE_BASELINE };
            if out.ring.len() > keep {
                let drop_n = out.ring.len() - keep;
                out.ring.drain(..drop_n);
            }
            if out.ring.capacity() > keep.max(RING_IDLE_BASELINE)
                || (parked && out.ring.is_empty() && out.ring.capacity() > 0)
            {
                out.ring.shrink_to_fit();
            }
        } else if out.ring.capacity() > out.ring.len().saturating_add(RING_IDLE_BASELINE) {
            out.ring.shrink_to_fit();
        }
    }

    /// 구독자가 0이 된 지 [`PARK_GRACE`]가 지났다. 그 사이 구독자가 오갔으면(`epoch`가 다르면) 아무것도 안 한다.
    fn park(&self, epoch: u64) {
        self.park_with(epoch, |engine| engine.demote(&self.look));
    }

    fn park_with(&self, epoch: u64, demote: impl FnOnce(&mut Engine)) {
        let mut live = self.live();
        if live.viewers > 0 || live.epoch != epoch || live.parked {
            return;
        }
        *lock(&self.capture) = None;
        if live.update_engine(demote).is_some() {
            live.parked = true;
            drop(live);
            self.quiesce_ring(true);
            crate::alloc::purge();
        } else {
            let revision = live.revision;
            drop(live);
            self.publish(&[], revision, false);
        }
    }
}

/// `epoch`의 구독자 0 상태가 [`PARK_GRACE`] 동안 이어지면 강등한다. 디스크 기록이 없는 세션은 강등하지 않는다.
fn park_later(shared: &Arc<Shared>, epoch: u64) {
    if shared.store.is_none() {
        return;
    }
    park::schedule(shared, epoch);
}

/// 화면 구독자 하나(MK-035, [`Tap::watch`]). 들고 있는 동안 세션은 핫 스크롤백을 쌓는다.
#[must_use = "must be held while subscribed to screen updates"]
pub(crate) struct Viewer(Arc<Shared>);

impl Drop for Viewer {
    fn drop(&mut self) {
        let mut live = self.0.live();
        live.viewers = live.viewers.saturating_sub(1);
        if live.viewers == 0 {
            live.epoch = live.epoch.wrapping_add(1);
            let epoch = live.epoch;
            drop(live);
            park_later(&self.0, epoch);
        }
    }
}

/// krilld가 붙든 세션 하나. master fd는 리더 스레드와 함께 들고, 둘 다 놓으면 닫힌다.
pub struct Session {
    id: SessionId,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// master fd를 non-blocking으로 바꾸고 리더 스레드를 띄운다. `rec`이 `None`이면 디스크에 기록하지 않는다.
    pub fn start(
        id: SessionId,
        master: Master,
        #[cfg(windows)] holder: Option<Arc<crate::holder::Holder>>,
        size: WinSize,
        look: Arc<Appearance>,
        rec: Option<Recorder>,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        pty::nonblocking(&master)?;
        #[cfg(unix)]
        let halt = halt_pipe()?.0.as_fd();
        #[cfg(windows)]
        let pipe = windows::Reader::start(&master)?;
        #[cfg(windows)]
        let writer = windows::Writer::start(&master)?;
        // krilld가 재기동했으면 seq는 디스크 마지막 세그먼트 끝에서 이어진다.
        let seq = rec.as_ref().map_or(0, Recorder::seq);
        let shared = Arc::new(Shared {
            id,
            clients: Mutex::default(),
            composer_turn: Mutex::default(),
            input: Mutex::default(),
            capture: Mutex::default(),
            history_access: Mutex::default(),
            live: Mutex::new(Live {
                engine: Engine::new(size),
                revision: 0,
                history_epoch: 0,
                seq,
                last_output: Instant::now(),
                input_since_done: true,
                last_input_ns: 0,
                last_human_input_ns: 0,
                done_ns: 0,
                viewers: 0,
                epoch: 0,
                parked: false,
                resized: None,
                size,
            }),
            gaps: Mutex::new(Vec::new()),
            master,
            #[cfg(windows)]
            holder,
            #[cfg(windows)]
            writer,
            reader: Mutex::new(None),
            look,
            out: Mutex::new(Out {
                ring: VecDeque::new(),
                end: seq,
                revision: 0,
                closed: false,
                generation: 0,
            }),
            changed: Condvar::new(),
            shown: Condvar::new(),
            paused: AtomicBool::new(false),
            store: rec
                .as_ref()
                .filter(|r| r.store().recording())
                .map(|r| Arc::clone(r.store())),
        });
        let reader = thread::Builder::new()
            .name(format!("pty-{}", id.0))
            .stack_size(256 * 1024)
            .spawn({
                let shared = Arc::clone(&shared);
                move || {
                    crate::alloc::mobile_thread().ok();
                    if let Some(r) = &rec {
                        rebuild(&shared, r, size);
                    }
                    #[cfg(unix)]
                    let source = halt;
                    #[cfg(windows)]
                    let mut source = pipe;
                    #[cfg(unix)]
                    let r = read_loop(&shared, source, rec);
                    #[cfg(windows)]
                    let r = read_loop(&shared, &mut source, rec);
                    #[cfg(test)]
                    pause_tests::before_close(shared.id);
                    // Handoff parks inside read_loop instead of returning. Reaching
                    // this point is real EOF, even if a concurrent pause just began.
                    if panic::catch_unwind(AssertUnwindSafe(|| {
                        shared.publish(&[], 0, true);
                    }))
                    .is_err()
                    {
                        tracing::warn!("pty close publish panicked");
                    }
                    r
                }
            })?;
        *lock(&shared.reader) = Some(reader);
        // 아무도 붙지 않은 채 시작한 세션(CLI 생성·krilld 재기동)도 같은 규칙으로 강등한다.
        park_later(&shared, 0);
        Ok(Self { id, shared })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    /// 보이는 화면 평문(진단·테스트용).
    pub fn screen_text(&self) -> String {
        self.shared.live().engine.screen_text()
    }

    /// 화면·원본 구독 핸들(MK-023). 세션이 끝나도 쓸 수 있다(마지막 화면·남은 원본).
    pub fn tap(&self) -> Tap {
        Tap(Arc::clone(&self.shared))
    }

    /// [`Appearance::set_theme`]이 `true`를 돌려준 뒤 부른다. 모드 2031을 켠 세션이면 `CSI ?997;Nn`을 쓴다.
    pub fn theme_changed(&self) {
        let theme = self.shared.look.theme();
        let live = self.shared.live();
        if let Some(notice) = live.engine.scheme_notice(&theme) {
            write_reply(&self.shared, notice.as_bytes());
        }
    }

    /// master fd(krilld 간 인계에서 다음 krilld에 넘긴다).
    #[cfg(unix)]
    pub(crate) fn master(&self) -> BorrowedFd<'_> {
        self.shared.master.as_fd()
    }

    #[cfg(windows)]
    pub(crate) fn master(&self) -> &Master {
        &self.shared.master
    }

    pub fn gaps(&self) -> Vec<Gap> {
        lock(&self.shared.gaps).clone()
    }

    /// 리더가 EOF 또는 오류로 끝났는지. 인계 중 주차된 리더는 닫힌 것이 아니다.
    pub fn is_closed(&self) -> bool {
        lock(&self.shared.reader)
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn diagnose_close(&self) -> String {
        let out_closed = lock(&self.shared.out).closed;
        let finished = {
            let mut slot = lock(&self.shared.reader);
            match slot.as_ref() {
                None => Some(None),
                Some(h) if h.is_finished() => Some(slot.take()),
                Some(_) => None,
            }
        };
        let reader_state = match finished {
            None => "running".to_owned(),
            Some(None) => "none".to_owned(),
            Some(Some(handle)) => match handle.join() {
                Ok(Ok(())) => "ok".to_owned(),
                Ok(Err(err)) => format!("err({err})"),
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                        .unwrap_or("<non-string panic>");
                    format!("panic({msg})")
                }
            },
        };
        let cause = last_close_cause(close_cause_key(&self.shared));
        format!("out_closed={out_closed} reader={reader_state} cause={cause:?}")
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    /// 리더가 끝날 때까지 기다리고 끝난 이유를 돌려준다.
    pub fn wait(self) -> io::Result<()> {
        let reader = lock(&self.shared.reader).take();
        reader.map_or(Ok(()), |reader| {
            reader.join().unwrap_or_else(|_| {
                Err(io::Error::other("pty reader panicked outside catch_unwind"))
            })
        })
    }
}

/// Coalesced per-tick snapshot for `status::monitor` (1 `live` lock instead of 3).
pub(crate) struct MonitorSnapshot {
    pub(crate) osc_status: Option<(u64, Option<crate::term::OscStatus>)>,
    pub(crate) osc_resume: Option<(u64, Option<Vec<String>>)>,
    pub(crate) evidence: Option<(String, String, u64)>,
}

/// 세션 화면·원본 구독 핸들(MK-023, [`crate::attach`]). 읽기만 하고 PTY 리더를 멈추지 않는다.
#[derive(Clone)]
pub struct Tap(Arc<Shared>);

impl std::fmt::Debug for Tap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Tap").field(&self.0.id).finish()
    }
}

/// [`Tap::read`]의 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// `pos`부터의 원본(링에서).
    Bytes(Vec<u8>),
    /// `pos`가 링보다 앞이다. `[pos, to)`는 [`Tap::disk`]로.
    Disk { to: u64 },
    /// 새 원본이 없다.
    Idle(Pulse),
}

/// Holds `clients` and `live` locks in canonical order (`clients -> live`) while validating and
/// committing an idle-session hibernation transition.
pub(crate) struct HibernationGuard<'a> {
    clients: MutexGuard<'a, crate::attach::roles::Clients>,
    _live: MutexGuard<'a, Live>,
}

impl HibernationGuard<'_> {
    /// Marks the session as sleeping so subsequent attach/input requests know it is hibernating.
    pub(crate) fn mark_sleeping(&mut self) {
        self.clients.sleeping = true;
    }
}

impl Tap {
    /// 목록 표시용 터미널 제목([`krill_proto::control::display_title`]).
    pub(crate) fn title(&self) -> Option<String> {
        krill_proto::control::display_title(self.0.live().engine.title())
    }

    /// 원본 출력 정지 시간(MK-047). 재기동 시 보수적으로 0부터 센다.
    pub(crate) fn quiet_ms(&self) -> u64 {
        u64::try_from(self.0.live().last_output.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// 새로 수락한 완료 hook만 입력 보호 기준을 갱신한다(벽시계 역행에도 입력은 보호된다).
    pub(crate) fn agent_done(&self, ns: u64) {
        let mut live = self.0.live();
        live.done_ns = ns;
        live.input_since_done = live.last_input_ns >= ns;
    }

    /// 화면 구독을 시작한다(MK-035). 강등된 세션이면 핫 스크롤백을 다시 쌓기 시작한다. 화면을 뜨기 전에 부른다.
    pub(crate) fn watch(&self) -> Viewer {
        self.watch_with(|engine| engine.promote(&self.0.look))
    }

    fn watch_with(&self, promote: impl FnOnce(&mut Engine)) -> Viewer {
        let mut live = self.0.live();
        live.viewers = live.viewers.saturating_add(1);
        let mut recovered = None;
        if live.parked {
            if live.update_engine(promote).is_some() {
                live.parked = false;
            } else {
                recovered = Some(live.revision);
            }
        }
        drop(live);
        if let Some(revision) = recovered {
            self.0.publish(&[], revision, false);
        }
        Viewer(Arc::clone(&self.0))
    }

    /// 핫 스크롤백을 쥐고 있지 않은(강등된) 세션인지.
    pub fn is_parked(&self) -> bool {
        self.0.live().parked
    }

    pub(crate) fn clients(&self) -> &Mutex<crate::attach::roles::Clients> {
        &self.0.clients
    }

    pub(crate) fn has_clients(&self) -> bool {
        self.0
            .clients
            .lock()
            .is_ok_and(|clients| clients.has_clients())
    }

    /// Returns `true` if any screen viewer (foreground desktop/mobile tab) or attached client
    /// is currently observing this session.
    pub(crate) fn is_attached_or_viewed(&self) -> bool {
        let clients = lock(&self.0.clients);
        if clients.has_clients() {
            return true;
        }
        let live = self.0.live();
        live.viewers > 0
    }

    /// Attempts to lock a session for safe idle hibernation.
    ///
    /// Returns `None` if the session is already sleeping, has any attached clients or active
    /// foreground viewers, received input since `done_ns`, or had PTY output more recently than
    /// `min_quiet`.
    pub(crate) fn try_hibernation_guard(
        &self,
        done_ns: u64,
        min_quiet: Duration,
    ) -> Option<HibernationGuard<'_>> {
        let clients = lock(&self.0.clients);
        let live = self.0.live();
        if clients.sleeping
            || clients.has_clients()
            || live.viewers > 0
            || live.input_since_done
            || (done_ns > 0 && live.last_input_ns >= done_ns)
            || live.last_output.elapsed() < min_quiet
        {
            return None;
        }
        Some(HibernationGuard {
            clients,
            _live: live,
        })
    }

    pub(crate) fn last_input_ns(&self) -> u64 {
        self.0.live().last_input_ns
    }

    /// Milliseconds elapsed since the last non-report human keystroke (`u64::MAX` if never typed).
    pub(crate) fn human_quiet_ms(&self) -> u64 {
        let last = self.0.live().last_human_input_ns;
        if last == 0 {
            return u64::MAX;
        }
        crate::status::now_ns().saturating_sub(last) / 1_000_000
    }

    /// Returns true if a recognized coding agent's composer currently holds unsent draft text.
    pub(crate) fn has_composer_draft(&self, agent: &str) -> bool {
        let canonical = krill_proto::agent::canonical_id(agent);
        if !matches!(
            canonical,
            "claude" | "codex" | "agy" | "pi" | "opencode" | "opencode2"
        ) {
            return false;
        }
        let screen = self.0.live().engine.screen();
        matches!(
            crate::registry::prompt_delivery::composer_state(canonical, &screen),
            crate::registry::prompt_delivery::ComposerState::HasDraft(_)
        )
    }

    #[cfg_attr(
        windows,
        expect(clippy::unnecessary_wraps, reason = "Unix size queries the kernel")
    )]
    pub(crate) fn size(&self) -> io::Result<WinSize> {
        #[cfg(unix)]
        let _live = self.0.live();
        #[cfg(windows)]
        let live = self.0.live();
        #[cfg(unix)]
        return pty::size(&self.0.master);
        #[cfg(windows)]
        Ok(live.size)
    }

    pub fn id(&self) -> SessionId {
        self.0.id
    }

    /// 보이는 화면과 그 revision·원본 끝을 한 잠금 안에서 뜬다.
    pub fn capture(&self) -> (Screen, Revision, Seq) {
        let (screen, revision, seq, _) = self.capture_with_modes();
        (screen, revision, seq)
    }

    /// OSC 52 쓰기 수와, 그 수가 `seen`보다 늘었으면 마지막 값(MK-033). 엔진을 새로 만들면 수가 0으로 돌아간다.
    pub(crate) fn clipboard(&self, seen: u64) -> (u64, Option<String>) {
        let live = self.0.live();
        let (n, text) = live.engine.clipboard();
        (n, (n > seen).then(|| text.to_owned()))
    }

    /// 화면·입력 모드를 같은 출력 revision에서 캡처한다(MK-029).
    pub(crate) fn capture_with_modes(
        &self,
    ) -> (Screen, Revision, Seq, krill_proto::term_modes::Modes) {
        let (screen, revision, seq, modes) = self.capture_shared_with_modes();
        ((*screen).clone(), revision, seq, modes)
    }

    /// Compose once per revision, shared by all screen subscribers.
    pub(crate) fn capture_shared_with_modes(&self) -> Captured {
        let live = self.0.live();
        let mut cached = lock(&self.0.capture);
        if let Some(captured) = cached.as_ref()
            && captured.1.0 == live.revision
            && captured.2.0 == live.seq
        {
            return captured.clone();
        }
        let captured = (
            Arc::new(live.engine.screen()),
            Revision(live.revision),
            Seq(live.seq),
            live.engine.input_modes(),
        );
        *cached = Some(captured.clone());
        captured
    }

    /// Dashboard cards need only a few tail lines, without screen cell composition.
    pub(crate) fn preview_tail(&self) -> Vec<String> {
        self.0.live().engine.screen_tail(3, 500)
    }

    /// 현재 평문 화면과 입력 모드를 `Screen` 셀 복제 없이 한 잠금 안에서 읽는다(OWE-944·OWE-946).
    pub(crate) fn screen_text_and_modes(&self) -> (String, krill_proto::term_modes::Modes) {
        let live = self.0.live();
        (live.engine.screen_text(), live.engine.input_modes())
    }

    /// Snapshot title and plain screen text for `krill agent explain`.
    pub(crate) fn title_and_screen(&self) -> (String, String) {
        let live = self.0.live();
        (live.engine.title().to_owned(), live.engine.screen_text())
    }

    /// Latest live OSC 7501 program status and its monotonic sequence.
    pub(crate) fn osc_status(&self) -> (u64, Option<crate::term::OscStatus>) {
        self.0.live().engine.osc_status()
    }

    /// Latest live OSC 7577 validated program resume argv and its monotonic sequence.
    pub(crate) fn osc_resume_argv(&self) -> (u64, Option<Vec<String>>) {
        self.0.live().engine.osc_resume_argv()
    }

    /// Coalesces `osc_status`, `osc_resume_argv`, and `evidence_since` under a single `live` lock
    /// for the background `agent-status` monitor tick.
    pub(crate) fn monitor_snapshot(
        &self,
        seen_osc_seq: u64,
        seen_resume_seq: u64,
        seen_evidence_rev: Option<u64>,
    ) -> MonitorSnapshot {
        let live = self.0.live();
        let (osc_seq, osc_raw) = live.engine.osc_status();
        let osc_status = (osc_seq != seen_osc_seq).then_some((osc_seq, osc_raw));
        let (resume_seq, resume_raw) = live.engine.osc_resume_argv();
        let osc_resume = (resume_seq != seen_resume_seq).then_some((resume_seq, resume_raw));
        let evidence = if seen_evidence_rev == Some(live.revision) {
            None
        } else {
            Some((
                live.engine.title().to_owned(),
                live.engine.screen_text(),
                live.revision,
            ))
        };
        MonitorSnapshot {
            osc_status,
            osc_resume,
            evidence,
        }
    }

    /// 보조 상태 감지용 제목·평문·revision. `seen`과 revision이 같으면 문자열화 없이 `None`이다.
    /// 제목·화면이 바뀌면 revision도 오르므로(출력·리사이즈) 캐시 무효화에 revision 하나로 충분하다.
    #[cfg(all(test, unix))]
    pub(crate) fn evidence_since(&self, seen: Option<u64>) -> Option<(String, String, u64)> {
        let live = self.0.live();
        if seen == Some(live.revision) {
            return None;
        }
        Some((
            live.engine.title().to_owned(),
            live.engine.screen_text(),
            live.revision,
        ))
    }

    /// Cell-aware idle composer check (dimmed placeholder prompts on Claude/Codex/Agy/Pi/OpenCode).
    pub(crate) fn is_idle_composer(&self, agent: &str) -> bool {
        let canonical = krill_proto::agent::canonical_id(agent);
        if !matches!(
            canonical,
            "claude" | "codex" | "agy" | "pi" | "opencode" | "opencode2"
        ) {
            return false;
        }
        let screen = self.0.live().engine.screen();
        matches!(
            crate::registry::prompt_delivery::composer_state(canonical, &screen),
            crate::registry::prompt_delivery::ComposerState::Empty
        )
    }

    /// 세션 셸의 현재 디렉터리: 프로세스 `pid`의 cwd, 읽지 못하면(Windows) 셸이 OSC 7·9;9로 알린 값.
    pub(crate) fn cwd(&self, pid: u32) -> Option<std::path::PathBuf> {
        crate::sys::current_directory(pid)
            .ok()
            .or_else(|| self.0.live().engine.cwd().map(std::path::Path::to_path_buf))
    }

    /// 전경 프로세스 그룹. PTY 소유권은 holder에 그대로 둔다.
    #[cfg_attr(
        windows,
        expect(
            clippy::unused_self,
            reason = "Windows has no PTY foreground process group"
        )
    )]
    pub(crate) fn foreground(&self) -> Option<u32> {
        #[cfg(unix)]
        return crate::sys::tcgetpgrp(self.0.master.as_fd());
        #[cfg(windows)]
        None
    }

    /// CLI 화면과 원본 위치를 한 잠금 안에서 뜬다.
    pub fn capture_cli(
        &self,
        format: krill_proto::control::CaptureFormat,
    ) -> io::Result<(Seq, Vec<u8>)> {
        let live = self.0.live();
        let bytes = live.engine.capture_cli(format)?;
        let rewind = u64::try_from(live.engine.capture_rewind()).unwrap_or(u64::MAX);
        let seq = Seq(live.seq.saturating_sub(rewind));
        drop(live);
        // guarded() advances live.seq before recorder.append()/publish(). Do not hand a raw
        // subscriber a future position while that same-daemon publish is still in flight.
        self.wait(|p| p.end >= seq.0 || p.closed);
        Ok((seq, bytes))
    }

    /// Capture hot scrollback + viewport with `Flags::WRAPLINE` soft-wrap unwrapping.
    pub fn capture_unwrapped(&self, max_lines: usize) -> (Seq, Vec<u8>, bool) {
        let live = self.0.live();
        let (bytes, truncated) = live.engine.capture_unwrapped(max_lines);
        let rewind = u64::try_from(live.engine.capture_rewind()).unwrap_or(u64::MAX);
        let seq = Seq(live.seq.saturating_sub(rewind));
        drop(live);
        self.wait(|p| p.end >= seq.0 || p.closed);
        (seq, bytes, truncated)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn lock_live_for_test(&self) -> impl Drop + '_ {
        self.0.live()
    }

    /// PTY와 에뮬레이터를 함께 바꾸고 화면 구독자를 깨운다.
    /// 거대 크기는 와이어 상한으로 자른다(K-01). PTY만 키우면 엔진과 어긋나
    /// 프로그램 줄바꿈이 화면과 달라지므로 둘 다 같은 값으로 둔다.
    pub fn resize(&self, size: WinSize) -> io::Result<()> {
        self.resize_with(size, Engine::resize)
    }

    fn resize_with(
        &self,
        size: WinSize,
        resize: impl FnOnce(&mut Engine, WinSize),
    ) -> io::Result<()> {
        let size = crate::term::clamp_size(size);
        let mut live = self.0.live();
        #[cfg(unix)]
        pty::resize(&self.0.master, size)?;
        #[cfg(windows)]
        if live.size != size {
            windows::resize(&self.0, size)?;
        }
        // OS가 바뀐 뒤에는 panic 복구도 같은 크기와 기록 이벤트를 사용해야 한다.
        live.size = size;
        live.resized = Some(size);
        let resized = live.update_engine(|engine| resize(engine, size));
        live.revision = live.revision.wrapping_add(1);
        let revision = live.revision;
        drop(live);
        self.0.publish(&[], revision, false);
        resized.ok_or_else(|| io::Error::other("terminal engine panicked during resize"))
    }

    /// 핫 스크롤백 행 수와, 아래에서 `skip`행 위부터 위로 최대 `count`행(오래된 행부터).
    pub fn history(&self, skip: usize, count: usize) -> (usize, Vec<Vec<Cell>>) {
        self.0.live().engine.history_rows(skip, count)
    }

    /// 핫 스크롤백을 비우고 콜드 세그먼트의 스크롤백 기준선(`seq`)을 기록한다(OWE-873b).
    /// 보이는 화면·세션·PTY는 건드리지 않는다.
    pub fn clear_scrollback(&self) -> u64 {
        self.clear_scrollback_with(Engine::release_history)
    }

    fn clear_scrollback_with(&self, clear: impl FnOnce(&mut Engine)) -> u64 {
        let _history = lock(&self.0.history_access);
        let (seq, recovered) = {
            let mut live = self.0.live();
            live.history_epoch = live.history_epoch.wrapping_add(1);
            let recovered = live.update_engine(clear).is_none().then_some(live.revision);
            *lock(&self.0.capture) = None;
            (live.seq, recovered)
        };
        if let Some(revision) = recovered {
            self.0.publish(&[], revision, false);
        }
        // guarded()가 live.seq를 먼저 올린 뒤 recorder.append()와 publish()를 부르므로
        // 지운 시점 seq까지의 기록이 디스크에 안착할 때까지 기다린 뒤 기준선을 남긴다.
        self.wait(|p| p.end >= seq || p.closed);
        if let Some(store) = &self.0.store {
            store.clear_scrollback(self.0.id, seq);
        }
        seq
    }

    /// 입력은 보내지 않고 화면만 지운 뒤 구독자에게 새 revision을 알린다.
    pub fn clear_viewport(&self) -> bool {
        self.clear_viewport_with(Engine::clear_viewport)
    }

    fn clear_viewport_with(&self, clear: impl FnOnce(&mut Engine)) -> bool {
        let _history = lock(&self.0.history_access);
        let (seq, revision, cleared) = {
            let mut live = self.0.live();
            live.history_epoch = live.history_epoch.wrapping_add(1);
            let cleared = live.update_engine(clear).is_some();
            if cleared {
                live.revision = live.revision.wrapping_add(1);
            }
            *lock(&self.0.capture) = None;
            (live.seq, live.revision, cleared)
        };
        if cleared {
            self.wait(|p| p.end >= seq || p.closed);
            if let Some(store) = &self.0.store {
                store.clear_scrollback(self.0.id, seq);
            }
        }
        self.0.publish(&[], revision, false);
        cleared
    }

    /// 디스크 저장소(콜드 페이지·링 밖 원본). 기록하지 않는 세션이면 `None`.
    pub fn store(&self) -> Option<&Arc<Store>> {
        self.0.store.as_ref()
    }

    /// 지금 상태.
    pub fn pulse(&self) -> Pulse {
        let out = lock(&self.0.out);
        Pulse {
            revision: out.revision,
            end: out.end,
            closed: out.closed,
        }
    }

    /// `ready`가 참이 될 때까지 기다린다. 다른 스레드가 `ready`가 보는 값을 바꾸면 [`Tap::wake`]를 불러야 한다.
    /// 기록 전에 먼저 알린 revision에는 깨지 않는다(원본 발행 때 본다). 화면은 [`Tap::wait_screen`].
    pub fn wait(&self, ready: impl Fn(&Pulse) -> bool) -> Pulse {
        self.wait_on(&self.0.changed, ready)
    }

    /// 화면 구독자용 [`Tap::wait`]: revision·종료·[`Tap::wake`]에 깨고, 원본 `end`만 바뀐 발행에는 깨지 않는다.
    pub(crate) fn wait_screen(&self, ready: impl Fn(&Pulse) -> bool) -> Pulse {
        self.wait_on(&self.0.shown, ready)
    }

    fn wait_on(&self, changed: &Condvar, ready: impl Fn(&Pulse) -> bool) -> Pulse {
        let mut out = lock(&self.0.out);
        loop {
            let p = Pulse {
                revision: out.revision,
                end: out.end,
                closed: out.closed,
            };
            let generation = out.generation;
            // 조건이 화면 조회나 복구 발행을 해도 out에 재진입하지 않는다.
            drop(out);
            if ready(&p) {
                return p;
            }
            out = lock(&self.0.out);
            if out.generation == generation {
                out = changed.wait(out).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// [`Tap::wait`]에 상한 시간을 둔다. 기한이 지나면 그 시점의 [`Pulse`]를 돌려준다.
    pub(crate) fn wait_timeout(&self, timeout: Duration, ready: impl Fn(&Pulse) -> bool) -> Pulse {
        let deadline = Instant::now() + timeout;
        let mut out = lock(&self.0.out);
        loop {
            let p = Pulse {
                revision: out.revision,
                end: out.end,
                closed: out.closed,
            };
            let generation = out.generation;
            drop(out);
            if ready(&p) {
                return p;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return p;
            }
            out = lock(&self.0.out);
            if out.generation == generation {
                out = self
                    .0
                    .changed
                    .wait_timeout(out, remaining)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }

    /// [`Tap::wait`] 중인 스레드를 모두 깨운다(조건을 다시 본다).
    pub fn wake(&self) {
        let mut out = lock(&self.0.out);
        out.generation = out.generation.wrapping_add(1);
        drop(out);
        self.0.changed.notify_all();
        self.0.shown.notify_all();
    }

    /// 엔진이 받은 원본 끝. 기록 중인 묶음만큼 [`Pulse::end`]보다 앞설 수 있다.
    pub(crate) fn fed(&self) -> u64 {
        self.0.live().seq
    }

    /// 원본 `pos`부터 최대 `max`바이트를 링에서 꺼낸다.
    pub fn read(&self, pos: u64, max: usize) -> Read {
        let out = lock(&self.0.out);
        let start = out.end - out.ring.len() as u64;
        if pos < start {
            return Read::Disk { to: start };
        }
        if pos >= out.end {
            return Read::Idle(Pulse {
                revision: out.revision,
                end: out.end,
                closed: out.closed,
            });
        }
        let skip = usize::try_from(pos - start).unwrap_or(usize::MAX);
        Read::Bytes(out.ring.iter().skip(skip).take(max).copied().collect())
    }

    /// 사용자 입력을 PTY에 다 쓴다(MK-026). 다른 입력과는 프레임 단위로, 질의 응답과는 `write` 한 번 단위로(엔진 잠금)
    /// 섞이지 않는다. 입력 큐가 차면(에이전트가 stdin을 안 읽음, EAGAIN) 엔진 잠금을 놓고 쓸 수 있을 때까지 기다린다.
    /// 리더는 막지 않는다. `peer`는 입력을 보낸 연결이다: 잠금·쓰기 대기 중 상대가 닫으면 남은 본문을 버린다.
    /// 열린 bracketed paste는 종료 표지만 보충한다(프레임 사이의 끊김도 연결 정리 시 처리).
    ///
    /// # Errors
    /// 세션이 끝났거나, `peer`가 닫혔거나, PTY 쓰기가 실패했다(입력 일부만 썼을 수 있다).
    // ponytail: 자식이 stdin을 영영 안 읽으면 붙여넣기 종료 표지를 보충하는 스레드는 세션이 닫힐 때까지 기다린다.
    // 엔진·연결 장부는 잠그지 않으며 다른 입력 대기자는 HUP으로 취소할 수 있다. 세션 쓰기 큐가 생기면 그리로 옮긴다.
    pub fn write_input(&self, bytes: &[u8], peer: Option<BorrowedFd<'_>>) -> io::Result<()> {
        input::write_input(self, bytes, peer)
    }

    /// Interactive human input path (Attach stream / direct terminal UI). Records
    /// `last_human_input_ns` unless `bytes` is a mouse/focus/terminal report.
    pub fn write_human_input(&self, bytes: &[u8], peer: Option<BorrowedFd<'_>>) -> io::Result<()> {
        input::write_human_input(self, bytes, peer)
    }

    /// Writes `bytes` only if `last_input_ns` still equals `expected_last_input_ns` and no
    /// bracketed paste is open. Returns `Ok(Some(new_last_input_ns))` when written, or `Ok(None)`
    /// if newer input arrived first.
    pub(crate) fn write_input_if_untouched(
        &self,
        bytes: &[u8],
        expected_last_input_ns: u64,
    ) -> io::Result<Option<u64>> {
        input::write_input_if_untouched(self, bytes, expected_last_input_ns)
    }

    /// Acquires the per-session composer/prompt turn serialization lock.
    ///
    /// Lock ordering invariant: ALWAYS acquire OUTSIDE `input -> clients -> live`.
    pub(crate) fn lock_composer_turn(&self) -> MutexGuard<'_, ()> {
        lock(&self.0.composer_turn)
    }

    pub(crate) fn write_interrupt(
        &self,
        bytes: &[u8],
        still_working: impl FnOnce() -> bool,
    ) -> io::Result<bool> {
        input::write_interrupt(self, bytes, still_working)
    }

    pub(crate) fn guarded_command(
        &self,
        revision: u64,
        command: &[u8],
        accepts: impl Fn(&Screen, bool) -> bool,
    ) -> io::Result<()> {
        input::guarded_command(self, revision, command, accepts)
    }

    /// [`Self::guarded_command`] for a turn in progress, whose output never settles.
    pub(crate) fn streaming_command(
        &self,
        command: &[u8],
        accepts: impl Fn(&Screen, bool) -> bool,
    ) -> io::Result<()> {
        input::streaming_command(self, command, accepts)
    }

    pub(crate) fn guarded_enter(&self, accepts: impl Fn(&Screen) -> bool) -> io::Result<bool> {
        input::guarded_enter(self, accepts)
    }

    /// 입력 연결이 프레임 사이에서 닫혀도 열린 붙여넣기의 종료 표지를 보충한다.
    pub(crate) fn finish_input(&self) {
        input::finish_input(self);
    }

    /// 원본 `[from, to)`를 디스크에서 꺼낸다. 기록하지 않는 세션이면 통째로 Gap.
    pub fn disk(
        &self,
        from: u64,
        to: u64,
        each: impl FnMut(Piece) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(store) = &self.0.store {
            return store.raw(self.0.id, from, to, each);
        }
        let mut each = each;
        each(Piece::Gap {
            seq: from,
            len: to.saturating_sub(from),
        })
    }
}

/// 기존 장부의 관대한 잠금 정책. 호출자가 unwind 뒤 불변식을 보장해야 한다.
/// 엔진은 `Shared::live`로 재생성하고, 입력·역할 장부는 poison이면 작업을 거부한다.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 엔진 호출 하나를 격리하고, 나온 질의 응답을 PTY에 쓴다. panic하면 엔진을 현재 크기로
/// 새로 만들고 `false`. 어느 쪽이든 화면이 바뀌었을 수 있으니 revision을 올리고 원본 끝을
/// `fed`만큼 민다. 새 revision과, 원본을 넣었으면 그 앞에 엔진에 적용된 아직 기록하지 않은
/// 창 크기를 돌려준다(같은 잠금 안에서 꺼내 기록 순서 = 엔진 순서).
fn guarded(
    shared: &Shared,
    fed: usize,
    f: impl FnOnce(&mut Engine) -> String,
) -> (bool, u64, Option<WinSize>) {
    let mut live = shared.live();
    let mut resized = None;
    if fed > 0 {
        live.last_output = Instant::now();
        resized = live.resized.take();
    }
    let ok = if let Some(reply) = live.update_engine(f) {
        write_reply(shared, reply.as_bytes());
        true
    } else {
        // 복구 엔진은 현재 크기·강등 여부로 생성하며 원본은 기존 Gap 경로로 남긴다.
        false
    };
    live.revision += 1;
    live.seq += fed as u64;
    (ok, live.revision, resized)
}

/// krilld 재기동(업그레이드·크래시) 뒤 디스크 마지막 세그먼트로 화면과 핫 스크롤백을 되살린다(ARCHITECTURE §4.2,
/// MK-062). 기록 끝이 세션 seq와 같을 때만 쓴다. 읽기는 그 뒤에 시작하므로 그동안의 출력은 커널 PTY 버퍼에서 기다린다.
/// 남아 있는 연속 세그먼트를 시작점까지 재생하므로 비용은 그 원본 길이에 비례한다(K-18).
/// 실패·panic이면 빈 화면으로 시작한다.
// ponytail: 앞 원본이 GC된 경우 남은 첫 세그먼트의 ANSI 키프레임으로 근사 복원한다.
// 엔진 전체 상태 키프레임이 생기면 앞 세그먼트 재생 없이 복원할 수 있다.
fn rebuild(shared: &Shared, rec: &Recorder, size: WinSize) {
    let end = rec.seq();
    if end == 0 || shared.live().history_epoch > 0 {
        return; // 새 세션 또는 재구성 전 명시적 이력 지우기
    }
    let restored = panic::catch_unwind(AssertUnwindSafe(|| {
        let r = rec
            .store()
            .history(shared.id)
            .and_then(|h| h.restore())
            .ok()?;
        (r.end_seq == end).then(|| {
            let mut engine = r.into_engine();
            engine.resize(size);
            engine
        })
    }));
    let Ok(Some(mut engine)) = restored else {
        return;
    };
    let (rev, parked) = {
        let mut live = shared.live();
        if live.history_epoch > 0 {
            return;
        }
        let current_size = live.size;
        let parked = live.parked;
        let adjusted = panic::catch_unwind(AssertUnwindSafe(|| {
            if current_size != size {
                engine.resize(current_size);
            }
            if parked {
                engine.demote(&shared.look);
            }
            engine
        }));
        let Ok(engine) = adjusted else {
            return;
        };
        if parked {
            *lock(&shared.capture) = None;
        }
        live.engine = engine;
        live.revision = live.revision.wrapping_add(1);
        (live.revision, parked)
    };
    if parked {
        crate::alloc::purge();
    }
    shared.publish(&[], rev, false);
}

#[cfg(unix)]
type Source<'a> = BorrowedFd<'a>;
/// 리더 스레드가 소유하고 되돌리기 경합 때 새 워커로 바꾼다(`read_loop`가 끝나면 취소·join).
#[cfg(windows)]
type Source<'a> = &'a mut windows::Reader;

enum SessionRecorder {
    Async(AsyncRecorder),
    Sync(Box<Recorder>),
}

impl SessionRecorder {
    fn start(rec: Recorder, shared: &Arc<Shared>) -> Self {
        if !rec.store().recording() {
            return Self::Sync(Box::new(rec));
        }
        let weak = Arc::downgrade(shared);
        match AsyncRecorder::start(rec, move |gap| {
            if let Some(shared) = weak.upgrade() {
                lock(&shared.gaps).push(gap);
            }
        }) {
            Ok(async_rec) => Self::Async(async_rec),
            Err(rec) => Self::Sync(rec),
        }
    }

    fn idle_deadline(&self) -> Option<Instant> {
        match self {
            // The async worker owns IDLE_SEAL without waking the PTY reader thread.
            Self::Async(_) => None,
            Self::Sync(rec) => rec.idle_deadline(),
        }
    }

    fn needs_keyframe(&mut self) -> bool {
        match self {
            Self::Async(rec) => rec.needs_keyframe(),
            Self::Sync(rec) => rec.needs_keyframe(),
        }
    }

    fn seal(&mut self, shared: &Shared, resized: Option<WinSize>) {
        match self {
            Self::Async(rec) => rec.seal(resized),
            Self::Sync(rec) => {
                if let Some(size) = resized {
                    seal_sync_with_resize(shared, rec, size);
                } else {
                    seal(shared, rec);
                }
            }
        }
    }

    fn finish(self, shared: &Shared, resized: Option<WinSize>) {
        match self {
            Self::Async(rec) => rec.finish(resized),
            Self::Sync(mut rec) => {
                if let Some(size) = resized {
                    seal_sync_with_resize(shared, &mut rec, size);
                } else {
                    seal(shared, &mut rec);
                }
            }
        }
    }
}

fn read_loop(shared: &Arc<Shared>, source: Source<'_>, rec: Option<Recorder>) -> io::Result<()> {
    #[cfg(all(test, unix))]
    let cause_key = close_cause_key(shared);
    #[cfg(all(test, unix))]
    clear_close_cause(cause_key);
    let mut rec = rec.map(|r| SessionRecorder::start(r, shared));
    let look = &*shared.look;
    let mut buf = vec![0u8; BATCH];
    let mut seq = shared.live().seq;
    let mut errors = 0u32;
    loop {
        // Unix has not read ahead. Windows must drain the bounded pipe queue
        // through EOF after cancellation before sealing, or handover loses bytes.
        #[cfg(unix)]
        if HALTED.load(Ordering::SeqCst) {
            if let Some(r) = &mut rec {
                let resized = shared.live().resized.take();
                r.seal(shared, resized);
            }
            let mut unused = None;
            handoff::wait(shared, &mut unused);
            continue;
        }
        let (sync_at, quiesce_at) = {
            let live = shared.live();
            (live.engine.sync_deadline(), live.engine.quiesce_deadline())
        };
        let now = Instant::now();
        if sync_at.is_some_and(|at| at <= now) {
            let (_, rev, _) = guarded(shared, 0, |e| e.end_sync(Feed::Live, look));
            shared.publish(&[], rev, false);
            continue;
        }
        if quiesce_at.is_some_and(|at| at <= now) {
            // 화면은 그대로라 발행하지 않는다.
            let parked = {
                let mut live = shared.live();
                live.update_engine(Engine::trim);
                live.parked
            };
            shared.quiesce_ring(parked);
            crate::alloc::purge();
            continue;
        }
        let record_deadline = rec.as_ref().and_then(SessionRecorder::idle_deadline);
        let deadline = sync_at
            .into_iter()
            .chain(quiesce_at)
            .chain(record_deadline)
            .min();
        let timeout = deadline.map(|at| at.saturating_duration_since(Instant::now()));
        #[cfg(unix)]
        let ready = read_ready(
            #[cfg(test)]
            cause_key,
            &shared.master,
            source,
            &mut buf,
            timeout,
        );
        #[cfg(windows)]
        let ready = source.read(&mut buf, timeout);
        let Some(n) = (match ready {
            Ok(Some(0)) => {
                if record_deadline.is_some_and(|at| at <= Instant::now())
                    && let Some(SessionRecorder::Sync(recorder)) = rec.as_mut()
                {
                    seal(shared, recorder);
                }
                continue;
            }
            Ok(n) => n,
            Err(e) => {
                errors = errors.saturating_add(1);
                tracing::warn!(kind = ?e.kind(), consecutive = errors, "pty read failed; retrying");
                thread::sleep(backoff(errors));
                continue;
            }
        }) else {
            #[cfg(windows)]
            if source.cancelled() {
                // The queue is drained. Even if preparation already rolled back,
                // this canceled worker is not terminal EOF and must be replaced.
                if let Some(r) = &mut rec {
                    let resized = shared.live().resized.take();
                    r.seal(shared, resized);
                }
                let mut unused = None;
                handoff::wait(shared, &mut unused);
                match windows::Reader::start(&shared.master) {
                    Ok(reader) => *source = reader,
                    Err(error) => {
                        errors = errors.saturating_add(1);
                        tracing::warn!(kind = ?error.kind(), "pty reader resume failed; retrying");
                        thread::sleep(backoff(errors));
                    }
                }
                continue;
            }
            if let Some(r) = rec.take() {
                let resized = shared.live().resized.take();
                r.finish(shared, resized);
            }
            return Ok(());
        };
        errors = 0;
        let Some(bytes) = buf.get(..n) else { continue };
        let capture = rec.as_mut().is_some_and(SessionRecorder::needs_keyframe);
        let mut snapshot = None;
        let (ok, rev, resized) = guarded(shared, n, |e| {
            // resize와 같은 잠금 안에서 이번 원본을 feed하기 전 상태를 캡처한다.
            // 미완성 제어열·sync는 이전 세그먼트 워밍업에 맡긴다.
            if capture {
                if let Ok(Ok(bytes)) = panic::catch_unwind(AssertUnwindSafe(|| e.cold_keyframe())) {
                    snapshot = bytes;
                } else {
                    tracing::warn!("cold keyframe capture failed; continuing session");
                }
            }
            e.feed(bytes, Feed::Live, look)
        });
        shared.reveal(rev);
        // 엔진 호출은 `guarded`가 잡지만 기록·발행 panic은 여기서 잡는다. 이 묶음은
        // Gap으로 남기고 다음 묶음부터 계속 읽는다. 리더가 죽으면 PTY를 읽는 쪽이
        // 없어 세션 출력이 영구 정지한다(K-05).
        let is_sync = matches!(rec, Some(SessionRecorder::Sync(_)));
        let recorded = publish_batch(shared, seq, bytes, rev, || {
            #[cfg(test)]
            publish_tests::before_record(shared.id);
            if !ok {
                lock(&shared.gaps).push(Gap {
                    start: seq,
                    len: n as u64,
                });
            }
            match rec.as_mut() {
                Some(SessionRecorder::Async(r)) => {
                    r.record(seq, bytes, resized, snapshot);
                }
                Some(SessionRecorder::Sync(r)) => {
                    if let Some(size) = resized {
                        r.resize(size);
                    }
                    if let Some(snapshot) = snapshot {
                        r.keyframe(snapshot);
                    }
                    r.append(bytes);
                }
                None => {}
            }
        });
        if !recorded && is_sync {
            rec = match rec.take() {
                Some(SessionRecorder::Sync(recorder)) => {
                    // unwind 뒤의 인코더를 다시 쓰지 않는다. 디스크의 온전한 꼬리부터
                    // 새 기록기를 열고 빠진 seq를 Gap으로 넘긴다. 복구 실패도 PTY를 멈추지 않는다.
                    panic::catch_unwind(AssertUnwindSafe(|| {
                        let size = shared.live().size;
                        recorder.recover_after_panic(seq.saturating_add(n as u64), size)
                    }))
                    .ok()
                    .and_then(|result| {
                        if let Err(error) = &result {
                            tracing::warn!(kind = ?error.kind(), "recorder panic recovery failed");
                        }
                        result.ok()
                    })
                    .map(Box::new)
                    .map(SessionRecorder::Sync)
                }
                other => other,
            };
        }
        seq += n as u64;
    }
}

/// 기록(zstd·암호화·write)이 이보다 오래 걸리면 경고한다. 화면은 먼저 알리지만 원본 발행·다음 PTY 읽기는 그만큼 늦는다.
const SLOW_RECORD: Duration = Duration::from_millis(100);
/// 느린 기록 경고의 마지막 시각. 세션이 많아도 프로세스 전체에서 초당 한 줄만 남긴다.
static SLOW_RECORD_WARNED: Mutex<Option<Instant>> = Mutex::new(None);

/// `took`이 [`SLOW_RECORD`]를 넘었고 마지막 경고(`last`)에서 1초가 지났으면 `last`를 `now`로 바꾸고 `true`.
fn slow_record_due(last: &mut Option<Instant>, took: Duration, now: Instant) -> bool {
    let due = took > SLOW_RECORD
        && last.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1));
    if due {
        *last = Some(now);
    }
    due
}

/// 기록 panic이 화면·원본 발행에 미치는 영향을 한 경계에서 검사한다.
fn publish_batch(shared: &Shared, seq: u64, bytes: &[u8], rev: u64, record: impl FnOnce()) -> bool {
    let started = Instant::now();
    let recorded = panic::catch_unwind(AssertUnwindSafe(record)).is_ok();
    let took = started.elapsed();
    if took > SLOW_RECORD && slow_record_due(&mut lock(&SLOW_RECORD_WARNED), took, Instant::now()) {
        let took_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        tracing::warn!(
            took_ms,
            bytes = bytes.len(),
            "pty recording slow; raw publish waited"
        );
    }
    if !recorded {
        tracing::warn!("pty batch recording panicked; kept as gap");
        lock(&shared.gaps).push(Gap {
            start: seq,
            len: bytes.len() as u64,
        });
    }
    // 디스크 실패와 원본 링 발행은 독립이다. 발행을 건너뛰면 out.end가 live.seq보다
    // 영구히 뒤처져 capture/search가 기다리거나 원본 바이트 위치가 어긋난다.
    shared.publish(bytes, rev, false);
    recorded
}

/// PTY 읽기 오류 재시도 간격. 25ms부터 두 배로 최대 800ms(K-05). 영구 오류에도
/// 리더를 끝내지 않고(세션 출력 정지 방지) CPU를 쓰지 않는다.
fn backoff(consecutive: u32) -> Duration {
    Duration::from_millis(25 << consecutive.min(5))
}

/// 끝나기 전 남은 창 크기를 기록하고 봉인한다(콜드 복원이 마지막 크기로 그린다).
/// 봉인 중 panic해도 리더를 끝내지 않는다. 리더가 죽으면 PTY를 읽는 쪽이 없어진다(K-05).
fn seal(shared: &Shared, rec: &mut Recorder) {
    if panic::catch_unwind(AssertUnwindSafe(|| {
        if let Some(size) = shared.live().resized.take() {
            rec.resize(size);
        }
        rec.seal();
    }))
    .is_err()
    {
        tracing::warn!("pty seal panicked; continuing shutdown");
    }
}

fn seal_sync_with_resize(shared: &Shared, rec: &mut Recorder, size: WinSize) {
    if panic::catch_unwind(AssertUnwindSafe(|| {
        if let Some(latest) = shared.live().resized.take() {
            rec.resize(latest);
        } else {
            rec.resize(size);
        }
        rec.seal();
    }))
    .is_err()
    {
        tracing::warn!("pty seal panicked; continuing shutdown");
    }
}

#[cfg(all(test, unix))]
type CloseCauseKey = (SessionId, usize);

#[cfg(all(test, unix))]
static LAST_CLOSE_CAUSE: OnceLock<Mutex<std::collections::HashMap<CloseCauseKey, String>>> =
    OnceLock::new();

#[cfg(all(test, unix))]
fn close_cause_key(shared: &Arc<Shared>) -> CloseCauseKey {
    (shared.id, Arc::as_ptr(shared).addr())
}

#[cfg(all(test, unix))]
fn clear_close_cause(key: CloseCauseKey) {
    if let Some(map) = LAST_CLOSE_CAUSE.get() {
        lock(map).remove(&key);
    }
}

#[cfg(all(test, unix))]
fn record_close_cause(key: CloseCauseKey, cause: String) {
    let map = LAST_CLOSE_CAUSE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    lock(map).insert(key, cause);
}

#[cfg(all(test, unix))]
fn last_close_cause(key: CloseCauseKey) -> Option<String> {
    LAST_CLOSE_CAUSE
        .get()
        .and_then(|map| lock(map).get(&key).cloned())
}

#[cfg(unix)]
fn read_ready(
    #[cfg(test)] cause_key: CloseCauseKey,
    master: &OwnedFd,
    halt: BorrowedFd<'_>,
    buf: &mut [u8],
    timeout: Option<Duration>,
) -> io::Result<Option<usize>> {
    let timeout = timeout.and_then(|t| Timespec::try_from(t).ok());
    let mut fds = [
        PollFd::new(master, PollFlags::IN),
        PollFd::new(&halt, PollFlags::IN),
    ];
    match poll(&mut fds, timeout.as_ref()) {
        Ok(0) | Err(Errno::INTR) => Ok(Some(0)),
        Ok(_) if HALTED.load(Ordering::SeqCst) => Ok(Some(0)),
        Ok(_) => {
            #[cfg(test)]
            let revents = (fds[0].revents(), fds[1].revents());
            let res = read_batch(master, buf);
            #[cfg(test)]
            if matches!(res, Ok(None)) {
                record_close_cause(
                    cause_key,
                    format!(
                        "eof master_revents={:?} halt_revents={:?}",
                        revents.0, revents.1
                    ),
                );
            }
            res
        }
        Err(e) => Err(e.into()),
    }
}

/// 읽을 수 있게 된 master에서 한 묶음을 읽는다. `None`이면 EOF(슬레이브가 모두 닫힘).
#[cfg(unix)]
fn read_batch(master: &OwnedFd, buf: &mut [u8]) -> io::Result<Option<usize>> {
    let mut len = 0;
    let mut spin_until: Option<Instant> = None;
    while let Some(rest) = buf.get_mut(len..).filter(|r| !r.is_empty()) {
        match read(master, rest) {
            Ok(0) | Err(PTY_EOF) if len == 0 => return Ok(None),
            Ok(0) | Err(PTY_EOF) => break, // 남은 것부터 넣고 다음 바퀴에서 EOF
            Ok(n) => {
                len += n;
                if n < PTY_CHUNK {
                    break;
                }
                spin_until = Some(Instant::now() + SPIN);
            }
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => match spin_until {
                Some(until) if Instant::now() < until => std::hint::spin_loop(),
                _ => break,
            },
            // 읽은 게 있으면 그 묶음부터 처리하고 오류는 다음 바퀴에 다시 본다.
            // 바로 끝내면 PTY를 읽는 쪽이 없어 세션 출력이 영구 정지한다(K-05).
            Err(_) if len > 0 => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Some(len))
}

/// 질의 응답을 PTY 입력으로 쓴다. 리더를 멈추지 않으려고 기다리지 않는다.
#[cfg(unix)]
fn write_reply(shared: &Shared, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        match write(&shared.master, bytes) {
            Ok(n) if n > 0 => bytes = bytes.get(n..).unwrap_or_default(),
            Err(Errno::INTR) => {}
            // ponytail: 입력 큐가 가득하면(에이전트가 stdin을 안 읽음, EAGAIN) 남은 응답을 버린다. 응답은 질의당 수십
            // 바이트라 드물다. UI 입력 쓰기(MK-026)가 생기면 같은 세션 쓰기 큐로 보내 순서를 지키며 기다린다.
            Ok(_) | Err(_) => return,
        }
    }
}

/// 질의 응답을 writer 스레드 큐에 넣는다. 엔진 잠금 안에서 파이프를 기다리지 않는다(daemon-02); 큐가 차면
/// Unix의 EAGAIN 정책처럼 응답을 버린다.
#[cfg(windows)]
fn write_reply(shared: &Shared, bytes: &[u8]) {
    shared.writer.reply(bytes);
}

#[cfg(test)]
#[cfg(unix)]
#[path = "session/tests.rs"]
mod tests;

#[cfg(test)]
mod pause_tests;

#[cfg(test)]
mod publish_tests;

#[cfg(all(test, unix))]
mod async_recording_tests {
    use super::*;
    use crate::store::{Limits, Store, install_recorder_write_hook};
    use krill_proto::screen::{Attach, Stream, kind};
    use std::io::Write as _;
    use std::sync::mpsc;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("krill-async-rec-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    #[expect(clippy::unwrap_used, reason = "test helper")]
    fn pty_session(id: u64, store: &Arc<Store>) -> (Session, std::fs::File) {
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let mut mode = rustix::termios::tcgetattr(&pty.user).unwrap();
        mode.make_raw();
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &mode)
            .unwrap();
        let size = WinSize { cols: 80, rows: 24 };
        let session = Session::start(
            SessionId(id),
            pty.controller,
            size,
            Arc::new(Appearance::load(std::path::PathBuf::new())),
            Some(store.recorder(SessionId(id), size).unwrap()),
        )
        .unwrap();
        (session, std::fs::File::from(pty.user))
    }

    #[expect(clippy::unwrap_used, reason = "test helper")]
    fn attach_raw(tap: &Tap, from: Seq) -> krill_proto::os::net::UnixStream {
        let (client, server) = krill_proto::os::net::UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let tap = tap.clone();
        let session = tap.0.id;
        thread::spawn(move || {
            crate::attach::run_as(
                server,
                Attach {
                    session,
                    stream: Stream::Raw { from },
                },
                1,
                0,
                Some(tap),
                krill_proto::roles::Role::Observer,
                crate::attach::FRAME_MIN,
            )
        });
        assert_eq!(
            krill_proto::ipc::read_frame(&mut client.try_clone().unwrap())
                .unwrap()
                .unwrap()
                .0,
            kind::ATTACHED
        );
        client
    }

    #[test]
    fn slow_disk_recording_does_not_stall_raw_publish_and_cold_read_flushes() {
        let root = tmp("raw-fast");
        let store = Store::open(
            &root,
            Limits {
                seal_bytes: 32,
                ..Limits::default()
            },
        )
        .unwrap();
        let id = SessionId(9401);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let once = std::sync::atomic::AtomicBool::new(false);
        let hook = install_recorder_write_hook(id, move || {
            if !once.swap(true, Ordering::SeqCst) {
                entered_tx.send(()).ok();
                lock(&release_rx).recv().ok();
            }
        });

        let (session, mut output) = pty_session(id.0, &store);
        let tap = session.tap();
        let mut raw = attach_raw(&tap, Seq(0));

        let payload = b"hello-async-raw-publish\r\n";
        let started = Instant::now();
        output.write_all(payload).unwrap();

        // Worker is blocked on write_hook, yet raw stream + pulse advance without blocking.
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut got = Vec::new();
        while got.len() < payload.len() {
            let (k, body) = krill_proto::ipc::read_frame(&mut raw).unwrap().unwrap();
            if k == kind::OUTPUT {
                let (_, bytes) = krill_proto::screen::decode_output(k, &body).unwrap();
                got.extend_from_slice(bytes);
            }
        }
        assert_eq!(got, payload);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(tap.pulse().end >= payload.len() as u64);

        // Concurrent cold-read waits for queued disk writes cleanly once released.
        let store_reader = Arc::clone(&store);
        let (cold_tx, cold_rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let hist = store_reader.history(id).unwrap();
            let mut disk_bytes = Vec::new();
            store_reader
                .raw(id, 0, payload.len() as u64, |piece| {
                    if let Piece::Data { bytes, .. } = piece {
                        disk_bytes.extend_from_slice(&bytes);
                    }
                    Ok(())
                })
                .unwrap();
            cold_tx.send((hist.len(), disk_bytes)).unwrap();
        });
        assert!(cold_rx.recv_timeout(Duration::from_millis(80)).is_err());
        release_tx.send(()).unwrap();
        drop(hook);
        let (pages, disk_bytes) = cold_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(pages >= 1);
        assert_eq!(disk_bytes, payload);
        reader.join().unwrap();

        drop(raw);
        drop(output);
        session.wait().unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bounded_queue_folds_excess_into_gap_when_disk_stalls() {
        let root = tmp("bounded-overflow");
        let store = Store::open(&root, Limits::default()).unwrap();
        let id = SessionId(9402);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let once = std::sync::atomic::AtomicBool::new(false);
        let hook = install_recorder_write_hook(id, move || {
            if !once.swap(true, Ordering::SeqCst) {
                entered_tx.send(()).ok();
                lock(&release_rx).recv().ok();
            }
        });

        let (session, mut output) = pty_session(id.0, &store);
        let tap = session.tap();

        // Trigger the worker block on the first batch, then push well past MAX_ASYNC_QUEUE_BYTES (640 KiB).
        output.write_all(b"seed-stall").unwrap();
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let chunk = vec![b'A'; 16 * 1024];
        for _ in 0..64 {
            output.write_all(&chunk).unwrap();
        }
        let expected_end = 10 + 64 * chunk.len() as u64;
        let pulse = tap.wait_timeout(Duration::from_secs(5), |p| p.end >= expected_end);
        assert_eq!(pulse.end, expected_end, "PTY raw publish must not stall");

        release_tx.send(()).unwrap();
        drop(hook);
        // Drain the queued burst/drop span before testing normal tail recording after the stall.
        store.history(id).unwrap();
        output.write_all(b"tail-after-drain").unwrap();
        drop(output);
        session.wait().unwrap();

        let total = expected_end + b"tail-after-drain".len() as u64;
        let mut covered = 0u64;
        let mut saw_gap = false;
        let mut tail = Vec::new();
        store
            .raw(id, 0, total, |piece| {
                match piece {
                    Piece::Data { seq, bytes } => {
                        assert_eq!(seq, covered);
                        covered += bytes.len() as u64;
                        tail.extend_from_slice(&bytes);
                    }
                    Piece::Gap { seq, len } => {
                        assert_eq!(seq, covered);
                        covered += len;
                        if len > 0 {
                            saw_gap = true;
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(covered, total);
        assert!(saw_gap, "bounded overflow must emit a contiguous Gap");
        assert!(tail.ends_with(b"tail-after-drain"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn worker_panic_recovers_keeps_pty_alive_and_marks_gap() {
        let root = tmp("worker-panic");
        let store = Store::open(&root, Limits::default()).unwrap();
        let id = SessionId(9403);
        let arm_panic = Arc::new(AtomicBool::new(false));
        let hook_arm = Arc::clone(&arm_panic);
        let _hook = install_recorder_write_hook(id, move || {
            assert!(
                !hook_arm.swap(false, Ordering::SeqCst),
                "injected recorder disk panic"
            );
        });

        let (session, mut output) = pty_session(id.0, &store);
        let tap = session.tap();

        output.write_all(b"before-panic").unwrap();
        tap.wait(|p| p.end >= 12);
        // Flush batch 1 to disk so batch 2 is isolated as the panicking write.
        let _ = store.history(id).unwrap();

        arm_panic.store(true, Ordering::SeqCst);
        output.write_all(b"panic-batch!").unwrap();
        tap.wait(|p| p.end >= 24);
        let _ = store.history(id).unwrap();

        output.write_all(b"after-panic!").unwrap();
        tap.wait(|p| p.end >= 36);
        assert!(!session.is_closed());
        assert!(session.screen_text().contains("after-panic!"));

        let mut pieces = Vec::new();
        store
            .raw(id, 0, 36, |piece| {
                pieces.push(piece);
                Ok(())
            })
            .unwrap();
        assert!(
            pieces
                .iter()
                .any(|p| matches!(p, Piece::Data { bytes, .. } if bytes == b"before-panic"))
        );
        assert!(
            pieces
                .iter()
                .any(|p| matches!(p, Piece::Gap { seq: 12, len } if *len > 0)),
            "pieces={pieces:?}"
        );
        assert!(
            pieces
                .iter()
                .any(|p| matches!(p, Piece::Data { seq: 24, bytes } if bytes == b"after-panic!")),
            "pieces={pieces:?}"
        );

        drop(output);
        session.wait().unwrap();
        std::fs::remove_dir_all(&root).ok();
    }
}
