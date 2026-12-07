//! `krill-link connect <호스트 id>` 클라이언트 터널 및 상태 조회(`krill-link status --json`, lib API).
//!
//! - `<state_dir>/run/hosts/<id>.sock`를 리슨하고 각 UDS 연결마다 QUIC bi-stream을 연다.
//! - QUIC 연결이 끊기면 지수 백오프(50ms 시작, 상한 2,000ms)로 자동 재연결하며 로컬 소켓은 닫지 않고 유지한다.
//! - 앱(MK-131 호스트 계층)과 CLI가 소켓 경로 규칙 및 연결 상태(연결됨/연결 중/끊김, 직접/중계 경로, RTT)를
//!   조회할 수 있도록 함수와 상태 파일(`<state_dir>/run/hosts/<id>.status.json`)을 제공한다.

use std::fs::{self, DirBuilder};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{
    ConnectOptions, HostTunnelStatus, LinkStatusReport, RouteKind, TunnelErrorKind, TunnelState,
    inspect_connection_route, reconnect_backoff_delay,
};
use iroh::endpoint::Connection;
use krill_proto::daemon::SUN_PATH_MAX;
use krill_proto::os::fs::DirBuilderExt as _;
use tokio::sync::{Notify, oneshot, watch};

use crate::config::{LinkConfig, RelaySetting};
use crate::identity::DeviceIdentity;
use crate::local::Listener;
use crate::serve::{build_iroh_endpoint, is_serve_running, raise_nofile_limit};
use crate::store::{
    acquire_instance_lock, find_host, load_devices, load_hosts, now_unix_ms, validate_host_id,
    write_status_0600,
};
use crate::{ALPN_LINK, Error};

/// 원격 호스트의 로컬 `AF_UNIX` 소켓 경로(`<state_dir>/run/hosts/<host_id>.sock`)를 계산하고
/// 플랫폼 `SUN_PATH_MAX`(macOS 104·Windows 108바이트) 제한을 검증한다(CONVENTIONS A6).
pub fn host_socket_path(state_dir: &Path, host_id: &str) -> Result<PathBuf, Error> {
    validate_host_id(host_id)?;
    let path = state_dir
        .join("run/hosts")
        .join(format!("{}.sock", host_id.trim()));
    if path.as_os_str().len() >= SUN_PATH_MAX {
        return Err(Error::PathTooLong(path));
    }
    Ok(path)
}

/// 원격 호스트의 상태 파일 경로(`<state_dir>/run/hosts/<host_id>.status.json`)를 계산한다.
pub fn host_status_path(state_dir: &Path, host_id: &str) -> Result<PathBuf, Error> {
    validate_host_id(host_id)?;
    Ok(state_dir
        .join("run/hosts")
        .join(format!("{}.status.json", host_id.trim())))
}

/// 특정 원격 호스트의 현재 터널 상태를 조회한다.
///
/// `connect` 프로세스가 살아 있지 않거나 상태 파일이 없으면 `TunnelState::Disconnected`를 돌려준다.
pub fn host_status(state_dir: &Path, host_id: &str) -> Result<HostTunnelStatus, Error> {
    let host = find_host(state_dir, host_id)?;
    let sock_path = host_socket_path(state_dir, &host.id)?;
    let status_file = host_status_path(state_dir, &host.id)?;

    if let Ok(text) = fs::read_to_string(&status_file)
        && let Ok(mut parsed) = serde_json::from_str::<HostTunnelStatus>(&text)
    {
        let alive = is_tunnel_alive(&parsed) && sock_path.exists();
        if alive {
            return Ok(parsed);
        }
        parsed.state = TunnelState::Disconnected;
        parsed.route = RouteKind::None;
        parsed.remote_addr = None;
        parsed.rtt_ms = None;
        parsed.pid = None;
        for stream in &mut parsed.streams {
            stream.state = crate::resume::StreamPhase::Closed;
            stream.close_reason = Some("tunnel process stopped".to_owned());
        }
        return Ok(parsed);
    }

    Ok(HostTunnelStatus {
        host_id: host.id,
        host_name: host.name,
        node_id: host.node_id,
        socket_path: sock_path,
        state: TunnelState::Disconnected,
        route: RouteKind::None,
        remote_addr: None,
        rtt_ms: None,
        reconnect_attempt: 0,
        updated_at_ms: now_unix_ms(),
        pid: None,
        build: String::new(),
        last_error: None,
        last_error_kind: None,
        streams: Vec::new(),
    })
}

/// `link/hosts.toml`에 등록된 모든 원격 호스트의 터널 상태를 조회한다.
pub fn all_host_statuses(state_dir: &Path) -> Result<Vec<HostTunnelStatus>, Error> {
    let hosts = load_hosts(state_dir)?;
    let mut out = Vec::with_capacity(hosts.len());
    for h in hosts {
        out.push(host_status(state_dir, &h.id)?);
    }
    Ok(out)
}

/// 로컬 기기 신원·설정·서버 상태·모든 원격 호스트 터널 상태를 종합한 보고서를 만든다.
pub fn status_report(state_dir: &Path) -> Result<LinkStatusReport, Error> {
    let identity = DeviceIdentity::load_or_create(state_dir)?;
    let cfg = LinkConfig::load(state_dir)?;
    let devices = load_devices(state_dir)?;
    let hosts = all_host_statuses(state_dir)?;
    Ok(LinkStatusReport {
        node_id: identity.node_id().to_string(),
        relay_mode: cfg.relay.as_str().to_owned(),
        serve_running: is_serve_running(state_dir),
        allowed_devices_count: devices.len(),
        hosts,
        server_streams: if is_serve_running(state_dir) {
            fs::read(state_dir.join("run/link-streams.status.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default()
        } else {
            Vec::new()
        },
    })
}

#[cfg(unix)]
fn is_tunnel_alive(status: &HostTunnelStatus) -> bool {
    status.pid.is_some_and(|pid| {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        let Some(p) = rustix::process::Pid::from_raw(raw) else {
            return false;
        };
        rustix::process::test_kill_process(p).is_ok()
    })
}

/// Windows: PID 조회는 unsafe FFI라 쓰지 않고, 살아 있는 터널이 400ms마다 다시 쓰는 상태 파일의 신선도로 판단한다.
#[cfg(windows)]
fn is_tunnel_alive(status: &HostTunnelStatus) -> bool {
    // ponytail: 갱신 주기의 5배. 상태 파일 쓰기가 막히면 살아 있어도 끊김으로 보인다.
    const STALE_MS: u64 = 2_000;
    status.pid.is_some() && now_unix_ms().saturating_sub(status.updated_at_ms) <= STALE_MS
}

fn persist_status(status_path: &Path, status: &HostTunnelStatus) -> bool {
    serde_json::to_vec_pretty(status)
        .is_ok_and(|bytes| write_status_0600(status_path, &bytes).is_ok())
}

#[cfg(unix)]
fn is_pid_dead_after_host_lock(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return true;
    };
    let Some(p) = rustix::process::Pid::from_raw(raw) else {
        return true;
    };
    matches!(
        rustix::process::test_kill_process(p),
        Err(rustix::io::Errno::SRCH)
    )
}

#[cfg(windows)]
fn is_pid_dead_after_host_lock(_pid: u32) -> bool {
    // Caller holds the exclusive `<host_id>.lock`; no other tunnel for `host_id` can be alive.
    true
}

fn sweep_stale_status_tmps(hosts_dir: &Path, host_id: &str) {
    let Ok(entries) = fs::read_dir(hosts_dir) else {
        return;
    };
    let prefix = format!("{host_id}.status.json.tmp.");
    let dot_prefix = format!(".{prefix}");
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name
            .strip_prefix(&prefix)
            .or_else(|| name.strip_prefix(&dot_prefix))
        else {
            continue;
        };
        let Some(pid) = rest.split('.').next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid != self_pid && is_pid_dead_after_host_lock(pid) {
            fs::remove_file(entry.path()).ok();
        }
    }
}

/// 실행 중인 `krill-link connect` 터널 인스턴스 핸들.
#[derive(Debug)]
pub struct TunnelHandle {
    socket_path: PathBuf,
    status_rx: watch::Receiver<HostTunnelStatus>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
    streams: StreamMap,
    dial_paused: Arc<std::sync::atomic::AtomicBool>,
    reconnect: Arc<Notify>,
}

impl TunnelHandle {
    /// 로컬 리슨 소켓 경로 (`<state_dir>/run/hosts/<id>.sock`).
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// 현재 터널 상태 스냅샷을 즉시 읽는다.
    pub fn status(&self) -> HostTunnelStatus {
        let mut status = self.status_rx.borrow().clone();
        status.streams = stream_snapshots(&self.streams);
        status
    }

    /// Fault-injection hook: keep every UDS while pausing transport redial.
    #[doc(hidden)]
    pub fn set_transport_offline(&self, offline: bool) {
        self.dial_paused
            .store(offline, std::sync::atomic::Ordering::Release);
        if offline {
            self.reconnect.notify_one();
        }
    }

    /// 터널을 정상 종료하고 소켓·상태 파일을 정리한다.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            tx.send(()).ok();
        }
        if let Some(jh) = self.join_handle.take() {
            jh.await.ok();
        }
    }
}

/// 백그라운드 태스크로 `krill-link connect <host_id>` 터널을 기동한다.
///
/// 로컬 소켓(`<state_dir>/run/hosts/<id>.sock`)은 즉시 바인드되어 열려 있으며,
/// QUIC 연결이 끊기더라도 로컬 소켓은 닫히지 않고 지수 백오프로 재연결한다.
pub async fn start_tunnel(opts: ConnectOptions) -> Result<TunnelHandle, Error> {
    raise_nofile_limit();
    let state_dir = opts.state_dir.clone();
    let host = find_host(&state_dir, &opts.host_id)?;
    let socket_path = host_socket_path(&state_dir, &host.id)?;
    let status_path = host_status_path(&state_dir, &host.id)?;
    let instance_lock =
        acquire_instance_lock(&socket_path.with_extension("lock")).map_err(Error::Io)?;
    if let Some(dir) = status_path.parent() {
        sweep_stale_status_tmps(dir, &host.id);
    }
    let mut cfg = LinkConfig::load(&state_dir)?;
    cfg.validate()?;
    let remote_addr = host.to_endpoint_addr(cfg.relay != RelaySetting::Off)?;
    if remote_addr.relay_urls().next().is_none() && cfg.relay == RelaySetting::N0 {
        cfg.relay = RelaySetting::Off;
    }
    if let Some(parent) = socket_path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(Error::Io)?;
    }
    fs::remove_file(&socket_path).ok();
    let listener = Listener::bind(&socket_path).map_err(Error::Io)?;
    let identity = DeviceIdentity::load_or_create(&state_dir)?;
    let endpoint =
        build_iroh_endpoint(&state_dir, &identity, &cfg, false, Some(&remote_addr)).await?;
    let initial_conn = tokio::time::timeout(
        Duration::from_secs(2),
        endpoint.connect(remote_addr.clone(), ALPN_LINK),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let initial_status = HostTunnelStatus {
        host_id: host.id,
        host_name: host.name,
        node_id: host.node_id,
        socket_path: socket_path.clone(),
        state: if initial_conn.is_some() {
            TunnelState::Connected
        } else {
            TunnelState::Connecting
        },
        route: RouteKind::None,
        remote_addr: None,
        rtt_ms: None,
        reconnect_attempt: 0,
        updated_at_ms: now_unix_ms(),
        pid: Some(std::process::id()),
        build: krill_proto::build_id().to_owned(),
        last_error: None,
        last_error_kind: None,
        streams: Vec::new(),
    };
    let (status_tx, status_rx) = watch::channel(initial_status);
    let (connection_tx, connection_rx) = watch::channel(ConnectionState {
        epoch: 0,
        connection: initial_conn,
    });
    let streams: StreamMap = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let dial_paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rejected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reconnect = Arc::new(Notify::new());
    let supervisor = {
        let endpoint = endpoint.clone();
        let paused = Arc::clone(&dial_paused);
        let reconnect = Arc::clone(&reconnect);
        let rejected = Arc::clone(&rejected);
        let streams = Arc::clone(&streams);
        let dial_status = status_tx.clone();
        tokio::spawn(async move {
            let mut failures = 0;
            let mut epoch = 0u64;
            loop {
                let current = connection_tx.borrow().connection.clone();
                if let Some(conn) = current {
                    tokio::select! { _=conn.closed()=>{}, ()=reconnect.notified()=>{ conn.close(0u32.into(),b"transport test outage"); } }
                    let reason = conn.close_reason();
                    let kind = reason
                        .as_ref()
                        .map_or(TunnelErrorKind::Network, |error| classify_error(error));
                    connection_tx.send_modify(|state| state.connection = None);
                    if record_failure(
                        &dial_status,
                        &streams,
                        &rejected,
                        0,
                        reason.map_or_else(
                            || "connection closed".to_owned(),
                            |error| error.to_string(),
                        ),
                        kind,
                    ) {
                        endpoint.close().await;
                        break;
                    }
                    failures = u32::from(kind == TunnelErrorKind::RateLimited);
                    // The first redial after a network loss has no backoff.
                }

                if paused.load(std::sync::atomic::Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                if failures > 0 {
                    tokio::time::sleep(reconnect_backoff_delay(failures - 1)).await;
                }
                match tokio::time::timeout(
                    Duration::from_secs(3),
                    endpoint.connect(remote_addr.clone(), ALPN_LINK),
                )
                .await
                {
                    Ok(Ok(conn)) => {
                        rejected.store(false, std::sync::atomic::Ordering::Release);
                        dial_status.send_modify(|status| {
                            status.reconnect_attempt = 0;
                            status.last_error = None;
                            status.last_error_kind = None;
                        });
                        let Some(next_epoch) = epoch.checked_add(1) else {
                            close_streams(&streams, "connection epoch exhausted");
                            return;
                        };
                        epoch = next_epoch;
                        connection_tx.send_replace(ConnectionState {
                            epoch,
                            connection: Some(conn),
                        });
                        failures = 0;
                    }
                    Ok(Err(error)) => {
                        failures = failures.saturating_add(1);
                        let kind = classify_error(&error);
                        if record_failure(
                            &dial_status,
                            &streams,
                            &rejected,
                            failures,
                            error.to_string(),
                            kind,
                        ) {
                            endpoint.close().await;
                            break;
                        }
                    }
                    Err(_) => {
                        failures = failures.saturating_add(1);
                        record_failure(
                            &dial_status,
                            &streams,
                            &rejected,
                            failures,
                            "connect attempt timed out".to_owned(),
                            TunnelErrorKind::Network,
                        );
                    }
                }
            }
        })
    };
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let stream_map = Arc::clone(&streams);
    let cleanup_socket = socket_path.clone();
    let join_handle = tokio::spawn(async move {
        let _instance_lock = instance_lock;
        let mut tasks = tokio::task::JoinSet::new();
        let mut tick = tokio::time::interval(Duration::from_millis(400));
        let mut saved_status = None;
        loop {
            tokio::select! {
                _=&mut shutdown_rx=>break,
                _=tick.tick()=>{
                    let conn=connection_rx.borrow().connection.clone();
                    publish_status(&status_tx,&stream_map,conn.as_ref(),&status_path,&mut saved_status);
                }
                _=tasks.join_next(),if !tasks.is_empty()=>{},
                accepted=listener.accept()=>{
                    // EMFILE and similar failures drop only that client. The listener stays usable,
                    // and leaving the loop would close every live stream.
                    let (unix,_)=match accepted { Ok(accepted)=>accepted, Err(error)=>{ tracing::debug!(kind = ?error.kind(), os_code = ?error.raw_os_error(), "local tunnel accept failed"); tokio::time::sleep(Duration::from_millis(50)).await; continue; } };
                    if rejected.load(std::sync::atomic::Ordering::Acquire) { continue; }
                    let Ok(id)=crate::resume::StreamId::random() else { continue };
                    let grace=Duration::from_millis(cfg.resume_grace_ms);
                    let Ok((logical,actor))=crate::resume::Logical::spawn(unix,id,grace,cfg.replay_buffer_bytes) else { continue };
                    let inserted = if let Ok(mut map) = stream_map.lock() {
                        if rejected.load(std::sync::atomic::Ordering::Acquire) {
                            false
                        } else {
                            map.insert(id, Arc::clone(&logical));
                            true
                        }
                    } else {
                        false
                    };
                    if !inserted {
                        logical.close("device authorization revoked");
                        continue;
                    }
                    let driver_logical=Arc::clone(&logical); let conn_rx=connection_rx.clone();
                    let driver=tokio::spawn(async move { drive_client_stream(driver_logical,conn_rx,grace).await; });
                    let map=Arc::clone(&stream_map);
                    tasks.spawn(async move {
                        actor.await.ok(); driver.await.ok();
                        if let Ok(mut map)=map.lock() { map.remove(&id); }
                    });
                }
            }
        }
        if let Some(conn) = connection_rx.borrow().connection.as_ref() {
            conn.close(0u32.into(), b"tunnel shutdown");
        }
        supervisor.abort();
        supervisor.await.ok();
        if let Ok(map) = stream_map.lock() {
            for logical in map.values() {
                logical.close("tunnel shutdown");
            }
        }
        while tasks.join_next().await.is_some() {}
        let mut final_status = status_tx.borrow().clone();
        final_status.state = TunnelState::Disconnected;
        final_status.route = RouteKind::None;
        final_status.remote_addr = None;
        final_status.rtt_ms = None;
        final_status.pid = None;
        final_status.streams = stream_snapshots(&stream_map);
        persist_status(&status_path, &final_status);
        status_tx.send_replace(final_status);
        fs::remove_file(&cleanup_socket).ok();
        endpoint.close().await;
    });
    Ok(TunnelHandle {
        socket_path,
        status_rx,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
        streams,
        dial_paused,
        reconnect,
    })
}

#[derive(Debug, Clone)]
struct ConnectionState {
    epoch: u64,
    connection: Option<Connection>,
}

type StreamMap = Arc<
    std::sync::Mutex<
        std::collections::BTreeMap<crate::resume::StreamId, Arc<crate::resume::Logical>>,
    >,
>;
fn publish_status(
    status_tx: &watch::Sender<HostTunnelStatus>,
    streams: &StreamMap,
    connection: Option<&Connection>,
    path: &Path,
    saved: &mut Option<HostTunnelStatus>,
) {
    status_tx.send_modify(|status| {
        status.streams = stream_snapshots(streams);
        status.updated_at_ms = now_unix_ms();
        if let Some(conn) = connection.filter(|c| c.close_reason().is_none()) {
            let (route, remote, rtt) = inspect_connection_route(conn);
            status.state = TunnelState::Connected;
            status.route = route;
            status.remote_addr = remote;
            status.rtt_ms = rtt;
        } else {
            status.state = if status.last_error_kind == Some(TunnelErrorKind::Unauthorized) {
                TunnelState::Disconnected
            } else {
                TunnelState::Connecting
            };
            status.route = RouteKind::None;
            status.remote_addr = None;
            status.rtt_ms = None;
        }
    });
    let snapshot = status_tx.borrow().clone();
    if status_changed_or_due(saved.as_ref(), &snapshot) && persist_status(path, &snapshot) {
        *saved = Some(snapshot);
    }
}

const WINDOWS_LIVENESS_HEARTBEAT_MS: u64 = 1_000;
const TELEMETRY_PERSIST_INTERVAL_MS: u64 = 15_000;
const RTT_DELTA_MS: f64 = 1.0;

fn same_structural_stream(
    a: &crate::resume::StreamStatus,
    b: &crate::resume::StreamStatus,
) -> bool {
    a.id == b.id
        && a.state == b.state
        && a.last_disconnect_at_ms == b.last_disconnect_at_ms
        && a.disconnect_count == b.disconnect_count
        && a.last_resume_ms == b.last_resume_ms
        && a.close_reason == b.close_reason
}

fn same_structural_status(a: &HostTunnelStatus, b: &HostTunnelStatus) -> bool {
    a.host_id == b.host_id
        && a.host_name == b.host_name
        && a.node_id == b.node_id
        && a.socket_path == b.socket_path
        && a.state == b.state
        && a.route == b.route
        && a.remote_addr == b.remote_addr
        && a.reconnect_attempt == b.reconnect_attempt
        && a.pid == b.pid
        && a.build == b.build
        && a.last_error == b.last_error
        && a.last_error_kind == b.last_error_kind
        && a.streams.len() == b.streams.len()
        && a.streams
            .iter()
            .zip(&b.streams)
            .all(|(lhs, rhs)| same_structural_stream(lhs, rhs))
}

fn rtt_changed_meaningfully(previous: Option<f64>, next: Option<f64>) -> bool {
    match (previous, next) {
        (None, None) => false,
        (Some(a), Some(b)) => (a - b).abs() >= RTT_DELTA_MS,
        _ => true,
    }
}

fn stream_counters_changed(
    previous: &[crate::resume::StreamStatus],
    next: &[crate::resume::StreamStatus],
) -> bool {
    previous.iter().zip(next).any(|(a, b)| {
        a.buffered_bytes != b.buffered_bytes || a.retransmitted_bytes != b.retransmitted_bytes
    })
}

fn status_changed_or_due(previous: Option<&HostTunnelStatus>, next: &HostTunnelStatus) -> bool {
    status_changed_or_due_for(previous, next, cfg!(windows))
}

fn status_changed_or_due_for(
    previous: Option<&HostTunnelStatus>,
    next: &HostTunnelStatus,
    require_liveness_heartbeat: bool,
) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    if !same_structural_status(previous, next) {
        return true;
    }
    let elapsed_ms = next.updated_at_ms.saturating_sub(previous.updated_at_ms);
    // Only Windows uses `updated_at_ms` for liveness (`STALE_MS = 2_000`); Unix checks PID liveness.
    if require_liveness_heartbeat && elapsed_ms >= WINDOWS_LIVENESS_HEARTBEAT_MS {
        return true;
    }
    elapsed_ms >= TELEMETRY_PERSIST_INTERVAL_MS
        && (rtt_changed_meaningfully(previous.rtt_ms, next.rtt_ms)
            || stream_counters_changed(&previous.streams, &next.streams))
}

fn classify_error(error: &(dyn std::error::Error + 'static)) -> TunnelErrorKind {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(connection) = error.downcast_ref::<iroh::endpoint::ConnectionError>() {
            return match connection {
                iroh::endpoint::ConnectionError::ApplicationClosed(close)
                    if close.error_code == iroh::endpoint::VarInt::from_u32(403) =>
                {
                    TunnelErrorKind::Unauthorized
                }
                iroh::endpoint::ConnectionError::ApplicationClosed(close)
                    if close.error_code == iroh::endpoint::VarInt::from_u32(429) =>
                {
                    TunnelErrorKind::RateLimited
                }
                iroh::endpoint::ConnectionError::ApplicationClosed(_) => TunnelErrorKind::Other,
                _ => TunnelErrorKind::Network,
            };
        }
        current = error.source();
    }
    TunnelErrorKind::Other
}

fn record_failure(
    status: &watch::Sender<HostTunnelStatus>,
    streams: &StreamMap,
    rejected: &std::sync::atomic::AtomicBool,
    attempt: u32,
    message: String,
    kind: TunnelErrorKind,
) -> bool {
    let unauthorized = kind == TunnelErrorKind::Unauthorized;
    status.send_modify(|status| {
        status.reconnect_attempt = attempt;
        status.last_error = Some(message);
        status.last_error_kind = Some(kind);
        status.updated_at_ms = now_unix_ms();
        if unauthorized {
            status.state = TunnelState::Disconnected;
            status.route = RouteKind::None;
            status.remote_addr = None;
            status.rtt_ms = None;
        }
    });
    if unauthorized {
        if let Ok(map) = streams.lock() {
            rejected.store(true, std::sync::atomic::Ordering::Release);
            for logical in map.values() {
                logical.close("device authorization revoked");
            }
        } else {
            rejected.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    unauthorized
}
fn close_streams(streams: &StreamMap, reason: &str) {
    if let Ok(map) = streams.lock() {
        for logical in map.values() {
            logical.close(reason);
        }
    }
}
fn stream_snapshots(streams: &StreamMap) -> Vec<crate::resume::StreamStatus> {
    streams
        .lock()
        .map(|map| map.values().map(|l| l.snapshot()).collect())
        .unwrap_or_default()
}

async fn drive_client_stream(
    logical: Arc<crate::resume::Logical>,
    mut connections: watch::Receiver<ConnectionState>,
    grace: Duration,
) {
    let mut previous = None;
    let mut generation = 0u64;
    loop {
        if logical.is_closed() || connections.has_changed().is_err() {
            if !logical.is_closed() {
                logical.close("tunnel closed");
            }
            return;
        }
        let current = connections.borrow().clone();
        if let Some(conn) = current.connection
            && conn.close_reason().is_none()
            && previous != Some(current.epoch)
        {
            previous = Some(current.epoch);
            let attempt = tokio::select! {
                result=async {
                let (mut send, mut recv) = conn
                    .open_bi()
                    .await
                    .map_err(|e| Error::Transport(e.to_string()))?;
                // `write_hello`가 성공한 뒤에만 세대를 확정한다. `open_bi` 직후나 `write_hello` 도중에
                // 끊긴 시도가 세대 1을 소모하면 다음 연결이 서버가 모르는 스트림의 Resume을 보내 거절당한다.
                let next_generation = generation.saturating_add(1);
                let hello = logical
                    .hello(next_generation, next_generation > 1, grace)
                    .map_err(|_| Error::Protocol("invalid local state"))?;
                crate::resume::wire::write_hello(&mut send, hello).await?;
                generation = next_generation;
                let mut code = [0];
                recv.read_exact(&mut code)
                    .await
                    .map_err(|e| Error::Transport(e.to_string()))?;
                if code[0] != 0 {
                    return Err(Error::Protocol("remote stream unavailable"));
                }
                let reply = crate::resume::wire::read_hello(&mut recv).await?;
                if reply.id != logical.id || reply.generation != generation {
                    return Err(Error::Protocol("invalid ready identity"));
                }
                let (ready, rx) = oneshot::channel();
                logical
                    .attach(crate::resume::Attachment {
                        conn: conn.clone(),
                        send,
                        recv,
                        hello: reply,
                        reply: false,
                        ready,
                    })
                    .await?;
                rx.await
                    .map_err(|_| Error::Protocol("local stream closed"))?
                    .map_err(Error::Protocol)
            }=>result,
                _=conn.closed()=>Err(Error::Transport("connection closed during attachment".to_owned())),
                ()=logical.closed()=>return,
            };
            if matches!(attempt, Err(Error::Protocol(_))) {
                logical.close("remote stream unavailable");
                return;
            }
            // An ambiguous Open is never repeated: the next connection uses Resume.
            if attempt.is_err() && conn.close_reason().is_none() {
                previous = None;
            }
        }
        let retry_same_conn = previous.is_none()
            && connections
                .borrow()
                .connection
                .as_ref()
                .is_some_and(|c| c.close_reason().is_none());
        tokio::select! {
            () = logical.closed() => return,
            result = connections.changed() => if result.is_err() {
                logical.close("tunnel closed");
                return;
            },
            () = tokio::time::sleep(Duration::from_millis(20)), if retry_same_conn => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::BACKOFF_MAX;
    use super::*;

    #[test]
    fn status_heartbeat_skips_timestamp_and_jitter_churn_on_unix_while_preserving_windows_liveness()
    {
        let mut status: HostTunnelStatus = serde_json::from_value(serde_json::json!({
            "host_id":"test", "host_name":"Test", "node_id":"node",
            "socket_path":"/tmp/test.sock", "state":"connected", "route":"direct",
            "remote_addr":"127.0.0.1:4433", "rtt_ms":7.2, "reconnect_attempt":0,
            "updated_at_ms":1000, "pid":1234, "last_error":null
        }))
        .unwrap();
        assert!(status_changed_or_due_for(None, &status, false));
        let previous = status.clone();

        // Timestamp-only tick: skipped on both Unix and Windows before 1s.
        status.updated_at_ms = 1400;
        assert!(!status_changed_or_due_for(Some(&previous), &status, false));
        assert!(!status_changed_or_due_for(Some(&previous), &status, true));

        // Structural change always flushes immediately on both platforms.
        status.last_error = Some("changed".into());
        assert!(status_changed_or_due_for(Some(&previous), &status, false));
        assert!(status_changed_or_due_for(Some(&previous), &status, true));
        status.last_error = None;

        // 1s heartbeat triggers ONLY on Windows, never on Unix when idle/unchanged.
        status.updated_at_ms = 2000;
        assert!(!status_changed_or_due_for(Some(&previous), &status, false));
        assert!(status_changed_or_due_for(Some(&previous), &status, true));

        // Sub-millisecond RTT jitter never triggers disk writes on Unix even after telemetry interval.
        status.rtt_ms = Some(7.65);
        status.updated_at_ms = 1000 + TELEMETRY_PERSIST_INTERVAL_MS + 1000;
        assert!(!status_changed_or_due_for(Some(&previous), &status, false));

        // Meaningful RTT shift (>= 1ms) throttles until telemetry interval elapses.
        status.rtt_ms = Some(12.5);
        status.updated_at_ms = 1000 + TELEMETRY_PERSIST_INTERVAL_MS - 1;
        assert!(!status_changed_or_due_for(Some(&previous), &status, false));
        status.updated_at_ms = 1000 + TELEMETRY_PERSIST_INTERVAL_MS;
        assert!(status_changed_or_due_for(Some(&previous), &status, false));
    }

    #[test]
    fn rejection_codes_are_machine_readable_and_network_errors_are_separate() {
        for (code, kind) in [
            (403, TunnelErrorKind::Unauthorized),
            (429, TunnelErrorKind::RateLimited),
            (400, TunnelErrorKind::Other),
        ] {
            let error = iroh::endpoint::ConnectionError::ApplicationClosed(
                iroh::endpoint::ApplicationClose {
                    error_code: iroh::endpoint::VarInt::from_u32(code),
                    reason: b"server rejection".to_vec().into(),
                },
            );
            assert_eq!(classify_error(&error), kind);
        }
        assert_eq!(
            classify_error(&iroh::endpoint::ConnectionError::TimedOut),
            TunnelErrorKind::Network
        );
        assert_eq!(
            classify_error(&std::io::Error::other("configuration")),
            TunnelErrorKind::Other
        );
    }

    #[test]
    fn old_status_json_defaults_new_fields_and_error_values_are_stable() {
        let old = serde_json::json!({"host_id":"home","host_name":"Home","node_id":"node","socket_path":"/tmp/home.sock","state":"disconnected","route":"none","remote_addr":null,"rtt_ms":null,"reconnect_attempt":0,"updated_at_ms":0,"pid":null,"last_error":null});
        let parsed: HostTunnelStatus = serde_json::from_value(old).unwrap();
        assert_eq!(parsed.last_error_kind, None);
        assert!(parsed.streams.is_empty());
        assert!(
            parsed.build.is_empty(),
            "old status JSON without build field must default to empty string"
        );
        assert!(
            crate::service::is_stale_build(&parsed.build),
            "empty build must be treated as stale for upgrade replacement"
        );
        assert!(!crate::service::is_stale_build(krill_proto::build_id()));
        assert!(crate::service::is_stale_build("0.0.1"));
        for (kind, text) in [
            (TunnelErrorKind::Unauthorized, "unauthorized"),
            (TunnelErrorKind::RateLimited, "rate_limited"),
            (TunnelErrorKind::Network, "network"),
            (TunnelErrorKind::Other, "other"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), text);
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(reconnect_backoff_delay(0), Duration::from_millis(50));
        assert_eq!(reconnect_backoff_delay(1), Duration::from_millis(100));
        assert_eq!(reconnect_backoff_delay(2), Duration::from_millis(200));
        assert_eq!(reconnect_backoff_delay(10), BACKOFF_MAX);
        assert_eq!(reconnect_backoff_delay(100), BACKOFF_MAX);
    }

    #[test]
    fn host_socket_path_rejects_traversal_and_long_paths() {
        let base = Path::new("/tmp/mk-state");
        assert_eq!(
            host_socket_path(base, "home-mac").unwrap(),
            PathBuf::from("/tmp/mk-state/run/hosts/home-mac.sock")
        );
        assert!(host_socket_path(base, "../evil").is_err());
        assert!(host_socket_path(base, "").is_err());
        assert!(host_socket_path(base, "-flag").is_err());

        let long_base = PathBuf::from(format!("/tmp/{}", "a".repeat(100)));
        assert!(matches!(
            host_socket_path(&long_base, "home-mac"),
            Err(Error::PathTooLong(_))
        ));
    }

    #[test]
    fn sweep_stale_status_tmps_removes_dead_pid_temps_only() {
        let dir = std::env::temp_dir().join(format!("kl-status-sweep-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let dead_plain = dir.join("home-mac.status.json.tmp.999999999.42");
        let dead_dot = dir.join(".home-mac.status.json.tmp.999999999.7");
        let self_tmp = dir.join(format!("home-mac.status.json.tmp.{}.1", std::process::id()));
        let other_host_tmp = dir.join("other-mac.status.json.tmp.999999999.1");
        let live_status = dir.join("home-mac.status.json");
        for path in [
            &dead_plain,
            &dead_dot,
            &self_tmp,
            &other_host_tmp,
            &live_status,
        ] {
            fs::write(path, b"{}").unwrap();
        }

        sweep_stale_status_tmps(&dir, "home-mac");

        assert!(!dead_plain.exists());
        assert!(!dead_dot.exists());
        assert!(self_tmp.exists());
        assert!(other_host_tmp.exists());
        assert!(live_status.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn drive_client_stream_closes_immediately_when_supervisor_drops_sender() {
        use tokio::io::AsyncReadExt as _;

        let (local, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let (tx, rx) = watch::channel(ConnectionState {
            epoch: 0,
            connection: None,
        });
        let grace = Duration::from_secs(60);
        let id = crate::resume::StreamId::random().unwrap();
        let (logical, actor) = crate::resume::Logical::spawn(local, id, grace, 64 * 1024).unwrap();
        let driver = tokio::spawn(drive_client_stream(logical, rx, grace));

        drop(tx);

        let mut buf = [0u8; 16];
        let res = tokio::time::timeout(Duration::from_secs(2), peer.read(&mut buf))
            .await
            .expect("client stream must not hang for 60s grace after supervisor exit");
        assert!(matches!(res, Ok(0) | Err(_)));
        driver.await.unwrap();
        actor.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unauthorized_403_closes_waiting_and_late_client_streams_before_grace() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let dir = PathBuf::from(format!("/tmp/klu-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let server_ep = iroh::Endpoint::builder(iroh::endpoint::presets::N0)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .alpns(vec![ALPN_LINK.to_vec()])
            .bind_addr(std::net::SocketAddrV4::new(
                std::net::Ipv4Addr::LOCALHOST,
                0,
            ))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let server_addr = server_ep.addr();
        let connected = Arc::new(tokio::sync::Notify::new());
        let reject_now = Arc::new(tokio::sync::Notify::new());
        let server_connected = Arc::clone(&connected);
        let server_reject = Arc::clone(&reject_now);
        let server_task = tokio::spawn(async move {
            if let Some(incoming) = server_ep.accept().await
                && let Ok(conn) = incoming.await
            {
                server_connected.notify_one();
                server_reject.notified().await;
                conn.close(403u32.into(), b"unauthorized");
                // Drain until endpoint closes cleanly.
                conn.closed().await;
            }
            server_ep.close().await;
        });

        LinkConfig {
            relay: crate::config::RelaySetting::Off,
            lan_discovery: false,
            resume_grace_ms: 60_000,
            ..LinkConfig::default()
        }
        .save(&dir)
        .unwrap();
        crate::store::upsert_host(
            &dir,
            crate::store::RemoteHost::from_endpoint_addr("srv".to_owned(), "srv", &server_addr, 1),
        )
        .unwrap();

        let handle = start_tunnel(ConnectOptions::new(dir.clone(), "srv".to_owned()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), connected.notified())
            .await
            .expect("tunnel should dial server");

        let mut client = tokio::net::UnixStream::connect(handle.socket_path())
            .await
            .unwrap();
        client.write_all(b"ping").await.unwrap();
        // Give accept+driver a moment to register and stall before triggering 403.
        tokio::time::sleep(Duration::from_millis(40)).await;
        reject_now.notify_one();

        let mut buf = [0u8; 16];
        let read_res = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("waiting client stream must close immediately on 403 Unauthorized");
        assert!(matches!(read_res, Ok(0) | Err(_)));

        // Wait until status reflects Unauthorized, then verify late connections also reject fast.
        let mut status_rx = handle.status_rx.clone();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while status_rx.borrow().last_error_kind != Some(TunnelErrorKind::Unauthorized) {
            assert!(tokio::time::Instant::now() < deadline);
            status_rx.changed().await.unwrap();
        }

        let mut late_client = tokio::net::UnixStream::connect(handle.socket_path())
            .await
            .unwrap();
        let late_res = tokio::time::timeout(Duration::from_secs(2), late_client.read(&mut buf))
            .await
            .expect("late client stream must close immediately after 403 rejection");
        assert!(matches!(late_res, Ok(0) | Err(_)));

        handle.shutdown().await;
        server_task.await.unwrap();
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn aborted_open_bi_does_not_burn_stream_generation_before_reconnect() {
        use iroh::Endpoint;
        use iroh::address_lookup::AddrFilter;

        let dir =
            std::env::temp_dir().join(format!("kl-c8-{}-{}", std::process::id(), now_unix_ms()));
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("local.sock");
        let listener = Listener::bind(&sock_path).unwrap();
        let client_accept = tokio::spawn({
            let sock_path = sock_path.clone();
            async move { crate::local::Stream::connect(&sock_path).await.unwrap() }
        });
        let (local_stream, _) = listener.accept().await.unwrap();
        let _local_peer = client_accept.await.unwrap();

        let server_ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .addr_filter(AddrFilter::unfiltered())
            .alpns(vec![ALPN_LINK.to_vec()])
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let client_ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .addr_filter(AddrFilter::unfiltered())
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();

        let (conn1, accepted1) = tokio::join!(
            async {
                client_ep
                    .connect(server_ep.addr(), ALPN_LINK)
                    .await
                    .unwrap()
            },
            async { server_ep.accept().await.unwrap().await.unwrap() },
        );
        // Exhaust initial bidi stream credits so the driver's conn1.open_bi() suspends cleanly
        // until conn1 closes rather than immediately succeeding before close arrives.
        let mut held = Vec::new();
        while let Ok(Ok(pair)) =
            tokio::time::timeout(Duration::from_millis(20), conn1.open_bi()).await
        {
            held.push(pair);
        }

        let id = crate::resume::StreamId([7u8; 16]);
        let grace = Duration::from_secs(5);
        let (logical, actor) =
            crate::resume::Logical::spawn(local_stream, id, grace, 64 * 1024).unwrap();
        let (conn_tx, conn_rx) = watch::channel(ConnectionState {
            epoch: 1,
            connection: Some(conn1.clone()),
        });
        let driver = tokio::spawn(drive_client_stream(Arc::clone(&logical), conn_rx, grace));

        tokio::time::sleep(Duration::from_millis(30)).await;
        conn1.close(0u32.into(), b"close before open_bi");
        accepted1.closed().await;
        drop(held);

        let (conn2, accepted2) = tokio::join!(
            async {
                client_ep
                    .connect(server_ep.addr(), ALPN_LINK)
                    .await
                    .unwrap()
            },
            async { server_ep.accept().await.unwrap().await.unwrap() },
        );
        conn_tx
            .send(ConnectionState {
                epoch: 2,
                connection: Some(conn2),
            })
            .unwrap();

        let (mut srv_send, mut srv_recv) =
            tokio::time::timeout(Duration::from_secs(3), accepted2.accept_bi())
                .await
                .expect("driver should open fresh bi-stream on reconnect")
                .unwrap();
        let hello = crate::resume::wire::read_hello(&mut srv_recv)
            .await
            .unwrap();
        assert_eq!(hello.id, id);
        assert_eq!(hello.generation, 1);
        assert!(!hello.resume);

        srv_send.write_all(&[0]).await.unwrap();
        crate::resume::wire::write_hello(
            &mut srv_send,
            crate::resume::wire::Hello {
                id: hello.id,
                generation: hello.generation,
                received: 0,
                received_fin: false,
                resume: false,
                grace_ms: 0,
                sent: 0,
            },
        )
        .await
        .unwrap();

        logical.close("test done");
        driver.await.unwrap();
        actor.await.unwrap();
        server_ep.close().await;
        client_ep.close().await;
        fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn aborted_write_hello_does_not_burn_stream_generation_before_reconnect() {
        use iroh::Endpoint;
        use iroh::address_lookup::AddrFilter;
        use iroh::endpoint::{QuicTransportConfig, VarInt};

        let dir = std::env::temp_dir().join(format!(
            "kl-write-hello-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("local.sock");
        let listener = Listener::bind(&sock_path).unwrap();
        let client_accept = tokio::spawn({
            let sock_path = sock_path.clone();
            async move { crate::local::Stream::connect(&sock_path).await.unwrap() }
        });
        let (local_stream, _) = listener.accept().await.unwrap();
        let _local_peer = client_accept.await.unwrap();

        // Cap per-stream receive window to 16 bytes (< HELLO_LEN = 54) so open_bi() succeeds
        // and write_hello() enters and stalls mid-preamble until aborted.
        let capped_cfg = QuicTransportConfig::builder()
            .max_concurrent_bidi_streams(VarInt::from_u32(4))
            .stream_receive_window(VarInt::from_u32(16))
            .build();
        let server_ep1 = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .addr_filter(AddrFilter::unfiltered())
            .transport_config(capped_cfg)
            .alpns(vec![ALPN_LINK.to_vec()])
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let server_ep2 = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .addr_filter(AddrFilter::unfiltered())
            .alpns(vec![ALPN_LINK.to_vec()])
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let client_ep = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_address_lookup()
            .addr_filter(AddrFilter::unfiltered())
            .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();

        let (conn1, accepted1) = tokio::join!(
            async {
                client_ep
                    .connect(server_ep1.addr(), ALPN_LINK)
                    .await
                    .unwrap()
            },
            async { server_ep1.accept().await.unwrap().await.unwrap() },
        );

        let id = crate::resume::StreamId([9u8; 16]);
        let grace = Duration::from_secs(5);
        let (logical, actor) =
            crate::resume::Logical::spawn(local_stream, id, grace, 64 * 1024).unwrap();
        let (conn_tx, conn_rx) = watch::channel(ConnectionState {
            epoch: 1,
            connection: Some(conn1.clone()),
        });
        let driver = tokio::spawn(drive_client_stream(Arc::clone(&logical), conn_rx, grace));

        let (_srv_send1, mut srv_recv1) =
            tokio::time::timeout(Duration::from_secs(3), accepted1.accept_bi())
                .await
                .expect("open_bi must succeed before write_hello stalls")
                .unwrap();
        let mut magic = [0u8; 4];
        srv_recv1.read_exact(&mut magic).await.unwrap();
        assert_eq!(magic, crate::resume::wire::MAGIC);
        srv_recv1.stop(0u32.into()).ok();
        accepted1.close(0u32.into(), b"abort mid-write_hello");
        conn1.closed().await;

        let (conn2, accepted2) = tokio::join!(
            async {
                client_ep
                    .connect(server_ep2.addr(), ALPN_LINK)
                    .await
                    .unwrap()
            },
            async { server_ep2.accept().await.unwrap().await.unwrap() },
        );
        conn_tx
            .send(ConnectionState {
                epoch: 2,
                connection: Some(conn2),
            })
            .unwrap();

        let (mut srv_send2, mut srv_recv2) =
            tokio::time::timeout(Duration::from_secs(3), accepted2.accept_bi())
                .await
                .expect("driver should open fresh bi-stream on reconnect")
                .unwrap();
        let hello = crate::resume::wire::read_hello(&mut srv_recv2)
            .await
            .unwrap();
        assert_eq!(hello.id, id);
        assert_eq!(hello.generation, 1);
        assert!(!hello.resume);

        srv_send2.write_all(&[0]).await.unwrap();
        crate::resume::wire::write_hello(
            &mut srv_send2,
            crate::resume::wire::Hello {
                id: hello.id,
                generation: hello.generation,
                received: 0,
                received_fin: false,
                resume: false,
                grace_ms: 0,
                sent: 0,
            },
        )
        .await
        .unwrap();

        logical.close("test done");
        driver.await.unwrap();
        actor.await.unwrap();
        server_ep1.close().await;
        server_ep2.close().await;
        client_ep.close().await;
        fs::remove_dir_all(&dir).ok();
    }
}
