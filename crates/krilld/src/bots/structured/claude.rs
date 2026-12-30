//! Claude Code structured NDJSON (`stream-json`) driver.
//!
//! Speaks Claude Code's native bidirectional `--input-format stream-json --output-format stream-json`
//! wire protocol directly over pure-`std` pipes with zero external SDK or tokio overhead:
//! - Deterministic RFC 4122 `UUIDv4` derived from `SHA-256("krill-bot-claude:<sid>:<boundary>")`
//!   plus on-disk transcript presence probing (`--resume` vs `--session-id`).
//! - Environment isolation: sets `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1` and
//!   `CLAUDE_CODE_ENABLE_BG_SHELL_PRESSURE_REAP=1`, and scrubs inherited `CLAUDE_CONFIG_DIR`
//!   unless explicitly supplied in [`StructuredLaunchConfig::account_home`].
//! - Outbound `control_request` RPCs (`initialize`, `set_model`, `apply_flag_settings`,
//!   `set_permission_mode`, `interrupt`) with bounded pending table and timeouts.
//! - Inbound `can_use_tool` / `request_user_dialog` handling: instant auto-approve under
//!   `Permission::Yolo` / `bypassPermissions` / `auto`, or condvar-backed manual waiter resolved
//!   by [`StructuredDriver::respond_prompt`], `control_cancel_request`, or shutdown.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::agent_history::{
    ChatItem, ChatItemKind, ChatQuestionOption, MAX_QUESTION_OPTIONS,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::session::lock;

use super::{
    BoundedLine, EventSink, LiveOptionApply, MAX_NDJSON_LINE_BYTES, StructuredContextUsage,
    StructuredDriver, StructuredEvent, StructuredLaunchConfig, StructuredModelOption,
    StructuredPendingPrompt, StructuredSendOutcome, clamp_chat_text, clamp_meta_text, json_u64,
    json_u64_opt, now_ms, prepare_background_command, read_bounded_line, spawn_stderr_drain,
    spawn_structured_process,
};

const MAX_PENDING_CONTROLS: usize = 256;
const MAX_PROJECT_SCAN_DIRS: usize = 2048;

/// Computes a deterministic RFC 4122 `UUIDv4` for a bot session and context boundary via
/// `SHA-256("krill-bot-claude:<sid>:<context_boundary_id>")`.
#[must_use]
pub fn deterministic_claude_session_id(session_id: SessionId, context_boundary_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("krill-bot-claude:{}:{context_boundary_id}", session_id.0).as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.iter()) {
        *dst = *src;
    }
    let [
        b0,
        b1,
        b2,
        b3,
        b4,
        b5,
        b6,
        b7,
        b8,
        b9,
        b10,
        b11,
        b12,
        b13,
        b14,
        b15,
    ] = bytes;
    let b6 = (b6 & 0x0f) | 0x40; // UUID version 4
    let b8 = (b8 & 0x3f) | 0x80; // RFC 4122 variant 10xx
    format!(
        "{b0:02x}{b1:02x}{b2:02x}{b3:02x}-{b4:02x}{b5:02x}-{b6:02x}{b7:02x}-{b8:02x}{b9:02x}-{b10:02x}{b11:02x}{b12:02x}{b13:02x}{b14:02x}{b15:02x}"
    )
}

/// Resolves the Claude configuration root directory for `account_home` (defaulting to `~/.claude`).
#[must_use]
pub fn resolve_claude_config_dir(account_home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = account_home.filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir.to_path_buf());
    }
    krill_proto::os::home_dir().map(|home| home.join(".claude"))
}

/// Probes whether a Claude Code JSONL transcript already exists on disk for `claude_session_id`
/// under `<claude_config_dir>/projects/`.
///
/// Rejects symlinks and bounds directory scans so launch can pick `--resume <uuid>` when a
/// transcript exists versus `--session-id <uuid>` for a fresh session.
#[must_use]
pub fn probe_claude_transcript(
    claude_config_dir: &Path,
    cwd: &Path,
    claude_session_id: &str,
) -> Option<PathBuf> {
    let trimmed_id = claude_session_id.trim();
    if trimmed_id.is_empty()
        || trimmed_id.contains('/')
        || trimmed_id.contains('\\')
        || trimmed_id.contains("..")
    {
        return None;
    }
    let projects_dir = claude_config_dir.join("projects");
    if !projects_dir.is_dir() {
        return None;
    }
    let file_name = format!("{trimmed_id}.jsonl");

    // Fast path: check encoded `cwd` and canonicalized `cwd` project directories directly.
    let mut raw_cwds = Vec::new();
    if let Some(cwd_str) = cwd.to_str()
        && !cwd_str.trim().is_empty()
    {
        raw_cwds.push(cwd_str.to_owned());
    }
    if let Ok(canon) = fs::canonicalize(cwd)
        && let Some(canon_str) = canon.to_str()
        && !raw_cwds.iter().any(|existing| existing == canon_str)
    {
        raw_cwds.push(canon_str.to_owned());
    }
    for raw in raw_cwds {
        let stripped = strip_windows_verbatim(&raw);
        let trimmed = stripped.trim().trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            continue;
        }
        let encoded = encode_claude_project_name(trimmed);
        if encoded.is_empty() {
            continue;
        }
        let candidate = projects_dir.join(encoded).join(&file_name);
        if is_regular_non_symlink_file(&candidate) {
            return Some(candidate);
        }
    }

    // Fallback: bounded scan across `<claude_config_dir>/projects/*/<uuid>.jsonl`.
    let entries = fs::read_dir(&projects_dir).ok()?;
    for entry in entries.take(MAX_PROJECT_SCAN_DIRS).flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let candidate = entry.path().join(&file_name);
        if is_regular_non_symlink_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
}

fn strip_windows_verbatim(path: &str) -> &str {
    path.strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\?\"))
        .unwrap_or(path)
}

fn encode_claude_project_name(cwd: &str) -> String {
    cwd.encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(b) if b.is_ascii_alphanumeric() => char::from(b),
            _ => '-',
        })
        .collect()
}

/// Maps Krill [`Permission`] and optional override into Claude Code's `--permission-mode` token.
#[must_use]
pub fn claude_permission_mode_str(permission: Permission, override_mode: Option<&str>) -> String {
    if let Some(custom) = override_mode.map(str::trim).filter(|s| !s.is_empty()) {
        return custom.to_owned();
    }
    match permission {
        Permission::Yolo => "bypassPermissions".to_owned(),
        Permission::Manual => "default".to_owned(),
    }
}

fn is_auto_approve_mode(permission: Permission, mode_str: &str) -> bool {
    permission == Permission::Yolo
        || mode_str.eq_ignore_ascii_case("bypassPermissions")
        || mode_str.eq_ignore_ascii_case("auto")
        || mode_str.eq_ignore_ascii_case("fullAccess")
}

/// Builds the deterministic CLI argv for spawning Claude Code in `stream-json` mode.
#[must_use]
pub fn build_claude_launch_args(
    cfg: &StructuredLaunchConfig,
    target_session_uuid: &str,
    transcript_exists: bool,
) -> Vec<String> {
    let perm_mode =
        claude_permission_mode_str(cfg.permission, cfg.permission_mode_override.as_deref());
    let mut args = vec![
        "-p".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--replay-user-messages".to_owned(),
        "--include-partial-messages".to_owned(),
        "--allow-dangerously-skip-permissions".to_owned(),
        "--permission-mode".to_owned(),
        perm_mode,
    ];
    if let Some(model) = cfg
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }
    if let Some(sys_prompt) = cfg
        .append_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--append-system-prompt".to_owned());
        args.push(sys_prompt.to_owned());
    }
    if let Some(mcp_path) = cfg.mcp_config_path.as_deref() {
        args.push("--mcp-config".to_owned());
        args.push(mcp_path.to_string_lossy().into_owned());
    }
    if transcript_exists {
        args.push("--resume".to_owned());
    } else {
        args.push("--session-id".to_owned());
    }
    args.push(target_session_uuid.to_owned());
    args.extend(cfg.extra_args.iter().cloned());
    args
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InboundWaitState {
    Pending,
    Resolved,
    Cancelled,
}

#[derive(Debug)]
struct PendingInboundEntry {
    subtype: String,
    tool_input: Value,
    gate: Arc<(Mutex<InboundWaitState>, Condvar)>,
}

struct SharedState {
    session_id: SessionId,
    native_session_id: Mutex<String>,
    active_model: Mutex<Option<String>>,
    idle: AtomicBool,
    turn_active: AtomicBool,
    turn_finished_emitted: AtomicBool,
    turn_finished_was_error: AtomicBool,
    /// A message sent into a running turn that the CLI has not read yet. Until it echoes that
    /// message, a `result` frame only closes the request the message cut off.
    steer_unread: AtomicBool,
    active_turn_id: Mutex<String>,
    auto_approve: AtomicBool,
    closed: AtomicBool,
    shutting_down: AtomicBool,
    next_request_id: AtomicU64,
    next_msg_seq: AtomicU64,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    pending_controls: Mutex<HashMap<String, mpsc::Sender<Result<Value, String>>>>,
    pending_inbound: Mutex<HashMap<String, PendingInboundEntry>>,
    child: Mutex<Option<crate::child::Process>>,
    stderr_capture: Mutex<Option<Arc<Mutex<Vec<u8>>>>>,
    sink: EventSink,
}

impl SharedState {
    fn write_ndjson(&self, frame: &Value) -> io::Result<()> {
        let serialized = serde_json::to_string(frame)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
        let mut guard = lock(&self.stdin);
        let Some(writer) = guard.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "claude stdin is closed",
            ));
        };
        writer.write_all(serialized.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()
    }

    fn send_control_request(
        &self,
        request_body: &Value,
        timeout: Duration,
    ) -> Result<Value, ControlError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(ControlError::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "claude driver is closed",
            )));
        }
        let seq = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request_id = format!("{seq:016x}");
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = lock(&self.pending_controls);
            if pending.len() >= MAX_PENDING_CONTROLS {
                return Err(ControlError::Io(io::Error::other(
                    "too many pending claude control requests",
                )));
            }
            pending.insert(request_id.clone(), tx);
        }
        let envelope = json!({
            "request_id": request_id,
            "type": "control_request",
            "request": request_body,
        });
        if let Err(err) = self.write_ndjson(&envelope) {
            lock(&self.pending_controls).remove(&request_id);
            return Err(ControlError::Io(err));
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(msg)) => Err(ControlError::Rejected(msg)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.pending_controls).remove(&request_id);
                Err(ControlError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "claude control request timed out",
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&self.pending_controls).remove(&request_id);
                Err(ControlError::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "claude control channel closed",
                )))
            }
        }
    }

    fn fail_all_pending_waiters(&self, reason: &str) {
        let controls: Vec<_> = std::mem::take(&mut *lock(&self.pending_controls))
            .into_values()
            .collect();
        for tx in controls {
            tx.send(Err(reason.to_owned())).ok();
        }
        let inbound: Vec<_> = std::mem::take(&mut *lock(&self.pending_inbound))
            .into_values()
            .collect();
        for entry in inbound {
            let (mutex, cv) = &*entry.gate;
            *lock(mutex) = InboundWaitState::Cancelled;
            cv.notify_all();
        }
    }
}

enum ControlError {
    Io(io::Error),
    Rejected(String),
}

/// Live Claude Code `stream-json` driver backed by pure-`std` stdio pipes.
pub struct ClaudeStreamDriver {
    pid: u32,
    control_timeout: Duration,
    shared: Arc<SharedState>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for ClaudeStreamDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeStreamDriver")
            .field("pid", &self.pid)
            .field("session_id", &self.shared.session_id)
            .field("idle", &self.shared.idle.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for ClaudeStreamDriver {
    fn drop(&mut self) {
        self.shutdown(Duration::from_millis(500));
    }
}

/// Builds the configured [`std::process::Command`] for launching Claude Code in `stream-json` mode.
pub(crate) fn build_claude_command(
    cfg: &StructuredLaunchConfig,
    target_uuid: &str,
    transcript_exists: bool,
) -> io::Result<std::process::Command> {
    let args = build_claude_launch_args(cfg, target_uuid, transcript_exists);
    let (mut cmd, _path) =
        prepare_background_command("claude", cfg.binary.as_deref(), cfg.search_path.as_deref())?;
    cmd.args(&args);
    if !cfg.cwd.as_os_str().is_empty() && cfg.cwd.is_dir() {
        cmd.current_dir(&cfg.cwd);
    }
    // Scrub inherited CLAUDE_CONFIG_DIR and nested-session markers unless explicitly set.
    cmd.env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT");
    if let Some(home) = cfg.account_home.as_deref() {
        cmd.env("CLAUDE_CONFIG_DIR", home);
    }
    cmd.env("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1")
        .env("CLAUDE_CODE_ENABLE_BG_SHELL_PRESSURE_REAP", "1");
    for (k, v) in &cfg.extra_env {
        if k == "CLAUDE_CONFIG_DIR" && cfg.account_home.is_none() {
            continue;
        }
        cmd.env(k, v);
    }
    Ok(cmd)
}

impl ClaudeStreamDriver {
    /// Spawns a real `claude` CLI process in bidirectional `stream-json` mode and completes the
    /// `initialize` handshake before returning.
    pub fn spawn(cfg: &StructuredLaunchConfig, sink: EventSink) -> io::Result<Self> {
        let target_uuid = cfg
            .resume_native_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || deterministic_claude_session_id(cfg.session_id, &cfg.context_boundary_id),
                str::to_owned,
            );
        let config_dir = resolve_claude_config_dir(cfg.account_home.as_deref());
        let transcript_exists = config_dir
            .as_deref()
            .is_some_and(|dir| probe_claude_transcript(dir, &cfg.cwd, &target_uuid).is_some());
        let mut cmd = build_claude_command(cfg, &target_uuid, transcript_exists)?;

        let mut process = spawn_structured_process(&mut cmd)?;
        let pid = process.id();
        let stdin = process
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("claude stdin unavailable"))?;
        let stdout = process
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("claude stdout unavailable"))?;
        let stderr_capture = process
            .stderr
            .take()
            .map(|pipe| spawn_stderr_drain(format!("claude-stderr-{}", cfg.session_id.0), pipe));

        Self::start_with_streams(
            cfg,
            target_uuid,
            stdout,
            stdin,
            pid,
            Some(process),
            stderr_capture,
            sink,
        )
    }

    /// Constructs a [`ClaudeStreamDriver`] over arbitrary `Read`/`Write` streams (such as OS pipes
    /// in cross-platform integration tests) and runs the full `initialize` handshake.
    #[cfg(test)]
    pub(crate) fn from_pipes<R, W>(
        cfg: &StructuredLaunchConfig,
        stdout: R,
        stdin: W,
        pid: u32,
        sink: EventSink,
    ) -> io::Result<Self>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let target_uuid = cfg
            .resume_native_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || deterministic_claude_session_id(cfg.session_id, &cfg.context_boundary_id),
                str::to_owned,
            );
        Self::start_with_streams(cfg, target_uuid, stdout, stdin, pid, None, None, sink)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor unifying real Child spawn and in-process pipe harness"
    )]
    fn start_with_streams<R, W>(
        cfg: &StructuredLaunchConfig,
        target_uuid: String,
        stdout: R,
        stdin: W,
        pid: u32,
        child: Option<crate::child::Process>,
        stderr_capture: Option<Arc<Mutex<Vec<u8>>>>,
        sink: EventSink,
    ) -> io::Result<Self>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let perm_mode =
            claude_permission_mode_str(cfg.permission, cfg.permission_mode_override.as_deref());
        let auto_approve = is_auto_approve_mode(cfg.permission, &perm_mode);
        let shared = Arc::new(SharedState {
            session_id: cfg.session_id,
            native_session_id: Mutex::new(target_uuid),
            active_model: Mutex::new(cfg.model.clone()),
            idle: AtomicBool::new(true),
            turn_active: AtomicBool::new(false),
            turn_finished_emitted: AtomicBool::new(false),
            turn_finished_was_error: AtomicBool::new(false),
            steer_unread: AtomicBool::new(false),
            active_turn_id: Mutex::new(String::new()),
            auto_approve: AtomicBool::new(auto_approve),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            next_request_id: AtomicU64::new(1),
            next_msg_seq: AtomicU64::new(1),
            stdin: Mutex::new(Some(Box::new(stdin))),
            pending_controls: Mutex::new(HashMap::new()),
            pending_inbound: Mutex::new(HashMap::new()),
            child: Mutex::new(child),
            stderr_capture: Mutex::new(stderr_capture),
            sink,
        });

        let reader_shared = Arc::clone(&shared);
        let reader_handle = std::thread::Builder::new()
            .name(format!("claude-stdout-{}", cfg.session_id.0))
            .spawn(move || run_stdout_loop(&reader_shared, stdout))?;

        let driver = Self {
            pid,
            control_timeout: cfg.control_timeout(),
            shared,
            reader_thread: Mutex::new(Some(reader_handle)),
        };

        // Run the mandatory startup `initialize` control handshake (30s default timeout).
        let init_timeout = cfg.initialize_timeout();
        match driver
            .shared
            .send_control_request(&json!({ "subtype": "initialize" }), init_timeout)
        {
            Ok(resp) => {
                if let Some(sid) = resp
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    sid.clone_into(&mut lock(&driver.shared.native_session_id));
                }
                if let Some(perm) = resp
                    .get("current_permission_mode")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && is_auto_approve_mode(cfg.permission, perm)
                {
                    driver.shared.auto_approve.store(true, Ordering::Release);
                }
                let models = parse_claude_models(&resp);
                let capabilities = parse_claude_capabilities(&resp);
                let native_id = lock(&driver.shared.native_session_id).clone();
                (driver.shared.sink)(StructuredEvent::SessionInitialized {
                    session_id: cfg.session_id,
                    provider: "claude".to_owned(),
                    native_id,
                    account_home: cfg.account_home.clone(),
                    models,
                    capabilities,
                });
            }
            Err(err) => {
                driver.shutdown(Duration::from_millis(500));
                return Err(match err {
                    ControlError::Io(io_err) => io_err,
                    ControlError::Rejected(msg) => {
                        io::Error::other(format!("claude initialize rejected: {msg}"))
                    }
                });
            }
        }

        // Apply initial effort if requested (gracefully ignoring unsupported older CLIs).
        if let Some(effort) = cfg
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            driver.set_effort(effort).ok();
        }

        Ok(driver)
    }

    /// Waits for a pending inbound request to be resolved or cancelled (for diagnostics/tests).
    #[cfg(test)]
    pub(crate) fn has_pending_inbound(&self, request_id: &str) -> bool {
        lock(&self.shared.pending_inbound).contains_key(request_id)
    }

    /// Returns a redacted byte count of captured stderr lines for debugging.
    #[must_use]
    pub fn stderr_len(&self) -> usize {
        lock(&self.shared.stderr_capture)
            .as_ref()
            .map_or(0, |buf| lock(buf).len())
    }
}

impl StructuredDriver for ClaudeStreamDriver {
    fn provider(&self) -> &'static str {
        "claude"
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn native_session_id(&self) -> Option<String> {
        let id = lock(&self.shared.native_session_id).clone();
        (!id.is_empty()).then_some(id)
    }

    fn is_idle(&self) -> bool {
        self.shared.idle.load(Ordering::Acquire) && lock(&self.shared.pending_inbound).is_empty()
    }

    fn send_prompt(
        &self,
        submission_id: &str,
        prompt: &str,
        steer: bool,
    ) -> io::Result<StructuredSendOutcome> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(StructuredSendOutcome::ProvablyUnwritten {
                reason: "claude driver has already exited".to_owned(),
            });
        }
        let native_sid = lock(&self.shared.native_session_id).clone();
        let priority = if steer { "now" } else { "next" };
        let frame = json!({
            "type": "user",
            "uuid": submission_id,
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": prompt }]
            },
            "parent_tool_use_id": Value::Null,
            "session_id": native_sid,
            "priority": priority,
        });

        self.shared.idle.store(false, Ordering::Release);
        let mid_turn = self.shared.turn_active.swap(true, Ordering::AcqRel);
        self.shared.steer_unread.store(mid_turn, Ordering::Release);
        self.shared
            .turn_finished_emitted
            .store(false, Ordering::Release);
        self.shared
            .turn_finished_was_error
            .store(false, Ordering::Release);
        submission_id.clone_into(&mut lock(&self.shared.active_turn_id));

        if let Err(err) = self.shared.write_ndjson(&frame) {
            self.shared.idle.store(true, Ordering::Release);
            self.shared.turn_active.store(false, Ordering::Release);
            if matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
            ) {
                return Ok(StructuredSendOutcome::ProvablyUnwritten {
                    reason: format!("stdin write failed before delivery: {}", err.kind()),
                });
            }
            return Err(err);
        }

        Ok(StructuredSendOutcome::Accepted {
            turn_id: Some(submission_id.to_owned()),
            steered: steer,
        })
    }

    fn set_model(&self, model: &str) -> io::Result<LiveOptionApply> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "model must not be empty",
            ));
        }
        match self.shared.send_control_request(
            &json!({ "subtype": "set_model", "model": trimmed }),
            self.control_timeout,
        ) {
            Ok(_) => {
                *lock(&self.shared.active_model) = Some(trimmed.to_owned());
                Ok(LiveOptionApply::Applied {
                    model: Some(trimmed.to_owned()),
                    effort: None,
                })
            }
            Err(ControlError::Rejected(reason)) => Ok(LiveOptionApply::Unsupported { reason }),
            Err(ControlError::Io(err)) => Err(err),
        }
    }

    fn set_effort(&self, effort: &str) -> io::Result<LiveOptionApply> {
        let trimmed = effort.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "effort must not be empty",
            ));
        }
        match self.shared.send_control_request(
            &json!({
                "subtype": "apply_flag_settings",
                "settings": { "effortLevel": trimmed }
            }),
            self.control_timeout,
        ) {
            Ok(_) => Ok(LiveOptionApply::Applied {
                model: None,
                effort: Some(trimmed.to_owned()),
            }),
            Err(ControlError::Rejected(reason)) => Ok(LiveOptionApply::Unsupported { reason }),
            Err(ControlError::Io(err)) => Err(err),
        }
    }

    fn set_permission_mode(&self, mode: Permission) -> io::Result<()> {
        let mode_str = claude_permission_mode_str(mode, None);
        match self.shared.send_control_request(
            &json!({ "subtype": "set_permission_mode", "mode": mode_str }),
            self.control_timeout,
        ) {
            Ok(_) => {
                self.shared
                    .auto_approve
                    .store(is_auto_approve_mode(mode, &mode_str), Ordering::Release);
                Ok(())
            }
            Err(ControlError::Rejected(reason)) => Err(io::Error::other(reason)),
            Err(ControlError::Io(err)) => Err(err),
        }
    }

    fn respond_prompt(
        &self,
        request_id: &str,
        approved: bool,
        answer: Option<&str>,
        options: &[String],
    ) -> io::Result<()> {
        let entry = lock(&self.shared.pending_inbound)
            .remove(request_id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no pending claude prompt for request_id {request_id}"),
                )
            })?;
        let response_body = build_claude_inbound_reply(
            &entry.subtype,
            &entry.tool_input,
            approved,
            answer,
            options,
        );
        let frame = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": response_body,
            }
        });
        let write_res = self.shared.write_ndjson(&frame);
        let (mutex, cv) = &*entry.gate;
        *lock(mutex) = InboundWaitState::Resolved;
        cv.notify_all();
        write_res
    }

    fn interrupt(&self) -> io::Result<()> {
        // `cancel_queued` also drops an unread message, so the next `result` ends the turn.
        self.shared.steer_unread.store(false, Ordering::Release);
        match self.shared.send_control_request(
            &json!({ "subtype": "interrupt", "cancel_queued": true }),
            self.control_timeout,
        ) {
            Ok(_) => Ok(()),
            Err(ControlError::Rejected(reason)) => Err(io::Error::other(reason)),
            Err(ControlError::Io(err)) => Err(err),
        }
    }

    fn shutdown(&self, timeout: Duration) {
        let already = self.shared.shutting_down.swap(true, Ordering::AcqRel);
        self.shared.closed.store(true, Ordering::Release);
        // Close stdin first so the child sees clean EOF.
        let _ = lock(&self.shared.stdin).take();
        self.shared.fail_all_pending_waiters("driver shutting down");

        if let Some(mut process) = lock(&self.shared.child).take() {
            crate::child::terminate_gracefully(&mut process, timeout);
        }

        if !already
            && let Some(handle) = lock(&self.reader_thread).take()
            && handle.thread().id() != std::thread::current().id()
        {
            let deadline = Instant::now() + timeout.min(Duration::from_secs(2));
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                handle.join().ok();
            }
        }
    }
}

struct StreamTracker {
    current_message_id: String,
    current_model: String,
    /// Usage snapshot from the most recent single API call (`message_start` or `assistant` frame)
    /// in the current turn. Claude's `result.usage` is a cumulative sum across all tool-use API
    /// calls, so emitting it directly inflates prompt context usage well past 100%.
    last_call_usage: Option<StructuredContextUsage>,
    /// Most recently observed context window size (typically reported on `result.modelUsage`).
    last_context_window: u64,
}

impl StreamTracker {
    fn new() -> Self {
        Self {
            current_message_id: String::new(),
            current_model: String::new(),
            last_call_usage: None,
            last_context_window: 0,
        }
    }
}

fn run_stdout_loop<R: Read>(shared: &Arc<SharedState>, stdout: R) {
    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::with_capacity(4096);
    let mut tracker = StreamTracker::new();

    loop {
        match read_bounded_line(&mut reader, &mut line_buf, MAX_NDJSON_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::Oversized) => {
                tracing::warn!(
                    session = shared.session_id.0,
                    "discarded oversized claude stream-json line"
                );
            }
            Ok(BoundedLine::Line) => {
                let trimmed = trim_ascii(&line_buf);
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_slice::<Value>(trimmed) else {
                    continue;
                };
                handle_claude_frame(shared, &mut tracker, &value);
            }
            Err(err) => {
                if err.kind() != io::ErrorKind::Interrupted {
                    tracing::warn!(
                        session = shared.session_id.0,
                        kind = ?err.kind(),
                        "claude stdout reader ended on io error"
                    );
                    break;
                }
            }
        }
    }

    shared.closed.store(true, Ordering::Release);
    shared.idle.store(true, Ordering::Release);
    shared.fail_all_pending_waiters("claude stdout closed");

    let exit_code = lock(&shared.child)
        .as_mut()
        .and_then(|proc| proc.try_wait().ok().flatten())
        .and_then(|status| status.code());
    let unexpected = !shared.shutting_down.load(Ordering::Acquire);
    (shared.sink)(StructuredEvent::Exited {
        session_id: shared.session_id,
        exit_code,
        unexpected,
    });
}

fn handle_claude_frame(shared: &SharedState, tracker: &mut StreamTracker, v: &Value) {
    let frame_type = v.get("type").and_then(Value::as_str).unwrap_or("");
    match frame_type {
        "control_response" => handle_control_response(shared, v),
        "control_request" => handle_inbound_control_request(shared, v),
        "control_cancel_request" => handle_control_cancel_request(shared, v),
        "system" => handle_system_frame(shared, tracker, v),
        "stream_event" => handle_stream_event(shared, tracker, v),
        "assistant" => handle_assistant_frame(shared, tracker, v),
        "user" => handle_user_frame(shared, v),
        "result" => handle_result_frame(shared, tracker, v),
        "rate_limit_event" => handle_rate_limit_frame(shared, v),
        _ => {}
    }
}

fn handle_control_response(shared: &SharedState, v: &Value) {
    let inner = v.get("response").unwrap_or(v);
    let Some(req_id) = inner
        .get("request_id")
        .or_else(|| v.get("request_id"))
        .and_then(Value::as_str)
    else {
        return;
    };
    let Some(tx) = lock(&shared.pending_controls).remove(req_id) else {
        return;
    };
    let subtype = inner.get("subtype").and_then(Value::as_str).unwrap_or("");
    if subtype == "error" || inner.get("error").is_some() {
        let msg = inner
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(Value::as_str))
            })
            .unwrap_or("control request rejected")
            .to_owned();
        tx.send(Err(msg)).ok();
    } else {
        let payload = inner.get("response").cloned().unwrap_or_else(|| json!({}));
        tx.send(Ok(payload)).ok();
    }
}

fn handle_inbound_control_request(shared: &SharedState, v: &Value) {
    let Some(req_id) = v.get("request_id").and_then(Value::as_str) else {
        return;
    };
    let req = v.get("request").unwrap_or(&Value::Null);
    let subtype = req.get("subtype").and_then(Value::as_str).unwrap_or("");
    let tool_input = req
        .get("input")
        .or_else(|| req.get("tool_input"))
        .cloned()
        .unwrap_or_else(|| json!({}));

    match subtype {
        "can_use_tool" | "request_user_dialog" | "elicitation" => {
            if shared.auto_approve.load(Ordering::Acquire) {
                let response_body =
                    build_claude_inbound_reply(subtype, &tool_input, true, None, &[]);
                let reply = json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": req_id,
                        "response": response_body,
                    }
                });
                shared.write_ndjson(&reply).ok();
                return;
            }
            let prompt = build_pending_prompt_from_claude(req_id, subtype, req, &tool_input);
            let gate = Arc::new((Mutex::new(InboundWaitState::Pending), Condvar::new()));
            lock(&shared.pending_inbound).insert(
                req_id.to_owned(),
                PendingInboundEntry {
                    subtype: subtype.to_owned(),
                    tool_input,
                    gate,
                },
            );
            (shared.sink)(StructuredEvent::PermissionRequested {
                session_id: shared.session_id,
                req: prompt,
            });
        }
        "hook_callback" => {
            let reply = json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": req_id,
                    "response": {},
                }
            });
            shared.write_ndjson(&reply).ok();
        }
        _ => {
            let reply = json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": req_id,
                    "error": format!("unsupported inbound control request: {subtype}"),
                }
            });
            shared.write_ndjson(&reply).ok();
        }
    }
}

fn handle_control_cancel_request(shared: &SharedState, v: &Value) {
    let Some(req_id) = v
        .get("request_id")
        .or_else(|| v.get("request").and_then(|r| r.get("request_id")))
        .and_then(Value::as_str)
    else {
        return;
    };
    if let Some(entry) = lock(&shared.pending_inbound).remove(req_id) {
        let (mutex, cv) = &*entry.gate;
        *lock(mutex) = InboundWaitState::Cancelled;
        cv.notify_all();
    }
}

fn handle_system_frame(shared: &SharedState, tracker: &mut StreamTracker, v: &Value) {
    let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or("");
    match subtype {
        "init" => {
            tracker.last_call_usage = None;
            if let Some(sid) = v
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                sid.clone_into(&mut lock(&shared.native_session_id));
            }
            if let Some(model) = v
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if tracker.current_model != model {
                    tracker.last_context_window = 0;
                }
                model.clone_into(&mut tracker.current_model);
                *lock(&shared.active_model) = Some(model.to_owned());
            }
            let cw = extract_claude_context_window(v, &tracker.current_model);
            if cw > 0 {
                tracker.last_context_window = cw;
            }
        }
        "session_state_changed" => {
            let state = v
                .get("state")
                .or_else(|| v.get("session_state"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if state.eq_ignore_ascii_case("idle") {
                shared.idle.store(true, Ordering::Release);
                if shared.turn_active.swap(false, Ordering::AcqRel)
                    && !shared.turn_finished_emitted.swap(true, Ordering::AcqRel)
                {
                    let turn_id = lock(&shared.active_turn_id).clone();
                    let leaf_uuid = v.get("uuid").and_then(Value::as_str).map(str::to_owned);
                    (shared.sink)(StructuredEvent::TurnFinished {
                        session_id: shared.session_id,
                        turn_id,
                        is_error: false,
                        error_text: None,
                        leaf_uuid,
                    });
                }
            } else if state.eq_ignore_ascii_case("running") || state.eq_ignore_ascii_case("working")
            {
                shared.idle.store(false, Ordering::Release);
            }
        }
        _ => {}
    }
}

fn handle_stream_event(shared: &SharedState, tracker: &mut StreamTracker, v: &Value) {
    let Some(event) = v.get("event") else {
        return;
    };
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    match event_type {
        "message_start" => {
            if let Some(msg) = event.get("message") {
                if let Some(id) = msg.get("id").and_then(Value::as_str) {
                    id.clone_into(&mut tracker.current_message_id);
                }
                if let Some(model) = msg.get("model").and_then(Value::as_str) {
                    model.clone_into(&mut tracker.current_model);
                    *lock(&shared.active_model) = Some(model.to_owned());
                }
                record_and_emit_call_usage(shared, tracker, msg, &tracker.current_model.clone());
            }
        }
        "content_block_delta" => {
            let Some(delta) = event.get("delta") else {
                return;
            };
            let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
            let turn_id = lock(&shared.active_turn_id).clone();
            match delta_type {
                "text_delta" => {
                    if let Some(text) = delta.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        (shared.sink)(StructuredEvent::StreamDelta {
                            session_id: shared.session_id,
                            turn_id,
                            is_reasoning: false,
                            text_delta: text.to_owned(),
                        });
                    }
                }
                "thinking_delta" => {
                    if let Some(thinking) = delta
                        .get("thinking")
                        .or_else(|| delta.get("text"))
                        .and_then(Value::as_str)
                        && !thinking.is_empty()
                    {
                        (shared.sink)(StructuredEvent::StreamDelta {
                            session_id: shared.session_id,
                            turn_id,
                            is_reasoning: true,
                            text_delta: thinking.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn handle_assistant_frame(shared: &SharedState, tracker: &mut StreamTracker, v: &Value) {
    let msg = v.get("message").unwrap_or(v);
    let frame_uuid = v
        .get("uuid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let msg_id = msg
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let fallback_id = if frame_uuid.is_none() && msg_id.is_none() {
        let seq = shared.next_msg_seq.fetch_add(1, Ordering::Relaxed);
        Some(format!("msg-{seq}"))
    } else {
        None
    };
    if let Some(model) = msg.get("model").and_then(Value::as_str)
        && !model.is_empty()
    {
        model.clone_into(&mut tracker.current_model);
        *lock(&shared.active_model) = Some(model.to_owned());
    }
    record_and_emit_call_usage(shared, tracker, msg, &tracker.current_model.clone());

    let turn_id = lock(&shared.active_turn_id).clone();
    let Some(blocks) = msg.get("content").and_then(Value::as_array) else {
        if let Some(text) = msg.get("content").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            let item_key = if let Some(fu) = frame_uuid {
                format!("block:{fu}:0")
            } else if let Some(mid) = msg_id {
                format!("block:{mid}:text:0")
            } else {
                format!("block:{}:0", fallback_id.as_deref().unwrap_or("msg"))
            };
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key,
                turn_id,
                item: ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: clamp_chat_text(text.trim()),
                    ..ChatItem::default()
                },
            });
        }
        return;
    };

    for (idx, block) in blocks.iter().enumerate() {
        let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
        let default_block_key = || {
            if let Some(fu) = frame_uuid {
                format!("block:{fu}:{idx}")
            } else if let Some(mid) = msg_id {
                let kind_tag = if btype.is_empty() { "block" } else { btype };
                format!("block:{mid}:{kind_tag}:{idx}")
            } else {
                format!("block:{}:{idx}", fallback_id.as_deref().unwrap_or("msg"))
            }
        };
        match btype {
            "text" => {
                if let Some(text) = block.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    (shared.sink)(StructuredEvent::ItemCommitted {
                        session_id: shared.session_id,
                        item_key: default_block_key(),
                        turn_id: turn_id.clone(),
                        item: ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: clamp_chat_text(text.trim()),
                            ..ChatItem::default()
                        },
                    });
                }
            }
            "thinking" => {
                if let Some(thinking) = block
                    .get("thinking")
                    .or_else(|| block.get("text"))
                    .and_then(Value::as_str)
                    && !thinking.trim().is_empty()
                {
                    (shared.sink)(StructuredEvent::ItemCommitted {
                        session_id: shared.session_id,
                        item_key: default_block_key(),
                        turn_id: turn_id.clone(),
                        item: ChatItem {
                            kind: ChatItemKind::Reasoning,
                            text: clamp_chat_text(thinking.trim()),
                            ..ChatItem::default()
                        },
                    });
                }
            }
            "tool_use" => {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                let item_key = if id.is_empty() {
                    default_block_key()
                } else {
                    format!("tool_use:{id}")
                };
                let input = block.get("input").unwrap_or(&Value::Null);
                let file_path = extract_tool_file_path(input);
                let summary = summarize_tool_input(name, input);
                (shared.sink)(StructuredEvent::ItemCommitted {
                    session_id: shared.session_id,
                    item_key,
                    turn_id: turn_id.clone(),
                    item: ChatItem {
                        kind: ChatItemKind::ToolCall,
                        title: clamp_meta_text(name),
                        tool_name: clamp_meta_text(name),
                        tool_id: clamp_meta_text(id),
                        file_path: clamp_meta_text(&file_path),
                        text: clamp_chat_text(&summary),
                        ..ChatItem::default()
                    },
                });
            }
            _ => {}
        }
    }
}

fn handle_user_frame(shared: &SharedState, v: &Value) {
    let msg_uuid = v
        .get("uuid")
        .or_else(|| v.get("user_message_uuid"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let msg = v.get("message").unwrap_or(v);
    let mut has_tool_result = false;
    let turn_id = lock(&shared.active_turn_id).clone();

    if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
        for (idx, block) in blocks.iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            has_tool_result = true;
            let tool_id = block
                .get("tool_use_id")
                .or_else(|| block.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let output = extract_tool_result_text(block.get("content"));
            let item_key = if !tool_id.is_empty() {
                format!("tool_result:{tool_id}")
            } else if !msg_uuid.is_empty() {
                format!("tool_result:{msg_uuid}:{idx}")
            } else {
                let seq = shared.next_msg_seq.fetch_add(1, Ordering::Relaxed);
                format!("tool_result:anon-{seq}:{idx}")
            };
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key,
                turn_id: turn_id.clone(),
                item: ChatItem {
                    kind: ChatItemKind::ToolResult,
                    tool_id: clamp_meta_text(tool_id),
                    text: clamp_chat_text(output.trim()),
                    is_error,
                    ..ChatItem::default()
                },
            });
        }
    }

    if !msg_uuid.is_empty() && !has_tool_result {
        if msg_uuid == turn_id {
            shared.steer_unread.store(false, Ordering::Release);
        }
        (shared.sink)(StructuredEvent::PromptEchoObserved {
            session_id: shared.session_id,
            submission_id: msg_uuid.to_owned(),
        });
    }
}

fn handle_result_frame(shared: &SharedState, tracker: &mut StreamTracker, v: &Value) {
    if let Some(sid) = v
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sid.clone_into(&mut lock(&shared.native_session_id));
    }

    let model = v
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| (!tracker.current_model.is_empty()).then(|| tracker.current_model.clone()))
        .or_else(|| lock(&shared.active_model).clone())
        .unwrap_or_default();

    let result_window = extract_claude_context_window(v, &model);
    if result_window > 0 {
        tracker.last_context_window = result_window;
    }

    // Claude's `result.usage` accumulates tokens across every API call in the turn.
    // Prefer the last individual API call's usage (`message_start` / `assistant`) and enrich it
    // with the context window reported by `result.modelUsage`. Only fall back to `result.usage`
    // when no per-call usage frame arrived during this turn (e.g. legacy fixtures).
    if let Some(mut last_call) = tracker.last_call_usage.take() {
        if last_call.context_window_tokens == 0 && tracker.last_context_window > 0 {
            last_call.context_window_tokens = tracker.last_context_window;
        }
        if last_call.model.is_empty() && !model.is_empty() {
            last_call.model.clone_from(&model);
        }
        (shared.sink)(StructuredEvent::ContextUsage {
            session_id: shared.session_id,
            usage: last_call,
        });
    } else if let Some(usage) = extract_claude_usage(v, &model) {
        (shared.sink)(StructuredEvent::ContextUsage {
            session_id: shared.session_id,
            usage,
        });
    }

    let subtype = v
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or("success");
    let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
        || (subtype != "success" && !subtype.is_empty());
    let error_text = if is_error {
        v.get("errors")
            .and_then(Value::as_array)
            .and_then(|arr| {
                let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                (!parts.is_empty()).then(|| parts.join("; "))
            })
            .or_else(|| v.get("result").and_then(Value::as_str).map(str::to_owned))
            .or_else(|| Some(subtype.to_owned()))
    } else {
        None
    };

    let active_turn_id = lock(&shared.active_turn_id).clone();
    let answered = v
        .get("user_message_uuid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if shared.steer_unread.load(Ordering::Acquire)
        && answered.is_some_and(|id| id != active_turn_id)
    {
        return;
    }
    let turn_id = answered.map_or(active_turn_id, str::to_owned);
    let leaf_uuid = v
        .get("uuid")
        .or_else(|| v.get("leaf_uuid"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    shared.idle.store(true, Ordering::Release);
    shared.turn_active.store(false, Ordering::Release);
    let already_emitted = shared.turn_finished_emitted.swap(true, Ordering::AcqRel);
    let should_emit = if !already_emitted {
        if is_error {
            shared
                .turn_finished_was_error
                .store(true, Ordering::Release);
        }
        true
    } else if is_error && !shared.turn_finished_was_error.swap(true, Ordering::AcqRel) {
        // `session_state_changed: idle` arrived before `result { is_error: true }`; propagate
        // the error details so callers never drop real turn failures.
        true
    } else {
        false
    };
    if should_emit {
        (shared.sink)(StructuredEvent::TurnFinished {
            session_id: shared.session_id,
            turn_id,
            is_error,
            error_text,
            leaf_uuid,
        });
    }
}

fn handle_rate_limit_frame(shared: &SharedState, v: &Value) {
    let info = v.get("rate_limit_info").unwrap_or(v);
    let status = info
        .get("status")
        .or_else(|| v.get("status"))
        .and_then(Value::as_str)
        .map(str::trim);
    // Real Claude Code emits `rate_limit_event` with `status: "allowed"` / `"allowed_warning"` on
    // normal turns. Emit `RateLimited` ONLY when status is `"rejected"` (or an explicit rate-limit
    // status/message when status is absent in legacy fixtures).
    if let Some(st) = status {
        if !st.eq_ignore_ascii_case("rejected")
            && !st.eq_ignore_ascii_case("rate_limited")
            && !st.eq_ignore_ascii_case("limited")
        {
            return;
        }
    } else if info.get("message").is_none()
        && v.get("message").is_none()
        && info.get("error").is_none()
        && v.get("error").is_none()
    {
        return;
    }
    let reset_at_secs = json_u64_opt(info, "resetsAt")
        .or_else(|| json_u64_opt(info, "resets_at"))
        .or_else(|| json_u64_opt(v, "reset_at"))
        .or_else(|| {
            info.pointer("/unifiedWindows/five_hour/resetsAt")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            info.pointer("/unifiedWindows/seven_day/resetsAt")
                .and_then(Value::as_u64)
        })
        .map(|ts| if ts > 10_000_000_000 { ts / 1000 } else { ts });
    let message = info
        .get("message")
        .or_else(|| v.get("message"))
        .or_else(|| info.get("error"))
        .or_else(|| v.get("error"))
        .or_else(|| info.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("rate limited")
        .to_owned();
    (shared.sink)(StructuredEvent::RateLimited {
        session_id: shared.session_id,
        reset_at_secs,
        message,
    });
}

fn record_and_emit_call_usage(
    shared: &SharedState,
    tracker: &mut StreamTracker,
    v: &Value,
    fallback_model: &str,
) {
    let Some(mut usage) = extract_claude_usage(v, fallback_model) else {
        return;
    };
    if usage.context_window_tokens > 0 {
        tracker.last_context_window = usage.context_window_tokens;
    } else if tracker.last_context_window > 0 {
        usage.context_window_tokens = tracker.last_context_window;
    }
    tracker.last_call_usage = Some(usage.clone());
    (shared.sink)(StructuredEvent::ContextUsage {
        session_id: shared.session_id,
        usage,
    });
}

fn extract_claude_context_window(v: &Value, model: &str) -> u64 {
    let mut context_window = v
        .get("usage")
        .and_then(|u| json_u64_opt(u, "context_window"))
        .or_else(|| json_u64_opt(v, "context_window"))
        .unwrap_or(0);
    if context_window == 0
        && let Some(model_usage) = v.get("modelUsage").and_then(Value::as_object)
    {
        let entry = (!model.is_empty())
            .then(|| model_usage.get(model))
            .flatten()
            .or_else(|| model_usage.values().next());
        if let Some(entry) = entry {
            context_window = json_u64_opt(entry, "contextWindow")
                .or_else(|| json_u64_opt(entry, "context_window"))
                .unwrap_or(0);
        }
    }
    context_window
}

fn extract_claude_usage(v: &Value, fallback_model: &str) -> Option<StructuredContextUsage> {
    let usage = v.get("usage")?;
    let mut model = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(fallback_model)
        .to_owned();

    if model.is_empty()
        && let Some(model_usage) = v.get("modelUsage").and_then(Value::as_object)
        && let Some((name, _)) = model_usage.iter().next()
    {
        model.clone_from(name);
    }

    let context_window = extract_claude_context_window(v, &model);

    let snap = StructuredContextUsage {
        input_tokens: json_u64(usage, "input_tokens"),
        cache_creation_input_tokens: json_u64(usage, "cache_creation_input_tokens"),
        cache_read_input_tokens: json_u64(usage, "cache_read_input_tokens"),
        output_tokens: json_u64(usage, "output_tokens"),
        context_window_tokens: context_window,
        model,
        captured_at_ms: now_ms(),
    };
    snap.has_usage().then_some(snap)
}

fn parse_claude_models(resp: &Value) -> Vec<StructuredModelOption> {
    let Some(arr) = resp.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry
            .get("value")
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = entry
            .get("displayName")
            .or_else(|| entry.get("display_name"))
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let resolved_model = entry
            .get("resolvedModel")
            .or_else(|| entry.get("resolved_model"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let supported_effort_levels: Vec<String> = entry
            .get("supportedEffortLevels")
            .or_else(|| entry.get("supported_effort_levels"))
            .and_then(Value::as_array)
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let supports_effort = entry
            .get("supportsEffort")
            .or_else(|| entry.get("supports_effort"))
            .and_then(Value::as_bool)
            .unwrap_or(!supported_effort_levels.is_empty());
        out.push(StructuredModelOption {
            id: id.to_owned(),
            display_name,
            resolved_model,
            supports_effort,
            supported_effort_levels,
            supports_fast_mode: entry
                .get("supportsFastMode")
                .or_else(|| entry.get("supports_fast_mode"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            supports_auto_mode: entry
                .get("supportsAutoMode")
                .or_else(|| entry.get("supports_auto_mode"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            disabled: entry
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    out
}

fn parse_claude_capabilities(resp: &Value) -> Vec<String> {
    if let Some(arr) = resp.get("capabilities").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    if let Some(obj) = resp.get("capabilities").and_then(Value::as_object) {
        return obj
            .iter()
            .filter(|(_, val)| val.as_bool().unwrap_or(true))
            .map(|(k, _)| k.clone())
            .collect();
    }
    Vec::new()
}

fn build_pending_prompt_from_claude(
    request_id: &str,
    subtype: &str,
    req: &Value,
    tool_input: &Value,
) -> StructuredPendingPrompt {
    if subtype == "can_use_tool" {
        let tool_name = req
            .get("tool_name")
            .or_else(|| req.get("toolName"))
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let summary = summarize_tool_input(tool_name, tool_input);
        let title = format!("Approve {tool_name}");
        return StructuredPendingPrompt {
            request_id: request_id.to_owned(),
            kind: "permission".to_owned(),
            title: clamp_meta_text(&title),
            text: clamp_chat_text(&summary),
            tool_name: clamp_meta_text(tool_name),
            options: Vec::new(),
            multi_select: false,
        };
    }

    let title = req
        .get("title")
        .or_else(|| req.get("header"))
        .and_then(Value::as_str)
        .unwrap_or("Question");
    let text = req
        .get("question")
        .or_else(|| req.get("message"))
        .or_else(|| req.get("prompt"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let multi_select = req
        .get("multiSelect")
        .or_else(|| req.get("multi_select"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut options = Vec::new();
    if let Some(arr) = req.get("options").and_then(Value::as_array) {
        for opt in arr.iter().take(MAX_QUESTION_OPTIONS) {
            if let Some(label) = opt.as_str() {
                options.push(ChatQuestionOption {
                    label: clamp_meta_text(label),
                    description: String::new(),
                });
            } else if let Some(label) = opt.get("label").and_then(Value::as_str) {
                let description = opt.get("description").and_then(Value::as_str).unwrap_or("");
                options.push(ChatQuestionOption {
                    label: clamp_meta_text(label),
                    description: clamp_meta_text(description),
                });
            }
        }
    }
    StructuredPendingPrompt {
        request_id: request_id.to_owned(),
        kind: "question".to_owned(),
        title: clamp_meta_text(title),
        text: clamp_chat_text(text),
        tool_name: clamp_meta_text(subtype),
        options,
        multi_select,
    }
}

fn build_claude_inbound_reply(
    subtype: &str,
    tool_input: &Value,
    approved: bool,
    answer: Option<&str>,
    options: &[String],
) -> Value {
    if subtype == "can_use_tool" {
        if approved {
            let updated_input = if tool_input.is_object() {
                tool_input.clone()
            } else {
                json!({})
            };
            json!({
                "behavior": "allow",
                "updatedInput": updated_input,
            })
        } else {
            json!({
                "behavior": "deny",
                "message": answer.unwrap_or("User denied tool use"),
            })
        }
    } else if approved {
        json!({
            "approved": true,
            "answer": answer.unwrap_or(""),
            "selected_options": options,
        })
    } else {
        json!({
            "approved": false,
            "message": answer.unwrap_or("Cancelled by user"),
        })
    }
}

fn extract_tool_file_path(input: &Value) -> String {
    for key in ["file_path", "path", "notebook_path", "target_file"] {
        if let Some(path) = input.get(key).and_then(Value::as_str)
            && !path.trim().is_empty()
        {
            return path.trim().to_owned();
        }
    }
    String::new()
}

fn summarize_tool_input(tool_name: &str, input: &Value) -> String {
    if let Some(cmd) = input.get("command").and_then(Value::as_str)
        && !cmd.trim().is_empty()
    {
        return cmd.trim().to_owned();
    }
    if let Some(desc) = input.get("description").and_then(Value::as_str)
        && !desc.trim().is_empty()
    {
        return desc.trim().to_owned();
    }
    if let Some(path) = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
        && !path.trim().is_empty()
    {
        return path.trim().to_owned();
    }
    if input.is_null() {
        return tool_name.to_owned();
    }
    serde_json::to_string(input).unwrap_or_else(|_| tool_name.to_owned())
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for block in arr {
            if let Some(s) = block.as_str() {
                if !s.is_empty() {
                    parts.push(s.to_owned());
                }
            } else if let Some(t) = block.get("text").and_then(Value::as_str)
                && !t.is_empty()
            {
                parts.push(t.to_owned());
            }
        }
        return parts.join("\n");
    }
    serde_json::to_string(content).unwrap_or_default()
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i.saturating_add(1));
    bytes.get(start..end).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn make_shared() -> (Arc<SharedState>, mpsc::Receiver<StructuredEvent>) {
        let (tx, rx) = mpsc::channel();
        let sink: EventSink = Arc::new(move |ev| {
            tx.send(ev).ok();
        });
        let shared = Arc::new(SharedState {
            session_id: SessionId(7),
            native_session_id: Mutex::new(String::new()),
            active_model: Mutex::new(Some("claude-sonnet-4-6".to_owned())),
            idle: AtomicBool::new(false),
            turn_active: AtomicBool::new(true),
            turn_finished_emitted: AtomicBool::new(false),
            turn_finished_was_error: AtomicBool::new(false),
            steer_unread: AtomicBool::new(false),
            active_turn_id: Mutex::new("turn-1".to_owned()),
            auto_approve: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            next_request_id: AtomicU64::new(1),
            next_msg_seq: AtomicU64::new(1),
            stdin: Mutex::new(None),
            pending_controls: Mutex::new(HashMap::new()),
            pending_inbound: Mutex::new(HashMap::new()),
            child: Mutex::new(None),
            stderr_capture: Mutex::new(None),
            sink,
        });
        (shared, rx)
    }

    #[test]
    fn multi_call_turn_reports_last_api_call_usage_not_cumulative_result_sum() {
        let (shared, rx) = make_shared();
        let mut tracker = StreamTracker::new();

        // Call 1: 40k context
        handle_claude_frame(
            &shared,
            &mut tracker,
            &json!({
                "type": "assistant",
                "message": {
                    "id": "msg-1",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 10_000,
                        "cache_creation_input_tokens": 30_000,
                        "cache_read_input_tokens": 0,
                        "output_tokens": 200
                    },
                    "content": [{ "type": "tool_use", "id": "tu-1", "name": "Read", "input": {} }]
                }
            }),
        );
        // Call 2 (final call in turn): 60k context
        handle_claude_frame(
            &shared,
            &mut tracker,
            &json!({
                "type": "assistant",
                "message": {
                    "id": "msg-2",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 2_000,
                        "cache_creation_input_tokens": 8_000,
                        "cache_read_input_tokens": 50_000,
                        "output_tokens": 450
                    },
                    "content": [{ "type": "text", "text": "Done" }]
                }
            }),
        );
        // Result frame carries CUMULATIVE sum across many tool calls (704k = 352% of 200k!)
        handle_claude_frame(
            &shared,
            &mut tracker,
            &json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "usage": {
                    "input_tokens": 100_000,
                    "cache_creation_input_tokens": 40_000,
                    "cache_read_input_tokens": 564_000,
                    "output_tokens": 5_000
                },
                "modelUsage": {
                    "claude-sonnet-4-6": { "contextWindow": 200_000 }
                }
            }),
        );

        let usages: Vec<StructuredContextUsage> = rx
            .try_iter()
            .filter_map(|ev| match ev {
                StructuredEvent::ContextUsage { usage, .. } => Some(usage),
                _ => None,
            })
            .collect();
        let last = usages.last().expect("expected final ContextUsage");
        assert_eq!(last.input_tokens, 2_000);
        assert_eq!(last.cache_creation_input_tokens, 8_000);
        assert_eq!(last.cache_read_input_tokens, 50_000);
        assert_eq!(last.used_tokens(), 60_000);
        assert_eq!(last.context_window_tokens, 200_000);
        assert_eq!(
            crate::bots::rollover::context_usage_pct(&last.to_proto()),
            Some(30)
        );
        assert!(
            usages.iter().all(|u| u.used_tokens() <= 60_000),
            "cumulative result.usage (704k / 352%) must never be emitted: {usages:?}"
        );

        // Next turn inherits cached context_window = 200_000 on its first assistant call.
        handle_claude_frame(
            &shared,
            &mut tracker,
            &json!({
                "type": "assistant",
                "message": {
                    "id": "msg-3",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 1_000,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 61_000,
                        "output_tokens": 100
                    },
                    "content": [{ "type": "text", "text": "Next turn" }]
                }
            }),
        );
        let next = rx
            .try_iter()
            .find_map(|ev| match ev {
                StructuredEvent::ContextUsage { usage, .. } => Some(usage),
                _ => None,
            })
            .expect("expected next-turn ContextUsage");
        assert_eq!(next.used_tokens(), 62_000);
        assert_eq!(next.context_window_tokens, 200_000);
    }
}
