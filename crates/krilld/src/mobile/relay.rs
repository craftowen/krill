//! `krill-rendezvous` Durable Object WebSocket Hibernation 멀티플렉싱 E2EE 릴레이 클라이언트.
//! 데몬(`krilld`)이 아웃바운드 WebSocket 1개로 DO에 연결해 다중 모바일 클라이언트(`conn_id`)의
//! 1-RTT 파이프라인 핸드셰이크·RPC·터미널 스트림을 종단간 암호화(E2EE v2) 그대로 중계한다.
use super::devices::{decode_hex, hex};
use super::e2ee::{Channel, Endpoint, MAX_PLAINTEXT, Sealer, invalid, random};
use super::gateway::{
    AUTH_TIMEOUT, AuthHello, AuthProof, Connection, MAX_CONNECTIONS, MAX_PENDING, RPC_STACK,
    Shared, ShutdownHandle, TIMEOUT, authenticated_reply, now_ms,
};
use super::ws;
use crate::registry::Registry;
use crate::session::lock;
use krill_proto::ipc::{self, ServerHello};
use krill_proto::os::net::UnixStream;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// 릴레이 랑데부 신원. 비밀은 Debug·프로세스 인자로 노출하지 않는다.
#[derive(Clone)]
pub(super) struct Publication {
    pub origin: String,
    pub rid: String,
    pub key: String,
    pub session: Option<super::relay_auth::Session>,
}
impl std::fmt::Debug for Publication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Publication").finish_non_exhaustive()
    }
}

pub const MUX_OPEN: u8 = 1;
pub const MUX_TEXT: u8 = 2;
pub const MUX_BINARY: u8 = 3;
pub const MUX_CLOSE: u8 = 4;

mod mailbox;
use mailbox::Mailbox;

const STACK: usize = 128 * 1024;
const OUTBOX_BYTES: usize = 4 * MAX_PLAINTEXT;
const OUTBOX_ITEMS: usize = 256;
const MAX_PENDING_CLOSES: usize = 256;
const PEER_QUEUE_BYTES: usize = 2 * MAX_PLAINTEXT;
const READ_BUDGET: usize = 64 * 1024;
const MAX_RX_BUFFER: usize = MAX_PLAINTEXT + 80;
const PING: Duration = Duration::from_secs(20);
const PONG_TIMEOUT: Duration = Duration::from_secs(10);
const SLEEP_JUMP: Duration = Duration::from_secs(5);
const NUDGE_COOLDOWN: Duration = Duration::from_secs(2);
const HTTP_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// TLS + Pages/DO 업그레이드 핸드셰이크 읽기 예산. Cloudflare 콜드 경로에서 5초 `WouldBlock` 타임아웃을 막는다.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(12);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Close code for a full relay. client.js reads 1013 as an auth cooldown and waits 65s.
const RETRY_CLOSE: u16 = 1011;

pub fn encode_mux(kind: u8, conn_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len().saturating_add(5));
    out.push(kind);
    out.extend_from_slice(&conn_id.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode_mux(bytes: &[u8]) -> io::Result<(u8, u32, &[u8])> {
    let kind = *bytes.first().ok_or_else(invalid)?;
    let id_slice = bytes.get(1..5).ok_or_else(invalid)?;
    let conn_id = u32::from_be_bytes(id_slice.try_into().map_err(|_| invalid())?);
    let payload = bytes.get(5..).ok_or_else(invalid)?;
    Ok((kind, conn_id, payload))
}

#[derive(Debug, Default)]
struct StopState {
    stopped: bool,
    retry_gen: u64,
    assets_gen: u64,
}

#[derive(Debug, Default)]
struct Stop {
    state: Mutex<StopState>,
    changed: Condvar,
}
impl Stop {
    fn cancelled(&self) -> bool {
        lock(&self.state).stopped
    }
    fn retry_gen(&self) -> u64 {
        lock(&self.state).retry_gen
    }
    fn assets_gen(&self) -> u64 {
        lock(&self.state).assets_gen
    }
    /// 백오프 대기. 반환값은 `(중단 여부, 외부 재시도 깨움 여부)`.
    fn wait_retry(&self, delay: Duration, seen_gen: &mut u64) -> (bool, bool) {
        let guard = lock(&self.state);
        let target = *seen_gen;
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, delay, |s| !s.stopped && s.retry_gen == target)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let nudged = guard.retry_gen != target;
        *seen_gen = guard.retry_gen;
        (guard.stopped, nudged)
    }
    /// 에셋 감시 대기. 반환값은 `(중단 여부, 외부 깨움 여부)`.
    fn wait_assets(&self, delay: Duration, seen_gen: &mut u64) -> (bool, bool) {
        let guard = lock(&self.state);
        let target = *seen_gen;
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, delay, |s| !s.stopped && s.assets_gen == target)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let nudged = guard.assets_gen != target;
        *seen_gen = guard.assets_gen;
        (guard.stopped, nudged)
    }
    fn nudge_retry(&self) {
        let mut guard = lock(&self.state);
        if !guard.stopped {
            guard.retry_gen = guard.retry_gen.wrapping_add(1);
            self.changed.notify_all();
        }
    }
    fn nudge_assets(&self) {
        let mut guard = lock(&self.state);
        if !guard.stopped {
            guard.assets_gen = guard.assets_gen.wrapping_add(1);
            self.changed.notify_all();
        }
    }
    fn cancel(&self) {
        lock(&self.state).stopped = true;
        self.changed.notify_all();
    }
}

pub(super) struct RelayClient {
    connected: Arc<AtomicBool>,
    ever_connected: Arc<AtomicBool>,
    settled: Arc<AtomicBool>,
    last_error_transient: Arc<AtomicBool>,
    assets: Arc<AtomicBool>,
    assets_missing: Arc<AtomicBool>,
    probe_now: Arc<AtomicBool>,
    stop: Arc<Stop>,
    last_nudge: Mutex<Option<Instant>>,
    wake_tx: Mutex<Option<UnixStream>>,
}
impl std::fmt::Debug for RelayClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayClient")
            .field("connected", &self.connected.load(Ordering::Acquire))
            .field("settled", &self.settled.load(Ordering::Acquire))
            .field("assets", &self.assets.load(Ordering::Acquire))
            .field(
                "assets_missing",
                &self.assets_missing.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}
impl Drop for RelayClient {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(mut tx) = lock(&self.wake_tx).take() {
            tx.write_all(&[1]).ok();
        }
    }
}

#[derive(Clone)]
struct Outbox {
    tx: Arc<Mailbox<Vec<u8>>>,
    closes: Arc<Mutex<VecDeque<(u32, u16)>>>,
    wake: Arc<Mutex<UnixStream>>,
}
impl Outbox {
    fn new(tx: Arc<Mailbox<Vec<u8>>>, wake: Arc<Mutex<UnixStream>>) -> Self {
        Self {
            tx,
            closes: Arc::new(Mutex::new(VecDeque::new())),
            wake,
        }
    }
    fn has_pending(&self) -> bool {
        !self.tx.is_empty() || !lock(&self.closes).is_empty()
    }
    fn send_mux(&self, kind: u8, conn_id: u32, payload: &[u8]) -> io::Result<()> {
        self.tx.send(
            conn_id,
            encode_mux(kind, conn_id, payload),
            payload.len().saturating_add(5),
        )?;
        lock(&self.wake).write_all(&[1]).ok();
        Ok(())
    }
    fn send_mux_timeout(
        &self,
        kind: u8,
        conn_id: u32,
        payload: &[u8],
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<()> {
        self.tx.send_timeout(
            conn_id,
            encode_mux(kind, conn_id, payload),
            payload.len().saturating_add(5),
            timeout,
            cancelled,
        )?;
        lock(&self.wake).write_all(&[1]).ok();
        Ok(())
    }
    fn wake_senders(&self) {
        self.tx.wake_senders();
    }
    fn send_close(&self, conn_id: u32, code: u16) {
        // 정상 여유 시에는 같은 conn_id의 직전 응답 뒤에 닫힘이 전달되도록 일반 FIFO 큐에 넣는다.
        match self.send_mux(MUX_CLOSE, conn_id, &code.to_be_bytes()) {
            Ok(()) => return,
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => {
                lock(&self.wake).write_all(&[1]).ok();
                return;
            }
            Err(_) => {}
        }
        // 데이터 큐가 포화된 경우 닫히는 피어의 미전송 데이터를 회수하고 전용 우선 닫힘 큐로 우회해
        // 다른 정상 클라이언트의 릴레이 연결 전체를 끊지 않고 닫힘을 전달한다.
        self.tx.drop_peer(conn_id);
        let overflow = {
            let mut closes = lock(&self.closes);
            if closes.iter().any(|&(id, _)| id == conn_id) {
                false
            } else if closes.len() >= MAX_PENDING_CLOSES {
                true
            } else {
                closes.push_back((conn_id, code));
                false
            }
        };
        if overflow {
            // 우선 닫힘 큐마저 가득 찼을 때만 최후 수단으로 릴레이를 재시작한다.
            self.tx.close();
        }
        lock(&self.wake).write_all(&[1]).ok();
    }
}

struct MuxSession {
    tx: Arc<Mailbox<(u8, Vec<u8>)>>,
    stream: UnixStream,
}

enum Transport {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}
impl Transport {
    fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &s.sock,
        }
    }
    fn write_masked(&mut self, opcode: u8, body: &[u8]) -> io::Result<()> {
        let mask_bytes = random()?;
        let mask: [u8; 4] = mask_bytes
            .get(..4)
            .ok_or_else(invalid)?
            .try_into()
            .map_err(|_| invalid())?;
        let frame = ws::encode_masked(opcode, body, mask)?;
        self.tcp().set_nonblocking(false)?;
        let res = match self {
            Self::Plain(s) => s.write_all(&frame).and_then(|()| s.flush()),
            // StreamOwned drains TLS records between partial plaintext writes.
            // Writing the whole frame into conn.writer() first exhausts rustls'
            // 64 KiB buffer on large snapshots and disconnects every client.
            Self::Tls(s) => s.write_all(&frame).and_then(|()| s.flush()),
        };
        self.tcp().set_nonblocking(true).ok();
        res
    }
    fn read_available(&mut self, rx_buf: &mut Vec<u8>) -> io::Result<(bool, bool)> {
        self.tcp().set_nonblocking(true)?;
        let mut budget = READ_BUDGET;
        let mut chunk = [0_u8; 8192];
        match self {
            Self::Plain(socket) => loop {
                let room = read_room(rx_buf, budget);
                if room == 0 {
                    return Ok((true, true));
                }
                match socket.read(chunk.get_mut(..room).ok_or_else(invalid)?) {
                    Ok(0) => return Ok((false, false)),
                    Ok(n) => {
                        rx_buf.extend_from_slice(chunk.get(..n).ok_or_else(invalid)?);
                        budget -= n;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok((true, false)),
                    Err(e) => return Err(e),
                }
            },
            Self::Tls(stream) => loop {
                loop {
                    let room = read_room(rx_buf, budget);
                    if room == 0 {
                        return Ok((true, true));
                    }
                    match stream
                        .conn
                        .reader()
                        .read(chunk.get_mut(..room).ok_or_else(invalid)?)
                    {
                        // rustls Reader::read는 미도달 데이터일 때 WouldBlock을, CloseNotify 수신 후
                        // 평문을 모두 소비한 정상 EOF일 때 Ok(0)을 반환한다.
                        Ok(0) => return Ok((false, false)),
                        Ok(n) => {
                            rx_buf.extend_from_slice(chunk.get(..n).ok_or_else(invalid)?);
                            budget -= n;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(e),
                    }
                }
                match stream.conn.read_tls(&mut stream.sock) {
                    Ok(0) => return Ok((false, false)),
                    Ok(_) => {
                        let io_state = stream
                            .conn
                            .process_new_packets()
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                        if stream.conn.wants_write() {
                            stream.sock.set_nonblocking(false)?;
                            let flush_res = (|| -> io::Result<()> {
                                while stream.conn.wants_write() {
                                    stream.conn.write_tls(&mut stream.sock)?;
                                }
                                Ok(())
                            })();
                            stream.sock.set_nonblocking(true).ok();
                            flush_res?;
                        }
                        if io_state.peer_has_closed() && io_state.plaintext_bytes_to_read() == 0 {
                            return Ok((false, false));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok((true, false)),
                    Err(e) => return Err(e),
                }
            },
        }
    }
}
fn read_room(rx_buf: &[u8], budget: usize) -> usize {
    8192.min(budget)
        .min(MAX_RX_BUFFER.saturating_sub(rx_buf.len()))
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}
impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

pub(super) fn tls_config() -> io::Result<Arc<rustls::ClientConfig>> {
    static CONFIG: OnceLock<Option<Arc<rustls::ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .ok()?
                .with_root_certificates(roots)
                .with_no_client_auth();
            Some(Arc::new(cfg))
        })
        .clone()
        .ok_or_else(|| io::Error::other("Failed to initialize rustls ClientConfig"))
}

pub(super) fn parse_origin(origin: &str) -> io::Result<(bool, String, String, u16)> {
    let (tls, rest, default_port) = if let Some(r) = origin.strip_prefix("https://") {
        (true, r, 443_u16)
    } else if let Some(r) = origin.strip_prefix("http://") {
        (false, r, 80_u16)
    } else {
        return Err(invalid());
    };
    let host_port = rest.split('/').next().ok_or_else(invalid)?;
    if host_port.is_empty() {
        return Err(invalid());
    }
    let (host, port) = if let Some((h, p)) = host_port.rsplit_once(':') {
        let port: u16 = p.parse().map_err(|_| invalid())?;
        (h.to_owned(), port)
    } else {
        (host_port.to_owned(), default_port)
    };
    Ok((tls, host_port.to_owned(), host, port))
}

struct RelaySupervisorGuard {
    connected: Arc<AtomicBool>,
    settled: Arc<AtomicBool>,
    stop: Arc<Stop>,
    shared: Arc<Shared>,
}
impl Drop for RelaySupervisorGuard {
    fn drop(&mut self) {
        self.connected.store(false, Ordering::Release);
        self.settled.store(true, Ordering::Release);
        {
            let mut s = lock(&self.shared.state);
            if s.relay
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(&r.stop, &self.stop))
            {
                s.relay = None;
            }
        }
        self.shared.wake();
    }
}

impl RelayClient {
    pub fn start(
        publication: Publication,
        shared: &Arc<Shared>,
        registry: &Weak<Registry>,
        hello: &ServerHello,
    ) -> io::Result<Self> {
        let (wake_tx, wake_rx) = krill_proto::os::socket_pair()?;
        wake_tx.set_nonblocking(true)?;
        wake_rx.set_nonblocking(true)?;
        let wake_clone = wake_tx.try_clone()?;
        let connected = Arc::new(AtomicBool::new(false));
        let ever_connected = Arc::new(AtomicBool::new(false));
        let settled = Arc::new(AtomicBool::new(false));
        let last_error_transient = Arc::new(AtomicBool::new(false));
        let assets = Arc::new(AtomicBool::new(false));
        let assets_missing = Arc::new(AtomicBool::new(false));
        let probe_now = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(Stop::default());
        let (c_flag, ec_flag, set_flag, tr_flag, a_flag, am_flag, p_flag, s_flag) = (
            Arc::clone(&connected),
            Arc::clone(&ever_connected),
            Arc::clone(&settled),
            Arc::clone(&last_error_transient),
            Arc::clone(&assets),
            Arc::clone(&assets_missing),
            Arc::clone(&probe_now),
            Arc::clone(&stop),
        );
        let (sh, reg, h) = (Arc::clone(shared), registry.clone(), hello.clone());
        thread::Builder::new()
            .name("mobile-relay".into())
            .stack_size(STACK)
            .spawn(move || {
                crate::alloc::mobile_thread().ok();
                let _guard = RelaySupervisorGuard {
                    connected: Arc::clone(&c_flag),
                    settled: Arc::clone(&set_flag),
                    stop: Arc::clone(&s_flag),
                    shared: Arc::clone(&sh),
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    supervise_loop(
                        &publication,
                        wake_tx,
                        wake_rx,
                        &c_flag,
                        &ec_flag,
                        &set_flag,
                        &tr_flag,
                        &a_flag,
                        &am_flag,
                        &p_flag,
                        &s_flag,
                        &sh,
                        &reg,
                        &h,
                    );
                }))
                .is_err()
                {
                    tracing::error!("mobile-relay supervisor thread panicked");
                }
            })?;
        Ok(Self {
            connected,
            ever_connected,
            settled,
            last_error_transient,
            assets,
            assets_missing,
            probe_now,
            stop,
            last_nudge: Mutex::new(None),
            wake_tx: Mutex::new(Some(wake_clone)),
        })
    }
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }
    pub fn ever_connected(&self) -> bool {
        self.ever_connected.load(Ordering::Acquire)
    }
    pub fn settled(&self) -> bool {
        self.settled.load(Ordering::Acquire)
    }
    pub fn last_error_transient(&self) -> bool {
        self.last_error_transient.load(Ordering::Acquire)
    }
    /// 고정 출처가 이 빌드의 manifest.json에 404를 명시적으로 응답했는지(일시적 네트워크 오류와 구별).
    pub fn assets_missing(&self) -> bool {
        self.assets_missing.load(Ordering::Acquire)
    }
    /// 릴레이로 새 기기를 짝지을 수 있는지: 연결됐고 고정 출처에 현재 에셋 해시가 배포돼 있다(QR이 404가 아니다).
    pub fn pairing(&self) -> bool {
        self.connected() && self.assets.load(Ordering::Acquire)
    }
    /// 네트워크 변경이나 페어링 요청 시 백오프·에셋 감시 대기를 즉시 깨운다.
    /// `probe_live`가 참이고 현재 연결 중이면 즉시 WebSocket Ping으로 생존 여부를 확인한다.
    pub fn nudge(&self, probe_live: bool) {
        let now = Instant::now();
        {
            let mut last = lock(&self.last_nudge);
            if last.is_some_and(|at| now.saturating_duration_since(at) < NUDGE_COOLDOWN) {
                return;
            }
            *last = Some(now);
        }
        if !self.assets.load(Ordering::Acquire) {
            self.stop.nudge_assets();
        }
        if self.connected() {
            if probe_live {
                self.probe_now.store(true, Ordering::Release);
                if let Some(tx) = lock(&self.wake_tx).as_mut() {
                    tx.write_all(&[1]).ok();
                }
            }
        } else {
            self.stop.nudge_retry();
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum CloseSource {
    WsClose(Option<u16>),
    CleanEof,
    Cancelled,
}

/// 최소 연결 유지 시간. 이보다 짧게 끊긴 경우 백오프를 200ms로 초기화하지 않아 초당 5회 재연결 폭주를 막는다.
/// 최대 백오프(30초)보다 길어야 한다. 짧으면 같은 키의 데몬 둘이 DO에서 서로를 Host replaced로 밀어낼 때
/// 30초 버틴 쪽이 다시 200ms로 돌아가 밀어내기가 두 배로 잦아진다(연결마다 `AuthStore` RPC 3번).
const MIN_HEALTHY_UPTIME: Duration = Duration::from_secs(60);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
/// 일반 네트워크 단절·DO 엣지 재활용(1012/권한 거부 외)의 빠른 복구 임계치 및 백오프 상한.
const MIN_TRANSIENT_HEALTHY_UPTIME: Duration = Duration::from_secs(5);
const MAX_TRANSIENT_RETRY_DELAY: Duration = Duration::from_secs(10);
const _: () = assert!(MIN_HEALTHY_UPTIME.as_secs() > MAX_RETRY_DELAY.as_secs());

fn is_transient_connect_error(err: &io::Error) -> bool {
    !matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput
    )
}

fn jittered_delay(base: Duration) -> Duration {
    let ms = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
    if ms < 5 {
        return base;
    }
    let rand_byte = random()
        .ok()
        .and_then(|b| b.first().copied())
        .unwrap_or(128);
    let factor_permille = 800_u64 + (u64::from(rand_byte) * 400 / 255);
    Duration::from_millis((ms.saturating_mul(factor_permille) / 1000).max(1))
}

#[expect(clippy::too_many_arguments, reason = "내부 감시 루프 컨텍스트 전달")]
fn supervise_loop(
    publication: &Publication,
    wake_tx: UnixStream,
    mut wake_rx: UnixStream,
    connected: &Arc<AtomicBool>,
    ever_connected: &Arc<AtomicBool>,
    settled: &Arc<AtomicBool>,
    last_error_transient: &Arc<AtomicBool>,
    assets: &Arc<AtomicBool>,
    assets_missing: &Arc<AtomicBool>,
    probe_now: &Arc<AtomicBool>,
    stop: &Arc<Stop>,
    shared: &Arc<Shared>,
    registry: &Weak<Registry>,
    hello: &ServerHello,
) {
    // 고정 출처에 이 앱 버전이 없으면 새 QR만 404가 되므로 게이트웨이는 새 페어링을 거절한다. 릴레이는 그래도 붙는다:
    // 이미 짝지은 PWA(이전 해시)는 릴레이로 계속 접속해야 하고, 해시는 UI 식별용이지 프로토콜이 아니다.
    match publication_status(publication) {
        Some(200) => {
            assets.store(true, Ordering::Release);
            assets_missing.store(false, Ordering::Release);
        }
        status => {
            if status == Some(404) {
                assets_missing.store(true, Ordering::Release);
            }
            watch_assets(
                publication.clone(),
                Arc::clone(assets),
                Arc::clone(assets_missing),
                Arc::clone(stop),
                Arc::clone(shared),
            );
        }
    }
    let wake_writer = Arc::new(Mutex::new(wake_tx));
    let mut delay = Duration::from_millis(200);
    let mut seen_retry_gen = stop.retry_gen();
    while !stop.cancelled() {
        let mut connected_at: Option<Instant> = None;
        let res = if let Ok(res) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_once(
                publication,
                &wake_writer,
                &mut wake_rx,
                connected,
                ever_connected,
                settled,
                last_error_transient,
                assets,
                probe_now,
                &mut connected_at,
                stop,
                shared,
                registry,
                hello,
            )
        })) {
            res
        } else {
            tracing::error!("mobile-relay run_once panicked; backing off");
            Err(io::Error::other("mobile relay panicked"))
        };
        let transient = match &res {
            Err(err) => is_transient_connect_error(err),
            Ok(CloseSource::WsClose(Some(1012))) => false,
            Ok(_) => true,
        };
        last_error_transient.store(transient, Ordering::Release);
        let first_settle = !settled.swap(true, Ordering::AcqRel);
        let was_connected = connected.swap(false, Ordering::AcqRel);
        let uptime_ms = connected_at.map_or(0, |at| {
            u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        if was_connected || first_settle {
            shared.wake();
        }
        let healthy_threshold = if transient {
            MIN_TRANSIENT_HEALTHY_UPTIME
        } else {
            MIN_HEALTHY_UPTIME
        };
        let max_delay = if transient {
            MAX_TRANSIENT_RETRY_DELAY
        } else {
            MAX_RETRY_DELAY
        };
        if was_connected && connected_at.is_some_and(|at| at.elapsed() >= healthy_threshold) {
            delay = Duration::from_millis(200);
        }
        if stop.cancelled() {
            return;
        }
        let (close_source, close_code) = match &res {
            Ok(CloseSource::WsClose(code)) => ("ws_close", *code),
            Ok(CloseSource::CleanEof) => ("eof", None),
            Ok(CloseSource::Cancelled) => ("cancelled", None),
            Err(_) => ("error", None),
        };
        let wait_delay = jittered_delay(delay.min(max_delay));
        // 호스트 소켓이 끊기면 DO가 붙어 있던 휴대폰을 모두 1012로 닫으므로, 원인과 유지 시간을 남긴다.
        tracing::info!(
            ok = res.is_ok(),
            source = close_source,
            close_code,
            uptime_ms,
            kind = ?res.as_ref().err().map(io::Error::kind),
            errno = res.as_ref().err().and_then(io::Error::raw_os_error),
            was_connected,
            delay = ?wait_delay,
            "mobile DO relay disconnected; backing off"
        );
        let (stopped, nudged) = stop.wait_retry(wait_delay, &mut seen_retry_gen);
        if stopped {
            return;
        }
        if nudged {
            delay = Duration::from_millis(200);
        } else {
            delay = (delay * 2).min(max_delay);
        }
    }
}

/// 늦게 배포된 에셋이나 기동 시 일시적 네트워크 오류를 짧은 백오프로 다시 확인한다.
fn watch_assets(
    publication: Publication,
    assets: Arc<AtomicBool>,
    assets_missing: Arc<AtomicBool>,
    stop: Arc<Stop>,
    shared: Arc<Shared>,
) {
    thread::Builder::new()
        .name("mobile-assets".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut wait = Duration::from_secs(1);
            let mut seen_assets_gen = stop.assets_gen();
            loop {
                let (stopped, nudged) = stop.wait_assets(wait, &mut seen_assets_gen);
                if stopped {
                    return;
                }
                match publication_status(&publication) {
                    Some(200) => {
                        assets_missing.store(false, Ordering::Release);
                        assets.store(true, Ordering::Release);
                        shared.wake();
                        return;
                    }
                    Some(404) => {
                        assets_missing.store(true, Ordering::Release);
                        shared.wake();
                        wait = Duration::from_secs(60);
                    }
                    _ => {
                        wait = if nudged {
                            Duration::from_secs(1)
                        } else {
                            (wait * 2).min(Duration::from_secs(60))
                        };
                    }
                }
            }
        })
        .ok();
}

/// 현재 에셋 해시가 고정 출처에 배포돼 있는지 HTTP 상태 코드를 조회한다. 네트워크 IO는 상태 락 밖에서 수행한다.
fn publication_status(publication: &Publication) -> Option<u16> {
    let path = format!("/m/{}/manifest.json", super::pwa::asset_hash());
    http_status_at(&publication.origin, &path, HTTP_STATUS_TIMEOUT)
}

/// 외부 `curl` 프로세스 없이 내장 TCP/TLS 연결로 HTTP/1.1 상태 코드만 확인한다.
fn http_status_at(origin: &str, path: &str, timeout: Duration) -> Option<u16> {
    let (tls, host_header, host, port) = parse_origin(origin).ok()?;
    let addrs: Vec<SocketAddr> = (host.as_str(), port).to_socket_addrs().ok()?.collect();
    let tcp = connect_any_addr(&addrs, timeout).ok()?;
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(timeout)).ok();
    tcp.set_write_timeout(Some(timeout)).ok();
    let mut transport = if tls {
        let cfg = tls_config().ok()?;
        let server_name = rustls_pki_types::ServerName::try_from(host).ok()?;
        let conn = rustls::ClientConnection::new(cfg, server_name).ok()?;
        Transport::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
    } else {
        Transport::Plain(tcp)
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: krilld\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    transport.write_all(req.as_bytes()).ok()?;
    transport.flush().ok()?;
    let mut line = Vec::with_capacity(64);
    let mut byte = [0_u8; 1];
    while line.len() < 256 {
        match transport.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                let [b] = byte;
                if b == b'\n' {
                    break;
                }
                if b != b'\r' {
                    line.push(b);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let status_line = std::str::from_utf8(&line).ok()?;
    let mut parts = status_line.split_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/1.") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

#[expect(clippy::too_many_arguments, reason = "단일 세션 루프 인자 전달")]
fn run_once(
    publication: &Publication,
    wake_writer: &Arc<Mutex<UnixStream>>,
    wake_rx: &mut UnixStream,
    connected: &Arc<AtomicBool>,
    ever_connected: &Arc<AtomicBool>,
    settled: &Arc<AtomicBool>,
    last_error_transient: &Arc<AtomicBool>,
    assets: &Arc<AtomicBool>,
    probe_now: &Arc<AtomicBool>,
    connected_at: &mut Option<Instant>,
    stop: &Arc<Stop>,
    shared: &Arc<Shared>,
    registry: &Weak<Registry>,
    hello: &ServerHello,
) -> io::Result<CloseSource> {
    // 로그인 세션이 없으면 연결을 맺기 전에 거절한다.
    let session = lock(&shared.state)
        .account
        .session
        .clone()
        .filter(|session| session.valid(&publication.origin, now_ms()))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Sign in with Google to use the relay",
            )
        })?;
    let (tls, host_header, host, port) = parse_origin(&publication.origin)?;
    let addrs: Vec<SocketAddr> = (host.as_str(), port).to_socket_addrs()?.collect();
    let tcp = connect_any_addr(&addrs, TIMEOUT)?;
    tcp.set_nodelay(true)?;
    ws::set_tcp_keepalive(&tcp);
    tcp.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    tcp.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut transport = if tls {
        let cfg = tls_config()?;
        let server_name = rustls_pki_types::ServerName::try_from(host).map_err(|_| invalid())?;
        let conn = rustls::ClientConnection::new(cfg, server_name)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Transport::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
    } else {
        Transport::Plain(tcp)
    };
    let path = format!("/r/{}?hash={}", publication.rid, super::pwa::asset_hash());
    if let Err(error) = ws::connect_client(
        &mut transport,
        &host_header,
        &path,
        &publication.key,
        &session.token,
    ) {
        if error.kind() == io::ErrorKind::PermissionDenied {
            let mut state = lock(&shared.state);
            if state
                .account
                .session
                .as_ref()
                .is_some_and(|current| current.token == session.token)
            {
                state.account.session = None;
                state.publication.session = None;
                super::relay_auth::Session::remove(state.account.dir.as_deref()).ok();
                drop(state);
                shared.wake();
            }
        }
        return Err(error);
    }
    *connected_at = Some(Instant::now());
    probe_now.store(false, Ordering::Release);
    last_error_transient.store(false, Ordering::Release);
    ever_connected.store(true, Ordering::Release);
    connected.store(true, Ordering::Release);
    settled.store(true, Ordering::Release);
    if !assets.load(Ordering::Acquire) {
        stop.nudge_assets();
    }
    shared.wake();

    let out_rx = Arc::new(Mailbox::new(OUTBOX_BYTES, PEER_QUEUE_BYTES, OUTBOX_ITEMS));
    let outbox = Outbox::new(Arc::clone(&out_rx), Arc::clone(wake_writer));
    let mut sessions: HashMap<u32, MuxSession> = HashMap::new();
    let mut rx_buf = Vec::with_capacity(8192);
    let mut decoder = ws::UnmaskedDecoder::default();
    let max_frame = MAX_PLAINTEXT.saturating_add(64);
    let (mut transport_alive, mut read_pending) = transport.read_available(&mut rx_buf)?;
    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut awaiting_pong_since: Option<Instant> = None;
    let mut last_mono = Instant::now();
    let mut last_wall = SystemTime::now();

    let res = (|| -> io::Result<CloseSource> {
        while !stop.cancelled() {
            if out_rx.is_closed() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            prune_closed_sessions(&mut sessions);
            drain_outbox(&mut transport, &outbox)?;
            let mut decoded = 0usize;
            while decoded < 64 {
                let Some((opcode, body)) = decoder.decode(&mut rx_buf, max_frame)? else {
                    break;
                };
                decoded += 1;
                last_rx = Instant::now();
                awaiting_pong_since = None;
                match opcode {
                    ws::BINARY => {
                        handle_mux_frame(&body, &mut sessions, &outbox, shared, registry, hello);
                    }
                    9 => {
                        transport.write_masked(10, &body)?;
                    }
                    10 => {}
                    8 => {
                        let code = body
                            .get(..2)
                            .and_then(|slice| slice.try_into().ok())
                            .map(u16::from_be_bytes);
                        if let Some(code) = code {
                            transport.write_masked(8, &code.to_be_bytes()).ok();
                        } else {
                            transport.write_masked(8, &[]).ok();
                        }
                        return Ok(CloseSource::WsClose(code));
                    }
                    _ => return Err(invalid()),
                }
            }
            if !session.valid(&publication.origin, now_ms()) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let now_mono = Instant::now();
            let now_wall = SystemTime::now();
            let mono_elapsed = now_mono.saturating_duration_since(last_mono);
            let wall_elapsed = now_wall.duration_since(last_wall).unwrap_or_default();
            last_mono = now_mono;
            last_wall = now_wall;
            let woke_from_sleep = wall_elapsed > mono_elapsed.saturating_add(SLEEP_JUMP);
            if let Some(sent_at) = awaiting_pong_since
                && sent_at.elapsed() >= PONG_TIMEOUT
            {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let should_probe = woke_from_sleep || probe_now.swap(false, Ordering::AcqRel);
            if awaiting_pong_since.is_none()
                && (should_probe || (last_ping.elapsed() >= PING && last_rx.elapsed() >= PING))
            {
                transport.write_masked(9, &[])?;
                let ping_now = Instant::now();
                last_ping = ping_now;
                awaiting_pong_since = Some(ping_now);
            }
            if !transport_alive {
                if decoded == 64 {
                    continue;
                }
                return if rx_buf.is_empty() && !decoder.in_progress() {
                    Ok(CloseSource::CleanEof)
                } else {
                    Err(invalid())
                };
            }
            if read_pending || decoded == 64 || outbox.has_pending() {
                (transport_alive, read_pending) = transport.read_available(&mut rx_buf)?;
                continue;
            }
            let wait_dur = if let Some(sent_at) = awaiting_pong_since {
                PONG_TIMEOUT.saturating_sub(sent_at.elapsed())
            } else {
                PING.saturating_sub(last_ping.elapsed())
                    .max(PING.saturating_sub(last_rx.elapsed()))
            };
            wait_io(transport.tcp(), wake_rx, wait_dur);
            if stop.cancelled() {
                return Ok(CloseSource::Cancelled);
            }
            drain_outbox(&mut transport, &outbox)?;
            (transport_alive, read_pending) = transport.read_available(&mut rx_buf)?;
        }
        Ok(CloseSource::Cancelled)
    })();
    for (_, sess) in sessions.drain() {
        sess.tx.close();
        sess.stream.shutdown(Shutdown::Both).ok();
    }
    out_rx.close();
    res
}

fn drain_outbox(transport: &mut Transport, outbox: &Outbox) -> io::Result<()> {
    for _ in 0..32 {
        let next_close = lock(&outbox.closes).pop_front();
        let Some((conn_id, code)) = next_close else {
            break;
        };
        let payload = encode_mux(MUX_CLOSE, conn_id, &code.to_be_bytes());
        transport.write_masked(ws::BINARY, &payload)?;
    }
    let mut sent = 0usize;
    for _ in 0..32 {
        let Ok(payload) = outbox.tx.try_recv() else {
            break;
        };
        sent = sent.saturating_add(payload.len());
        transport.write_masked(ws::BINARY, &payload)?;
        if sent >= 256 * 1024 {
            break;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn wait_io(tcp: &TcpStream, wake_rx: &mut UnixStream, timeout: Duration) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [
        PollFd::new(tcp, PollFlags::IN),
        PollFd::new(&*wake_rx, PollFlags::IN),
    ];
    let ts = Timespec::try_from(timeout).ok();
    poll(&mut fds, ts.as_ref()).ok();
    let mut drain = [0_u8; 64];
    while wake_rx.read(&mut drain).is_ok_and(|n| n > 0) {}
}

#[cfg(windows)]
fn wait_io(tcp: &TcpStream, wake_rx: &mut UnixStream, timeout: Duration) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::os::windows::io::AsSocket as _;
    let mut fds = [
        PollFd::from_borrowed_fd(tcp.as_socket(), PollFlags::RDNORM),
        PollFd::from_borrowed_fd(wake_rx.as_socket(), PollFlags::RDNORM),
    ];
    let ts = Timespec::try_from(timeout).ok();
    poll(&mut fds, ts.as_ref()).ok();
    let mut drain = [0_u8; 64];
    while wake_rx.read(&mut drain).is_ok_and(|n| n > 0) {}
}

#[cfg(not(any(unix, windows)))]
fn wait_io(_tcp: &TcpStream, wake_rx: &mut UnixStream, timeout: Duration) {
    let mut drain = [0_u8; 64];
    while wake_rx.read(&mut drain).is_ok_and(|n| n > 0) {}
    thread::sleep(timeout.min(Duration::from_millis(50)));
}

static PREFERRED_IP_FAMILY: AtomicU8 = AtomicU8::new(0);

fn order_addrs(addrs: &[SocketAddr], preferred_family: u8) -> Vec<SocketAddr> {
    let v4: Vec<SocketAddr> = addrs.iter().copied().filter(SocketAddr::is_ipv4).collect();
    let v6: Vec<SocketAddr> = addrs.iter().copied().filter(SocketAddr::is_ipv6).collect();
    if v4.is_empty() || v6.is_empty() {
        return addrs.to_vec();
    }
    let v4_first = match preferred_family {
        4 => true,
        6 => false,
        _ => addrs.first().is_some_and(SocketAddr::is_ipv4),
    };
    let (mut primary, mut secondary) = if v4_first { (v4, v6) } else { (v6, v4) };
    let mut out = Vec::with_capacity(addrs.len());
    let mut p = primary.drain(..);
    let mut s = secondary.drain(..);
    loop {
        let a = p.next();
        let b = s.next();
        if let Some(addr) = a {
            out.push(addr);
        }
        if let Some(addr) = b {
            out.push(addr);
        }
        if a.is_none() && b.is_none() {
            break;
        }
    }
    out
}

fn connect_any_addr(addrs: &[SocketAddr], total_timeout: Duration) -> io::Result<TcpStream> {
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "relay DNS empty",
        ));
    }
    let ordered = order_addrs(addrs, PREFERRED_IP_FAMILY.load(Ordering::Relaxed));
    let deadline = Instant::now() + total_timeout.max(Duration::from_millis(1));
    let mut last_err: Option<io::Error> = None;
    let total = ordered.len();
    for (idx, addr) in ordered.iter().enumerate() {
        let now = Instant::now();
        if now >= deadline {
            return Err(last_err.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "relay connect timed out")
            }));
        }
        let remaining = deadline.saturating_duration_since(now);
        let remaining_addrs = u32::try_from(total.saturating_sub(idx)).unwrap_or(1).max(1);
        let slice = if remaining_addrs > 1 {
            (remaining / remaining_addrs)
                .min(Duration::from_secs(3))
                .max(Duration::from_millis(250))
                .min(remaining)
        } else {
            remaining
        };
        match TcpStream::connect_timeout(addr, slice) {
            Ok(tcp) => {
                PREFERRED_IP_FAMILY.store(if addr.is_ipv4() { 4 } else { 6 }, Ordering::Relaxed);
                return Ok(tcp);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "all relay endpoints failed",
        )
    }))
}

fn prune_closed_sessions(sessions: &mut HashMap<u32, MuxSession>) {
    sessions.retain(|_, s| {
        if s.tx.is_closed() {
            s.stream.shutdown(Shutdown::Both).ok();
            false
        } else {
            true
        }
    });
}

fn forward_mux_frame(
    sessions: &mut HashMap<u32, MuxSession>,
    outbox: &Outbox,
    conn_id: u32,
    opcode: u8,
    payload: &[u8],
) {
    if let Some(s) = sessions.get(&conn_id)
        && let Err(err) = s.tx.send(0, (opcode, payload.to_vec()), payload.len())
        && let Some(s) = sessions.remove(&conn_id)
    {
        s.tx.close();
        s.stream.shutdown(Shutdown::Both).ok();
        if err.kind() == io::ErrorKind::WouldBlock {
            outbox.send_close(conn_id, RETRY_CLOSE);
        }
    }
}

fn handle_mux_frame(
    body: &[u8],
    sessions: &mut HashMap<u32, MuxSession>,
    outbox: &Outbox,
    shared: &Arc<Shared>,
    registry: &Weak<Registry>,
    hello: &ServerHello,
) {
    let Ok((kind, conn_id, payload)) = decode_mux(body) else {
        return;
    };
    prune_closed_sessions(sessions);
    match kind {
        // 챌린지는 데몬이 만든다(serve_mux_client). DO가 정하면 같은 챌린지로 녹화한 세션을 재생할 수 있다.
        // DO는 빈 OPEN만 보낸다. 내용이 있거나(서버 지정 챌린지) 이미 열린 conn_id면 거부한다.
        MUX_OPEN => {
            // DO는 빈 OPEN만 보낸다. 챌린지는 E2EE 종단인 데몬이 생성한다.
            if !payload.is_empty() || sessions.contains_key(&conn_id) {
                outbox.send_close(conn_id, 1002);
                return;
            }
            let challenge = match random() {
                Ok(challenge) => challenge,
                Err(err) => {
                    tracing::warn!(
                        conn_id,
                        reason = "random",
                        kind = ?err.kind(),
                        "mobile relay rejected MUX_OPEN (1011)"
                    );
                    outbox.send_close(conn_id, 1011);
                    return;
                }
            };
            let tx = Arc::new(Mailbox::new(PEER_QUEUE_BYTES, PEER_QUEUE_BYTES, 32));
            let rx = Arc::clone(&tx);
            let (local, server) = match krill_proto::os::socket_pair() {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!(
                        conn_id,
                        reason = "socket_pair",
                        kind = ?err.kind(),
                        "mobile relay rejected MUX_OPEN (1011)"
                    );
                    outbox.send_close(conn_id, 1011);
                    return;
                }
            };
            let kept = match local.try_clone() {
                Ok(stream) => stream,
                Err(err) => {
                    tracing::warn!(
                        conn_id,
                        reason = "socket_clone",
                        kind = ?err.kind(),
                        "mobile relay rejected MUX_OPEN (1011)"
                    );
                    outbox.send_close(conn_id, 1011);
                    return;
                }
            };
            let sess_stream = match local.try_clone() {
                Ok(stream) => stream,
                Err(err) => {
                    tracing::warn!(
                        conn_id,
                        reason = "socket_clone",
                        kind = ?err.kind(),
                        "mobile relay rejected MUX_OPEN (1011)"
                    );
                    outbox.send_close(conn_id, 1011);
                    return;
                }
            };
            let id = {
                let mut state = lock(&shared.state);
                let pending = state
                    .connections
                    .values()
                    .filter(|c| c.device.is_none())
                    .count();
                if pending >= MAX_PENDING || state.connections.len() >= MAX_CONNECTIONS {
                    tracing::warn!(
                        conn_id,
                        reason = "capacity",
                        pending,
                        connections = state.connections.len(),
                        "mobile relay rejected MUX_OPEN (1011)"
                    );
                    outbox.send_close(conn_id, RETRY_CLOSE);
                    return;
                }
                let Some(id) = state.next.checked_add(1) else {
                    tracing::warn!(
                        conn_id,
                        reason = "id_overflow",
                        "mobile relay rejected MUX_OPEN (1011)"
                    );
                    outbox.send_close(conn_id, 1011);
                    return;
                };
                state.next = id;
                state.connections.insert(
                    id,
                    Connection {
                        accepted: Instant::now(),
                        device: None,
                        socket: ShutdownHandle::Unix(kept),
                    },
                );
                id
            };
            let close_tx = tx.clone();
            sessions.insert(
                conn_id,
                MuxSession {
                    tx,
                    stream: sess_stream,
                },
            );
            let (sh, reg, h, out) = (
                Arc::clone(shared),
                registry.clone(),
                hello.clone(),
                outbox.clone(),
            );
            if let Err(err) = thread::Builder::new()
                .name("mobile-relay-ws".into())
                .stack_size(STACK)
                .spawn(move || {
                    crate::alloc::mobile_thread().ok();
                    let mut guard = RelayConnGuard {
                        shared: sh,
                        outbox: out,
                        id,
                        conn_id,
                        code: 1011,
                        slot_released: false,
                        close_sent: false,
                    };
                    let code = {
                        let _close = rx.close_guard();
                        let opened = Instant::now();
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            serve_mux_client(
                                &mut guard, challenge, &rx, &close_tx, local, server, &reg, &h,
                            )
                        })) {
                            Ok(Ok(())) => 1000,
                            Ok(Err(err)) => {
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionAborted
                                ) {
                                    tracing::debug!(
                                        conn_id,
                                        elapsed_ms = opened.elapsed().as_millis(),
                                        kind = ?err.kind(),
                                        "mobile relay client closed before completing handshake"
                                    );
                                    1000
                                } else {
                                    // 폰이 1011을 받은 원인(예산 만료·종류)을 가릴 수 있게 남긴다. 비밀값은 없다.
                                    let close_code = super::gateway::auth_close_code(&err);
                                    if close_code.is_none() {
                                        tracing::warn!(
                                            conn_id,
                                            elapsed_ms = opened.elapsed().as_millis(),
                                            kind = ?err.kind(),
                                            "mobile relay connection closed with 1011"
                                        );
                                    }
                                    close_code.unwrap_or(1011)
                                }
                            }
                            Err(_) => {
                                tracing::error!(conn_id, "mobile-relay-ws thread panicked");
                                1011
                            }
                        }
                    };
                    guard.code = code;
                    drop(guard);
                })
            {
                tracing::warn!(
                    conn_id,
                    reason = "thread_spawn",
                    kind = ?err.kind(),
                    "mobile relay rejected MUX_OPEN (1011)"
                );
                sessions.remove(&conn_id);
                lock(&shared.state).connections.remove(&id);
                outbox.send_close(conn_id, 1011);
            }
        }
        MUX_TEXT => forward_mux_frame(sessions, outbox, conn_id, ws::TEXT, payload),
        MUX_BINARY => forward_mux_frame(sessions, outbox, conn_id, ws::BINARY, payload),
        MUX_CLOSE => {
            if let Some(s) = sessions.remove(&conn_id) {
                s.tx.close();
                s.stream.shutdown(Shutdown::Both).ok();
            }
        }
        _ => {}
    }
}

fn recv_client_frame(rx: &Mailbox<(u8, Vec<u8>)>, deadline: Instant) -> io::Result<(u8, Vec<u8>)> {
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match rx.recv_timeout(remain) {
            Ok((0, _)) => {}
            Ok(frame) => return Ok(frame),
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(io::ErrorKind::TimedOut.into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }
}

fn recv_open_frame(rx: &Mailbox<(u8, Vec<u8>)>) -> io::Result<(u8, Vec<u8>)> {
    loop {
        match rx.recv() {
            Ok((0, _)) => {}
            Ok(frame) => return Ok(frame),
            Err(mpsc::RecvError) => return Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "멀티플렉싱 클라이언트 브릿지 컨텍스트 전달"
)]
fn serve_mux_client(
    guard: &mut RelayConnGuard,
    challenge: [u8; 32],
    rx: &Mailbox<(u8, Vec<u8>)>,
    close_tx: &Arc<Mailbox<(u8, Vec<u8>)>>,
    mut local: UnixStream,
    server: UnixStream,
    registry: &Weak<Registry>,
    hello: &ServerHello,
) -> io::Result<()> {
    let conn_id = guard.conn_id;
    let id = guard.id;
    let outbox = guard.outbox.clone();
    let shared = Arc::clone(&guard.shared);
    let mut principal = None;
    // 두 프레임이 예산 하나를 나눠 쓴다(프레임마다 새로 주지 않는다). 수락 루프도 같은 예산으로 정리한다.
    let deadline = Instant::now() + AUTH_TIMEOUT;
    let result = (|| {
        let greeting = serde_json::json!({"version": 2, "challenge": hex(&challenge)});
        outbox.send_mux(MUX_TEXT, conn_id, greeting.to_string().as_bytes())?;
        let (opcode, body) = recv_client_frame(rx, deadline)?;
        if opcode == 8 {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if opcode != ws::TEXT || body.len() > 4096 {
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
        let mut salt = [0_u8; 64];
        for (a, b) in salt
            .iter_mut()
            .zip(challenge.into_iter().chain(client_nonce))
        {
            *a = b;
        }
        let mut channel = Channel::new(&secret, &salt, Endpoint::Daemon)?;
        let (opcode, body) = recv_client_frame(rx, deadline)?;
        if opcode == 8 {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if opcode != ws::BINARY || body.len() > 512 {
            return Err(invalid());
        }
        let proof: AuthProof =
            serde_json::from_slice(&channel.open(&body)?).map_err(|_| invalid())?;
        let authenticated = {
            let mut s = lock(&shared.state);
            // 수락 루프는 `accepted + AUTH_TIMEOUT`에 미인증 연결을 닫는다. 그 뒤에 인증 응답을 보내면 폰은
            // 성공을 받고 IPC 단계에서 1011로 끊기므로, 예산이 끝났으면 응답 전에 멈춘다(페어링 티켓은 아직 그대로).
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
        outbox.send_mux(MUX_BINARY, conn_id, &payload)?;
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
    let (channel, device_id) = result?;
    shared.wake();

    let registry = registry.upgrade().ok_or_else(invalid)?;
    let server_stop = server.try_clone()?;
    let mut outgoing = local.try_clone()?;
    let (sealer, mut opener) = channel.split();
    let sealer = Arc::new(Mutex::new(sealer));
    let feed_send = sealed_sender(
        Arc::clone(&sealer),
        outbox.clone(),
        close_tx.clone(),
        conn_id,
    );
    let out_send = sealed_blocking_sender(
        Arc::clone(&sealer),
        outbox.clone(),
        close_tx.clone(),
        conn_id,
        TIMEOUT,
    );
    let feed = super::pwa_rpc::feed::Feed::new(Arc::downgrade(&registry), move |frame: &[u8]| {
        feed_send(frame)
    });
    let close_clone = close_tx.clone();
    let reader = thread::Builder::new()
        .name("mobile-relay-out".into())
        .stack_size(STACK)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            let _close = CloseMailboxGuard(close_clone);
            if let Ok(result) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
                    let mut frame = Vec::new();
                    while ipc::read_raw_frame_into(&mut outgoing, &mut frame)? {
                        let large = frame.len() > 8 * 1024;
                        out_send(&frame)?;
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
                tracing::error!("mobile-relay-out thread panicked");
                Err(io::Error::other("mobile-relay-out panicked"))
            }
        })?;
    let installed = Arc::clone(&feed);
    let hello_owned = hello.clone();
    let worker = thread::Builder::new()
        .name("mobile-relay-ipc".into())
        .stack_size(RPC_STACK)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            let _done = RelayUnixShutdownGuard(server.try_clone().ok());
            let _device_guard = super::push::install_current_device(device_id);
            installed.install();
            if let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                registry.serve_mobile(server, &hello_owned)
            })) {
                result
            } else {
                tracing::error!("mobile-relay-ipc thread panicked");
                Err(io::Error::other("mobile-relay-ipc panicked"))
            }
        });
    let result = if worker.is_ok() {
        (|| -> io::Result<()> {
            loop {
                let (opcode, body) = recv_open_frame(rx)?;
                if opcode == 8 {
                    return Ok(());
                }
                if opcode != ws::BINARY {
                    return Err(invalid());
                }
                let frame = opener.open(&body)?;
                let mut bytes = frame.as_slice();
                ipc::read_frame(&mut bytes)?.ok_or_else(invalid)?;
                if !bytes.is_empty() {
                    return Err(invalid());
                }
                local.write_all(&frame)?;
            }
        })()
    } else {
        Err(io::Error::other("mobile relay IPC worker unavailable"))
    };
    let outcome = match result {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        other => other,
    };
    let close_code = match &outcome {
        Ok(()) => 1000,
        Err(err) => super::gateway::auth_close_code(err).unwrap_or(1011),
    };
    close_tx.close();
    outbox.wake_senders();
    local.shutdown(Shutdown::Both).ok();
    server_stop.shutdown(Shutdown::Both).ok();
    feed.cancel();
    // Release the connection slot and notify the relay BEFORE joining worker/feed threads,
    // so a slow in-flight snapshot/RPC neither leaves desktop UI showing a stale connected
    // device nor causes reconnecting clients to hit MAX_CONNECTIONS (1011).
    guard.release_slot();
    guard.send_close_once(close_code);
    feed.stop();
    reader.join().ok();
    if let Ok(worker) = worker {
        worker.join().ok();
    }
    outcome
}

struct RelayConnGuard {
    shared: Arc<Shared>,
    outbox: Outbox,
    id: u64,
    conn_id: u32,
    code: u16,
    slot_released: bool,
    close_sent: bool,
}
impl RelayConnGuard {
    fn release_slot(&mut self) {
        if self.slot_released {
            return;
        }
        self.slot_released = true;
        {
            let mut s = lock(&self.shared.state);
            if let Some(c) = s.connections.remove(&self.id) {
                c.socket.shutdown();
            }
        }
        self.shared.wake();
    }

    fn send_close_once(&mut self, code: u16) {
        self.code = code;
        if self.close_sent {
            return;
        }
        self.close_sent = true;
        self.outbox.send_close(self.conn_id, code);
    }
}
impl Drop for RelayConnGuard {
    fn drop(&mut self) {
        // 연결 슬롯을 먼저 비워 즉시 재접속하는 클라이언트가 MAX_PENDING/MAX_CONNECTIONS에 걸리지 않게 한다.
        self.release_slot();
        self.send_close_once(self.code);
        crate::alloc::purge();
    }
}

struct CloseMailboxGuard(Arc<Mailbox<(u8, Vec<u8>)>>);
impl Drop for CloseMailboxGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct RelayUnixShutdownGuard(Option<UnixStream>);
impl Drop for RelayUnixShutdownGuard {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done.shutdown(Shutdown::Both).ok();
        }
    }
}

/// 피드 푸시용 비차단 봉인 전송. 봉인 잠금을 쥔 채 넣어 nonce 순서 = 전송 순서를 지킨다.
/// 가득 참(`WouldBlock`) 밖의 봉인·넣기 실패는 이 연결을 닫는다. 가득 참은 피드가 그 푸시만 버리고
/// 다음 간격에 최신 상태를 다시 보낸다(nonce 공백은 양쪽 open이 허용).
fn sealed_sender(
    sealer: Arc<Mutex<Sealer>>,
    outbox: Outbox,
    close: Arc<Mailbox<(u8, Vec<u8>)>>,
    conn_id: u32,
) -> impl Fn(&[u8]) -> io::Result<()> + Send + Sync + 'static {
    move |frame: &[u8]| {
        let result = lock(&sealer)
            .seal(frame)
            .and_then(|sealed| outbox.send_mux(MUX_BINARY, conn_id, &sealed));
        if result
            .as_ref()
            .is_err_and(|e| e.kind() != io::ErrorKind::WouldBlock)
        {
            close.close();
        }
        result
    }
}

/// 응답·터미널 스트림 전용 제한 대기 봉인 전송. 출력 폭주 시 즉시 `WouldBlock`으로 끊지 않고
/// `timeout` 동안 백프레셔로 아웃박스 여유를 기다리며, 연결 종료 시 즉시 깨어난다.
fn sealed_blocking_sender(
    sealer: Arc<Mutex<Sealer>>,
    outbox: Outbox,
    close: Arc<Mailbox<(u8, Vec<u8>)>>,
    conn_id: u32,
    timeout: Duration,
) -> impl Fn(&[u8]) -> io::Result<()> + Send + Sync + 'static {
    move |frame: &[u8]| {
        let result = lock(&sealer).seal(frame).and_then(|sealed| {
            outbox.send_mux_timeout(MUX_BINARY, conn_id, &sealed, timeout, || close.is_closed())
        });
        if result.is_err() {
            close.close();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn feed_sender_closes_the_peer_on_fatal_failures_but_not_on_a_full_outbox() {
        let (wake, _receiver) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let wake = Arc::new(Mutex::new(wake));
        let sealer = || {
            let (s, _) = Channel::new(&[1; 32], &[2; 64], Endpoint::Daemon)
                .unwrap()
                .split();
            Arc::new(Mutex::new(s))
        };
        // Full outbox: the push is refused, the connection stays open.
        let queue = Arc::new(Mailbox::new(64, 64, 1));
        queue.send(7, vec![0; 8], 8).unwrap();
        let close = Arc::new(Mailbox::new(8, 8, 1));
        let send = sealed_sender(
            sealer(),
            Outbox::new(Arc::clone(&queue), Arc::clone(&wake)),
            Arc::clone(&close),
            7,
        );
        assert_eq!(send(b"push").unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!close.is_closed());
        // Closed outbox and seal failure both close the peer immediately.
        for (outbox_closed, frame) in [(true, vec![0; 4]), (false, vec![0; MAX_PLAINTEXT + 1])] {
            let queue = Arc::new(Mailbox::new(1 << 22, 1 << 22, 8));
            if outbox_closed {
                queue.close();
            }
            let close = Arc::new(Mailbox::new(8, 8, 1));
            let send = sealed_sender(
                sealer(),
                Outbox::new(Arc::clone(&queue), Arc::clone(&wake)),
                Arc::clone(&close),
                7,
            );
            assert!(send(&frame).is_err());
            assert!(close.is_closed());
        }
    }
    #[test]
    fn a_required_close_uses_priority_queue_before_resetting_relay() {
        let (wake, _receiver) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let queue = Arc::new(Mailbox::new(8, 8, 1));
        queue.send(1, vec![0; 8], 8).unwrap();
        let outbox = Outbox::new(Arc::clone(&queue), Arc::new(Mutex::new(wake)));
        // Saturated data queue: close for peer 2 must NOT kill peer 1's relay queue.
        outbox.send_close(2, 1011);
        assert!(!queue.is_closed());
        assert!(!queue.is_empty());
        assert_eq!(lock(&outbox.closes).len(), 1);
        assert_eq!(lock(&outbox.closes).front(), Some(&(2, 1011)));
        // Duplicate close for same peer is deduplicated.
        outbox.send_close(2, 1011);
        assert_eq!(lock(&outbox.closes).len(), 1);
        // Only overflowing the priority close queue itself resets the relay as last resort.
        for peer in 3..=(u32::try_from(MAX_PENDING_CLOSES).unwrap() + 2) {
            outbox.send_close(peer, 1011);
        }
        assert!(queue.is_closed());
        assert!(queue.is_empty());
    }
    #[test]
    fn receive_turns_are_bounded_and_preserve_large_frame_and_eof() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let payload = vec![0x5a; MAX_PLAINTEXT];
        let expected = payload.clone();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            ws::write(&mut socket, ws::BINARY, &payload).unwrap();
            ws::write(&mut socket, ws::TEXT, b"next frame").unwrap();
        });
        let socket = TcpStream::connect(address).unwrap();
        let mut transport = Transport::Plain(socket);
        let mut buffer = Vec::new();
        let mut frames = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline);
            let before = buffer.len();
            let (alive, _) = transport.read_available(&mut buffer).unwrap();
            assert!(buffer.len() - before <= READ_BUDGET);
            assert!(buffer.len() <= MAX_RX_BUFFER);
            while let Some(frame) =
                ws::try_decode_unmasked(&mut buffer, MAX_PLAINTEXT + 64).unwrap()
            {
                frames.push(frame);
            }
            if !alive {
                break;
            }
            thread::yield_now();
        }
        server.join().unwrap();
        assert!(buffer.is_empty());
        assert_eq!(
            frames,
            vec![(ws::BINARY, expected), (ws::TEXT, b"next frame".to_vec())]
        );
    }

    #[test]
    fn tls_large_frames_drain_buffer_and_preserve_next_message() {
        // Public, test-only localhost certificate/key, with no production use.
        let cert = rustls_pki_types::CertificateDer::from(
            include_bytes!("../../tests/fixtures/mobile-relay-localhost.der").to_vec(),
        );
        let key = rustls_pki_types::PrivatePkcs8KeyDer::from(
            include_bytes!("../../tests/fixtures/mobile-relay-localhost-key.der").to_vec(),
        );
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_config = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key.into())
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let sizes = [128 * 1024, MAX_PLAINTEXT];
        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let conn = rustls::ServerConnection::new(Arc::new(server_config)).unwrap();
            let mut stream = rustls::StreamOwned::new(conn, socket);
            for size in sizes {
                let (kind, payload) = ws::read(&mut stream).unwrap();
                assert_eq!(kind, ws::BINARY);
                assert_eq!(payload.len(), size);
                assert!(payload.iter().all(|&b| b == 0x5a));
            }
            let (kind, payload) = ws::read(&mut stream).unwrap();
            assert_eq!(
                (kind, payload.as_slice()),
                (ws::TEXT, b"still connected".as_slice())
            );
        });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = rustls_pki_types::ServerName::try_from("localhost").unwrap();
        let conn = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut tls = rustls::StreamOwned::new(conn, socket);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock).unwrap();
        }
        let mut transport = Transport::Tls(Box::new(tls));
        for size in sizes {
            transport
                .write_masked(ws::BINARY, &vec![0x5a; size])
                .unwrap();
        }
        transport
            .write_masked(ws::TEXT, b"still connected")
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn mux_frame_roundtrip_and_tls_config_init() {
        let frame = encode_mux(MUX_OPEN, 0x1234_5678, &[9_u8; 32]);
        let (kind, conn_id, payload) = decode_mux(&frame).unwrap();
        assert_eq!(kind, MUX_OPEN);
        assert_eq!(conn_id, 0x1234_5678);
        assert_eq!(payload, &[9_u8; 32]);
        assert!(decode_mux(&[1, 2, 3, 4]).is_err());
        assert!(tls_config().is_ok());
        assert_eq!(
            parse_origin("https://krill-mobile.pages.dev").unwrap(),
            (
                true,
                "krill-mobile.pages.dev".into(),
                "krill-mobile.pages.dev".into(),
                443
            )
        );
        assert_eq!(
            parse_origin("http://127.0.0.1:8123").unwrap(),
            (false, "127.0.0.1:8123".into(), "127.0.0.1".into(), 8123)
        );
    }

    #[test]
    fn forward_mux_frame_skips_spurious_1011_on_closed_session_and_closes_overflow() {
        let (wake_tx, _wake_rx) = UnixStream::pair().unwrap();
        let out_rx = Arc::new(Mailbox::new(OUTBOX_BYTES, PEER_QUEUE_BYTES, OUTBOX_ITEMS));
        let outbox = Outbox::new(Arc::clone(&out_rx), Arc::new(Mutex::new(wake_tx)));

        // Already-closed worker mailbox (BrokenPipe) must not enqueue a second 1011 close.
        let (stream_a, _peer_a) = UnixStream::pair().unwrap();
        let closed_tx = Arc::new(Mailbox::new(1024, 1024, 8));
        closed_tx.close();
        let mut sessions = HashMap::new();
        sessions.insert(
            10,
            MuxSession {
                tx: closed_tx,
                stream: stream_a,
            },
        );
        forward_mux_frame(&mut sessions, &outbox, 10, ws::BINARY, b"late");
        assert!(!sessions.contains_key(&10));
        assert!(out_rx.is_empty());

        // Full mailbox (WouldBlock) closes the stalled session with RETRY_CLOSE (1011).
        let (stream_b, _peer_b) = UnixStream::pair().unwrap();
        let full_tx = Arc::new(Mailbox::new(4, 4, 4));
        full_tx.send(0, (ws::BINARY, vec![1, 2, 3, 4]), 4).unwrap();
        sessions.insert(
            11,
            MuxSession {
                tx: full_tx,
                stream: stream_b,
            },
        );
        forward_mux_frame(&mut sessions, &outbox, 11, ws::TEXT, b"overflow");
        assert!(!sessions.contains_key(&11));
        let close_mux = out_rx.try_recv().unwrap();
        let (kind, conn_id, payload) = decode_mux(&close_mux).unwrap();
        assert_eq!(kind, MUX_CLOSE);
        assert_eq!(conn_id, 11);
        assert_eq!(payload, RETRY_CLOSE.to_be_bytes());
    }

    #[test]
    fn connect_any_addr_falls_back_to_subsequent_dns_record() {
        // Reserve a closed port for the first address and a live listener for the second.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = closed.local_addr().unwrap();
        drop(closed);

        let live = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = live.local_addr().unwrap();
        let accept = thread::spawn(move || live.accept().is_ok());

        let tcp = connect_any_addr(&[dead_addr, live_addr], Duration::from_secs(3)).unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), live_addr);
        assert!(accept.join().unwrap());

        let empty_err = connect_any_addr(&[], Duration::from_secs(1)).unwrap_err();
        assert_eq!(empty_err.kind(), io::ErrorKind::AddrNotAvailable);
    }

    #[test]
    fn relay_unwind_guards_release_connection_slot_send_close_and_shutdown_unix_peer() {
        let (wake_tx, _wake_rx) = UnixStream::pair().unwrap();
        let out_rx = Arc::new(Mailbox::new(OUTBOX_BYTES, PEER_QUEUE_BYTES, OUTBOX_ITEMS));
        let outbox = Outbox::new(Arc::clone(&out_rx), Arc::new(Mutex::new(wake_tx)));
        let (peer_a, mut peer_b) = UnixStream::pair().unwrap();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _unix_guard = RelayUnixShutdownGuard(Some(peer_a));
            let _mb_guard = CloseMailboxGuard(Arc::new(Mailbox::new(64, 64, 4)));
            let _out = outbox.clone();
            panic!("simulated mux unwind");
        }));
        assert!(res.is_err());
        let mut buf = [0u8; 8];
        assert_eq!(
            peer_b.read(&mut buf).unwrap(),
            0,
            "peer must observe EOF after unwind"
        );

        // Also test CloseMailboxGuard closes mailbox on unwind.
        let mb = Arc::new(Mailbox::<(u8, Vec<u8>)>::new(64, 64, 4));
        let mb_clone = Arc::clone(&mb);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = CloseMailboxGuard(mb_clone);
            panic!("simulated out unwind");
        }));
        assert!(res.is_err());
        assert_eq!(
            mb.send(0, (ws::BINARY, vec![1]), 1).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn order_addrs_interleaves_families_and_honors_preferred_family() {
        let v6_a: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v6_b: SocketAddr = "[2001:db8::2]:443".parse().unwrap();
        let v4_a: SocketAddr = "198.51.100.1:443".parse().unwrap();
        let v4_b: SocketAddr = "198.51.100.2:443".parse().unwrap();
        let dns = [v6_a, v6_b, v4_a, v4_b];
        assert_eq!(order_addrs(&dns, 0), vec![v6_a, v4_a, v6_b, v4_b]);
        assert_eq!(order_addrs(&dns, 4), vec![v4_a, v6_a, v4_b, v6_b]);
        assert_eq!(order_addrs(&dns, 6), vec![v6_a, v4_a, v6_b, v4_b]);
        assert_eq!(order_addrs(&[v4_a, v4_b], 6), vec![v4_a, v4_b]);
    }

    #[test]
    fn in_process_http_status_parses_200_404_and_refused() {
        for (response, expected) in [
            ("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", Some(200)),
            (
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                Some(404),
            ),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = Vec::new();
                let mut buf = [0_u8; 256];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 1024 {
                    let n = stream.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                assert!(String::from_utf8_lossy(&req).starts_with("GET /m/test/manifest.json "));
                stream.write_all(response.as_bytes()).unwrap();
            });
            let origin = format!("http://127.0.0.1:{port}");
            assert_eq!(
                http_status_at(&origin, "/m/test/manifest.json", Duration::from_secs(2)),
                expected
            );
            server.join().unwrap();
        }
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = closed.local_addr().unwrap().port();
        drop(closed);
        assert_eq!(
            http_status_at(
                &format!("http://127.0.0.1:{dead_port}"),
                "/m/test/manifest.json",
                Duration::from_secs(1)
            ),
            None
        );
    }

    #[test]
    fn stop_nudge_wakes_retry_and_assets_independently() {
        let stop = Arc::new(Stop::default());
        let mut retry_gen = stop.retry_gen();
        let mut assets_gen = stop.assets_gen();

        let s1 = Arc::clone(&stop);
        let t1 = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            s1.nudge_retry();
        });
        let started = Instant::now();
        let (stopped, nudged) = stop.wait_retry(Duration::from_secs(5), &mut retry_gen);
        t1.join().unwrap();
        assert!(!stopped);
        assert!(nudged);
        assert!(started.elapsed() < Duration::from_secs(1));

        let s2 = Arc::clone(&stop);
        let t2 = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            s2.nudge_assets();
        });
        let started = Instant::now();
        let (stopped, nudged) = stop.wait_assets(Duration::from_secs(5), &mut assets_gen);
        t2.join().unwrap();
        assert!(!stopped);
        assert!(nudged);
        assert!(started.elapsed() < Duration::from_secs(1));

        stop.cancel();
        let (stopped, _) = stop.wait_retry(Duration::from_secs(5), &mut retry_gen);
        assert!(stopped);
    }

    #[test]
    fn relay_conn_guard_releases_slot_and_sends_close_once_before_drop() {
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
        let shared = Arc::clone(&gateway.shared);

        let (sock, _peer) = krill_proto::os::socket_pair().unwrap();
        let (wake, _wake_peer) = krill_proto::os::socket_pair().unwrap();
        let outbox = Outbox::new(
            Arc::new(Mailbox::new(PEER_QUEUE_BYTES, PEER_QUEUE_BYTES, 4)),
            Arc::new(Mutex::new(wake)),
        );
        let id = 42_u64;
        lock(&shared.state).connections.insert(
            id,
            Connection {
                accepted: Instant::now(),
                device: Some("dev-test-1".into()),
                socket: ShutdownHandle::Unix(sock),
            },
        );
        let mut guard = RelayConnGuard {
            shared: Arc::clone(&shared),
            outbox: outbox.clone(),
            id,
            conn_id: 7,
            code: 1011,
            slot_released: false,
            close_sent: false,
        };
        assert!(lock(&shared.state).connections.contains_key(&id));

        // Explicit release frees the connection slot and queues MUX_CLOSE immediately,
        // before worker/feed thread joins finish and before Drop runs.
        guard.release_slot();
        assert!(!lock(&shared.state).connections.contains_key(&id));
        guard.send_close_once(1000);
        let frame = outbox.tx.try_recv().unwrap();
        assert_eq!(
            decode_mux(&frame).unwrap(),
            (MUX_CLOSE, 7, &1000_u16.to_be_bytes()[..])
        );

        // Subsequent Drop must be idempotent and must not enqueue a duplicate close frame.
        guard.code = 1011;
        drop(guard);
        assert!(outbox.tx.try_recv().is_err());
        assert!(lock(&outbox.closes).is_empty());
    }

    #[test]
    fn transient_connect_error_classification_separates_edge_blips_from_rejections() {
        for kind in [
            io::ErrorKind::TimedOut,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::Other,
        ] {
            assert!(
                is_transient_connect_error(&io::Error::new(kind, "transient")),
                "{kind:?} must be treated as transient"
            );
        }
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::InvalidData,
            io::ErrorKind::InvalidInput,
        ] {
            assert!(
                !is_transient_connect_error(&io::Error::new(kind, "permanent")),
                "{kind:?} must not be treated as transient"
            );
        }
    }
}
