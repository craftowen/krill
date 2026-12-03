//! Experimental shared `codex app-server` process manager (`experimentalSharedCodexServers`,
//! Orca parity).
//!
//! Opt-in (`experimental_shared_codex_servers = false` by default). When enabled:
//! - Lazily starts and health-checks at most one shared `codex app-server` child process per
//!   `CODEX_HOME` account directory using [`krill_proto::os::background_command`] and
//!   [`crate::child::spawn`] (process-group / Windows Job Object managed).
//! - Applies bounded exponential restart backoff on repeated launch failures.
//! - Tracks active Codex session references and reaps idle servers after [`DEFAULT_IDLE_REAP`].
//! - Gracefully shuts down all managed servers on daemon exit (and on `Drop`).
//! - If the installed `codex` binary does not support `app-server --listen` or fails startup,
//!   marks that `(binary_path, file_stamp)` epoch unsupported and transparently returns `None`
//!   so callers fall back to normal standalone `codex` CLI launch without breaking sessions.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use krill_proto::SessionId;
use krill_proto::os::ffi::OsStrExt as _;

use crate::child::Process;
use crate::session::lock;

/// Default opt-in setting value (disabled by default, matching Orca).
pub const DEFAULT_EXPERIMENTAL_SHARED_CODEX_SERVERS: bool = false;

/// Environment variable set on child Codex sessions when a shared server endpoint is active.
pub const ENV_CODEX_APP_SERVER_URL: &str = "CODEX_APP_SERVER_URL";
/// Krill-namespaced alias carrying the same shared server endpoint URL.
pub const ENV_KRILL_CODEX_APP_SERVER_URL: &str = "KRILL_CODEX_APP_SERVER_URL";

const DEFAULT_IDLE_REAP: Duration = Duration::from_secs(300);
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(2);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const HEALTHCHECK_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_PROBE_BYTES: u64 = 256 * 1024;
const MAX_CONSECUTIVE_FAILURES_BEFORE_UNSUPPORTED: u32 = 3;

type BinaryEpoch = (PathBuf, Option<(SystemTime, u64)>);

/// Runtime configuration for [`SharedCodexServerManager`].
#[derive(Debug, Clone)]
pub struct SharedCodexServerConfig {
    /// Opt-in gate (default `false`). When `false`, no shared server is ever spawned.
    pub experimental_shared_codex_servers: bool,
    /// Idle duration with zero referencing Codex sessions before reaping a shared server.
    pub idle_reap_after: Duration,
    /// Maximum time to wait for a newly spawned `codex app-server` to listen on loopback.
    pub startup_timeout: Duration,
    /// Initial restart backoff after a failed spawn or crash.
    pub base_restart_backoff: Duration,
    /// Upper bound for exponential restart backoff.
    pub max_restart_backoff: Duration,
    /// Optional explicit binary path override (primarily for tests with mock binaries).
    pub binary_override: Option<PathBuf>,
}

impl Default for SharedCodexServerConfig {
    fn default() -> Self {
        Self {
            experimental_shared_codex_servers: DEFAULT_EXPERIMENTAL_SHARED_CODEX_SERVERS,
            idle_reap_after: DEFAULT_IDLE_REAP,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            base_restart_backoff: DEFAULT_BASE_BACKOFF,
            max_restart_backoff: DEFAULT_MAX_BACKOFF,
            binary_override: None,
        }
    }
}

/// Read-only status snapshot of one managed shared Codex server slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedCodexServerStatus {
    pub codex_home: PathBuf,
    pub endpoint: String,
    pub pid: u32,
    pub healthy: bool,
    pub active_sessions: usize,
}

/// High-level probe result for [`SharedCodexServerManager::probe_status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedCodexProbe {
    pub enabled: bool,
    pub binary_supported: Option<bool>,
    pub servers: Vec<SharedCodexServerStatus>,
}

struct ManagedServer {
    process: Process,
    addr: SocketAddr,
    endpoint: String,
    binary_epoch: BinaryEpoch,
    active_sessions: BTreeSet<SessionId>,
    last_used_at: Instant,
}

impl ManagedServer {
    fn is_alive(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(None))
    }

    fn is_healthy(&mut self) -> bool {
        self.is_alive() && probe_tcp(self.addr, HEALTHCHECK_TIMEOUT)
    }
}

#[derive(Debug, Clone)]
struct FailureState {
    consecutive_failures: u32,
    next_retry_at: Instant,
}

#[derive(Default)]
struct Inner {
    servers: BTreeMap<PathBuf, ManagedServer>,
    session_accounts: BTreeMap<SessionId, PathBuf>,
    failures: BTreeMap<PathBuf, FailureState>,
    /// Cached support outcome per `(binary_path, file_stamp)`.
    /// `Some(true)` = supported, `Some(false)` = unsupported for this binary epoch.
    support_cache: BTreeMap<BinaryEpoch, bool>,
}

/// Manages at most one shared `codex app-server` child process per `CODEX_HOME` account directory.
pub struct SharedCodexServerManager {
    config: Mutex<SharedCodexServerConfig>,
    inner: Mutex<Inner>,
}

impl Default for SharedCodexServerManager {
    fn default() -> Self {
        Self::new(SharedCodexServerConfig::default())
    }
}

impl std::fmt::Debug for SharedCodexServerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let enabled = self.is_enabled();
        let count = lock(&self.inner).servers.len();
        f.debug_struct("SharedCodexServerManager")
            .field("enabled", &enabled)
            .field("servers", &count)
            .finish_non_exhaustive()
    }
}

impl Drop for SharedCodexServerManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Reads `experimental_shared_codex_servers` from `<state_dir>/settings.toml` (default `false`).
#[must_use]
pub fn read_experimental_shared_codex_servers(state_dir: &Path) -> bool {
    let path = state_dir.join("settings.toml");
    let Ok(text) = fs::read_to_string(&path) else {
        return DEFAULT_EXPERIMENTAL_SHARED_CODEX_SERVERS;
    };
    parse_experimental_shared_codex_servers_toml(&text)
}

fn parse_experimental_shared_codex_servers_toml(text: &str) -> bool {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return DEFAULT_EXPERIMENTAL_SHARED_CODEX_SERVERS;
    };
    value
        .get("experimental_shared_codex_servers")
        .and_then(toml::Value::as_bool)
        .unwrap_or(DEFAULT_EXPERIMENTAL_SHARED_CODEX_SERVERS)
}

impl SharedCodexServerManager {
    /// Creates a new manager with the supplied configuration.
    #[must_use]
    pub fn new(config: SharedCodexServerConfig) -> Self {
        Self {
            config: Mutex::new(config),
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Returns whether `experimental_shared_codex_servers` is currently enabled.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        lock(&self.config).experimental_shared_codex_servers
    }

    /// Updates the opt-in gate at runtime. Disabling immediately shuts down running shared servers.
    pub fn set_enabled(&self, enabled: bool) {
        let prev = {
            let mut cfg = lock(&self.config);
            let old = cfg.experimental_shared_codex_servers;
            cfg.experimental_shared_codex_servers = enabled;
            old
        };
        if prev && !enabled {
            self.shutdown();
        }
    }

    /// Refreshes the opt-in gate from `<state_dir>/settings.toml`.
    pub fn sync_enabled_from_state_dir(&self, state_dir: &Path) {
        let enabled = read_experimental_shared_codex_servers(state_dir);
        self.set_enabled(enabled);
    }

    /// Lazily ensures a healthy shared `codex app-server` for `codex_home` and returns the
    /// environment variables to pass to a launched Codex session.
    ///
    /// Returns `None` (transparent fallback to standalone `codex` CLI) when:
    /// - `experimental_shared_codex_servers` is `false`
    /// - no `codex` binary is available
    /// - the installed `codex` binary does not support `app-server --listen`
    /// - restart backoff is currently active or startup/healthcheck fails
    pub fn endpoint_env_for_account(
        &self,
        codex_home: &Path,
        program: Option<&str>,
    ) -> Option<Vec<(String, String)>> {
        let endpoint = self.ensure_endpoint_for_account(codex_home, program, Instant::now())?;
        Some(vec![
            (ENV_CODEX_APP_SERVER_URL.to_owned(), endpoint.clone()),
            (ENV_KRILL_CODEX_APP_SERVER_URL.to_owned(), endpoint),
        ])
    }

    /// Lazily ensures a healthy shared `codex app-server` for `codex_home` and returns its
    /// `ws://127.0.0.1:<port>` endpoint URL, or `None` on transparent fallback.
    pub fn ensure_endpoint_for_account(
        &self,
        codex_home: &Path,
        program: Option<&str>,
        now: Instant,
    ) -> Option<String> {
        let cfg = lock(&self.config).clone();
        if !cfg.experimental_shared_codex_servers {
            return None;
        }
        let account_key = normalize_codex_home(codex_home);
        let exe = Self::resolve_binary(&cfg, program)?;
        let epoch = binary_epoch(&exe);

        // Fast path: check existing managed server and support/backoff state under lock.
        {
            let mut inner = lock(&self.inner);
            if inner.support_cache.get(&epoch) == Some(&false) {
                return None;
            }
            if let Some(server) = inner.servers.get_mut(&account_key) {
                if server.binary_epoch == epoch && server.is_healthy() {
                    server.last_used_at = now;
                    return Some(server.endpoint.clone());
                }
                // Stale binary epoch or dead process: drop and allow restart below.
                inner.servers.remove(&account_key);
            }
            if let Some(fail) = inner.failures.get(&account_key)
                && now < fail.next_retry_at
            {
                return None;
            }
        }

        // Probe binary support outside the lock (only once per `(exe, stamp)` epoch).
        let known_supported = lock(&self.inner).support_cache.get(&epoch).copied();
        let supported = if let Some(flag) = known_supported {
            flag
        } else {
            let flag = probe_binary_supports_app_server(&exe);
            let mut inner = lock(&self.inner);
            if inner.support_cache.len() >= 64 {
                inner.support_cache.pop_first();
            }
            inner.support_cache.insert(epoch.clone(), flag);
            flag
        };
        if !supported {
            tracing::info!(
                binary = %exe.display(),
                "codex app-server unsupported by binary; falling back to standalone codex"
            );
            return None;
        }

        // Spawn outside the mutex so unrelated accounts never block on startup healthcheck.
        match spawn_and_healthcheck(&exe, &account_key, cfg.startup_timeout) {
            Ok((process, addr, endpoint)) => {
                let mut inner = lock(&self.inner);
                // Re-check if another thread raced and already started a healthy server for this home.
                if let Some(existing) = inner.servers.get_mut(&account_key)
                    && existing.binary_epoch == epoch
                    && existing.is_healthy()
                {
                    existing.last_used_at = now;
                    drop(process);
                    return Some(existing.endpoint.clone());
                }
                // Also re-check whether the opt-in gate was turned off while spawning.
                if !self.is_enabled() {
                    drop(process);
                    return None;
                }
                inner.failures.remove(&account_key);
                inner.servers.insert(
                    account_key,
                    ManagedServer {
                        process,
                        addr,
                        endpoint: endpoint.clone(),
                        binary_epoch: epoch,
                        active_sessions: BTreeSet::new(),
                        last_used_at: now,
                    },
                );
                Some(endpoint)
            }
            Err(SpawnFailure::Unsupported) => {
                let mut inner = lock(&self.inner);
                inner.support_cache.insert(epoch, false);
                tracing::warn!(
                    binary = %exe.display(),
                    "codex app-server rejected listen flags; marking binary epoch unsupported"
                );
                None
            }
            Err(SpawnFailure::Transient(reason)) => {
                let mut inner = lock(&self.inner);
                let prev_failures = inner
                    .failures
                    .get(&account_key)
                    .map_or(0, |f| f.consecutive_failures);
                let next_failures = prev_failures.saturating_add(1);
                if next_failures >= MAX_CONSECUTIVE_FAILURES_BEFORE_UNSUPPORTED {
                    inner.support_cache.insert(epoch, false);
                    inner.failures.remove(&account_key);
                    tracing::warn!(
                        codex_home = %account_key.display(),
                        failures = next_failures,
                        reason,
                        "shared codex app-server failed repeatedly; marking epoch unsupported and falling back"
                    );
                } else {
                    let backoff = compute_backoff(
                        cfg.base_restart_backoff,
                        cfg.max_restart_backoff,
                        next_failures,
                    );
                    inner.failures.insert(
                        account_key.clone(),
                        FailureState {
                            consecutive_failures: next_failures,
                            next_retry_at: now + backoff,
                        },
                    );
                    tracing::warn!(
                        codex_home = %account_key.display(),
                        failures = next_failures,
                        backoff_ms = u64::try_from(backoff.as_millis()).unwrap_or(u64::MAX),
                        reason,
                        "shared codex app-server failed to start; backing off and falling back"
                    );
                }
                None
            }
        }
    }

    /// Associates a live Codex session with the shared server for `codex_home` so idle reaping
    /// keeps the server alive while the session runs.
    pub fn register_session(&self, session: SessionId, codex_home: &Path) {
        let account_key = normalize_codex_home(codex_home);
        let mut inner = lock(&self.inner);
        inner.session_accounts.insert(session, account_key.clone());
        if let Some(server) = inner.servers.get_mut(&account_key) {
            server.active_sessions.insert(session);
            server.last_used_at = Instant::now();
        }
    }

    /// Removes a closed/exited Codex session reference so an unused server becomes eligible for
    /// idle reaping.
    pub fn unregister_session(&self, session: SessionId) {
        let mut inner = lock(&self.inner);
        if let Some(account_key) = inner.session_accounts.remove(&session)
            && let Some(server) = inner.servers.get_mut(&account_key)
        {
            server.active_sessions.remove(&session);
            if server.active_sessions.is_empty() {
                server.last_used_at = Instant::now();
            }
        }
    }

    /// Reaps any shared `codex app-server` processes that are dead OR have zero active session
    /// references and have been idle longer than `idle_reap_after`.
    ///
    /// Returns the `CODEX_HOME` paths whose servers were reaped.
    pub fn reap_idle(&self, now: Instant) -> Vec<PathBuf> {
        let idle_after = lock(&self.config).idle_reap_after;
        let mut inner = lock(&self.inner);
        let mut to_remove = Vec::new();
        for (home, server) in &mut inner.servers {
            let dead = !server.is_alive();
            let idle_expired = server.active_sessions.is_empty()
                && now.saturating_duration_since(server.last_used_at) >= idle_after;
            if dead || idle_expired {
                to_remove.push(home.clone());
            }
        }
        for home in &to_remove {
            inner.servers.remove(home);
        }
        to_remove
    }

    /// Probes current status of all managed servers and binary support state.
    pub fn probe_status(&self, program: Option<&str>) -> SharedCodexProbe {
        let cfg = lock(&self.config).clone();
        let binary_supported = Self::resolve_binary(&cfg, program)
            .map(|exe| binary_epoch(&exe))
            .and_then(|epoch| lock(&self.inner).support_cache.get(&epoch).copied());
        let mut inner = lock(&self.inner);
        let mut servers = Vec::with_capacity(inner.servers.len());
        for (home, server) in &mut inner.servers {
            let healthy = server.is_healthy();
            servers.push(SharedCodexServerStatus {
                codex_home: home.clone(),
                endpoint: server.endpoint.clone(),
                pid: server.process.id(),
                healthy,
                active_sessions: server.active_sessions.len(),
            });
        }
        SharedCodexProbe {
            enabled: cfg.experimental_shared_codex_servers,
            binary_supported,
            servers,
        }
    }

    /// Gracefully terminates all running shared `codex app-server` child processes.
    pub fn shutdown(&self) {
        let mut inner = lock(&self.inner);
        let drained: Vec<_> = std::mem::take(&mut inner.servers).into_values().collect();
        inner.session_accounts.clear();
        drop(inner);
        for mut server in drained {
            graceful_stop(&mut server.process);
        }
    }

    fn resolve_binary(cfg: &SharedCodexServerConfig, program: Option<&str>) -> Option<PathBuf> {
        if let Some(override_path) = &cfg.binary_override {
            return override_path.is_file().then(|| override_path.clone());
        }
        let search = super::codex::search_path(program.map(Path::new));
        let bin = program.unwrap_or("codex");
        krill_proto::agent::which(bin, &search)
    }
}

enum SpawnFailure {
    Unsupported,
    Transient(&'static str),
}

fn compute_backoff(base: Duration, max: Duration, attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(10);
    let factor = 1u32 << shift;
    base.saturating_mul(factor).min(max)
}

fn normalize_codex_home(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn binary_epoch(exe: &Path) -> BinaryEpoch {
    (exe.to_path_buf(), super::codex::stamp(exe))
}

fn allocate_loopback_addr() -> Option<SocketAddr> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    listener.local_addr().ok()
}

fn probe_tcp(addr: SocketAddr, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

/// Checks whether `exe app-server --help` exits 0 and advertises `--listen`.
pub(crate) fn probe_binary_supports_app_server(exe: &Path) -> bool {
    let mut cmd = krill_proto::os::background_command(exe);
    cmd.args(["app-server", "--help"])
        .env("PATH", OsStr::from_bytes(crate::shell::login_path()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(mut child) = crate::child::spawn(crate::child::own_group(&mut cmd)) else {
        return false;
    };
    let Some(stdout) = child.stdout.take() else {
        return false;
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        stdout.take(MAX_PROBE_BYTES).read_to_end(&mut raw).ok();
        tx.send(raw).ok();
    });
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break false,
        }
    };
    drop(child);
    if !ok {
        return false;
    }
    let Ok(raw) = rx.recv_timeout(Duration::from_secs(1)) else {
        return false;
    };
    String::from_utf8_lossy(&raw).contains("--listen")
}

fn spawn_and_healthcheck(
    exe: &Path,
    codex_home: &Path,
    startup_timeout: Duration,
) -> Result<(Process, SocketAddr, String), SpawnFailure> {
    let addr = allocate_loopback_addr().ok_or(SpawnFailure::Transient("loopback bind failed"))?;
    let endpoint = format!("ws://{addr}");
    let mut cmd = krill_proto::os::background_command(exe);
    cmd.args(["app-server", "--listen", &endpoint])
        .env("CODEX_HOME", codex_home)
        .env("PATH", OsStr::from_bytes(crate::shell::login_path()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut process = crate::child::spawn(crate::child::own_group(&mut cmd))
        .map_err(|_| SpawnFailure::Transient("spawn failed"))?;
    let stderr = process.stderr.take();
    let deadline = Instant::now() + startup_timeout;

    loop {
        if probe_tcp(addr, HEALTHCHECK_TIMEOUT) {
            // Confirm process is still running after accepting the healthcheck probe.
            if matches!(process.try_wait(), Ok(None)) {
                return Ok((process, addr, endpoint));
            }
        }
        match process.try_wait() {
            Ok(Some(_status)) => {
                let mut err_buf = Vec::new();
                if let Some(pipe) = stderr {
                    pipe.take(8192).read_to_end(&mut err_buf).ok();
                }
                let stderr_text = String::from_utf8_lossy(&err_buf).to_ascii_lowercase();
                if stderr_text.contains("unrecognized")
                    || stderr_text.contains("unexpected argument")
                    || stderr_text.contains("unknown option")
                    || stderr_text.contains("unknown subcommand")
                    || stderr_text.contains("unsupported")
                {
                    return Err(SpawnFailure::Unsupported);
                }
                return Err(SpawnFailure::Transient("process exited during startup"));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Err(SpawnFailure::Transient("startup healthcheck timed out"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                return Err(SpawnFailure::Transient("try_wait failed"));
            }
        }
    }
}

fn graceful_stop(process: &mut Process) {
    #[cfg(unix)]
    if let Some(pid) = rustix::process::Pid::from_raw(process.id().cast_signed()) {
        rustix::process::kill_process_group(pid, rustix::process::Signal::TERM).ok();
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if matches!(process.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // `Process::drop` performs `kill_and_reap` / Job termination if still alive.
    process.kill().ok();
    process.wait().ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_opt_in_disabled() {
        let mgr = SharedCodexServerManager::default();
        assert!(!mgr.is_enabled());
        let dir = PathBuf::from("/tmp/codex-home-disabled");
        assert!(mgr.endpoint_env_for_account(&dir, None).is_none());
        let probe = mgr.probe_status(None);
        assert!(!probe.enabled);
        assert!(probe.servers.is_empty());
    }

    #[test]
    fn toml_setting_defaults_to_false_and_parses_true() {
        assert!(!parse_experimental_shared_codex_servers_toml(""));
        assert!(!parse_experimental_shared_codex_servers_toml(
            "experimental_shared_codex_servers = false\n"
        ));
        assert!(parse_experimental_shared_codex_servers_toml(
            "experimental_shared_codex_servers = true\n"
        ));
        assert!(!parse_experimental_shared_codex_servers_toml(
            "not valid toml = ["
        ));
    }

    #[test]
    fn exponential_backoff_is_bounded() {
        let base = Duration::from_secs(2);
        let max = Duration::from_secs(30);
        assert_eq!(compute_backoff(base, max, 1), Duration::from_secs(2));
        assert_eq!(compute_backoff(base, max, 2), Duration::from_secs(4));
        assert_eq!(compute_backoff(base, max, 3), Duration::from_secs(8));
        assert_eq!(compute_backoff(base, max, 4), Duration::from_secs(16));
        assert_eq!(compute_backoff(base, max, 5), Duration::from_secs(30));
        assert_eq!(compute_backoff(base, max, 20), Duration::from_secs(30));
    }

    #[cfg(unix)]
    mod unix_lifecycle_tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;

        fn write_exec(path: &Path, script: &str) {
            fs::write(path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }

        fn mock_codex_server_script() -> &'static str {
            r#"#!/usr/bin/env python3
import signal, socket, sys, time

args = sys.argv[1:]
if args == ["app-server", "--help"]:
    print("Usage: codex app-server --listen <URL>")
    sys.exit(0)

if len(args) >= 3 and args[0] == "app-server" and args[1] == "--listen":
    url = args[2]
    host_port = url.replace("ws://", "")
    host, port = host_port.split(":")
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind((host, int(port)))
    sock.listen(16)
    sock.settimeout(0.2)
    stop = False
    def handle(_signum, _frame):
        global stop
        stop = True
    signal.signal(signal.SIGTERM, handle)
    while not stop:
        try:
            conn, _ = sock.accept()
            conn.close()
        except socket.timeout:
            continue
    sock.close()
    sys.exit(0)

sys.exit(2)
"#
        }

        #[test]
        fn shared_codex_server_starts_reuses_per_account_reaps_idle_and_shuts_down() {
            let root = std::env::temp_dir()
                .join(format!("krill-codex-srv-lifecycle-{}", std::process::id()));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let mock_bin = root.join("mock-codex");
            write_exec(&mock_bin, mock_codex_server_script());

            let home_a = root.join("home-a");
            let home_b = root.join("home-b");
            fs::create_dir_all(&home_a).unwrap();
            fs::create_dir_all(&home_b).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                idle_reap_after: Duration::from_secs(60),
                startup_timeout: Duration::from_secs(5),
                base_restart_backoff: Duration::from_millis(50),
                max_restart_backoff: Duration::from_secs(1),
                binary_override: Some(mock_bin),
            });

            let t0 = Instant::now();
            let env_a1 = mgr
                .endpoint_env_for_account(&home_a, None)
                .expect("shared server should start for home_a");
            let url_a1 = env_a1
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            assert!(url_a1.starts_with("ws://127.0.0.1:"));

            // Reusing the same account returns the exact same shared server endpoint (1 per CODEX_HOME).
            let env_a2 = mgr.endpoint_env_for_account(&home_a, None).unwrap();
            let url_a2 = env_a2
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            assert_eq!(url_a1, url_a2);

            // A second CODEX_HOME gets its own isolated shared server.
            let env_b = mgr.endpoint_env_for_account(&home_b, None).unwrap();
            let url_b = env_b
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            assert_ne!(url_a1, url_b);

            let probe = mgr.probe_status(None);
            assert!(probe.enabled);
            assert_eq!(probe.binary_supported, Some(true));
            assert_eq!(probe.servers.len(), 2);
            assert!(probe.servers.iter().all(|s| s.healthy));

            // Register an active session on home_a; leave home_b unreferenced.
            mgr.register_session(SessionId(42), &home_a);

            // Reaping after idle timeout only reaps unreferenced home_b, preserving home_a.
            let reaped = mgr.reap_idle(t0 + Duration::from_secs(120));
            assert_eq!(reaped.len(), 1);
            assert_eq!(reaped.first(), Some(&normalize_codex_home(&home_b)));
            assert_eq!(mgr.probe_status(None).servers.len(), 1);

            // Once session 42 exits, home_a becomes eligible for idle reaping too.
            mgr.unregister_session(SessionId(42));
            let reaped2 = mgr.reap_idle(Instant::now() + Duration::from_secs(120));
            assert_eq!(reaped2.len(), 1);
            assert_eq!(reaped2.first(), Some(&normalize_codex_home(&home_a)));
            assert!(mgr.probe_status(None).servers.is_empty());

            // Start again and verify graceful shutdown clears all servers.
            assert!(mgr.endpoint_env_for_account(&home_a, None).is_some());
            mgr.shutdown();
            assert!(mgr.probe_status(None).servers.is_empty());

            fs::remove_dir_all(&root).ok();
        }

        #[test]
        fn unsupported_codex_binary_marks_epoch_and_falls_back_transparently() {
            let root = std::env::temp_dir().join(format!(
                "krill-codex-srv-unsupported-{}",
                std::process::id()
            ));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let mock_bin = root.join("legacy-codex");
            write_exec(
                &mock_bin,
                "#!/bin/sh\necho 'legacy codex without app-server' >&2\nexit 2\n",
            );
            let home = root.join("home");
            fs::create_dir_all(&home).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                binary_override: Some(mock_bin),
                ..SharedCodexServerConfig::default()
            });

            // Returns None transparently instead of erroring.
            assert!(mgr.endpoint_env_for_account(&home, None).is_none());
            let probe = mgr.probe_status(None);
            assert_eq!(probe.binary_supported, Some(false));
            assert!(probe.servers.is_empty());

            // Second call hits the cached unsupported epoch immediately without spawning.
            assert!(mgr.endpoint_env_for_account(&home, None).is_none());

            fs::remove_dir_all(&root).ok();
        }

        #[test]
        fn crashing_codex_server_applies_backoff_and_falls_back() {
            let root =
                std::env::temp_dir().join(format!("krill-codex-srv-crash-{}", std::process::id()));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let mock_bin = root.join("flaky-codex");
            write_exec(
                &mock_bin,
                r#"#!/bin/sh
if [ "$1" = "app-server" ] && [ "$2" = "--help" ]; then
  echo "Usage: codex app-server --listen <URL>"
  exit 0
fi
echo "transient bind error" >&2
exit 1
"#,
            );
            let home = root.join("home");
            fs::create_dir_all(&home).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                startup_timeout: Duration::from_secs(2),
                base_restart_backoff: Duration::from_secs(10),
                max_restart_backoff: Duration::from_secs(60),
                binary_override: Some(mock_bin),
                ..SharedCodexServerConfig::default()
            });

            let t0 = Instant::now();
            // 1st attempt fails transiently -> enters backoff.
            assert!(mgr.ensure_endpoint_for_account(&home, None, t0).is_none());
            assert_eq!(mgr.probe_status(None).binary_supported, Some(true));
            // Immediate retry during backoff is suppressed without re-spawning.
            assert!(
                mgr.ensure_endpoint_for_account(&home, None, t0 + Duration::from_secs(1))
                    .is_none()
            );
            // After backoff expires, attempts 2 and 3 fail -> epoch marked unsupported.
            assert!(
                mgr.ensure_endpoint_for_account(&home, None, t0 + Duration::from_secs(11))
                    .is_none()
            );
            assert!(
                mgr.ensure_endpoint_for_account(&home, None, t0 + Duration::from_secs(40))
                    .is_none()
            );
            assert_eq!(mgr.probe_status(None).binary_supported, Some(false));

            fs::remove_dir_all(&root).ok();
        }
    }
}
