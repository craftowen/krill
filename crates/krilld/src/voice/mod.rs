//! Krill + Pipito 로컬 음성 받아쓰기 서비스(`krilld`).
//!
//! - Pipito Local Bridge v1 클라이언트([`bridge`])
//! - 음성 설정·자동 학습 단어장 영구 저장소([`vocab`])
//! - 0ms 포커스 세션 경량 문맥 캐시([`context`])
//! - 멀티 청크 WAV 조립기(모바일 E2EE·데스크톱 IPC 1 MiB 프레임 한도 대응)

pub mod bridge;
pub mod context;
pub mod vocab;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::voice::{
    MAX_VOICE_AUDIO_CHUNK_BYTES, MAX_VOICE_TOTAL_CHUNKS, VoiceConfig, VoiceConfigPatch,
    VoiceConnectionStatus, VoiceFeedbackResult, VoiceReply, VoiceRequest, VoiceStatusInfo,
    VoiceTargetKind, VoiceTranscribeResult,
};

use bridge::{BridgeClient, BridgeDiscovery, StreamStartPayload, TranscribePayload, base64_encode};
use context::ContextCache;
use vocab::{VocabStore, now_unix_ms};

pub(crate) use bridge::validate_stream_id;

/// 동시 실행 가능한 비동기 음성 스트림 취소 스레드 상한.
const MAX_CONCURRENT_CANCEL_THREADS: usize = 4;
static ACTIVE_CANCEL_THREADS: AtomicUsize = AtomicUsize::new(0);

struct CancelThreadGuard(());

impl CancelThreadGuard {
    fn try_acquire() -> Option<Self> {
        let mut cur = ACTIVE_CANCEL_THREADS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_CONCURRENT_CANCEL_THREADS {
                return None;
            }
            match ACTIVE_CANCEL_THREADS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(())),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for CancelThreadGuard {
    fn drop(&mut self) {
        ACTIVE_CANCEL_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 청크 업로드 만료 시간.
const CHUNK_UPLOAD_TTL: Duration = Duration::from_secs(60);
/// 조립된 전체 WAV 상한(8 MiB ≒ 16kHz 16-bit 모노 약 4분).
const MAX_ASSEMBLED_WAV_BYTES: usize = 8 * 1024 * 1024;
/// 동시 진행 중인 미완료 청크 업로드 상한.
const MAX_PENDING_UPLOADS: usize = 8;
/// 일반 프롬프트 학습 디스크 플러시 간격(ms).
const AUTO_VOCAB_FLUSH_INTERVAL_MS: u64 = 5_000;
/// 모바일 스냅샷 등 핫 패스용 Pipito 준비 여부 캐시 TTL.
const READY_CACHE_TTL: Duration = Duration::from_secs(4);
/// 비동기 스트리밍 피드 파이프당 최대 대기 PCM 바이트(2 MiB ≒ 16kHz s16le 모노 ~65초).
const MAX_STREAM_PENDING_BYTES: usize = 2 * 1024 * 1024;
/// 동시 활성 스트리밍 피드 파이프 상한.
const MAX_ACTIVE_STREAMS: usize = 8;
/// 유휴 스트리밍 피드 파이프 자동 만료 시간.
const STREAM_PIPE_IDLE_TTL: Duration = Duration::from_secs(120);

#[derive(Debug)]
struct StreamPipeState {
    queue: VecDeque<Vec<u8>>,
    queued_bytes: usize,
    in_flight: bool,
    closing: bool,
    cancelled: bool,
    last_error: Option<(io::ErrorKind, String)>,
    last_activity: Instant,
}

#[derive(Debug)]
struct StreamPipe {
    state: Mutex<StreamPipeState>,
    cv: Condvar,
}

impl StreamPipe {
    fn new() -> Self {
        Self {
            state: Mutex::new(StreamPipeState {
                queue: VecDeque::new(),
                queued_bytes: 0,
                in_flight: false,
                closing: false,
                cancelled: false,
                last_error: None,
                last_activity: Instant::now(),
            }),
            cv: Condvar::new(),
        }
    }

    fn cancel(&self) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.cancelled = true;
        st.queue.clear();
        st.queued_bytes = 0;
        st.last_activity = Instant::now();
        self.cv.notify_all();
    }

    fn enqueue(&self, pcm: &[u8]) -> io::Result<()> {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((kind, msg)) = &st.last_error {
            return Err(io::Error::new(*kind, msg.clone()));
        }
        if st.cancelled || st.closing {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Pipito stream expired",
            ));
        }
        let next_bytes = st.queued_bytes.saturating_add(pcm.len());
        if next_bytes > MAX_STREAM_PENDING_BYTES {
            let msg = "voice stream feed buffer full";
            st.last_error = Some((io::ErrorKind::WouldBlock, msg.to_owned()));
            st.queue.clear();
            st.queued_bytes = 0;
            st.last_activity = Instant::now();
            self.cv.notify_all();
            return Err(io::Error::new(io::ErrorKind::WouldBlock, msg));
        }
        st.queued_bytes = next_bytes;
        st.queue.push_back(pcm.to_vec());
        st.last_activity = Instant::now();
        self.cv.notify_all();
        Ok(())
    }

    /// 종료 모드로 전환하고 진행 중 `in_flight` 1건만 대기한 뒤 대기 큐 + tail을 병합한다.
    fn finish_merge(&self, tail_pcm: &[u8]) -> io::Result<Vec<u8>> {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.closing = true;
        st.last_activity = Instant::now();
        self.cv.notify_all();
        while st.in_flight {
            st = self.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        if let Some((kind, msg)) = st.last_error.take() {
            return Err(io::Error::new(kind, msg));
        }
        if st.queue.is_empty() {
            return Ok(tail_pcm.to_vec());
        }
        let total = st.queued_bytes.saturating_add(tail_pcm.len());
        let mut merged = Vec::with_capacity(total);
        while let Some(chunk) = st.queue.pop_front() {
            merged.extend_from_slice(&chunk);
        }
        st.queued_bytes = 0;
        merged.extend_from_slice(tail_pcm);
        Ok(merged)
    }
}

fn remove_pipe_if_same(
    streams: &Mutex<HashMap<String, Arc<StreamPipe>>>,
    stream_id: &str,
    pipe: &Arc<StreamPipe>,
) {
    let mut map = streams.lock().unwrap_or_else(PoisonError::into_inner);
    if map.get(stream_id).is_some_and(|cur| Arc::ptr_eq(cur, pipe)) {
        map.remove(stream_id);
    }
}

fn run_stream_feed_worker(
    stream_id: &str,
    pipe: &Arc<StreamPipe>,
    streams: &Mutex<HashMap<String, Arc<StreamPipe>>>,
    bridge: &BridgeClient,
) {
    struct InFlightGuard(Arc<StreamPipe>);
    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            let mut st = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.in_flight {
                st.in_flight = false;
                self.0.cv.notify_all();
            }
        }
    }

    loop {
        let chunk = {
            let mut st = pipe.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if st.cancelled || st.closing || st.last_error.is_some() {
                    return;
                }
                if let Some(chunk) = st.queue.pop_front() {
                    st.queued_bytes = st.queued_bytes.saturating_sub(chunk.len());
                    st.in_flight = true;
                    st.last_activity = Instant::now();
                    break chunk;
                }
                let wait = STREAM_PIPE_IDLE_TTL.saturating_sub(st.last_activity.elapsed());
                if wait.is_zero() {
                    st.cancelled = true;
                    drop(st);
                    remove_pipe_if_same(streams, stream_id, pipe);
                    return;
                }
                let (next_st, _) = pipe
                    .cv
                    .wait_timeout(st, wait)
                    .unwrap_or_else(PoisonError::into_inner);
                st = next_st;
            }
        };

        let guard = InFlightGuard(Arc::clone(pipe));
        let res = bridge.stream_feed(stream_id, &chunk);
        {
            let mut st = pipe.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.in_flight = false;
            st.last_activity = Instant::now();
            if let Err(err) = res {
                st.last_error = Some((err.kind(), err.to_string()));
                st.queue.clear();
                st.queued_bytes = 0;
            }
            pipe.cv.notify_all();
        }
        drop(guard);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BridgeFingerprint {
    pid: u32,
    port: u16,
    started_at_ms: u64,
    token: String,
}

impl From<&BridgeDiscovery> for BridgeFingerprint {
    fn from(info: &BridgeDiscovery) -> Self {
        Self {
            pid: info.pid,
            port: info.port,
            started_at_ms: info.started_at_ms,
            token: info.token.clone(),
        }
    }
}

#[derive(Debug, Default)]
struct ReadinessCache {
    fingerprint: Option<BridgeFingerprint>,
    ready: bool,
    checked_at: Option<Instant>,
    in_flight: bool,
}

fn is_unavailable_io_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotConnected
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::TimedOut
    )
}

#[derive(Debug)]
struct PendingUpload {
    total: u16,
    chunks: Vec<Option<Vec<u8>>>,
    total_bytes: usize,
    created_at: Instant,
}

#[derive(Debug, Default)]
struct ChunkUploadStore {
    uploads: HashMap<String, PendingUpload>,
}

impl ChunkUploadStore {
    fn put(
        &mut self,
        upload_id: &str,
        chunk_index: u16,
        total_chunks: u16,
        data: Vec<u8>,
    ) -> io::Result<ChunkOutcome> {
        self.prune_expired();
        if total_chunks == 0 || total_chunks > MAX_VOICE_TOTAL_CHUNKS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid total_chunks",
            ));
        }
        if chunk_index >= total_chunks {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "chunk_index out of range",
            ));
        }
        if data.len() > MAX_VOICE_AUDIO_CHUNK_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "chunk exceeds byte limit",
            ));
        }
        if !self.uploads.contains_key(upload_id)
            && self.uploads.len() >= MAX_PENDING_UPLOADS
            && let Some(oldest) = self
                .uploads
                .iter()
                .min_by_key(|(_, u)| u.created_at)
                .map(|(k, _)| k.clone())
        {
            self.uploads.remove(&oldest);
        }
        let entry = self
            .uploads
            .entry(upload_id.to_owned())
            .or_insert_with(|| PendingUpload {
                total: total_chunks,
                chunks: vec![None; usize::from(total_chunks)],
                total_bytes: 0,
                created_at: Instant::now(),
            });
        if entry.total != total_chunks {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mismatched total_chunks",
            ));
        }
        let idx = usize::from(chunk_index);
        if let Some(slot) = entry.chunks.get_mut(idx) {
            let prev_len = slot.as_ref().map_or(0, Vec::len);
            let next_total = entry
                .total_bytes
                .saturating_sub(prev_len)
                .saturating_add(data.len());
            if next_total > MAX_ASSEMBLED_WAV_BYTES {
                self.uploads.remove(upload_id);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "assembled audio exceeds size limit",
                ));
            }
            entry.total_bytes = next_total;
            *slot = Some(data);
        }
        let received = u16::try_from(entry.chunks.iter().filter(|c| c.is_some()).count())
            .unwrap_or(total_chunks);
        if received < total_chunks {
            return Ok(ChunkOutcome::Pending {
                received,
                total: total_chunks,
            });
        }
        let completed = self
            .uploads
            .remove(upload_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "chunk upload disappeared"))?;
        let mut assembled = Vec::with_capacity(completed.total_bytes);
        for chunk in completed.chunks.into_iter().flatten() {
            assembled.extend_from_slice(&chunk);
        }
        Ok(ChunkOutcome::Complete(assembled))
    }

    fn prune_expired(&mut self) {
        let now = Instant::now();
        self.uploads
            .retain(|_, u| now.duration_since(u.created_at) < CHUNK_UPLOAD_TTL);
    }
}

enum ChunkOutcome {
    Pending { received: u16, total: u16 },
    Complete(Vec<u8>),
}

#[derive(Debug)]
pub struct TranscribeInput<'a> {
    pub audio_wav: Vec<u8>,
    /// 단일 프레임 모바일 RPC에서 이미 검증된 Base64 WAV 문자열을 이중 인코딩 없이 전달한다.
    pub audio_wav_b64: Option<String>,
    pub target_kind: Option<VoiceTargetKind>,
    pub target_id: Option<&'a str>,
    pub refine_override: Option<bool>,
    pub target_lang: Option<&'a str>,
    pub upload_id: Option<&'a str>,
    pub chunk_index: u16,
    pub total_chunks: u16,
}

#[derive(Debug)]
pub struct StreamStartInput<'a> {
    pub target_kind: Option<VoiceTargetKind>,
    pub target_id: Option<&'a str>,
    pub target_cwd: Option<PathBuf>,
    pub refine_override: Option<bool>,
    pub target_lang: Option<&'a str>,
    pub sample_rate: u32,
}

#[derive(Debug)]
pub struct VoiceService {
    bridge: BridgeClient,
    vocab: RwLock<VocabStore>,
    context: Arc<ContextCache>,
    uploads: Mutex<ChunkUploadStore>,
    readiness: Arc<Mutex<ReadinessCache>>,
    streams: Arc<Mutex<HashMap<String, Arc<StreamPipe>>>>,
    bootstrapped: AtomicBool,
}

impl VoiceService {
    #[must_use]
    pub fn new(state_dir: Option<&Path>) -> Self {
        Self::with_bridge_override(state_dir, None)
    }

    #[must_use]
    pub fn with_bridge_override(state_dir: Option<&Path>, bridge_path: Option<PathBuf>) -> Self {
        Self {
            bridge: BridgeClient::new(bridge_path),
            vocab: RwLock::new(VocabStore::load(state_dir)),
            context: Arc::new(ContextCache::new()),
            uploads: Mutex::new(ChunkUploadStore::default()),
            readiness: Arc::new(Mutex::new(ReadinessCache::default())),
            streams: Arc::new(Mutex::new(HashMap::new())),
            bootstrapped: AtomicBool::new(false),
        }
    }

    fn register_stream_pipe(&self, stream_id: &str) {
        let Ok(valid_id) = validate_stream_id(stream_id) else {
            return;
        };
        let pipe = Arc::new(StreamPipe::new());
        let evicted = {
            let mut map = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
            let mut to_cancel = Vec::new();
            map.retain(|_, existing| {
                let st = existing
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let alive = !st.cancelled
                    && !st.closing
                    && st.last_activity.elapsed() < STREAM_PIPE_IDLE_TTL;
                if !alive {
                    to_cancel.push(Arc::clone(existing));
                }
                alive
            });
            while map.len() >= MAX_ACTIVE_STREAMS {
                let oldest = map
                    .iter()
                    .min_by_key(|(_, existing)| {
                        existing
                            .state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .last_activity
                    })
                    .map(|(k, _)| k.clone());
                let Some(key) = oldest else {
                    break;
                };
                if let Some(old_pipe) = map.remove(&key) {
                    to_cancel.push(old_pipe);
                }
            }
            if let Some(prev) = map.insert(valid_id.to_owned(), Arc::clone(&pipe)) {
                to_cancel.push(prev);
            }
            to_cancel
        };
        for old in evicted {
            old.cancel();
        }

        let sid = valid_id.to_owned();
        let worker_pipe = Arc::clone(&pipe);
        let streams = Arc::clone(&self.streams);
        let bridge = self.bridge.clone();
        if thread::Builder::new()
            .name("krill-voice-feed".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || run_stream_feed_worker(&sid, &worker_pipe, &streams, &bridge))
            .is_err()
        {
            remove_pipe_if_same(&self.streams, valid_id, &pipe);
            pipe.cancel();
        }
    }

    /// 모바일 스냅샷 등 핫 패스용 비차단 Pipito 준비 여부 조회(`Ready`일 때만 `true`).
    ///
    /// - `bridge.json`이 없거나 PID가 종료됐으면 네트워크 호출 없이 즉시 `false`를 반환한다.
    /// - 캐시가 `READY_CACHE_TTL` 이내면 캐시된 값을 즉시 반환한다.
    /// - 캐시가 비었거나 만료됐으면 백그라운드 스레드에서 `/local/health`를 비동기 갱신하며 호출자를 막지 않는다.
    #[must_use]
    pub fn cached_is_ready(&self) -> bool {
        let Some(discovery) = self.bridge.live_discovery() else {
            self.invalidate_readiness();
            return false;
        };
        let fp = BridgeFingerprint::from(&discovery);
        let (result, should_spawn) = {
            let mut guard = self
                .readiness
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same_instance = guard.fingerprint.as_ref() == Some(&fp);
            if same_instance
                && guard
                    .checked_at
                    .is_some_and(|at| at.elapsed() < READY_CACHE_TTL)
            {
                return guard.ready;
            }
            if !same_instance {
                guard.ready = false;
                guard.checked_at = None;
            }
            let result = guard.ready;
            let should_spawn = if guard.in_flight {
                false
            } else {
                guard.in_flight = true;
                true
            };
            (result, should_spawn)
        };
        if should_spawn {
            self.spawn_readiness_probe(discovery, fp);
        }
        result
    }

    fn invalidate_readiness(&self) {
        let mut guard = self
            .readiness
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.fingerprint = None;
        guard.ready = false;
        guard.checked_at = None;
    }

    fn record_readiness(&self, fp: Option<BridgeFingerprint>, ready: bool) {
        let mut guard = self
            .readiness
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(fp) = fp {
            guard.fingerprint = Some(fp);
            guard.ready = ready;
            guard.checked_at = Some(Instant::now());
        } else {
            guard.fingerprint = None;
            guard.ready = false;
            guard.checked_at = None;
        }
    }

    fn spawn_readiness_probe(&self, discovery: BridgeDiscovery, fp: BridgeFingerprint) {
        struct InFlightReset(Arc<Mutex<ReadinessCache>>);
        impl Drop for InFlightReset {
            fn drop(&mut self) {
                let mut guard = self
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.in_flight = false;
            }
        }

        let readiness = Arc::clone(&self.readiness);
        let bridge = self.bridge.clone();
        let spawned = thread::Builder::new()
            .name("krill-voice-probe".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                let _reset = InFlightReset(Arc::clone(&readiness));
                let outcome = BridgeClient::probe_discovery(&discovery);
                let ready = outcome.status == VoiceConnectionStatus::Ready;
                let still_matches = bridge
                    .live_discovery()
                    .is_some_and(|cur| BridgeFingerprint::from(&cur) == fp);
                let mut guard = readiness
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if still_matches {
                    guard.fingerprint = Some(fp);
                    guard.ready = ready;
                    guard.checked_at = Some(Instant::now());
                } else {
                    guard.fingerprint = None;
                    guard.ready = false;
                    guard.checked_at = None;
                }
            });
        if spawned.is_err() {
            let mut guard = self
                .readiness
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.in_flight = false;
        }
    }

    /// Pipito 연결 상태와 Krill 음성 설정 요약을 반환한다.
    #[must_use]
    pub fn status(&self) -> VoiceStatusInfo {
        let discovery = self.bridge.live_discovery();
        let probe = match &discovery {
            Some(d) => BridgeClient::probe_discovery(d),
            None => self.bridge.health(),
        };
        let available = probe.status == VoiceConnectionStatus::Ready;
        self.record_readiness(discovery.as_ref().map(BridgeFingerprint::from), available);
        let (refine_enabled, vocab_count) = {
            let guard = self
                .vocab
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (guard.refine_enabled(), guard.vocab_count())
        };
        VoiceStatusInfo {
            available,
            status: probe.status,
            app_version: probe.app_version,
            engine_ready: probe.engine_ready,
            engine_error: probe.engine_error,
            refine_available: probe.refine_available,
            refine_enabled,
            vocab_count,
        }
    }

    /// 비차단 방식으로 Pipito `/local/warm`과 포커스 대상 Git 문맥 갱신을 트리거한다.
    pub fn warm(
        &self,
        target_kind: Option<VoiceTargetKind>,
        target_id: Option<&str>,
        target_cwd: Option<PathBuf>,
    ) -> bool {
        if let (Some(kind), Some(id)) = (target_kind, target_id) {
            self.context.schedule_git_refresh(kind, id, target_cwd);
        }
        let bridge = self.bridge.clone();
        thread::Builder::new()
            .name("krill-voice-warm".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                bridge.warm().ok();
            })
            .ok();
        true
    }

    #[must_use]
    pub fn config_get(&self) -> VoiceConfig {
        self.vocab
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config()
    }

    #[must_use]
    pub fn target_lang(&self) -> Option<String> {
        self.vocab
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .target_lang()
            .map(str::to_owned)
    }

    pub fn set_target_lang(&self, target_lang: Option<&str>) -> io::Result<Option<String>> {
        self.vocab
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_target_lang(target_lang)
    }

    pub fn config_set(&self, patch: VoiceConfigPatch) -> io::Result<VoiceConfig> {
        self.vocab
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .apply_patch(patch)
    }

    /// 단일 프레임 또는 멀티 청크 WAV를 받아 Pipito `/local/transcribe`로 전달한다.
    /// 문맥 조회와 단어장 병합은 메모리 캐시에서만 <1ms로 수행한다.
    pub fn transcribe(&self, input: TranscribeInput<'_>) -> io::Result<VoiceReply> {
        let TranscribeInput {
            audio_wav,
            audio_wav_b64,
            target_kind,
            target_id,
            refine_override,
            target_lang,
            upload_id,
            chunk_index,
            total_chunks,
        } = input;
        let audio_wav_b64 = if total_chunks > 1 {
            let uid = upload_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "upload_id required for chunked audio",
                    )
                })?;
            let outcome = self
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .put(uid, chunk_index, total_chunks, audio_wav)?;
            let wav_bytes = match outcome {
                ChunkOutcome::Pending { received, total } => {
                    return Ok(VoiceReply::ChunkAccepted {
                        upload_id: uid.to_owned(),
                        received,
                        total,
                    });
                }
                ChunkOutcome::Complete(assembled) => assembled,
            };
            if wav_bytes.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "empty audio payload",
                ));
            }
            if wav_bytes.len() > MAX_ASSEMBLED_WAV_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "audio exceeds size cap",
                ));
            }
            base64_encode(&wav_bytes)
        } else if let Some(b64) = audio_wav_b64.filter(|s| !s.trim().is_empty()) {
            let approx_bytes = b64.len() / 4 * 3;
            if approx_bytes > MAX_ASSEMBLED_WAV_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "audio exceeds size cap",
                ));
            }
            b64
        } else {
            if audio_wav.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "empty audio payload",
                ));
            }
            if audio_wav.len() > MAX_ASSEMBLED_WAV_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "audio exceeds size cap",
                ));
            }
            base64_encode(&audio_wav)
        };

        // 0ms 핫 패스: 메모리 캐시에서만 문맥 스냅샷 + 병합 단어장을 읽는다.
        let snapshot = self.context.snapshot(target_kind, target_id);
        let now_ms = now_unix_ms();
        let (refine, vocab, effective_target_lang) = {
            let guard = self
                .vocab
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let refine = refine_override.unwrap_or_else(|| guard.refine_enabled());
            let vocab = guard.merged_vocab(&snapshot.session_vocab, now_ms);
            let effective_lang = match target_lang {
                Some(raw) => vocab::normalize_target_lang(raw),
                None => guard.target_lang().map(str::to_owned),
            };
            (refine, vocab, effective_lang)
        };

        let payload = TranscribePayload {
            audio_wav_b64: &audio_wav_b64,
            refine,
            mode: "refine",
            target_lang: effective_target_lang.as_deref(),
            vocab: &vocab,
            surrounding: &snapshot.surrounding,
            app: "Krill",
            app_category: snapshot.app_category,
        };
        let resp = match self.bridge.transcribe(&payload) {
            Ok(resp) => resp,
            Err(err) => {
                if is_unavailable_io_error(&err) {
                    self.invalidate_readiness();
                }
                return Err(err);
            }
        };
        Ok(VoiceReply::Transcribed(VoiceTranscribeResult {
            silence: resp.silence,
            raw: resp.raw,
            text: resp.text,
            refined: resp.refined,
            refine_error: resp.refine_error,
            asr_ms: resp.asr_ms,
            refine_ms: resp.refine_ms,
        }))
    }

    /// Pipito 로컬 브리지 실시간 스트리밍 세션을 연다(`/local/stream/start`).
    pub fn stream_start(&self, input: StreamStartInput<'_>) -> io::Result<(String, bool)> {
        if let (Some(kind), Some(id)) = (input.target_kind, input.target_id) {
            self.context
                .schedule_git_refresh(kind, id, input.target_cwd);
        }
        let sample_rate = if (8_000..=96_000).contains(&input.sample_rate) {
            input.sample_rate
        } else {
            16_000
        };
        let snapshot = self.context.snapshot(input.target_kind, input.target_id);
        let now_ms = now_unix_ms();
        let (refine, vocab, effective_target_lang) = {
            let guard = self
                .vocab
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let refine = input
                .refine_override
                .unwrap_or_else(|| guard.refine_enabled());
            let vocab = guard.merged_vocab(&snapshot.session_vocab, now_ms);
            let effective_lang = match input.target_lang {
                Some(raw) => vocab::normalize_target_lang(raw),
                None => guard.target_lang().map(str::to_owned),
            };
            (refine, vocab, effective_lang)
        };
        let payload = StreamStartPayload {
            sample_rate,
            refine,
            mode: "refine",
            target_lang: effective_target_lang.as_deref(),
            vocab: &vocab,
            surrounding: &snapshot.surrounding,
            app: "Krill",
            app_category: snapshot.app_category,
        };
        let resp = match self.bridge.stream_start(&payload) {
            Ok(resp) => resp,
            Err(err) => {
                if is_unavailable_io_error(&err) {
                    self.invalidate_readiness();
                }
                return Err(err);
            }
        };
        self.register_stream_pipe(&resp.stream_id);
        Ok((resp.stream_id, resp.live))
    }

    /// 진행 중인 스트리밍 세션에 원시 s16le 모노 PCM 조각을 공급한다.
    /// 활성 `StreamPipe`가 있으면 순서 보장 큐에 넣고 즉시 반환(<0.1ms)한다.
    pub fn stream_feed(&self, stream_id: &str, pcm_s16le: &[u8]) -> io::Result<()> {
        let id = validate_stream_id(stream_id)?;
        if pcm_s16le.is_empty() {
            return Ok(());
        }
        let pipe = self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned();
        if let Some(pipe) = pipe {
            return pipe.enqueue(pcm_s16le);
        }
        let res = self.bridge.stream_feed(id, pcm_s16le);
        if let Err(err) = &res
            && is_unavailable_io_error(err)
        {
            self.invalidate_readiness();
        }
        res
    }

    /// 진행 중인 스트리밍 세션을 마무리하고 마지막 꼬리 PCM을 붙여 전사 결과를 받는다.
    /// 활성 `StreamPipe`가 있으면 진행 중 feed 1건만 대기한 뒤 대기 큐 + tail을 병합해 1회 전송한다.
    pub fn stream_finish(
        &self,
        stream_id: &str,
        tail_pcm_s16le: &[u8],
    ) -> io::Result<VoiceTranscribeResult> {
        let id = validate_stream_id(stream_id)?;
        let pipe = self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        let merged_owned;
        let payload = if let Some(pipe) = pipe {
            match pipe.finish_merge(tail_pcm_s16le) {
                Ok(merged) => {
                    merged_owned = merged;
                    merged_owned.as_slice()
                }
                Err(err) => {
                    if is_unavailable_io_error(&err) {
                        self.invalidate_readiness();
                    }
                    return Err(err);
                }
            }
        } else {
            tail_pcm_s16le
        };
        let resp = match self.bridge.stream_finish(id, payload) {
            Ok(resp) => resp,
            Err(err) => {
                if is_unavailable_io_error(&err) {
                    self.invalidate_readiness();
                }
                return Err(err);
            }
        };
        Ok(VoiceTranscribeResult {
            silence: resp.silence,
            raw: resp.raw,
            text: resp.text,
            refined: resp.refined,
            refine_error: resp.refine_error,
            asr_ms: resp.asr_ms,
            refine_ms: resp.refine_ms,
        })
    }

    /// 진행 중인 스트리밍 세션을 비차단으로 취소한다.
    pub fn stream_cancel(&self, stream_id: &str) -> io::Result<()> {
        let id = validate_stream_id(stream_id)?.to_owned();
        let pipe = self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        if let Some(pipe) = pipe {
            pipe.cancel();
        }
        let Some(guard) = CancelThreadGuard::try_acquire() else {
            return Ok(());
        };
        let bridge = self.bridge.clone();
        // `guard` moves into the closure and drops either if spawning fails or when the thread exits.
        thread::Builder::new()
            .name("krill-voice-cancel".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                let _guard = guard;
                bridge.stream_cancel(&id).ok();
            })
            .ok();
        Ok(())
    }

    /// 전송 전 수정 피드백을 즉시 `auto_vocab`에 반영하고 Pipito `/local/learn`에 비동기 전달한다.
    pub fn feedback(
        &self,
        before: &str,
        after: &str,
        _target_kind: Option<VoiceTargetKind>,
        _target_id: Option<&str>,
    ) -> VoiceFeedbackResult {
        let now_ms = now_unix_ms();
        let boosted = self
            .vocab
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .boost_corrections(before, after, now_ms);

        let before_owned = before.to_owned();
        let after_owned = after.to_owned();
        let bridge = self.bridge.clone();
        // 백그라운드로 Pipito `/local/learn` 호출(핫 패스 비차단).
        thread::Builder::new()
            .name("krill-voice-learn".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                bridge.learn(&before_owned, &after_owned).ok();
            })
            .ok();

        VoiceFeedbackResult {
            learned: Vec::new(),
            boosted,
        }
    }

    /// IPC `VoiceRequest` 처리 진입점.
    pub fn handle_request(
        &self,
        req: VoiceRequest,
        resolve_cwd: impl FnOnce(VoiceTargetKind, &str) -> Option<PathBuf>,
    ) -> VoiceReply {
        match req {
            VoiceRequest::Status => VoiceReply::Status(self.status()),
            VoiceRequest::Warm {
                target_kind,
                target_id,
            } => {
                let cwd = match (target_kind, target_id.as_deref()) {
                    (Some(kind), Some(id)) => resolve_cwd(kind, id),
                    _ => None,
                };
                VoiceReply::Warmed {
                    ok: self.warm(target_kind, target_id.as_deref(), cwd),
                }
            }
            VoiceRequest::Transcribe {
                audio_wav,
                target_kind,
                target_id,
                refine,
                upload_id,
                chunk_index,
                total_chunks,
            } => match self.transcribe(TranscribeInput {
                audio_wav,
                audio_wav_b64: None,
                target_kind,
                target_id: target_id.as_deref(),
                refine_override: refine,
                target_lang: None,
                upload_id: upload_id.as_deref(),
                chunk_index,
                total_chunks,
            }) {
                Ok(reply) => reply,
                Err(err) => VoiceReply::Error(err.to_string()),
            },
            VoiceRequest::Feedback {
                before,
                after,
                target_kind,
                target_id,
            } => VoiceReply::FeedbackRecorded(self.feedback(
                &before,
                &after,
                target_kind,
                target_id.as_deref(),
            )),
            VoiceRequest::ConfigGet => VoiceReply::Config(self.config_get()),
            VoiceRequest::ConfigSet(patch) => match self.config_set(patch) {
                Ok(cfg) => VoiceReply::Config(cfg),
                Err(err) => VoiceReply::Error(err.to_string()),
            },
            VoiceRequest::StreamStart {
                target_kind,
                target_id,
                refine,
                sample_rate,
            } => {
                let cwd = match (target_kind, target_id.as_deref()) {
                    (Some(kind), Some(id)) => resolve_cwd(kind, id),
                    _ => None,
                };
                match self.stream_start(StreamStartInput {
                    target_kind,
                    target_id: target_id.as_deref(),
                    target_cwd: cwd,
                    refine_override: refine,
                    target_lang: None,
                    sample_rate,
                }) {
                    Ok((stream_id, live)) => VoiceReply::StreamStarted { stream_id, live },
                    Err(err) => VoiceReply::Error(err.to_string()),
                }
            }
            VoiceRequest::StreamFeed {
                stream_id,
                pcm_s16le,
            } => match self.stream_feed(&stream_id, &pcm_s16le) {
                Ok(()) => VoiceReply::StreamFed,
                Err(err) => VoiceReply::Error(err.to_string()),
            },
            VoiceRequest::StreamFinish {
                stream_id,
                pcm_s16le,
            } => match self.stream_finish(&stream_id, &pcm_s16le) {
                Ok(res) => VoiceReply::Transcribed(res),
                Err(err) => VoiceReply::Error(err.to_string()),
            },
            VoiceRequest::StreamCancel { stream_id } => match self.stream_cancel(&stream_id) {
                Ok(()) => VoiceReply::StreamCancelled,
                Err(err) => VoiceReply::Error(err.to_string()),
            },
        }
    }

    /// 사용자가 프롬프트·메시지를 보낼 때 비차단 경로로 자동 단어장과 문맥 캐시를 갱신한다.
    pub fn observe_prompt(
        &self,
        kind: VoiceTargetKind,
        target_id: &str,
        text: &str,
        cwd: Option<PathBuf>,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.context
            .push_turn(kind, target_id, "user", trimmed, cwd.clone());
        if cwd.is_some() && self.bridge.is_installed() {
            self.context.schedule_git_refresh(kind, target_id, cwd);
        }
        let now_ms = now_unix_ms();
        let mut guard = self
            .vocab
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.learn_text(trimmed, 1, now_ms);
        guard.flush_if_due(now_ms, AUTO_VOCAB_FLUSH_INTERVAL_MS);
    }

    /// 폴링·대화 응답에서 최근 턴을 문맥 캐시에 반영한다(디스크 쓰기 없음).
    pub fn observe_turns(
        &self,
        kind: VoiceTargetKind,
        target_id: &str,
        turns: &[(String, String)],
        cwd: Option<PathBuf>,
    ) {
        self.context
            .replace_turns(kind, target_id, turns, cwd.clone());
        if cwd.is_some() && self.bridge.is_installed() {
            self.context.schedule_git_refresh(kind, target_id, cwd);
        }
    }

    /// 부트스트랩 시드가 이미 실행되었는지 반환한다.
    #[must_use]
    pub fn is_bootstrapped(&self) -> bool {
        self.bootstrapped.load(Ordering::Acquire)
    }

    /// 기동 시(또는 첫 접근 시) 1회만 백그라운드 부트스트랩 스캔으로 기존 프롬프트·레포·봇 이름을 시드한다.
    pub fn bootstrap_once(self: &Arc<Self>, prompts: Vec<String>, names: Vec<String>) {
        if self.bootstrapped.swap(true, Ordering::AcqRel) {
            return;
        }
        if prompts.is_empty() && names.is_empty() {
            return;
        }
        let service = Arc::clone(self);
        thread::Builder::new()
            .name("krill-voice-boot".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                let now_ms = now_unix_ms();
                let mut guard = service
                    .vocab
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for prompt in prompts.iter().take(200) {
                    guard.learn_text(prompt, 1, now_ms);
                }
                guard.record_tokens(&names, 2, now_ms);
                // Keep bootstrap strictly in-memory so a detached background thread never
                // creates files in state_dir concurrently with teardown/cleanup; persistence
                // runs synchronously on the next prompt flush, config update, or feedback.
            })
            .ok();
    }

    #[must_use]
    pub fn context_snapshot(
        &self,
        kind: Option<VoiceTargetKind>,
        id: Option<&str>,
    ) -> context::ContextSnapshot {
        self.context.snapshot(kind, id)
    }
}

impl Drop for VoiceService {
    fn drop(&mut self) {
        let pipes: Vec<Arc<StreamPipe>> = self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, pipe)| pipe)
            .collect();
        for pipe in pipes {
            pipe.cancel();
        }
    }
}

#[cfg(test)]
mod tests;
