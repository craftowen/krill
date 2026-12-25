//! Universal Agent Client Protocol (ACP) JSON-RPC 2.0 stdio driver.
//!
//! Pure-`std` implementation covering all 5 ACP-capable providers in Krill's `BOT_RUNTIMES`:
//! - `agy` (`agy acp --stdio`, `--dangerously-skip-permissions`, `--add-dir`,
//!   `AGY_CLI_DISABLE_AUTO_UPDATE=true`, `_meta.antigravity.systemPrompt.append`)
//! - `opencode` / `opencode2` (`opencode acp`, `OPENCODE_CLIENT=acp`,
//!   `OPENCODE_ENABLE_QUESTION_TOOL=false`)
//! - `cursor` (`cursor-agent --disable-auto-update acp`)
//! - `omp` (`omp acp`, `PI_NO_PTY=1`, `--model=<m>`, `--append-system-prompt=<text>`)
//! - `grok` (`grok agent [--always-approve] stdio`)
//!
//! Wire contract:
//! - Handshake: `initialize` -> (optional non-interactive `authenticate`) -> `session/resume` or
//!   `session/load` (with replay suppression so historical updates never duplicate `bot-chats.db`),
//!   falling back cleanly to `session/new`.
//! - Turns: `session/prompt` runs asynchronously on the wire (streaming `session/update`
//!   notifications and `session/request_permission` requests until its JSON-RPC response returns).
//! - Live options: `session/set_config_option` (using discovered `model` / `thought_level` / `mode`
//!   config IDs) with fallback to `session/set_model` and `session/set_mode`, zero process restart.
//! - Interrupt: `session/cancel` notification.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::agent_history::{
    ChatItem, ChatItemKind, ChatQuestionOption, MAX_CHAT_TEXT, MAX_QUESTION_OPTIONS,
};
use serde_json::{Map, Value, json};

use crate::session::lock;

use super::{
    BoundedLine, EventSink, LiveOptionApply, MAX_NDJSON_LINE_BYTES, StructuredContextUsage,
    StructuredDriver, StructuredEvent, StructuredLaunchConfig, StructuredModelOption,
    StructuredPendingPrompt, StructuredSendOutcome, clamp_chat_text, clamp_meta_text,
    floor_char_boundary, json_u64, json_u64_opt, now_ms, prepare_background_command,
    read_bounded_line, spawn_stderr_drain, spawn_structured_process,
};

const MAX_PENDING_RPC: usize = 256;
const MAX_TRACKED_TOOLS: usize = 1024;
const JSON_RPC_METHOD_NOT_FOUND: i64 = -32601;

/// How a provider receives `StructuredLaunchConfig::append_system_prompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPromptMode {
    /// Inject via `_meta.antigravity.systemPrompt.append` on `session/new|resume|load`.
    MetaAntigravity,
    /// Pass via `--append-system-prompt=<text>` CLI flag (`omp`).
    CliFlagEquals,
    /// Prepend once to the first outbound `session/prompt` on newly created sessions.
    FirstTurnContext,
}

/// Static launch & protocol specification for an ACP provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpSpec {
    /// Canonical provider id (`"agy"`, `"opencode"`, `"cursor"`, `"omp"`, `"grok"`).
    pub provider: &'static str,
    /// Default executable name resolved in `PATH`.
    pub default_binary: &'static str,
    /// How `append_system_prompt` is delivered to this provider.
    pub system_prompt_mode: SystemPromptMode,
}

/// Resolves the [`AcpSpec`] for any ACP-backed provider ID or alias.
#[must_use]
pub fn acp_spec(provider: &str) -> Option<AcpSpec> {
    match krill_proto::agent::canonical_id(provider) {
        "agy" => Some(AcpSpec {
            provider: "agy",
            default_binary: "agy",
            system_prompt_mode: SystemPromptMode::MetaAntigravity,
        }),
        "opencode" | "opencode2" => Some(AcpSpec {
            provider: "opencode",
            default_binary: "opencode",
            system_prompt_mode: SystemPromptMode::FirstTurnContext,
        }),
        "cursor" => Some(AcpSpec {
            provider: "cursor",
            default_binary: "cursor-agent",
            system_prompt_mode: SystemPromptMode::FirstTurnContext,
        }),
        "omp" => Some(AcpSpec {
            provider: "omp",
            default_binary: "omp",
            system_prompt_mode: SystemPromptMode::CliFlagEquals,
        }),
        "grok" => Some(AcpSpec {
            provider: "grok",
            default_binary: "grok",
            system_prompt_mode: SystemPromptMode::FirstTurnContext,
        }),
        _ => None,
    }
}

/// Builds deterministic CLI arguments for launching an ACP server matching `spec`.
#[must_use]
pub fn build_acp_launch_args(spec: AcpSpec, cfg: &StructuredLaunchConfig) -> Vec<String> {
    let mut args = Vec::new();
    match spec.provider {
        "agy" => {
            args.push("acp".to_owned());
            args.push("--stdio".to_owned());
            if cfg.permission == Permission::Yolo
                && !cfg
                    .extra_args
                    .iter()
                    .any(|a| a == "--dangerously-skip-permissions")
            {
                args.push("--dangerously-skip-permissions".to_owned());
            }
            if let Some((_, bot_home)) = cfg
                .extra_env
                .iter()
                .find(|(k, v)| k == "KRILL_BOT_HOME" && !v.trim().is_empty())
            {
                let bot_home_path = Path::new(bot_home);
                let differs = cfg.cwd.as_os_str().is_empty() || bot_home_path != cfg.cwd.as_path();
                let already_present = cfg.extra_args.windows(2).any(|w| {
                    w.first().map(String::as_str) == Some("--add-dir")
                        && w.get(1).map(String::as_str) == Some(bot_home.as_str())
                });
                if differs && !already_present {
                    args.push("--add-dir".to_owned());
                    args.push(bot_home.clone());
                }
            }
        }
        "cursor" => {
            args.push("--disable-auto-update".to_owned());
            args.push("acp".to_owned());
        }
        "omp" => {
            args.push("acp".to_owned());
            if let Some(model) = cfg
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push(format!("--model={model}"));
            }
            if let Some(sys) = cfg
                .append_system_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push(format!("--append-system-prompt={sys}"));
            }
        }
        "grok" => {
            args.push("agent".to_owned());
            if cfg.permission == Permission::Yolo
                && !cfg.extra_args.iter().any(|a| a == "--always-approve")
            {
                args.push("--always-approve".to_owned());
            }
            args.push("stdio".to_owned());
        }
        // `opencode` and any default ACP server.
        _ => {
            args.push("acp".to_owned());
        }
    }
    args.extend(cfg.extra_args.iter().cloned());
    args
}

/// Builds provider-specific environment overrides for an ACP child process.
#[must_use]
pub fn build_acp_env(spec: AcpSpec, cfg: &StructuredLaunchConfig) -> Vec<(String, String)> {
    let mut env = Vec::new();
    match spec.provider {
        "agy" => {
            env.push(("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned()));
            if let Some(home) = cfg.account_home.as_deref() {
                env.push((
                    "ANTIGRAVITY_CLI_HOME".to_owned(),
                    home.to_string_lossy().into_owned(),
                ));
            }
        }
        "opencode" => {
            env.push(("OPENCODE_CLIENT".to_owned(), "acp".to_owned()));
            env.push((
                "OPENCODE_ENABLE_QUESTION_TOOL".to_owned(),
                "false".to_owned(),
            ));
            if let Some(home) = cfg.account_home.as_deref() {
                env.push((
                    "OPENCODE_CONFIG_DIR".to_owned(),
                    home.to_string_lossy().into_owned(),
                ));
            }
        }
        "omp" => {
            env.push(("PI_NO_PTY".to_owned(), "1".to_owned()));
            if let Some(home) = cfg.account_home.as_deref() {
                env.push((
                    "PI_CODING_AGENT_DIR".to_owned(),
                    home.to_string_lossy().into_owned(),
                ));
            }
        }
        _ => {}
    }
    env.extend(cfg.extra_env.iter().cloned());
    env
}

/// Builds the configured [`std::process::Command`] for launching an ACP stdio server.
pub(crate) fn build_acp_command(
    spec: AcpSpec,
    cfg: &StructuredLaunchConfig,
) -> io::Result<std::process::Command> {
    let args = build_acp_launch_args(spec, cfg);
    let env = build_acp_env(spec, cfg);
    let (mut cmd, _path) = prepare_background_command(
        spec.default_binary,
        cfg.binary.as_deref(),
        cfg.search_path.as_deref(),
    )?;
    cmd.args(&args);
    if !cfg.cwd.as_os_str().is_empty() && cfg.cwd.is_dir() {
        cmd.current_dir(&cfg.cwd);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    Ok(cmd)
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
    fn into_io(self, provider: &str, method: &str) -> io::Error {
        match self {
            Self::Io(err) => err,
            Self::Rpc(rpc) => io::Error::other(format!(
                "{provider} acp {method} error ({}): {}",
                rpc.code, rpc.message
            )),
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors independent ACP initialize agentCapabilities booleans"
)]
#[derive(Debug, Clone, Default)]
struct AcpCapabilities {
    supports_load: bool,
    supports_resume: bool,
    supports_http_mcp: bool,
    supports_agy_system_prompt: bool,
    auth_method_ids: Vec<String>,
    names: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct DiscoveredConfigIds {
    model_config_id: Option<String>,
    effort_config_id: Option<String>,
    mode_config_id: Option<String>,
    available_modes: Vec<String>,
    current_model: Option<String>,
    current_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PermissionWaitState {
    Pending,
    Resolved,
    Cancelled,
}

#[derive(Debug, Clone)]
struct AcpPermissionOption {
    option_id: String,
    name: String,
    kind: String,
}

#[derive(Debug)]
struct PendingPermissionEntry {
    raw_id: Value,
    options: Vec<AcpPermissionOption>,
    gate: Arc<(Mutex<PermissionWaitState>, Condvar)>,
}

#[derive(Debug, Default)]
struct ActivePromptState {
    rpc_id: Option<u64>,
    turn_id: String,
    assistant_buf: String,
    reasoning_buf: String,
    chunk_seq: u64,
    tool_names: HashMap<String, String>,
}

impl ActivePromptState {
    fn push_assistant(&mut self, delta: &str) {
        append_bounded(&mut self.assistant_buf, delta, MAX_CHAT_TEXT);
    }

    fn push_reasoning(&mut self, delta: &str) {
        append_bounded(&mut self.reasoning_buf, delta, MAX_CHAT_TEXT);
    }

    fn flush_reasoning(&mut self) -> Option<(String, String)> {
        let trimmed = self.reasoning_buf.trim();
        if trimmed.is_empty() {
            self.reasoning_buf.clear();
            return None;
        }
        self.chunk_seq = self.chunk_seq.saturating_add(1);
        let key = format!("acp:{}:reasoning:{}", self.turn_id, self.chunk_seq);
        let text = trimmed.to_owned();
        self.reasoning_buf.clear();
        Some((key, text))
    }

    fn flush_assistant(&mut self) -> Option<(String, String)> {
        let trimmed = self.assistant_buf.trim();
        if trimmed.is_empty() {
            self.assistant_buf.clear();
            return None;
        }
        self.chunk_seq = self.chunk_seq.saturating_add(1);
        let key = format!("acp:{}:msg:{}", self.turn_id, self.chunk_seq);
        let text = trimmed.to_owned();
        self.assistant_buf.clear();
        Some((key, text))
    }

    fn reset_for_turn(&mut self, rpc_id: u64, turn_id: String) {
        self.rpc_id = Some(rpc_id);
        self.turn_id = turn_id;
        self.assistant_buf.clear();
        self.reasoning_buf.clear();
        self.chunk_seq = 0;
    }
}

struct SharedState {
    session_id: SessionId,
    spec: AcpSpec,
    native_session_id: Mutex<String>,
    config_ids: Mutex<DiscoveredConfigIds>,
    prompt_state: Mutex<ActivePromptState>,
    pending_system_prompt: Mutex<Option<String>>,
    replaying_load: AtomicBool,
    auto_approve: AtomicBool,
    idle: AtomicBool,
    closed: AtomicBool,
    shutting_down: AtomicBool,
    next_rpc_id: AtomicU64,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    pending_rpc: Mutex<HashMap<u64, mpsc::Sender<Result<Value, RpcError>>>>,
    pending_permissions: Mutex<HashMap<String, PendingPermissionEntry>>,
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
                format!("{} acp stdin is closed", self.spec.provider),
            ));
        };
        writer.write_all(serialized.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()
    }

    fn send_notification(&self, method: &str, params: &Value) -> io::Result<()> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_json_line(&frame)
    }

    fn call(&self, method: &str, params: &Value, timeout: Duration) -> Result<Value, CallError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CallError::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{} acp driver is closed", self.spec.provider),
            )));
        }
        let id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = lock(&self.pending_rpc);
            if pending.len() >= MAX_PENDING_RPC {
                return Err(CallError::Io(io::Error::other(
                    "too many pending ACP JSON-RPC requests",
                )));
            }
            pending.insert(id, tx);
        }
        let frame = json!({
            "jsonrpc": "2.0",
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
                    format!("{} acp RPC {method} timed out", self.spec.provider),
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&self.pending_rpc).remove(&id);
                Err(CallError::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("{} acp RPC {method} channel closed", self.spec.provider),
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
        let perms: Vec<_> = std::mem::take(&mut *lock(&self.pending_permissions))
            .into_values()
            .collect();
        for entry in perms {
            let (mutex, cv) = &*entry.gate;
            *lock(mutex) = PermissionWaitState::Cancelled;
            cv.notify_all();
        }
    }
}

/// Pure-`std` universal ACP JSON-RPC 2.0 stdio driver.
pub struct AcpDriver {
    pid: u32,
    control_timeout: Duration,
    shared: Arc<SharedState>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for AcpDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpDriver")
            .field("provider", &self.shared.spec.provider)
            .field("pid", &self.pid)
            .field("session_id", &self.shared.session_id)
            .field("idle", &self.shared.idle.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for AcpDriver {
    fn drop(&mut self) {
        self.shutdown(Duration::from_millis(500));
    }
}

struct AcpInitInfo {
    native_id: String,
    models: Vec<StructuredModelOption>,
    capabilities: Vec<String>,
}

impl AcpDriver {
    /// Spawns the configured ACP stdio server and performs the full handshake (`initialize` ->
    /// `session/resume|load|new`) before returning.
    pub fn spawn(cfg: &StructuredLaunchConfig, sink: EventSink) -> io::Result<Self> {
        let spec = acp_spec(&cfg.provider).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported ACP provider: {}", cfg.provider),
            )
        })?;
        let mut cmd = build_acp_command(spec, cfg)?;
        let mut process = spawn_structured_process(&mut cmd)?;
        let pid = process.id();
        let stdin = process
            .stdin
            .take()
            .ok_or_else(|| io::Error::other(format!("{} acp stdin unavailable", spec.provider)))?;
        let stdout = process
            .stdout
            .take()
            .ok_or_else(|| io::Error::other(format!("{} acp stdout unavailable", spec.provider)))?;
        let stderr_capture = process.stderr.take().map(|pipe| {
            spawn_stderr_drain(
                format!("acp-{}-stderr-{}", spec.provider, cfg.session_id.0),
                pipe,
            )
        });

        Self::start_with_streams(
            spec,
            cfg,
            stdout,
            stdin,
            pid,
            Some(process),
            stderr_capture,
            sink,
        )
    }

    /// Constructs an [`AcpDriver`] over arbitrary `Read`/`Write` pipes for unit & integration tests.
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
        let spec = acp_spec(&cfg.provider).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported ACP provider: {}", cfg.provider),
            )
        })?;
        Self::start_with_streams(spec, cfg, stdout, stdin, pid, None, None, sink)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor unifying real Child spawn and in-process pipe harness"
    )]
    fn start_with_streams<R, W>(
        spec: AcpSpec,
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
        let pending_sys = if spec.system_prompt_mode == SystemPromptMode::FirstTurnContext {
            cfg.append_system_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        let shared = Arc::new(SharedState {
            session_id: cfg.session_id,
            spec,
            native_session_id: Mutex::new(String::new()),
            config_ids: Mutex::new(DiscoveredConfigIds::default()),
            prompt_state: Mutex::new(ActivePromptState::default()),
            pending_system_prompt: Mutex::new(pending_sys),
            replaying_load: AtomicBool::new(false),
            auto_approve: AtomicBool::new(cfg.permission == Permission::Yolo),
            idle: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            next_rpc_id: AtomicU64::new(1),
            stdin: Mutex::new(Some(Box::new(stdin))),
            pending_rpc: Mutex::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            child: Mutex::new(child),
            stderr_capture: Mutex::new(stderr_capture),
            sink,
        });

        let reader_shared = Arc::clone(&shared);
        let reader_handle = std::thread::Builder::new()
            .name(format!("acp-{}-stdout-{}", spec.provider, cfg.session_id.0))
            .spawn(move || run_stdout_loop(&reader_shared, stdout))?;

        let driver = Self {
            pid,
            control_timeout: cfg.control_timeout(),
            shared,
            reader_thread: Mutex::new(Some(reader_handle)),
        };

        let init_timeout = cfg.initialize_timeout();
        let init_info = match driver.initialize_and_open_session(cfg, init_timeout) {
            Ok(info) => info,
            Err(err) => {
                driver.shutdown(Duration::from_millis(500));
                return Err(err);
            }
        };

        (driver.shared.sink)(StructuredEvent::SessionInitialized {
            session_id: cfg.session_id,
            provider: spec.provider.to_owned(),
            native_id: init_info.native_id,
            account_home: cfg.account_home.clone(),
            models: init_info.models,
            capabilities: init_info.capabilities,
        });

        Ok(driver)
    }

    fn initialize_and_open_session(
        &self,
        cfg: &StructuredLaunchConfig,
        timeout: Duration,
    ) -> io::Result<AcpInitInfo> {
        let init_params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "krill",
                "title": "Krill",
                "version": krill_proto::release_version(),
            }
        });
        let init_resp = self
            .shared
            .call("initialize", &init_params, timeout)
            .map_err(|e| e.into_io(self.shared.spec.provider, "initialize"))?;
        let caps = parse_acp_capabilities(&init_resp, self.shared.spec);

        let (session_resp, native_id, resumed) =
            self.open_or_resume_session(cfg, &caps, timeout)?;
        lock(&self.shared.native_session_id).clone_from(&native_id);
        if resumed {
            // Resumed sessions already hold prior system context.
            *lock(&self.shared.pending_system_prompt) = None;
        }

        let (models, discovered) = parse_acp_session_metadata(&session_resp);
        *lock(&self.shared.config_ids) = discovered;

        // Best-effort initial model / effort / permission mode alignment.
        if let Some(model) = cfg
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let already = lock(&self.shared.config_ids)
                .current_model
                .as_deref()
                .is_some_and(|cur| cur == model);
            if !already {
                self.set_model(model).ok();
            }
        }
        if let Some(effort) = cfg
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let already = lock(&self.shared.config_ids)
                .current_effort
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(effort));
            if !already {
                self.set_effort(effort).ok();
            }
        }
        if cfg.permission == Permission::Yolo || cfg.permission_mode_override.is_some() {
            self.apply_permission_mode_best_effort(
                cfg.permission,
                cfg.permission_mode_override.as_deref(),
            );
        }

        Ok(AcpInitInfo {
            native_id,
            models,
            capabilities: caps.names,
        })
    }

    fn open_or_resume_session(
        &self,
        cfg: &StructuredLaunchConfig,
        caps: &AcpCapabilities,
        timeout: Duration,
    ) -> io::Result<(Value, String, bool)> {
        let cwd_str = cfg.cwd.to_string_lossy().into_owned();
        let mcp_servers = filter_acp_mcp_servers(&cfg.acp_mcp_servers, caps.supports_http_mcp);
        let meta = build_acp_session_meta(self.shared.spec, cfg, caps);

        if let Some(resume_id) = cfg
            .resume_native_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if caps.supports_resume {
                let params = build_session_open_params(
                    Some(resume_id),
                    &cwd_str,
                    &mcp_servers,
                    meta.as_ref(),
                );
                match self.call_with_local_auth_retry("session/resume", &params, caps, timeout) {
                    Ok(resp) => {
                        let sid =
                            extract_acp_session_id(&resp).unwrap_or_else(|| resume_id.to_owned());
                        return Ok((resp, sid, true));
                    }
                    Err(err) => {
                        tracing::info!(
                            session = self.shared.session_id.0,
                            provider = self.shared.spec.provider,
                            reason = %err,
                            "acp session/resume failed; trying fallback"
                        );
                    }
                }
            }
            if caps.supports_load {
                let params = build_session_open_params(
                    Some(resume_id),
                    &cwd_str,
                    &mcp_servers,
                    meta.as_ref(),
                );
                self.shared.replaying_load.store(true, Ordering::Release);
                let load_res =
                    self.call_with_local_auth_retry("session/load", &params, caps, timeout);
                self.shared.replaying_load.store(false, Ordering::Release);
                match load_res {
                    Ok(resp) => {
                        let sid =
                            extract_acp_session_id(&resp).unwrap_or_else(|| resume_id.to_owned());
                        return Ok((resp, sid, true));
                    }
                    Err(err) => {
                        tracing::info!(
                            session = self.shared.session_id.0,
                            provider = self.shared.spec.provider,
                            reason = %err,
                            "acp session/load failed; falling back to session/new"
                        );
                    }
                }
            }
        }

        let new_params = build_session_open_params(None, &cwd_str, &mcp_servers, meta.as_ref());
        let resp = self
            .call_with_local_auth_retry("session/new", &new_params, caps, timeout)
            .map_err(|err| io::Error::other(err.to_string()))?;
        let sid = extract_acp_session_id(&resp).ok_or_else(|| {
            io::Error::other(format!(
                "{} acp session/new response missing sessionId",
                self.shared.spec.provider
            ))
        })?;
        Ok((resp, sid, false))
    }

    fn call_with_local_auth_retry(
        &self,
        method: &str,
        params: &Value,
        caps: &AcpCapabilities,
        timeout: Duration,
    ) -> io::Result<Value> {
        match self.shared.call(method, params, timeout) {
            Ok(val) => Ok(val),
            Err(CallError::Rpc(rpc))
                if is_auth_required_error(&rpc)
                    && caps.auth_method_ids.iter().any(|m| m == "agent") =>
            {
                self.shared
                    .call("authenticate", &json!({ "methodId": "agent" }), timeout)
                    .ok();
                self.shared
                    .call(method, params, timeout)
                    .map_err(|e| e.into_io(self.shared.spec.provider, method))
            }
            Err(other) => Err(other.into_io(self.shared.spec.provider, method)),
        }
    }

    fn apply_permission_mode_best_effort(&self, mode: Permission, override_mode: Option<&str>) {
        let sid = lock(&self.shared.native_session_id).clone();
        if sid.is_empty() {
            return;
        }
        let (mode_config_id, available) = {
            let cfg_ids = lock(&self.shared.config_ids);
            (
                cfg_ids.mode_config_id.clone(),
                cfg_ids.available_modes.clone(),
            )
        };
        let target_mode =
            if let Some(custom) = override_mode.map(str::trim).filter(|s| !s.is_empty()) {
                Some(custom.to_owned())
            } else if self.shared.spec.provider == "agy" {
                let desired = match mode {
                    Permission::Yolo => "auto",
                    Permission::Manual => "default",
                };
                available
                    .iter()
                    .any(|m| m == desired)
                    .then(|| desired.to_owned())
            } else {
                None
            };
        let Some(value) = target_mode else {
            return;
        };
        let best_effort_timeout = self.control_timeout.min(Duration::from_secs(3));
        if let Some(config_id) = mode_config_id {
            self.shared
                .call(
                    "session/set_config_option",
                    &json!({ "sessionId": sid, "configId": config_id, "value": value }),
                    best_effort_timeout,
                )
                .ok();
        } else {
            self.shared
                .call(
                    "session/set_mode",
                    &json!({ "sessionId": sid, "modeId": value }),
                    best_effort_timeout,
                )
                .ok();
        }
    }

    /// Returns a redacted byte count of captured stderr lines for diagnostics.
    #[must_use]
    pub fn stderr_len(&self) -> usize {
        lock(&self.shared.stderr_capture)
            .as_ref()
            .map_or(0, |buf| lock(buf).len())
    }
}

impl StructuredDriver for AcpDriver {
    fn provider(&self) -> &'static str {
        self.shared.spec.provider
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn native_session_id(&self) -> Option<String> {
        let id = lock(&self.shared.native_session_id).clone();
        (!id.is_empty()).then_some(id)
    }

    fn is_idle(&self) -> bool {
        self.shared.idle.load(Ordering::Acquire)
            && lock(&self.shared.pending_permissions).is_empty()
    }

    fn send_prompt(
        &self,
        submission_id: &str,
        prompt: &str,
        steer: bool,
    ) -> io::Result<StructuredSendOutcome> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Ok(StructuredSendOutcome::ProvablyUnwritten {
                reason: format!(
                    "{} acp driver has already exited",
                    self.shared.spec.provider
                ),
            });
        }
        let native_sid = lock(&self.shared.native_session_id).clone();
        if native_sid.is_empty() {
            return Ok(StructuredSendOutcome::ProvablyUnwritten {
                reason: format!(
                    "{} acp session is not initialized",
                    self.shared.spec.provider
                ),
            });
        }

        let sys_prefix = lock(&self.shared.pending_system_prompt).clone();
        let wire_text = if let Some(ref sys) = sys_prefix {
            format!("[System instructions]\n{sys}\n[End system instructions]\n\n{prompt}")
        } else {
            prompt.to_owned()
        };

        let rpc_id = self.shared.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "session/prompt",
            "params": {
                "sessionId": native_sid,
                "prompt": [{ "type": "text", "text": wire_text }],
            }
        });

        self.shared.idle.store(false, Ordering::Release);
        {
            let mut ps = lock(&self.shared.prompt_state);
            ps.reset_for_turn(rpc_id, submission_id.to_owned());
        }

        if let Err(err) = self.shared.write_json_line(&frame) {
            self.shared.idle.store(true, Ordering::Release);
            {
                let mut ps = lock(&self.shared.prompt_state);
                if ps.rpc_id == Some(rpc_id) {
                    ps.rpc_id = None;
                }
            }
            if matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected
            ) {
                return Ok(StructuredSendOutcome::ProvablyUnwritten {
                    reason: format!(
                        "{} acp stdin write failed: {}",
                        self.shared.spec.provider,
                        err.kind()
                    ),
                });
            }
            return Err(err);
        }

        if sys_prefix.is_some() {
            *lock(&self.shared.pending_system_prompt) = None;
        }

        (self.shared.sink)(StructuredEvent::PromptEchoObserved {
            session_id: self.shared.session_id,
            submission_id: submission_id.to_owned(),
        });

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
        let sid = lock(&self.shared.native_session_id).clone();
        if sid.is_empty() {
            return Ok(LiveOptionApply::DeferredToNextTurn {
                model: Some(trimmed.to_owned()),
                effort: None,
            });
        }
        let model_cfg_id = lock(&self.shared.config_ids).model_config_id.clone();

        if let Some(config_id) = model_cfg_id {
            match self.shared.call(
                "session/set_config_option",
                &json!({ "sessionId": sid, "configId": config_id, "value": trimmed }),
                self.control_timeout,
            ) {
                Ok(resp) => {
                    update_config_options_from_response(&self.shared, &resp);
                    lock(&self.shared.config_ids).current_model = Some(trimmed.to_owned());
                    return Ok(LiveOptionApply::Applied {
                        model: Some(trimmed.to_owned()),
                        effort: None,
                    });
                }
                Err(CallError::Io(err)) => return Err(err),
                Err(CallError::Rpc(first_err)) => {
                    // Fall back to legacy `session/set_model` (e.g. `agy` level model IDs).
                    match self.shared.call(
                        "session/set_model",
                        &json!({ "sessionId": sid, "modelId": trimmed }),
                        self.control_timeout,
                    ) {
                        Ok(_) => {
                            lock(&self.shared.config_ids).current_model = Some(trimmed.to_owned());
                            return Ok(LiveOptionApply::Applied {
                                model: Some(trimmed.to_owned()),
                                effort: None,
                            });
                        }
                        Err(CallError::Io(err)) => return Err(err),
                        Err(CallError::Rpc(second_err)) => {
                            if first_err.code == JSON_RPC_METHOD_NOT_FOUND
                                && second_err.code == JSON_RPC_METHOD_NOT_FOUND
                            {
                                return Ok(LiveOptionApply::DeferredToNextTurn {
                                    model: Some(trimmed.to_owned()),
                                    effort: None,
                                });
                            }
                            return Ok(LiveOptionApply::Unsupported {
                                reason: first_err.message,
                            });
                        }
                    }
                }
            }
        }

        // No discovered model config option yet: try `session/set_model` then `session/set_config_option`.
        match self.shared.call(
            "session/set_model",
            &json!({ "sessionId": sid, "modelId": trimmed }),
            self.control_timeout,
        ) {
            Ok(_) => {
                lock(&self.shared.config_ids).current_model = Some(trimmed.to_owned());
                Ok(LiveOptionApply::Applied {
                    model: Some(trimmed.to_owned()),
                    effort: None,
                })
            }
            Err(CallError::Io(err)) => Err(err),
            Err(CallError::Rpc(rpc)) if rpc.code == JSON_RPC_METHOD_NOT_FOUND => {
                match self.shared.call(
                    "session/set_config_option",
                    &json!({ "sessionId": sid, "configId": "model", "value": trimmed }),
                    self.control_timeout,
                ) {
                    Ok(resp) => {
                        update_config_options_from_response(&self.shared, &resp);
                        lock(&self.shared.config_ids).current_model = Some(trimmed.to_owned());
                        Ok(LiveOptionApply::Applied {
                            model: Some(trimmed.to_owned()),
                            effort: None,
                        })
                    }
                    Err(CallError::Io(err)) => Err(err),
                    Err(CallError::Rpc(e2)) if e2.code == JSON_RPC_METHOD_NOT_FOUND => {
                        Ok(LiveOptionApply::DeferredToNextTurn {
                            model: Some(trimmed.to_owned()),
                            effort: None,
                        })
                    }
                    Err(CallError::Rpc(e2)) => {
                        Ok(LiveOptionApply::Unsupported { reason: e2.message })
                    }
                }
            }
            Err(CallError::Rpc(rpc)) => Ok(LiveOptionApply::Unsupported {
                reason: rpc.message,
            }),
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
        let sid = lock(&self.shared.native_session_id).clone();
        if sid.is_empty() {
            return Ok(LiveOptionApply::DeferredToNextTurn {
                model: None,
                effort: Some(trimmed.to_owned()),
            });
        }
        let mapped_value =
            if self.shared.spec.provider == "omp" && trimmed.eq_ignore_ascii_case("none") {
                "off"
            } else {
                trimmed
            };
        let discovered = lock(&self.shared.config_ids).effort_config_id.clone();
        let candidates: Vec<String> = if let Some(cid) = discovered {
            vec![cid]
        } else {
            vec![
                "thought_level".to_owned(),
                "effort".to_owned(),
                "thinking".to_owned(),
            ]
        };
        let mut last_rpc: Option<RpcError> = None;
        for config_id in candidates {
            match self.shared.call(
                "session/set_config_option",
                &json!({ "sessionId": sid, "configId": config_id, "value": mapped_value }),
                self.control_timeout,
            ) {
                Ok(resp) => {
                    update_config_options_from_response(&self.shared, &resp);
                    let mut ids = lock(&self.shared.config_ids);
                    ids.effort_config_id = Some(config_id);
                    ids.current_effort = Some(trimmed.to_owned());
                    return Ok(LiveOptionApply::Applied {
                        model: None,
                        effort: Some(trimmed.to_owned()),
                    });
                }
                Err(CallError::Io(err)) => return Err(err),
                Err(CallError::Rpc(rpc)) => {
                    let not_found = rpc.code == JSON_RPC_METHOD_NOT_FOUND;
                    last_rpc = Some(rpc);
                    if not_found {
                        return Ok(LiveOptionApply::DeferredToNextTurn {
                            model: None,
                            effort: Some(trimmed.to_owned()),
                        });
                    }
                }
            }
        }
        Ok(LiveOptionApply::Unsupported {
            reason: last_rpc.map_or_else(
                || "effort configuration is not supported by this ACP server".to_owned(),
                |r| r.message,
            ),
        })
    }

    fn set_permission_mode(&self, mode: Permission) -> io::Result<()> {
        self.shared
            .auto_approve
            .store(mode == Permission::Yolo, Ordering::Release);
        self.apply_permission_mode_best_effort(mode, None);
        Ok(())
    }

    fn respond_prompt(
        &self,
        request_id: &str,
        approved: bool,
        answer: Option<&str>,
        options: &[String],
    ) -> io::Result<()> {
        let entry = lock(&self.shared.pending_permissions)
            .remove(request_id)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "no pending {} acp permission for request_id {request_id}",
                        self.shared.spec.provider
                    ),
                )
            })?;
        let outcome = build_acp_permission_outcome(&entry.options, approved, answer, options);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": entry.raw_id,
            "result": { "outcome": outcome },
        });
        let write_res = self.shared.write_json_line(&frame);
        let (mutex, cv) = &*entry.gate;
        *lock(mutex) = PermissionWaitState::Resolved;
        cv.notify_all();
        write_res
    }

    fn interrupt(&self) -> io::Result<()> {
        let sid = lock(&self.shared.native_session_id).clone();
        if sid.is_empty() {
            return Ok(());
        }
        self.shared
            .send_notification("session/cancel", &json!({ "sessionId": sid }))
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

fn run_stdout_loop<R: Read>(shared: &Arc<SharedState>, stdout: R) {
    let mut reader = BufReader::new(stdout);
    let mut line_buf = Vec::with_capacity(4096);

    loop {
        match read_bounded_line(&mut reader, &mut line_buf, MAX_NDJSON_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::Oversized) => {
                tracing::warn!(
                    session = shared.session_id.0,
                    provider = shared.spec.provider,
                    "discarded oversized ACP JSON-RPC line"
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
                handle_acp_message(shared, &value);
            }
            Err(err) => {
                if err.kind() != io::ErrorKind::Interrupted {
                    tracing::warn!(
                        session = shared.session_id.0,
                        provider = shared.spec.provider,
                        kind = ?err.kind(),
                        "ACP stdout reader ended on io error"
                    );
                    break;
                }
            }
        }
    }

    shared.closed.store(true, Ordering::Release);
    shared.idle.store(true, Ordering::Release);
    shared.fail_all_pending_waiters("ACP server stdout closed");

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

fn handle_acp_message(shared: &SharedState, msg: &Value) {
    let has_id = msg.get("id").is_some_and(|v| !v.is_null());
    let method = msg.get("method").and_then(Value::as_str);

    if has_id && method.is_none() {
        handle_rpc_response(shared, msg);
        return;
    }

    if has_id && let Some(method_name) = method {
        handle_inbound_request(shared, msg, method_name);
        return;
    }

    if let Some(method_name) = method {
        let params = msg.get("params").unwrap_or(&Value::Null);
        handle_notification(shared, method_name, params);
    }
}

fn handle_rpc_response(shared: &SharedState, msg: &Value) {
    let Some(id) = msg.get("id").and_then(Value::as_u64) else {
        return;
    };

    // Check if this response completes the active asynchronous `session/prompt` turn.
    let active_turn_match = {
        let mut ps = lock(&shared.prompt_state);
        if ps.rpc_id == Some(id) {
            let reasoning = ps.flush_reasoning();
            let assistant = ps.flush_assistant();
            let turn_id = ps.turn_id.clone();
            ps.rpc_id = None;
            Some((turn_id, reasoning, assistant))
        } else {
            None
        }
    };
    if let Some((turn_id, reasoning, assistant)) = active_turn_match {
        if let Some((key, text)) = reasoning {
            emit_reasoning_item(shared, &turn_id, key, &text);
        }
        if let Some((key, text)) = assistant {
            emit_assistant_item(shared, &turn_id, key, &text, "");
        }
        if let Some(result) = msg.get("result")
            && let Some(usage) = extract_acp_usage(shared, result)
        {
            (shared.sink)(StructuredEvent::ContextUsage {
                session_id: shared.session_id,
                usage,
            });
        }
        let (is_error, error_text) = if let Some(err) = msg.get("error") {
            let text = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ACP prompt error")
                .to_owned();
            if is_rate_limit_message(&text) {
                (shared.sink)(StructuredEvent::RateLimited {
                    session_id: shared.session_id,
                    reset_at_secs: None,
                    message: text.clone(),
                });
            }
            (true, Some(text))
        } else {
            let stop = msg
                .pointer("/result/stopReason")
                .and_then(Value::as_str)
                .unwrap_or("end_turn");
            let err_stop =
                stop.eq_ignore_ascii_case("error") || stop.eq_ignore_ascii_case("refusal");
            (err_stop, err_stop.then(|| stop.to_owned()))
        };
        shared.idle.store(true, Ordering::Release);
        (shared.sink)(StructuredEvent::TurnFinished {
            session_id: shared.session_id,
            turn_id,
            is_error,
            error_text,
            leaf_uuid: None,
        });
        return;
    }

    let Some(tx) = lock(&shared.pending_rpc).remove(&id) else {
        return;
    };
    if let Some(err) = msg.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("ACP RPC error")
            .to_owned();
        tx.send(Err(RpcError { code, message })).ok();
    } else {
        let result = msg.get("result").cloned().unwrap_or_else(|| json!({}));
        tx.send(Ok(result)).ok();
    }
}

fn handle_inbound_request(shared: &SharedState, msg: &Value, method: &str) {
    let Some(raw_id) = msg.get("id").cloned() else {
        return;
    };
    let params = msg.get("params").unwrap_or(&Value::Null);

    if method == "session/request_permission" {
        let options = parse_acp_permission_options(params);
        if shared.auto_approve.load(Ordering::Acquire) {
            let outcome = build_acp_permission_outcome(&options, true, None, &[]);
            let reply = json!({
                "jsonrpc": "2.0",
                "id": raw_id,
                "result": { "outcome": outcome },
            });
            shared.write_json_line(&reply).ok();
            return;
        }
        let req_id_str = json_id_to_string(&raw_id);
        let prompt = build_pending_prompt_from_acp(&req_id_str, params, &options);
        let gate = Arc::new((Mutex::new(PermissionWaitState::Pending), Condvar::new()));
        lock(&shared.pending_permissions).insert(
            req_id_str,
            PendingPermissionEntry {
                raw_id,
                options,
                gate,
            },
        );
        (shared.sink)(StructuredEvent::PermissionRequested {
            session_id: shared.session_id,
            req: prompt,
        });
        return;
    }

    let reply = json!({
        "jsonrpc": "2.0",
        "id": raw_id,
        "error": {
            "code": JSON_RPC_METHOD_NOT_FOUND,
            "message": format!("unsupported ACP client method: {method}"),
        }
    });
    shared.write_json_line(&reply).ok();
}

fn handle_notification(shared: &SharedState, method: &str, params: &Value) {
    if method != "session/update" {
        return;
    }
    let update = params.get("update").unwrap_or(params);
    let kind = update
        .get("sessionUpdate")
        .or_else(|| update.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default();

    // Always apply config/mode metadata updates even during `session/load`.
    if kind == "config_option_update" || kind == "config_options_update" {
        update_config_options_from_response(shared, update);
        return;
    }
    if kind == "current_mode_update" {
        return;
    }

    // Suppress historical replayed chunks during `session/load` so `bot-chats.db` never duplicates.
    if shared.replaying_load.load(Ordering::Acquire) {
        return;
    }

    match kind {
        "agent_message_chunk" => {
            let delta = extract_chunk_text(update);
            if delta.is_empty() {
                return;
            }
            let (turn_id, flushed_reasoning) = {
                let mut ps = lock(&shared.prompt_state);
                let reasoning = ps.flush_reasoning();
                ps.push_assistant(&delta);
                (ps.turn_id.clone(), reasoning)
            };
            if let Some((key, text)) = flushed_reasoning {
                emit_reasoning_item(shared, &turn_id, key, &text);
            }
            (shared.sink)(StructuredEvent::StreamDelta {
                session_id: shared.session_id,
                turn_id,
                is_reasoning: false,
                text_delta: delta,
            });
        }
        "agent_thought_chunk" => {
            let delta = extract_chunk_text(update);
            if delta.is_empty() {
                return;
            }
            let turn_id = {
                let mut ps = lock(&shared.prompt_state);
                ps.push_reasoning(&delta);
                ps.turn_id.clone()
            };
            (shared.sink)(StructuredEvent::StreamDelta {
                session_id: shared.session_id,
                turn_id,
                is_reasoning: true,
                text_delta: delta,
            });
        }
        "tool_call" => {
            handle_acp_tool_call(shared, update, false);
        }
        "tool_call_update" => {
            handle_acp_tool_call(shared, update, true);
        }
        "plan" => {
            if let Some(entries) = update.get("entries").and_then(Value::as_array) {
                let mut lines = Vec::with_capacity(entries.len());
                for entry in entries {
                    let content = entry
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if content.is_empty() {
                        continue;
                    }
                    let status = entry
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending");
                    let marker = match status {
                        "completed" => "[x]",
                        "in_progress" => "[-]",
                        _ => "[ ]",
                    };
                    lines.push(format!("{marker} {content}"));
                }
                if !lines.is_empty() {
                    let turn_id = lock(&shared.prompt_state).turn_id.clone();
                    emit_assistant_item(
                        shared,
                        &turn_id,
                        format!("acp:{turn_id}:plan"),
                        &lines.join("\n"),
                        "Plan",
                    );
                }
            }
        }
        _ => {
            if let Some(usage) = extract_acp_usage(shared, update) {
                (shared.sink)(StructuredEvent::ContextUsage {
                    session_id: shared.session_id,
                    usage,
                });
            }
        }
    }
}

fn handle_acp_tool_call(shared: &SharedState, update: &Value, is_update: bool) {
    let tool_id = update
        .get("toolCallId")
        .or_else(|| update.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool")
        .to_owned();
    let status = update
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("pending");
    let raw_title = update
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_kind = update
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (turn_id, flushed_reasoning, flushed_assistant, tool_name) = {
        let mut ps = lock(&shared.prompt_state);
        let reasoning = ps.flush_reasoning();
        let assistant = ps.flush_assistant();
        let resolved_name = raw_title
            .or(raw_kind)
            .map(str::to_owned)
            .or_else(|| ps.tool_names.get(&tool_id).cloned())
            .unwrap_or_else(|| "Tool".to_owned());
        if ps.tool_names.len() >= MAX_TRACKED_TOOLS {
            ps.tool_names.clear();
        }
        ps.tool_names.insert(tool_id.clone(), resolved_name.clone());
        (ps.turn_id.clone(), reasoning, assistant, resolved_name)
    };

    if let Some((key, text)) = flushed_reasoning {
        emit_reasoning_item(shared, &turn_id, key, &text);
    }
    if let Some((key, text)) = flushed_assistant {
        emit_assistant_item(shared, &turn_id, key, &text, "");
    }

    let file_path = extract_acp_location(update);
    let input_text = format_acp_raw_payload(update.get("rawInput"));
    let is_finished =
        status.eq_ignore_ascii_case("completed") || status.eq_ignore_ascii_case("failed");
    let is_error = status.eq_ignore_ascii_case("failed");

    if !is_update || (!is_finished && (!input_text.is_empty() || raw_title.is_some())) {
        let body = if !input_text.is_empty() {
            input_text
        } else if !file_path.is_empty() {
            file_path.clone()
        } else {
            tool_name.clone()
        };
        (shared.sink)(StructuredEvent::ItemCommitted {
            session_id: shared.session_id,
            item_key: format!("acp:{tool_id}"),
            turn_id: turn_id.clone(),
            item: ChatItem {
                kind: ChatItemKind::ToolCall,
                title: clamp_meta_text(&tool_name),
                tool_name: clamp_meta_text(&tool_name),
                tool_id: clamp_meta_text(&tool_id),
                file_path: clamp_meta_text(&file_path),
                text: clamp_chat_text(body.trim()),
                ..ChatItem::default()
            },
        });
    }

    if is_finished {
        let output = extract_acp_tool_output(update);
        if !output.trim().is_empty() || is_error {
            (shared.sink)(StructuredEvent::ItemCommitted {
                session_id: shared.session_id,
                item_key: format!("acp:{tool_id}:result"),
                turn_id,
                item: ChatItem {
                    kind: ChatItemKind::ToolResult,
                    tool_name: clamp_meta_text(&tool_name),
                    tool_id: clamp_meta_text(&tool_id),
                    file_path: clamp_meta_text(&file_path),
                    text: clamp_chat_text(output.trim()),
                    is_error,
                    ..ChatItem::default()
                },
            });
        }
    }
}

fn emit_reasoning_item(shared: &SharedState, turn_id: &str, item_key: String, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    (shared.sink)(StructuredEvent::ItemCommitted {
        session_id: shared.session_id,
        item_key,
        turn_id: turn_id.to_owned(),
        item: ChatItem {
            kind: ChatItemKind::Reasoning,
            text: clamp_chat_text(text.trim()),
            ..ChatItem::default()
        },
    });
}

fn emit_assistant_item(
    shared: &SharedState,
    turn_id: &str,
    item_key: String,
    text: &str,
    title: &str,
) {
    if text.trim().is_empty() {
        return;
    }
    (shared.sink)(StructuredEvent::ItemCommitted {
        session_id: shared.session_id,
        item_key,
        turn_id: turn_id.to_owned(),
        item: ChatItem {
            kind: ChatItemKind::Assistant,
            title: clamp_meta_text(title),
            text: clamp_chat_text(text.trim()),
            ..ChatItem::default()
        },
    });
}

fn parse_acp_capabilities(resp: &Value, spec: AcpSpec) -> AcpCapabilities {
    let agent_caps = resp
        .get("agentCapabilities")
        .or_else(|| resp.get("agent_capabilities"))
        .unwrap_or(&Value::Null);
    let session_caps = agent_caps
        .get("sessionCapabilities")
        .or_else(|| agent_caps.get("session_capabilities"));
    let mcp_caps = agent_caps
        .get("mcpCapabilities")
        .or_else(|| agent_caps.get("mcp_capabilities"));

    let supports_load = agent_caps
        .get("loadSession")
        .or_else(|| agent_caps.get("load_session"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || session_caps
            .and_then(|s| s.get("load"))
            .is_some_and(|v| !v.is_null());
    let supports_resume = session_caps
        .and_then(|s| s.get("resume"))
        .is_some_and(|v| !v.is_null());
    let supports_http_mcp = mcp_caps
        .and_then(|m| m.get("http"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let supports_agy_system_prompt = agent_caps
        .pointer("/_meta/antigravity/systemPrompt/append")
        .and_then(Value::as_bool)
        .unwrap_or(spec.provider == "agy");
    let auth_method_ids: Vec<String> = resp
        .get("authMethods")
        .or_else(|| resp.get("auth_methods"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut names = vec!["acp".to_owned()];
    if supports_load {
        names.push("load_session".to_owned());
    }
    if supports_resume {
        names.push("resume_session".to_owned());
    }
    if supports_http_mcp {
        names.push("mcp_http".to_owned());
    }
    AcpCapabilities {
        supports_load,
        supports_resume,
        supports_http_mcp,
        supports_agy_system_prompt,
        auth_method_ids,
        names,
    }
}

fn filter_acp_mcp_servers(servers: &[Value], supports_http_mcp: bool) -> Vec<Value> {
    servers
        .iter()
        .filter(|srv| {
            let is_http = srv
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("http") || t.eq_ignore_ascii_case("sse"));
            !is_http || supports_http_mcp
        })
        .cloned()
        .collect()
}

fn build_acp_session_meta(
    spec: AcpSpec,
    cfg: &StructuredLaunchConfig,
    caps: &AcpCapabilities,
) -> Option<Value> {
    if spec.system_prompt_mode == SystemPromptMode::MetaAntigravity
        && caps.supports_agy_system_prompt
        && let Some(sys) = cfg
            .append_system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(json!({
            "antigravity": {
                "systemPrompt": {
                    "append": sys,
                }
            }
        }));
    }
    None
}

fn build_session_open_params(
    resume_id: Option<&str>,
    cwd: &str,
    mcp_servers: &[Value],
    meta: Option<&Value>,
) -> Value {
    let mut map = Map::new();
    if let Some(sid) = resume_id {
        map.insert("sessionId".to_owned(), Value::String(sid.to_owned()));
    }
    map.insert("cwd".to_owned(), Value::String(cwd.to_owned()));
    map.insert("mcpServers".to_owned(), Value::Array(mcp_servers.to_vec()));
    if let Some(m) = meta {
        map.insert("_meta".to_owned(), m.clone());
    }
    Value::Object(map)
}

fn extract_acp_session_id(val: &Value) -> Option<String> {
    val.get("sessionId")
        .or_else(|| val.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_acp_session_metadata(resp: &Value) -> (Vec<StructuredModelOption>, DiscoveredConfigIds) {
    let mut discovered = DiscoveredConfigIds::default();
    let mut effort_levels: Vec<String> = Vec::new();
    let mut models: Vec<StructuredModelOption> = Vec::new();

    if let Some(modes) = resp.get("modes")
        && let Some(arr) = modes.get("availableModes").and_then(Value::as_array)
    {
        for m in arr {
            if let Some(id) = m.get("id").and_then(Value::as_str) {
                discovered.available_modes.push(id.to_owned());
            }
        }
    }

    if let Some(opts) = resp.get("configOptions").and_then(Value::as_array) {
        for opt in opts {
            let id = opt.get("id").and_then(Value::as_str).unwrap_or_default();
            let category = opt
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let current = opt
                .get("currentValue")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if category == "thought_level"
                || matches!(
                    id,
                    "thought_level" | "effort" | "thinking" | "reasoning_effort"
                )
            {
                discovered.effort_config_id = Some(id.to_owned());
                discovered.current_effort = current;
                if let Some(items) = opt.get("options").and_then(Value::as_array) {
                    effort_levels = extract_select_values(items);
                }
            } else if category == "mode" || id == "mode" {
                discovered.mode_config_id = Some(id.to_owned());
                if discovered.available_modes.is_empty()
                    && let Some(items) = opt.get("options").and_then(Value::as_array)
                {
                    discovered.available_modes = extract_select_values(items);
                }
            }
        }
        for opt in opts {
            let id = opt.get("id").and_then(Value::as_str).unwrap_or_default();
            let category = opt
                .get("category")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if category == "model" || id == "model" {
                discovered.model_config_id = Some(id.to_owned());
                discovered.current_model = opt
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(items) = opt.get("options").and_then(Value::as_array) {
                    models = parse_config_option_models(items, &effort_levels);
                }
            }
        }
    }

    if models.is_empty()
        && let Some(m_obj) = resp.get("models")
    {
        if discovered.current_model.is_none() {
            discovered.current_model = m_obj
                .get("currentModelId")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if let Some(arr) = m_obj.get("availableModels").and_then(Value::as_array) {
            for entry in arr {
                let Some(mid) = entry
                    .get("modelId")
                    .or_else(|| entry.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(mid);
                models.push(StructuredModelOption {
                    id: mid.to_owned(),
                    display_name: name.to_owned(),
                    resolved_model: None,
                    supports_effort: !effort_levels.is_empty(),
                    supported_effort_levels: effort_levels.clone(),
                    supports_fast_mode: false,
                    supports_auto_mode: false,
                    disabled: false,
                });
            }
        }
    }

    (models, discovered)
}

fn update_config_options_from_response(shared: &SharedState, resp: &Value) {
    if resp.get("configOptions").is_none() {
        return;
    }
    let (_, next) = parse_acp_session_metadata(resp);
    let mut cur = lock(&shared.config_ids);
    if next.model_config_id.is_some() {
        cur.model_config_id = next.model_config_id;
    }
    if next.effort_config_id.is_some() {
        cur.effort_config_id = next.effort_config_id;
    }
    if next.mode_config_id.is_some() {
        cur.mode_config_id = next.mode_config_id;
    }
    if !next.available_modes.is_empty() {
        cur.available_modes = next.available_modes;
    }
    if next.current_model.is_some() {
        cur.current_model = next.current_model;
    }
    if next.current_effort.is_some() {
        cur.current_effort = next.current_effort;
    }
}

fn extract_select_values(items: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if let Some(group_items) = item.get("options").and_then(Value::as_array) {
            out.extend(extract_select_values(group_items));
        } else if let Some(val) = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(val.to_owned());
        }
    }
    out
}

fn parse_config_option_models(
    items: &[Value],
    effort_levels: &[String],
) -> Vec<StructuredModelOption> {
    let mut out = Vec::new();
    for item in items {
        if let Some(group_items) = item.get("options").and_then(Value::as_array) {
            out.extend(parse_config_option_models(group_items, effort_levels));
            continue;
        }
        let Some(val) = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(val);
        out.push(StructuredModelOption {
            id: val.to_owned(),
            display_name: name.to_owned(),
            resolved_model: None,
            supports_effort: !effort_levels.is_empty(),
            supported_effort_levels: effort_levels.to_vec(),
            supports_fast_mode: false,
            supports_auto_mode: false,
            disabled: false,
        });
    }
    out
}

fn parse_acp_permission_options(params: &Value) -> Vec<AcpPermissionOption> {
    params
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    let option_id = opt
                        .get("optionId")
                        .or_else(|| opt.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?
                        .to_owned();
                    let name = opt
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&option_id)
                        .to_owned();
                    let kind = opt
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    Some(AcpPermissionOption {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn build_pending_prompt_from_acp(
    request_id: &str,
    params: &Value,
    options: &[AcpPermissionOption],
) -> StructuredPendingPrompt {
    let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
    let tool_name = tool_call
        .get("title")
        .or_else(|| tool_call.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("Tool")
        .to_owned();
    let input_summary = format_acp_raw_payload(tool_call.get("rawInput"));
    let text = if input_summary.is_empty() {
        tool_name.clone()
    } else {
        input_summary
    };
    let chat_options: Vec<ChatQuestionOption> = options
        .iter()
        .take(MAX_QUESTION_OPTIONS)
        .map(|o| ChatQuestionOption {
            label: clamp_meta_text(&o.name),
            description: clamp_meta_text(&o.kind),
        })
        .collect();
    StructuredPendingPrompt {
        request_id: request_id.to_owned(),
        kind: "permission".to_owned(),
        title: clamp_meta_text(&format!("Approve {tool_name}")),
        text: clamp_chat_text(&text),
        tool_name: clamp_meta_text(&tool_name),
        options: chat_options,
        multi_select: false,
    }
}

fn build_acp_permission_outcome(
    options: &[AcpPermissionOption],
    approved: bool,
    answer: Option<&str>,
    selected_options: &[String],
) -> Value {
    if approved {
        // Prefer an explicit user choice matching option_id or display name.
        let pick = selected_options
            .first()
            .map(String::as_str)
            .or(answer)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|wanted| {
                options.iter().find(|o| {
                    o.option_id.eq_ignore_ascii_case(wanted) || o.name.eq_ignore_ascii_case(wanted)
                })
            })
            .or_else(|| options.iter().find(|o| o.kind == "allow_once"))
            .or_else(|| options.iter().find(|o| o.kind == "allow_always"))
            .or_else(|| options.iter().find(|o| o.kind.starts_with("allow")))
            .or_else(|| options.first());
        if let Some(opt) = pick {
            return json!({
                "outcome": "selected",
                "optionId": opt.option_id,
            });
        }
        return json!({ "outcome": "cancelled" });
    }

    let reject = options
        .iter()
        .find(|o| o.kind == "reject_once")
        .or_else(|| options.iter().find(|o| o.kind == "reject_always"))
        .or_else(|| options.iter().find(|o| o.kind.starts_with("reject")));
    if let Some(opt) = reject {
        json!({
            "outcome": "selected",
            "optionId": opt.option_id,
        })
    } else {
        json!({ "outcome": "cancelled" })
    }
}

fn extract_chunk_text(update: &Value) -> String {
    if let Some(content) = update.get("content") {
        if let Some(s) = content.as_str() {
            return s.to_owned();
        }
        if let Some(s) = content.get("text").and_then(Value::as_str) {
            return s.to_owned();
        }
    }
    update
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn extract_acp_location(update: &Value) -> String {
    update
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|loc| loc.get("path").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

fn format_acp_raw_payload(raw: Option<&Value>) -> String {
    let Some(val) = raw else {
        return String::new();
    };
    if val.is_null() {
        return String::new();
    }
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    serde_json::to_string(val).unwrap_or_default()
}

fn extract_acp_tool_output(update: &Value) -> String {
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for entry in arr {
            if let Some(t) = entry
                .pointer("/content/text")
                .or_else(|| entry.get("text"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                parts.push(t.to_owned());
            } else if let Some(new_text) = entry.get("newText").and_then(Value::as_str)
                && !new_text.trim().is_empty()
            {
                let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
                if path.is_empty() {
                    parts.push(new_text.to_owned());
                } else {
                    parts.push(format!("{path}:\n{new_text}"));
                }
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    format_acp_raw_payload(update.get("rawOutput"))
}

fn extract_acp_usage(shared: &SharedState, val: &Value) -> Option<StructuredContextUsage> {
    let usage = val
        .pointer("/_meta/antigravity/turnUsage")
        .or_else(|| val.pointer("/_meta/usage"))
        .or_else(|| val.get("usage"))
        .unwrap_or(val);

    let input = json_u64(usage, "inputTokens")
        .max(json_u64(usage, "input_tokens"))
        .max(json_u64(usage, "used"));
    let cache_read = json_u64(usage, "cachedReadTokens")
        .max(json_u64(usage, "cache_read_input_tokens"))
        .max(json_u64(usage, "cachedInputTokens"));
    let cache_write =
        json_u64(usage, "cachedWriteTokens").max(json_u64(usage, "cache_creation_input_tokens"));
    let output = json_u64(usage, "outputTokens").max(json_u64(usage, "output_tokens"));
    let context_window = json_u64_opt(usage, "contextWindow")
        .or_else(|| json_u64_opt(usage, "context_window"))
        .or_else(|| json_u64_opt(usage, "size"))
        .unwrap_or(0);
    let model = usage
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| lock(&shared.config_ids).current_model.clone())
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

fn is_auth_required_error(rpc: &RpcError) -> bool {
    let lower = rpc.message.to_ascii_lowercase();
    rpc.code == -32000 && (lower.contains("auth") || lower.contains("login"))
}

fn is_rate_limit_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("429")
        || lower.contains("quota")
}

fn append_bounded(target: &mut String, delta: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(target.len());
    if remaining == 0 {
        return;
    }
    if delta.len() <= remaining {
        target.push_str(delta);
    } else {
        let cut = floor_char_boundary(delta, remaining);
        if let Some(prefix) = delta.get(..cut) {
            target.push_str(prefix);
        }
    }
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
    bytes.get(start..end).unwrap_or(&[])
}
