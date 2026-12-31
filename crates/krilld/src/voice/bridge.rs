//! Pipito Local Bridge v1 HTTP/1.1 클라이언트(`std::net::TcpStream` 전용).
//!
//! `bridge.json`을 짧은 TTL(5초)로 인메모리 캐시하고, 연결 실패·401/403·경로 변경 시
//! 즉시 무효화해 디스크에서 재읽기·1회 재시도한다(Pipito 재기동·포트 변경 감지 보존).
//! `Origin` 헤더를 절대 붙이지 않고 `Authorization: Bearer <token>`만 127.0.0.1로 전송한다.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use krill_proto::voice::VoiceConnectionStatus;
use serde::{Deserialize, Serialize};

const HEALTH_TIMEOUT: Duration = Duration::from_millis(800);
const WARM_TIMEOUT: Duration = Duration::from_millis(800);
const STREAM_START_TIMEOUT: Duration = Duration::from_secs(3);
const STREAM_FEED_TIMEOUT: Duration = Duration::from_secs(3);
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(20);
const LEARN_TIMEOUT: Duration = Duration::from_secs(3);
const DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_STREAM_ID_BYTES: usize = 128;
const BRIDGE_PATH_ENV: &str = "KRILL_PIPITO_BRIDGE_PATH";

/// Validates a voice streaming session identifier (`1..=128` safe ASCII token bytes)
/// to prevent HTTP header / CRLF injection into `X-Stream-Id`.
pub(crate) fn validate_stream_id(stream_id: &str) -> io::Result<&str> {
    if stream_id.is_empty()
        || stream_id.len() > MAX_STREAM_ID_BYTES
        || !stream_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid stream_id",
        ));
    }
    Ok(stream_id)
}

/// `bridge.json`에 기록된 PID가 OS 수준에서 명백히 종료됐는지 빠르게 확인한다(네트워크·서브프로세스 호출 없음).
/// `pid == 0`은 미기재로 간주해 `false`를 반환하고 실제 `/local/health` 프로브로 위임한다.
pub(crate) fn is_pid_definitely_dead(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return true;
        };
        let Some(pid) = rustix::process::Pid::from_raw(raw) else {
            return true;
        };
        matches!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        )
    }
    #[cfg(windows)]
    {
        match crate::sys::start_us(pid) {
            Ok(_) => false,
            Err(err) => err.kind() != io::ErrorKind::PermissionDenied,
        }
    }
}

fn is_valid_bridge_token(token: &str) -> bool {
    !token.trim().is_empty() && !token.bytes().any(|b| b.is_ascii_control())
}

#[derive(Debug, Clone, Deserialize)]
pub struct BridgeDiscovery {
    pub version: u32,
    #[serde(default)]
    pub pid: u32,
    pub port: u16,
    pub token: String,
    #[serde(default)]
    pub started_at_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HealthResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub engine_ready: bool,
    #[serde(default)]
    pub engine_error: Option<String>,
    #[serde(default)]
    pub refine_available: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TranscribePayload<'a> {
    pub audio_wav_b64: &'a str,
    pub refine: bool,
    pub mode: &'a str,
    pub target_lang: Option<&'a str>,
    pub vocab: &'a [String],
    pub surrounding: &'a str,
    pub app: &'a str,
    pub app_category: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamStartPayload<'a> {
    pub sample_rate: u32,
    pub refine: bool,
    pub mode: &'a str,
    pub target_lang: Option<&'a str>,
    pub vocab: &'a [String],
    pub surrounding: &'a str,
    pub app: &'a str,
    pub app_category: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StreamStartResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub stream_id: String,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TranscribeResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub silence: bool,
    #[serde(default)]
    pub raw: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub refined: bool,
    #[serde(default)]
    pub refine_error: Option<String>,
    #[serde(default)]
    pub asr_ms: u64,
    #[serde(default)]
    pub refine_ms: u64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LearnResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub learned: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    pub status: VoiceConnectionStatus,
    pub app_version: Option<String>,
    pub engine_ready: bool,
    pub engine_error: Option<String>,
    pub refine_available: bool,
}

#[derive(Debug, Clone)]
struct CachedDiscovery {
    path: PathBuf,
    info: BridgeDiscovery,
    cached_at: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct BridgeClient {
    override_path: Option<PathBuf>,
    discovery_cache: Arc<Mutex<Option<CachedDiscovery>>>,
}

fn same_endpoint(a: &BridgeDiscovery, b: &BridgeDiscovery) -> bool {
    a.pid == b.pid && a.port == b.port && a.started_at_ms == b.started_at_ms && a.token == b.token
}

fn should_retry_with_fresh_discovery(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotConnected
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::TimedOut
            | io::ErrorKind::PermissionDenied
    )
}

impl BridgeClient {
    #[must_use]
    pub fn new(override_path: Option<PathBuf>) -> Self {
        Self {
            override_path,
            discovery_cache: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn invalidate_cache(&self) {
        let mut guard = self
            .discovery_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    #[cfg(test)]
    pub(crate) fn has_cached_discovery(&self) -> bool {
        self.discovery_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn effective_override(&self) -> Option<PathBuf> {
        if let Some(path) = &self.override_path {
            return Some(path.clone());
        }
        std::env::var_os(BRIDGE_PATH_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    fn bridge_path(&self) -> Option<PathBuf> {
        if let Some(path) = self.effective_override() {
            return Some(path);
        }
        if cfg!(test) {
            // 단위 테스트가 호스트의 실제 Pipito 앱·bridge.json에 접속하지 않게 격리한다.
            return None;
        }
        default_bridge_path()
    }

    /// Pipito `bridge.json`이 존재하는지 가볍게 확인한다(네트워크·서브프로세스 호출 없음).
    #[must_use]
    pub fn is_installed(&self) -> bool {
        self.bridge_path().is_some_and(|path| path.is_file())
    }

    fn read_discovery_fresh(&self) -> io::Result<BridgeDiscovery> {
        let path = self
            .bridge_path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "bridge path unavailable"))?;
        let raw = fs::read_to_string(&path)?;
        let info: BridgeDiscovery = serde_json::from_str(&raw)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid bridge.json"))?;
        if info.version != 1 || info.port == 0 || !is_valid_bridge_token(&info.token) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported bridge.json schema",
            ));
        }
        let mut guard = self
            .discovery_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(CachedDiscovery {
            path,
            info: info.clone(),
            cached_at: Instant::now(),
        });
        Ok(info)
    }

    /// 짧은 TTL(5초) 캐시에서 `BridgeDiscovery`를 반환한다.
    /// 캐시 히트 시 디스크 open/read/JSON 파싱/`kill(pid, 0)` 호출을 완전히 생략한다.
    fn read_discovery_cached(&self) -> io::Result<(BridgeDiscovery, bool)> {
        let path = self
            .bridge_path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "bridge path unavailable"))?;
        {
            let mut guard = self
                .discovery_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.as_ref() {
                if cached.path == path && cached.cached_at.elapsed() < DISCOVERY_CACHE_TTL {
                    return Ok((cached.info.clone(), true));
                }
                if cached.path != path {
                    *guard = None;
                }
            }
        }
        self.read_discovery_fresh().map(|info| (info, false))
    }

    fn read_discovery(&self) -> io::Result<BridgeDiscovery> {
        self.read_discovery_fresh()
    }

    /// 캐시된 엔드포인트로 요청을 실행하고, 연결 실패·401/403이면 즉시 캐시를 무효화해
    /// 디스크에서 새로 읽어 엔드포인트가 바뀌었으면 1회 재시도한다.
    fn with_cached_discovery<T>(
        &self,
        op: impl Fn(&BridgeDiscovery) -> io::Result<T>,
    ) -> io::Result<T> {
        let (bridge, from_cache) = self.read_discovery_cached()?;
        match op(&bridge) {
            Ok(val) => Ok(val),
            Err(err) if from_cache && should_retry_with_fresh_discovery(&err) => {
                self.invalidate_cache();
                let fresh = self.read_discovery_fresh()?;
                if is_pid_definitely_dead(fresh.pid) {
                    self.invalidate_cache();
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "Pipito is not running",
                    ));
                }
                if same_endpoint(&bridge, &fresh) {
                    return Err(err);
                }
                op(&fresh)
            }
            Err(err) => {
                if should_retry_with_fresh_discovery(&err) {
                    self.invalidate_cache();
                }
                Err(err)
            }
        }
    }

    fn detect_installed(&self) -> bool {
        if let Some(override_path) = self.effective_override() {
            // 테스트 환경에서는 호스트의 실제 /Applications/Pipito.app을 보지 않고 지정 경로 존재 여부만 본다.
            return override_path.exists();
        }
        if cfg!(test) {
            return false;
        }
        if let Some(path) = default_bridge_path() {
            if path.exists() {
                return true;
            }
            if path.parent().is_some_and(Path::exists) {
                return true;
            }
        }
        pipito_app_installed()
    }

    /// `bridge.json`을 읽고 기록된 PID가 명백히 종료됐으면 네트워크 호출 없이 즉시 `None`을 반환한다.
    pub(crate) fn live_discovery(&self) -> Option<BridgeDiscovery> {
        let Ok(info) = self.read_discovery() else {
            self.invalidate_cache();
            return None;
        };
        if is_pid_definitely_dead(info.pid) {
            self.invalidate_cache();
            return None;
        }
        Some(info)
    }

    pub(crate) fn probe_discovery(bridge: &BridgeDiscovery) -> ProbeOutcome {
        match http_json_request(
            bridge,
            "GET",
            "/local/health",
            None,
            HEALTH_TIMEOUT,
            HEALTH_TIMEOUT,
        ) {
            Ok((200, body)) => match serde_json::from_slice::<HealthResponse>(&body) {
                Ok(resp) if resp.ok => ProbeOutcome {
                    status: if resp.engine_ready {
                        VoiceConnectionStatus::Ready
                    } else {
                        VoiceConnectionStatus::Loading
                    },
                    app_version: resp.app_version,
                    engine_ready: resp.engine_ready,
                    engine_error: resp.engine_error,
                    refine_available: resp.refine_available,
                },
                _ => ProbeOutcome {
                    status: VoiceConnectionStatus::NotRunning,
                    app_version: None,
                    engine_ready: false,
                    engine_error: Some("Invalid Pipito health response".to_owned()),
                    refine_available: false,
                },
            },
            _ => ProbeOutcome {
                status: VoiceConnectionStatus::NotRunning,
                app_version: None,
                engine_ready: false,
                engine_error: None,
                refine_available: false,
            },
        }
    }

    pub fn health(&self) -> ProbeOutcome {
        let Ok(bridge) = self.read_discovery() else {
            let status = if self.detect_installed() {
                VoiceConnectionStatus::NotRunning
            } else {
                VoiceConnectionStatus::NotInstalled
            };
            return ProbeOutcome {
                status,
                app_version: None,
                engine_ready: false,
                engine_error: None,
                refine_available: false,
            };
        };
        if is_pid_definitely_dead(bridge.pid) {
            self.invalidate_cache();
            return ProbeOutcome {
                status: VoiceConnectionStatus::NotRunning,
                app_version: None,
                engine_ready: false,
                engine_error: None,
                refine_available: false,
            };
        }
        Self::probe_discovery(&bridge)
    }

    pub fn warm(&self) -> io::Result<bool> {
        self.with_cached_discovery(|bridge| {
            let (status, body) = http_json_request(
                bridge,
                "POST",
                "/local/warm",
                Some(b"{}"),
                WARM_TIMEOUT,
                WARM_TIMEOUT,
            )?;
            if status == 401 || status == 403 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Pipito bridge token rejected",
                ));
            }
            if status != 200 {
                return Ok(false);
            }
            let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            Ok(parsed
                .get("ok")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false))
        })
    }

    pub fn transcribe(&self, payload: &TranscribePayload<'_>) -> io::Result<TranscribeResponse> {
        let bridge = self.read_discovery().map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                if self.detect_installed() {
                    "Pipito is not running"
                } else {
                    "Pipito is not installed"
                },
            )
        })?;
        if is_pid_definitely_dead(bridge.pid) {
            self.invalidate_cache();
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Pipito is not running",
            ));
        }
        let req_bytes = serde_json::to_vec(payload)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "serialize error"))?;
        let (status, body) = http_json_request(
            &bridge,
            "POST",
            "/local/transcribe",
            Some(&req_bytes),
            HEALTH_TIMEOUT,
            TRANSCRIBE_TIMEOUT,
        )?;
        decode_transcribe_response(status, &body)
    }

    pub fn stream_start(
        &self,
        payload: &StreamStartPayload<'_>,
    ) -> io::Result<StreamStartResponse> {
        let bridge = self.read_discovery().map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                if self.detect_installed() {
                    "Pipito is not running"
                } else {
                    "Pipito is not installed"
                },
            )
        })?;
        if is_pid_definitely_dead(bridge.pid) {
            self.invalidate_cache();
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Pipito is not running",
            ));
        }
        let req_bytes = serde_json::to_vec(payload)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "serialize error"))?;
        let (status, body) = http_json_request(
            &bridge,
            "POST",
            "/local/stream/start",
            Some(&req_bytes),
            HEALTH_TIMEOUT,
            STREAM_START_TIMEOUT,
        )?;
        if status == 404 || status == 405 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Pipito streaming endpoint unavailable",
            ));
        }
        if status == 401 || status == 403 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Pipito bridge token rejected",
            ));
        }
        let resp: StreamStartResponse = serde_json::from_slice(&body).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid Pipito stream start response (HTTP {status})"),
            )
        })?;
        if status != 200 || !resp.ok || resp.stream_id.trim().is_empty() {
            let msg = resp
                .error
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Pipito stream start failed (HTTP {status})"));
            return Err(io::Error::other(msg));
        }
        Ok(resp)
    }

    pub fn stream_feed(&self, stream_id: &str, pcm_s16le: &[u8]) -> io::Result<()> {
        let stream_id = validate_stream_id(stream_id)?;
        if pcm_s16le.is_empty() {
            return Ok(());
        }
        self.with_cached_discovery(|bridge| {
            let (status, _) = http_binary_stream_request(
                bridge,
                "/local/stream/feed",
                stream_id,
                pcm_s16le,
                HEALTH_TIMEOUT,
                STREAM_FEED_TIMEOUT,
            )?;
            if status == 200 {
                return Ok(());
            }
            if status == 401 || status == 403 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Pipito bridge token rejected",
                ));
            }
            if status == 404 {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Pipito stream expired",
                ));
            }
            Err(io::Error::other(format!(
                "Pipito stream feed failed (HTTP {status})"
            )))
        })
    }

    pub fn stream_finish(
        &self,
        stream_id: &str,
        tail_pcm_s16le: &[u8],
    ) -> io::Result<TranscribeResponse> {
        let stream_id = validate_stream_id(stream_id)?;
        self.with_cached_discovery(|bridge| {
            let (status, body) = http_binary_stream_request(
                bridge,
                "/local/stream/finish",
                stream_id,
                tail_pcm_s16le,
                HEALTH_TIMEOUT,
                TRANSCRIBE_TIMEOUT,
            )?;
            if status == 404 {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Pipito stream expired",
                ));
            }
            decode_transcribe_response(status, &body)
        })
    }

    pub fn stream_cancel(&self, stream_id: &str) -> io::Result<()> {
        let stream_id = validate_stream_id(stream_id)?;
        self.with_cached_discovery(|bridge| {
            let (status, _) = http_binary_stream_request(
                bridge,
                "/local/stream/cancel",
                stream_id,
                &[],
                HEALTH_TIMEOUT,
                WARM_TIMEOUT,
            )?;
            if status == 401 || status == 403 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Pipito bridge token rejected",
                ));
            }
            Ok(())
        })
    }

    pub fn learn(&self, before: &str, after: &str) -> io::Result<Vec<(String, String)>> {
        let bridge = self.read_discovery()?;
        let body = serde_json::json!({
            "before": before,
            "after": after,
            "app": "Krill",
        });
        let req_bytes = serde_json::to_vec(&body)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "serialize error"))?;
        let (status, resp_bytes) = http_json_request(
            &bridge,
            "POST",
            "/local/learn",
            Some(&req_bytes),
            HEALTH_TIMEOUT,
            LEARN_TIMEOUT,
        )?;
        if status != 200 {
            return Err(io::Error::other(format!(
                "Pipito learn failed (HTTP {status})"
            )));
        }
        let parsed: LearnResponse = serde_json::from_slice(&resp_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid learn response"))?;
        Ok(parsed.learned)
    }
}

fn default_bridge_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Pipito")
                .join("bridge.json"),
        )
    }
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("Pipito").join("bridge.json"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("Pipito").join("bridge.json"));
        }
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("Pipito")
                .join("bridge.json"),
        )
    }
}

fn pipito_app_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        if Path::new("/Applications/Pipito.app").exists() {
            return true;
        }
        if let Some(home) = std::env::var_os("HOME")
            && PathBuf::from(home)
                .join("Applications")
                .join("Pipito.app")
                .exists()
        {
            return true;
        }
        false
    }
    #[cfg(windows)]
    {
        for env_key in ["LOCALAPPDATA", "ProgramFiles"] {
            if let Some(base) = std::env::var_os(env_key)
                && PathBuf::from(base).join("Pipito").exists()
            {
                return true;
            }
        }
        false
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        false
    }
}

fn decode_transcribe_response(status: u16, body: &[u8]) -> io::Result<TranscribeResponse> {
    if status == 401 || status == 403 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Pipito bridge token rejected",
        ));
    }
    let resp: TranscribeResponse = serde_json::from_slice(body).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid Pipito transcribe response (HTTP {status})"),
        )
    })?;
    if status != 200 || !resp.ok {
        let msg = resp
            .error
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Pipito transcribe failed (HTTP {status})"));
        return Err(io::Error::other(msg));
    }
    Ok(resp)
}

fn http_json_request(
    bridge: &BridgeDiscovery,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    http_raw_request(
        bridge,
        method,
        path,
        body.map(|b| ("application/json", b)),
        None,
        connect_timeout,
        read_timeout,
    )
}

fn http_binary_stream_request(
    bridge: &BridgeDiscovery,
    path: &str,
    stream_id: &str,
    body: &[u8],
    connect_timeout: Duration,
    read_timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    http_raw_request(
        bridge,
        "POST",
        path,
        Some(("application/octet-stream", body)),
        Some(stream_id),
        connect_timeout,
        read_timeout,
    )
}

pub(crate) fn map_connect_error(err: io::Error) -> io::Error {
    if matches!(
        err.kind(),
        io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut
    ) {
        io::Error::new(io::ErrorKind::NotConnected, "Pipito is not running")
    } else {
        err
    }
}

fn http_raw_request(
    bridge: &BridgeDiscovery,
    method: &str,
    path: &str,
    body: Option<(&str, &[u8])>,
    stream_id: Option<&str>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    if !is_valid_bridge_token(&bridge.token) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid bridge token",
        ));
    }
    let validated_stream_id = match stream_id {
        Some(sid) => Some(validate_stream_id(sid)?),
        None => None,
    };

    let addr = SocketAddr::from(([127, 0, 0, 1], bridge.port));
    // Windows loopback retries SYN ~1-2s on a closed port before WSAECONNREFUSED, so an 800ms
    // connect timeout yields TimedOut instead of ConnectionRefused. Map connect-stage failures
    // here only, leaving post-connect read/write transcription timeouts untouched.
    let mut stream =
        TcpStream::connect_timeout(&addr, connect_timeout).map_err(map_connect_error)?;
    // Nagle + Delayed ACK (40~200ms) 차단.
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(read_timeout))?;
    stream.set_write_timeout(Some(read_timeout))?;

    // 주의: Origin 헤더를 절대 포함하지 않는다.
    let body_len = body.map_or(0, |(_, p)| p.len());
    let mut req_buf = Vec::with_capacity(256_usize.saturating_add(body_len));
    write!(
        req_buf,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n",
        bridge.port, bridge.token
    )?;
    if let Some(sid) = validated_stream_id {
        write!(req_buf, "X-Stream-Id: {sid}\r\n")?;
    }
    if let Some((content_type, payload)) = body {
        write!(
            req_buf,
            "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
            payload.len()
        )?;
    }
    req_buf.extend_from_slice(b"\r\n");
    if let Some((_, payload)) = body
        && !payload.is_empty()
    {
        req_buf.extend_from_slice(payload);
    }

    stream.write_all(&req_buf)?;
    stream.flush()?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len().saturating_add(n) > MAX_HTTP_RESPONSE_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "HTTP response exceeds size cap",
                    ));
                }
                if let Some(slice) = buf.get(..n) {
                    raw.extend_from_slice(slice);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> io::Result<(u16, Vec<u8>)> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP response"))?;
    let head_bytes = raw
        .get(..sep)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "header slice failed"))?;
    let body_bytes = raw
        .get(sep.saturating_add(4)..)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "body slice failed"))?;
    let head = std::str::from_utf8(head_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 HTTP header"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty HTTP status"))?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP status code"))?;

    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if key == "content-length" {
                content_length = val.parse::<usize>().ok();
            }
        }
    }

    let body = if chunked {
        decode_chunked(body_bytes)?
    } else if let Some(len) = content_length {
        body_bytes
            .get(..len.min(body_bytes.len()))
            .unwrap_or(body_bytes)
            .to_vec()
    } else {
        body_bytes.to_vec()
    };
    Ok((status_code, body))
}

fn decode_chunked(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_bytes = data
            .get(..pos)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "chunk size slice"))?;
        let size_str = std::str::from_utf8(size_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunk size utf8"))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunk size hex"))?;
        data = data.get(pos.saturating_add(2)..).unwrap_or(&[]);
        if size == 0 {
            break;
        }
        let chunk = data
            .get(..size)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "truncated chunk"))?;
        out.extend_from_slice(chunk);
        data = data.get(size.saturating_add(2)..).unwrap_or(&[]);
    }
    Ok(out)
}

/// 표준 RFC 4648 Base64 인코더(외부 의존성 없음).
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3).saturating_mul(4));
    for chunk in input.chunks(3) {
        let b0 = u32::from(*chunk.first().unwrap_or(&0));
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(
            *TABLE.get(((triple >> 18) & 0x3f) as usize).unwrap_or(&b'A'),
        ));
        out.push(char::from(
            *TABLE.get(((triple >> 12) & 0x3f) as usize).unwrap_or(&b'A'),
        ));
        if chunk.len() > 1 {
            out.push(char::from(
                *TABLE.get(((triple >> 6) & 0x3f) as usize).unwrap_or(&b'A'),
            ));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(
                *TABLE.get((triple & 0x3f) as usize).unwrap_or(&b'A'),
            ));
        } else {
            out.push('=');
        }
    }
    out
}

/// 표준 RFC 4648 Base64 디코더(공백 무시).
pub fn base64_decode(input: &str) -> io::Result<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for quad in clean.chunks(4) {
        let Some(&q0) = quad.first() else {
            break;
        };
        let Some(&q1) = quad.get(1) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid base64 length",
            ));
        };
        let v0 = val(q0).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64"))?;
        let v1 = val(q1).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64"))?;
        out.push((v0 << 2) | (v1 >> 4));
        if let Some(&q2) = quad.get(2)
            && q2 != b'='
        {
            let v2 =
                val(q2).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64"))?;
            out.push((v1 << 4) | (v2 >> 2));
            if let Some(&q3) = quad.get(3)
                && q3 != b'='
            {
                let v3 = val(q3)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad base64"))?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}
