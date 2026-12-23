//! Codex structured stdio JSON-RPC (`codex app-server`) driver.
//!
//! Pure-`std` implementation (no tokio) matching Orca's `codex-app-server` wire contract and
//! Krill's `krill_proto::hook_install::codex` stdio framing:
//! - Handshake: `initialize` -> `initialized`.
//! - Thread lifecycle: `thread/start` vs `thread/resume` (`excludeTurns: true`), with automatic
//!   `-32600` archived recovery (`thread/unarchive` + retry) and missing-rollout fallback to
//!   `thread/start`.
//! - Zero-restart live options: `set_model`, `set_effort`, and `set_permission_mode` update
//!   live per-turn parameters passed on `turn/start` (0ms latency, 0 process restart).
//! - Steering (`turn/steer`), interruption (`turn/interrupt`), streaming notifications
//!   (`item/*/delta`, `item/completed`, `thread/tokenUsage/updated`, `turn/completed`), and
//!   inbound approval requests (`item/*/requestApproval`, `execCommandApproval`, etc.).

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
use serde_json::{Map, Value, json};

use crate::session::lock;

use super::{
    BoundedLine, EventSink, LiveOptionApply, MAX_NDJSON_LINE_BYTES, StructuredContextUsage,
    StructuredDriver, StructuredEvent, StructuredLaunchConfig, StructuredModelOption,
    StructuredPendingPrompt, StructuredSendOutcome, clamp_chat_text, clamp_meta_text, json_u64,
    json_u64_opt, now_ms, prepare_background_command, read_bounded_line, spawn_stderr_drain,
    spawn_structured_process,
};

const MAX_PENDING_RPC: usize = 256;
const JSON_RPC_INVALID_REQUEST: i64 = -32600;

/// Maps Krill [`Permission`] and optional override into Codex `(approvalPolicy, sandbox)`.
#[must_use]
pub fn codex_permission_policy(
    permission: Permission,
    override_policy: Option<&str>,
) -> (String, String) {
    let approval = override_policy
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || match permission {
                Permission::Yolo => "never".to_owned(),
                Permission::Manual => "on-request".to_owned(),
            },
            str::to_owned,
        );
    let sandbox = match permission {
        Permission::Yolo => "danger-full-access".to_owned(),
        Permission::Manual => "workspace-write".to_owned(),
    };
    (approval, sandbox)
}

#[derive(Debug, Clone)]
struct RpcError {
    code: i64,
    message: String,
}

enum CallError {
    Io(io::Error),
    Rpc(RpcError),
}

impl CallError {
    fn into_io(self, method: &str) -> io::Error {
        match self {
            Self::Io(err) => err,
            Self::Rpc(rpc) => io::Error::other(format!(
                "codex {method} error ({}): {}",
                rpc.code, rpc.message
            )),
        }
    }
}

#[derive(Debug, Clone)]
struct LiveCodexOptions {
    model: Option<String>,
    effort: Option<String>,
    permission: Permission,
    approval_policy: String,
    sandbox: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ApprovalWaitState {
    Pending,
    Resolved,
    Cancelled,
}

#[derive(Debug)]
struct PendingApprovalEntry {
    raw_id: Value,
    method: String,
    params: Value,
    question_ids: Vec<String>,
    gate: Arc<(Mutex<ApprovalWaitState>, Condvar)>,
}

struct SharedState {
    session_id: SessionId,
    thread_id: Mutex<String>,
    active_turn_id: Mutex<Option<String>>,
    live_options: Mutex<LiveCodexOptions>,
    idle: AtomicBool,
    closed: AtomicBool,
    shutting_down: AtomicBool,
    next_rpc_id: AtomicU64,
    next_item_seq: AtomicU64,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    pending_rpc: Mutex<HashMap<u64, mpsc::Sender<Result<Value, RpcError>>>>,
    pending_approvals: Mutex<HashMap<String, PendingApprovalEntry>>,
    child: Mutex<Option<crate::child::Process>>,
    stderr_capture: Mutex<Option<Arc<Mutex<Vec<u8>>>>>,
    sink: EventSink,
}

impl SharedState {
    fn write_json_line(&self, frame: &Value) -> io::Result<()> {
        let serialized = serde_json::to_string(frame)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
        let mut guard = lock(&self.stdin);
        let Some(writer) = guard.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "codex app-server stdin is closed",
            ));
        };
        writer.write_all(serialized.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()
    }

    fn send_notification(&self, method: &str, params: Option<Value>) -> io::Result<()> {
        let frame = match params {
            Some(p) => json!({ "method": method, "params": p }),
            None => json!({ "method": method }),
        };
        self.write_json_line(&frame)
    }

    fn call(&self, method: &str, params: &Value, timeout: Duration) -> Result<Value, CallError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CallError::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "codex app-server driver is closed",
            )));
        }
        let id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = lock(&self.pending_rpc);
            if pending.len() >= MAX_PENDING_RPC {
                return Err(CallError::Io(io::Error::other(
                    "too many pending codex JSON-RPC requests",
                )));
            }
            pending.insert(id, tx);
        }
        let frame = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_json_line(&frame) {
            lock(&self.pending_rpc).remove(&id);
            return Err(CallError::Io(err));
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(rpc)) => Err(CallError::Rpc(rpc)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.pending_rpc).remove(&id);
                Err(CallError::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("codex RPC {method} timed out"),
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&self.pending_rpc).remove(&id);
                Err(CallError::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("codex RPC {method} channel closed"),
                )))
            }
        }
    }

    fn fail_all_pending_waiters(&self, reason: &str) {
        let pending: Vec<_> = std::mem::take(&mut *lock(&self.pending_rpc))
            .into_values()
            .collect();
        for tx in pending {
            tx.send(Err(RpcError {
                code: -32000,
                message: reason.to_owned(),
            }))
            .ok();
        }
        let approvals: Vec<_> = std::mem::take(&mut *lock(&self.pending_approvals))
            .into_values()
            .collect();
        for entry in approvals {
            let (mutex, cv) = &*entry.gate;
            *lock(mutex) = ApprovalWaitState::Cancelled;
            cv.notify_all();
        }
    }

    fn should_auto_approve(&self) -> bool {
        let opts = lock(&self.live_options);
        opts.permission == Permission::Yolo || opts.approval_policy.eq_ignore_ascii_case("never")
    }
}

/// Pure-`std` Codex `app-server` stdio JSON-RPC driver.
pub struct CodexAppServerDriver {
    pid: u32,
    control_timeout: Duration,
    shared: Arc<SharedState>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for CodexAppServerDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexAppServerDriver")
            .field("pid", &self.pid)
            .field("session_id", &self.shared.session_id)
            .field("idle", &self.shared.idle.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for CodexAppServerDriver {
    fn drop(&mut self) {
        self.shutdown(Duration::from_millis(500));
    }
}

impl CodexAppServerDriver {
    /// Spawns `codex app-server` over stdio pipes, performs the `initialize` -> `initialized`
    /// handshake, and opens or resumes the thread.
    pub fn spawn(cfg: &StructuredLaunchConfig, sink: EventSink) -> io::Result<Self> {
        let (mut cmd, _path) =
            prepare_background_command("codex", cfg.binary.as_deref(), cfg.search_path.as_deref())?;
        cmd.arg("app-server");
        cmd.args(&cfg.extra_args);
        if !cfg.cwd.as_os_str().is_empty() && cfg.cwd.is_dir() {
            cmd.current_dir(&cfg.cwd);
        }
        if let Some(home) = cfg.account_home.as_deref() {
            cmd.env("CODEX_HOME", home);
        }
        for (k, v) in &cfg.extra_env {
            cmd.env(k, v);
        }

        let mut process = spawn_structured_process(&mut cmd)?;
        let pid = process.id();
        let stdin = process
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("codex app-server stdin unavailable"))?;
        let stdout = process
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("codex app-server stdout unavailable"))?;
        let stderr_capture = process
            .stderr
            .take()
            .map(|pipe| spawn_stderr_drain(format!("codex-stderr-{}", cfg.session_id.0), pipe));

        Self::start_with_streams(cfg, stdout, stdin, pid, Some(process), stderr_capture, sink)
    }

    /// Constructs a [`CodexAppServerDriver`] over arbitrary `Read`/`Write` streams (such as OS
    /// pipes in cross-platform integration tests) and runs the full handshake + thread open.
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
        let (approval_policy, sandbox) =
            codex_permission_policy(cfg.permission, cfg.permission_mode_override.as_deref());
        let shared = Arc::new(SharedState {
            session_id: cfg.session_id,
            thread_id: Mutex::new(String::new()),
            active_turn_id: Mutex::new(None),
            live_options: Mutex::new(LiveCodexOptions {
                model: cfg.model.clone(),
                effort: cfg.effort.clone(),
                permission: cfg.permission,
                approval_policy,
                sandbox,
            }),
            idle: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            next_rpc_id: AtomicU64::new(1),
            next_item_seq: AtomicU64::new(1),
            stdin: Mutex::new(Some(Box::new(stdin))),
            pending_rpc: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            child: Mutex::new(child),
            stderr_capture: Mutex::new(stderr_capture),
            sink,
        });

        let reader_shared = Arc::clone(&shared);
        let reader_handle = std::thread::Builder::new()
            .name(format!("codex-stdout-{}", cfg.session_id.0))
            .spawn(move || run_stdout_loop(&reader_shared, stdout))?;

        let driver = Self {
            pid,
            control_timeout: cfg.control_timeout(),
            shared,
            reader_thread: Mutex::new(Some(reader_handle)),
        };

        let init_timeout = cfg.initialize_timeout();
        let init_result = match driver.initialize_and_open_thread(cfg, init_timeout) {
            Ok(info) => info,
            Err(err) => {
                driver.shutdown(Duration::from_millis(500));
                return Err(err);
            }
        };

        (driver.shared.sink)(StructuredEvent::SessionInitialized {
            session_id: cfg.session_id,
            provider: "codex".to_owned(),
            native_id: init_result.thread_id,
            account_home: cfg.account_home.clone(),
            models: init_result.models,
            capabilities: init_result.capabilities,
        });

        Ok(driver)
    }

    fn initialize_and_open_thread(
        &self,
        cfg: &StructuredLaunchConfig,
        timeout: Duration,
    ) -> io::Result<CodexInitInfo> {
        let init_params = json!({
            "clientInfo": {
                "name": "krill",
                "title": "Krill",
                "version": krill_proto::release_version(),
            },
            "capabilities": {
                "experimentalApi": true,
                "requestAttestation": false,
                "mcpServerOpenaiFormElicitation": false,
            }
        });
        let init_resp = self
            .shared
            .call("initialize", &init_params, timeout)
            .map_err(|e| e.into_io("initialize"))?;
        self.shared.send_notification("initialized", None)?;

        let mut models = parse_codex_models(&init_resp);
        let capabilities = parse_codex_capabilities(&init_resp);

        let thread_resp = if let Some(resume_id) = cfg
            .resume_native_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.resume_or_start_thread(cfg, resume_id, timeout)?
        } else {
            self.start_fresh_thread(cfg, timeout)?
        };

        let thread_id = extract_thread_id(&thread_resp)
            .ok_or_else(|| io::Error::other("codex thread open response missing thread id"))?;
        lock(&self.shared.thread_id).clone_from(&thread_id);

        // Codex `initialize` response omits models; query `model/list` best-effort so live model
        // catalogs populate on `SessionInitialized`.
        if models.is_empty() {
            let list_timeout = timeout.min(Duration::from_secs(3));
            if let Ok(list_resp) = self.shared.call("model/list", &json!({}), list_timeout) {
                models = parse_codex_models(&list_resp);
            }
        }

        // Preserve any model / effort returned by the thread when caller did not override them.
        {
            let mut opts = lock(&self.shared.live_options);
            if opts.model.is_none()
                && let Some(m) = thread_resp
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                opts.model = Some(m.to_owned());
            }
            if opts.effort.is_none()
                && let Some(e) = thread_resp
                    .get("reasoningEffort")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                opts.effort = Some(e.to_owned());
            }
        }

        Ok(CodexInitInfo {
            thread_id,
            models,
            capabilities,
        })
    }

    fn resume_or_start_thread(
        &self,
        cfg: &StructuredLaunchConfig,
        resume_id: &str,
        timeout: Duration,
    ) -> io::Result<Value> {
        let resume_params = self.build_thread_resume_params(cfg, resume_id);
        match self.shared.call("thread/resume", &resume_params, timeout) {
            Ok(val) => Ok(val),
            Err(CallError::Rpc(rpc)) if is_archived_thread_error(&rpc) => {
                // Archived thread recovery: unarchive and retry `thread/resume`.
                self.shared
                    .call(
                        "thread/unarchive",
                        &json!({ "threadId": resume_id }),
                        timeout,
                    )
                    .map_err(|e| e.into_io("thread/unarchive"))?;
                self.shared
                    .call("thread/resume", &resume_params, timeout)
                    .map_err(|e| e.into_io("thread/resume"))
            }
            Err(CallError::Rpc(rpc)) if is_missing_rollout_error(&rpc) => {
                // Missing rollout fallback: start a fresh thread transparently.
                tracing::info!(
                    session = self.shared.session_id.0,
                    "codex rollout missing on resume; falling back to thread/start"
                );
                self.start_fresh_thread(cfg, timeout)
            }
            Err(other) => Err(other.into_io("thread/resume")),
        }
    }

    fn start_fresh_thread(
        &self,
        cfg: &StructuredLaunchConfig,
        timeout: Duration,
    ) -> io::Result<Value> {
        let params = self.build_thread_start_params(cfg);
        self.shared
            .call("thread/start", &params, timeout)
            .map_err(|e| e.into_io("thread/start"))
    }

    fn build_thread_resume_params(&self, cfg: &StructuredLaunchConfig, resume_id: &str) -> Value {
        let opts = lock(&self.shared.live_options).clone();
        let mut map = Map::new();
        map.insert("threadId".to_owned(), Value::String(resume_id.to_owned()));
        if !cfg.cwd.as_os_str().is_empty() {
            map.insert(
                "cwd".to_owned(),
                Value::String(cfg.cwd.to_string_lossy().into_owned()),
            );
        }
        map.insert(
            "approvalPolicy".to_owned(),
            Value::String(opts.approval_policy),
        );
        map.insert("sandbox".to_owned(), Value::String(opts.sandbox));
        map.insert("excludeTurns".to_owned(), Value::Bool(true));
        if !cfg.codex_config_overrides.is_empty() {
            let config_obj: Map<String, Value> = cfg
                .codex_config_overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            map.insert("config".to_owned(), Value::Object(config_obj));
        }
        Value::Object(map)
    }

    fn build_thread_start_params(&self, cfg: &StructuredLaunchConfig) -> Value {
        let opts = lock(&self.shared.live_options).clone();
        let mut map = Map::new();
        if !cfg.cwd.as_os_str().is_empty() {
            map.insert(
                "cwd".to_owned(),
                Value::String(cfg.cwd.to_string_lossy().into_owned()),
            );
        }
        map.insert("threadSource".to_owned(), Value::String("user".to_owned()));
        map.insert(
            "approvalPolicy".to_owned(),
            Value::String(opts.approval_policy),
        );
        map.insert("sandbox".to_owned(), Value::String(opts.sandbox));
        if let Some(model) = opts.model.as_deref().filter(|s| !s.is_empty()) {
            map.insert("model".to_owned(), Value::String(model.to_owned()));
        }
        if let Some(instructions) = cfg
            .append_system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            map.insert(
                "developerInstructions".to_owned(),
                Value::String(instructions.to_owned()),
            );
        }
        if !cfg.codex_config_overrides.is_empty() {
            let config_obj: Map<String, Value> = cfg
                .codex_config_overrides
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            map.insert("config".to_owned(), Value::Object(config_obj));
        }
        Value::Object(map)
    }

    /// Queries Codex's live `model/list` catalog on demand without starting a turn.
    pub fn list_models(&self) -> io::Result<Vec<StructuredModelOption>> {
        let resp = self
            .shared
            .call("model/list", &json!({}), self.control_timeout)
            .map_err(|e| e.into_io("model/list"))?;
        Ok(parse_codex_models(&resp))
    }

    /// Returns a redacted byte count of captured stderr lines for debugging.
    #[must_use]
    pub fn stderr_len(&self) -> usize {
        lock(&self.shared.stderr_capture)
            .as_ref()
            .map_or(0, |buf| lock(buf).len())
    }
}

struct CodexInitInfo {
    thread_id: String,
    models: Vec<StructuredModelOption>,
    capabilities: Vec<String>,
}

impl StructuredDriver for CodexAppServerDriver {
    fn provider(&self) -> &'static str {
        "codex"
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn native_session_id(&self) -> Option<String> {
        let id = lock(&self.shared.thread_id).clone();
        (!id.is_empty()).then_some(id)
    }

    fn is_idle(&self) -> bool {
        self.shared.idle.load(Ordering::Acquire) && lock(&self.shared.pending_approvals).is_empty()
    }

    fn send_prompt(
        &self,
        submission_id: &str,
        prompt: &str,
        steer: bool,
    ) -> io::Result<StructuredSendOutcome> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(StructuredSendOutcome::ProvablyUnwritten {
                reason: "codex app-server driver has already exited".to_owned(),
            });
        }
        let thread_id = lock(&self.shared.thread_id).clone();
        if thread_id.is_empty() {
            return Ok(StructuredSendOutcome::ProvablyUnwritten {
                reason: "codex thread is not initialized".to_owned(),
            });
        }

        // Steering path: if a turn is currently running, call `turn/steer`.
        if steer {
            let active_turn = lock(&self.shared.active_turn_id).clone();
            if let Some(expected_turn_id) = active_turn {
                let steer_params = json!({
                    "threadId": thread_id,
                    "expectedTurnId": expected_turn_id,
                    "clientUserMessageId": submission_id,
                    "input": [{ "type": "text", "text": prompt }],
                });
                match self
                    .shared
                    .call("turn/steer", &steer_params, self.control_timeout)
                {
                    Ok(_) => {
                        (self.shared.sink)(StructuredEvent::PromptEchoObserved {
                            session_id: self.shared.session_id,
                            submission_id: submission_id.to_owned(),
                        });
                        return Ok(StructuredSendOutcome::Accepted {
                            turn_id: Some(expected_turn_id),
                            steered: true,
                        });
                    }
                    Err(CallError::Rpc(rpc)) if rpc.code == JSON_RPC_INVALID_REQUEST => {
                        // Turn already completed before steer reached server; fall through to turn/start.
                    }
                    Err(CallError::Io(err))
                        if matches!(
                            err.kind(),
                            io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
                        ) =>
                    {
                        return Ok(StructuredSendOutcome::ProvablyUnwritten {
                            reason: format!("codex stdin closed before turn/steer: {}", err.kind()),
                        });
                    }
                    Err(other) => return Err(other.into_io("turn/steer")),
                }
            }
        }

        // Normal `turn/start` passing live `model`, `effort`, and `approvalPolicy` (zero restart!).
        let opts = lock(&self.shared.live_options).clone();
        let mut params = Map::new();
        params.insert("threadId".to_owned(), Value::String(thread_id));
        params.insert(
            "clientUserMessageId".to_owned(),
            Value::String(submission_id.to_owned()),
        );
        params.insert(
            "input".to_owned(),
            json!([{ "type": "text", "text": prompt }]),
        );
        params.insert(
            "approvalPolicy".to_owned(),
            Value::String(opts.approval_policy),
        );
        params.insert(
            "sandboxPolicy".to_owned(),
            codex_turn_sandbox_policy(&opts.sandbox),
        );
        if let Some(model) = opts.model.as_deref().filter(|s| !s.is_empty()) {
            params.insert("model".to_owned(), Value::String(model.to_owned()));
        }
        if let Some(effort) = opts.effort.as_deref().filter(|s| !s.is_empty()) {
            params.insert("effort".to_owned(), Value::String(effort.to_owned()));
        }

        self.shared.idle.store(false, Ordering::Release);
        match self
            .shared
            .call("turn/start", &Value::Object(params), self.control_timeout)
        {
            Ok(resp) => {
                let turn_id = resp
                    .pointer("/turn/id")
                    .or_else(|| resp.get("turnId"))
                    .or_else(|| resp.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(submission_id)
                    .to_owned();
                *lock(&self.shared.active_turn_id) = Some(turn_id.clone());
                (self.shared.sink)(StructuredEvent::PromptEchoObserved {
                    session_id: self.shared.session_id,
                    submission_id: submission_id.to_owned(),
                });
                Ok(StructuredSendOutcome::Accepted {
                    turn_id: Some(turn_id),
                    steered: false,
                })
            }
            Err(CallError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
                ) =>
            {
                self.shared.idle.store(true, Ordering::Release);
                Ok(StructuredSendOutcome::ProvablyUnwritten {
                    reason: format!("codex stdin closed before turn/start: {}", err.kind()),
                })
            }
            Err(other) => {
                self.shared.idle.store(true, Ordering::Release);
                Err(other.into_io("turn/start"))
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
        lock(&self.shared.live_options).model = Some(trimmed.to_owned());
        Ok(LiveOptionApply::Applied {
            model: Some(trimmed.to_owned()),
            effort: None,
        })
    }

    fn set_effort(&self, effort: &str) -> io::Result<LiveOptionApply> {
        let trimmed = effort.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "effort must not be empty",
            ));
        }
        lock(&self.shared.live_options).effort = Some(trimmed.to_owned());
        Ok(LiveOptionApply::Applied {
            model: None,
            effort: Some(trimmed.to_owned()),
        })
    }

    fn set_permission_mode(&self, mode: Permission) -> io::Result<()> {
        let (approval_policy, sandbox) = codex_permission_policy(mode, None);
        let mut opts = lock(&self.shared.live_options);
        opts.permission = mode;
        opts.approval_policy = approval_policy;
        opts.sandbox = sandbox;
        Ok(())
    }

    fn respond_prompt(
        &self,
        request_id: &str,
        approved: bool,
        answer: Option<&str>,
        options: &[String],
    ) -> io::Result<()> {
        let entry = lock(&self.shared.pending_approvals)
            .remove(request_id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no pending codex prompt for request_id {request_id}"),
                )
            })?;
        let result = build_codex_approval_result(
            &entry.method,
            &entry.params,
            &entry.question_ids,
            approved,
            answer,
            options,
        );
        let frame = json!({
            "id": entry.raw_id,
            "result": result,
        });
        let write_res = self.shared.write_json_line(&frame);
        let (mutex, cv) = &*entry.gate;
        *lock(mutex) = ApprovalWaitState::Resolved;
        cv.notify_all();
        write_res
    }

    fn interrupt(&self) -> io::Result<()> {
        let thread_id = lock(&self.shared.thread_id).clone();
        let Some(turn_id) = lock(&self.shared.active_turn_id).clone() else {
            return Ok(());
        };
        if thread_id.is_empty() {
            return Ok(());
        }
        match self.shared.call(
            "turn/interrupt",
            &json!({ "threadId": thread_id, "turnId": turn_id }),
            self.control_timeout,
        ) {
            Ok(_) => Ok(()),
            Err(CallError::Rpc(rpc)) if rpc.code == JSON_RPC_INVALID_REQUEST => {
                // `-32600` means the turn already finished.
                Ok(())
            }
            Err(other) => Err(other.into_io("turn/interrupt")),
        }
    }

    fn shutdown(&self, timeout: Duration) {
        let already = self.shared.shutting_down.swap(true, Ordering::AcqRel);
        self.shared.closed.store(true, Ordering::Release);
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

fn is_archived_thread_error(rpc: &RpcError) -> bool {
    rpc.code == JSON_RPC_INVALID_REQUEST && rpc.message.to_ascii_lowercase().contains("archived")
}

fn is_missing_rollout_error(rpc: &RpcError) -> bool {
    let lower = rpc.message.to_ascii_lowercase();
    lower.contains("no rollout")
        || lower.contains("rollout not found")
        || lower.contains("not found")
}

fn extract_thread_id(val: &Value) -> Option<String> {
    val.pointer("/thread/id")
        .or_else(|| val.get("threadId"))
        .or_else(|| val.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn run_stdout_loop<R: Read>(shared: &Arc<SharedState>, stdout: R) {
    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::with_capacity(4096);
    let mut item_types: HashMap<String, String> = HashMap::new();

    loop {
        match read_bounded_line(&mut reader, &mut line_buf, MAX_NDJSON_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::Oversized) => {
                tracing::warn!(
                    session = shared.session_id.0,
                    "discarded oversized codex app-server JSON-RPC line"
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
                handle_codex_message(shared, &mut item_types, &value);
            }
            Err(err) => {
                if err.kind() != io::ErrorKind::Interrupted {
                    tracing::warn!(
                        session = shared.session_id.0,
                        kind = ?err.kind(),
                        "codex app-server stdout reader ended on io error"
                    );
                    break;
                }
            }
        }
    }

    shared.closed.store(true, Ordering::Release);
    shared.idle.store(true, Ordering::Release);
    shared.fail_all_pending_waiters("codex app-server stdout closed");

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

fn handle_codex_message(
    shared: &SharedState,
    item_types: &mut HashMap<String, String>,
    msg: &Value,
) {
    let has_id = msg.get("id").is_some_and(|v| !v.is_null());
    let method = msg.get("method").and_then(Value::as_str);

    if has_id && method.is_none() {
        // Response to our outbound JSON-RPC call.
        handle_rpc_response(shared, msg);
        return;
    }

    if has_id && let Some(method_name) = method {
        // Server-to-client request (approval or user input).
        handle_inbound_server_request(shared, msg, method_name);
        return;
    }

    if let Some(method_name) = method {
        let params = msg.get("params").unwrap_or(&Value::Null);
        handle_notification(shared, item_types, method_name, params);
    }
}

fn handle_rpc_response(shared: &SharedState, msg: &Value) {
    let Some(id) = msg.get("id").and_then(Value::as_u64) else {
        return;
    };
    let Some(tx) = lock(&shared.pending_rpc).remove(&id) else {
        return;
    };
    if let Some(err) = msg.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("codex RPC error")
            .to_owned();
        tx.send(Err(RpcError { code, message })).ok();
    } else {
        let result = msg.get("result").cloned().unwrap_or_else(|| json!({}));
        tx.send(Ok(result)).ok();
    }
}

fn handle_inbound_server_request(shared: &SharedState, msg: &Value, method: &str) {
    let Some(raw_id) = msg.get("id").cloned() else {
        return;
    };
    let params = msg.get("params").unwrap_or(&Value::Null);
    let req_id_str = json_id_to_string(&raw_id);

    let is_approval = method.contains("Approval")
        || method.contains("approval")
        || method.contains("requestApproval");
    let is_user_input = method.contains("requestUserInput") || method.contains("elicitation");

    if is_approval && shared.should_auto_approve() {
        let result = build_codex_approval_result(method, params, &[], true, None, &[]);
        let reply = json!({
            "id": raw_id,
            "result": result,
        });
        shared.write_json_line(&reply).ok();
        return;
    }

    if is_approval || is_user_input {
        let (prompt, question_ids) =
            build_pending_prompt_from_codex(&req_id_str, method, params, is_user_input);
        let gate = Arc::new((Mutex::new(ApprovalWaitState::Pending), Condvar::new()));
        lock(&shared.pending_approvals).insert(
            req_id_str,
            PendingApprovalEntry {
                raw_id,
                method: method.to_owned(),
                params: params.clone(),
                question_ids,
                gate,
            },
        );
        (shared.sink)(StructuredEvent::PermissionRequested {
            session_id: shared.session_id,
            req: prompt,
        });
        return;
    }

    // Acknowledge unrecognized server-to-client requests cleanly with method-not-found.
    let reply = json!({
        "id": raw_id,
        "error": {
            "code": -32601,
            "message": format!("unsupported client method: {method}"),
        }
    });
    shared.write_json_line(&reply).ok();
}

fn handle_notification(
    shared: &SharedState,
    item_types: &mut HashMap<String, String>,
    method: &str,
    params: &Value,
) {
    match method {
        "turn/started" => {
            shared.idle.store(false, Ordering::Release);
            if let Some(tid) = params
                .pointer("/turn/id")
                .or_else(|| params.get("turnId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                *lock(&shared.active_turn_id) = Some(tid.to_owned());
            }
        }
        "item/started" => {
            if let Some(item) = params.get("item")
                && let Some(id) = item.get("id").and_then(Value::as_str)
                && let Some(kind) = item.get("type").and_then(Value::as_str)
            {
                if item_types.len() >= 1024 {
                    item_types.clear();
                }
                item_types.insert(id.to_owned(), kind.to_owned());
            }
        }
        "item/agentMessage/delta" | "item/plan/delta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let turn_id = notification_turn_id(shared, params);
                (shared.sink)(StructuredEvent::StreamDelta {
                    session_id: shared.session_id,
                    turn_id,
                    is_reasoning: false,
                    text_delta: delta.to_owned(),
                });
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str)
                && !delta.is_empty()
            {
                let turn_id = notification_turn_id(shared, params);
                (shared.sink)(StructuredEvent::StreamDelta {
                    session_id: shared.session_id,
                    turn_id,
                    is_reasoning: true,
                    text_delta: delta.to_owned(),
                });
            }
        }
        "item/completed" => {
            let Some(item) = params.get("item") else {
                return;
            };
            let turn_id = notification_turn_id(shared, params);
            emit_codex_completed_item(shared, item_types, &turn_id, item);
        }
        "thread/tokenUsage/updated" => {
            if let Some(usage) = extract_codex_usage(shared, params) {
                (shared.sink)(StructuredEvent::ContextUsage {
                    session_id: shared.session_id,
                    usage,
                });
            }
        }
        "account/rateLimits/updated" => {
            // Codex emits routine rolling usage snapshots on every normal turn via
            // `account/rateLimits/updated`; emit `RateLimited` ONLY when a window is actually
            // exhausted (`usedPercent >= 100`), `rateLimitReachedType` is set, or spend control
            // was reached.
            let primary_exhausted = params
                .pointer("/rateLimits/primary/usedPercent")
                .and_then(Value::as_i64)
                .is_some_and(|pct| pct >= 100);
            let secondary_exhausted = params
                .pointer("/rateLimits/secondary/usedPercent")
                .and_then(Value::as_i64)
                .is_some_and(|pct| pct >= 100);
            let reached_type = params
                .pointer("/rateLimits/rateLimitReachedType")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let spend_reached = params
                .pointer("/rateLimits/spendControlReached")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !primary_exhausted
                && !secondary_exhausted
                && reached_type.is_none()
                && !spend_reached
            {
                return;
            }
            let reset_at_secs = if primary_exhausted {
                params
                    .pointer("/rateLimits/primary/resetsAt")
                    .and_then(Value::as_u64)
            } else if secondary_exhausted {
                params
                    .pointer("/rateLimits/secondary/resetsAt")
                    .and_then(Value::as_u64)
            } else {
                None
            }
            .or_else(|| {
                params
                    .pointer("/rateLimits/primary/resetsAt")
                    .or_else(|| params.pointer("/rateLimits/secondary/resetsAt"))
                    .or_else(|| params.pointer("/rateLimits/resetsAt"))
                    .or_else(|| params.get("resetsAt"))
                    .and_then(Value::as_u64)
            })
            .map(|ts| if ts > 10_000_000_000 { ts / 1000 } else { ts });
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(reached_type)
                .unwrap_or("Codex rate limit reached")
                .to_owned();
            (shared.sink)(StructuredEvent::RateLimited {
                session_id: shared.session_id,
                reset_at_secs,
                message,
            });
        }
        "turn/completed" => {
            let turn = params.get("turn").unwrap_or(params);
            let turn_id = turn
                .get("id")
                .or_else(|| params.get("turnId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(
                    || lock(&shared.active_turn_id).clone().unwrap_or_default(),
                    str::to_owned,
                );
            let status = turn
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let is_error =
                status.eq_ignore_ascii_case("failed") || status.eq_ignore_ascii_case("error");
            let error_text = if is_error {
                turn.pointer("/error/message")
                    .or_else(|| params.pointer("/error/message"))
                    .or_else(|| turn.get("error"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some(status.to_owned()))
            } else {
                None
            };
            if is_error && is_codex_rate_limit_turn_error(turn, params, error_text.as_deref()) {
                let reset_at_secs = turn
                    .pointer("/error/resetsAt")
                    .or_else(|| params.pointer("/error/resetsAt"))
                    .and_then(Value::as_u64)
                    .map(|ts| if ts > 10_000_000_000 { ts / 1000 } else { ts });
                (shared.sink)(StructuredEvent::RateLimited {
                    session_id: shared.session_id,
                    reset_at_secs,
                    message: error_text
                        .clone()
                        .unwrap_or_else(|| "Codex rate limit reached".to_owned()),
                });
            }

            *lock(&shared.active_turn_id) = None;
            shared.idle.store(true, Ordering::Release);
            let leaf_uuid = (!turn_id.is_empty()).then(|| turn_id.clone());
            (shared.sink)(StructuredEvent::TurnFinished {
                session_id: shared.session_id,
                turn_id,
                is_error,
                error_text,
                leaf_uuid,
            });
        }
        _ => {}
    }
}

fn notification_turn_id(shared: &SharedState, params: &Value) -> String {
    params
        .get("turnId")
        .or_else(|| params.pointer("/turn/id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || lock(&shared.active_turn_id).clone().unwrap_or_default(),
            str::to_owned,
        )
}

fn emit_codex_completed_item(
    shared: &SharedState,
    item_types: &mut HashMap<String, String>,
    turn_id: &str,
    item: &Value,
) {
    let item_id = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                let seq = shared.next_item_seq.fetch_add(1, Ordering::Relaxed);
                format!("item-{seq}")
            },
            str::to_owned,
        );
    let item_type = item
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| item_types.remove(&item_id))
        .unwrap_or_default();

    match item_type.as_str() {
        "agentMessage" | "assistantMessage" | "plan" => {
            let text = extract_codex_text(item);
            if text.trim().is_empty() {
                return;
            }
            let title = if item_type == "plan" {
                "Plan".to_owned()
            } else {
                String::new()
            };
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("codex:{item_id}"),
                turn_id: turn_id.to_owned(),
                item: ChatItem {
                    kind: ChatItemKind::Assistant,
                    title,
                    text: clamp_chat_text(text.trim()),
                    ..ChatItem::default()
                },
            });
        }
        "reasoning" => {
            let text = extract_codex_reasoning(item);
            if text.trim().is_empty() {
                return;
            }
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("codex:{item_id}"),
                turn_id: turn_id.to_owned(),
                item: ChatItem {
                    kind: ChatItemKind::Reasoning,
                    text: clamp_chat_text(text.trim()),
                    ..ChatItem::default()
                },
            });
        }
        "commandExecution" => {
            let command = item
                .get("command")
                .and_then(Value::as_str)
                .or_else(|| item.get("parsedCmd").and_then(Value::as_str))
                .unwrap_or("");
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("codex:{item_id}"),
                turn_id: turn_id.to_owned(),
                item: ChatItem {
                    kind: ChatItemKind::ToolCall,
                    title: "Bash".to_owned(),
                    tool_name: "Bash".to_owned(),
                    tool_id: clamp_meta_text(&item_id),
                    text: clamp_chat_text(command.trim()),
                    ..ChatItem::default()
                },
            });
            let output = item
                .get("aggregatedOutput")
                .or_else(|| item.get("output"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let exit_code = item.get("exitCode").and_then(Value::as_i64);
            let is_error = exit_code.is_some_and(|code| code != 0)
                || item
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("failed"));
            if !output.trim().is_empty() || is_error {
                (shared.sink)(StructuredEvent::ItemCommitted {
                    session_id: shared.session_id,
                    item_key: format!("codex:{item_id}:result"),
                    turn_id: turn_id.to_owned(),
                    item: ChatItem {
                        kind: ChatItemKind::ToolResult,
                        tool_name: "Bash".to_owned(),
                        tool_id: clamp_meta_text(&item_id),
                        text: clamp_chat_text(output.trim()),
                        is_error,
                        ..ChatItem::default()
                    },
                });
            }
        }
        "fileChange" => {
            let file_path = extract_codex_file_change_path(item);
            let summary = item
                .get("diff")
                .or_else(|| item.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or(&file_path);
            let is_error = item
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("failed"));
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("codex:{item_id}"),
                turn_id: turn_id.to_owned(),
                item: ChatItem {
                    kind: ChatItemKind::ToolCall,
                    title: "Edit".to_owned(),
                    tool_name: "Edit".to_owned(),
                    tool_id: clamp_meta_text(&item_id),
                    file_path: clamp_meta_text(&file_path),
                    text: clamp_chat_text(summary.trim()),
                    is_error,
                    ..ChatItem::default()
                },
            });
        }
        "mcpToolCall" => {
            let tool_name = item
                .get("tool")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("mcp");
            let args_text = item
                .get("arguments")
                .map(|v| serde_json::to_string(v).unwrap_or_default())
                .unwrap_or_default();
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("codex:{item_id}"),
                turn_id: turn_id.to_owned(),
                item: ChatItem {
                    kind: ChatItemKind::ToolCall,
                    title: clamp_meta_text(tool_name),
                    tool_name: clamp_meta_text(tool_name),
                    tool_id: clamp_meta_text(&item_id),
                    text: clamp_chat_text(&args_text),
                    ..ChatItem::default()
                },
            });
            let error_msg = item
                .pointer("/error/message")
                .or_else(|| item.get("error"))
                .and_then(Value::as_str);
            let result_text = item.get("result").map(|v| {
                v.as_str().map_or_else(
                    || serde_json::to_string(v).unwrap_or_default(),
                    str::to_owned,
                )
            });
            if let Some(text) = error_msg.map(str::to_owned).or(result_text)
                && !text.trim().is_empty()
            {
                (shared.sink)(StructuredEvent::ItemCommitted {
                    session_id: shared.session_id,
                    item_key: format!("codex:{item_id}:result"),
                    turn_id: turn_id.to_owned(),
                    item: ChatItem {
                        kind: ChatItemKind::ToolResult,
                        tool_name: clamp_meta_text(tool_name),
                        tool_id: clamp_meta_text(&item_id),
                        text: clamp_chat_text(text.trim()),
                        is_error: error_msg.is_some(),
                        ..ChatItem::default()
                    },
                });
            }
        }
        _ => {}
    }
}

fn extract_codex_text(item: &Value) -> String {
    if let Some(text) = item.get("text").and_then(Value::as_str) {
        return text.to_owned();
    }
    if let Some(arr) = item.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for part in arr {
            if let Some(t) = part.get("text").and_then(Value::as_str)
                && !t.is_empty()
            {
                parts.push(t.to_owned());
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn extract_codex_reasoning(item: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = item.get("summary").and_then(Value::as_array) {
        for s in arr {
            if let Some(t) = s.as_str().or_else(|| s.get("text").and_then(Value::as_str))
                && !t.trim().is_empty()
            {
                parts.push(t.trim().to_owned());
            }
        }
    }
    if parts.is_empty()
        && let Some(arr) = item.get("content").and_then(Value::as_array)
    {
        for s in arr {
            if let Some(t) = s.as_str().or_else(|| s.get("text").and_then(Value::as_str))
                && !t.trim().is_empty()
            {
                parts.push(t.trim().to_owned());
            }
        }
    }
    if parts.is_empty()
        && let Some(t) = item.get("text").and_then(Value::as_str)
    {
        return t.to_owned();
    }
    parts.join("\n")
}

fn extract_codex_file_change_path(item: &Value) -> String {
    if let Some(p) = item.get("path").and_then(Value::as_str) {
        return p.to_owned();
    }
    if let Some(changes) = item.get("changes").and_then(Value::as_array) {
        let paths: Vec<&str> = changes
            .iter()
            .filter_map(|c| c.get("path").and_then(Value::as_str))
            .collect();
        if !paths.is_empty() {
            return paths.join(", ");
        }
    }
    String::new()
}

fn extract_codex_usage(shared: &SharedState, params: &Value) -> Option<StructuredContextUsage> {
    let token_usage = params.get("tokenUsage").unwrap_or(params);
    let last = token_usage
        .get("last")
        .or_else(|| token_usage.get("last_token_usage"))
        .or_else(|| token_usage.get("total"))
        .unwrap_or(token_usage);

    let raw_input = json_u64(last, "inputTokens").max(json_u64(last, "input_tokens"));
    let cached = json_u64(last, "cachedInputTokens")
        .max(json_u64(last, "cached_input_tokens"))
        .max(json_u64(last, "cache_read_input_tokens"));
    let output = json_u64(last, "outputTokens").max(json_u64(last, "output_tokens"));
    let context_window = json_u64_opt(token_usage, "modelContextWindow")
        .or_else(|| json_u64_opt(params, "modelContextWindow"))
        .or_else(|| json_u64_opt(token_usage, "model_context_window"))
        .unwrap_or(0);
    let model = params
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| lock(&shared.live_options).model.clone())
        .unwrap_or_default();

    // OpenAI/Codex `inputTokens` already includes `cachedInputTokens`.
    let snap = StructuredContextUsage {
        input_tokens: raw_input.saturating_sub(cached),
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: cached,
        output_tokens: output,
        context_window_tokens: context_window,
        model,
        captured_at_ms: now_ms(),
    };
    snap.has_usage().then_some(snap)
}

fn parse_codex_models(resp: &Value) -> Vec<StructuredModelOption> {
    let arr = resp
        .get("data")
        .or_else(|| resp.get("models"))
        .and_then(Value::as_array);
    let Some(arr) = arr else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry
            .get("id")
            .or_else(|| entry.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = entry
            .get("displayName")
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let supported_effort_levels: Vec<String> = entry
            .get("supportedReasoningEfforts")
            .or_else(|| entry.get("supportedEffortLevels"))
            .and_then(Value::as_array)
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|v| {
                        v.as_str()
                            .or_else(|| v.get("reasoningEffort").and_then(Value::as_str))
                    })
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        out.push(StructuredModelOption {
            id: id.to_owned(),
            display_name,
            resolved_model: None,
            supports_effort: !supported_effort_levels.is_empty(),
            supported_effort_levels,
            supports_fast_mode: false,
            supports_auto_mode: false,
            disabled: entry
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    out
}

fn parse_codex_capabilities(resp: &Value) -> Vec<String> {
    if let Some(obj) = resp.get("capabilities").and_then(Value::as_object) {
        return obj
            .iter()
            .filter(|(_, val)| val.as_bool().unwrap_or(true))
            .map(|(k, _)| k.clone())
            .collect();
    }
    Vec::new()
}

fn codex_turn_sandbox_policy(sandbox: &str) -> Value {
    match sandbox {
        "danger-full-access" | "dangerFullAccess" => json!({ "type": "dangerFullAccess" }),
        "read-only" | "readOnly" => json!({ "type": "readOnly" }),
        _ => json!({ "type": "workspaceWrite" }),
    }
}

fn is_codex_rate_limit_turn_error(turn: &Value, params: &Value, error_text: Option<&str>) -> bool {
    let codex_err = turn
        .pointer("/error/codexErrorInfo")
        .or_else(|| params.pointer("/error/codexErrorInfo"));
    if let Some(info) = codex_err {
        if info.as_str().is_some_and(|s| {
            s.eq_ignore_ascii_case("usageLimitExceeded")
                || s.eq_ignore_ascii_case("rateLimitExceeded")
        }) {
            return true;
        }
        if info.is_object()
            && (info.get("usageLimitExceeded").is_some()
                || info
                    .get("httpConnectionFailed")
                    .is_some_and(|h| h.get("httpStatusCode").and_then(Value::as_u64) == Some(429)))
        {
            return true;
        }
    }
    error_text.is_some_and(|msg| {
        let lower = msg.to_ascii_lowercase();
        lower.contains("rate limit")
            || lower.contains("usage limit")
            || lower.contains("too many requests")
    })
}

fn build_pending_prompt_from_codex(
    request_id: &str,
    method: &str,
    params: &Value,
    is_user_input: bool,
) -> (StructuredPendingPrompt, Vec<String>) {
    if method == "item/tool/requestUserInput" || method.contains("requestUserInput") {
        let mut question_ids = Vec::new();
        let mut title = String::new();
        let mut texts = Vec::new();
        let mut options = Vec::new();
        if let Some(questions) = params.get("questions").and_then(Value::as_array) {
            for (idx, q) in questions.iter().enumerate() {
                if let Some(qid) = q
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    question_ids.push(qid.to_owned());
                }
                if title.is_empty()
                    && let Some(header) = q
                        .get("header")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    header.clone_into(&mut title);
                }
                if let Some(qtext) = q
                    .get("question")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    texts.push(qtext.to_owned());
                }
                if idx == 0
                    && let Some(arr) = q.get("options").and_then(Value::as_array)
                {
                    for opt in arr.iter().take(MAX_QUESTION_OPTIONS) {
                        if let Some(label) = opt
                            .as_str()
                            .or_else(|| opt.get("label").and_then(Value::as_str))
                        {
                            let description =
                                opt.get("description").and_then(Value::as_str).unwrap_or("");
                            options.push(ChatQuestionOption {
                                label: clamp_meta_text(label),
                                description: clamp_meta_text(description),
                            });
                        }
                    }
                }
            }
        }
        if title.is_empty() {
            params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Input requested")
                .clone_into(&mut title);
        }
        let text = if texts.is_empty() {
            params
                .get("prompt")
                .or_else(|| params.get("question"))
                .or_else(|| params.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        } else {
            texts.join("\n\n")
        };
        if options.is_empty()
            && let Some(arr) = params.get("options").and_then(Value::as_array)
        {
            for opt in arr.iter().take(MAX_QUESTION_OPTIONS) {
                if let Some(label) = opt
                    .as_str()
                    .or_else(|| opt.get("label").and_then(Value::as_str))
                {
                    let description = opt.get("description").and_then(Value::as_str).unwrap_or("");
                    options.push(ChatQuestionOption {
                        label: clamp_meta_text(label),
                        description: clamp_meta_text(description),
                    });
                }
            }
        }
        return (
            StructuredPendingPrompt {
                request_id: request_id.to_owned(),
                kind: "question".to_owned(),
                title: clamp_meta_text(&title),
                text: clamp_chat_text(&text),
                tool_name: clamp_meta_text(method),
                options,
                multi_select: false,
            },
            question_ids,
        );
    }

    if is_user_input || method.contains("elicitation") {
        let server_name = params
            .get("serverName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let title = server_name.map_or_else(
            || {
                params
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Input requested")
                    .to_owned()
            },
            |name| format!("Input from {name}"),
        );
        let base_msg = params
            .get("message")
            .or_else(|| params.get("prompt"))
            .or_else(|| params.get("question"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let text = if let Some(url) = params
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if base_msg.is_empty() {
                url.to_owned()
            } else {
                format!("{base_msg}\n{url}")
            }
        } else {
            base_msg.to_owned()
        };
        let mut options = Vec::new();
        if let Some(arr) = params.get("options").and_then(Value::as_array) {
            for opt in arr.iter().take(MAX_QUESTION_OPTIONS) {
                if let Some(label) = opt
                    .as_str()
                    .or_else(|| opt.get("label").and_then(Value::as_str))
                {
                    let description = opt.get("description").and_then(Value::as_str).unwrap_or("");
                    options.push(ChatQuestionOption {
                        label: clamp_meta_text(label),
                        description: clamp_meta_text(description),
                    });
                }
            }
        }
        return (
            StructuredPendingPrompt {
                request_id: request_id.to_owned(),
                kind: "question".to_owned(),
                title: clamp_meta_text(&title),
                text: clamp_chat_text(&text),
                tool_name: clamp_meta_text(server_name.unwrap_or(method)),
                options,
                multi_select: false,
            },
            Vec::new(),
        );
    }

    if method == "item/permissions/requestApproval"
        || method.contains("permissions/requestApproval")
    {
        let detail = params
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || {
                    params
                        .get("permissions")
                        .and_then(|v| serde_json::to_string(v).ok())
                        .unwrap_or_default()
                },
                str::to_owned,
            );
        return (
            StructuredPendingPrompt {
                request_id: request_id.to_owned(),
                kind: "permission".to_owned(),
                title: clamp_meta_text("Approve Permissions"),
                text: clamp_chat_text(&detail),
                tool_name: clamp_meta_text("Permissions"),
                options: Vec::new(),
                multi_select: false,
            },
            Vec::new(),
        );
    }

    let tool_name = if method.contains("command") || method.contains("Command") {
        "Bash"
    } else if method.contains("fileChange") || method.contains("Patch") {
        "Edit"
    } else {
        method
    };
    let command_text = params.get("command").and_then(|v| {
        v.as_str().map(str::to_owned).or_else(|| {
            v.as_array().map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        })
    });
    let detail = command_text
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            params
                .get("reason")
                .or_else(|| params.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| serde_json::to_string(params).unwrap_or_default());
    (
        StructuredPendingPrompt {
            request_id: request_id.to_owned(),
            kind: "permission".to_owned(),
            title: clamp_meta_text(&format!("Approve {tool_name}")),
            text: clamp_chat_text(&detail),
            tool_name: clamp_meta_text(tool_name),
            options: Vec::new(),
            multi_select: false,
        },
        Vec::new(),
    )
}

fn build_codex_approval_result(
    method: &str,
    params: &Value,
    question_ids: &[String],
    approved: bool,
    answer: Option<&str>,
    options: &[String],
) -> Value {
    if method == "item/tool/requestUserInput" || method.contains("requestUserInput") {
        let mut ans_list: Vec<String> = options
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(text) = answer.map(str::trim).filter(|s| !s.is_empty())
            && !ans_list.iter().any(|existing| existing == text)
        {
            ans_list.push(text.to_owned());
        }
        let effective_answers = if approved { ans_list } else { Vec::new() };
        let mut answers_map = Map::new();
        if question_ids.is_empty() {
            if !effective_answers.is_empty() {
                answers_map.insert(
                    "default".to_owned(),
                    json!({ "answers": effective_answers }),
                );
            }
        } else {
            for qid in question_ids {
                answers_map.insert(qid.clone(), json!({ "answers": effective_answers }));
            }
        }
        return json!({ "answers": Value::Object(answers_map) });
    }

    if method == "mcpServer/elicitation/request" || method.contains("elicitation") {
        if !approved {
            return json!({ "action": "decline" });
        }
        let mut obj = Map::new();
        obj.insert("action".to_owned(), Value::String("accept".to_owned()));
        let is_url_mode = params.get("mode").and_then(Value::as_str) == Some("url");
        if !is_url_mode {
            let content = if let Some(raw) = answer.map(str::trim).filter(|s| !s.is_empty()) {
                if let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(raw) {
                    Value::Object(parsed)
                } else if let Some(props) = params
                    .pointer("/requestedSchema/properties")
                    .and_then(Value::as_object)
                    && props.len() == 1
                    && let Some((key, _)) = props.iter().next()
                {
                    let mut m = Map::new();
                    m.insert(key.clone(), Value::String(raw.to_owned()));
                    Value::Object(m)
                } else {
                    json!({ "text": raw })
                }
            } else if !options.is_empty() {
                if let Some(props) = params
                    .pointer("/requestedSchema/properties")
                    .and_then(Value::as_object)
                    && props.len() == 1
                    && let Some((key, prop_schema)) = props.iter().next()
                {
                    let mut m = Map::new();
                    let is_array = prop_schema.get("type").and_then(Value::as_str) == Some("array");
                    if is_array {
                        m.insert(key.clone(), json!(options));
                    } else if let Some(first) = options.first() {
                        m.insert(key.clone(), Value::String(first.clone()));
                    }
                    Value::Object(m)
                } else {
                    json!({ "selected": options })
                }
            } else {
                json!({})
            };
            obj.insert("content".to_owned(), content);
        }
        return Value::Object(obj);
    }

    if method == "item/permissions/requestApproval"
        || method.contains("permissions/requestApproval")
    {
        let granted = if approved {
            params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| json!({}))
        } else {
            json!({})
        };
        return json!({
            "permissions": granted,
            "scope": "turn",
        });
    }

    if method == "execCommandApproval" || method == "applyPatchApproval" {
        let decision = if approved {
            Value::String("approved".to_owned())
        } else if let Some(msg) = answer.map(str::trim).filter(|s| !s.is_empty()) {
            json!({ "denied": { "rejection": msg } })
        } else {
            Value::String("abort".to_owned())
        };
        return json!({ "decision": decision });
    }

    let decision = if approved { "accept" } else { "decline" };
    let mut obj = Map::new();
    obj.insert("decision".to_owned(), Value::String(decision.to_owned()));
    if let Some(msg) = answer.filter(|s| !s.is_empty()) {
        obj.insert("message".to_owned(), Value::String(msg.to_owned()));
    }
    Value::Object(obj)
}

fn json_id_to_string(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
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
