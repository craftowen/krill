#![forbid(unsafe_code)]
//! MK-131: 전송 무관 호스트 타깃 추상화(`HostId`, `HostTarget`)와 원격 연결 관리자(`HostManager`).
//!
//! - [`HostTarget`]은 로컬에서 접근 가능한 Unix 소켓 경로와 `allow_local_launch: bool` 정책만 제공한다.
//!   - [`HostId::Local`]: `allow_local_launch == true` — 로컬 `krill-holder`/`krilld` 자동 기동을 허용한다.
//!   - [`HostId::Remote`]: `allow_local_launch == false` — 절대 로컬 `krill-holder`/`krilld`를 띄우지 않고
//!     포워딩된 Unix 소켓에만 핸드셰이크한다.
//! - 진행 중인 MK-130(iroh QUIC)이 추후 같은 [`HostTarget`]에 로컬 포워딩 소켓만 꽂을 수 있도록
//!   UI 계층에는 SSH 전용 타입을 노출하지 않는다.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use krill_proto::daemon::{self, Connection, Paths};
use krill_proto::ipc::ClientHello;
use serde::{Deserialize, Serialize};

pub mod managed;
pub mod manager;
pub mod ssh;

pub use managed::LingerStatus;
pub use manager::{ExternalHost, HostConnectionInfo};
pub use manager::{HostManager, RemoteHostSpec};

/// 호스트 식별자: 내 Mac(`Local`) 또는 원격 호스트(`Remote(id)`).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HostId {
    #[default]
    Local,
    Remote(String),
}

impl HostId {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    pub fn remote_id(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote(id) => Some(id),
        }
    }

    pub fn as_key(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Remote(id) => id,
        }
    }
}

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
            Self::Remote(id) => f.write_str(id),
        }
    }
}

/// 원격/로컬 호스트의 연결 상태.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostStatus {
    Connected,
    #[default]
    Connecting,
    Disconnected,
    /// SSH 인증 실패(키 미등록·잠긴 ssh-agent·암호 필요). fail2ban/CrowdSec 차단을 막기 위해 느린 백오프로 전환한다.
    AuthFailed,
}

type EnsureSocketFn = dyn Fn() -> io::Result<PathBuf> + Send + Sync;
type EnsureSocketEpochFn = dyn Fn() -> io::Result<(PathBuf, u64)> + Send + Sync;
type OutcomeFn = dyn Fn(bool, Option<&io::Error>) + Send + Sync;
type EpochOutcomeFn = dyn Fn(u64, bool, Option<&io::Error>) + Send + Sync;

#[derive(Clone)]
struct ConnectorLifetime {
    key: Arc<()>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// 원격 전송 계층(SSH 터널, 추후 iroh QUIC 등)이 로컬 포워딩 소켓을 보장하고 연결 결과를 기록하는 훅.
#[derive(Clone)]
pub struct RemoteConnector {
    ensure_socket: Arc<EnsureSocketFn>,
    ensure_socket_epoch: Option<Arc<EnsureSocketEpochFn>>,
    on_outcome: Arc<OutcomeFn>,
    on_epoch_outcome: Option<Arc<EpochOutcomeFn>>,
    map_error: Option<Arc<dyn Fn(io::Error) -> io::Error + Send + Sync>>,
    lifetime: Option<ConnectorLifetime>,
    transport_epoch: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    reset_backoff: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for RemoteConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteConnector").finish_non_exhaustive()
    }
}

impl RemoteConnector {
    pub fn new(
        ensure_socket: impl Fn() -> io::Result<PathBuf> + Send + Sync + 'static,
        on_outcome: impl Fn(bool, Option<&io::Error>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            ensure_socket: Arc::new(ensure_socket),
            ensure_socket_epoch: None,
            on_outcome: Arc::new(on_outcome),
            on_epoch_outcome: None,
            map_error: None,
            lifetime: None,
            transport_epoch: None,
            reset_backoff: None,
        }
    }

    #[must_use]
    pub fn with_error_mapper(
        mut self,
        mapper: impl Fn(io::Error) -> io::Error + Send + Sync + 'static,
    ) -> Self {
        self.map_error = Some(Arc::new(mapper));
        self
    }

    /// 같은 소켓 경로를 재사용하는 새 등록과 폐기된 등록을 구분한다. 콜백은 IO를 하지 않는다.
    #[must_use]
    pub fn with_lifetime(
        mut self,
        key: Arc<()>,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.lifetime = Some(ConnectorLifetime {
            key,
            current: Arc::new(current),
        });
        self
    }

    /// 원격 터널 소켓 세대(단절·재접속 시 단조 증가)를 돌려준다. `HostTarget` 동등성에는 포함하지 않는다.
    #[must_use]
    pub fn with_transport_epoch(mut self, epoch: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.transport_epoch = Some(Arc::new(epoch));
        self
    }

    /// 전송 세대(`transport_epoch`) 일치 시에만 요청 결과를 기록하는 훅.
    #[must_use]
    pub fn with_epoch_outcome(
        mut self,
        on_epoch_outcome: impl Fn(u64, bool, Option<&io::Error>) + Send + Sync + 'static,
    ) -> Self {
        self.on_epoch_outcome = Some(Arc::new(on_epoch_outcome));
        self
    }

    /// UI 스레드에서 수동 재연결 시 디스크/네트워크 IO 없이 백오프를 즉시 푸는 훅.
    #[must_use]
    pub fn with_reset_backoff(mut self, reset_backoff: impl Fn() + Send + Sync + 'static) -> Self {
        self.reset_backoff = Some(Arc::new(reset_backoff));
        self
    }

    /// 사용자 문구 매퍼를 거친 뒤에도 순간 단절(소켓 없음 등)은 재시도할 수 있는 종류로 둔다.
    /// 매퍼가 `NotFound`를 그대로 남기면 칸이 영구 실패로 보고 다시 붙지 않는다.
    fn map_remote_error(&self, err: io::Error) -> io::Error {
        normalize_remote_io_error(match &self.map_error {
            Some(mapper) => mapper(err),
            None => err,
        })
    }

    #[must_use]
    pub fn with_ensure_socket_epoch(
        mut self,
        ensure_socket_epoch: impl Fn() -> io::Result<(PathBuf, u64)> + Send + Sync + 'static,
    ) -> Self {
        self.ensure_socket_epoch = Some(Arc::new(ensure_socket_epoch));
        self
    }
}

/// 전송 무관 호스트 타깃.
///
/// 로컬에서 접근 가능한 Unix 소켓 경로와 `allow_local_launch` 정책만 제공한다.
#[derive(Debug, Clone)]
pub struct HostTarget {
    host: HostId,
    socket: PathBuf,
    allow_local_launch: bool,
    local_paths: Option<Paths>,
    connector: Option<RemoteConnector>,
}

impl PartialEq for HostTarget {
    fn eq(&self, other: &Self) -> bool {
        self.host == other.host
            && self.socket == other.socket
            && self.allow_local_launch == other.allow_local_launch
            && self.local_paths == other.local_paths
            && match (
                self.connector.as_ref().and_then(|c| c.lifetime.as_ref()),
                other.connector.as_ref().and_then(|c| c.lifetime.as_ref()),
            ) {
                (Some(a), Some(b)) => Arc::ptr_eq(&a.key, &b.key),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for HostTarget {}

impl From<&HostTarget> for HostTarget {
    fn from(target: &HostTarget) -> Self {
        target.clone()
    }
}

impl From<Paths> for HostTarget {
    fn from(paths: Paths) -> Self {
        Self::local(paths)
    }
}

impl From<&Paths> for HostTarget {
    fn from(paths: &Paths) -> Self {
        Self::local(paths.clone())
    }
}

impl HostTarget {
    /// 로컬 호스트 타깃(`allow_local_launch = true`).
    pub fn local(paths: Paths) -> Self {
        Self {
            host: HostId::Local,
            socket: paths.socket.clone(),
            allow_local_launch: true,
            local_paths: Some(paths),
            connector: None,
        }
    }

    /// 기본 개발/번들 경로 기반 로컬 호스트 타깃.
    pub fn local_dev() -> io::Result<Self> {
        Paths::dev().map(Self::local)
    }

    /// 정적 포워딩 소켓 경로를 갖는 원격 호스트 타깃(`allow_local_launch = false`).
    pub fn remote(id: impl Into<String>, socket: PathBuf) -> Self {
        Self {
            host: HostId::Remote(id.into()),
            socket,
            allow_local_launch: false,
            local_paths: None,
            connector: None,
        }
    }

    /// [`HostManager`] 등 연결 관리자와 연동되는 원격 호스트 타깃(`allow_local_launch = false`).
    pub fn remote_with_connector(
        id: impl Into<String>,
        socket: PathBuf,
        connector: RemoteConnector,
    ) -> Self {
        Self {
            host: HostId::Remote(id.into()),
            socket,
            allow_local_launch: false,
            local_paths: None,
            connector: Some(connector),
        }
    }

    pub fn host(&self) -> &HostId {
        &self.host
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn allow_local_launch(&self) -> bool {
        self.allow_local_launch
    }

    /// 로컬 실행이 허용된 타깃일 때만 [`Paths`]를 돌려준다(`Remote`는 항상 `None`).
    pub fn local_paths(&self) -> Option<&Paths> {
        self.local_paths
            .as_ref()
            .filter(|_| self.allow_local_launch)
    }

    /// 재사용 중인 소켓의 요청 성공/실패를 연결 관리자에 알린다.
    pub fn record_outcome(&self, ok: bool, err: Option<&io::Error>) {
        if !self.is_current() {
            return;
        }
        if let Some(c) = &self.connector {
            (c.on_outcome)(ok, err);
        }
    }

    /// 재사용 중인 소켓의 요청 성공/실패를 연결 시점의 전송 세대(`expected_epoch`)와 함께 기록한다.
    /// 그사이 터널이 교체·종료되어 세대가 진행됐으면 결과를 무시해 새 터널을 끊지 않는다.
    pub fn record_outcome_for_epoch(&self, expected_epoch: u64, ok: bool, err: Option<&io::Error>) {
        if !self.is_current() {
            return;
        }
        if let Some(c) = &self.connector {
            if let Some(on_epoch_outcome) = &c.on_epoch_outcome {
                on_epoch_outcome(expected_epoch, ok, err);
            } else if c
                .transport_epoch
                .as_ref()
                .is_none_or(|epoch| epoch() == expected_epoch)
            {
                (c.on_outcome)(ok, err);
            }
        }
    }

    /// 등록의 연결 세대가 유효한지 메모리만으로 확인한다.
    pub fn is_current(&self) -> bool {
        self.connector
            .as_ref()
            .and_then(|connector| connector.lifetime.as_ref())
            .is_none_or(|lifetime| (lifetime.current)())
    }

    /// 연결 관리자가 추적하는 전송 소켓 세대. 터널이 끊기거나 재시작되면 증가한다.
    pub fn transport_epoch(&self) -> u64 {
        self.connector
            .as_ref()
            .and_then(|connector| connector.transport_epoch.as_ref())
            .map_or(0, |epoch| epoch())
    }

    /// 수동 재연결·펼침 직후 인메모리 백오프/오프라인 슬롯을 즉시 푼다(IO 없음).
    pub fn reset_backoff(&self) {
        if let Some(reset) = self
            .connector
            .as_ref()
            .and_then(|connector| connector.reset_backoff.as_ref())
        {
            reset();
        }
    }

    /// A forwarding socket may change while the registered remote endpoint stays the same.
    /// This authorizes rechecking an attached session, never sending commands by itself.
    pub fn same_session_authority(&self, other: &Self) -> bool {
        if self.host != other.host {
            return false;
        }
        if self == other {
            return true;
        }
        match (
            self.connector.as_ref().and_then(|c| c.lifetime.as_ref()),
            other.connector.as_ref().and_then(|c| c.lifetime.as_ref()),
        ) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a.key, &b.key),
            (None, None) if self.host.is_local() => self.socket == other.socket,
            _ => false,
        }
    }

    /// 호스트 데몬에 연결한다.
    ///
    /// - `allow_local_launch == true` (`Local`): 소켓이 없으면 로컬 `krill-holder`/`krilld`를 기동한다.
    /// - `allow_local_launch == false` (`Remote`): 절대 로컬 `krill-holder`/`krilld`를 띄우지 않고
    ///   포워딩된 소켓에만 Hello 협상을 수행한다.
    pub fn connect(&self, hello: &ClientHello) -> Result<Connection, daemon::Error> {
        self.connect_with_epoch(hello).map(|(conn, _)| conn)
    }

    /// 호스트 데몬에 연결하고, 해당 연결이 속한 전송 세대(`transport_epoch`)를 함께 돌려준다.
    pub fn connect_with_epoch(
        &self,
        hello: &ClientHello,
    ) -> Result<(Connection, u64), daemon::Error> {
        if !self.is_current() {
            return Err(daemon::Error::Io(io::ErrorKind::Interrupted.into()));
        }
        if self.allow_local_launch
            && let Some(paths) = &self.local_paths
        {
            return daemon::connect(paths, hello).map(|conn| (conn, 0));
        }
        let (socket, epoch) = match &self.connector {
            Some(c) => {
                let ensured = match &c.ensure_socket_epoch {
                    Some(ensure) => ensure(),
                    None => (c.ensure_socket)().map(|sock| (sock, self.transport_epoch())),
                };
                match ensured {
                    Ok(pair) => pair,
                    Err(err) => {
                        let err = c.map_remote_error(err);
                        return Err(daemon::Error::Io(err));
                    }
                }
            }
            None => (self.socket.clone(), 0),
        };
        if !self.is_current() {
            return Err(daemon::Error::Io(io::ErrorKind::Interrupted.into()));
        }
        match ssh::dial_tunnel(&socket, hello, ssh::HELLO_TIMEOUT) {
            Ok(conn) => {
                // ensure_socket 이후 Hello가 지연되는 동안 등록이 해제될 수 있다.
                if !self.is_current() {
                    conn.stream.shutdown(std::net::Shutdown::Both).ok();
                    return Err(daemon::Error::Io(io::ErrorKind::Interrupted.into()));
                }
                if let Some(c) = &self.connector {
                    (c.on_outcome)(true, None);
                }
                Ok((conn, epoch))
            }
            Err(err) => {
                // `dial_tunnel`은 백오프가 아니라 실제 소켓 읽기/쓰기 오류만 돌려주므로
                // OS `SO_RCVTIMEO` 만료의 `WouldBlock`은 `TimedOut`으로 정규화한다.
                let err = if err.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(io::ErrorKind::TimedOut, err.to_string())
                } else {
                    err
                };
                let norm = match &self.connector {
                    Some(c) => c.map_remote_error(err),
                    None => normalize_remote_io_error(err),
                };
                // 일시적인 원격 데몬 지연(`TimedOut`)만으로 공용 SSH 터널을 내리거나
                // 오프라인 백오프로 밀어 넣지 않는다(진짜 죽은 터널은 EOF/Refused와 SSH keepalive가 정리한다).
                if let Some(c) = &self.connector
                    && self.is_current()
                    && !matches!(
                        norm.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    )
                {
                    (c.on_outcome)(false, Some(&norm));
                }
                Err(daemon::Error::Io(norm))
            }
        }
    }

    /// 연결될 때까지 지수 백오프로 재시도한다.
    pub fn reconnect_until(&self, hello: &ClientHello) -> Connection {
        if self.allow_local_launch
            && let Some(paths) = &self.local_paths
        {
            return daemon::reconnect_until(paths, hello);
        }
        let mut delay = Duration::from_millis(200);
        loop {
            if let Ok(c) = self.connect(hello) {
                return c;
            }
            thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    /// 로컬 타깃일 때만 데몬 빌드 업그레이드를 수행한다(`Remote`는 항상 `Ok(None)`).
    pub fn upgrade(
        &self,
        hello: &ClientHello,
    ) -> io::Result<Option<krill_proto::ipc::ServerHello>> {
        if self.allow_local_launch
            && let Some(paths) = &self.local_paths
        {
            return daemon::upgrade(paths, hello);
        }
        Ok(None)
    }
}

/// 원격 포워딩 소켓이 아직 열리지 않았을 때의 `NotFound`를 일시적 연결 거부(`ConnectionRefused`)로 정규화해
/// 상위 재연결 루프가 영구 실패로 오판하지 않게 한다.
/// 원격 소켓 부재를 재시도할 일시 오류로 맞춘다. Windows `AF_UNIX`는 경로가 없으면 `NotFound` 대신
/// 10050 `NetworkDown`을 돌려준다(VM 실측).
fn normalize_remote_io_error(err: io::Error) -> io::Error {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NetworkDown
    ) {
        io::Error::new(io::ErrorKind::ConnectionRefused, err.to_string())
    } else {
        err
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::ipc::ClientRole;

    #[test]
    fn remote_target_disallows_local_launch_and_never_spawns_daemon() {
        let dir = std::env::temp_dir().join(format!("krill-hosts-remote-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let sock = dir.join("run/missing-remote.sock");
        let target = HostTarget::remote("studio", sock.clone());

        assert_eq!(target.host(), &HostId::Remote("studio".to_owned()));
        assert!(!target.allow_local_launch());
        assert!(target.local_paths().is_none());
        assert_eq!(target.socket(), sock.as_path());

        let hello = daemon::client_hello(ClientRole::App, "krill-hosts-test");
        let err = target
            .connect(&hello)
            .expect_err("must fail without spawning");
        assert!(
            matches!(err, daemon::Error::Io(ref e) if e.kind() == io::ErrorKind::ConnectionRefused),
            "unexpected error: {err:?}"
        );
        assert!(
            !sock.exists(),
            "remote target must never create a local socket"
        );
        assert_eq!(target.upgrade(&hello).expect("upgrade noop"), None);
    }

    /// iroh 연결처럼 사용자 문구 매퍼를 단 커넥터도 소켓 부재를 재시도할 오류로 돌려준다.
    /// `NotFound`가 남으면 칸이 영구 실패로 멈춰 연결이 복구돼도 오류 문구에 고정된다.
    #[test]
    fn mapped_connector_keeps_missing_socket_retryable() {
        let sock = std::env::temp_dir().join(format!(
            "krill-hosts-mapped-{}/missing.sock",
            std::process::id()
        ));
        let missing = sock.clone();
        let target = HostTarget::remote_with_connector(
            "studio",
            sock,
            RemoteConnector::new(move || Ok(missing.clone()), |_, _| {})
                .with_error_mapper(|err| io::Error::new(err.kind(), "unavailable")),
        );
        let hello = daemon::client_hello(ClientRole::App, "krill-hosts-test");
        let err = target.connect(&hello).expect_err("missing socket");
        assert!(
            matches!(err, daemon::Error::Io(ref e)
                if e.kind() == io::ErrorKind::ConnectionRefused && e.to_string() == "unavailable"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn local_target_allows_local_launch() {
        let paths = Paths {
            socket: PathBuf::from("/tmp/local-krilld.sock"),
            holder: PathBuf::from("/tmp/krill-holder"),
            krilld: PathBuf::from("/tmp/krilld"),
        };
        let target = HostTarget::local(paths.clone());
        assert_eq!(target.host(), &HostId::Local);
        assert!(target.allow_local_launch());
        assert_eq!(target.local_paths(), Some(&paths));
    }

    #[test]
    fn dial_timeout_does_not_report_tunnel_failure_to_connector() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir =
            std::env::temp_dir().join(format!("krill-hosts-dial-timeout-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("missing.sock");
        let outcomes = Arc::new(AtomicUsize::new(0));
        let outcomes_cb = Arc::clone(&outcomes);
        let sock_for_ensure = sock.clone();
        // Force a deterministic TimedOut from map_remote_error to test the connect_with_epoch
        // timeout guard without sleeping for the full HELLO_TIMEOUT.
        let target = HostTarget::remote_with_connector(
            "studio",
            sock,
            RemoteConnector::new(
                move || Ok(sock_for_ensure.clone()),
                move |_, _| {
                    outcomes_cb.fetch_add(1, Ordering::AcqRel);
                },
            )
            .with_error_mapper(|_| io::Error::new(io::ErrorKind::TimedOut, "busy host")),
        );
        let hello = daemon::client_hello(ClientRole::App, "krill-hosts-timeout-guard");
        let err = target.connect_with_epoch(&hello).expect_err("must fail");
        assert!(
            matches!(err, daemon::Error::Io(ref e) if e.kind() == io::ErrorKind::TimedOut),
            "unexpected error: {err:?}"
        );
        assert_eq!(
            outcomes.load(Ordering::Acquire),
            0,
            "transient dial TimedOut must not report failure to connector and thrash live SSH tunnels"
        );
        assert!(
            ssh::HELLO_TIMEOUT >= Duration::from_secs(10),
            "remote HELLO_TIMEOUT must tolerate busy hosts"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn connector_lifetime_distinguishes_repaired_registration_at_the_same_socket() {
        let target = |key| {
            HostTarget::remote_with_connector(
                "studio",
                PathBuf::from("/tmp/studio.sock"),
                RemoteConnector::new(|| Ok(PathBuf::from("/tmp/studio.sock")), |_, _| {})
                    .with_lifetime(key, || true),
            )
        };
        let key = Arc::new(());
        let first = target(key.clone());
        assert_eq!(first, target(key));
        assert_eq!(first, first.clone());
        assert_ne!(first, target(Arc::new(())));
    }

    #[test]
    #[cfg(unix)]
    fn disconnect_during_hello_discards_the_inflight_connection() {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        let dir = std::env::temp_dir().join(format!("krill-hosts-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("remote.sock");
        std::fs::remove_file(&socket).ok();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let current = Arc::new(AtomicBool::new(true));
        let live = current.clone();
        let path = socket.clone();
        let target = HostTarget::remote_with_connector(
            "studio",
            socket,
            RemoteConnector::new(move || Ok(path.clone()), |_, _| {})
                .with_lifetime(Arc::new(()), move || live.load(Ordering::Acquire)),
        );
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            accepted_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let hello = krill_proto::ipc::ServerHello {
                proto_min: krill_proto::ipc::PROTO_MIN,
                proto_max: krill_proto::ipc::PROTO_MAX,
                features: krill_proto::ipc::FEATURES,
                build: "fixture".into(),
                instance_id: 1,
            };
            stream.write_all(&hello.encode().unwrap()).unwrap();
            assert!(krill_proto::ipc::read_frame(&mut stream).unwrap().is_some());
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let connect = std::thread::spawn(move || {
            target.connect(&daemon::client_hello(ClientRole::App, "cancel"))
        });
        accepted_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        current.store(false, Ordering::Release);
        release_tx.send(()).unwrap();
        assert!(
            matches!(connect.join().unwrap(), Err(daemon::Error::Io(e)) if e.kind() == io::ErrorKind::Interrupted)
        );
        server.join().unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn exponential_backoff_doubles_caps_at_five_seconds_then_slows_for_offline_hosts() {
        assert_eq!(HostManager::backoff_delay(1), Duration::from_millis(200));
        assert_eq!(HostManager::backoff_delay(2), Duration::from_millis(400));
        assert_eq!(HostManager::backoff_delay(3), Duration::from_millis(800));
        assert_eq!(HostManager::backoff_delay(4), Duration::from_millis(1_600));
        assert_eq!(HostManager::backoff_delay(5), Duration::from_millis(3_200));
        assert_eq!(HostManager::backoff_delay(6), Duration::from_secs(5));
        assert_eq!(HostManager::backoff_delay(10), Duration::from_secs(5));
        // 30초가량 계속 실패한 기기(꺼짐)는 60s → 120s → 180s → 300s 상한으로만 다시 시도한다.
        assert_eq!(HostManager::backoff_delay(11), Duration::from_secs(60));
        assert_eq!(HostManager::backoff_delay(12), Duration::from_secs(120));
        assert_eq!(HostManager::backoff_delay(13), Duration::from_secs(180));
        assert_eq!(HostManager::backoff_delay(14), Duration::from_secs(300));
        assert_eq!(HostManager::backoff_delay(99), Duration::from_secs(300));
    }
}
