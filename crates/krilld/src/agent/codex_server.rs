//! Experimental shared `codex app-server` process manager (`experimentalSharedCodexServers`,
//! Orca parity).
//!
//! Opt-in (`experimental_shared_codex_servers = false` by default). When enabled:
//! - Lazily starts and health-checks at most one shared `codex app-server` child process per
//!   `CODEX_HOME` account directory using [`krill_proto::os::background_command`] and a dedicated
//!   process group (`--ws-auth capability-token --ws-token-file <PATH>`).
//! - Generates a cryptographic 32-byte random hex capability token per server, written atomically
//!   with `0600` permissions under `<state_dir>/codex-servers/<key>.token`, and passes only the
//!   token file path (`CODEX_APP_SERVER_TOKEN_FILE`) alongside `CODEX_APP_SERVER_URL`.
//! - Never holds `self.inner` across TCP healthchecks, process spawns, graceful stops, or file I/O.
//! - Persists managed server PIDs under `<state_dir>/codex-servers/pids.json` (best-effort) so
//!   stale orphans left after `kill -9` can be validated and reaped on cold startup.
//! - Preserves live servers across daemon upgrade handover via [`SharedCodexServerManager::detach_for_handover`],
//!   while gracefully shutting down all managed servers on normal daemon exit (and on `Drop`).
//! - If the installed `codex` binary does not support `app-server --listen` + `--ws-auth` +
//!   `--ws-token-file` or fails startup, marks that `(binary_path, file_stamp)` epoch unsupported
//!   and transparently returns `None` so callers fall back to normal standalone `codex` CLI launch.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use krill_proto::SessionId;
use krill_proto::os::ffi::OsStrExt as _;
use ring::digest;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::session::lock;

/// Default opt-in setting value (disabled by default, matching Orca).
pub const DEFAULT_EXPERIMENTAL_SHARED_CODEX_SERVERS: bool = false;

/// Environment variable set on child Codex sessions when a shared server endpoint is active.
pub const ENV_CODEX_APP_SERVER_URL: &str = "CODEX_APP_SERVER_URL";
/// Krill-namespaced alias carrying the same shared server endpoint URL.
pub const ENV_KRILL_CODEX_APP_SERVER_URL: &str = "KRILL_CODEX_APP_SERVER_URL";
/// Environment variable pointing to the `0600` capability token file (never the raw token).
pub const ENV_CODEX_APP_SERVER_TOKEN_FILE: &str = "CODEX_APP_SERVER_TOKEN_FILE";
/// Krill-namespaced alias carrying the same capability token file path.
pub const ENV_KRILL_CODEX_APP_SERVER_TOKEN_FILE: &str = "KRILL_CODEX_APP_SERVER_TOKEN_FILE";

const SERVERS_SUBDIR: &str = "codex-servers";
const PIDS_FILE_NAME: &str = "pids.json";
const DEFAULT_IDLE_REAP: Duration = Duration::from_secs(300);
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(2);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const HEALTHCHECK_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_PROBE_BYTES: u64 = 256 * 1024;
const MAX_STARTUP_STDERR_BYTES: usize = 8192;
const MAX_CONSECUTIVE_FAILURES_BEFORE_UNSUPPORTED: u32 = 3;

type BinaryEpoch = (PathBuf, Option<(SystemTime, u64)>);

/// Runtime configuration for [`SharedCodexServerManager`].
#[derive(Debug, Clone)]
pub struct SharedCodexServerConfig {
    /// Opt-in gate (default `false`). When `false`, no shared server is ever spawned.
    pub experimental_shared_codex_servers: bool,
    /// Daemon state directory (`<state_dir>/codex-servers/` stores token files and `pids.json`).
    pub state_dir: Option<PathBuf>,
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
            state_dir: None,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedServerPid {
    pid: u32,
    codex_home: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_path: Option<String>,
}

struct ManagedServer {
    child: Child,
    addr: SocketAddr,
    endpoint: String,
    token_path: PathBuf,
    binary_epoch: BinaryEpoch,
    active_sessions: BTreeSet<SessionId>,
    last_used_at: Instant,
}

impl ManagedServer {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn to_persisted(&self, home: &Path) -> PersistedServerPid {
        PersistedServerPid {
            pid: self.pid(),
            codex_home: home.to_string_lossy().into_owned(),
            token_path: Some(self.token_path.to_string_lossy().into_owned()),
        }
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
    /// Live shared servers inherited across daemon upgrade handover (`prune_dead_persisted_pids`).
    /// Preserved across subsequent `pids.json` writes, pruned when dead in `reap_idle`, and
    /// terminated + token-cleaned on normal `shutdown()` (left untouched on `detach_for_handover`).
    handed_over: Vec<PersistedServerPid>,
    session_accounts: BTreeMap<SessionId, PathBuf>,
    failures: BTreeMap<PathBuf, FailureState>,
    /// Cached support outcome per `(binary_path, file_stamp)`.
    /// `Some(true)` = supported, `Some(false)` = unsupported for this binary epoch.
    support_cache: BTreeMap<BinaryEpoch, bool>,
}

impl Inner {
    fn persisted_pids(&self) -> Vec<PersistedServerPid> {
        let mut out: Vec<PersistedServerPid> = self
            .servers
            .iter()
            .map(|(home, server)| server.to_persisted(home))
            .collect();
        for entry in &self.handed_over {
            if !out.iter().any(|existing| existing.pid == entry.pid) {
                out.push(entry.clone());
            }
        }
        out
    }
}

/// Manages at most one shared `codex app-server` child process per `CODEX_HOME` account directory.
pub struct SharedCodexServerManager {
    config: Mutex<SharedCodexServerConfig>,
    inner: Mutex<Inner>,
    /// Set during daemon upgrade handover so `Drop` leaves live shared servers intact.
    handover_detach: AtomicBool,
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
        if !self.handover_detach.load(Ordering::SeqCst) {
            self.shutdown();
        }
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
            handover_detach: AtomicBool::new(false),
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
    /// Passes `CODEX_APP_SERVER_URL` and `CODEX_APP_SERVER_TOKEN_FILE` (plus Krill-namespaced
    /// aliases) — never the raw capability token.
    ///
    /// Returns `None` (transparent fallback to standalone `codex` CLI) when:
    /// - `experimental_shared_codex_servers` is `false`
    /// - no `codex` binary is available
    /// - the installed `codex` binary does not support `app-server --listen` with capability-token auth
    /// - restart backoff is currently active or startup/healthcheck fails
    pub fn endpoint_env_for_account(
        &self,
        codex_home: &Path,
        program: Option<&str>,
    ) -> Option<Vec<(String, String)>> {
        let (endpoint, token_path) =
            self.ensure_endpoint_and_token_for_account(codex_home, program, Instant::now())?;
        let token_str = token_path.to_string_lossy().into_owned();
        Some(vec![
            (ENV_CODEX_APP_SERVER_URL.to_owned(), endpoint.clone()),
            (ENV_KRILL_CODEX_APP_SERVER_URL.to_owned(), endpoint),
            (
                ENV_CODEX_APP_SERVER_TOKEN_FILE.to_owned(),
                token_str.clone(),
            ),
            (ENV_KRILL_CODEX_APP_SERVER_TOKEN_FILE.to_owned(), token_str),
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
        self.ensure_endpoint_and_token_for_account(codex_home, program, now)
            .map(|(endpoint, _)| endpoint)
    }

    fn ensure_endpoint_and_token_for_account(
        &self,
        codex_home: &Path,
        program: Option<&str>,
        now: Instant,
    ) -> Option<(String, PathBuf)> {
        let cfg = lock(&self.config).clone();
        if !cfg.experimental_shared_codex_servers {
            return None;
        }
        let account_key = normalize_codex_home(codex_home);
        let exe = Self::resolve_binary(&cfg, program)?;
        let epoch = binary_epoch(&exe);

        // Phase 1: check existing managed server and backoff state under lock WITHOUT any TCP or
        // teardown I/O. Any stale/dead server is extracted and cleaned up after dropping the lock.
        let (candidate, stale_to_cleanup, pids_after_stale) = {
            let mut inner = lock(&self.inner);
            if inner.support_cache.get(&epoch) == Some(&false) {
                return None;
            }
            let mut candidate = None;
            let mut stale = None;
            let mut changed = false;
            if let Some(server) = inner.servers.get_mut(&account_key) {
                if server.binary_epoch == epoch && server.is_alive() {
                    candidate = Some((
                        server.pid(),
                        server.addr,
                        server.endpoint.clone(),
                        server.token_path.clone(),
                    ));
                } else {
                    stale = inner.servers.remove(&account_key);
                    changed = stale.is_some();
                }
            }
            if candidate.is_none()
                && let Some(fail) = inner.failures.get(&account_key)
                && now < fail.next_retry_at
            {
                let pids = changed.then(|| inner.persisted_pids());
                drop(inner);
                if let Some(server) = stale {
                    cleanup_server(server);
                }
                if let Some(pids) = pids {
                    persist_pids_best_effort(cfg.state_dir.as_deref(), &pids);
                }
                return None;
            }
            let pids = changed.then(|| inner.persisted_pids());
            (candidate, stale, pids)
        };
        if let Some(server) = stale_to_cleanup {
            cleanup_server(server);
        }
        if let Some(pids) = pids_after_stale {
            persist_pids_best_effort(cfg.state_dir.as_deref(), &pids);
        }

        // Run TCP healthcheck completely outside `self.inner`.
        if let Some((cand_pid, cand_addr, cand_endpoint, cand_token)) = candidate {
            if probe_tcp(cand_addr, HEALTHCHECK_TIMEOUT) {
                let mut inner = lock(&self.inner);
                if let Some(server) = inner.servers.get_mut(&account_key)
                    && server.pid() == cand_pid
                {
                    server.last_used_at = now;
                    return Some((cand_endpoint, cand_token));
                }
            } else {
                let (unhealthy, pids) = {
                    let mut inner = lock(&self.inner);
                    let removed = if inner
                        .servers
                        .get(&account_key)
                        .is_some_and(|s| s.pid() == cand_pid)
                    {
                        inner.servers.remove(&account_key)
                    } else {
                        None
                    };
                    let pids = removed.is_some().then(|| inner.persisted_pids());
                    (removed, pids)
                };
                if let Some(server) = unhealthy {
                    cleanup_server(server);
                }
                if let Some(pids) = pids {
                    persist_pids_best_effort(cfg.state_dir.as_deref(), &pids);
                }
            }
        }

        // Phase 2: probe binary support outside the lock (only once per `(exe, stamp)` epoch).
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
                "codex app-server with ws capability-token auth unsupported by binary; falling back to standalone codex"
            );
            return None;
        }

        // Phase 3: spawn + startup healthcheck outside the lock.
        let servers_dir = resolve_servers_dir(cfg.state_dir.as_deref());
        match spawn_and_healthcheck(&exe, &account_key, &servers_dir, cfg.startup_timeout) {
            Ok((child, addr, endpoint, token_path)) => {
                let new_server = ManagedServer {
                    child,
                    addr,
                    endpoint: endpoint.clone(),
                    token_path: token_path.clone(),
                    binary_epoch: epoch.clone(),
                    active_sessions: BTreeSet::new(),
                    last_used_at: now,
                };
                self.commit_spawned_server(
                    cfg.state_dir.as_deref(),
                    account_key,
                    &epoch,
                    now,
                    new_server,
                )
            }
            Err(SpawnFailure::Unsupported) => {
                let mut inner = lock(&self.inner);
                inner.support_cache.insert(epoch, false);
                tracing::warn!(
                    "codex app-server rejected listen/auth flags; marking binary epoch unsupported"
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

    /// Commits a freshly spawned server into `self.inner` without ever running TCP probes or
    /// process teardown while holding `self.inner`.
    fn commit_spawned_server(
        &self,
        state_dir: Option<&Path>,
        account_key: PathBuf,
        epoch: &BinaryEpoch,
        now: Instant,
        new_server: ManagedServer,
    ) -> Option<(String, PathBuf)> {
        // First inspect if another thread raced and installed a live server for the same home.
        let existing_probe = {
            let mut inner = lock(&self.inner);
            if !self.is_enabled() {
                drop(inner);
                cleanup_server(new_server);
                return None;
            }
            if let Some(existing) = inner.servers.get_mut(&account_key)
                && existing.binary_epoch == *epoch
                && existing.is_alive()
            {
                Some((
                    existing.pid(),
                    existing.addr,
                    existing.endpoint.clone(),
                    existing.token_path.clone(),
                ))
            } else {
                None
            }
        };

        // If a concurrent thread installed a candidate, probe it outside the lock.
        if let Some((existing_pid, existing_addr, existing_endpoint, existing_token)) =
            existing_probe
            && probe_tcp(existing_addr, HEALTHCHECK_TIMEOUT)
        {
            let still_present = {
                let mut inner = lock(&self.inner);
                if let Some(existing) = inner.servers.get_mut(&account_key)
                    && existing.pid() == existing_pid
                {
                    existing.last_used_at = now;
                    true
                } else {
                    false
                }
            };
            if still_present {
                cleanup_server(new_server);
                return Some((existing_endpoint, existing_token));
            }
        }

        // Install our freshly spawned server, extracting any displaced entry to clean up unlocked.
        let endpoint = new_server.endpoint.clone();
        let token_path = new_server.token_path.clone();
        let (replaced, pids, enabled) = {
            let mut inner = lock(&self.inner);
            if self.is_enabled() {
                inner.failures.remove(&account_key);
                let prev = inner.servers.insert(account_key, new_server);
                (prev, Some(inner.persisted_pids()), true)
            } else {
                (Some(new_server), None, false)
            }
        };
        if let Some(old_or_aborted) = replaced {
            cleanup_server(old_or_aborted);
        }
        if let Some(pids) = pids {
            persist_pids_best_effort(state_dir, &pids);
        }
        enabled.then_some((endpoint, token_path))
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
    /// Process teardown and token/PID cleanup occur strictly outside `self.inner`.
    /// Returns the `CODEX_HOME` paths whose servers were reaped.
    pub fn reap_idle(&self, now: Instant) -> Vec<PathBuf> {
        let (idle_after, state_dir) = {
            let cfg = lock(&self.config);
            (cfg.idle_reap_after, cfg.state_dir.clone())
        };
        // Check liveness of handed-over PIDs strictly outside `self.inner`.
        let handed_over_snapshot = lock(&self.inner).handed_over.clone();
        let dead_handed_over_pids: BTreeSet<u32> = handed_over_snapshot
            .iter()
            .filter(|entry| {
                !is_live_persisted_codex_server_pid(entry.pid, entry.token_path.as_deref())
            })
            .map(|entry| entry.pid)
            .collect();

        let (removed_homes, removed_servers, dead_handed_over, pids) = {
            let mut inner = lock(&self.inner);
            let mut homes = Vec::new();
            for (home, server) in &mut inner.servers {
                let dead = !server.is_alive();
                let idle_expired = server.active_sessions.is_empty()
                    && now.saturating_duration_since(server.last_used_at) >= idle_after;
                if dead || idle_expired {
                    homes.push(home.clone());
                }
            }
            let mut servers = Vec::with_capacity(homes.len());
            for home in &homes {
                if let Some(server) = inner.servers.remove(home) {
                    servers.push(server);
                }
            }
            let mut dead_entries = Vec::new();
            if !dead_handed_over_pids.is_empty() {
                let prev = std::mem::take(&mut inner.handed_over);
                for entry in prev {
                    if dead_handed_over_pids.contains(&entry.pid) {
                        dead_entries.push(entry);
                    } else {
                        inner.handed_over.push(entry);
                    }
                }
            }
            let changed = !servers.is_empty() || !dead_entries.is_empty();
            let pids = changed.then(|| inner.persisted_pids());
            (homes, servers, dead_entries, pids)
        };
        for server in removed_servers {
            cleanup_server(server);
        }
        if let Some(dir) = state_dir.as_deref() {
            let servers_dir = dir.join(SERVERS_SUBDIR);
            for entry in dead_handed_over {
                if let Some(tp) = entry.token_path.as_deref() {
                    remove_token_if_inside(&servers_dir, Path::new(tp));
                }
            }
        }
        if let Some(pids) = pids {
            persist_pids_best_effort(state_dir.as_deref(), &pids);
        }
        removed_homes
    }

    /// Probes current status of all managed servers and binary support state.
    ///
    /// TCP healthchecks run strictly outside `self.inner`.
    pub fn probe_status(&self, program: Option<&str>) -> SharedCodexProbe {
        let cfg = lock(&self.config).clone();
        let binary_supported = Self::resolve_binary(&cfg, program)
            .map(|exe| binary_epoch(&exe))
            .and_then(|epoch| lock(&self.inner).support_cache.get(&epoch).copied());
        let snapshots: Vec<(PathBuf, String, u32, SocketAddr, bool, usize)> = {
            let mut inner = lock(&self.inner);
            inner
                .servers
                .iter_mut()
                .map(|(home, server)| {
                    let alive = server.is_alive();
                    (
                        home.clone(),
                        server.endpoint.clone(),
                        server.pid(),
                        server.addr,
                        alive,
                        server.active_sessions.len(),
                    )
                })
                .collect()
        };
        let servers = snapshots
            .into_iter()
            .map(
                |(codex_home, endpoint, pid, addr, alive, active_sessions)| {
                    let healthy = alive && probe_tcp(addr, HEALTHCHECK_TIMEOUT);
                    SharedCodexServerStatus {
                        codex_home,
                        endpoint,
                        pid,
                        healthy,
                        active_sessions,
                    }
                },
            )
            .collect();
        SharedCodexProbe {
            enabled: cfg.experimental_shared_codex_servers,
            binary_supported,
            servers,
        }
    }

    /// Gracefully terminates all running shared `codex app-server` child processes (including
    /// live servers inherited across upgrade handover), deletes their capability token files, and
    /// clears `pids.json`.
    pub fn shutdown(&self) {
        let state_dir = lock(&self.config).state_dir.clone();
        let (drained, handed_over): (Vec<_>, Vec<_>) = {
            let mut inner = lock(&self.inner);
            let drained = std::mem::take(&mut inner.servers).into_values().collect();
            let handed_over = std::mem::take(&mut inner.handed_over);
            inner.session_accounts.clear();
            (drained, handed_over)
        };
        for server in drained {
            cleanup_server(server);
        }
        let servers_dir = state_dir.as_deref().map(|d| d.join(SERVERS_SUBDIR));
        for entry in handed_over {
            let token_path = entry.token_path.as_deref();
            if is_managed_codex_app_server_pid(entry.pid, token_path) {
                terminate_orphan_pid(entry.pid);
            }
            if let (Some(dir), Some(tp)) = (servers_dir.as_deref(), token_path) {
                remove_token_if_inside(dir, Path::new(tp));
            }
        }
        persist_pids_best_effort(state_dir.as_deref(), &[]);
    }

    /// Detaches live shared `codex app-server` child processes for daemon upgrade handover so
    /// neither this call nor `Drop` terminates them (or handed-over servers) or removes their
    /// capability token files.
    pub fn detach_for_handover(&self) {
        self.handover_detach.store(true, Ordering::SeqCst);
        let drained: Vec<_> = {
            let mut inner = lock(&self.inner);
            let drained = std::mem::take(&mut inner.servers).into_values().collect();
            inner.session_accounts.clear();
            drained
        };
        // `std::process::Child::drop` leaves the child process running, and `inner.handed_over`
        // plus on-disk `pids.json` / `.token` files stay intact for the next daemon.
        drop(drained);
    }

    /// Best-effort startup cleanup for stale orphan `codex app-server` processes recorded in
    /// `<state_dir>/codex-servers/pids.json` (e.g. left behind after `kill -9`).
    ///
    /// Validates each PID's process command/name BEFORE sending any signal so reused PIDs of
    /// unrelated processes are never terminated. Returns the number of orphan servers reaped.
    pub fn reap_stale_orphans(&self) -> usize {
        let Some(state_dir) = lock(&self.config).state_dir.clone() else {
            return 0;
        };
        let servers_dir = state_dir.join(SERVERS_SUBDIR);
        let pids_path = servers_dir.join(PIDS_FILE_NAME);
        let entries = read_persisted_pids(&pids_path);
        if entries.is_empty() {
            fs::remove_file(&pids_path).ok();
            return 0;
        }
        let mut reaped = 0usize;
        for entry in entries {
            let token_path = entry.token_path.as_deref();
            if is_managed_codex_app_server_pid(entry.pid, token_path) {
                terminate_orphan_pid(entry.pid);
                reaped = reaped.saturating_add(1);
                tracing::info!(
                    pid = entry.pid,
                    codex_home = %entry.codex_home,
                    "reaped stale orphan codex app-server"
                );
            }
            if let Some(tp) = token_path {
                remove_token_if_inside(&servers_dir, Path::new(tp));
            }
        }
        fs::remove_file(&pids_path).ok();
        reaped
    }

    /// Prunes dead PIDs from `<state_dir>/codex-servers/pids.json` without killing live shared
    /// servers (used when a new daemon inherits live sessions during upgrade handover), and
    /// retains surviving handed-over entries in memory so subsequent `pids.json` writes merge
    /// them and normal `shutdown()` cleans them up.
    pub fn prune_dead_persisted_pids(&self) {
        let Some(state_dir) = lock(&self.config).state_dir.clone() else {
            return;
        };
        let servers_dir = state_dir.join(SERVERS_SUBDIR);
        let pids_path = servers_dir.join(PIDS_FILE_NAME);
        let entries = read_persisted_pids(&pids_path);
        if entries.is_empty() {
            return;
        }
        let mut alive = Vec::new();
        for entry in entries {
            if is_live_persisted_codex_server_pid(entry.pid, entry.token_path.as_deref()) {
                alive.push(entry);
            } else if let Some(tp) = entry.token_path.as_deref() {
                remove_token_if_inside(&servers_dir, Path::new(tp));
            }
        }
        let merged = {
            let mut inner = lock(&self.inner);
            let active_pids: BTreeSet<u32> =
                inner.servers.values().map(ManagedServer::pid).collect();
            inner.handed_over = alive
                .into_iter()
                .filter(|entry| !active_pids.contains(&entry.pid))
                .collect();
            inner.persisted_pids()
        };
        persist_pids_best_effort(Some(&state_dir), &merged);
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

fn resolve_servers_dir(state_dir: Option<&Path>) -> PathBuf {
    match state_dir {
        Some(dir) => dir.join(SERVERS_SUBDIR),
        None => std::env::temp_dir()
            .join(format!("krill-codex-servers-{}", std::process::id()))
            .join(SERVERS_SUBDIR),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        if let Some(&hi) = HEX.get(usize::from(b >> 4)) {
            out.push(char::from(hi));
        }
        if let Some(&lo) = HEX.get(usize::from(b & 0x0f)) {
            out.push(char::from(lo));
        }
    }
    out
}

fn generate_capability_token() -> io::Result<String> {
    let mut raw = [0u8; 32];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| io::Error::other("system RNG failed"))?;
    Ok(encode_hex(&raw))
}

fn token_file_key(codex_home: &Path) -> io::Result<String> {
    let hash = digest::digest(&digest::SHA256, codex_home.as_os_str().as_bytes());
    let prefix = hash.as_ref().get(..8).unwrap_or(hash.as_ref());
    let mut nonce = [0u8; 4];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| io::Error::other("system RNG failed"))?;
    Ok(format!("{}-{}", encode_hex(prefix), encode_hex(&nonce)))
}

fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "codex-servers directory must not be a symlink",
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

fn write_file_atomic_0600(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    ensure_dir_0700(parent)?;
    if let Ok(existing) = fs::symlink_metadata(target)
        && (existing.file_type().is_symlink() || !existing.file_type().is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink or non-file target",
        ));
    }
    let mut nonce = [0u8; 8];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| io::Error::other("system RNG failed"))?;
    let tmp_path = parent.join(format!(".krill-tmp-{}", encode_hex(&nonce)));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let write_res = (|| -> io::Result<()> {
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        fs::remove_file(&tmp_path).ok();
        return Err(err);
    }
    #[cfg(windows)]
    {
        if fs::rename(&tmp_path, target).is_err() {
            if let Ok(meta) = fs::symlink_metadata(target)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                fs::remove_file(target).ok();
            }
            if let Err(err) = fs::rename(&tmp_path, target) {
                fs::remove_file(&tmp_path).ok();
                return Err(err);
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if let Err(err) = fs::rename(&tmp_path, target) {
            fs::remove_file(&tmp_path).ok();
            return Err(err);
        }
        Ok(())
    }
}

fn write_capability_token_file(servers_dir: &Path, codex_home: &Path) -> io::Result<PathBuf> {
    ensure_dir_0700(servers_dir)?;
    let token = generate_capability_token()?;
    let key = token_file_key(codex_home)?;
    let path = servers_dir.join(format!("{key}.token"));
    write_file_atomic_0600(&path, token.as_bytes())?;
    Ok(path)
}

fn read_persisted_pids(pids_path: &Path) -> Vec<PersistedServerPid> {
    let Ok(meta) = fs::symlink_metadata(pids_path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Vec::new();
    }
    let Ok(raw) = fs::read(pids_path) else {
        return Vec::new();
    };
    serde_json::from_slice(&raw).unwrap_or_default()
}

fn persist_pids_best_effort(state_dir: Option<&Path>, pids: &[PersistedServerPid]) {
    let Some(dir) = state_dir else {
        return;
    };
    let servers_dir = dir.join(SERVERS_SUBDIR);
    let pids_path = servers_dir.join(PIDS_FILE_NAME);
    if pids.is_empty() {
        fs::remove_file(&pids_path).ok();
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(pids) else {
        return;
    };
    write_file_atomic_0600(&pids_path, &bytes).ok();
}

fn remove_token_if_inside(servers_dir: &Path, token_path: &Path) {
    let Ok(canon_dir) = fs::canonicalize(servers_dir) else {
        return;
    };
    let Some(parent) = token_path.parent() else {
        return;
    };
    let Ok(canon_parent) = fs::canonicalize(parent) else {
        return;
    };
    if canon_parent != canon_dir {
        return;
    }
    if token_path.extension().and_then(OsStr::to_str) != Some("token") {
        return;
    }
    if let Ok(meta) = fs::symlink_metadata(token_path)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_file()
    {
        fs::remove_file(token_path).ok();
    }
}

fn is_managed_codex_app_server_pid(pid: u32, token_path: Option<&str>) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    if let Ok(args) = crate::sys::process_args(pid) {
        let has_app_server = args.iter().any(|a| a == "app-server");
        let has_ws_auth = args.iter().any(|a| a == "--ws-auth");
        let matches_token = token_path.is_some_and(|tp| args.iter().any(|a| a == tp));
        if has_app_server && (has_ws_auth || matches_token) {
            return true;
        }
        if matches_token {
            return true;
        }
        return false;
    }
    false
}

/// Checks whether a persisted `codex app-server` PID is still alive for handover retention.
///
/// On Unix this strictly verifies argv via [`is_managed_codex_app_server_pid`]. On Windows
/// `sys::process_args` returns `Unsupported`, so liveness falls back to `sys::process_name(pid)`
/// so handover never mistakes live servers for dead ones and deletes their `.token` files.
fn is_live_persisted_codex_server_pid(pid: u32, token_path: Option<&str>) -> bool {
    #[cfg(windows)]
    {
        let _ = token_path;
        pid != 0 && pid != std::process::id() && crate::sys::process_name(pid).is_ok()
    }
    #[cfg(not(windows))]
    {
        is_managed_codex_app_server_pid(pid, token_path)
    }
}

fn terminate_orphan_pid(pid: u32) {
    #[cfg(unix)]
    if let Some(rpid) = rustix::process::Pid::from_raw(pid.cast_signed()) {
        // Server runs in its own process group (`own_group`); fall back to direct PID signal.
        if rustix::process::kill_process_group(rpid, rustix::process::Signal::TERM).is_err() {
            rustix::process::kill_process(rpid, rustix::process::Signal::TERM).ok();
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if rustix::process::test_kill_process(rpid).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if rustix::process::kill_process_group(rpid, rustix::process::Signal::KILL).is_err() {
            rustix::process::kill_process(rpid, rustix::process::Signal::KILL).ok();
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Checks whether `exe app-server --help` exits 0 and advertises `--listen`, `--ws-auth`, and
/// `--ws-token-file` (never spawning an unauthenticated WebSocket server).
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
    let help = String::from_utf8_lossy(&raw);
    help.contains("--listen") && help.contains("--ws-auth") && help.contains("--ws-token-file")
}

fn spawn_and_healthcheck(
    exe: &Path,
    codex_home: &Path,
    servers_dir: &Path,
    startup_timeout: Duration,
) -> Result<(Child, SocketAddr, String, PathBuf), SpawnFailure> {
    let addr = allocate_loopback_addr().ok_or(SpawnFailure::Transient("loopback bind failed"))?;
    let endpoint = format!("ws://{addr}");
    let token_path = write_capability_token_file(servers_dir, codex_home)
        .map_err(|_| SpawnFailure::Transient("capability token write failed"))?;

    let mut cmd = krill_proto::os::background_command(exe);
    cmd.arg("app-server")
        .arg("--listen")
        .arg(&endpoint)
        .arg("--ws-auth")
        .arg("capability-token")
        .arg("--ws-token-file")
        .arg(&token_path)
        .env("CODEX_HOME", codex_home)
        .env("PATH", OsStr::from_bytes(crate::shell::login_path()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let Ok(mut child) = crate::child::own_group(&mut cmd).spawn() else {
        fs::remove_file(&token_path).ok();
        return Err(SpawnFailure::Transient("spawn failed"));
    };
    // Drain stderr continuously in a lightweight background thread so the child never hits
    // SIGPIPE/EPIPE after healthcheck or deadlocks on a full pipe buffer during startup.
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (stderr_eof_tx, stderr_eof_rx) = std::sync::mpsc::sync_channel::<()>(1);
    if let Some(mut pipe) = child.stderr.take() {
        let captured = Arc::clone(&stderr_buf);
        let eof_tx = stderr_eof_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("codex-srv-stderr".to_owned())
            .spawn(move || {
                let mut chunk = [0u8; 4096];
                let mut captured_len = 0usize;
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            if captured_len < MAX_STARTUP_STDERR_BYTES {
                                let remaining =
                                    MAX_STARTUP_STDERR_BYTES.saturating_sub(captured_len);
                                let take = remaining.min(n);
                                if let Some(slice) = chunk.get(..take) {
                                    lock(&captured).extend_from_slice(slice);
                                    captured_len = captured_len.saturating_add(take);
                                }
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                eof_tx.send(()).ok();
            });
        if spawned.is_err() {
            stderr_eof_tx.send(()).ok();
        }
    } else {
        stderr_eof_tx.send(()).ok();
    }
    let deadline = Instant::now() + startup_timeout;

    loop {
        if probe_tcp(addr, HEALTHCHECK_TIMEOUT) {
            // Confirm process is still running after accepting the healthcheck probe.
            if matches!(child.try_wait(), Ok(None)) {
                return Ok((child, addr, endpoint, token_path));
            }
        }
        match child.try_wait() {
            Ok(Some(_status)) => {
                fs::remove_file(&token_path).ok();
                stderr_eof_rx.recv_timeout(Duration::from_millis(200)).ok();
                let err_buf = lock(&stderr_buf).clone();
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
                    graceful_stop(&mut child);
                    fs::remove_file(&token_path).ok();
                    return Err(SpawnFailure::Transient("startup healthcheck timed out"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                graceful_stop(&mut child);
                fs::remove_file(&token_path).ok();
                return Err(SpawnFailure::Transient("try_wait failed"));
            }
        }
    }
}

fn cleanup_server(mut server: ManagedServer) {
    graceful_stop(&mut server.child);
    fs::remove_file(&server.token_path).ok();
}

fn graceful_stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = rustix::process::Pid::from_raw(child.id().cast_signed()) {
        rustix::process::kill_process_group(pid, rustix::process::Signal::TERM).ok();
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        rustix::process::kill_process_group(pid, rustix::process::Signal::KILL).ok();
    }
    child.kill().ok();
    child.wait().ok();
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
import os, signal, socket, sys

args = sys.argv[1:]
if args == ["app-server", "--help"]:
    print("Usage: codex app-server --listen <URL> --ws-auth <MODE> --ws-token-file <PATH>")
    sys.exit(0)

if len(args) >= 7 and args[0] == "app-server":
    listen_url = None
    ws_auth = None
    ws_token_file = None
    i = 1
    while i + 1 < len(args):
        if args[i] == "--listen":
            listen_url = args[i + 1]
            i += 2
        elif args[i] == "--ws-auth":
            ws_auth = args[i + 1]
            i += 2
        elif args[i] == "--ws-token-file":
            ws_token_file = args[i + 1]
            i += 2
        else:
            i += 1
    if not listen_url or ws_auth != "capability-token" or not ws_token_file:
        sys.stderr.write("missing required --ws-auth capability-token --ws-token-file\n")
        sys.exit(2)
    with open(ws_token_file, "r", encoding="utf-8") as fh:
        tok = fh.read().strip()
    if len(tok) != 64:
        sys.stderr.write("invalid capability token length\n")
        sys.exit(2)
    host_port = listen_url.replace("ws://", "")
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

            let state_dir = root.join("state");
            let home_a = root.join("home-a");
            let home_b = root.join("home-b");
            fs::create_dir_all(&state_dir).unwrap();
            fs::create_dir_all(&home_a).unwrap();
            fs::create_dir_all(&home_b).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                state_dir: Some(state_dir.clone()),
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
            let token_file_a = PathBuf::from(
                env_a1
                    .iter()
                    .find(|(k, _)| k == ENV_CODEX_APP_SERVER_TOKEN_FILE)
                    .map(|(_, v)| v.clone())
                    .expect("token file env must be set"),
            );
            assert!(url_a1.starts_with("ws://127.0.0.1:"));
            assert!(token_file_a.is_file());
            assert!(token_file_a.starts_with(state_dir.join(SERVERS_SUBDIR)));
            let mode = fs::metadata(&token_file_a).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "capability token file must be 0600");
            let raw_token = fs::read_to_string(&token_file_a).unwrap();
            assert_eq!(raw_token.len(), 64);
            assert!(raw_token.bytes().all(|b| b.is_ascii_hexdigit()));
            // Raw token must never appear in env values.
            assert!(env_a1.iter().all(|(_, v)| !v.contains(&raw_token)));

            // Reusing the same account returns the exact same shared server endpoint (1 per CODEX_HOME).
            let env_a2 = mgr.endpoint_env_for_account(&home_a, None).unwrap();
            let url_a2 = env_a2
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            assert_eq!(url_a1, url_a2);

            // A second CODEX_HOME gets its own isolated shared server + token file.
            let env_b = mgr.endpoint_env_for_account(&home_b, None).unwrap();
            let url_b = env_b
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            let token_file_b = PathBuf::from(
                env_b
                    .iter()
                    .find(|(k, _)| k == ENV_CODEX_APP_SERVER_TOKEN_FILE)
                    .map(|(_, v)| v.clone())
                    .unwrap(),
            );
            assert_ne!(url_a1, url_b);
            assert_ne!(token_file_a, token_file_b);

            let pids_path = state_dir.join(SERVERS_SUBDIR).join(PIDS_FILE_NAME);
            assert_eq!(read_persisted_pids(&pids_path).len(), 2);

            let probe = mgr.probe_status(None);
            assert!(probe.enabled);
            assert_eq!(probe.binary_supported, Some(true));
            assert_eq!(probe.servers.len(), 2);
            assert!(probe.servers.iter().all(|s| s.healthy));

            // Register an active session on home_a; leave home_b unreferenced.
            mgr.register_session(SessionId(42), &home_a);

            // Reaping after idle timeout only reaps unreferenced home_b and deletes its token.
            let reaped = mgr.reap_idle(t0 + Duration::from_secs(120));
            assert_eq!(reaped.len(), 1);
            assert_eq!(reaped.first(), Some(&normalize_codex_home(&home_b)));
            assert!(
                !token_file_b.exists(),
                "reaped server token must be deleted"
            );
            assert!(token_file_a.exists());
            assert_eq!(read_persisted_pids(&pids_path).len(), 1);
            assert_eq!(mgr.probe_status(None).servers.len(), 1);

            // Once session 42 exits, home_a becomes eligible for idle reaping too.
            mgr.unregister_session(SessionId(42));
            let reaped2 = mgr.reap_idle(Instant::now() + Duration::from_secs(120));
            assert_eq!(reaped2.len(), 1);
            assert_eq!(reaped2.first(), Some(&normalize_codex_home(&home_a)));
            assert!(!token_file_a.exists());
            assert!(!pids_path.exists());
            assert!(mgr.probe_status(None).servers.is_empty());

            // Start again and verify graceful shutdown clears all servers, tokens, and pids.json.
            let env_again = mgr.endpoint_env_for_account(&home_a, None).unwrap();
            let token_again = PathBuf::from(
                env_again
                    .iter()
                    .find(|(k, _)| k == ENV_CODEX_APP_SERVER_TOKEN_FILE)
                    .map(|(_, v)| v.clone())
                    .unwrap(),
            );
            assert!(token_again.is_file());
            mgr.shutdown();
            assert!(!token_again.exists());
            assert!(!pids_path.exists());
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
            // Even if --listen exists, missing --ws-auth / --ws-token-file must be rejected so we
            // never launch an unauthenticated loopback WebSocket server.
            let mock_bin = root.join("legacy-codex");
            write_exec(
                &mock_bin,
                "#!/bin/sh\necho 'Usage: codex app-server --listen <URL>'\nexit 0\n",
            );
            let home = root.join("home");
            fs::create_dir_all(&home).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                binary_override: Some(mock_bin),
                ..SharedCodexServerConfig::default()
            });

            // Returns None transparently instead of spawning an unauthenticated server.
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
  echo "Usage: codex app-server --listen <URL> --ws-auth <MODE> --ws-token-file <PATH>"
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
                state_dir: Some(root.join("state")),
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

        #[test]
        fn detach_for_handover_preserves_live_server_and_orphan_reap_validates_pid() {
            let root = std::env::temp_dir()
                .join(format!("krill-codex-srv-handover-{}", std::process::id()));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let mock_bin = root.join("mock-codex");
            write_exec(&mock_bin, mock_codex_server_script());
            let state_dir = root.join("state");
            let home = root.join("home");
            fs::create_dir_all(&state_dir).unwrap();
            fs::create_dir_all(&home).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                state_dir: Some(state_dir.clone()),
                startup_timeout: Duration::from_secs(5),
                binary_override: Some(mock_bin),
                ..SharedCodexServerConfig::default()
            });

            let env = mgr.endpoint_env_for_account(&home, None).unwrap();
            let url = env
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            let addr: SocketAddr = url.strip_prefix("ws://").unwrap().parse().unwrap();
            let token_file = PathBuf::from(
                env.iter()
                    .find(|(k, _)| k == ENV_CODEX_APP_SERVER_TOKEN_FILE)
                    .map(|(_, v)| v.clone())
                    .unwrap(),
            );
            let pid = mgr.probe_status(None).servers.first().unwrap().pid;

            // Detach for upgrade handover and drop manager: server + token + pids.json must survive.
            mgr.detach_for_handover();
            drop(mgr);
            assert!(
                probe_tcp(addr, Duration::from_millis(200)),
                "detached server must remain alive across handover"
            );
            assert!(token_file.is_file());

            // Also inject an unrelated `sleep` PID into pids.json; orphan reaper must NEVER kill it.
            let mut bystander = std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap();
            let pids_path = state_dir.join(SERVERS_SUBDIR).join(PIDS_FILE_NAME);
            let mut entries = read_persisted_pids(&pids_path);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries.first().unwrap().pid, pid);
            entries.push(PersistedServerPid {
                pid: bystander.id(),
                codex_home: "/tmp/unrelated".to_owned(),
                token_path: None,
            });
            persist_pids_best_effort(Some(&state_dir), &entries);

            // Cold-start manager reaps only the validated orphan codex app-server.
            let cold = SharedCodexServerManager::new(SharedCodexServerConfig {
                state_dir: Some(state_dir.clone()),
                ..SharedCodexServerConfig::default()
            });
            assert_eq!(cold.reap_stale_orphans(), 1);
            assert!(
                !probe_tcp(addr, Duration::from_millis(100)),
                "reaped orphan server must no longer accept connections"
            );
            assert!(!token_file.exists());
            assert!(!pids_path.exists());
            assert!(
                matches!(bystander.try_wait(), Ok(None)),
                "unrelated bystander PID must not be signaled by orphan reaper"
            );
            bystander.kill().ok();
            bystander.wait().ok();

            fs::remove_dir_all(&root).ok();
        }

        #[test]
        fn shared_codex_server_drains_stderr_after_startup_without_sigpipe() {
            let root = std::env::temp_dir().join(format!(
                "krill-codex-srv-stderr-drain-{}",
                std::process::id()
            ));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let mock_bin = root.join("noisy-stderr-codex");
            // Restores default SIGPIPE handling and writes to stderr after binding TCP and on
            // every accepted connection (including >8 KiB) so dropping stderr's read end would
            // immediately kill the server with SIGPIPE/BrokenPipeError.
            write_exec(
                &mock_bin,
                r#"#!/usr/bin/env python3
import signal, socket, sys, time

signal.signal(signal.SIGPIPE, signal.SIG_DFL)

args = sys.argv[1:]
if args == ["app-server", "--help"]:
    print("Usage: codex app-server --listen <URL> --ws-auth <MODE> --ws-token-file <PATH>")
    sys.exit(0)

listen_url = None
i = 1
while i + 1 < len(args):
    if args[i] == "--listen":
        listen_url = args[i + 1]
        i += 2
    else:
        i += 1

host, port = listen_url.replace("ws://", "").split(":")
sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
sock.bind((host, int(port)))
sock.listen(16)
sock.settimeout(0.05)

stop = False
def handle(_signum, _frame):
    global stop
    stop = True
signal.signal(signal.SIGTERM, handle)

wrote_post_start = False
started = time.monotonic()
while not stop:
    if not wrote_post_start and time.monotonic() - started >= 0.05:
        sys.stderr.write(("post-startup stderr log line\n") * 400)
        sys.stderr.flush()
        wrote_post_start = True
    try:
        conn, _ = sock.accept()
        conn.close()
        sys.stderr.write("accepted connection\n")
        sys.stderr.flush()
    except socket.timeout:
        continue
sock.close()
sys.exit(0)
"#,
            );
            let state_dir = root.join("state");
            let home = root.join("home");
            fs::create_dir_all(&state_dir).unwrap();
            fs::create_dir_all(&home).unwrap();

            let mgr = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                state_dir: Some(state_dir),
                startup_timeout: Duration::from_secs(5),
                binary_override: Some(mock_bin),
                ..SharedCodexServerConfig::default()
            });

            let url = mgr
                .ensure_endpoint_for_account(&home, None, Instant::now())
                .expect("noisy stderr server should start");
            let addr: SocketAddr = url.strip_prefix("ws://").unwrap().parse().unwrap();

            // Wait past the 50ms post-startup stderr burst and trigger extra connection writes.
            std::thread::sleep(Duration::from_millis(120));
            assert!(
                probe_tcp(addr, Duration::from_millis(200)),
                "server must survive post-startup stderr writes without SIGPIPE/EPIPE"
            );
            assert!(
                probe_tcp(addr, Duration::from_millis(200)),
                "server must stay alive after repeated connection stderr writes"
            );
            let probe = mgr.probe_status(None);
            assert_eq!(probe.servers.len(), 1);
            assert!(probe.servers.first().unwrap().healthy);

            mgr.shutdown();
            fs::remove_dir_all(&root).ok();
        }

        #[test]
        fn handover_prune_preserves_handed_over_pid_across_new_spawns_and_shutdown_cleans_up() {
            let root = std::env::temp_dir().join(format!(
                "krill-codex-srv-handover-merge-{}",
                std::process::id()
            ));
            fs::remove_dir_all(&root).ok();
            fs::create_dir_all(&root).unwrap();
            let mock_bin = root.join("mock-codex");
            write_exec(&mock_bin, mock_codex_server_script());
            let state_dir = root.join("state");
            let home_a = root.join("home-a");
            let home_b = root.join("home-b");
            fs::create_dir_all(&state_dir).unwrap();
            fs::create_dir_all(&home_a).unwrap();
            fs::create_dir_all(&home_b).unwrap();

            // Old daemon starts server A, then detaches for upgrade handover.
            let mgr1 = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                state_dir: Some(state_dir.clone()),
                startup_timeout: Duration::from_secs(5),
                binary_override: Some(mock_bin.clone()),
                ..SharedCodexServerConfig::default()
            });
            let env_a = mgr1.endpoint_env_for_account(&home_a, None).unwrap();
            let url_a = env_a
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            let addr_a: SocketAddr = url_a.strip_prefix("ws://").unwrap().parse().unwrap();
            let token_a = PathBuf::from(
                env_a
                    .iter()
                    .find(|(k, _)| k == ENV_CODEX_APP_SERVER_TOKEN_FILE)
                    .map(|(_, v)| v.clone())
                    .unwrap(),
            );
            let pid_a = mgr1.probe_status(None).servers.first().unwrap().pid;
            mgr1.detach_for_handover();
            drop(mgr1);

            // New daemon inherits live sessions -> prunes dead PIDs while retaining live A.
            let mgr2 = SharedCodexServerManager::new(SharedCodexServerConfig {
                experimental_shared_codex_servers: true,
                state_dir: Some(state_dir.clone()),
                startup_timeout: Duration::from_secs(5),
                binary_override: Some(mock_bin),
                ..SharedCodexServerConfig::default()
            });
            mgr2.prune_dead_persisted_pids();

            // Starting server B must merge with handed-over server A in pids.json instead of erasing it.
            let env_b = mgr2.endpoint_env_for_account(&home_b, None).unwrap();
            let url_b = env_b
                .iter()
                .find(|(k, _)| k == ENV_CODEX_APP_SERVER_URL)
                .map(|(_, v)| v.clone())
                .unwrap();
            let addr_b: SocketAddr = url_b.strip_prefix("ws://").unwrap().parse().unwrap();
            let token_b = PathBuf::from(
                env_b
                    .iter()
                    .find(|(k, _)| k == ENV_CODEX_APP_SERVER_TOKEN_FILE)
                    .map(|(_, v)| v.clone())
                    .unwrap(),
            );
            let pid_b = mgr2.probe_status(None).servers.first().unwrap().pid;

            let pids_path = state_dir.join(SERVERS_SUBDIR).join(PIDS_FILE_NAME);
            let persisted = read_persisted_pids(&pids_path);
            let persisted_pids: BTreeSet<u32> = persisted.iter().map(|e| e.pid).collect();
            assert!(
                persisted_pids.contains(&pid_a) && persisted_pids.contains(&pid_b),
                "pids.json must preserve handed-over pid {pid_a} alongside new pid {pid_b}: {persisted:?}"
            );
            assert!(probe_tcp(addr_a, Duration::from_millis(200)));
            assert!(token_a.is_file());

            // Normal shutdown on mgr2 must terminate BOTH server B and handed-over server A,
            // and clean up both tokens and pids.json.
            mgr2.shutdown();
            assert!(
                !probe_tcp(addr_a, Duration::from_millis(100)),
                "shutdown must terminate handed-over server A"
            );
            assert!(
                !probe_tcp(addr_b, Duration::from_millis(100)),
                "shutdown must terminate newly spawned server B"
            );
            assert!(!token_a.exists(), "handed-over token A must be removed");
            assert!(!token_b.exists(), "new token B must be removed");
            assert!(!pids_path.exists(), "pids.json must be removed on shutdown");

            fs::remove_dir_all(&root).ok();
        }
    }
}
