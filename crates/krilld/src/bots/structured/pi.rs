//! Pi coding-agent structured NDJSON RPC (`pi --mode rpc`) driver.
//!
//! Pure-`std` stdio implementation matching Pi's headless RPC protocol (`rpc-types.d.ts` /
//! `rpc-mode.js`):
//! - Launch: `pi --mode rpc` with `PI_NO_PTY=1`, optional `--approve` (`Permission::Yolo`),
//!   `--append-system-prompt`, `--agent-dir`, `--session`, `--model`, `--thinking`.
//! - Handshake: `get_state` (captures native session file/id, active model, thinking level) +
//!   best-effort `get_available_models` (populates live model catalog and `(provider, modelId)`
//!   lookup table).
//! - Turns: `prompt` (with immediate preflight response), `steer`, `abort`.
//! - Live zero-restart options: `set_model` (`{provider, modelId}`) and `set_thinking_level`.
//! - Streaming events: `message_update` (`text_delta` / `thinking_delta`), `message_end`,
//!   `tool_execution_start` / `tool_execution_end`, `agent_settled` / `agent_end`, and
//!   `extension_ui_request` dialogs bridged via `extension_ui_response`.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufReader, Read, Write};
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

use crate::session::lock;

use super::{
    BoundedLine, EventSink, LiveOptionApply, MAX_NDJSON_LINE_BYTES, StructuredContextUsage,
    StructuredDriver, StructuredEvent, StructuredLaunchConfig, StructuredModelOption,
    StructuredPendingPrompt, StructuredSendOutcome, clamp_chat_text, clamp_meta_text, json_u64,
    json_u64_opt, now_ms, prepare_background_command, read_bounded_line, spawn_stderr_drain,
    spawn_structured_process,
};

const MAX_PENDING_RPC: usize = 256;
const PI_THINKING_LEVELS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

/// Builds deterministic CLI arguments for spawning `pi --mode rpc`.
#[must_use]
pub fn build_pi_launch_args(cfg: &StructuredLaunchConfig) -> Vec<String> {
    let mut args = vec!["--mode".to_owned(), "rpc".to_owned()];
    if cfg.permission == Permission::Yolo && !cfg.extra_args.iter().any(|a| a == "--approve") {
        args.push("--approve".to_owned());
    }
    if let Some(home) = cfg.account_home.as_deref()
        && !home.as_os_str().is_empty()
    {
        args.push("--agent-dir".to_owned());
        args.push(home.to_string_lossy().into_owned());
    }
    if let Some(resume_id) = cfg
        .resume_native_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--session".to_owned());
        args.push(resume_id.to_owned());
    }
    if let Some(model) = cfg
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }
    if let Some(effort) = cfg
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--thinking".to_owned());
        args.push(map_effort_for_pi(effort).to_owned());
    }
    if let Some(sys) = cfg
        .append_system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--append-system-prompt".to_owned());
        args.push(sys.to_owned());
    }
    args.extend(cfg.extra_args.iter().cloned());
    args
}

/// Builds the configured [`std::process::Command`] for spawning `pi --mode rpc`.
pub(crate) fn build_pi_command(cfg: &StructuredLaunchConfig) -> io::Result<std::process::Command> {
    let args = build_pi_launch_args(cfg);
    let (mut cmd, _path) =
        prepare_background_command("pi", cfg.binary.as_deref(), cfg.search_path.as_deref())?;
    cmd.args(&args);
    if !cfg.cwd.as_os_str().is_empty() && cfg.cwd.is_dir() {
        cmd.current_dir(&cfg.cwd);
    }
    cmd.env("PI_NO_PTY", "1");
    for (k, v) in &cfg.extra_env {
        cmd.env(k, v);
    }
    Ok(cmd)
}

#[derive(Debug, Clone)]
struct PiCatalogEntry {
    provider: String,
    model_id: String,
    context_window: u64,
}

#[derive(Debug, Clone)]
struct PiRpcResponse {
    success: bool,
    data: Value,
    error: Option<String>,
}

enum CallError {
    Io(io::Error),
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UiWaitState {
    Pending,
    Resolved,
    Cancelled,
}

#[derive(Debug)]
struct PendingUiRequest {
    method: String,
    options: Vec<String>,
    gate: Arc<(Mutex<UiWaitState>, Condvar)>,
}

struct SharedState {
    session_id: SessionId,
    native_session_id: Mutex<String>,
    active_provider: Mutex<Option<String>>,
    active_model: Mutex<Option<String>>,
    context_window_tokens: AtomicU64,
    catalog: Mutex<Vec<PiCatalogEntry>>,
    active_turn_id: Mutex<String>,
    last_error_text: Mutex<Option<String>>,
    turn_active: AtomicBool,
    turn_finished_emitted: AtomicBool,
    auto_approve: AtomicBool,
    idle: AtomicBool,
    closed: AtomicBool,
    shutting_down: AtomicBool,
    next_req_id: AtomicU64,
    next_item_seq: AtomicU64,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    pending_rpc: Mutex<HashMap<String, mpsc::Sender<PiRpcResponse>>>,
    pending_ui: Mutex<HashMap<String, PendingUiRequest>>,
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
                "pi rpc stdin is closed",
            ));
        };
        writer.write_all(serialized.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()
    }

    fn call(
        &self,
        mut command: serde_json::Map<String, Value>,
        timeout: Duration,
    ) -> Result<Value, CallError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CallError::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "pi rpc driver is closed",
            )));
        }
        let seq = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let req_id = format!("pi-req-{seq}");
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = lock(&self.pending_rpc);
            if pending.len() >= MAX_PENDING_RPC {
                return Err(CallError::Io(io::Error::other(
                    "too many pending pi RPC commands",
                )));
            }
            pending.insert(req_id.clone(), tx);
        }
        command.insert("id".to_owned(), Value::String(req_id.clone()));
        let frame = Value::Object(command);
        if let Err(err) = self.write_ndjson(&frame) {
            lock(&self.pending_rpc).remove(&req_id);
            return Err(CallError::Io(err));
        }
        match rx.recv_timeout(timeout) {
            Ok(resp) if resp.success => Ok(resp.data),
            Ok(resp) => Err(CallError::Rejected(
                resp.error
                    .unwrap_or_else(|| "pi RPC command rejected".to_owned()),
            )),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.pending_rpc).remove(&req_id);
                Err(CallError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "pi RPC command timed out",
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&self.pending_rpc).remove(&req_id);
                Err(CallError::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "pi RPC response channel closed",
                )))
            }
        }
    }

    fn fail_all_pending_waiters(&self, reason: &str) {
        let pending: Vec<_> = std::mem::take(&mut *lock(&self.pending_rpc))
            .into_values()
            .collect();
        for tx in pending {
            tx.send(PiRpcResponse {
                success: false,
                data: Value::Null,
                error: Some(reason.to_owned()),
            })
            .ok();
        }
        let ui: Vec<_> = std::mem::take(&mut *lock(&self.pending_ui))
            .into_values()
            .collect();
        for entry in ui {
            let (mutex, cv) = &*entry.gate;
            *lock(mutex) = UiWaitState::Cancelled;
            cv.notify_all();
        }
    }

    fn resolve_provider_and_model(&self, raw: &str) -> Option<(String, String, u64)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let catalog = lock(&self.catalog);
        // 1. Exact `provider/modelId` match in catalog (handles nested slashes in modelId too).
        if let Some(entry) = catalog
            .iter()
            .find(|e| format!("{}/{}", e.provider, e.model_id) == trimmed)
        {
            return Some((
                entry.provider.clone(),
                entry.model_id.clone(),
                entry.context_window,
            ));
        }
        // 2. Explicit `provider/modelId` split.
        if let Some((prov, mid)) = trimmed.split_once('/')
            && !prov.trim().is_empty()
            && !mid.trim().is_empty()
        {
            return Some((prov.trim().to_owned(), mid.trim().to_owned(), 0));
        }
        // 3. Bare `modelId` match in catalog (preferring active provider when ambiguous).
        let active_prov = lock(&self.active_provider).clone();
        if let Some(ref prov) = active_prov
            && let Some(entry) = catalog
                .iter()
                .find(|e| e.provider == *prov && e.model_id == trimmed)
        {
            return Some((
                entry.provider.clone(),
                entry.model_id.clone(),
                entry.context_window,
            ));
        }
        if let Some(entry) = catalog.iter().find(|e| e.model_id == trimmed) {
            return Some((
                entry.provider.clone(),
                entry.model_id.clone(),
                entry.context_window,
            ));
        }
        // 4. Fall back to active provider if known.
        active_prov.map(|prov| (prov, trimmed.to_owned(), 0))
    }
}

/// Pure-`std` Pi `--mode rpc` NDJSON stdio driver.
pub struct PiRpcDriver {
    pid: u32,
    control_timeout: Duration,
    shared: Arc<SharedState>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for PiRpcDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PiRpcDriver")
            .field("pid", &self.pid)
            .field("session_id", &self.shared.session_id)
            .field("idle", &self.shared.idle.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for PiRpcDriver {
    fn drop(&mut self) {
        self.shutdown(Duration::from_millis(500));
    }
}

impl PiRpcDriver {
    /// Spawns `pi --mode rpc` and completes the `get_state` / `get_available_models` handshake.
    pub fn spawn(cfg: &StructuredLaunchConfig, sink: EventSink) -> io::Result<Self> {
        let mut cmd = build_pi_command(cfg)?;
        let mut process = spawn_structured_process(&mut cmd)?;
        let pid = process.id();
        let stdin = process
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("pi rpc stdin unavailable"))?;
        let stdout = process
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("pi rpc stdout unavailable"))?;
        let stderr_capture = process
            .stderr
            .take()
            .map(|pipe| spawn_stderr_drain(format!("pi-stderr-{}", cfg.session_id.0), pipe));

        Self::start_with_streams(cfg, stdout, stdin, pid, Some(process), stderr_capture, sink)
    }

    /// Constructs a [`PiRpcDriver`] over arbitrary `Read`/`Write` pipes for unit tests.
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
        Self::start_with_streams(cfg, stdout, stdin, pid, None, None, sink)
    }

    fn start_with_streams<R, W>(
        cfg: &StructuredLaunchConfig,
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
        let shared = Arc::new(SharedState {
            session_id: cfg.session_id,
            native_session_id: Mutex::new(cfg.resume_native_id.clone().unwrap_or_default()),
            active_provider: Mutex::new(None),
            active_model: Mutex::new(cfg.model.clone()),
            context_window_tokens: AtomicU64::new(0),
            catalog: Mutex::new(Vec::new()),
            active_turn_id: Mutex::new(String::new()),
            last_error_text: Mutex::new(None),
            turn_active: AtomicBool::new(false),
            turn_finished_emitted: AtomicBool::new(false),
            auto_approve: AtomicBool::new(cfg.permission == Permission::Yolo),
            idle: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            next_req_id: AtomicU64::new(1),
            next_item_seq: AtomicU64::new(1),
            stdin: Mutex::new(Some(Box::new(stdin))),
            pending_rpc: Mutex::new(HashMap::new()),
            pending_ui: Mutex::new(HashMap::new()),
            child: Mutex::new(child),
            stderr_capture: Mutex::new(stderr_capture),
            sink,
        });

        let reader_shared = Arc::clone(&shared);
        let reader_handle = std::thread::Builder::new()
            .name(format!("pi-stdout-{}", cfg.session_id.0))
            .spawn(move || run_stdout_loop(&reader_shared, stdout))?;

        let driver = Self {
            pid,
            control_timeout: cfg.control_timeout(),
            shared,
            reader_thread: Mutex::new(Some(reader_handle)),
        };

        let init_timeout = cfg.initialize_timeout();
        let (native_id, models) = match driver.initialize(init_timeout) {
            Ok(info) => info,
            Err(err) => {
                driver.shutdown(Duration::from_millis(500));
                return Err(err);
            }
        };

        (driver.shared.sink)(StructuredEvent::SessionInitialized {
            session_id: cfg.session_id,
            provider: "pi".to_owned(),
            native_id,
            account_home: cfg.account_home.clone(),
            models,
            capabilities: vec![
                "pi_rpc".to_owned(),
                "set_model".to_owned(),
                "set_thinking_level".to_owned(),
                "steer".to_owned(),
                "abort".to_owned(),
            ],
        });

        Ok(driver)
    }

    fn initialize(&self, timeout: Duration) -> io::Result<(String, Vec<StructuredModelOption>)> {
        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("get_state".to_owned()));
        let state = self.shared.call(cmd, timeout).map_err(|err| match err {
            CallError::Io(e) => e,
            CallError::Rejected(msg) => io::Error::other(format!("pi get_state rejected: {msg}")),
        })?;

        let native_id = state
            .get("sessionFile")
            .or_else(|| state.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || lock(&self.shared.native_session_id).clone(),
                str::to_owned,
            );
        if !native_id.is_empty() {
            lock(&self.shared.native_session_id).clone_from(&native_id);
        }

        if let Some(model) = state.get("model") {
            let prov = model
                .get("provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mid = model
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(p) = prov {
                *lock(&self.shared.active_provider) = Some(p.to_owned());
            }
            if let Some(m) = mid {
                let full = prov.map_or_else(|| m.to_owned(), |p| format!("{p}/{m}"));
                *lock(&self.shared.active_model) = Some(full);
            }
            if let Some(ctx_win) = json_u64_opt(model, "contextWindow") {
                self.shared
                    .context_window_tokens
                    .store(ctx_win, Ordering::Release);
            }
        }

        // Best-effort `get_available_models` so composer model picker & `set_model` have the catalog.
        let mut models_cmd = serde_json::Map::new();
        models_cmd.insert(
            "type".to_owned(),
            Value::String("get_available_models".to_owned()),
        );
        let list_timeout = timeout.min(Duration::from_secs(5));
        let models = if let Ok(resp) = self.shared.call(models_cmd, list_timeout) {
            let (opts, catalog) = parse_pi_models(&resp);
            *lock(&self.shared.catalog) = catalog;
            opts
        } else {
            Vec::new()
        };

        Ok((native_id, models))
    }

    /// Queries Pi's live `get_available_models` catalog on demand.
    pub fn list_models(&self) -> io::Result<Vec<StructuredModelOption>> {
        let mut cmd = serde_json::Map::new();
        cmd.insert(
            "type".to_owned(),
            Value::String("get_available_models".to_owned()),
        );
        let resp = self
            .shared
            .call(cmd, self.control_timeout)
            .map_err(|err| match err {
                CallError::Io(e) => e,
                CallError::Rejected(msg) => io::Error::other(msg),
            })?;
        let (opts, catalog) = parse_pi_models(&resp);
        *lock(&self.shared.catalog) = catalog;
        Ok(opts)
    }

    /// Returns a redacted byte count of captured stderr lines for diagnostics.
    #[must_use]
    pub fn stderr_len(&self) -> usize {
        lock(&self.shared.stderr_capture)
            .as_ref()
            .map_or(0, |buf| lock(buf).len())
    }
}

impl StructuredDriver for PiRpcDriver {
    fn provider(&self) -> &'static str {
        "pi"
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn native_session_id(&self) -> Option<String> {
        let id = lock(&self.shared.native_session_id).clone();
        (!id.is_empty()).then_some(id)
    }

    fn is_idle(&self) -> bool {
        self.shared.idle.load(Ordering::Acquire) && lock(&self.shared.pending_ui).is_empty()
    }

    fn send_prompt(
        &self,
        submission_id: &str,
        prompt: &str,
        steer: bool,
    ) -> io::Result<StructuredSendOutcome> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(StructuredSendOutcome::ProvablyUnwritten {
                reason: "pi rpc driver has already exited".to_owned(),
            });
        }

        if steer && !self.shared.idle.load(Ordering::Acquire) {
            let mut cmd = serde_json::Map::new();
            cmd.insert("type".to_owned(), Value::String("steer".to_owned()));
            cmd.insert("message".to_owned(), Value::String(prompt.to_owned()));
            match self.shared.call(cmd, self.control_timeout) {
                Ok(_) => {
                    let turn_id = lock(&self.shared.active_turn_id).clone();
                    (self.shared.sink)(StructuredEvent::PromptEchoObserved {
                        session_id: self.shared.session_id,
                        submission_id: submission_id.to_owned(),
                    });
                    return Ok(StructuredSendOutcome::Accepted {
                        turn_id: (!turn_id.is_empty())
                            .then_some(turn_id)
                            .or_else(|| Some(submission_id.to_owned())),
                        steered: true,
                    });
                }
                Err(CallError::Io(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
                    ) =>
                {
                    return Ok(StructuredSendOutcome::ProvablyUnwritten {
                        reason: format!("pi rpc stdin closed before steer: {}", err.kind()),
                    });
                }
                Err(CallError::Rejected(_)) => {
                    // Turn settled before steer reached Pi; fall through to normal `prompt`.
                }
                Err(CallError::Io(err)) => return Err(err),
            }
        }

        self.shared.idle.store(false, Ordering::Release);
        self.shared.turn_active.store(true, Ordering::Release);
        self.shared
            .turn_finished_emitted
            .store(false, Ordering::Release);
        *lock(&self.shared.last_error_text) = None;
        submission_id.clone_into(&mut lock(&self.shared.active_turn_id));

        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("prompt".to_owned()));
        cmd.insert("message".to_owned(), Value::String(prompt.to_owned()));
        if steer {
            cmd.insert(
                "streamingBehavior".to_owned(),
                Value::String("steer".to_owned()),
            );
        }

        match self.shared.call(cmd, self.control_timeout) {
            Ok(data) => {
                (self.shared.sink)(StructuredEvent::PromptEchoObserved {
                    session_id: self.shared.session_id,
                    submission_id: submission_id.to_owned(),
                });
                // Slash/extension commands return `disposition: "handled"` with no agent run.
                if data
                    .get("disposition")
                    .and_then(Value::as_str)
                    .is_some_and(|d| d.eq_ignore_ascii_case("handled"))
                {
                    finish_pi_turn(&self.shared, false, None);
                }
                Ok(StructuredSendOutcome::Accepted {
                    turn_id: Some(submission_id.to_owned()),
                    steered: steer,
                })
            }
            Err(CallError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
                ) =>
            {
                self.shared.idle.store(true, Ordering::Release);
                self.shared.turn_active.store(false, Ordering::Release);
                Ok(StructuredSendOutcome::ProvablyUnwritten {
                    reason: format!("pi rpc stdin closed before prompt: {}", err.kind()),
                })
            }
            Err(CallError::Rejected(msg)) => {
                self.shared.idle.store(true, Ordering::Release);
                self.shared.turn_active.store(false, Ordering::Release);
                Err(io::Error::other(format!("pi prompt rejected: {msg}")))
            }
            Err(CallError::Io(err)) => {
                self.shared.idle.store(true, Ordering::Release);
                self.shared.turn_active.store(false, Ordering::Release);
                Err(err)
            }
        }
    }

    fn set_model(&self, model: &str) -> io::Result<LiveOptionApply> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "model must not be empty",
            ));
        }
        let Some((provider, model_id, catalog_ctx)) =
            self.shared.resolve_provider_and_model(trimmed)
        else {
            return Ok(LiveOptionApply::Unsupported {
                reason: format!("cannot resolve Pi provider for model '{trimmed}'"),
            });
        };
        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("set_model".to_owned()));
        cmd.insert("provider".to_owned(), Value::String(provider.clone()));
        cmd.insert("modelId".to_owned(), Value::String(model_id.clone()));
        match self.shared.call(cmd, self.control_timeout) {
            Ok(data) => {
                *lock(&self.shared.active_provider) = Some(provider.clone());
                let full = format!("{provider}/{model_id}");
                *lock(&self.shared.active_model) = Some(full.clone());
                if let Some(ctx_win) = json_u64_opt(&data, "contextWindow")
                    .or_else(|| (catalog_ctx > 0).then_some(catalog_ctx))
                {
                    self.shared
                        .context_window_tokens
                        .store(ctx_win, Ordering::Release);
                }
                Ok(LiveOptionApply::Applied {
                    model: Some(full),
                    effort: None,
                })
            }
            Err(CallError::Rejected(reason)) => Ok(LiveOptionApply::Unsupported { reason }),
            Err(CallError::Io(err)) => Err(err),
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
        let level = map_effort_for_pi(trimmed);
        let mut cmd = serde_json::Map::new();
        cmd.insert(
            "type".to_owned(),
            Value::String("set_thinking_level".to_owned()),
        );
        cmd.insert("level".to_owned(), Value::String(level.to_owned()));
        match self.shared.call(cmd, self.control_timeout) {
            Ok(_) => Ok(LiveOptionApply::Applied {
                model: None,
                effort: Some(trimmed.to_owned()),
            }),
            Err(CallError::Rejected(reason)) => Ok(LiveOptionApply::Unsupported { reason }),
            Err(CallError::Io(err)) => Err(err),
        }
    }

    fn set_permission_mode(&self, mode: Permission) -> io::Result<()> {
        self.shared
            .auto_approve
            .store(mode == Permission::Yolo, Ordering::Release);
        Ok(())
    }

    fn respond_prompt(
        &self,
        request_id: &str,
        approved: bool,
        answer: Option<&str>,
        options: &[String],
    ) -> io::Result<()> {
        let entry = lock(&self.shared.pending_ui)
            .remove(request_id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no pending pi UI prompt for request_id {request_id}"),
                )
            })?;
        let frame = match entry.method.as_str() {
            "confirm" => json!({
                "type": "extension_ui_response",
                "id": request_id,
                "confirmed": approved,
            }),
            "select" | "input" | "editor" => {
                if approved {
                    let chosen = options
                        .first()
                        .map(String::as_str)
                        .or(answer)
                        .or_else(|| entry.options.first().map(String::as_str))
                        .unwrap_or("");
                    json!({
                        "type": "extension_ui_response",
                        "id": request_id,
                        "value": chosen,
                    })
                } else {
                    json!({
                        "type": "extension_ui_response",
                        "id": request_id,
                        "cancelled": true,
                    })
                }
            }
            _ => json!({
                "type": "extension_ui_response",
                "id": request_id,
                "cancelled": !approved,
            }),
        };
        let write_res = self.shared.write_ndjson(&frame);
        let (mutex, cv) = &*entry.gate;
        *lock(mutex) = UiWaitState::Resolved;
        cv.notify_all();
        write_res
    }

    fn interrupt(&self) -> io::Result<()> {
        let mut cmd = serde_json::Map::new();
        cmd.insert("type".to_owned(), Value::String("abort".to_owned()));
        match self.shared.call(cmd, self.control_timeout) {
            Ok(_) | Err(CallError::Rejected(_)) => Ok(()),
            Err(CallError::Io(err)) => Err(err),
        }
    }

    fn shutdown(&self, timeout: Duration) {
        let already = self.shared.shutting_down.swap(true, Ordering::AcqRel);
        self.shared.closed.store(true, Ordering::Release);
        // Closing stdin causes `pi --mode rpc` to dispose cleanly via `onInputEnd`.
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

fn run_stdout_loop<R: Read>(shared: &Arc<SharedState>, stdout: R) {
    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::with_capacity(4096);

    loop {
        match read_bounded_line(&mut reader, &mut line_buf, MAX_NDJSON_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::Oversized) => {
                tracing::warn!(
                    session = shared.session_id.0,
                    "discarded oversized pi rpc NDJSON line"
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
                handle_pi_message(shared, &value);
            }
            Err(err) => {
                if err.kind() != io::ErrorKind::Interrupted {
                    tracing::warn!(
                        session = shared.session_id.0,
                        kind = ?err.kind(),
                        "pi rpc stdout reader ended on io error"
                    );
                    break;
                }
            }
        }
    }

    shared.closed.store(true, Ordering::Release);
    shared.idle.store(true, Ordering::Release);
    shared.fail_all_pending_waiters("pi rpc stdout closed");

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

fn handle_pi_message(shared: &SharedState, msg: &Value) {
    let Some(mtype) = msg.get("type").and_then(Value::as_str) else {
        return;
    };
    match mtype {
        "response" => {
            let Some(id) = msg.get("id").and_then(Value::as_str) else {
                return;
            };
            let Some(tx) = lock(&shared.pending_rpc).remove(id) else {
                return;
            };
            let success = msg.get("success").and_then(Value::as_bool).unwrap_or(false);
            let data = msg.get("data").cloned().unwrap_or(Value::Null);
            let error = msg.get("error").and_then(Value::as_str).map(str::to_owned);
            tx.send(PiRpcResponse {
                success,
                data,
                error,
            })
            .ok();
        }
        "extension_ui_request" => {
            handle_pi_extension_ui_request(shared, msg);
        }
        "agent_start" => {
            shared.idle.store(false, Ordering::Release);
            shared.turn_active.store(true, Ordering::Release);
            shared.turn_finished_emitted.store(false, Ordering::Release);
        }
        "message_update" => {
            handle_pi_message_update(shared, msg);
        }
        "message_end" => {
            handle_pi_message_end(shared, msg);
        }
        "tool_execution_start" => {
            handle_pi_tool_start(shared, msg);
        }
        "tool_execution_end" => {
            handle_pi_tool_end(shared, msg);
        }
        "agent_end" => {
            let will_retry = msg
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !will_retry {
                let err = lock(&shared.last_error_text).clone();
                let is_error = err.is_some();
                finish_pi_turn(shared, is_error, err);
            }
        }
        "agent_settled" => {
            let aborted = msg.get("aborted").and_then(Value::as_bool).unwrap_or(false);
            let err = lock(&shared.last_error_text).clone();
            let is_error = err.is_some() && !aborted;
            finish_pi_turn(shared, is_error, err);
        }
        _ => {}
    }
}

fn handle_pi_extension_ui_request(shared: &SharedState, msg: &Value) {
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return;
    };
    if !matches!(method, "confirm" | "select" | "input" | "editor") {
        // Fire-and-forget UI status updates (`notify`, `setStatus`, `setWidget`, `setTitle`).
        return;
    }
    let Some(id) = msg
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    if method == "confirm" && shared.auto_approve.load(Ordering::Acquire) {
        let reply = json!({
            "type": "extension_ui_response",
            "id": id,
            "confirmed": true,
        });
        shared.write_ndjson(&reply).ok();
        return;
    }
    let title = msg
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Pi prompt")
        .to_owned();
    let text = msg
        .get("message")
        .or_else(|| msg.get("placeholder"))
        .or_else(|| msg.get("prefill"))
        .and_then(Value::as_str)
        .unwrap_or(&title)
        .to_owned();
    let raw_options: Vec<String> = msg
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let chat_options: Vec<ChatQuestionOption> = raw_options
        .iter()
        .take(MAX_QUESTION_OPTIONS)
        .map(|label| ChatQuestionOption {
            label: clamp_meta_text(label),
            description: String::new(),
        })
        .collect();
    let kind = if method == "confirm" {
        "permission"
    } else {
        "question"
    };
    let gate = Arc::new((Mutex::new(UiWaitState::Pending), Condvar::new()));
    lock(&shared.pending_ui).insert(
        id.to_owned(),
        PendingUiRequest {
            method: method.to_owned(),
            options: raw_options,
            gate,
        },
    );
    (shared.sink)(StructuredEvent::PermissionRequested {
        session_id: shared.session_id,
        req: StructuredPendingPrompt {
            request_id: id.to_owned(),
            kind: kind.to_owned(),
            title: clamp_meta_text(&title),
            text: clamp_chat_text(&text),
            tool_name: "pi".to_owned(),
            options: chat_options,
            multi_select: false,
        },
    });
}

fn handle_pi_message_update(shared: &SharedState, msg: &Value) {
    let turn_id = lock(&shared.active_turn_id).clone();
    if let Some(evt) = msg.get("assistantMessageEvent") {
        let etype = evt.get("type").and_then(Value::as_str).unwrap_or_default();
        match etype {
            "text_delta" => {
                if let Some(delta) = evt.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    (shared.sink)(StructuredEvent::StreamDelta {
                        session_id: shared.session_id,
                        turn_id,
                        is_reasoning: false,
                        text_delta: delta.to_owned(),
                    });
                }
            }
            "thinking_delta" => {
                if let Some(delta) = evt.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    (shared.sink)(StructuredEvent::StreamDelta {
                        session_id: shared.session_id,
                        turn_id,
                        is_reasoning: true,
                        text_delta: delta.to_owned(),
                    });
                }
            }
            "error" => {
                if let Some(err_msg) = evt
                    .pointer("/error/errorMessage")
                    .or_else(|| evt.get("errorMessage"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    *lock(&shared.last_error_text) = Some(err_msg.to_owned());
                    if is_rate_limit_message(err_msg) {
                        (shared.sink)(StructuredEvent::RateLimited {
                            session_id: shared.session_id,
                            reset_at_secs: None,
                            message: err_msg.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(usage) = msg
        .get("usage")
        .and_then(|u| extract_pi_usage(shared, u, None))
    {
        (shared.sink)(StructuredEvent::ContextUsage {
            session_id: shared.session_id,
            usage,
        });
    }
}

fn handle_pi_message_end(shared: &SharedState, msg: &Value) {
    let Some(message) = msg.get("message") else {
        return;
    };
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    let turn_id = lock(&shared.active_turn_id).clone();
    let msg_id = message
        .get("responseId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let seq = shared.next_item_seq.fetch_add(1, Ordering::Relaxed);
                format!("m{seq}")
            },
            str::to_owned,
        );

    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        let mut text_parts = Vec::new();
        let mut thinking_parts = Vec::new();
        for block in blocks {
            let btype = block
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match btype {
                "text" => {
                    if let Some(t) = block.get("text").and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        text_parts.push(t.to_owned());
                    }
                }
                "thinking" => {
                    if let Some(t) = block
                        .get("thinking")
                        .or_else(|| block.get("text"))
                        .and_then(Value::as_str)
                        && !t.trim().is_empty()
                    {
                        thinking_parts.push(t.to_owned());
                    }
                }
                _ => {}
            }
        }
        if !thinking_parts.is_empty() {
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("pi:{msg_id}:thinking"),
                turn_id: turn_id.clone(),
                item: ChatItem {
                    kind: ChatItemKind::Reasoning,
                    text: clamp_chat_text(thinking_parts.join("\n").trim()),
                    ..ChatItem::default()
                },
            });
        }
        if !text_parts.is_empty() {
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("pi:{msg_id}"),
                turn_id,
                item: ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: clamp_chat_text(text_parts.join("\n").trim()),
                    ..ChatItem::default()
                },
            });
        }
    }

    if let Some(stop_reason) = message.get("stopReason").and_then(Value::as_str)
        && stop_reason.eq_ignore_ascii_case("error")
        && let Some(err_msg) = message
            .get("errorMessage")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    {
        *lock(&shared.last_error_text) = Some(err_msg.to_owned());
        if is_rate_limit_message(err_msg) {
            (shared.sink)(StructuredEvent::RateLimited {
                session_id: shared.session_id,
                reset_at_secs: None,
                message: err_msg.to_owned(),
            });
        }
    }

    let model_name = message.get("model").and_then(Value::as_str);
    if let Some(usage) = message
        .get("usage")
        .and_then(|u| extract_pi_usage(shared, u, model_name))
    {
        (shared.sink)(StructuredEvent::ContextUsage {
            session_id: shared.session_id,
            usage,
        });
    }
}

fn handle_pi_tool_start(shared: &SharedState, msg: &Value) {
    let tool_id = msg
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool");
    let tool_name = msg
        .get("toolName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool");
    let args_val = msg.get("args");
    let file_path = args_val
        .and_then(|a| {
            a.get("path")
                .or_else(|| a.get("file_path"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let args_text = args_val
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_str().map_or_else(
                || serde_json::to_string(v).unwrap_or_default(),
                str::to_owned,
            )
        })
        .unwrap_or_default();
    let turn_id = lock(&shared.active_turn_id).clone();
    (shared.sink)(StructuredEvent::ItemCommitted {
        session_id: shared.session_id,
        item_key: format!("pi:{tool_id}"),
        turn_id,
        item: ChatItem {
            kind: ChatItemKind::ToolCall,
            title: clamp_meta_text(tool_name),
            tool_name: clamp_meta_text(tool_name),
            tool_id: clamp_meta_text(tool_id),
            file_path: clamp_meta_text(file_path),
            text: clamp_chat_text(args_text.trim()),
            ..ChatItem::default()
        },
    });
}

fn handle_pi_tool_end(shared: &SharedState, msg: &Value) {
    let tool_id = msg
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool");
    let tool_name = msg
        .get("toolName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool");
    let is_error = msg.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let output = extract_pi_tool_result_text(msg.get("result"));
    if output.trim().is_empty() && !is_error {
        return;
    }
    let turn_id = lock(&shared.active_turn_id).clone();
    (shared.sink)(StructuredEvent::ItemCommitted {
        session_id: shared.session_id,
        item_key: format!("pi:{tool_id}:result"),
        turn_id,
        item: ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_name: clamp_meta_text(tool_name),
            tool_id: clamp_meta_text(tool_id),
            text: clamp_chat_text(output.trim()),
            is_error,
            ..ChatItem::default()
        },
    });
}

fn extract_pi_tool_result_text(result: Option<&Value>) -> String {
    let Some(val) = result else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    if let Some(blocks) = val.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for b in blocks {
            if let Some(t) = b.get("text").and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                parts.push(t.to_owned());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if val.is_null() {
        String::new()
    } else {
        serde_json::to_string(val).unwrap_or_default()
    }
}

fn finish_pi_turn(shared: &SharedState, is_error: bool, error_text: Option<String>) {
    if !shared.turn_active.swap(false, Ordering::AcqRel)
        && shared.turn_finished_emitted.load(Ordering::Acquire)
    {
        return;
    }
    if shared.turn_finished_emitted.swap(true, Ordering::AcqRel) {
        return;
    }
    let turn_id = std::mem::take(&mut *lock(&shared.active_turn_id));
    shared.idle.store(true, Ordering::Release);
    (shared.sink)(StructuredEvent::TurnFinished {
        session_id: shared.session_id,
        turn_id,
        is_error,
        error_text,
        leaf_uuid: None,
    });
}

fn parse_pi_models(resp: &Value) -> (Vec<StructuredModelOption>, Vec<PiCatalogEntry>) {
    let Some(arr) = resp.get("models").and_then(Value::as_array) else {
        return (Vec::new(), Vec::new());
    };
    let mut opts = Vec::with_capacity(arr.len());
    let mut catalog = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(model_id) = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let provider = entry
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let full_id = if provider.is_empty() {
            model_id.to_owned()
        } else {
            format!("{provider}/{model_id}")
        };
        let display_name = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&full_id)
            .to_owned();
        let reasoning = entry
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let supported_effort_levels: Vec<String> = if reasoning {
            PI_THINKING_LEVELS.iter().map(|&s| s.to_owned()).collect()
        } else {
            Vec::new()
        };
        let context_window = json_u64_opt(entry, "contextWindow").unwrap_or(0);
        if !provider.is_empty() {
            catalog.push(PiCatalogEntry {
                provider: provider.to_owned(),
                model_id: model_id.to_owned(),
                context_window,
            });
        }
        opts.push(StructuredModelOption {
            id: full_id,
            display_name,
            resolved_model: Some(model_id.to_owned()),
            supports_effort: reasoning,
            supported_effort_levels,
            supports_fast_mode: false,
            supports_auto_mode: false,
            disabled: false,
        });
    }
    (opts, catalog)
}

fn extract_pi_usage(
    shared: &SharedState,
    usage: &Value,
    model_override: Option<&str>,
) -> Option<StructuredContextUsage> {
    let input = json_u64(usage, "input").max(json_u64(usage, "input_tokens"));
    let cache_read = json_u64(usage, "cacheRead").max(json_u64(usage, "cache_read_input_tokens"));
    let cache_write =
        json_u64(usage, "cacheWrite").max(json_u64(usage, "cache_creation_input_tokens"));
    let output = json_u64(usage, "output").max(json_u64(usage, "output_tokens"));
    let context_window = json_u64_opt(usage, "contextWindow")
        .unwrap_or_else(|| shared.context_window_tokens.load(Ordering::Acquire));
    let model = model_override
        .map(str::to_owned)
        .or_else(|| lock(&shared.active_model).clone())
        .unwrap_or_default();

    let snap = StructuredContextUsage {
        input_tokens: input,
        cache_creation_input_tokens: cache_write,
        cache_read_input_tokens: cache_read,
        output_tokens: output,
        context_window_tokens: context_window,
        model,
        captured_at_ms: now_ms(),
    };
    snap.has_usage().then_some(snap)
}

fn map_effort_for_pi(effort: &str) -> &str {
    if effort.eq_ignore_ascii_case("none") {
        "off"
    } else {
        effort
    }
}

fn is_rate_limit_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("429")
        || lower.contains("quota")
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
    bytes.get(start..end).unwrap_or(&[])
}
