//! Structured Bot Engine (`v0.5.23`): pure-`std` bidirectional Zero-PTY NDJSON / JSON-RPC stdio
//! drivers covering all 8 Krill Bot runtimes (`claude`, `codex`, `pi`, and ACP for `agy`,
//! `opencode`, `cursor`, `omp`, `grok`), bounded in-memory streaming preview, live model catalog
//! cache, persisted orphan-reaping PID book, and prioritized cross-provider transcript handoff.
//!
//! # Lock Ordering
//! Callers must NEVER hold `StructuredEngine::sessions` across child-process spawns, blocking
//! control RPCs, stdin writes, or process shutdown. Always clone the `Arc<dyn StructuredDriver>`
//! out of the map, release the lock, and then perform I/O.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod handoff;
pub mod pi;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, BufRead, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::agent_history::{
    ChatItem, ChatQuestionOption, ContextUsageSnapshot, MAX_CHAT_TEXT, MAX_TEXT,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::session::lock;

/// Maximum single NDJSON / JSON-RPC frame size read from a structured child's stdout (4 MiB).
pub const MAX_NDJSON_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum in-memory streaming preview bytes retained per channel (`text` / `reasoning`, 64 KiB).
pub const MAX_STREAM_PREVIEW_BYTES: usize = 64 * 1024;
/// Default timeout for interactive live control requests (`set_model`, `interrupt`, etc.).
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
/// Default timeout for startup `initialize` handshakes.
pub const INITIALIZE_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// Default graceful termination window when stopping a structured child process.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
/// Default TTL for cached live model catalogs returned by structured providers.
pub const DEFAULT_MODEL_CATALOG_TTL: Duration = Duration::from_mins(15);
/// Maximum cached provider/account model catalog slots.
const MAX_MODEL_CATALOG_ENTRIES: usize = 32;
/// Maximum stderr bytes retained per child for redacted diagnostics.
pub(crate) const MAX_STDERR_CAPTURE_BYTES: usize = 8 * 1024;
/// Subdirectory under `<state_dir>` for persisted structured bot PIDs.
const BOTS_SUBDIR: &str = "bots";
const STRUCTURED_PIDS_FILE: &str = "structured-pids.json";

/// Returns `true` when `agent_id` resolves to any of the 8 native Zero-PTY structured bot
/// runtimes (`claude`, `codex`, `agy`, `opencode`, `cursor`, `pi`, `omp`, `grok`).
#[must_use]
pub fn supports_structured_provider(agent_id: &str) -> bool {
    matches!(
        krill_proto::agent::canonical_id(agent_id),
        "claude" | "codex" | "agy" | "opencode" | "opencode2" | "cursor" | "pi" | "omp" | "grok"
    )
}

/// Pending interactive approval or user-dialog prompt emitted by a live structured driver.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredPendingPrompt {
    pub request_id: String,
    /// `"permission"` or `"question"`.
    pub kind: String,
    pub title: String,
    pub text: String,
    pub tool_name: String,
    #[serde(default)]
    pub options: Vec<ChatQuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
}

/// Model capability entry reported dynamically by a structured provider.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors independent provider model capability flags on the wire"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub supports_effort: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_effort_levels: Vec<String>,
    #[serde(default)]
    pub supports_fast_mode: bool,
    #[serde(default)]
    pub supports_auto_mode: bool,
    #[serde(default)]
    pub disabled: bool,
}

/// Context window usage snapshot reported by a structured turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredContextUsage {
    pub input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub output_tokens: u64,
    pub context_window_tokens: u64,
    pub model: String,
    pub captured_at_ms: u64,
}

impl StructuredContextUsage {
    /// Total tokens occupying the active context window.
    #[must_use]
    pub const fn used_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_creation_input_tokens)
            .saturating_add(self.cache_read_input_tokens)
    }

    /// Returns `true` when at least one non-zero token count was observed.
    #[must_use]
    pub const fn has_usage(&self) -> bool {
        self.used_tokens() > 0 || self.output_tokens > 0
    }

    /// Converts into `krill-proto`'s wire [`ContextUsageSnapshot`].
    #[must_use]
    pub fn to_proto(&self) -> ContextUsageSnapshot {
        ContextUsageSnapshot {
            input_tokens: self.input_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens,
            cache_read_input_tokens: self.cache_read_input_tokens,
            output_tokens: self.output_tokens,
            context_window_tokens: self.context_window_tokens,
            model: clamp_utf8_bytes(&self.model, MAX_TEXT),
            captured_at_ms: self.captured_at_ms,
        }
    }
}

/// Launch configuration for spawning a structured bot driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredLaunchConfig {
    pub session_id: SessionId,
    /// Canonical provider id (`"claude"` or `"codex"`).
    pub provider: String,
    /// Optional explicit executable path or command name override.
    pub binary: Option<PathBuf>,
    /// Working directory for the child process.
    pub cwd: PathBuf,
    /// Optional isolated account directory (`CLAUDE_CONFIG_DIR` or `CODEX_HOME`).
    /// For Claude, inherited `CLAUDE_CONFIG_DIR` is always scrubbed unless explicitly set here.
    pub account_home: Option<PathBuf>,
    /// Optional initial model identifier.
    pub model: Option<String>,
    /// Optional initial reasoning effort level.
    pub effort: Option<String>,
    /// Effective permission mode (`Manual` vs `Yolo`).
    pub permission: Permission,
    /// Optional provider-specific permission mode string override.
    pub permission_mode_override: Option<String>,
    /// Optional system / developer instructions injected at launch.
    pub append_system_prompt: Option<String>,
    /// Optional MCP config JSON file path (`--mcp-config` for Claude).
    pub mcp_config_path: Option<PathBuf>,
    /// Optional Codex `config` table overrides passed in `thread/start` / `thread/resume`.
    pub codex_config_overrides: BTreeMap<String, Value>,
    /// Optional ACP `mcpServers` entries passed in `session/new` / `session/resume` / `session/load`.
    pub acp_mcp_servers: Vec<Value>,
    /// Context boundary identifier (used for deterministic Claude `UUIDv4` generation).
    pub context_boundary_id: String,
    /// Optional existing provider-native session/thread id to resume.
    pub resume_native_id: Option<String>,
    /// Additional environment variables applied to the child process.
    pub extra_env: Vec<(String, String)>,
    /// Additional CLI arguments appended to the child process invocation.
    pub extra_args: Vec<String>,
    /// Optional `PATH` override used when resolving the provider binary.
    pub search_path: Option<OsString>,
    /// Optional timeout override for interactive control requests (default: 15s).
    pub control_timeout: Option<Duration>,
    /// Optional timeout override for startup initialization (default: 30s).
    pub initialize_timeout: Option<Duration>,
}

impl Default for StructuredLaunchConfig {
    fn default() -> Self {
        Self {
            session_id: SessionId(0),
            provider: String::new(),
            binary: None,
            cwd: PathBuf::new(),
            account_home: None,
            model: None,
            effort: None,
            permission: Permission::default(),
            permission_mode_override: None,
            append_system_prompt: None,
            mcp_config_path: None,
            codex_config_overrides: BTreeMap::new(),
            acp_mcp_servers: Vec::new(),
            context_boundary_id: String::new(),
            resume_native_id: None,
            extra_env: Vec::new(),
            extra_args: Vec::new(),
            search_path: None,
            control_timeout: None,
            initialize_timeout: None,
        }
    }
}

impl StructuredLaunchConfig {
    pub(crate) fn control_timeout(&self) -> Duration {
        self.control_timeout.unwrap_or(DEFAULT_CONTROL_TIMEOUT)
    }

    pub(crate) fn initialize_timeout(&self) -> Duration {
        self.initialize_timeout
            .unwrap_or(INITIALIZE_CONTROL_TIMEOUT)
    }
}

/// Outcome of submitting a user prompt to a live structured driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredSendOutcome {
    /// Prompt was accepted and dispatched to the child process.
    Accepted {
        turn_id: Option<String>,
        steered: bool,
    },
    /// Prompt was provably not written to the child process; safe to respawn and retry.
    ProvablyUnwritten { reason: String },
}

/// Outcome of applying a live model or reasoning effort change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveOptionApply {
    /// Applied immediately to the live driver with zero restart.
    Applied {
        model: Option<String>,
        effort: Option<String>,
    },
    /// Accepted and staged to take effect on the next turn with zero restart.
    DeferredToNextTurn {
        model: Option<String>,
        effort: Option<String>,
    },
    /// Rejected or unsupported by the running CLI binary; caller may gracefully fall back.
    Unsupported { reason: String },
}

/// Structured lifecycle, streaming, and journal events emitted by a [`StructuredDriver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredEvent {
    SessionInitialized {
        session_id: SessionId,
        provider: String,
        native_id: String,
        account_home: Option<PathBuf>,
        models: Vec<StructuredModelOption>,
        capabilities: Vec<String>,
    },
    StreamDelta {
        session_id: SessionId,
        turn_id: String,
        is_reasoning: bool,
        text_delta: String,
    },
    ItemCommitted {
        session_id: SessionId,
        item_key: String,
        turn_id: String,
        item: ChatItem,
    },
    PromptEchoObserved {
        session_id: SessionId,
        submission_id: String,
    },
    PermissionRequested {
        session_id: SessionId,
        req: StructuredPendingPrompt,
    },
    ContextUsage {
        session_id: SessionId,
        usage: StructuredContextUsage,
    },
    RateLimited {
        session_id: SessionId,
        reset_at_secs: Option<u64>,
        message: String,
    },
    TurnFinished {
        session_id: SessionId,
        turn_id: String,
        is_error: bool,
        error_text: Option<String>,
        leaf_uuid: Option<String>,
    },
    Exited {
        session_id: SessionId,
        exit_code: Option<i32>,
        unexpected: bool,
    },
}

/// Callback sink receiving [`StructuredEvent`]s from live structured drivers.
pub type EventSink = Arc<dyn Fn(StructuredEvent) + Send + Sync>;

/// Provider-agnostic runtime interface implemented by Claude (`stream-json`) and Codex
/// (`codex app-server`) drivers.
pub trait StructuredDriver: Send + Sync {
    fn provider(&self) -> &'static str;
    fn pid(&self) -> u32;
    fn native_session_id(&self) -> Option<String> {
        None
    }
    fn is_idle(&self) -> bool;
    fn send_prompt(
        &self,
        submission_id: &str,
        prompt: &str,
        steer: bool,
    ) -> io::Result<StructuredSendOutcome>;
    fn set_model(&self, model: &str) -> io::Result<LiveOptionApply>;
    fn set_effort(&self, effort: &str) -> io::Result<LiveOptionApply>;
    fn clear_model(&self) -> io::Result<LiveOptionApply> {
        Ok(LiveOptionApply::Unsupported {
            reason: "clearing model requires session recycle".to_owned(),
        })
    }
    fn clear_effort(&self) -> io::Result<LiveOptionApply> {
        Ok(LiveOptionApply::Unsupported {
            reason: "clearing effort requires session recycle".to_owned(),
        })
    }
    fn set_permission_mode(&self, mode: Permission) -> io::Result<()>;
    fn respond_prompt(
        &self,
        request_id: &str,
        approved: bool,
        answer: Option<&str>,
        options: &[String],
    ) -> io::Result<()>;
    fn interrupt(&self) -> io::Result<()>;
    fn shutdown(&self, timeout: Duration);
}

/// Read-only snapshot of an active turn's in-memory streaming preview buffers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveTurnStreamSnapshot {
    pub turn_id: String,
    pub text: String,
    pub reasoning: String,
    pub text_truncated: bool,
    pub reasoning_truncated: bool,
}

/// Bounded UTF-8-safe in-memory streaming buffer for live `text` and `reasoning` deltas.
///
/// Guarantees zero disk writes per token and strict per-channel byte caps (64 KiB default)
/// without ever splitting multi-byte UTF-8 codepoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTurnStream {
    turn_id: String,
    text: String,
    reasoning: String,
    text_truncated: bool,
    reasoning_truncated: bool,
    max_bytes: usize,
}

impl Default for ActiveTurnStream {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveTurnStream {
    /// Creates an empty buffer bounded at [`MAX_STREAM_PREVIEW_BYTES`] (64 KiB) per channel.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_bytes(MAX_STREAM_PREVIEW_BYTES)
    }

    /// Creates an empty buffer with an explicit per-channel UTF-8 byte cap.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            turn_id: String::new(),
            text: String::new(),
            reasoning: String::new(),
            text_truncated: false,
            reasoning_truncated: false,
            max_bytes,
        }
    }

    /// Appends a streaming delta into either the `reasoning` or `text` buffer without exceeding
    /// `max_bytes` or splitting a UTF-8 codepoint.
    pub fn push_delta(&mut self, turn_id: &str, is_reasoning: bool, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if !turn_id.is_empty() && !self.turn_id.is_empty() && self.turn_id != turn_id {
            self.clear();
        }
        if self.turn_id.is_empty() && !turn_id.is_empty() {
            self.turn_id.push_str(turn_id);
        }
        let (target, truncated) = if is_reasoning {
            (&mut self.reasoning, &mut self.reasoning_truncated)
        } else {
            (&mut self.text, &mut self.text_truncated)
        };
        if *truncated {
            return;
        }
        let remaining = self.max_bytes.saturating_sub(target.len());
        if remaining == 0 {
            *truncated = true;
            return;
        }
        if delta.len() <= remaining {
            target.push_str(delta);
        } else {
            let cut = floor_char_boundary(delta, remaining);
            if let Some(prefix) = delta.get(..cut) {
                target.push_str(prefix);
            }
            *truncated = true;
        }
    }

    /// Clears both buffers and releases heap capacity back to the allocator.
    pub fn clear(&mut self) {
        self.turn_id.clear();
        self.turn_id.shrink_to(0);
        self.text.clear();
        self.text.shrink_to(0);
        self.reasoning.clear();
        self.reasoning.shrink_to(0);
        self.text_truncated = false;
        self.reasoning_truncated = false;
    }

    #[must_use]
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn reasoning(&self) -> &str {
        &self.reasoning
    }

    #[must_use]
    pub const fn text_truncated(&self) -> bool {
        self.text_truncated
    }

    #[must_use]
    pub const fn reasoning_truncated(&self) -> bool {
        self.reasoning_truncated
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.reasoning.is_empty()
    }

    #[must_use]
    pub fn snapshot(&self) -> ActiveTurnStreamSnapshot {
        ActiveTurnStreamSnapshot {
            turn_id: self.turn_id.clone(),
            text: self.text.clone(),
            reasoning: self.reasoning.clone(),
            text_truncated: self.text_truncated,
            reasoning_truncated: self.reasoning_truncated,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedModelEntry {
    models: Vec<StructuredModelOption>,
    captured_at: Instant,
    updated_at_ms: u64,
}

/// Bounded in-memory cache for live model catalogs discovered during structured handshakes.
#[derive(Debug)]
pub struct LiveModelCatalogCache {
    ttl: Duration,
    entries: BTreeMap<(String, String), CachedModelEntry>,
}

impl Default for LiveModelCatalogCache {
    fn default() -> Self {
        Self::new(DEFAULT_MODEL_CATALOG_TTL)
    }
}

impl LiveModelCatalogCache {
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: BTreeMap::new(),
        }
    }

    fn is_host_default_account_home(provider_canon: &str, home: &Path, path: &Path) -> bool {
        match provider_canon {
            "claude" => path == home.join(".claude"),
            "codex" => path == home.join(".codex"),
            "agy" => path == home.join(".gemini") || path == home.join(".gemini/antigravity-cli"),
            "opencode" | "opencode2" => path == home.join(".config/opencode"),
            "pi" | "omp" => path == home.join(".pi/agent"),
            _ => false,
        }
    }

    fn cache_key(provider: &str, account_home: Option<&Path>) -> (String, String) {
        let canon = krill_proto::agent::canonical_id(provider).to_owned();
        let home = match account_home.filter(|p| !p.as_os_str().is_empty()) {
            None => String::new(),
            Some(path) => {
                if krill_proto::os::home_dir().is_some_and(|os_home| {
                    Self::is_host_default_account_home(&canon, &os_home, path)
                }) {
                    String::new()
                } else {
                    path.to_string_lossy().into_owned()
                }
            }
        };
        (canon, home)
    }

    /// Inserts or refreshes a provider's live model catalog.
    pub fn update(
        &mut self,
        provider: &str,
        account_home: Option<&Path>,
        models: Vec<StructuredModelOption>,
    ) {
        if models.is_empty() {
            return;
        }
        let key = Self::cache_key(provider, account_home);
        if self.entries.len() >= MAX_MODEL_CATALOG_ENTRIES
            && !self.entries.contains_key(&key)
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.captured_at)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(
            key,
            CachedModelEntry {
                models,
                captured_at: Instant::now(),
                updated_at_ms: now_ms(),
            },
        );
    }

    /// Returns cached models when present and within TTL.
    #[must_use]
    pub fn get(
        &self,
        provider: &str,
        account_home: Option<&Path>,
    ) -> Option<Vec<StructuredModelOption>> {
        let key = Self::cache_key(provider, account_home);
        let entry = self.entries.get(&key)?;
        if entry.captured_at.elapsed() <= self.ttl {
            Some(entry.models.clone())
        } else {
            None
        }
    }

    /// Returns the last update timestamp in epoch ms for `(provider, account_home)`.
    #[must_use]
    pub fn updated_at_ms(&self, provider: &str, account_home: Option<&Path>) -> Option<u64> {
        let key = Self::cache_key(provider, account_home);
        let entry = self.entries.get(&key)?;
        (entry.captured_at.elapsed() <= self.ttl).then_some(entry.updated_at_ms)
    }

    /// Evicts a specific provider/account slot.
    pub fn invalidate(&mut self, provider: &str, account_home: Option<&Path>) {
        let key = Self::cache_key(provider, account_home);
        self.entries.remove(&key);
    }
}

/// One persisted structured child process record stored in `<state_dir>/bots/structured-pids.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedStructuredPid {
    pub session_id: u64,
    pub provider: String,
    pub pid: u32,
    /// Process start timestamp in microseconds (guards against PID reuse before reaping).
    #[serde(default)]
    pub start_us: u64,
    #[serde(default)]
    pub started_at_ms: u64,
}

/// Persists active structured child PIDs under `<state_dir>/bots/structured-pids.json` and safely
/// reaps stale orphans left behind after a daemon crash (`kill -9`).
#[derive(Debug)]
pub struct StructuredPidBook {
    state_dir: Option<PathBuf>,
    entries: Mutex<BTreeMap<SessionId, PersistedStructuredPid>>,
}

impl StructuredPidBook {
    /// Creates a lazy PID book rooted at `<state_dir>/bots/structured-pids.json` (zero disk I/O).
    #[must_use]
    pub fn new(state_dir: Option<PathBuf>) -> Self {
        Self {
            state_dir,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Path to `<state_dir>/bots/structured-pids.json`, if a state dir was configured.
    #[must_use]
    pub fn pids_path(&self) -> Option<PathBuf> {
        self.state_dir
            .as_deref()
            .map(|dir| dir.join(BOTS_SUBDIR).join(STRUCTURED_PIDS_FILE))
    }

    /// Records a newly spawned structured child process and flushes the PID book atomically.
    pub fn record(&self, session_id: SessionId, provider: &str, pid: u32) {
        if pid == 0 {
            return;
        }
        let start_us = crate::sys::start_us(pid).unwrap_or(0);
        let entry = PersistedStructuredPid {
            session_id: session_id.0,
            provider: provider.to_owned(),
            pid,
            start_us,
            started_at_ms: now_ms(),
        };
        let snapshot = {
            let mut map = lock(&self.entries);
            map.insert(session_id, entry);
            map.values().cloned().collect::<Vec<_>>()
        };
        self.persist_best_effort(&snapshot);
    }

    /// Removes a stopped structured session and updates the PID book on disk.
    pub fn remove(&self, session_id: SessionId) {
        let snapshot = {
            let mut map = lock(&self.entries);
            if map.remove(&session_id).is_none() {
                return;
            }
            map.values().cloned().collect::<Vec<_>>()
        };
        self.persist_best_effort(&snapshot);
    }

    /// Returns a copy of currently tracked PIDs.
    #[must_use]
    pub fn snapshot(&self) -> Vec<PersistedStructuredPid> {
        lock(&self.entries).values().cloned().collect()
    }

    /// Validates and terminates stale orphan structured processes recorded on disk from a prior
    /// daemon run. Never signals unrelated processes whose PIDs were recycled.
    ///
    /// Returns the list of reaped orphan entries.
    pub fn reap_stale_orphans(&self) -> Vec<PersistedStructuredPid> {
        self.reap_stale_orphans_with(is_managed_structured_pid, terminate_orphan_pid)
    }

    pub(crate) fn reap_stale_orphans_with(
        &self,
        is_managed: impl Fn(&PersistedStructuredPid) -> bool,
        terminate: impl Fn(u32),
    ) -> Vec<PersistedStructuredPid> {
        let Some(path) = self.pids_path() else {
            return Vec::new();
        };
        let persisted = read_persisted_structured_pids(&path);
        if persisted.is_empty() {
            fs::remove_file(&path).ok();
            return Vec::new();
        }
        let live_owned: Vec<u32> = lock(&self.entries).values().map(|e| e.pid).collect();
        let mut reaped = Vec::new();
        for entry in persisted {
            if live_owned.contains(&entry.pid) {
                continue;
            }
            if is_managed(&entry) {
                terminate(entry.pid);
                tracing::info!(
                    session = entry.session_id,
                    provider = entry.provider.as_str(),
                    pid = entry.pid,
                    "reaped stale orphan structured bot child"
                );
                reaped.push(entry);
            }
        }
        let remaining = self.snapshot();
        self.persist_best_effort(&remaining);
        reaped
    }

    fn persist_best_effort(&self, entries: &[PersistedStructuredPid]) {
        let Some(path) = self.pids_path() else {
            return;
        };
        if entries.is_empty() {
            fs::remove_file(&path).ok();
            return;
        }
        if let Some(parent) = path.parent()
            && let Ok(meta) = fs::symlink_metadata(parent)
            && (meta.file_type().is_symlink() || !meta.file_type().is_dir())
        {
            return;
        }
        if let Ok(meta) = fs::symlink_metadata(&path)
            && (meta.file_type().is_symlink() || !meta.file_type().is_file())
        {
            return;
        }
        let Ok(bytes) = serde_json::to_vec_pretty(entries) else {
            return;
        };
        if let Err(err) = krill_proto::os::write_atomic_0600(&path, &bytes) {
            tracing::warn!(
                kind = ?err.kind(),
                "failed to persist structured bot PID book"
            );
        }
    }
}

fn read_persisted_structured_pids(path: &Path) -> Vec<PersistedStructuredPid> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Vec::new();
    }
    let Ok(raw) = fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&raw).unwrap_or_default()
}

/// Checks whether a persisted PID still belongs to the exact structured child process we spawned.
pub(crate) fn is_managed_structured_pid(entry: &PersistedStructuredPid) -> bool {
    if entry.pid == 0 || entry.pid == std::process::id() {
        return false;
    }
    if entry.start_us != 0 {
        match crate::sys::start_us(entry.pid) {
            Ok(actual) if actual == entry.start_us => {}
            _ => return false,
        }
    }
    #[cfg(unix)]
    {
        let Ok(args) = crate::sys::process_args(entry.pid) else {
            return false;
        };
        let provider = krill_proto::agent::canonical_id(&entry.provider);
        match provider {
            "claude" => {
                let has_stream_json = args.iter().any(|a| a == "stream-json");
                let has_input_fmt = args.iter().any(|a| a == "--input-format");
                has_stream_json && has_input_fmt
            }
            "codex" => args.iter().any(|a| a == "app-server"),
            "pi" => args.iter().any(|a| a == "--mode") && args.iter().any(|a| a == "rpc"),
            "agy" | "opencode" | "opencode2" | "cursor" | "omp" => args.iter().any(|a| a == "acp"),
            "grok" => args.iter().any(|a| a == "agent") && args.iter().any(|a| a == "stdio"),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        let Ok(name) = crate::sys::process_name(entry.pid) else {
            return false;
        };
        let lower = name.to_ascii_lowercase();
        let provider = krill_proto::agent::canonical_id(&entry.provider);
        match provider {
            "claude" => lower == "claude" || lower == "node" || lower == "cmd",
            "codex" => {
                lower == "codex" || lower.starts_with("codex-") || lower == "node" || lower == "cmd"
            }
            "agy" => {
                lower == "agy" || lower == "antigravity-cli" || lower == "node" || lower == "cmd"
            }
            "opencode" | "opencode2" => {
                lower == "opencode" || lower == "opencode2" || lower == "node" || lower == "cmd"
            }
            "cursor" => {
                lower == "cursor-agent" || lower == "cursor" || lower == "node" || lower == "cmd"
            }
            "pi" => lower == "pi" || lower == "node" || lower == "cmd",
            "omp" => lower == "omp" || lower == "bun" || lower == "node" || lower == "cmd",
            "grok" => {
                lower == "grok" || lower.starts_with("grok-") || lower == "node" || lower == "cmd"
            }
            _ => false,
        }
    }
}

/// Cross-platform best-effort termination of a verified orphan structured child PID.
pub(crate) fn terminate_orphan_pid(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    #[cfg(unix)]
    if let Some(rpid) = rustix::process::Pid::from_raw(pid.cast_signed()) {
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
    #[cfg(windows)]
    {
        if let Ok(mut task) = krill_proto::os::background_command("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let deadline = Instant::now() + Duration::from_secs(3);
            while matches!(task.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            task.kill().ok();
            task.wait().ok();
        }
    }
}

/// Outcome of reading one bounded newline-delimited frame from a child stdout pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedLine {
    /// Complete line read into `buf` (with trailing `\n` and `\r` removed).
    Line,
    /// Clean EOF reached before reading any bytes.
    Eof,
    /// Line exceeded `max_bytes`; remainder through the next newline was discarded safely.
    Oversized,
}

/// Reads a single newline-delimited line up to `max_bytes` bytes into `buf`.
///
/// Reuses the bounded `BufRead::take` pattern from `krill_proto::hook_install::codex` while
/// draining any oversized remainder so the NDJSON stream remains synchronized on subsequent frames.
pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<BoundedLine> {
    buf.clear();
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let read = reader.by_ref().take(limit).read_until(b'\n', buf)?;
    if read == 0 {
        return Ok(BoundedLine::Eof);
    }
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
        return Ok(BoundedLine::Line);
    }
    if buf.len() < max_bytes {
        // Final line before EOF without a trailing newline.
        if buf.ends_with(b"\r") {
            buf.pop();
        }
        return Ok(BoundedLine::Line);
    }
    // Line exceeded `max_bytes`: discard bytes until the next `\n` or EOF without growing heap.
    buf.clear();
    let mut discard = [0u8; 4096];
    loop {
        let filled = reader.fill_buf()?;
        if filled.is_empty() {
            break;
        }
        if let Some(pos) = filled.iter().position(|&b| b == b'\n') {
            reader.consume(pos.saturating_add(1));
            break;
        }
        let n = filled.len().min(discard.len());
        if let Some(src) = filled.get(..n)
            && let Some(dst) = discard.get_mut(..n)
        {
            dst.copy_from_slice(src);
        }
        reader.consume(n);
    }
    Ok(BoundedLine::Oversized)
}

/// Resolves a provider executable using `search_path` (augmenting standard user install folders on
/// Windows) and builds a background [`std::process::Command`] with hidden console window.
#[cfg_attr(
    not(windows),
    expect(
        clippy::unnecessary_wraps,
        reason = "Windows binary resolution returns NotFound when executable is absent from PATH"
    )
)]
pub(crate) fn prepare_background_command(
    default_binary: &str,
    explicit_binary: Option<&Path>,
    search_path: Option<&OsStr>,
) -> io::Result<(std::process::Command, Option<OsString>)> {
    #[cfg(windows)]
    let effective_path = {
        let inherited = std::env::var_os("PATH");
        krill_proto::os::augment_windows_path(search_path.or(inherited.as_deref()))
    };
    #[cfg(not(windows))]
    let effective_path = {
        search_path.map(OsStr::to_owned).or_else(|| {
            let login = crate::shell::login_path();
            if login.is_empty() {
                std::env::var_os("PATH")
            } else {
                use krill_proto::os::ffi::OsStrExt as _;
                Some(OsStr::from_bytes(login).to_owned())
            }
        })
    };

    let program: PathBuf = if let Some(bin) = explicit_binary {
        bin.to_path_buf()
    } else {
        #[cfg(windows)]
        {
            effective_path
                .as_deref()
                .and_then(|p| krill_proto::agent::which(default_binary, p))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("{default_binary} executable not found in PATH"),
                    )
                })?
        }
        #[cfg(not(windows))]
        {
            effective_path
                .as_deref()
                .and_then(|p| krill_proto::agent::which(default_binary, p))
                .unwrap_or_else(|| PathBuf::from(default_binary))
        }
    };

    let mut cmd = krill_proto::os::background_command(&program);
    if let Some(path) = effective_path.as_deref() {
        cmd.env("PATH", path);
    }
    Ok((cmd, effective_path))
}

/// Spawns a prepared background command with piped stdin/stdout/stderr inside its own process group
/// (Unix) or Job Object (Windows) via [`crate::child::spawn`].
pub(crate) fn spawn_structured_process(
    cmd: &mut std::process::Command,
) -> io::Result<crate::child::Process> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::child::spawn(crate::child::own_group(cmd))
}

/// Spawns a lightweight background thread draining a child's `stderr` pipe into a bounded 8 KiB
/// capture buffer so the child never deadlocks on a full stderr pipe.
pub(crate) fn spawn_stderr_drain(
    thread_name: String,
    mut pipe: impl io::Read + Send + 'static,
) -> Arc<Mutex<Vec<u8>>> {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let buf = Arc::clone(&captured);
    std::thread::Builder::new()
        .name(thread_name)
        .stack_size(256 * 1024)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            let mut chunk = [0u8; 2048];
            let mut total = 0usize;
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if total < MAX_STDERR_CAPTURE_BYTES {
                            let rem = MAX_STDERR_CAPTURE_BYTES.saturating_sub(total);
                            let take = rem.min(n);
                            if let Some(slice) = chunk.get(..take) {
                                lock(&buf).extend_from_slice(slice);
                                total = total.saturating_add(take);
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
        .ok();
    captured
}

struct ManagedSession {
    driver_id: u64,
    driver: Arc<dyn StructuredDriver>,
    provider: String,
    account_home: Option<PathBuf>,
    active_stream: ActiveTurnStream,
    pending_prompt: Option<StructuredPendingPrompt>,
    last_usage: Option<StructuredContextUsage>,
    last_activity: Instant,
}

#[derive(Default)]
struct EngineState {
    sessions: HashMap<SessionId, ManagedSession>,
    latest_driver_ids: HashMap<SessionId, u64>,
}

/// Session-scoped coordinator managing live [`StructuredDriver`] instances, bounded streaming
/// previews, live model catalogs, and persisted child PIDs.
///
/// Strictly lazy: [`StructuredEngine::new`] spawns zero threads and performs zero disk I/O.
pub struct StructuredEngine {
    state: Mutex<EngineState>,
    next_driver_id: AtomicU64,
    model_cache: Mutex<LiveModelCatalogCache>,
    pid_book: Arc<StructuredPidBook>,
    event_sink: Mutex<Option<EventSink>>,
}

impl fmt::Debug for StructuredEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = lock(&self.state).sessions.len();
        f.debug_struct("StructuredEngine")
            .field("live_sessions", &count)
            .field("pid_book", &self.pid_book)
            .finish_non_exhaustive()
    }
}

impl StructuredEngine {
    /// Creates a strictly-lazy [`StructuredEngine`] rooted at `state_dir`.
    #[must_use]
    pub fn new(state_dir: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(EngineState::default()),
            next_driver_id: AtomicU64::new(1),
            model_cache: Mutex::new(LiveModelCatalogCache::default()),
            pid_book: Arc::new(StructuredPidBook::new(state_dir)),
            event_sink: Mutex::new(None),
        })
    }

    /// Allocates a monotonically increasing generation ID for a driver instance.
    #[must_use]
    pub fn allocate_driver_id(&self) -> u64 {
        self.next_driver_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Registers a downstream callback receiving every [`StructuredEvent`] after the engine
    /// updates its internal streaming buffers, pending prompts, and model catalog cache.
    pub fn set_event_sink(&self, sink: EventSink) {
        *lock(&self.event_sink) = Some(sink);
    }

    /// Access to the underlying [`StructuredPidBook`].
    #[must_use]
    pub fn pid_book(&self) -> &Arc<StructuredPidBook> {
        &self.pid_book
    }

    /// Reaps any stale orphan structured child processes persisted from a previous daemon run.
    pub fn reap_stale_orphans(&self) -> Vec<PersistedStructuredPid> {
        self.pid_book.reap_stale_orphans()
    }

    /// Boot-time alias for [`Self::reap_stale_orphans`].
    pub fn reap_orphans_on_boot(&self) -> Vec<PersistedStructuredPid> {
        self.reap_stale_orphans()
    }

    /// Creates an [`EventSink`] wired to update this engine's internal state for `session_id`
    /// and forward every event to the configured downstream sink.
    #[must_use]
    pub fn session_event_sink(
        self: &Arc<Self>,
        session_id: SessionId,
        provider: String,
        account_home: Option<PathBuf>,
    ) -> EventSink {
        self.session_event_sink_inner(session_id, None, provider, account_home)
    }

    /// Creates a driver-generation-tagged [`EventSink`] so events emitted by a displaced older
    /// driver are ignored instead of removing or mutating a newer live driver for `session_id`.
    #[must_use]
    pub fn session_event_sink_for_driver(
        self: &Arc<Self>,
        session_id: SessionId,
        driver_id: u64,
        provider: String,
        account_home: Option<PathBuf>,
    ) -> EventSink {
        self.session_event_sink_inner(session_id, Some(driver_id), provider, account_home)
    }

    fn session_event_sink_inner(
        self: &Arc<Self>,
        session_id: SessionId,
        driver_id: Option<u64>,
        provider: String,
        account_home: Option<PathBuf>,
    ) -> EventSink {
        let weak = Arc::downgrade(self);
        Arc::new(move |event: StructuredEvent| {
            if let Some(engine) = weak.upgrade() {
                if !engine.handle_driver_event(
                    session_id,
                    driver_id,
                    &provider,
                    account_home.as_deref(),
                    &event,
                ) {
                    return;
                }
                let downstream = lock(&engine.event_sink).clone();
                if let Some(sink) = downstream {
                    sink(event);
                }
            }
        })
    }

    /// Spawns and initializes a structured driver for `cfg` (`"claude"` or `"codex"`), replacing
    /// any previously live driver for the same `SessionId` without holding locks across I/O.
    pub fn start_session(
        self: &Arc<Self>,
        cfg: &StructuredLaunchConfig,
    ) -> io::Result<Arc<dyn StructuredDriver>> {
        let canon = krill_proto::agent::canonical_id(&cfg.provider).to_owned();
        if !supports_structured_provider(&canon) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported structured provider: {}", cfg.provider),
            ));
        }
        let sid = cfg.session_id;
        let account_home = cfg.account_home.clone();
        let driver_id = self.allocate_driver_id();
        let sink =
            self.session_event_sink_for_driver(sid, driver_id, canon.clone(), account_home.clone());

        let driver: Arc<dyn StructuredDriver> = match canon.as_str() {
            "claude" => Arc::new(claude::ClaudeStreamDriver::spawn(cfg, sink)?),
            "codex" => Arc::new(codex::CodexAppServerDriver::spawn(cfg, sink)?),
            "pi" => Arc::new(pi::PiRpcDriver::spawn(cfg, sink)?),
            "agy" | "opencode" | "opencode2" | "cursor" | "omp" | "grok" => {
                Arc::new(acp::AcpDriver::spawn(cfg, sink)?)
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("unsupported structured provider: {canon}"),
                ));
            }
        };

        self.attach_driver_with_id(sid, driver_id, &canon, account_home, Arc::clone(&driver));
        Ok(driver)
    }

    /// Attaches an already-constructed [`StructuredDriver`] under `session_id`, shutting down any
    /// displaced driver cleanly outside locks.
    pub fn attach_driver(
        &self,
        session_id: SessionId,
        provider: &str,
        account_home: Option<PathBuf>,
        driver: Arc<dyn StructuredDriver>,
    ) {
        let driver_id = self.allocate_driver_id();
        self.attach_driver_with_id(session_id, driver_id, provider, account_home, driver);
    }

    /// Attaches an already-constructed [`StructuredDriver`] under `session_id` with an explicit
    /// `driver_id` matching [`Self::session_event_sink_for_driver`], shutting down any displaced
    /// driver cleanly outside locks.
    pub fn attach_driver_with_id(
        &self,
        session_id: SessionId,
        driver_id: u64,
        provider: &str,
        account_home: Option<PathBuf>,
        driver: Arc<dyn StructuredDriver>,
    ) {
        let pid = driver.pid();
        let displaced = {
            let mut st = lock(&self.state);
            st.latest_driver_ids.insert(session_id, driver_id);
            st.sessions.insert(
                session_id,
                ManagedSession {
                    driver_id,
                    driver,
                    provider: provider.to_owned(),
                    account_home,
                    active_stream: ActiveTurnStream::new(),
                    pending_prompt: None,
                    last_usage: None,
                    last_activity: Instant::now(),
                },
            )
        };
        if pid != 0 {
            self.pid_book.record(session_id, provider, pid);
        }
        if let Some(old) = displaced {
            old.driver.shutdown(DEFAULT_SHUTDOWN_TIMEOUT);
        }
    }

    /// Returns the live driver for `session_id`, if any.
    #[must_use]
    pub fn driver(&self, session_id: SessionId) -> Option<Arc<dyn StructuredDriver>> {
        lock(&self.state)
            .sessions
            .get(&session_id)
            .map(|entry| Arc::clone(&entry.driver))
    }

    /// Returns the provider id of the currently attached live driver for `session_id`, if any.
    #[must_use]
    pub fn session_provider(&self, session_id: SessionId) -> Option<String> {
        lock(&self.state)
            .sessions
            .get(&session_id)
            .map(|entry| entry.provider.clone())
    }

    /// Returns the isolated account home configured for the live driver on `session_id`, if any.
    #[must_use]
    pub fn session_account_home(&self, session_id: SessionId) -> Option<PathBuf> {
        lock(&self.state)
            .sessions
            .get(&session_id)
            .and_then(|entry| entry.account_home.clone())
    }

    /// Returns `true` when `session_id` currently has a live structured driver attached.
    #[must_use]
    pub fn has_live_session(&self, session_id: SessionId) -> bool {
        lock(&self.state).sessions.contains_key(&session_id)
    }

    /// Returns all currently live structured [`SessionId`]s.
    #[must_use]
    pub fn live_session_ids(&self) -> Vec<SessionId> {
        lock(&self.state).sessions.keys().copied().collect()
    }

    #[cfg(test)]
    pub(crate) fn latest_driver_id_count(&self) -> usize {
        lock(&self.state).latest_driver_ids.len()
    }

    /// Cheap order-independent in-memory fingerprint of live structured session state
    /// (drivers, idle status, pending prompts, active streaming lengths, usage) for pre-ETag cache checks.
    #[must_use]
    pub(crate) fn live_state_fingerprint(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let st = lock(&self.state);
        let mut xor_acc = 0u64;
        let mut sum_acc = 0u64;
        for (&sid, entry) in &st.sessions {
            let mut eh = std::collections::hash_map::DefaultHasher::new();
            sid.0.hash(&mut eh);
            entry.driver_id.hash(&mut eh);
            entry.provider.hash(&mut eh);
            entry.driver.is_idle().hash(&mut eh);
            entry.pending_prompt.is_some().hash(&mut eh);
            entry.active_stream.text().len().hash(&mut eh);
            entry.active_stream.reasoning().len().hash(&mut eh);
            if let Some(u) = &entry.last_usage {
                u.input_tokens.hash(&mut eh);
                u.output_tokens.hash(&mut eh);
                u.cache_read_input_tokens.hash(&mut eh);
            }
            let v = eh.finish();
            xor_acc ^= v;
            sum_acc = sum_acc.wrapping_add(v);
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        st.sessions.len().hash(&mut h);
        xor_acc.hash(&mut h);
        sum_acc.hash(&mut h);
        h.finish()
    }

    /// Returns `true` when `session_id` has no live driver OR its driver is idle with no pending
    /// interactive prompt.
    #[must_use]
    pub fn is_idle(&self, session_id: SessionId) -> bool {
        let Some((driver, has_prompt)) = lock(&self.state)
            .sessions
            .get(&session_id)
            .map(|entry| (Arc::clone(&entry.driver), entry.pending_prompt.is_some()))
        else {
            return true;
        };
        !has_prompt && driver.is_idle()
    }

    /// Returns the current bounded streaming preview snapshot for `session_id`.
    #[must_use]
    pub fn active_stream(&self, session_id: SessionId) -> Option<ActiveTurnStreamSnapshot> {
        lock(&self.state)
            .sessions
            .get(&session_id)
            .map(|entry| entry.active_stream.snapshot())
    }

    /// Returns the currently pending interactive approval/question prompt for `session_id`.
    #[must_use]
    pub fn pending_prompt(&self, session_id: SessionId) -> Option<StructuredPendingPrompt> {
        lock(&self.state)
            .sessions
            .get(&session_id)
            .and_then(|entry| entry.pending_prompt.clone())
    }

    /// Clears a resolved pending prompt for `session_id` (matching `request_id`).
    pub fn clear_pending_prompt(&self, session_id: SessionId, request_id: &str) {
        let mut st = lock(&self.state);
        if let Some(entry) = st.sessions.get_mut(&session_id)
            && entry
                .pending_prompt
                .as_ref()
                .is_some_and(|req| req.request_id == request_id)
        {
            entry.pending_prompt = None;
            entry.last_activity = Instant::now();
        }
    }

    /// Returns the most recently observed context usage snapshot for `session_id`.
    #[must_use]
    pub fn last_context_usage(&self, session_id: SessionId) -> Option<StructuredContextUsage> {
        lock(&self.state)
            .sessions
            .get(&session_id)
            .and_then(|entry| entry.last_usage.clone())
    }

    /// Returns cached live models for `(provider, account_home)`, if still fresh.
    #[must_use]
    pub fn cached_models(
        &self,
        provider: &str,
        account_home: Option<&Path>,
    ) -> Option<Vec<StructuredModelOption>> {
        lock(&self.model_cache).get(provider, account_home)
    }

    /// Sends a user prompt via the live driver for `session_id` without holding `sessions` across I/O.
    pub fn send_prompt(
        &self,
        session_id: SessionId,
        submission_id: &str,
        prompt: &str,
        steer: bool,
    ) -> io::Result<StructuredSendOutcome> {
        let driver = self.driver(session_id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "no live structured driver for session",
            )
        })?;
        {
            let mut st = lock(&self.state);
            if let Some(entry) = st.sessions.get_mut(&session_id) {
                // A message that joins a running turn leaves that turn's preview alone.
                if !steer && driver.is_idle() {
                    entry.active_stream.clear();
                }
                entry.last_activity = Instant::now();
            }
        }
        driver.send_prompt(submission_id, prompt, steer)
    }

    /// Responds to a pending permission/question prompt for `session_id` and clears it locally.
    pub fn respond_prompt(
        &self,
        session_id: SessionId,
        request_id: &str,
        approved: bool,
        answer: Option<&str>,
        options: &[String],
    ) -> io::Result<()> {
        let driver = self.driver(session_id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "no live structured driver for session",
            )
        })?;
        let res = driver.respond_prompt(request_id, approved, answer, options);
        if res.is_ok() {
            self.clear_pending_prompt(session_id, request_id);
        }
        res
    }

    /// Evicts and gracefully shuts down all idle structured drivers that have been inactive for
    /// at least `idle_after` and have no pending prompt.
    pub fn evict_idle(&self, idle_after: Duration) -> Vec<SessionId> {
        self.evict_idle_if(idle_after, |_| true)
    }

    /// Evicts and gracefully shuts down idle structured drivers inactive for at least `idle_after`,
    /// with no pending prompt, and approved by `allow(session_id)` (checked outside `sessions`).
    pub fn evict_idle_if(
        &self,
        idle_after: Duration,
        mut allow: impl FnMut(SessionId) -> bool,
    ) -> Vec<SessionId> {
        let candidates: Vec<(SessionId, Arc<dyn StructuredDriver>)> = {
            let st = lock(&self.state);
            st.sessions
                .iter()
                .filter(|(_, entry)| {
                    entry.pending_prompt.is_none() && entry.last_activity.elapsed() >= idle_after
                })
                .map(|(sid, entry)| (*sid, Arc::clone(&entry.driver)))
                .collect()
        };

        let mut evicted = Vec::new();
        for (sid, driver) in candidates {
            if !driver.is_idle() || !allow(sid) {
                continue;
            }
            // Re-check under lock after confirming idleness outside the lock.
            let removed = {
                let mut st = lock(&self.state);
                let still_eligible = st.sessions.get(&sid).is_some_and(|entry| {
                    Arc::ptr_eq(&entry.driver, &driver)
                        && entry.pending_prompt.is_none()
                        && entry.last_activity.elapsed() >= idle_after
                });
                if still_eligible {
                    st.latest_driver_ids.remove(&sid);
                    st.sessions.remove(&sid)
                } else {
                    None
                }
            };
            if let Some(entry) = removed {
                self.pid_book.remove(sid);
                entry.driver.shutdown(DEFAULT_SHUTDOWN_TIMEOUT);
                evicted.push(sid);
            }
        }
        evicted
    }

    /// Stops and removes the live driver for `session_id`, if present.
    pub fn stop_session(&self, session_id: SessionId, timeout: Duration) -> bool {
        let removed = {
            let mut st = lock(&self.state);
            st.latest_driver_ids.remove(&session_id);
            st.sessions.remove(&session_id)
        };
        if let Some(entry) = removed {
            self.pid_book.remove(session_id);
            entry.driver.shutdown(timeout);
            true
        } else {
            false
        }
    }

    /// Gracefully shuts down every live structured driver managed by this engine.
    pub fn shutdown_all(&self, timeout: Duration) {
        let drained: Vec<(SessionId, ManagedSession)> = {
            let mut st = lock(&self.state);
            st.latest_driver_ids.clear();
            std::mem::take(&mut st.sessions).into_iter().collect()
        };
        for (sid, entry) in drained {
            self.pid_book.remove(sid);
            entry.driver.shutdown(timeout);
        }
    }

    /// Processes an incoming driver event. Returns `false` when the event belongs to a displaced
    /// stale driver generation and must be dropped without mutating engine state or forwarding.
    fn handle_driver_event(
        &self,
        session_id: SessionId,
        driver_id: Option<u64>,
        provider: &str,
        account_home: Option<&Path>,
        event: &StructuredEvent,
    ) -> bool {
        let mut st = lock(&self.state);
        if let Some(did) = driver_id {
            if let Some(current) = st.sessions.get(&session_id) {
                if did < current.driver_id {
                    return false;
                }
                if did > current.driver_id {
                    // Pre-attach `SessionInitialized` emitted by a newer driver during `spawn()`
                    // before `attach_driver_with_id` replaces `current`: update model cache and
                    // forward without touching the currently attached entry.
                    if let StructuredEvent::SessionInitialized { models, .. } = event {
                        drop(st);
                        if !models.is_empty() {
                            lock(&self.model_cache).update(provider, account_home, models.clone());
                        }
                        return true;
                    }
                    return false;
                }
            } else if st
                .latest_driver_ids
                .get(&session_id)
                .is_some_and(|&latest| did < latest)
            {
                return false;
            }
        }
        match event {
            StructuredEvent::SessionInitialized { models, .. } => {
                if let Some(entry) = st.sessions.get_mut(&session_id) {
                    entry.last_activity = Instant::now();
                }
                drop(st);
                if !models.is_empty() {
                    lock(&self.model_cache).update(provider, account_home, models.clone());
                }
            }
            StructuredEvent::StreamDelta {
                turn_id,
                is_reasoning,
                text_delta,
                ..
            } => {
                if let Some(entry) = st.sessions.get_mut(&session_id) {
                    entry
                        .active_stream
                        .push_delta(turn_id, *is_reasoning, text_delta);
                    entry.last_activity = Instant::now();
                }
            }
            StructuredEvent::ItemCommitted { .. }
            | StructuredEvent::PromptEchoObserved { .. }
            | StructuredEvent::RateLimited { .. } => {
                if let Some(entry) = st.sessions.get_mut(&session_id) {
                    entry.last_activity = Instant::now();
                }
            }
            StructuredEvent::PermissionRequested { req, .. } => {
                if let Some(entry) = st.sessions.get_mut(&session_id) {
                    entry.pending_prompt = Some(req.clone());
                    entry.last_activity = Instant::now();
                }
            }
            StructuredEvent::ContextUsage { usage, .. } => {
                if let Some(entry) = st.sessions.get_mut(&session_id) {
                    entry.last_usage = Some(usage.clone());
                    entry.last_activity = Instant::now();
                }
            }
            StructuredEvent::TurnFinished { .. } => {
                if let Some(entry) = st.sessions.get_mut(&session_id) {
                    entry.active_stream.clear();
                    entry.pending_prompt = None;
                    entry.last_activity = Instant::now();
                }
            }
            StructuredEvent::Exited { .. } => {
                let should_remove = st
                    .sessions
                    .get(&session_id)
                    .is_some_and(|entry| driver_id.is_none_or(|did| entry.driver_id == did));
                if should_remove {
                    st.sessions.remove(&session_id);
                    drop(st);
                    self.pid_book.remove(session_id);
                }
            }
        }
        true
    }
}

/// Current wall-clock time in epoch milliseconds.
#[must_use]
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Largest valid UTF-8 character boundary `<= max_bytes`.
#[must_use]
pub(crate) fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    end
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes without splitting any codepoint.
#[must_use]
pub(crate) fn clamp_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let end = floor_char_boundary(s, max_bytes);
    s.get(..end).unwrap_or_default().to_owned()
}

/// Clamps chat card text to [`MAX_CHAT_TEXT`].
#[must_use]
pub(crate) fn clamp_chat_text(s: &str) -> String {
    clamp_utf8_bytes(s, MAX_CHAT_TEXT)
}

/// Clamps metadata text (`title`, `tool_name`, `tool_id`, `file_path`) to [`MAX_TEXT`].
#[must_use]
pub(crate) fn clamp_meta_text(s: &str) -> String {
    clamp_utf8_bytes(s, MAX_TEXT)
}

/// Parses a `u64` JSON field tolerating integer or string representations.
#[must_use]
pub(crate) fn json_u64(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|val| {
            val.as_u64()
                .or_else(|| val.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(0)
}

/// Parses an optional non-zero `u64` JSON field.
#[must_use]
pub(crate) fn json_u64_opt(v: &Value, key: &str) -> Option<u64> {
    v.get(key)
        .and_then(|val| {
            val.as_u64()
                .or_else(|| val.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .filter(|&n| n > 0)
}
