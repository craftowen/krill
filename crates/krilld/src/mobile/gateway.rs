//! Lazy Exposure HTTP/WS 게이트웨이. 세션 상태는 보관하지 않고 기존 Registry로 1:1 전달한다.
mod relay_account;
use super::devices::{Devices, decode_hex, hex};
use super::e2ee::{Channel, Endpoint, invalid, random};
use super::{net, ws};
use crate::registry::Registry;
use crate::session::lock;
use krill_proto::ipc::{self, ServerHello};
use krill_proto::mobile::{ConnectMode, MobileReply, MobileRequest, NetworkInterface};
use krill_proto::os::net::UnixStream;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 미인증 연결 상한. 인증된 연결은 기기당 WS 2개(메인+터미널)라 별도 상한을 둔다.
/// 재연결 한 번에 경로 경쟁·예비 터미널·열린 터미널이 함께 인증하므로 `AUTH_TIMEOUT` 동안 이만큼 받는다.
pub(super) const MAX_PENDING: usize = 12;
pub(super) const MAX_CONNECTIONS: usize = 24;
const STACK: usize = 128 * 1024;
/// Worker stack for snapshot, account, and bot RPC threads (`mobile-ipc`, `mobile-rpc`,
/// and `mobile-feed`). Nested `serde_json` deserialization inside `BotsManager::dispatch_rpc`
/// can exceed 512 KiB in both debug and release builds on bot RPCs.
pub(super) const RPC_STACK: usize = 1024 * 1024;
pub(super) const TIMEOUT: Duration = Duration::from_secs(5);
/// 수락부터 인증 응답까지의 전체 예산(직접·릴레이 공통). 휴대폰은 앱 복귀 직후 셀룰러가 깨어나는 동안
/// 소켓 열기에만 4.6초가 걸린 적이 있어(실측 진단 이벤트) 5초로는 챌린지에 답할 시간이 남지 않았다.
/// 시간 초과는 실패 예산을 쓰지 않으며, PWA의 연결 단계 마감(20초)보다 짧다.
pub(super) const AUTH_TIMEOUT: Duration = Duration::from_secs(15);
/// 수락 스레드가 일이 없어도 깨어 reconcile(릴레이·Tailscale 감시)하는 최대 간격.
const RECONCILE: Duration = Duration::from_secs(5);
const NETWORK_RECHECK: Duration = Duration::from_secs(10);
/// Cloudflare·모바일 CGNAT은 양방향 무전송 WS를 끊는다. 20초 주기로 ping해 NAT 매핑을 유지하고,
/// 응답 없는 주기가 `IDLE_PINGS`번 이어지면(LTE 전환 등으로 죽은 연결) 닫는다.
const PING: Duration = Duration::from_secs(20);
const IDLE_PINGS: u8 = 3;
const SLEEP_JUMP: Duration = Duration::from_secs(5);
/// 페어링 요청이 릴레이 연결·Tailscale HTTPS 준비를 기다리는 최대 시간. 모바일 IPC 클라이언트 읽기
/// 타임아웃(60초)보다 짧다.
const MINT_WAIT: Duration = Duration::from_secs(45);
/// 사용자가 고른 연결 모드. 데몬을 재시작해도 Tunnel 기기가 다시 붙을 수 있게 남긴다.
const INTENT_FILE: &str = "mobile-gateway.json";
const MOBILE_ORIGIN: &str = "https://krill-mobile.pages.dev";
fn mobile_origin() -> String {
    std::env::var("KRILL_MOBILE_ORIGIN")
        .unwrap_or_else(|_| MOBILE_ORIGIN.into())
        .trim_end_matches('/')
        .to_owned()
}

#[derive(Debug)]
pub struct Gateway {
    pub(super) shared: Arc<Shared>,
    backend: super::pwa_rpc::Backend,
}
#[derive(Debug)]
pub(super) struct Shared {
    pub(super) state: Mutex<State>,
    changed: Condvar,
    waker: Arc<Waker>,
}
impl Shared {
    /// 상태 변경을 알린다. QR 대기(condvar)와 락 밖에서 poll 중인 수락 스레드를 함께 깨운다.
    pub(super) fn wake(&self) {
        self.changed.notify_all();
        self.waker.ring();
    }
}
struct RelayContext {
    shared: Weak<Shared>,
    registry: Weak<Registry>,
    hello: ServerHello,
}
impl std::fmt::Debug for RelayContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayContext").finish_non_exhaustive()
    }
}
/// 수락 스레드는 상태 락을 푼 채 리스너 복제 fd와 깨우기 소켓을 poll한다. 리스너를 닫는 쪽은
/// [`Waker::quiesce`]로 수락 스레드가 복제 fd를 놓을 때까지 기다려, 닫은 포트가 복제 fd로 계속
/// 열려 있지 않게 한다(Lazy Exposure). Windows는 condvar 50ms 대기를 유지한다.
#[derive(Debug)]
struct Waker {
    #[cfg(unix)]
    tx: std::os::unix::net::UnixStream,
    #[cfg(unix)]
    rx: std::os::unix::net::UnixStream,
    /// 수락 스레드가 리스너 복제 fd를 들고 poll 중이다.
    #[cfg(unix)]
    polling: Mutex<bool>,
    #[cfg(unix)]
    idle: Condvar,
}
impl Waker {
    #[cfg_attr(
        not(unix),
        expect(
            clippy::unnecessary_wraps,
            reason = "Windows는 깨우기 소켓 없이 condvar만 쓴다"
        )
    )]
    fn new() -> io::Result<Self> {
        #[cfg(unix)]
        {
            let (tx, rx) = std::os::unix::net::UnixStream::pair()?;
            tx.set_nonblocking(true)?;
            rx.set_nonblocking(true)?;
            Ok(Self {
                tx,
                rx,
                polling: Mutex::new(false),
                idle: Condvar::new(),
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }
    /// 버퍼가 차 있으면(WouldBlock) 이미 깨울 바이트가 남아 있으므로 버린다.
    #[cfg_attr(
        not(unix),
        expect(
            clippy::unused_self,
            reason = "Windows는 깨우기 소켓 없이 condvar만 쓴다"
        )
    )]
    fn ring(&self) {
        #[cfg(unix)]
        (&self.tx).write_all(&[1]).ok();
    }
    /// 상태 락을 쥔 채 리스너를 닫은 뒤 부른다. 수락 스레드는 poll을 끝낼 때 상태 락이 필요 없다.
    #[cfg_attr(
        not(unix),
        expect(
            clippy::unused_self,
            reason = "Windows는 깨우기 소켓 없이 condvar만 쓴다"
        )
    )]
    fn quiesce(&self) {
        #[cfg(unix)]
        {
            let mut polling = lock(&self.polling);
            if *polling {
                self.ring();
            }
            while *polling {
                polling = self
                    .idle
                    .wait(polling)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }
}
#[derive(Debug)]
pub(super) struct State {
    pub(super) devices: Devices,
    mode: ConnectMode,
    custom: Option<String>,
    /// QR 선택과 독립적으로 유지하는 Tailscale 백업 주소.
    tailscale_address: Option<String>,
    host_id: String,
    tailscale_enabled: bool,
    tailscale_serve: Option<super::tailscale_serve::Serve>,
    tailscale_failures: u32,
    last_tailscale_origin: Option<String>,
    interfaces: Vec<NetworkInterface>,
    local_ips: Vec<Ipv4Addr>,
    network_checked: Instant,
    selected: Option<SocketAddrV4>,
    listeners: Vec<TcpListener>,
    pub(super) connections: HashMap<u64, Connection>,
    pub(super) next: u64,
    pub(super) stopped: bool,
    pub(super) relay: Option<super::relay::RelayClient>,
    relay_ctx: Option<RelayContext>,
    saved_port: Option<u16>,
    pub(super) publication: super::relay::Publication,
    dir: Option<PathBuf>,
    pub(super) account: super::relay_auth::Account,
    relay_owner: Option<String>,
    pub(super) ping: Duration,
    waker: Arc<Waker>,
}
#[derive(Deserialize, Serialize)]
struct Intent {
    mode: ConnectMode,
    custom: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tailscale_address: Option<String>,
    #[serde(default)]
    rid: String,
    #[serde(default)]
    host_id: String,
    #[serde(default)]
    tailscale_enabled: bool,
    #[serde(default)]
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
}
impl Intent {
    fn load(dir: Option<&Path>) -> io::Result<Self> {
        let saved = match dir {
            Some(d) => Self::read(&d.join(INTENT_FILE))?,
            None => None,
        };
        let mut intent = saved.unwrap_or_else(|| Self {
            mode: ConnectMode::Tunnel,
            custom: None,
            tailscale_address: None,
            rid: String::new(),
            host_id: String::new(),
            tailscale_enabled: false,
            key: String::new(),
            relay_owner: None,
            port: None,
        });
        // Retire LAN exposure without deleting any paired-device credential or PTY.
        // Explicit loopback remains available to isolated QA fixtures only.
        let loopback = intent
            .custom
            .as_deref()
            .and_then(|value| value.parse::<std::net::SocketAddrV4>().ok())
            .is_some_and(|address| address.ip().is_loopback());
        if intent.mode == ConnectMode::Lan && !loopback {
            intent.mode = ConnectMode::Tunnel;
            intent.custom = None;
        }
        if intent.mode == ConnectMode::Tailscale && intent.tailscale_address.is_none() {
            intent.tailscale_address.clone_from(&intent.custom);
        }
        if decode_hex::<16>(&intent.rid).is_err() || decode_hex::<32>(&intent.key).is_err() {
            intent.rid = hex(&random()?.into_iter().take(16).collect::<Vec<_>>());
            intent.key = hex(&random()?);
        }
        if decode_hex::<16>(&intent.host_id).is_err() {
            intent.host_id.clone_from(&intent.rid);
        }
        if let Some(dir) = dir {
            intent.save(dir)?;
        }
        Ok(intent)
    }
    /// 없으면 `None`. 읽을 수 없는 파일을 새 신원으로 덮어쓰면 모든 폰의 페어링을 잃으므로,
    /// 해석할 수 없는 파일은 옆에 보존하고 오류를 낸다. 권한·입출력 오류는 파일을 건드리지 않는다.
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(bytes) = super::devices::read_private(path)? else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes).map(Some).map_err(|error| {
            let backup = path.with_extension(format!("json.corrupt-{}", now_ms()));
            let kept = std::fs::rename(path, &backup).is_ok();
            tracing::error!(
                classify = ?error.classify(),
                line = error.line(),
                column = error.column(),
                kept,
                "mobile-gateway.json is unreadable; moved aside"
            );
            io::Error::new(io::ErrorKind::InvalidData, error)
        })
    }
    fn save(&self, dir: &Path) -> io::Result<()> {
        super::devices::write_private(
            &dir.join(INTENT_FILE),
            &serde_json::to_vec(self).map_err(io::Error::other)?,
        )
    }
}
fn save_intent(s: &State) -> io::Result<()> {
    let Some(dir) = &s.dir else {
        return Ok(());
    };
    let intent = Intent {
        mode: s.mode,
        custom: s.custom.clone(),
        tailscale_address: s.tailscale_address.clone(),
        rid: s.publication.rid.clone(),
        host_id: s.host_id.clone(),
        tailscale_enabled: s.tailscale_enabled,
        key: s.publication.key.clone(),
        relay_owner: s.relay_owner.clone(),
        port: s.saved_port,
    };
    intent.save(dir)
}
#[derive(Debug)]
pub(super) enum ShutdownHandle {
    Tcp(TcpStream),
    Unix(UnixStream),
}
impl ShutdownHandle {
    pub(super) fn shutdown(&self) {
        match self {
            Self::Tcp(s) => {
                s.shutdown(Shutdown::Both).ok();
            }
            Self::Unix(s) => {
                s.shutdown(Shutdown::Both).ok();
            }
        }
    }
}
#[derive(Debug)]
pub(super) struct Connection {
    pub(super) accepted: Instant,
    pub(super) device: Option<String>,
    pub(super) socket: ShutdownHandle,
}

/// 공개 JSON 핸드셰이크. 비밀 대신 server challenge와 client nonce로 키를 유도한다.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthHello {
    pub token: Option<String>,
    pub device_id: Option<String>,
    /// 32B hex
    pub client_nonce: String,
}
impl std::fmt::Debug for AuthHello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthHello").finish_non_exhaustive()
    }
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthProof {
    pub label: String,
}
#[derive(Deserialize, Serialize)]
pub struct Authenticated {
    pub device_id: String,
    pub credential: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopRoutes>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DesktopRoutes {
    pub host_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<DirectRoute>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RelayRoute {
    pub origin: String,
    pub rid: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DirectRoute {
    pub origin: String,
}
pub(super) fn authenticated_reply(
    s: &State,
    device_id: String,
    credential: Option<String>,
) -> Authenticated {
    Authenticated {
        device_id,
        credential,
        desktop: Some(DesktopRoutes {
            host_id: s.host_id.clone(),
            relay: s
                .relay
                .as_ref()
                .filter(|relay| relay.connected())
                .map(|_| RelayRoute {
                    origin: s.publication.origin.clone(),
                    rid: s.publication.rid.clone(),
                }),
            tailscale: s
                .tailscale_serve
                .as_ref()
                .and_then(super::tailscale_serve::Serve::ready)
                .map(|origin| DirectRoute { origin }),
        }),
    }
}
impl std::fmt::Debug for Authenticated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authenticated")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    pub fn start(
        registry: Weak<Registry>,
        dir: Option<&Path>,
        hello: ServerHello,
    ) -> io::Result<Arc<Self>> {
        let intent = Intent::load(dir)?;
        let mut publication = super::relay::Publication {
            origin: mobile_origin(),
            rid: intent.rid,
            key: intent.key,
            session: None,
        };
        let account = super::relay_auth::Account {
            session: super::relay_auth::Session::load(dir, &publication.origin, now_ms())
                .unwrap_or_default(),
            pending: None,
            dir: dir.map(Path::to_path_buf),
            generation: 0,
        };
        publication.session.clone_from(&account.session);
        let waker = Arc::new(Waker::new()?);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                devices: Devices::open(dir)?,
                mode: intent.mode,
                custom: intent.custom,
                tailscale_address: intent.tailscale_address,
                host_id: intent.host_id,
                tailscale_enabled: intent.tailscale_enabled,
                tailscale_serve: None,
                tailscale_failures: 0,
                last_tailscale_origin: None,
                interfaces: net::detect()?,
                local_ips: net::local_ipv4s(),
                network_checked: Instant::now(),
                selected: None,
                listeners: Vec::new(),
                connections: HashMap::new(),
                next: 0,
                stopped: false,
                relay: None,
                relay_ctx: None,
                saved_port: intent.port,
                publication,
                dir: dir.map(Path::to_path_buf),
                account,
                relay_owner: intent.relay_owner,
                ping: PING,
                waker: Arc::clone(&waker),
            }),
            changed: Condvar::new(),
            waker,
        });
        lock(&shared.state).relay_ctx = Some(RelayContext {
            shared: Arc::downgrade(&shared),
            registry: registry.clone(),
            hello: hello.clone(),
        });
        let backend = super::pwa_rpc::Backend::new(registry.clone(), dir, hello.clone());
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("mobile-listen".into())
            .stack_size(STACK)
            .spawn(move || {
                crate::alloc::mobile_thread().ok();
                loop {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        accept(&worker, &registry, &hello);
                    }));
                    if result.is_ok() {
                        break;
                    }
                    tracing::error!("mobile-listen thread panicked; retrying accept loop");
                    if lock(&worker.state).stopped {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            })?;
        Ok(Arc::new(Self { shared, backend }))
    }
    /// 알림 링크에는 페어링 티켓·자격증명을 넣지 않는다.
    pub fn deep_link(&self, session: krill_proto::SessionId) -> Option<String> {
        let state = lock(&self.shared.state);
        if state.listeners.is_empty() || state.stopped {
            return None;
        }
        let address = state.selected?;
        let base = if relay_pairing(&state) {
            fixed_base(&state)
        } else if state.mode == ConnectMode::Tunnel {
            return None;
        } else if state.mode == ConnectMode::Tailscale {
            state.tailscale_serve.as_ref()?.ready()?;
            fixed_base(&state)
        } else {
            format!("http://{address}")
        };
        Some(format!("{base}/?session={}", session.0))
    }
    /// Account management is available only to the local IPC path, never a paired phone.
    pub(crate) fn request_local(&self, request: MobileRequest) -> MobileReply {
        if let MobileRequest::Workflow(json) = &request
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(json)
            && let Some(action) = value.get("action").and_then(serde_json::Value::as_str)
            && action.starts_with("relay_auth_")
        {
            let reply = match self.relay_account(action) {
                Ok(data) => serde_json::json!({"ok":true,"data":data}),
                Err(error) => serde_json::json!({"ok":false,"error":error.to_string()}),
            };
            self.shared.wake();
            return MobileReply::Workflow(reply.to_string());
        }
        self.request(request)
    }
    pub(super) fn backend(&self) -> &super::pwa_rpc::Backend {
        &self.backend
    }
    pub fn request(&self, request: MobileRequest) -> MobileReply {
        if let MobileRequest::Workflow(json) = request {
            if serde_json::from_str::<serde_json::Value>(&json).ok()
                == Some(serde_json::json!({"action":"install_handoff"}))
            {
                return MobileReply::Workflow(self.install_handoff().to_string());
            }
            return MobileReply::Workflow(self.backend.request(&json));
        }
        let reply = match self.handle(request) {
            Ok(reply) => reply,
            Err(e) => MobileReply::Failed(e.to_string()),
        };
        self.shared.wake();
        reply
    }
    /// 홈 화면 앱(iOS는 Safari와 저장소가 분리) 넘김: 기존 5분 일회용 페어링 티켓의 URL 조각만 준다.
    /// 장기 기기 자격증명은 넘기지 않고, 앱은 이 조각으로 자기 기기로 따로 페어링한다(회수도 따로).
    fn install_handoff(&self) -> serde_json::Value {
        let fragment = (|| -> io::Result<String> {
            let mut state = lock(&self.shared.state);
            let now = now_ms();
            // Validate transport and URL preconditions before minting or rotating any live ticket.
            let probe = krill_proto::mobile::PairingTicket {
                token: [0; 32],
                secret: [0; 32],
                expires_at_ms: now,
            };
            let MobileReply::PairingOffer { .. } = pairing_offer_with_ticket(&state, &probe)?
            else {
                return Err(invalid());
            };
            let ticket = state.devices.mint_install(now, false)?;
            let MobileReply::PairingOffer { url, .. } = pairing_offer_with_ticket(&state, &ticket)?
            else {
                return Err(invalid());
            };
            let (_, fragment) = url.split_once('#').ok_or_else(invalid)?;
            Ok(fragment.to_owned())
        })();
        self.shared.wake();
        match fragment {
            Ok(fragment) => serde_json::json!({"ok":true,"data":{"fragment":fragment}}),
            Err(e) => serde_json::json!({"ok":false,"error":e.to_string()}),
        }
    }
    fn handle(&self, request: MobileRequest) -> io::Result<MobileReply> {
        let mut state = lock(&self.shared.state);
        let now = now_ms();
        let reply = match request {
            MobileRequest::Workflow(_) => return Err(invalid()),
            MobileRequest::MintPairingTicket {
                mode,
                custom_address,
                rotate,
            } => {
                reject_retired_mode(mode, custom_address.as_deref())?;
                if mode == ConnectMode::Tunnel
                    && !state
                        .account
                        .session
                        .as_ref()
                        .is_some_and(|session| session.valid(&state.publication.origin, now))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Sign in with Google to use the relay",
                    ));
                }
                configure(&mut state, mode, custom_address, now)?;
                if mode == ConnectMode::Tailscale {
                    let retry_serve = rotate || !state.tailscale_enabled;
                    request_tailscale(&mut state, retry_serve)?;
                }
                let had_ticket_before = state.devices.ticket(now).is_some();
                let ticket = state.devices.mint(now, rotate)?;
                reconcile(&mut state, now)?;
                if mode == ConnectMode::Tunnel
                    && let Some(relay) = state.relay.as_ref()
                    && !relay.pairing()
                {
                    relay.nudge(false);
                }
                if matches!(mode, ConnectMode::Tunnel | ConnectMode::Tailscale) {
                    // 릴레이 연결·Tailscale HTTPS 준비를 락 밖에서 기다린다.
                    drop(state);
                    self.shared.wake();
                    let started = Instant::now();
                    let deadline = started + MINT_WAIT;
                    let relay_reconnect_grace = Duration::from_secs(6);
                    let mut disconnected_wait_start: Option<Instant> = None;
                    let clear_on_err = |state: &mut State| {
                        if (!had_ticket_before || rotate)
                            && state
                                .devices
                                .ticket(now_ms())
                                .is_some_and(|current| current.token == ticket.token)
                        {
                            state.devices.clear_ticket();
                        }
                    };
                    loop {
                        let mut state = lock(&self.shared.state);
                        if state.stopped || state.mode != mode {
                            return Err(io::Error::other("Mobile connection mode changed"));
                        }
                        if state
                            .devices
                            .ticket(now_ms())
                            .is_none_or(|current| current.token != ticket.token)
                        {
                            return Err(io::Error::other(
                                "The pairing request was cancelled or expired",
                            ));
                        }
                        if mode == ConnectMode::Tailscale {
                            if state
                                .tailscale_serve
                                .as_ref()
                                .and_then(super::tailscale_serve::Serve::ready)
                                .is_some()
                            {
                                return pairing_offer(&state, now_ms());
                            }
                            if let Some(error) = state
                                .tailscale_serve
                                .as_ref()
                                .and_then(super::tailscale_serve::Serve::error)
                            {
                                clear_on_err(&mut state);
                                return Err(io::Error::other(error));
                            }
                            if Instant::now() >= deadline {
                                clear_on_err(&mut state);
                                return Err(io::Error::new(
                                    io::ErrorKind::TimedOut,
                                    "Tailscale HTTPS is still preparing. Check Tailscale, then create a new QR code.",
                                ));
                            }
                            drop(
                                self.shared
                                    .changed
                                    .wait_timeout(state, Duration::from_millis(50))
                                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                            );
                            continue;
                        }
                        if relay_pairing(&state) {
                            return pairing_offer(&state, now_ms());
                        }
                        if !state.account.session.as_ref().is_some_and(|session| {
                            session.valid(&state.publication.origin, now_ms())
                        }) {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "Sign in with Google to use the relay",
                            ));
                        }
                        // 고정 출처에 이 버전 PWA가 404거나 비일시적(거절/403 등) 초기 연결 실패면 즉시 알린다.
                        // 일시적 네트워크·엣지 오류(5xx/타임아웃)나 기존 릴레이 재연결 중에는 최대 6초 백그라운드 재시도를 기다린다.
                        let confirmed_assets_missing = state
                            .relay
                            .as_ref()
                            .is_some_and(super::relay::RelayClient::assets_missing);
                        let initial_permanent_failed = state.relay.as_ref().is_some_and(|r| {
                            r.settled()
                                && !r.ever_connected()
                                && !r.connected()
                                && !r.last_error_transient()
                        });
                        let transient_retry_wait = state.relay.as_ref().is_some_and(|r| {
                            r.settled()
                                && !r.connected()
                                && (r.ever_connected() || r.last_error_transient())
                        });
                        if transient_retry_wait {
                            disconnected_wait_start.get_or_insert_with(Instant::now);
                        } else {
                            disconnected_wait_start = None;
                        }
                        let disconnect_timed_out = disconnected_wait_start
                            .is_some_and(|at| at.elapsed() >= relay_reconnect_grace);
                        if Instant::now() >= deadline
                            || confirmed_assets_missing
                            || initial_permanent_failed
                            || disconnect_timed_out
                        {
                            // 티켓을 유지해야 reconcile이 릴레이 백그라운드 재시도를 종료하지 않는다.
                            return Err(relay_unavailable(&state));
                        }
                        // 상태 변경은 바로, 백그라운드 준비 표시는 50ms 안에 본다.
                        drop(
                            self.shared
                                .changed
                                .wait_timeout(state, Duration::from_millis(50))
                                .unwrap_or_else(std::sync::PoisonError::into_inner),
                        );
                    }
                }
                pairing_offer(&state, now)?
            }
            MobileRequest::SetConnectMode {
                mode,
                custom_address,
            } => {
                reject_retired_mode(mode, custom_address.as_deref())?;
                if mode == ConnectMode::Tunnel
                    && !state
                        .account
                        .session
                        .as_ref()
                        .is_some_and(|session| session.valid(&state.publication.origin, now))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Sign in with Google to use the relay",
                    ));
                }
                configure(&mut state, mode, custom_address, now)?;
                if mode == ConnectMode::Tailscale {
                    request_tailscale(&mut state, true)?;
                }
                reconcile(&mut state, now)?;
                status(&state, now)
            }
            MobileRequest::CancelPairingTicket => {
                state.devices.clear_all_tickets();
                reconcile(&mut state, now)?;
                MobileReply::Revoked { count: 0 }
            }
            MobileRequest::CurrentPairingOffer => pairing_offer(&state, now)?,
            MobileRequest::Status => {
                let (mode, custom) = (state.mode, state.custom.clone());
                // A disconnected tailnet cannot prevent relay recovery or status.
                if let Err(error) = configure(&mut state, mode, custom, now)
                    && error.kind() != io::ErrorKind::AddrNotAvailable
                {
                    return Err(error);
                }
                reconcile(&mut state, now)?;
                status(&state, now)
            }
            MobileRequest::ConnectedDevices => MobileReply::ConnectedDevices(
                state
                    .connections
                    .values()
                    .filter_map(|c| c.device.clone())
                    .collect(),
            ),
            MobileRequest::ListDevices => MobileReply::Devices(state.devices.list()),
            MobileRequest::RevokeDevice { device_id, all } => {
                let count = state.devices.revoke(device_id.as_deref(), all, now)?;
                self.backend.revoke_push_device(device_id.as_deref(), all);
                for c in state.connections.values() {
                    if all || c.device.as_deref() == device_id.as_deref() {
                        c.socket.shutdown();
                    }
                }
                reconcile(&mut state, now)?;
                MobileReply::Revoked { count }
            }
        };
        self.shared.wake();
        Ok(reply)
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        state.stopped = true;
        let now = now_ms();
        let keep_gateway = state.dir.is_some()
            && state.mode != ConnectMode::Lan
            && (state.devices.active_count() > 0 || state.devices.ticket(now).is_some());
        if keep_gateway {
            // 핸드오버 직후 새 데몬이 같은 Tailscale HTTPS 포트를 바로 이어받도록 Serve guard는 즉시 해제한다.
            state.tailscale_serve = None;
            state.relay = None;
            state.listeners.clear();
            state.waker.quiesce();
            for c in state.connections.values() {
                c.socket.shutdown();
            }
        } else {
            close(&mut state);
        }
        self.shared.wake();
    }
}
fn reject_retired_mode(mode: ConnectMode, custom: Option<&str>) -> io::Result<()> {
    let loopback = custom
        .and_then(|value| value.parse::<std::net::SocketAddrV4>().ok())
        .is_some_and(|address| address.ip().is_loopback());
    if mode == ConnectMode::Lan && !loopback {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LAN pairing has been retired; choose Relay server or Tailscale",
        ));
    }
    Ok(())
}
// Lan discriminant is retained only for decoding and explicit loopback QA.
fn configure(s: &mut State, mode: ConnectMode, custom: Option<String>, now: u64) -> io::Result<()> {
    // Validate before mutating live transports: an unavailable backup must never
    // tear down an authenticated relay session.
    let interfaces = net::detect()?;
    s.network_checked = Instant::now();
    let selected = match net::select(&interfaces, mode, custom.as_deref()) {
        Ok(selected) => selected,
        Err(error) => {
            s.interfaces = interfaces;
            return Err(error);
        }
    };
    let reissue = s.devices.ticket(now).is_some();
    let intent_changed = s.mode != mode || s.custom != custom;
    // The enum selects which QR to show. Relay and the tailnet listener have
    // independent lifetimes; switching QR must not close accepted sockets.
    if intent_changed || s.selected.is_some_and(|a| a.ip() != selected.ip()) {
        s.devices.clear_ticket();
        if reissue {
            s.devices.mint(now, true)?;
        }
    }
    let current_port = s
        .listeners
        .first()
        .and_then(|listener| listener.local_addr().ok())
        .map(|address| address.port());
    let port = if selected.port() != 0 && current_port != Some(selected.port()) {
        s.listeners.clear();
        s.waker.quiesce();
        selected.port()
    } else {
        current_port.unwrap_or(selected.port())
    };
    if mode == ConnectMode::Tailscale {
        s.tailscale_address.clone_from(&custom);
    }
    s.mode = mode;
    s.custom = custom;
    s.interfaces = interfaces;
    s.selected = Some(SocketAddrV4::new(*selected.ip(), port));
    if intent_changed {
        save_intent(s)?;
    }
    Ok(())
}
fn pairing_offer(state: &State, now: u64) -> io::Result<MobileReply> {
    let ticket = state.devices.ticket(now).ok_or_else(invalid)?;
    pairing_offer_with_ticket(state, ticket)
}

fn pairing_offer_with_ticket(
    state: &State,
    ticket: &krill_proto::mobile::PairingTicket,
) -> io::Result<MobileReply> {
    let address = state.selected.ok_or_else(invalid)?;
    let host = if state.mode == ConnectMode::Tunnel {
        state
            .listeners
            .iter()
            .filter_map(|listener| listener.local_addr().ok())
            .find_map(|address| match address.ip() {
                std::net::IpAddr::V4(ip) if net::tailscale(ip) => Some(ip.to_string()),
                _ => None,
            })
            .unwrap_or_default()
    } else {
        address.ip().to_string()
    };
    let port = address.port();
    let has_tailscale_serve = state
        .tailscale_serve
        .as_ref()
        .and_then(super::tailscale_serve::Serve::ready)
        .is_some();
    let has_loopback = state.listeners.iter().any(|listener| {
        listener
            .local_addr()
            .is_ok_and(|addr| addr.ip().is_loopback() && addr.port() == port)
    });
    if state.mode == ConnectMode::Tailscale
        && (!has_tailscale_serve || !has_loopback)
        && (!net::tailscale(*address.ip())
            || !state
                .listeners
                .iter()
                .any(|listener| listener.local_addr().ok() == Some(address.into())))
    {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "Can't open the Tailscale backup address. Check your Tailscale connection",
        ));
    }
    let base = if state.mode == ConnectMode::Tunnel {
        if !relay_pairing(state) {
            return Err(relay_unavailable(state));
        }
        fixed_base(state)
    } else if state.mode == ConnectMode::Tailscale {
        fixed_base(state)
    } else {
        format!("http://{host}:{port}")
    };
    let url = pairing_url(state, ticket, &base)?;
    Ok(MobileReply::PairingOffer {
        url,
        host,
        port,
        expires_at_ms: ticket.expires_at_ms,
        mode: state.mode,
        interfaces: state.interfaces.clone(),
    })
}

fn pairing_url(
    state: &State,
    ticket: &krill_proto::mobile::PairingTicket,
    base: &str,
) -> io::Result<String> {
    // Tunnel과 Tailscale 모두 43바이트 base64url 토큰(`p=`)을 써서 QR 버전을 V10→V8/V9로 낮춘다.
    // 루프백 QA(ConnectMode::Lan)만 기존 테스트 호환을 위해 `pair=`를 유지한다.
    let pairing = if matches!(state.mode, ConnectMode::Tailscale | ConnectMode::Tunnel) {
        format!("p={}", ws::base64(&ticket.token, true))
    } else {
        format!("pair={}", hex(&ticket.token))
    };
    let mut url = format!("{base}/#{pairing}&key={}", ws::base64(&ticket.secret, true));
    if state.mode == ConnectMode::Tunnel && relay_pairing(state) {
        write!(url, "&r={}", state.publication.rid).map_err(io::Error::other)?;
    }
    if state.mode == ConnectMode::Tailscale {
        let direct = state
            .tailscale_serve
            .as_ref()
            .and_then(super::tailscale_serve::Serve::ready)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Tailscale HTTPS is preparing. Create a new QR code after setup completes.",
                )
            })?;
        let authority = direct.strip_prefix("https://").ok_or_else(invalid)?;
        write!(url, "&r={}&d={authority}", state.host_id).map_err(io::Error::other)?;
    }
    if state.mode != ConnectMode::Tailscale && state.host_id != state.publication.rid {
        write!(url, "&h={}", state.host_id).map_err(io::Error::other)?;
    }
    if url.len() > krill_proto::mobile::qr::MAX_PAYLOAD_BYTES {
        let message = if state.mode == ConnectMode::Tailscale {
            "The Tailscale HTTPS name is too long for this QR code. Use a shorter machine name in Tailscale, then create a new QR code."
        } else {
            "pairing URL exceeds QR capacity"
        };
        return Err(io::Error::other(message));
    }
    Ok(url)
}

fn relay_pairing(state: &State) -> bool {
    state
        .relay
        .as_ref()
        .is_some_and(super::relay::RelayClient::pairing)
}

fn fixed_base(state: &State) -> String {
    format!(
        "{}/m/{}",
        state.publication.origin,
        super::pwa::asset_hash()
    )
}
fn relay_unavailable(state: &State) -> io::Error {
    let message = if state
        .relay
        .as_ref()
        .is_some_and(|r| r.assets_missing() || r.connected())
    {
        "This version's mobile web app isn't deployed yet, so new devices can't connect"
    } else {
        "Couldn't connect to the mobile relay. Check your network and try again"
    };
    io::Error::new(io::ErrorKind::WouldBlock, message)
}

fn status(s: &State, now: u64) -> MobileReply {
    MobileReply::GatewayStatus {
        listening: !s.listeners.is_empty(),
        bind_addrs: s
            .listeners
            .iter()
            .filter_map(|l| l.local_addr().ok().map(|a| a.to_string()))
            .collect(),
        mode: s.mode,
        tunnel_url: None,
        active_offer: s.devices.ticket(now).is_some(),
        devices: s.devices.list(),
    }
}
fn close(s: &mut State) {
    s.tailscale_serve = None;
    s.tailscale_failures = 0;
    s.last_tailscale_origin = None;
    s.relay = None;
    if s.saved_port.take().is_some() {
        save_intent(s).ok();
    }
    s.listeners.clear();
    s.waker.quiesce();
    for c in s.connections.values() {
        c.socket.shutdown();
    }
}
fn reconcile(s: &mut State, now: u64) -> io::Result<()> {
    if s.devices.ticket(now).is_none() {
        s.devices.clear_ticket();
    }
    if s.stopped {
        return Ok(());
    }
    if s.devices.active_count() == 0
        && s.devices.ticket(now).is_none()
        && s.devices.install_ticket(now).is_none()
    {
        close(s);
        s.selected = None;
        return Ok(());
    }
    if s.network_checked.elapsed() >= NETWORK_RECHECK {
        s.network_checked = Instant::now();
        let mut network_changed = false;
        if let Ok(interfaces) = net::detect() {
            let changed = s.interfaces != interfaces;
            s.interfaces = interfaces;
            if changed {
                network_changed = true;
                s.tailscale_failures = 0;
                if s.tailscale_serve
                    .as_ref()
                    .is_some_and(|serve| serve.error().is_some() && !serve.is_config_error())
                {
                    s.tailscale_serve = None;
                }
            }
        }
        let local_ips = net::local_ipv4s();
        if s.local_ips != local_ips {
            s.local_ips = local_ips;
            network_changed = true;
        }
        if network_changed && let Some(relay) = s.relay.as_ref() {
            relay.nudge(true);
        }
    }
    if s.mode == ConnectMode::Tailscale
        && let Ok(address) = net::select(&s.interfaces, s.mode, s.custom.as_deref())
        && let Some(selected) = s.selected.as_mut()
    {
        selected.set_ip(*address.ip());
    }
    if !s.listeners.is_empty() {
        sync_direct_listener(s);
        supervise_relay(s);
        request_tailscale(s, false)?;
        return Ok(());
    }
    let selected = match s.selected {
        Some(a) => a,
        None => net::select(&s.interfaces, s.mode, s.custom.as_deref()).or_else(|error| {
            if s.mode == ConnectMode::Tailscale && error.kind() == io::ErrorKind::AddrNotAvailable {
                Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            } else {
                Err(error)
            }
        })?,
    };
    let loopback = if selected.port() == 0
        && let Some(saved_port) = s.saved_port.filter(|p| *p > 0)
    {
        if let Ok(l) = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, saved_port)) {
            l
        } else {
            s.saved_port = None;
            save_intent(s).ok();
            TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?
        }
    } else {
        TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, selected.port()))?
    };
    let port = loopback.local_addr()?.port();
    loopback.set_nonblocking(true)?;
    s.selected = Some(SocketAddrV4::new(*selected.ip(), port));
    s.listeners = vec![loopback];
    s.saved_port = Some(port);
    save_intent(s)?;
    sync_direct_listener(s);
    supervise_relay(s);
    request_tailscale(s, false)?;
    Ok(())
}
fn tailscale_backoff(failures: u32, config_error: bool) -> Duration {
    if config_error {
        return Duration::from_secs(30);
    }
    let shift = failures.saturating_sub(1).min(4);
    Duration::from_secs(3_u64.saturating_mul(1_u64 << shift)).min(Duration::from_secs(30))
}

fn request_tailscale(s: &mut State, explicit: bool) -> io::Result<()> {
    if explicit && !s.tailscale_enabled {
        s.tailscale_enabled = true;
        save_intent(s)?;
    }
    if !s.tailscale_enabled || s.listeners.is_empty() {
        return Ok(());
    }
    if let Some(origin) = s
        .tailscale_serve
        .as_ref()
        .and_then(super::tailscale_serve::Serve::active_origin)
    {
        s.last_tailscale_origin = Some(origin);
    }
    if explicit
        || s.tailscale_serve
            .as_ref()
            .and_then(super::tailscale_serve::Serve::ready)
            .is_some()
    {
        s.tailscale_failures = 0;
    }
    let should_retry = s.tailscale_serve.as_ref().is_some_and(|serve| {
        if serve.error().is_none() {
            return false;
        }
        if explicit {
            return true;
        }
        let delay = tailscale_backoff(
            s.tailscale_failures.saturating_add(1),
            serve.is_config_error(),
        );
        serve.retry_due_after(delay)
    });
    if should_retry {
        if !explicit {
            s.tailscale_failures = s.tailscale_failures.saturating_add(1);
        }
        s.tailscale_serve = None;
    }
    let port = s
        .listeners
        .first()
        .ok_or_else(invalid)?
        .local_addr()?
        .port();
    if s.tailscale_serve
        .as_ref()
        .is_some_and(|serve| !serve.matches_port(port))
    {
        s.tailscale_serve = None;
    }
    if s.tailscale_serve.is_none() {
        let weak_shared = s.relay_ctx.as_ref().map(|ctx| ctx.shared.clone());
        let waker = Arc::clone(&s.waker);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(shared) = weak_shared.as_ref().and_then(Weak::upgrade) {
                shared.wake();
            } else {
                waker.ring();
            }
        });
        s.tailscale_serve = Some(super::tailscale_serve::Serve::start(
            port,
            s.publication.origin.clone(),
            s.dir.clone(),
            wake,
        )?);
    }
    Ok(())
}
/// Tailscale 백업이 활성화된 경우에만 tailnet 평문 리스너를 바인딩한다.
/// 고정해 둔 `tailscale_address`가 IP 변경으로 사라졌으면 자동 탐지된 tailnet 인터페이스로 폴백한다.
fn sync_direct_listener(s: &mut State) {
    let Some(port) = s.selected.map(|address| address.port()) else {
        return;
    };
    let want_tailscale = s.mode == ConnectMode::Tailscale || s.tailscale_enabled;
    let target = want_tailscale
        .then(|| {
            let pick = |custom: Option<&str>| {
                net::select(&s.interfaces, ConnectMode::Tailscale, custom)
                    .ok()
                    .filter(|address| {
                        s.interfaces.iter().any(|interface| {
                            interface.address.parse::<Ipv4Addr>().ok() == Some(*address.ip())
                        })
                    })
                    .map(|address| SocketAddrV4::new(*address.ip(), port))
            };
            pick(s.tailscale_address.as_deref()).or_else(|| pick(None))
        })
        .flatten();
    let previous_count = s.listeners.len();
    s.listeners.retain(|listener| {
        listener.local_addr().is_ok_and(|address| {
            address.ip().is_loopback() || Some(address) == target.map(Into::into)
        })
    });
    // poll holds cloned descriptors; release them before rebinding a new address.
    if previous_count != s.listeners.len() {
        s.waker.quiesce();
    }
    if let Some(target) = target
        && !s
            .listeners
            .iter()
            .any(|listener| listener.local_addr().ok() == Some(target.into()))
        && let Ok(listener) = TcpListener::bind(target)
        && listener.set_nonblocking(true).is_ok()
    {
        s.listeners.push(listener);
    }
}
/// 로그인 세션이 유효한 동안 릴레이 연결을 유지한다. 연결 모드는 QR 경로만 고른다.
fn supervise_relay(s: &mut State) {
    if s.mode == ConnectMode::Lan {
        s.relay = None;
        return;
    }
    if s.account.session.is_none() {
        s.relay = None;
    }
    if s.account
        .session
        .as_ref()
        .is_some_and(|session| !session.valid(&s.publication.origin, now_ms()))
    {
        s.relay = None;
        s.account.session = None;
        s.publication.session = None;
        super::relay_auth::Session::remove(s.dir.as_deref()).ok();
    }
    if s.account
        .session
        .as_ref()
        .is_some_and(|session| session.valid(&s.publication.origin, now_ms()))
        && s.relay.is_none()
        && let Some(ctx) = s.relay_ctx.as_ref()
        && let Some(shared) = ctx.shared.upgrade()
    {
        s.relay = super::relay::RelayClient::start(
            s.publication.clone(),
            &shared,
            &ctx.registry,
            &ctx.hello,
        )
        .ok();
    }
}
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn accept(shared: &Arc<Shared>, registry: &Weak<Registry>, hello: &ServerHello) {
    loop {
        let mut state = lock(&shared.state);
        if state.stopped {
            return;
        }
        reconcile(&mut state, now_ms()).ok();
        let now = Instant::now();
        let mut deadline: Option<Instant> = None;
        for connection in state.connections.values() {
            if connection.device.is_some() {
                continue;
            }
            let due = connection.accepted + AUTH_TIMEOUT;
            if now >= due {
                connection.socket.shutdown();
            } else {
                deadline = Some(deadline.map_or(due, |d| d.min(due)));
            }
        }
        let pending = state
            .connections
            .values()
            .filter(|c| c.device.is_none())
            .count();
        let room = pending < MAX_PENDING && state.connections.len() < MAX_CONNECTIONS;
        let mut failed = false;
        let incoming = if room {
            state.listeners.iter().find_map(|l| match l.accept() {
                Ok((s, _)) => Some(s),
                Err(e) => {
                    failed |= e.kind() != io::ErrorKind::WouldBlock;
                    None
                }
            })
        } else {
            None
        };
        let Some(socket) = incoming else {
            let now_ts = now_ms();
            let idle = state.listeners.is_empty()
                && state.devices.active_count() == 0
                && state.devices.ticket(now_ts).is_none()
                && state.devices.install_ticket(now_ts).is_none();
            // 수락 오류(EMFILE 등)는 리스너가 계속 읽기 가능이라 50ms 뒤 다시 시도한다.
            let timeout = if idle {
                None
            } else if failed {
                Some(Duration::from_millis(50))
            } else {
                Some(deadline.map_or(RECONCILE, |d| {
                    d.saturating_duration_since(now).min(RECONCILE)
                }))
            };
            wait(shared, state, room && !failed, timeout);
            continue;
        };
        let Some(id) = state.next.checked_add(1) else {
            return;
        };
        state.next = id;
        let Ok(kept) = socket.try_clone() else {
            continue;
        };
        state.connections.insert(
            id,
            Connection {
                accepted: Instant::now(),
                device: None,
                socket: ShutdownHandle::Tcp(kept),
            },
        );
        drop(state);
        let (s, r, h) = (Arc::clone(shared), registry.clone(), hello.clone());
        if thread::Builder::new()
            .name("mobile-ws".into())
            .stack_size(STACK)
            .spawn(move || {
                crate::alloc::mobile_thread().ok();
                let mut guard = Connected {
                    shared: Arc::clone(&s),
                    id,
                    released: false,
                };
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    serve(socket, &mut guard, &r, &h)
                })) {
                    Ok(Err(error)) => {
                        tracing::debug!(kind=?error.kind(), "mobile connection ended");
                    }
                    Ok(Ok(())) => {}
                    Err(_) => {
                        tracing::error!("mobile-ws thread panicked");
                    }
                }
                drop(guard);
                crate::alloc::purge();
            })
            .is_err()
        {
            lock(&shared.state).connections.remove(&id);
        }
    }
}
/// 상태 락을 풀고 새 연결(`listen`이면)·깨우기·`timeout`(`None`이면 깨우기까지) 중 먼저 오는 것을 기다린다.
#[cfg(unix)]
fn wait(shared: &Shared, state: MutexGuard<'_, State>, listen: bool, timeout: Option<Duration>) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let fds: Vec<TcpListener> = if listen {
        state
            .listeners
            .iter()
            .filter_map(|l| l.try_clone().ok())
            .collect()
    } else {
        Vec::new()
    };
    // 상태 락 안에서 표시해야 리스너를 닫는 쪽(quiesce)이 놓치지 않는다.
    *lock(&shared.waker.polling) = !fds.is_empty();
    drop(state);
    let mut polls: Vec<PollFd<'_>> = fds.iter().map(|l| PollFd::new(l, PollFlags::IN)).collect();
    polls.push(PollFd::new(&shared.waker.rx, PollFlags::IN));
    let timeout = timeout.and_then(|t| Timespec::try_from(t).ok());
    poll(&mut polls, timeout.as_ref()).ok();
    drop(polls);
    drop(fds);
    *lock(&shared.waker.polling) = false;
    shared.waker.idle.notify_all();
    let mut drain = [0; 64];
    while io::Read::read(&mut &shared.waker.rx, &mut drain).is_ok_and(|n| n > 0) {}
}
#[cfg(not(unix))]
fn wait(shared: &Shared, state: MutexGuard<'_, State>, listen: bool, timeout: Option<Duration>) {
    let has_listeners = listen && !state.listeners.is_empty();
    drop(match timeout {
        None => shared
            .changed
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(t) => {
            let wait_for = if has_listeners {
                t.min(Duration::from_millis(200))
            } else {
                t
            };
            shared
                .changed
                .wait_timeout(state, wait_for)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0
        }
    });
}
struct Connected {
    shared: Arc<Shared>,
    id: u64,
    released: bool,
}
impl Connected {
    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let mut s = lock(&self.shared.state);
        if let Some(c) = s.connections.remove(&self.id) {
            c.socket.shutdown();
        }
        reconcile(&mut s, now_ms()).ok();
        self.shared.wake();
    }
}
impl Drop for Connected {
    fn drop(&mut self) {
        self.release();
    }
}
fn serve(
    mut socket: TcpStream,
    guard: &mut Connected,
    registry: &Weak<Registry>,
    hello: &ServerHello,
) -> io::Result<()> {
    let shared = Arc::clone(&guard.shared);
    let id = guard.id;
    // macOS에서 nonblocking listener의 accept 결과도 nonblocking이므로 명시적으로 되돌린다.
    socket.set_nonblocking(false)?;
    // 읽기 하나가 인증 예산 전체를 기다려도 수락 루프가 `accepted + AUTH_TIMEOUT`에 끊는다.
    socket.set_read_timeout(Some(AUTH_TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.set_nodelay(true)?;
    ws::set_tcp_keepalive(&socket);
    let allowed_origins = {
        let state = lock(&shared.state);
        let mut origins = vec![state.publication.origin.clone()];
        if let Some(ts_origin) = state
            .tailscale_serve
            .as_ref()
            .and_then(super::tailscale_serve::Serve::active_origin)
        {
            origins.push(ts_origin);
        }
        if let Some(last_origin) = state.last_tailscale_origin.as_ref()
            && !origins.iter().any(|existing| existing == last_origin)
        {
            origins.push(last_origin.clone());
        }
        origins
    };
    let origin_refs: Vec<&str> = allowed_origins.iter().map(String::as_str).collect();
    if !ws::upgrade_with_origins(&mut socket, &origin_refs)? {
        return Ok(());
    }
    let (channel, device_id) = match authenticate(&mut socket, &shared, id) {
        Ok(pair) => pair,
        Err(error) => {
            // RFC 6455 policy violation은 인증/프로토콜 거부만 나타낸다.
            // EOF·timeout·쓰기 오류는 이 신호를 보내지 않아 클라이언트가 전송 실패와 구별한다.
            if let Some(code) = auth_close_code(&error) {
                ws::write(&mut socket, 8, &code.to_be_bytes()).ok();
                socket.shutdown(Shutdown::Write).ok();
                socket
                    .set_read_timeout(Some(Duration::from_millis(50)))
                    .ok();
                // 클라이언트가 인증 뒤 프레임을 미리 보내므로(파이프라이닝) 닫기 전에 EOF까지 비운다.
                // 남은 바이트가 있으면 close가 RST가 되어 클라이언트가 1008 대신 1006을 본다.
                let mut drain = [0; 512];
                let until = Instant::now() + Duration::from_millis(250);
                while Instant::now() < until
                    && io::Read::read(&mut socket, &mut drain).is_ok_and(|n| n > 0)
                {
                }
            }
            return Err(error);
        }
    };
    shared.wake();
    let registry = registry.upgrade().ok_or_else(invalid)?;
    let ping = lock(&shared.state).ping;
    socket.set_read_timeout(Some(ping))?;
    bridge(socket, channel, device_id, registry, hello.clone(), guard)
}

pub(super) fn auth_close_code(error: &io::Error) -> Option<u16> {
    use super::devices::AuthRejection;
    if let Some(rejection) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<AuthRejection>())
    {
        return Some(match rejection {
            AuthRejection::Capacity => 4009,
            AuthRejection::Cooldown => 1013,
        });
    }
    (error.kind() == io::ErrorKind::InvalidData).then_some(1008)
}

fn authenticate(
    socket: &mut TcpStream,
    shared: &Arc<Shared>,
    id: u64,
) -> io::Result<(Channel, String)> {
    // 실패 예산은 주소가 아니라 주장한 인증 주체별이다(`Devices::attempt`). 미인증 연결은 최대 `MAX_PENDING`개·`AUTH_TIMEOUT`으로 제한한다.
    let mut principal = None;
    let result = (|| {
        let challenge = random()?;
        ws::write(
            socket,
            ws::TEXT,
            serde_json::to_vec(&serde_json::json!({"version":2,"challenge":hex(&challenge)}))
                .map_err(io::Error::other)?
                .as_slice(),
        )?;
        let (opcode, body) = ws::read_limited(socket, 4096)?;
        if opcode == 8 {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if opcode != ws::TEXT {
            return Err(invalid());
        }
        let auth: AuthHello = serde_json::from_slice(&body).map_err(|_| invalid())?;
        let client_nonce = decode_hex::<32>(&auth.client_nonce)?;
        let token = auth.token.as_deref().map(decode_hex::<32>).transpose()?;
        principal.clone_from(&auth.device_id);
        let secret = {
            let mut s = lock(&shared.state);
            s.devices.check_cooldown(now_ms(), principal.as_deref())?;
            match (&token, &auth.device_id) {
                (Some(t), None) => s.devices.pairing_secret(t, now_ms())?,
                (None, Some(d)) => s.devices.device_secret(d)?,
                _ => return Err(invalid()),
            }
        };
        let mut salt = [0; 64];
        for (a, b) in salt
            .iter_mut()
            .zip(challenge.into_iter().chain(client_nonce))
        {
            *a = b;
        }
        let mut channel = Channel::new(&secret, &salt, Endpoint::Daemon)?;
        let (opcode, body) = ws::read_limited(socket, 512)?;
        if opcode == 8 {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if opcode != ws::BINARY {
            return Err(invalid());
        }
        let proof: AuthProof =
            serde_json::from_slice(&channel.open(&body)?).map_err(|_| invalid())?;
        let authenticated = {
            let mut s = lock(&shared.state);
            // 수락 루프가 예산 만료로 소켓을 닫았을 수 있다. 그 뒤에 페어링 티켓을 쓰면 폰은 자격을 받지 못하고
            // 새 QR이 필요해지므로, 예산이 끝났으면 티켓을 쓰기 전에 멈춘다(`relay::serve_mux_client`와 같다).
            if s.stopped
                || s.connections
                    .get(&id)
                    .is_none_or(|c| c.accepted.elapsed() >= AUTH_TIMEOUT)
            {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let (device_id, credential) = if let Some(token) = token {
                let (device, credential) = s.devices.pair(&token, &proof.label, now_ms())?;
                (device.device_id, Some(hex(&credential)))
            } else {
                let device_id = auth.device_id.ok_or_else(invalid)?;
                s.devices.seen(&device_id, now_ms())?;
                (device_id, None)
            };
            let conn = s.connections.get_mut(&id).ok_or_else(invalid)?;
            conn.device = Some(device_id.clone());
            authenticated_reply(&s, device_id, credential)
        };
        let device_id = authenticated.device_id.clone();
        let payload =
            channel.seal(&serde_json::to_vec(&authenticated).map_err(io::Error::other)?)?;
        ws::write(socket, ws::BINARY, &payload)?;
        Ok((channel, device_id))
    })();
    if result
        .as_ref()
        .is_err_and(|error: &io::Error| error.kind() == io::ErrorKind::InvalidData)
    {
        lock(&shared.state)
            .devices
            .attempt(now_ms(), principal.as_deref())
            .ok();
    }
    result
}

struct TcpShutdownGuard(Arc<Mutex<TcpStream>>);
impl Drop for TcpShutdownGuard {
    fn drop(&mut self) {
        crate::alloc::purge();
        lock(&self.0).shutdown(Shutdown::Both).ok();
    }
}

struct UnixShutdownGuard(Option<UnixStream>);
impl Drop for UnixShutdownGuard {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done.shutdown(Shutdown::Both).ok();
        }
        crate::alloc::purge();
    }
}

/// 암호화 페이로드 하나는 IPC 프레임 하나다. 연결이 끊기면 이 pair만 닫는다.
fn bridge(
    mut socket: TcpStream,
    channel: Channel,
    device_id: String,
    registry: Arc<Registry>,
    hello: ServerHello,
    guard: &mut Connected,
) -> io::Result<()> {
    let (mut local, server) = krill_proto::os::socket_pair()?;
    let server_stop = server.try_clone()?;
    let mut outgoing = local.try_clone()?;
    let output = Arc::new(Mutex::new(socket.try_clone()?));
    let (sealer, mut opener) = channel.split();
    let sealer = Arc::new(Mutex::new(sealer));
    let (c, w) = (Arc::clone(&sealer), Arc::clone(&output));
    // 응답과 변경 피드 푸시가 같은 순서로 봉인·전송되도록 출력 잠금을 봉인까지 쥔다(nonce 순서 = 전송 순서).
    // 쓰기 실패(부분 쓰기 포함)는 WS 프레이밍을 깨므로 소켓을 닫아 연결을 끝낸다. WouldBlock도 예외가 아니다.
    // 송수신 암호기를 분리해 네트워크 쓰기 동안 수신 복호화가 절대 막히지 않는다.
    let send = Arc::new(move |frame: &[u8]| -> io::Result<()> {
        let mut out = lock(&w);
        let sealed = lock(&c).seal(frame);
        let result = sealed.and_then(|sealed| ws::write(&mut *out, ws::BINARY, &sealed));
        if result.is_err() {
            out.shutdown(Shutdown::Both).ok();
        }
        result
    });
    let feed = super::pwa_rpc::feed::Feed::new(Arc::downgrade(&registry), {
        let send = Arc::clone(&send);
        move |frame: &[u8]| send(frame)
    });
    let w = Arc::clone(&output);
    let reader = thread::Builder::new()
        .name("mobile-out".into())
        .stack_size(STACK)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            let _guard = TcpShutdownGuard(w);
            if let Ok(result) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
                    let mut frame = Vec::new();
                    while ipc::read_raw_frame_into(&mut outgoing, &mut frame)? {
                        let large = frame.len() > 8 * 1024;
                        send(&frame)?;
                        if large {
                            frame = Vec::new();
                            crate::alloc::purge();
                        } else {
                            frame.clear();
                        }
                    }
                    Ok(())
                }))
            {
                result
            } else {
                tracing::error!("mobile-out thread panicked");
                Err(io::Error::other("mobile-out panicked"))
            }
        })?;
    let installed = Arc::clone(&feed);
    let worker = thread::Builder::new()
        .name("mobile-ipc".into())
        .stack_size(RPC_STACK)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            // server_stop 복제가 fd를 붙잡고 있어 serve가 끝나도 local 쪽에 EOF가 오지 않는다.
            // 레지스트리가 먼저 끝내면(첫 요청 기한 초과·세션 종료·패닉) 여기서 닫아 WS도 닫히게 한다.
            let _done = UnixShutdownGuard(server.try_clone().ok());
            let _device_guard = super::push::install_current_device(device_id);
            installed.install();
            if let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                registry.serve_mobile(server, &hello)
            })) {
                result
            } else {
                tracing::error!("mobile-ipc thread panicked");
                Err(io::Error::other("mobile-ipc panicked"))
            }
        });
    let result = if worker.is_ok() {
        (|| -> io::Result<()> {
            let mut idle = 0u8;
            let mut last_mono = Instant::now();
            let mut last_wall = SystemTime::now();
            loop {
                // 프레임 경계에서만 유휴를 판정한다. 프레임 중간 타임아웃은 손상이므로 치명으로 둔다.
                let peeked = socket.peek(&mut [0]);
                let now_mono = Instant::now();
                let now_wall = SystemTime::now();
                let mono_elapsed = now_mono.saturating_duration_since(last_mono);
                let wall_elapsed = now_wall.duration_since(last_wall).unwrap_or_default();
                last_mono = now_mono;
                last_wall = now_wall;
                let woke_from_sleep = wall_elapsed > mono_elapsed.saturating_add(SLEEP_JUMP);
                match peeked {
                    Ok(0) => return Ok(()),
                    Ok(_) => idle = 0,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        idle = if woke_from_sleep {
                            idle.saturating_add(1).max(IDLE_PINGS.saturating_sub(1))
                        } else {
                            idle.saturating_add(1)
                        };
                        if idle >= IDLE_PINGS {
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        ws::write(&mut *lock(&output), 9, &[])?;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
                let (opcode, body) = ws::read_with_ping(&mut socket, |payload| {
                    ws::write(&mut *lock(&output), 10, payload)
                })?;
                match opcode {
                    ws::BINARY => {
                        let frame = opener.open(&body)?;
                        let mut bytes = frame.as_slice();
                        ipc::read_frame(&mut bytes)?.ok_or_else(invalid)?;
                        if !bytes.is_empty() {
                            return Err(invalid());
                        }
                        local.write_all(&frame)?;
                    }
                    9 => ws::write(&mut *lock(&output), 10, &body)?,
                    10 => {}
                    8 => return Ok(()),
                    _ => return Err(invalid()),
                }
            }
        })()
    } else {
        Err(io::Error::other("mobile IPC worker unavailable"))
    };
    local.shutdown(Shutdown::Both).ok();
    server_stop.shutdown(Shutdown::Both).ok();
    socket.shutdown(Shutdown::Both).ok();
    feed.cancel();
    // Free the connection slot before joining worker/feed threads so desktop UI clears
    // immediately and reconnecting clients cannot hit MAX_CONNECTIONS while an RPC winds down.
    guard.release();
    feed.stop();
    reader.join().ok();
    if let Ok(worker) = worker {
        worker.join().ok();
    }
    result
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(all(test, unix))]
mod handoff_regression_tests {
    use super::*;

    #[expect(clippy::unwrap_used, reason = "test helper")]
    fn gateway_with_loopback_route() -> (Arc<Registry>, Arc<Gateway>) {
        let registry = Arc::new(Registry::new(None, None));
        registry
            .start_mobile(ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            })
            .unwrap();
        let gateway = Arc::clone(registry.mobile_gateway().unwrap());
        let reply = gateway.request(MobileRequest::MintPairingTicket {
            mode: ConnectMode::Lan,
            custom_address: Some("127.0.0.1:0".into()),
            rotate: true,
        });
        assert!(
            matches!(reply, MobileReply::PairingOffer { .. }),
            "{reply:?}"
        );
        (registry, gateway)
    }

    #[test]
    fn repeated_install_handoff_preserves_a_valid_offer_then_renews_near_expiry() {
        let (_registry, gateway) = gateway_with_loopback_route();
        // Open desktop QR ticket must survive install_handoff untouched.
        let desktop_ticket = lock(&gateway.shared.state)
            .devices
            .mint(now_ms(), true)
            .unwrap();
        assert_eq!(gateway.install_handoff()["ok"], true);
        let first = lock(&gateway.shared.state)
            .devices
            .install_ticket(now_ms())
            .unwrap()
            .clone();
        assert_eq!(
            lock(&gateway.shared.state)
                .devices
                .ticket(now_ms())
                .unwrap()
                .token,
            desktop_ticket.token,
            "install_handoff must not clobber an open desktop QR ticket"
        );
        assert_eq!(gateway.install_handoff()["ok"], true);
        assert_eq!(
            lock(&gateway.shared.state)
                .devices
                .install_ticket(now_ms())
                .unwrap()
                .token,
            first.token
        );
        let nearly_expired = lock(&gateway.shared.state)
            .devices
            .mint_install(now_ms() - 299_000, true)
            .unwrap();
        assert_eq!(gateway.install_handoff()["ok"], true);
        let state = lock(&gateway.shared.state);
        let renewed = state.devices.install_ticket(now_ms()).unwrap();
        assert_ne!(renewed.token, nearly_expired.token);
        assert!(renewed.expires_at_ms > nearly_expired.expires_at_ms + 298_000);
    }

    #[test]
    fn install_handoff_rotates_a_nearly_expired_ticket() {
        let (_registry, gateway) = gateway_with_loopback_route();
        let old = lock(&gateway.shared.state)
            .devices
            .mint_install(now_ms() - 299_000, true)
            .unwrap();
        assert_eq!(gateway.install_handoff()["ok"], true);
        let state = lock(&gateway.shared.state);
        let ticket = state.devices.install_ticket(now_ms()).unwrap();
        assert_ne!(ticket.token, old.token);
        assert!(ticket.expires_at_ms > old.expires_at_ms + 298_000);
    }

    #[test]
    fn connected_guard_releases_slot_immediately_before_drop() {
        let (_registry, gateway) = gateway_with_loopback_route();
        let shared = Arc::clone(&gateway.shared);
        let (sock, _peer) = krill_proto::os::socket_pair().unwrap();
        let id = 99_u64;
        lock(&shared.state).connections.insert(
            id,
            Connection {
                accepted: Instant::now(),
                device: Some("dev-direct-1".into()),
                socket: ShutdownHandle::Unix(sock),
            },
        );
        let mut guard = Connected {
            shared: Arc::clone(&shared),
            id,
            released: false,
        };
        assert!(lock(&shared.state).connections.contains_key(&id));
        guard.release();
        assert!(!lock(&shared.state).connections.contains_key(&id));
        // Re-inserting under the same id later must not be touched by Drop of an already-released guard.
        let (sock2, _peer2) = krill_proto::os::socket_pair().unwrap();
        lock(&shared.state).connections.insert(
            id,
            Connection {
                accepted: Instant::now(),
                device: Some("dev-direct-2".into()),
                socket: ShutdownHandle::Unix(sock2),
            },
        );
        drop(guard);
        assert!(lock(&shared.state).connections.contains_key(&id));
    }
}
