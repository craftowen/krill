//! MK-131: 원격 호스트 Connection Manager.
//!
//! - 원격 호스트당 활성 터널 1개만 유지한다(매 명령·폴링마다 새 SSH 핸드셰이크 금지).
//! - 터널 프로세스 종료 또는 원격 데몬 응답 불능 감지 시 지수 백오프로 재연결을 예약하고,
//!   백그라운드 실행자에서 재시도할 때 기존 패인 재연결 경로(`Known`)가 그대로 복구되게 한다.
//! - 호스트별 슬롯 잠금을 분리해 원격 호스트 하나의 지연·장애가 로컬 세션이나 다른 원격 호스트,
//!   UI 스레드를 절대 막지 않게 한다.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use krill_proto::daemon::Paths;

use crate::managed::LingerStatus;
use crate::ssh::{self, SshOptions, Tunnel};
use crate::{HostId, HostStatus, HostTarget, RemoteConnector};

const INITIAL_BACKOFF: Duration = Duration::from_millis(200);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// 이만큼 잇달아 실패하면(약 30초) 꺼져 있는 기기로 보고 [`OFFLINE_BACKOFF`] 간격으로만 다시 시도한다.
const OFFLINE_AFTER_FAILURES: u32 = 10;
/// 꺼진 기기 재시도 기본 간격(단계별 에스컬레이션: 60s → 120s → 180s → 300s 상한).
/// 사이드바 '다시 연결'([`HostManager::reconnect_now`])은 이 대기를 바로 푼다.
const OFFLINE_BACKOFF: Duration = Duration::from_secs(60);
const OFFLINE_BACKOFF_SCHEDULE: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(180),
    Duration::from_secs(300),
];
/// 이미 오프라인 서킷에 진입한 호스트 프로브용 짧은 SSH 연결/조회/터널 준비 타임아웃.
/// 최초 연결·정상 호스트·수동 재연결은 기존 넉넉한 타임아웃을 유지한다.
const OFFLINE_CONNECT_TIMEOUT_SECS: u16 = 3;
const OFFLINE_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const OFFLINE_READY_TIMEOUT: Duration = Duration::from_secs(4);
const NORMAL_QUERY_CONNECT_TIMEOUT_SECS: u16 = 5;
const NORMAL_TUNNEL_CONNECT_TIMEOUT_SECS: u16 = 10;
const NORMAL_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const NORMAL_READY_TIMEOUT: Duration = Duration::from_secs(10);

fn endpoint_ready_timeout(remote: &ssh::RemoteEndpoint, is_offline_probe: bool) -> Duration {
    if is_offline_probe {
        OFFLINE_READY_TIMEOUT
    } else {
        match remote {
            ssh::RemoteEndpoint::Socket(_) => NORMAL_READY_TIMEOUT,
            #[cfg(unix)]
            ssh::RemoteEndpoint::Bridge => ssh::bridge::READY_TIMEOUT,
            #[cfg(not(unix))]
            ssh::RemoteEndpoint::Bridge => NORMAL_READY_TIMEOUT,
        }
    }
}
/// 살아 있는 터널에서 요청이 이만큼 잇달아 시간 초과될 때만 터널을 내린다.
/// 한 번에 내리면 느린 원격(Windows git 감시 등)마다 ssh를 새로 맺는다: 2026-12-03 tp-pc에서 한 시간에 약 775회.
/// 정말 멈춘 터널은 이 횟수를 채우거나 ssh `ServerAlive`가 끊어 `reap_dead_tunnel`이 거둔다.
const TIMEOUTS_BEFORE_TUNNEL_DROP: u32 = 5;
/// 이미 연결됐거나 중계(`Bridge`)가 확인된 살아 있는 터널에서 단일 스트림 `EOF`/`BrokenPipe`가
/// 짧은 창([`STREAM_EOF_WINDOW`]) 안에 이 횟수만큼 연속될 때만 공유 터널을 내린다.
const STREAM_EOFS_BEFORE_TUNNEL_DROP: u32 = 2;
/// 단일 스트림 EOF 연속 판정 시간 창. 창 밖의 산발적 1회 EOF는 공유 터널을 내리지 않는다.
const STREAM_EOF_WINDOW: Duration = Duration::from_secs(10);
/// SSH 인증 실패(잠긴 `ssh-agent`·키 미등록·암호 필요) 전용 느린 지수 백오프: 2분 → 5분 → 10분 상한.
/// 원격 fail2ban/CrowdSec이 사용자 IP를 차단하지 않도록 빠른 네트워크 재시도와 분리한다.
const AUTH_BACKOFF_SCHEDULE: [Duration; 3] = [
    Duration::from_secs(120),
    Duration::from_secs(300),
    Duration::from_secs(600),
];
/// `AuthFailed` 대기 중 `ssh-agent` 잠금 해제(`ssh-add -l`)를 다시 확인하는 최소 간격.
const AGENT_PROBE_INTERVAL: Duration = Duration::from_secs(2);

type AttemptToken = (Arc<()>, u64);

enum OutcomeFence {
    None,
    Attempt(AttemptToken),
    Epoch(u64),
}

/// Marker payload attached to `WouldBlock` errors returned by `ensure_tunnel_socket`
/// when a host is already in backoff, so `record_ipc_outcome_in_slot` can distinguish
/// active backoff from OS `EAGAIN`/`WouldBlock` (`SO_RCVTIMEO` expiry).
#[derive(Debug)]
struct BackoffActiveError(String);

impl std::fmt::Display for BackoffActiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackoffActiveError {}

fn backoff_active_io_error(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, BackoffActiveError(message))
}

fn is_backoff_active_error(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<BackoffActiveError>)
}

/// 퇴역한 [`Tunnel`]의 `Drop`(ssh `wait` + 중계 스레드 조인)을 전용 백그라운드 스레드로 넘겨
/// `statuses()`·`status()`·`reconnect_now()`·`disconnect_now()` 호출 스레드를 절대 막지 않는다.
fn retire_tunnel(tunnel: Tunnel) {
    static REAPER: std::sync::OnceLock<std::sync::mpsc::Sender<Tunnel>> =
        std::sync::OnceLock::new();
    let tx = REAPER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Tunnel>();
        // If spawning the reaper thread fails, `rx` drops immediately and `tx.send` falls back
        // to dropping the tunnel inline.
        std::thread::Builder::new()
            .name("krill-tunnel-reaper".into())
            .spawn(move || {
                while let Ok(tunnel) = rx.recv() {
                    drop(tunnel);
                }
            })
            .ok();
        tx
    });
    if let Err(std::sync::mpsc::SendError(tunnel)) = tx.send(tunnel) {
        drop(tunnel);
    }
}

fn retire_opt_tunnel(tunnel: Option<Tunnel>) {
    if let Some(tunnel) = tunnel {
        retire_tunnel(tunnel);
    }
}

fn retire_tunnels(tunnels: Vec<Tunnel>) {
    for tunnel in tunnels {
        retire_tunnel(tunnel);
    }
}

/// 같은 접속 대상을 가리키는 관리자끼리 나누는 '꺼진 기기' 판정의 키.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct OfflineKey {
    ssh_bin: Option<std::ffi::OsString>,
    local_dir: Option<PathBuf>,
    destination: String,
    port: Option<u16>,
    identity_file: Option<String>,
    remote_socket: Option<String>,
}

/// 앱은 창마다 관리자를 따로 둔다. 판정을 나누지 않으면 꺼진 기기에 띄우는 ssh 재시도와 그에 따른
/// 상태 깜빡임(연결 중 → 끊김)이 창 수만큼, 창마다 다른 위상으로 [`OFFLINE_BACKOFF`]마다 반복된다.
/// 값은 다음 재시도 시각과 마지막 오류.
static OFFLINE: std::sync::LazyLock<Mutex<BTreeMap<OfflineKey, (Instant, String)>>> =
    std::sync::LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// 창 간 공유되는 SSH 인증 실패 백오프 상태 `(다음 재시도 시각, 실패 횟수, 마지막 오류, 실패 시 에이전트 지문)`.
type AuthBackoffEntry = (Instant, u32, String, Option<u64>);

static AUTH_BACKOFF: std::sync::LazyLock<Mutex<BTreeMap<OfflineKey, AuthBackoffEntry>>> =
    std::sync::LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[derive(Clone)]
struct AgentProbe(Arc<dyn Fn() -> Option<u64> + Send + Sync>);

impl std::fmt::Debug for AgentProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AgentProbe(..)")
    }
}

/// 백그라운드에서 수집한 전송 상태. UI에서는 이 스냅샷만 읽는다.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostConnectionInfo {
    pub status: HostStatus,
    pub detail: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct ExternalHost {
    pub spec: RemoteHostSpec,
    pub socket: PathBuf,
    pub info: HostConnectionInfo,
    factory: Arc<dyn Fn() -> RemoteConnector + Send + Sync>,
}

impl std::fmt::Debug for ExternalHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalHost")
            .field("spec", &self.spec)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl ExternalHost {
    /// 이 등록으로 데몬에 붙는 호스트 타깃(연결 세대 추적 포함).
    pub fn target(&self) -> HostTarget {
        HostTarget::remote_with_connector(
            self.spec.id.clone(),
            self.socket.clone(),
            (self.factory)(),
        )
    }

    pub fn new(
        spec: RemoteHostSpec,
        socket: PathBuf,
        info: HostConnectionInfo,
        factory: impl Fn() -> RemoteConnector + Send + Sync + 'static,
    ) -> Self {
        Self {
            spec,
            socket,
            info,
            factory: Arc::new(factory),
        }
    }
}

/// UI·사이드바·설정 계층과 주고받는 전송 무관 원격 호스트 명세.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHostSpec {
    pub id: String,
    pub label: String,
    pub address: String,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub remote_socket: Option<String>,
}

impl RemoteHostSpec {
    pub fn display_name(&self) -> &str {
        let trimmed = self.label.trim();
        if trimmed.is_empty() {
            &self.address
        } else {
            trimmed
        }
    }

    fn to_ssh_options(&self) -> SshOptions {
        SshOptions {
            destination: self.address.clone(),
            port: self.port,
            identity_file: self.identity_file.clone(),
            remote_socket: self.remote_socket.clone(),
        }
    }
}

#[derive(Debug)]
struct RemoteSlot {
    /// 연결 작업끼리만 직렬화한다. UI가 읽는 상태 잠금은 네트워크 IO 동안 풀어 둔다.
    connection_gate: Arc<Mutex<()>>,
    spec: RemoteHostSpec,
    status: HostStatus,
    tunnel: Option<Tunnel>,
    placeholder_socket: PathBuf,
    failures: u32,
    /// 살아 있는 터널에서 잇달아 난 요청 시간 초과 수. 성공·터널 교체 때 0으로 돌아간다.
    timeouts: u32,
    /// 살아 있는 터널에서 짧은 창 안에 잇달아 난 단일 스트림 `EOF`/`BrokenPipe` 수.
    stream_eof_failures: u32,
    last_stream_eof_at: Option<Instant>,
    auth_failures: u32,
    next_retry_at: Option<Instant>,
    last_error: Option<String>,
    agent_fingerprint: Option<u64>,
    last_agent_probe: Option<Instant>,
    linger: LingerStatus,
    tunnel_starts: usize,
    generation: u64,
    transport_epoch: Arc<AtomicU64>,
    registration: Arc<()>,
    registration_active: Arc<AtomicBool>,
    /// 사용자가 사이드바에서 '연결 해제'를 눌러 수동으로 끊은 상태.
    /// `reconnect_now`로만 풀린다. 켜져 있으면 자동 재연결·폴링 재접속을 하지 않는다.
    suspended: bool,
    suspended_flag: Arc<AtomicBool>,
}

impl RemoteSlot {
    fn new(spec: RemoteHostSpec) -> Self {
        let placeholder_socket = ssh::local_socket(&spec.address)
            .unwrap_or_else(|_| std::env::temp_dir().join(format!("mk-fwd-{}.sock", spec.id)));
        Self {
            connection_gate: Arc::new(Mutex::new(())),
            spec,
            status: HostStatus::Connecting,
            tunnel: None,
            placeholder_socket,
            failures: 0,
            timeouts: 0,
            stream_eof_failures: 0,
            last_stream_eof_at: None,
            auth_failures: 0,
            next_retry_at: None,
            last_error: None,
            agent_fingerprint: None,
            last_agent_probe: None,
            linger: LingerStatus::NotApplicable,
            tunnel_starts: 0,
            generation: 0,
            transport_epoch: Arc::new(AtomicU64::new(0)),
            registration: Arc::new(()),
            registration_active: Arc::new(AtomicBool::new(true)),
            suspended: false,
            suspended_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        self.suspended_flag.store(suspended, Ordering::Release);
    }

    fn invalidate_registration(&mut self) {
        self.registration_active.store(false, Ordering::Release);
        self.registration = Arc::new(());
        self.registration_active = Arc::new(AtomicBool::new(true));
    }

    /// 죽은 터널을 슬롯에서 꺼내 돌려준다. 호출자는 슬롯 잠금을 푼 뒤 반환된 터널을 드롭해야 한다.
    fn reap_dead_tunnel(&mut self) -> Option<Tunnel> {
        if let Some(t) = &mut self.tunnel
            && !t.is_alive()
        {
            let dead = self.tunnel.take();
            self.generation = self.generation.wrapping_add(1);
            self.transport_epoch.fetch_add(1, Ordering::Release);
            return dead;
        }
        None
    }
}

impl Drop for RemoteSlot {
    fn drop(&mut self) {
        self.registration_active.store(false, Ordering::Release);
    }
}

/// 다중 원격 호스트 연결 관리자.
#[derive(Debug, Clone, Default)]
pub struct HostManager {
    external: Arc<Mutex<BTreeMap<String, ExternalHost>>>,
    slots: Arc<Mutex<BTreeMap<String, Arc<Mutex<RemoteSlot>>>>>,
    order: Arc<Mutex<Vec<String>>>,
    /// 같은 기기를 가리키는 중복 등록 id → 대표 id. 중복 id로 저장된 칸도 대표 슬롯의 터널을 쓴다.
    aliases: Arc<Mutex<BTreeMap<String, String>>>,
    local_dir: Option<PathBuf>,
    ssh_bin: Option<std::ffi::OsString>,
    agent_probe: Option<AgentProbe>,
}

impl HostManager {
    /// 외부 전송 목록 갱신은 SSH 슬롯을 제거하지 않는다. 팩토리는 타깃을 요청할 때만 호출한다.
    pub fn sync_external_hosts(&self, hosts: Vec<ExternalHost>) {
        if let Ok(mut map) = self.external.lock() {
            *map = hosts
                .into_iter()
                .map(|host| (host.spec.id.clone(), host))
                .collect();
        }
    }

    pub fn connection_info(&self, id: &str) -> Option<HostConnectionInfo> {
        if let Some(info) = self
            .external
            .lock()
            .ok()
            .and_then(|map| map.get(id).map(|host| host.info.clone()))
        {
            return Some(info);
        }
        let slot = self.slot(id)?;
        let s = slot.lock().ok()?;
        let linger_detail = s
            .linger
            .fix_command()
            .map(|cmd| format!("Linux systemd linger is disabled — run: {cmd}"));
        if s.status == HostStatus::AuthFailed || linger_detail.is_some() {
            return Some(HostConnectionInfo {
                status: s.status,
                detail: linger_detail,
                error: s.last_error.clone(),
            });
        }
        None
    }

    /// 원격 호스트에서 마지막으로 감지한 Linux systemd linger 상태.
    pub fn linger_status(&self, id: &str) -> LingerStatus {
        self.slot(id)
            .and_then(|slot| slot.lock().ok().map(|s| s.linger.clone()))
            .unwrap_or(LingerStatus::NotApplicable)
    }

    fn ordered_slots(&self) -> Vec<Arc<Mutex<RemoteSlot>>> {
        let Ok(map) = self.slots.lock() else {
            return Vec::new();
        };
        let Ok(order) = self.order.lock() else {
            return Vec::new();
        };
        order.iter().filter_map(|id| map.get(id).cloned()).collect()
    }

    /// 등록된 원격 호스트 중 Linux systemd linger가 꺼져 있는 항목을 돌려준다.
    pub fn linger_warnings(&self) -> Vec<(RemoteHostSpec, LingerStatus)> {
        self.ordered_slots()
            .into_iter()
            .filter_map(|slot| {
                let s = slot.lock().ok()?;
                s.linger
                    .is_disabled()
                    .then(|| (s.spec.clone(), s.linger.clone()))
            })
            .collect()
    }

    /// 원격 호스트가 백오프 대기 중이라면 다음 자동 재시도까지 남은 시간.
    pub fn next_retry_in(&self, id: &str) -> Option<Duration> {
        let slot = self.slot(id)?;
        let s = slot.lock().ok()?;
        s.next_retry_at?
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// `ensure_tunnel_socket`이 백오프 대기 중이라 돌려준 센티넬 `WouldBlock`인지 판별한다.
    /// OS `SO_RCVTIMEO` 만료의 raw `WouldBlock`과 구분할 때 쓴다.
    #[must_use]
    pub fn is_backoff_active_error(err: &io::Error) -> bool {
        is_backoff_active_error(err)
    }

    /// 테스트·격리 환경에서 로컬 터널 소켓 디렉터리와 `ssh` 실행 파일을 주입해 생성한다.
    pub fn with_ssh_program(local_dir: PathBuf, ssh_bin: std::ffi::OsString) -> Self {
        Self {
            local_dir: Some(local_dir),
            ssh_bin: Some(ssh_bin),
            ..Self::default()
        }
    }

    /// 테스트용: `ssh` 실행 파일과 함께 `ssh-agent` 잠금 해제 감지기까지 주입한다.
    #[cfg(all(test, unix))]
    pub(crate) fn with_ssh_and_agent_probe(
        local_dir: PathBuf,
        ssh_bin: std::ffi::OsString,
        probe: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Self {
        Self {
            local_dir: Some(local_dir),
            ssh_bin: Some(ssh_bin),
            agent_probe: Some(AgentProbe(Arc::new(probe))),
            ..Self::default()
        }
    }

    fn probe_agent(&self) -> Option<u64> {
        match &self.agent_probe {
            Some(probe) => (probe.0)(),
            None => ssh::ssh_agent_fingerprint(),
        }
    }

    /// 연속 실패 횟수에 따른 지수 백오프 지연(200ms → 400ms → 800ms → 1.6s → 3.2s → 최대 5s).
    /// [`OFFLINE_AFTER_FAILURES`]번을 넘기면 [`OFFLINE_BACKOFF_SCHEDULE`](60s → 120s → 180s → 300s)로
    /// 늘려, 꺼진 기기에 ssh를 반복적으로 띄우지 않는다.
    pub fn backoff_delay(failures: u32) -> Duration {
        if failures > OFFLINE_AFTER_FAILURES {
            let extra = failures.saturating_sub(OFFLINE_AFTER_FAILURES + 1);
            let idx = usize::try_from(extra)
                .unwrap_or(OFFLINE_BACKOFF_SCHEDULE.len() - 1)
                .min(OFFLINE_BACKOFF_SCHEDULE.len() - 1);
            return OFFLINE_BACKOFF_SCHEDULE
                .get(idx)
                .copied()
                .unwrap_or(OFFLINE_BACKOFF);
        }
        let shift = failures.saturating_sub(1).min(5);
        let factor = 1u32.checked_shl(shift).unwrap_or(32);
        INITIAL_BACKOFF.saturating_mul(factor).min(MAX_BACKOFF)
    }

    /// SSH 인증 실패 전용 느린 백오프(1회 2분 → 2회 5분 → 3회 이상 10분 상한).
    #[must_use]
    pub fn auth_backoff_delay(auth_failures: u32) -> Duration {
        let index = usize::try_from(auth_failures.saturating_sub(1))
            .unwrap_or(AUTH_BACKOFF_SCHEDULE.len() - 1)
            .min(AUTH_BACKOFF_SCHEDULE.len() - 1);
        AUTH_BACKOFF_SCHEDULE
            .get(index)
            .copied()
            .unwrap_or(Duration::from_secs(600))
    }

    /// 설정된 원격 호스트 목록을 동기화한다. 기존 호스트의 살아 있는 터널은 그대로 유지하고,
    /// 주소·포트·키가 바뀐 경우에만 기존 터널을 내린다.
    pub fn sync_specs(&self, specs: &[RemoteHostSpec]) {
        let (updates, removed) = {
            let Ok(mut map) = self.slots.lock() else {
                return;
            };
            let Ok(mut order) = self.order.lock() else {
                return;
            };
            order.clear();
            let mut keep = BTreeMap::new();
            let mut updates = Vec::new();
            for spec in specs {
                if spec.id.trim().is_empty() || spec.address.trim().is_empty() {
                    continue;
                }
                order.push(spec.id.clone());
                if let Some(existing) = map.remove(&spec.id) {
                    updates.push((Arc::clone(&existing), spec.clone()));
                    keep.insert(spec.id.clone(), existing);
                } else {
                    keep.insert(
                        spec.id.clone(),
                        Arc::new(Mutex::new(RemoteSlot::new(spec.clone()))),
                    );
                }
            }
            let removed: Vec<_> = std::mem::replace(&mut *map, keep).into_values().collect();
            (updates, removed)
        };
        let mut retired_tunnels = Vec::new();
        for slot in &removed {
            if let Ok(mut s) = slot.lock() {
                s.registration_active.store(false, Ordering::Release);
                s.generation = s.generation.wrapping_add(1);
                s.transport_epoch.fetch_add(1, Ordering::Release);
                if let Some(tunnel) = s.tunnel.take() {
                    retired_tunnels.push(tunnel);
                }
            }
        }
        for (existing, spec) in updates {
            if let Ok(mut slot) = existing.lock() {
                let transport_changed = slot.spec.address != spec.address
                    || slot.spec.port != spec.port
                    || slot.spec.identity_file != spec.identity_file
                    || slot.spec.remote_socket != spec.remote_socket;
                slot.spec = spec;
                if transport_changed {
                    slot.invalidate_registration();
                    slot.generation = slot.generation.wrapping_add(1);
                    slot.transport_epoch.fetch_add(1, Ordering::Release);
                    if let Some(tunnel) = slot.tunnel.take() {
                        retired_tunnels.push(tunnel);
                    }
                    slot.failures = 0;
                    slot.timeouts = 0;
                    slot.stream_eof_failures = 0;
                    slot.last_stream_eof_at = None;
                    slot.auth_failures = 0;
                    slot.next_retry_at = None;
                    slot.agent_fingerprint = None;
                    slot.last_agent_probe = None;
                    slot.linger = LingerStatus::NotApplicable;
                    slot.last_error = None;
                    slot.status = if slot.suspended {
                        HostStatus::Disconnected
                    } else {
                        HostStatus::Connecting
                    };
                }
            }
        }
        retire_tunnels(retired_tunnels);
        drop(removed);
    }

    pub fn specs(&self) -> Vec<RemoteHostSpec> {
        let mut specs: Vec<_> = self
            .ordered_slots()
            .into_iter()
            .filter_map(|slot| slot.lock().ok().map(|s| s.spec.clone()))
            .collect();
        if let Ok(external) = self.external.lock() {
            specs.extend(external.values().map(|h| h.spec.clone()));
        }
        specs
    }

    /// 등록된 원격 호스트와 현재 연결 상태를 등록 순서대로 돌려준다.
    pub fn statuses(&self) -> Vec<(RemoteHostSpec, HostStatus)> {
        let mut retired_tunnels = Vec::new();
        let mut statuses: Vec<_> = self
            .ordered_slots()
            .into_iter()
            .filter_map(|slot| {
                let mut s = slot.lock().ok()?;
                if let Some(dead) = s.reap_dead_tunnel() {
                    s.status = HostStatus::Disconnected;
                    retired_tunnels.push(dead);
                }
                Some((s.spec.clone(), s.status))
            })
            .collect();
        retire_tunnels(retired_tunnels);
        if let Ok(external) = self.external.lock() {
            statuses.extend(external.values().map(|h| (h.spec.clone(), h.info.status)));
        }
        statuses
    }

    pub fn status(&self, id: &str) -> HostStatus {
        if let Some(status) = self
            .external
            .lock()
            .ok()
            .and_then(|map| map.get(id).map(|host| host.info.status))
        {
            return status;
        }
        let Some(slot) = self.slot(id) else {
            return HostStatus::Disconnected;
        };
        let (status, dead_tunnel) = {
            let Ok(mut s) = slot.lock() else {
                return HostStatus::Disconnected;
            };
            let dead = s.reap_dead_tunnel();
            if dead.is_some() {
                s.status = HostStatus::Disconnected;
            }
            (s.status, dead)
        };
        retire_opt_tunnel(dead_tunnel);
        status
    }

    /// 터널 기동 횟수(단위·통합 테스트에서 호스트당 터널 재사용 검증용).
    pub fn tunnel_starts(&self, id: &str) -> usize {
        self.slot(id)
            .and_then(|slot| slot.lock().ok().map(|s| s.tunnel_starts))
            .unwrap_or(0)
    }

    /// 원격 중계(`krill __bridge`, Windows 원격)로 붙은 호스트가 보고한 OS 이름(`windows` 등).
    /// 소켓 포워딩(POSIX 원격)이거나 터널이 없으면 `None`. 대상 OS에 맞는 명령을 고를 때 쓴다.
    pub fn remote_os(&self, id: &str) -> Option<String> {
        let slot = self.slot(id)?;
        let s = slot.lock().ok()?;
        s.tunnel.as_ref()?.remote_os().map(str::to_owned)
    }

    /// 현재 살아 있는 터널의 자식 PID(테스트에서 터널 강제 종료 검증용).
    pub fn tunnel_pid(&self, id: &str) -> Option<u32> {
        let slot = self.slot(id)?;
        let mut s = slot.lock().ok()?;
        let t = s.tunnel.as_mut()?;
        t.is_alive().then(|| t.pid())
    }

    /// UI 스레드에서 안전하게 호출할 수 있는 인메모리 백오프 해제(터널 교체·디스크 IO 없음).
    pub fn clear_backoff(&self, id: &str) {
        if let Ok(mut external) = self.external.lock()
            && let Some(host) = external.get_mut(id)
        {
            host.info.status = HostStatus::Connecting;
            host.info.error = None;
            return;
        }
        let Some(slot) = self.slot(id) else {
            return;
        };
        let key = {
            let Ok(mut s) = slot.lock() else {
                return;
            };
            let key = self.offline_key(&s.spec);
            s.next_retry_at = None;
            s.failures = 0;
            s.timeouts = 0;
            s.stream_eof_failures = 0;
            s.last_stream_eof_at = None;
            s.auth_failures = 0;
            s.agent_fingerprint = None;
            s.last_agent_probe = None;
            s.last_error = None;
            s.set_suspended(false);
            if s.status != HostStatus::Connected {
                s.status = HostStatus::Connecting;
            }
            key
        };
        if let Ok(mut offline) = OFFLINE.lock() {
            offline.remove(&key);
        }
        if let Ok(mut auth) = AUTH_BACKOFF.lock() {
            auth.remove(&key);
        }
    }

    /// 사용자가 사이드바에서 '다시 연결'을 눌렀을 때 백오프를 즉시 해제하고 재연결 상태로 만든다.
    pub fn reconnect_now(&self, id: &str) {
        if let Ok(mut external) = self.external.lock()
            && let Some(host) = external.get_mut(id)
        {
            host.info.status = HostStatus::Connecting;
            host.info.error = None;
            return;
        }
        let Some(slot) = self.slot(id) else {
            return;
        };
        let (key, old_tunnel) = {
            let Ok(mut s) = slot.lock() else {
                return;
            };
            let key = self.offline_key(&s.spec);
            // 살아 있는 터널도 내린다: 원격 데몬 재탐색·깨우기는 터널을 새로 만들 때만 돈다(remote_query).
            s.generation = s.generation.wrapping_add(1);
            s.transport_epoch.fetch_add(1, Ordering::Release);
            let old_tunnel = s.tunnel.take();
            s.next_retry_at = None;
            s.failures = 0;
            s.timeouts = 0;
            s.stream_eof_failures = 0;
            s.last_stream_eof_at = None;
            s.auth_failures = 0;
            s.agent_fingerprint = None;
            s.last_agent_probe = None;
            s.last_error = None;
            s.set_suspended(false);
            s.status = HostStatus::Connecting;
            (key, old_tunnel)
        };
        // 사용자가 직접 누른 재연결은 다른 창이 내린 '꺼진 기기'·'인증 실패' 판정도 바로 푼다.
        if let Ok(mut offline) = OFFLINE.lock() {
            offline.remove(&key);
        }
        if let Ok(mut auth) = AUTH_BACKOFF.lock() {
            auth.remove(&key);
        }
        retire_opt_tunnel(old_tunnel);
    }

    /// 사용자가 사이드바에서 '연결 해제'를 눌렀을 때 터널을 내리고 수동 끊김으로 고정한다.
    /// `reconnect_now`로만 풀리며, 그 전까지 자동 재연결·폴링 재접속을 하지 않는다.
    pub fn disconnect_now(&self, id: &str) {
        if let Ok(mut external) = self.external.lock()
            && let Some(host) = external.get_mut(id)
        {
            host.info.status = HostStatus::Disconnected;
            return;
        }
        let Some(slot) = self.slot(id) else {
            return;
        };
        let old_tunnel = {
            let Ok(mut s) = slot.lock() else {
                return;
            };
            s.generation = s.generation.wrapping_add(1);
            s.transport_epoch.fetch_add(1, Ordering::Release);
            let old_tunnel = s.tunnel.take();
            s.next_retry_at = None;
            s.timeouts = 0;
            s.stream_eof_failures = 0;
            s.last_stream_eof_at = None;
            s.set_suspended(true);
            s.status = HostStatus::Disconnected;
            old_tunnel
        };
        retire_opt_tunnel(old_tunnel);
    }

    /// 지정한 [`HostId`]에 대한 전송 무관 [`HostTarget`]을 돌려준다.
    ///
    /// - `HostId::Local`: `allow_local_launch == true` (로컬 `krill-holder`/`krilld` 기동 허용).
    /// - `HostId::Remote(id)`: `allow_local_launch == false` (절대 로컬 데몬을 기동하지 않으며,
    ///   이 매니저가 관리하는 단일 공유 터널 소켓을 통해 통신).
    pub fn target_for(&self, host: &HostId, local_paths: Option<&Paths>) -> Option<HostTarget> {
        match host {
            HostId::Local => {
                let paths = local_paths.cloned().or_else(|| Paths::dev().ok())?;
                Some(HostTarget::local(paths))
            }
            HostId::Remote(id) => {
                if let Some(host) = self.external.lock().ok()?.get(id).cloned() {
                    return Some(HostTarget::remote_with_connector(
                        id.clone(),
                        host.socket,
                        (host.factory)(),
                    ));
                }
                let slot = self.slot(id)?;
                let (
                    initial_socket,
                    registration,
                    registration_active,
                    suspended_flag,
                    transport_epoch,
                ) = {
                    let slot = slot.lock().ok()?;
                    // Keep placeholder_socket stable across tunnel start/drop/restart so UI
                    // sources are not replaced solely because the ephemeral forwarding socket changed.
                    (
                        slot.placeholder_socket.clone(),
                        slot.registration.clone(),
                        Arc::clone(&slot.registration_active),
                        Arc::clone(&slot.suspended_flag),
                        Arc::clone(&slot.transport_epoch),
                    )
                };
                let manager = self.clone();
                let host_id = id.clone();
                let attempts: Arc<
                    Mutex<std::collections::HashMap<std::thread::ThreadId, AttemptToken>>,
                > = Arc::new(Mutex::new(std::collections::HashMap::new()));
                let ensure_attempts = Arc::clone(&attempts);
                let ensure_with_epoch: Arc<dyn Fn() -> io::Result<(PathBuf, u64)> + Send + Sync> =
                    Arc::new(move || {
                        let tid = std::thread::current().id();
                        if let Ok(mut guard) = ensure_attempts.lock() {
                            guard.remove(&tid);
                        }
                        let (sock, reg, gen_, epoch) =
                            manager.ensure_tunnel_socket_for_attempt(&host_id)?;
                        if let Ok(mut guard) = ensure_attempts.lock() {
                            guard.insert(tid, (reg, gen_));
                        }
                        Ok((sock, epoch))
                    });
                let ensure_sock = Arc::clone(&ensure_with_epoch);
                let outcome_attempts = Arc::clone(&attempts);
                let connector =
                    RemoteConnector::new(move || ensure_sock().map(|(sock, _)| sock), {
                        let manager = self.clone();
                        let host_id = id.clone();
                        let expected_slot = Arc::downgrade(&slot);
                        let expected_reg = Arc::clone(&registration);
                        move |ok, err| {
                            let tid = std::thread::current().id();
                            let fence = outcome_attempts
                                .lock()
                                .ok()
                                .and_then(|mut g| g.remove(&tid))
                                .map_or(OutcomeFence::None, OutcomeFence::Attempt);
                            manager.record_ipc_outcome_for_target(
                                &host_id,
                                &expected_slot,
                                &expected_reg,
                                fence,
                                ok,
                                err,
                            );
                        }
                    })
                    .with_ensure_socket_epoch(move || ensure_with_epoch())
                    .with_epoch_outcome({
                        let manager = self.clone();
                        let host_id = id.clone();
                        let expected_slot = Arc::downgrade(&slot);
                        let expected_reg = Arc::clone(&registration);
                        move |expected_epoch, ok, err| {
                            manager.record_ipc_outcome_for_target(
                                &host_id,
                                &expected_slot,
                                &expected_reg,
                                OutcomeFence::Epoch(expected_epoch),
                                ok,
                                err,
                            );
                        }
                    })
                    .with_lifetime(registration.clone(), move || {
                        registration_active.load(Ordering::Acquire)
                            && !suspended_flag.load(Ordering::Acquire)
                    })
                    .with_transport_epoch(move || transport_epoch.load(Ordering::Acquire))
                    .with_reset_backoff({
                        let manager = self.clone();
                        let host_id = id.clone();
                        move || manager.clear_backoff(&host_id)
                    });
                Some(HostTarget::remote_with_connector(
                    id.clone(),
                    initial_socket,
                    connector,
                ))
            }
        }
    }

    /// 같은 기기 중복 등록(`id` → 대표 id)을 알린다. [`Self::sync_specs`]에는 대표 명세만 넘긴다.
    pub fn set_aliases(&self, aliases: BTreeMap<String, String>) {
        if let Ok(mut map) = self.aliases.lock() {
            *map = aliases;
        }
    }

    fn slot(&self, id: &str) -> Option<Arc<Mutex<RemoteSlot>>> {
        let id = self
            .aliases
            .lock()
            .ok()
            .and_then(|a| a.get(id).cloned())
            .unwrap_or_else(|| id.to_owned());
        self.slots.lock().ok()?.get(&id).cloned()
    }

    fn offline_key(&self, spec: &RemoteHostSpec) -> OfflineKey {
        OfflineKey {
            ssh_bin: self.ssh_bin.clone(),
            local_dir: self.local_dir.clone(),
            destination: spec.address.clone(),
            port: spec.port,
            identity_file: spec.identity_file.clone(),
            remote_socket: spec.remote_socket.clone(),
        }
    }

    #[cfg(all(test, unix))]
    fn ensure_tunnel_socket(&self, id: &str) -> io::Result<PathBuf> {
        self.ensure_tunnel_socket_for_attempt(id)
            .map(|(sock, _, _, _)| sock)
    }

    fn ensure_tunnel_socket_for_attempt(
        &self,
        id: &str,
    ) -> io::Result<(PathBuf, Arc<()>, u64, u64)> {
        let slot = self.slot(id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::ConnectionRefused, "unknown remote host")
        })?;
        let gate = slot
            .lock()
            .map_err(|_| io::Error::other("remote host slot poisoned"))?
            .connection_gate
            .clone();
        let _connecting = gate
            .lock()
            .map_err(|_| io::Error::other("remote connection gate poisoned"))?;
        let mut s = slot
            .lock()
            .map_err(|_| io::Error::other("remote host slot poisoned"))?;

        if !s.registration_active.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "remote host removed",
            ));
        }

        if s.suspended {
            s.status = HostStatus::Disconnected;
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "remote host disconnected",
            ));
        }

        if let Some(dead) = s.reap_dead_tunnel() {
            drop(s);
            retire_tunnel(dead);
            s = slot
                .lock()
                .map_err(|_| io::Error::other("remote host slot poisoned"))?;
            if !s.registration_active.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "remote host removed",
                ));
            }
            if s.suspended {
                s.status = HostStatus::Disconnected;
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "remote host disconnected",
                ));
            }
        }

        let key = self.offline_key(&s.spec);
        if let Some(until) = s.next_retry_at {
            if Instant::now() < until {
                // 인증 실패로 느린 백오프 대기 중이라도 사용자가 `ssh-agent` 잠금을 풀거나 키를 추가하면 즉시 재시도한다.
                let agent_unlocked = if s.status == HostStatus::AuthFailed
                    && (self.agent_probe.is_some()
                        || s.last_agent_probe
                            .is_none_or(|t| t.elapsed() >= AGENT_PROBE_INTERVAL))
                {
                    let prev_fp = s.agent_fingerprint;
                    let probe_gen = s.generation;
                    s.last_agent_probe = Some(Instant::now());
                    drop(s);
                    let now_fp = self.probe_agent();
                    s = slot
                        .lock()
                        .map_err(|_| io::Error::other("remote host slot poisoned"))?;
                    if s.generation != probe_gen || !s.registration_active.load(Ordering::Acquire) {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionRefused,
                            "remote host settings changed while connecting",
                        ));
                    }
                    if s.suspended {
                        s.status = HostStatus::Disconnected;
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionRefused,
                            "remote host disconnected",
                        ));
                    }
                    let changed = now_fp.is_some() && now_fp != prev_fp;
                    if changed {
                        s.agent_fingerprint = now_fp;
                        s.auth_failures = 0;
                        s.next_retry_at = None;
                        s.status = HostStatus::Connecting;
                        if let Ok(mut auth) = AUTH_BACKOFF.lock() {
                            auth.remove(&key);
                        }
                    }
                    changed
                } else {
                    false
                };
                if !agent_unlocked {
                    return Err(backoff_active_io_error(
                        s.last_error
                            .clone()
                            .unwrap_or_else(|| "remote host backoff active".to_owned()),
                    ));
                }
            } else {
                s.next_retry_at = None;
                s.status = HostStatus::Connecting;
            }
        }

        if let Some(t) = &s.tunnel {
            return Ok((
                t.socket().to_path_buf(),
                Arc::clone(&s.registration),
                s.generation,
                s.transport_epoch.load(Ordering::Acquire),
            ));
        }

        // 다른 창에서 이미 SSH 인증 실패 백오프에 들어갔고 `ssh-agent` 상태도 그대로면 중복 시도를 막는다.
        if let Some((until, auth_failures, error, shared_fp)) = AUTH_BACKOFF
            .lock()
            .ok()
            .and_then(|auth| auth.get(&key).cloned())
            .filter(|(until, _, _, _)| Instant::now() < *until)
        {
            let probe_gen = s.generation;
            drop(s);
            let now_fp = self.probe_agent();
            let unlocked = now_fp.is_some() && now_fp != shared_fp;
            s = slot
                .lock()
                .map_err(|_| io::Error::other("remote host slot poisoned"))?;
            if s.generation != probe_gen || !s.registration_active.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "remote host settings changed while connecting",
                ));
            }
            if s.suspended {
                s.status = HostStatus::Disconnected;
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "remote host disconnected",
                ));
            }
            if unlocked {
                if let Ok(mut auth) = AUTH_BACKOFF.lock() {
                    auth.remove(&key);
                }
                s.auth_failures = 0;
                s.agent_fingerprint = now_fp;
            } else {
                s.auth_failures = s.auth_failures.max(auth_failures);
                s.next_retry_at = Some(until);
                s.last_error = Some(error.clone());
                s.agent_fingerprint = shared_fp;
                s.last_agent_probe = Some(Instant::now());
                s.status = HostStatus::AuthFailed;
                return Err(backoff_active_io_error(error));
            }
        }

        let tried = s.failures > 0;
        if let Some((until, error)) = OFFLINE
            .lock()
            .ok()
            .and_then(|offline| offline.get(&key).cloned())
            .filter(|(until, _)| tried && Instant::now() < *until)
        {
            // 다른 창의 관리자가 방금 꺼진 기기로 판정했다. 이 관리자도 한 번은 직접 시도해 봤으면(새 창은 첫 시도를 한다:
            // 그사이 사용자가 기기를 켰을 수 있다) ssh를 다시 띄우지 않고 그 판정을 따른다.
            s.failures = s.failures.max(OFFLINE_AFTER_FAILURES.saturating_add(1));
            s.next_retry_at = Some(until);
            s.last_error = Some(error.clone());
            s.status = HostStatus::Disconnected;
            return Err(backoff_active_io_error(error));
        }

        s.status = HostStatus::Connecting;
        let opts = s.spec.to_ssh_options();
        let generation = s.generation;
        let is_offline_probe = s.failures >= OFFLINE_AFTER_FAILURES;
        let (query_connect_secs, query_timeout, tunnel_connect_secs) = if is_offline_probe {
            (
                OFFLINE_CONNECT_TIMEOUT_SECS,
                OFFLINE_QUERY_TIMEOUT,
                OFFLINE_CONNECT_TIMEOUT_SECS,
            )
        } else {
            (
                NORMAL_QUERY_CONNECT_TIMEOUT_SECS,
                NORMAL_QUERY_TIMEOUT,
                NORMAL_TUNNEL_CONNECT_TIMEOUT_SECS,
            )
        };
        drop(s);
        let started = if let (Some(local_dir), Some(ssh_bin)) = (&self.local_dir, &self.ssh_bin) {
            opts.validate()
                .and_then(|()| {
                    ssh::resolve_remote_endpoint_with_linger_program_and_timeouts(
                        &opts,
                        ssh_bin,
                        query_connect_secs,
                        query_timeout,
                    )
                })
                .and_then(|(remote, linger)| {
                    let local = ssh::local_socket_in(local_dir, &opts.destination)?;
                    let ready_timeout = endpoint_ready_timeout(&remote, is_offline_probe);
                    Tunnel::start_endpoint_with_program_and_timeouts(
                        &opts,
                        local,
                        &remote,
                        ssh_bin,
                        tunnel_connect_secs,
                        ready_timeout,
                    )
                    .map(|tunnel| (tunnel, linger))
                })
        } else {
            let prog = ssh::ssh_program();
            opts.validate()
                .and_then(|()| {
                    ssh::resolve_remote_endpoint_with_linger_program_and_timeouts(
                        &opts,
                        &prog,
                        query_connect_secs,
                        query_timeout,
                    )
                })
                .and_then(|(remote, linger)| {
                    let local = ssh::local_socket(&opts.destination)?;
                    let ready_timeout = endpoint_ready_timeout(&remote, is_offline_probe);
                    Tunnel::start_endpoint_with_program_and_timeouts(
                        &opts,
                        local,
                        &remote,
                        &prog,
                        tunnel_connect_secs,
                        ready_timeout,
                    )
                    .map(|tunnel| (tunnel, linger))
                })
        };
        let mut s = slot
            .lock()
            .map_err(|_| io::Error::other("remote host slot poisoned"))?;
        if s.generation != generation || !s.registration_active.load(Ordering::Acquire) {
            drop(s);
            if let Ok((tunnel, _)) = started {
                retire_tunnel(tunnel);
            }
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "remote host settings changed while connecting",
            ));
        }
        match started {
            Ok((tunnel, linger)) => {
                if let Ok(mut offline) = OFFLINE.lock() {
                    offline.remove(&key);
                }
                if let Ok(mut auth) = AUTH_BACKOFF.lock() {
                    auth.remove(&key);
                }
                let sock = tunnel.socket().to_path_buf();
                let replaced = s.tunnel.replace(tunnel);
                s.auth_failures = 0;
                s.agent_fingerprint = None;
                s.last_agent_probe = None;
                s.linger = linger;
                s.tunnel_starts = s.tunnel_starts.saturating_add(1);
                s.timeouts = 0;
                s.stream_eof_failures = 0;
                s.last_stream_eof_at = None;
                let result = Ok((
                    sock,
                    Arc::clone(&s.registration),
                    s.generation,
                    s.transport_epoch.load(Ordering::Acquire),
                ));
                drop(s);
                retire_opt_tunnel(replaced);
                result
            }
            Err(err) => {
                let message = err.to_string();
                let is_auth = ssh::is_ssh_auth_failure(&message);
                if is_auth {
                    s.auth_failures = s.auth_failures.saturating_add(1);
                    let delay = Self::auth_backoff_delay(s.auth_failures);
                    let until = Instant::now() + delay;
                    s.next_retry_at = Some(until);
                    s.last_error = Some(message.clone());
                    s.status = HostStatus::AuthFailed;
                    let auth_failures = s.auth_failures;
                    drop(s);
                    let fp = self.probe_agent();
                    let mut still_current = false;
                    if let Ok(mut s) = slot.lock()
                        && s.generation == generation
                        && s.registration_active.load(Ordering::Acquire)
                    {
                        s.agent_fingerprint = fp;
                        s.last_agent_probe = Some(Instant::now());
                        still_current = true;
                    }
                    if still_current && let Ok(mut auth) = AUTH_BACKOFF.lock() {
                        auth.insert(key, (until, auth_failures, message.clone(), fp));
                    }
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
                }
                s.failures = s.failures.saturating_add(1);
                let delay = Self::backoff_delay(s.failures);
                let until = Instant::now() + delay;
                s.next_retry_at = Some(until);
                s.last_error = Some(message.clone());
                s.status = HostStatus::Disconnected;
                if delay >= OFFLINE_BACKOFF
                    && let Ok(mut offline) = OFFLINE.lock()
                {
                    offline.insert(key, (until, message.clone()));
                }
                // Normalize NotFound so callers (e.g. shell::is_permanent_error) treat remote
                // tunnel setup failure as transient and keep retrying with backoff.
                let kind = if err.kind() == io::ErrorKind::NotFound {
                    io::ErrorKind::ConnectionRefused
                } else {
                    err.kind()
                };
                Err(io::Error::new(kind, message))
            }
        }
    }

    /// 활성 터널을 강제 종료하고 상태를 `Disconnected`(백오프 포함)로 전환한다.
    pub fn kill_tunnel(&self, id: &str) {
        let Some(slot) = self.slot(id) else {
            return;
        };
        let old_tunnel = {
            let Ok(mut s) = slot.lock() else {
                return;
            };
            s.generation = s.generation.wrapping_add(1);
            s.transport_epoch.fetch_add(1, Ordering::Release);
            let old_tunnel = s.tunnel.take();
            s.failures = s.failures.saturating_add(1);
            s.timeouts = 0;
            s.stream_eof_failures = 0;
            s.last_stream_eof_at = None;
            let delay = Self::backoff_delay(s.failures);
            s.next_retry_at = Some(Instant::now() + delay);
            s.status = HostStatus::Disconnected;
            old_tunnel
        };
        retire_opt_tunnel(old_tunnel);
    }

    #[cfg(all(test, unix))]
    fn record_ipc_outcome(&self, id: &str, ok: bool, err: Option<&io::Error>) {
        self.record_ipc_outcome_for_attempt(id, None, ok, err);
    }

    fn record_ipc_outcome_for_target(
        &self,
        id: &str,
        expected_slot: &std::sync::Weak<Mutex<RemoteSlot>>,
        expected_reg: &Arc<()>,
        fence: OutcomeFence,
        ok: bool,
        err: Option<&io::Error>,
    ) {
        let (Some(slot), Some(expected)) = (self.slot(id), expected_slot.upgrade()) else {
            return;
        };
        if !Arc::ptr_eq(&slot, &expected) {
            return;
        }
        self.record_ipc_outcome_in_slot(&slot, Some(expected_reg), fence, ok, err);
    }

    #[cfg(all(test, unix))]
    fn record_ipc_outcome_for_attempt(
        &self,
        id: &str,
        attempt: Option<(Arc<()>, u64)>,
        ok: bool,
        err: Option<&io::Error>,
    ) {
        let Some(slot) = self.slot(id) else {
            return;
        };
        let fence = attempt.map_or(OutcomeFence::None, OutcomeFence::Attempt);
        self.record_ipc_outcome_in_slot(&slot, None, fence, ok, err);
    }

    fn record_ipc_outcome_in_slot(
        &self,
        slot: &Mutex<RemoteSlot>,
        expected_reg: Option<&Arc<()>>,
        fence: OutcomeFence,
        ok: bool,
        err: Option<&io::Error>,
    ) {
        let mut retired_tunnel = None;
        {
            let Ok(mut s) = slot.lock() else {
                return;
            };
            if !s.registration_active.load(Ordering::Acquire) {
                return;
            }
            if let Some(reg) = expected_reg
                && !Arc::ptr_eq(&s.registration, reg)
            {
                return;
            }
            match fence {
                OutcomeFence::None => {}
                OutcomeFence::Attempt((attempt_reg, attempt_gen)) => {
                    if !Arc::ptr_eq(&s.registration, &attempt_reg) || s.generation != attempt_gen {
                        return;
                    }
                }
                OutcomeFence::Epoch(expected_epoch) => {
                    if s.transport_epoch.load(Ordering::Acquire) != expected_epoch {
                        return;
                    }
                }
            }
            if s.suspended {
                s.status = HostStatus::Disconnected;
                return;
            }
            if ok {
                let key = (s.failures >= OFFLINE_AFTER_FAILURES).then(|| self.offline_key(&s.spec));
                s.failures = 0;
                s.timeouts = 0;
                s.stream_eof_failures = 0;
                s.last_stream_eof_at = None;
                s.auth_failures = 0;
                s.agent_fingerprint = None;
                s.last_agent_probe = None;
                s.next_retry_at = None;
                s.last_error = None;
                s.status = HostStatus::Connected;
                drop(s);
                if let Some(key) = key
                    && let Ok(mut offline) = OFFLINE.lock()
                {
                    offline.remove(&key);
                }
                return;
            }
            // 이미 ensure_tunnel_socket에서 백오프가 걸린 상태라면 실패 횟수를 중복 증가시키지 않는다.
            // OS `SO_RCVTIMEO` 만료의 raw `WouldBlock`(`os error 35`)은 백오프 센티넬이 아니므로
            // 일반 시간 초과 오류로 처리해 터널을 내리고 백오프에 진입한다.
            // 인증 실패 백오프(`AuthFailed`) 상태도 그대로 보존한다.
            if err.is_some_and(is_backoff_active_error) {
                if s.status != HostStatus::AuthFailed {
                    s.status = HostStatus::Disconnected;
                }
                return;
            }
            if err.is_some_and(|e| ssh::is_ssh_auth_failure(&e.to_string())) {
                s.status = HostStatus::AuthFailed;
                return;
            }
            let timed_out = err.is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                )
            });
            if timed_out && s.tunnel.as_mut().is_some_and(Tunnel::is_alive) {
                s.timeouts = s.timeouts.saturating_add(1);
                if s.timeouts < TIMEOUTS_BEFORE_TUNNEL_DROP {
                    // 그 요청의 소켓은 호출자가 이미 버렸다. 터널·세대·백오프는 그대로 둬 다른 연결을 살린다.
                    if let Some(e) = err {
                        s.last_error = Some(e.to_string());
                    }
                    return;
                }
            }
            let stream_eof = err.is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                )
            });
            // 원격 중계(`RemoteEndpoint::Bridge`) 터널은 연결마다 ControlMaster 위에 별도
            // `krill __bridge` 채널을 띄우므로 단일 스트림 EOF로 공유 터널 전체를 내리지 않는다.
            // (POSIX `-L` 포워드는 원격 데몬 사망 시 즉시 EOF를 반환하므로 기존 즉시 재구축을 유지.)
            let is_bridge_tunnel = s.tunnel.as_ref().is_some_and(|t| t.remote_os().is_some());
            if stream_eof && is_bridge_tunnel && s.tunnel.as_mut().is_some_and(Tunnel::is_alive) {
                let now = Instant::now();
                let in_window = s
                    .last_stream_eof_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) <= STREAM_EOF_WINDOW);
                s.stream_eof_failures = if in_window {
                    s.stream_eof_failures.saturating_add(1)
                } else {
                    1
                };
                s.last_stream_eof_at = Some(now);
                if s.stream_eof_failures < STREAM_EOFS_BEFORE_TUNNEL_DROP {
                    // 단일 스트림 일시 EOF로 살아 있는 공유 터널·전송 세대 전체를 내리지 않는다.
                    if let Some(e) = err {
                        s.last_error = Some(e.to_string());
                    }
                    return;
                }
            }
            s.timeouts = 0;
            s.stream_eof_failures = 0;
            s.last_stream_eof_at = None;
            s.transport_epoch.fetch_add(1, Ordering::Release);
            let mut dropped_tunnel = false;
            if let Some(t) = &mut s.tunnel
                && !t.is_alive()
            {
                retired_tunnel = s.tunnel.take();
                dropped_tunnel |= retired_tunnel.is_some();
            }
            s.failures = s.failures.saturating_add(1);
            // 터널은 살았는데 원격 krilld에 닿지 못했다(원격 소켓 없음·데몬 죽음·채널 시간 초과·로컬 소켓 거부/소실).
            // 터널을 내려야 다음 시도에서 원격 경로를 다시 찾고 데몬을 깨운다. 그대로 두면 앱을 재시작할 때까지 계속 실패했다.
            if (err.is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                )
            }) || s.failures >= OFFLINE_AFTER_FAILURES)
                && let Some(t) = s.tunnel.take()
            {
                retired_tunnel = Some(t);
                dropped_tunnel = true;
            }
            if dropped_tunnel {
                s.generation = s.generation.wrapping_add(1);
            }
            let delay = Self::backoff_delay(s.failures);
            let until = Instant::now() + delay;
            s.next_retry_at = Some(until);
            if let Some(e) = err {
                s.last_error = Some(e.to_string());
            }
            if s.failures >= OFFLINE_AFTER_FAILURES
                && let Ok(mut offline) = OFFLINE.lock()
            {
                let key = self.offline_key(&s.spec);
                let offline_until = Instant::now() + delay.max(OFFLINE_BACKOFF);
                let message = s
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "remote host unreachable".to_owned());
                offline.insert(key, (offline_until, message));
            }
            s.status = HostStatus::Disconnected;
        }
        retire_opt_tunnel(retired_tunnel);
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod timeout_backoff_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn timed_out_ipc_drops_live_tunnel_and_schedules_backoff() {
        let dir = std::env::temp_dir().join(format!("m131-timeout-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh");
        fs::write(
            &script,
            r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; sleep 60' "${fwd%%:*}"
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
        manager.sync_specs(&[RemoteHostSpec {
            id: "studio".into(),
            label: "Studio".into(),
            address: "owen@studio.local".into(),
            port: Some(2222),
            identity_file: None,
            remote_socket: Some("/tmp/remote.sock".into()),
        }]);
        manager.ensure_tunnel_socket("studio").unwrap();
        assert!(manager.tunnel_pid("studio").is_some());

        let timeout = io::Error::new(io::ErrorKind::TimedOut, "ServerHello timed out");
        let pid = manager.tunnel_pid("studio");
        let status = manager.status("studio");
        for _ in 1..TIMEOUTS_BEFORE_TUNNEL_DROP {
            manager.record_ipc_outcome("studio", false, Some(&timeout));
        }
        assert_eq!(
            manager.tunnel_pid("studio"),
            pid,
            "a slow reply on a live tunnel must not tear it down"
        );
        assert_eq!(manager.status("studio"), status);
        manager.ensure_tunnel_socket("studio").unwrap();

        // 사이에 성공이 끼면 다시 센다.
        manager.record_ipc_outcome("studio", true, None);
        for _ in 1..TIMEOUTS_BEFORE_TUNNEL_DROP {
            manager.record_ipc_outcome("studio", false, Some(&timeout));
        }
        assert_eq!(manager.tunnel_pid("studio"), pid);

        manager.record_ipc_outcome("studio", false, Some(&timeout));
        assert_eq!(
            manager.tunnel_pid("studio"),
            None,
            "consecutive TimedOut must drop the wedged tunnel"
        );
        assert_eq!(manager.status("studio"), HostStatus::Disconnected);
        let retry_err = manager.ensure_tunnel_socket("studio").unwrap_err();
        assert_eq!(retry_err.kind(), io::ErrorKind::WouldBlock);
        drop(manager);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ensure_socket_failure_counts_once_and_stale_generation_outcome_is_ignored() {
        let dir = std::env::temp_dir().join(format!("m131-fence-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let bad_ssh = dir.join("fail-ssh");
        fs::write(&bad_ssh, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&bad_ssh, fs::Permissions::from_mode(0o700)).unwrap();

        let manager = HostManager::with_ssh_program(dir.clone(), bad_ssh.into_os_string());
        manager.sync_specs(&[RemoteHostSpec {
            id: "studio".into(),
            label: "Studio".into(),
            address: "owen@studio.local".into(),
            port: None,
            identity_file: None,
            remote_socket: Some("/tmp/remote.sock".into()),
        }]);
        let target = manager
            .target_for(&HostId::Remote("studio".into()), None)
            .unwrap();
        let hello = krill_proto::ipc::ClientHello {
            proto_min: 1,
            proto_max: 1,
            features: 0,
            role: krill_proto::ipc::ClientRole::Cli,
            name: "test".into(),
        };
        assert!(target.connect(&hello).is_err());
        let failures = manager
            .slot("studio")
            .and_then(|slot| slot.lock().ok().map(|s| s.failures));
        assert_eq!(
            failures,
            Some(1),
            "ensure_socket error must increment failures only once"
        );

        let good_ssh = dir.join("ok-ssh");
        fs::write(
            &good_ssh,
            r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; sleep 60' "${fwd%%:*}"
"#,
        )
        .unwrap();
        fs::set_permissions(&good_ssh, fs::Permissions::from_mode(0o700)).unwrap();

        let manager2 = HostManager::with_ssh_program(dir.clone(), good_ssh.into_os_string());
        manager2.sync_specs(&[RemoteHostSpec {
            id: "studio".into(),
            label: "Studio".into(),
            address: "owen@studio.local".into(),
            port: None,
            identity_file: None,
            remote_socket: Some("/tmp/remote.sock".into()),
        }]);
        let (_, reg1, gen1, _) = manager2.ensure_tunnel_socket_for_attempt("studio").unwrap();
        manager2.reconnect_now("studio");
        let (_, reg2, gen2, _) = manager2.ensure_tunnel_socket_for_attempt("studio").unwrap();
        manager2.record_ipc_outcome_for_attempt("studio", Some((reg2, gen2)), true, None);
        let pid2 = manager2.tunnel_pid("studio").unwrap();

        let timeout = io::Error::new(io::ErrorKind::TimedOut, "stale RPC timeout");
        manager2.record_ipc_outcome_for_attempt(
            "studio",
            Some((reg1, gen1)),
            false,
            Some(&timeout),
        );
        assert_eq!(manager2.status("studio"), HostStatus::Connected);
        assert_eq!(manager2.tunnel_pid("studio"), Some(pid2));

        drop(manager2);
        drop(manager);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn silent_peer_timeout_maps_would_block_to_timed_out_drops_tunnel_and_engages_backoff() {
        let dir = std::env::temp_dir().join(format!("rem01-silent-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        // Bind a local listener that accepts and holds the socket open without writing.
        let silent_sock = dir.join("silent.sock");
        let listener = std::os::unix::net::UnixListener::bind(&silent_sock).unwrap();
        let accept_thread = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_millis(400));
                drop(stream);
            }
        });
        let hello = krill_proto::ipc::ClientHello {
            proto_min: 1,
            proto_max: 1,
            features: 0,
            role: krill_proto::ipc::ClientRole::Cli,
            name: "rem01-test".into(),
        };
        let err = krill_proto::daemon::handshake(&silent_sock, &hello, Duration::from_millis(100))
            .unwrap_err();
        assert_eq!(
            err.kind(),
            io::ErrorKind::TimedOut,
            "SO_RCVTIMEO expiry must normalize EAGAIN/WouldBlock to TimedOut, got {err:?}"
        );
        accept_thread.join().ok();

        // Raw OS WouldBlock (os error 35) reaching record_ipc_outcome must NOT be ignored as backoff:
        // it must drop s.tunnel, bump transport_epoch, increment failures, and set next_retry_at.
        let script = dir.join("ssh");
        fs::write(
            &script,
            r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; sleep 60' "${fwd%%:*}"
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

        let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
        manager.sync_specs(&[RemoteHostSpec {
            id: "rem01-host".into(),
            label: "REM01".into(),
            address: "owen@rem01.local".into(),
            port: None,
            identity_file: None,
            remote_socket: Some("/tmp/remote.sock".into()),
        }]);
        let target = manager
            .target_for(&HostId::Remote("rem01-host".into()), None)
            .unwrap();
        manager.ensure_tunnel_socket("rem01-host").unwrap();
        assert!(manager.tunnel_pid("rem01-host").is_some());
        let epoch_before = target.transport_epoch();

        let raw_would_block = io::Error::from(io::ErrorKind::WouldBlock);
        for _ in 0..TIMEOUTS_BEFORE_TUNNEL_DROP {
            manager.record_ipc_outcome("rem01-host", false, Some(&raw_would_block));
        }
        assert_eq!(
            manager.tunnel_pid("rem01-host"),
            None,
            "repeated raw OS WouldBlock must drop the wedged tunnel"
        );
        assert!(
            target.transport_epoch() > epoch_before,
            "raw OS WouldBlock must bump transport_epoch"
        );
        let slot = manager.slot("rem01-host").unwrap();
        let (failures, has_retry) = {
            let s = slot.lock().unwrap();
            (s.failures, s.next_retry_at.is_some())
        };
        assert_eq!(failures, 1);
        assert!(has_retry, "next_retry_at must be set on timeout");

        // By contrast, the active backoff error returned by ensure_tunnel_socket must not double-count.
        let backoff_err = manager.ensure_tunnel_socket("rem01-host").unwrap_err();
        assert_eq!(backoff_err.kind(), io::ErrorKind::WouldBlock);
        manager.record_ipc_outcome("rem01-host", false, Some(&backoff_err));
        assert_eq!(slot.lock().unwrap().failures, 1);

        // Reaching OFFLINE_AFTER_FAILURES via IPC outcomes must populate cross-window OFFLINE.
        for _ in 0..OFFLINE_AFTER_FAILURES {
            manager.record_ipc_outcome("rem01-host", false, Some(&err));
        }
        let offline_key = manager.offline_key(&slot.lock().unwrap().spec);
        assert!(
            OFFLINE.lock().unwrap().contains_key(&offline_key),
            "IPC failures reaching OFFLINE_AFTER_FAILURES must mark host in cross-window OFFLINE"
        );
        OFFLINE.lock().unwrap().remove(&offline_key);

        drop(manager);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn single_eof_on_live_bridge_tunnel_is_resilient_and_consecutive_eof_drops() {
        let dir = std::env::temp_dir().join(format!("m131-eof-resilient-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh");
        fs::write(
            &script,
            r#"#!/bin/sh
last=""
for a in "$@"; do
  last="$a"
done
case "$last" in
  *--probe)
    printf 'krill-os=windows\nkrill-arch=x86_64\nkrill-version=0.5.28\nkrill-bridge=ok\n'
    # Match real `krill __bridge --probe`: block until stdin EOF.
    # `bridge::probe()` passes Stdio::null() (exits immediately), while
    # `Relay::start()` keeps Stdio::piped() open even when `control_path()`
    # omits `ControlMaster=yes` under long `TMPDIR` paths (SUN_PATH_MAX).
    exec cat >/dev/null
    ;;
  *)
    exit 1
    ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

        let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
        manager.sync_specs(&[RemoteHostSpec {
            id: "win-pc".into(),
            label: "Win PC".into(),
            address: "owen@win-pc.local".into(),
            port: None,
            identity_file: None,
            remote_socket: None,
        }]);
        let target = manager
            .target_for(&HostId::Remote("win-pc".into()), None)
            .unwrap();
        manager.ensure_tunnel_socket("win-pc").unwrap();
        assert_eq!(manager.remote_os("win-pc").as_deref(), Some("windows"));
        // Give the fake keepalive child time to exit if it failed to stay open on stdin.
        std::thread::sleep(Duration::from_millis(25));
        manager.record_ipc_outcome("win-pc", true, None);
        let pid = manager.tunnel_pid("win-pc").unwrap();
        let epoch_before = target.transport_epoch();

        // Single UnexpectedEof on a live Bridge tunnel must NOT drop the tunnel or arm backoff.
        let eof = io::Error::new(io::ErrorKind::UnexpectedEof, "single channel EOF");
        manager.record_ipc_outcome("win-pc", false, Some(&eof));
        assert_eq!(manager.tunnel_pid("win-pc"), Some(pid));
        assert_eq!(manager.status("win-pc"), HostStatus::Connected);
        assert_eq!(target.transport_epoch(), epoch_before);
        assert!(manager.ensure_tunnel_socket("win-pc").is_ok());

        // An intervening success resets the streak, so another single BrokenPipe still keeps the tunnel.
        manager.record_ipc_outcome("win-pc", true, None);
        let pipe = io::Error::new(io::ErrorKind::BrokenPipe, "single broken pipe");
        manager.record_ipc_outcome("win-pc", false, Some(&pipe));
        assert_eq!(manager.tunnel_pid("win-pc"), Some(pid));
        assert_eq!(target.transport_epoch(), epoch_before);

        // A second consecutive EOF/BrokenPipe within the window drops the tunnel and arms backoff.
        manager.record_ipc_outcome("win-pc", false, Some(&eof));
        assert_eq!(manager.tunnel_pid("win-pc"), None);
        assert_eq!(manager.status("win-pc"), HostStatus::Disconnected);
        assert!(target.transport_epoch() > epoch_before);
        let backoff_err = manager.ensure_tunnel_socket("win-pc").unwrap_err();
        assert!(HostManager::is_backoff_active_error(&backoff_err));

        drop(manager);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn retiring_live_tunnel_does_not_block_disconnect_or_reconnect() {
        let dir = std::env::temp_dir().join(format!("m131-nbd-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh");
        fs::write(
            &script,
            r#"#!/bin/sh
prev=""
for a in "$@"; do
  if [ "$prev" = "-L" ]; then fwd="$a"; fi
  prev="$a"
done
exec /usr/bin/perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Local => $ARGV[0], Listen => 5) or exit 3; sleep 60' "${fwd%%:*}"
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();

        let manager = HostManager::with_ssh_program(dir.clone(), script.into_os_string());
        manager.sync_specs(&[RemoteHostSpec {
            id: "studio".into(),
            label: "Studio".into(),
            address: "owen@studio.local".into(),
            port: None,
            identity_file: None,
            remote_socket: Some("/tmp/remote.sock".into()),
        }]);
        manager.ensure_tunnel_socket("studio").unwrap();
        assert!(manager.tunnel_pid("studio").is_some());

        let t0 = Instant::now();
        manager.disconnect_now("studio");
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "disconnect_now must offload Tunnel::drop and return promptly"
        );
        assert_eq!(manager.tunnel_pid("studio"), None);
        assert_eq!(manager.status("studio"), HostStatus::Disconnected);

        drop(manager);
        // Give background reaper a brief moment to clean up before removing dir.
        std::thread::sleep(Duration::from_millis(50));
        fs::remove_dir_all(&dir).ok();
    }
}
