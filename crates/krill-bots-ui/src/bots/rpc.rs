// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Non-blocking RPC transport, response validation, avatar/session metadata, and CSV helpers for Krill Bots UI.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::bots::{
    BOTS_ITEM_WAITING_CAPABILITY, BOTS_STRUCTURED_CAPABILITY, BotAccessRequest,
    BotAccessRequestStatus, BotAgentModel, BotChatStateSnapshot, BotConfig, BotEngineMode,
    BotFolder, BotId, BotItem, BotItemRerouteMode, BotItemStatus, BotRpcRequest, BotRpcResponse,
    BotSessionLifecycle, BotSessionSummary, FieldPatch, MAX_RPC_AVATAR_PNG_BYTES,
};
use krill_proto::control::{FEAT_CONTROL, Reply, Request};
use krill_proto::daemon;
use krill_proto::ipc::{self, ClientRole, FEAT_BOTS};
use krill_proto::os::net::UnixStream;
use krill_proto::screen::Msg as _;

use crate::hosts::{HostId, HostTarget};
use crate::i18n::catalog::bots as text;

/// Non-blocking injectable RPC closure for `BotRpcRequest` -> `BotRpcResponse`.
pub type BotRpcCall = Arc<dyn Fn(&BotRpcRequest) -> Result<BotRpcResponse, String> + Send + Sync>;

pub use krill_ui::bot_types::{BotSessionMeta, parse_avatar_color};

/// Krill's 8 enabled bot agent runtimes (aligned with Orca's enabled bot agents).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotRuntimeOption {
    pub id: &'static str,
}

impl BotRuntimeOption {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self.id {
            "claude" => text::RUNTIME_CLAUDE.get(),
            "codex" => text::RUNTIME_CODEX.get(),
            "agy" => text::RUNTIME_AGY.get(),
            "opencode" => text::RUNTIME_OPENCODE.get(),
            "cursor" => text::RUNTIME_CURSOR.get(),
            "pi" => text::RUNTIME_PI.get(),
            "grok" => text::RUNTIME_GROK.get(),
            "omp" => text::RUNTIME_OMP.get(),
            _ => self.id,
        }
    }
}

/// All 8 enabled Krill bot agent runtimes.
pub const BOT_RUNTIMES: [BotRuntimeOption; 8] = [
    BotRuntimeOption { id: "claude" },
    BotRuntimeOption { id: "codex" },
    BotRuntimeOption { id: "agy" },
    BotRuntimeOption { id: "opencode" },
    BotRuntimeOption { id: "cursor" },
    BotRuntimeOption { id: "pi" },
    BotRuntimeOption { id: "grok" },
    BotRuntimeOption { id: "omp" },
];

/// Display label for any bot runtime `agent_id`.
#[must_use]
pub fn runtime_display_label(agent_id: &str) -> String {
    let canon = krill_proto::agent::canonical_id(agent_id);
    if let Some(opt) = BOT_RUNTIMES.iter().find(|r| r.id == canon) {
        opt.label().to_owned()
    } else {
        agent_id.to_owned()
    }
}

/// Maps any persisted avatar color name or `#rrggbb` string to a semantic [`TabColor`].
/// Supported reasoning effort choices (empty string = runtime default).
pub const BOT_EFFORT_OPTIONS: [&str; 6] = ["", "low", "medium", "high", "xhigh", "max"];

const CLAUDE_EFFORT_OPTIONS: [&str; 6] = ["", "low", "medium", "high", "xhigh", "max"];
const CODEX_EFFORT_OPTIONS: [&str; 5] = ["", "low", "medium", "high", "xhigh"];
const NO_EFFORT_OPTIONS: [&str; 1] = [""];

fn normalize_claude_model_family(model_id: &str) -> Option<&str> {
    let prefix = model_id.get(..7)?;
    if !prefix.eq_ignore_ascii_case("claude-") {
        return None;
    }
    let rest = model_id.get(7..)?;
    let (family, after) = rest.split_once('-')?;
    (!family.is_empty() && !after.is_empty()).then_some(family)
}

/// Reasoning effort choices accepted by `runtime_id` (empty string = runtime default).
#[must_use]
pub fn effort_options_for_runtime(runtime_id: &str) -> &'static [&'static str] {
    match krill_proto::agent::canonical_id(runtime_id) {
        "claude" | "openclaude" => &CLAUDE_EFFORT_OPTIONS,
        "codex" | "grok" | "omp" => &CODEX_EFFORT_OPTIONS,
        "agy" | "pi" => &BOT_EFFORT_OPTIONS,
        _ => &NO_EFFORT_OPTIONS,
    }
}

/// Reasoning effort choices valid for `(runtime_id, model)` (empty string = runtime default).
/// Intersects runtime-supported CLI efforts with per-model capabilities (e.g. Haiku 5.5 and
/// GPT-5.4 Mini only support low/medium/high), and returns only `[""]` for `agy` models whose
/// ID already encodes an effort suffix.
#[must_use]
pub fn effort_options_for_model(runtime_id: &str, model: Option<&str>) -> Vec<&'static str> {
    let canon = krill_proto::agent::canonical_id(runtime_id);
    if canon == "agy"
        && model.is_some_and(|m| krill_proto::agent::strip_agy_effort_suffix(m).1.is_some())
    {
        return vec![""];
    }
    let runtime_opts = effort_options_for_runtime(canon);
    if let Some(model_id) = model.map(str::trim).filter(|m| !m.is_empty()) {
        let lookup_id = if canon == "claude" {
            normalize_claude_model_family(model_id).unwrap_or(model_id)
        } else {
            model_id
        };
        if let Some(bm) = crate::agent_models::builtin(canon)
            .0
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(lookup_id))
        {
            return runtime_opts
                .iter()
                .copied()
                .filter(|e| e.is_empty() || bm.efforts.contains(e))
                .collect();
        }
    }
    runtime_opts.to_vec()
}

/// Localized generic error for an unexpected daemon RPC response variant.
#[must_use]
pub fn unexpected_response_error() -> String {
    text::ERR_UNEXPECTED_DAEMON_RESPONSE.get().to_owned()
}

/// Whether a [`BotSessionSummary`] is a bot group chat worker session rather than a 1:1 Home Chat.
#[must_use]
pub fn is_group_session(session: &BotSessionSummary) -> bool {
    session.kind == krill_proto::bots::BotSessionKind::Group || session.label.contains(" (group:")
}

/// Whether `agent_id` runs on the structured zero-PTY stdio engine (all 8 `BOT_RUNTIMES`).
#[must_use]
pub fn supports_structured_engine_for_agent(agent_id: &str) -> bool {
    matches!(
        krill_proto::agent::canonical_id(agent_id),
        "claude" | "codex" | "agy" | "opencode" | "cursor" | "pi" | "omp" | "grok"
    )
}

/// Optimistically infers `(engine_mode, lifecycle)` from `SessionStarted { pid, .. }` before the
/// first `ListBotSessions` / `GetBotChatState` refresh arrives.
#[must_use]
pub fn inferred_started_session_mode(
    agent_id: &str,
    pid: u32,
) -> (BotEngineMode, BotSessionLifecycle) {
    if pid == 0 {
        let engine = if supports_structured_engine_for_agent(agent_id) {
            BotEngineMode::Structured
        } else {
            BotEngineMode::Pty
        };
        (engine, BotSessionLifecycle::AtRest)
    } else {
        (BotEngineMode::Pty, BotSessionLifecycle::Live)
    }
}

/// Whether `session` is openable without spawning a fresh PTY (live or parked `AtRest`, not `Closed`).
#[must_use]
pub fn is_active_or_at_rest(session: &BotSessionSummary) -> bool {
    session.lifecycle != BotSessionLifecycle::Closed
        && (session.live || session.lifecycle == BotSessionLifecycle::AtRest)
}

/// Whether `session` (optionally enriched by `state`) is currently parked `AtRest` (`pid == 0`).
#[must_use]
pub fn is_at_rest_bot_session(
    session: &BotSessionSummary,
    state: Option<&BotChatStateSnapshot>,
) -> bool {
    let lifecycle = state.map_or(session.lifecycle, |s| s.lifecycle);
    if lifecycle == BotSessionLifecycle::AtRest {
        return true;
    }
    if lifecycle == BotSessionLifecycle::Closed || lifecycle == BotSessionLifecycle::PtyTakeover {
        return false;
    }
    let engine = state.map_or(session.engine_mode, |s| s.engine_mode);
    session.pid == 0
        && (engine == BotEngineMode::Structured || (session.live && session.last_error.is_none()))
}

/// Whether the bot session is backed by the structured engine (and not yet handed over to a PTY).
#[must_use]
pub fn is_structured_bot_session(
    session: Option<&BotSessionSummary>,
    state: Option<&BotChatStateSnapshot>,
) -> bool {
    let lifecycle = state
        .map(|s| s.lifecycle)
        .or_else(|| session.map(|s| s.lifecycle));
    if matches!(
        lifecycle,
        Some(BotSessionLifecycle::PtyTakeover | BotSessionLifecycle::Closed)
    ) {
        return false;
    }
    let engine = state
        .map(|s| s.engine_mode)
        .or_else(|| session.map(|s| s.engine_mode))
        .unwrap_or(BotEngineMode::Pty);
    if engine == BotEngineMode::Structured {
        return true;
    }
    if lifecycle == Some(BotSessionLifecycle::AtRest)
        || session.is_some_and(|s| s.pid == 0 && s.last_error.is_none())
    {
        let active_agent = state
            .map(|s| s.active_agent_id.as_str())
            .filter(|a| !a.trim().is_empty())
            .or_else(|| {
                session
                    .and_then(|s| s.active_agent_id.as_deref())
                    .filter(|a| !a.trim().is_empty())
            });
        if active_agent.is_some_and(supports_structured_engine_for_agent) {
            return true;
        }
    }
    false
}

/// Whether `session` is ready to receive prompts (never shown as exited/dead).
#[must_use]
pub fn is_ready_bot_session(
    session: &BotSessionSummary,
    state: Option<&BotChatStateSnapshot>,
) -> bool {
    let lifecycle = state.map_or(session.lifecycle, |s| s.lifecycle);
    if lifecycle == BotSessionLifecycle::Closed {
        return false;
    }
    if lifecycle == BotSessionLifecycle::AtRest || is_at_rest_bot_session(session, state) {
        return true;
    }
    if is_structured_bot_session(Some(session), state) {
        return true;
    }
    session.live
}

/// Returns `true` when a `TakeoverBotTerminal { force: false }` error indicates an active turn.
#[must_use]
pub fn is_takeover_busy_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("busy")
        || lower.contains("force=true")
        || lower.contains("force: true")
        || lower.contains("turn is active")
        || lower.contains("active turn")
        || lower.contains("active-turn")
        || lower.contains("mid-flight")
        || lower.contains("in progress")
}

/// Returns `true` when an older daemon rejects a v0.5.20 structured bot RPC at decode/dispatch time.
#[must_use]
pub fn is_unsupported_structured_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    let bad_req = krill_proto::control::Failure::BadRequest
        .to_string()
        .to_ascii_lowercase();
    lower == bad_req
        || lower.contains(&bad_req)
        || lower.contains("unknown variant")
        || lower.contains("unknown action")
        || lower.contains("unsupported")
        || lower.contains("not implemented")
        || lower.contains("not yet implemented")
        || lower.contains("invalid request")
}

/// Whether a [`BotSessionSummary`] is a 1:1 Home Chat session (excluding group, worker,
/// schedule, suggestion, secondary chat, and external connector sessions, `DAEMON-6`/`BOTS-21`).
#[must_use]
pub fn is_home_chat_session(session: &BotSessionSummary) -> bool {
    session.link_id.is_none()
        && session.kind == krill_proto::bots::BotSessionKind::Home
        && !is_group_session(session)
}

/// Localized display label for a reasoning effort string.
#[must_use]
pub fn effort_label(effort: &str) -> &'static str {
    match effort.trim().to_ascii_lowercase().as_str() {
        "low" => text::EFFORT_LOW.get(),
        "medium" => text::EFFORT_MEDIUM.get(),
        "high" => text::EFFORT_HIGH.get(),
        "xhigh" | "very_high" | "very-high" => text::EFFORT_XHIGH.get(),
        "max" => text::EFFORT_MAX.get(),
        _ => text::EFFORT_DEFAULT.get(),
    }
}

/// Validates and wraps raw PNG bytes into a GPUI [`gpui::Image`] handle.
pub fn decode_png_avatar(bytes: &[u8]) -> Result<Arc<gpui::Image>, String> {
    const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.len() > MAX_RPC_AVATAR_PNG_BYTES.min(512 * 1024) {
        return Err(text::SETTINGS_AVATAR_TOO_LARGE.get().to_owned());
    }
    if bytes.len() < PNG_MAGIC.len() || bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err(text::SETTINGS_AVATAR_INVALID_PNG.get().to_owned());
    }
    Ok(Arc::new(gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        bytes.to_vec(),
    )))
}

/// Default read timeout for slow/mutating bot daemon RPC calls (OAuth/sync/tidy/look-around/spawn).
const BOT_RPC_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Dedicated read timeout for `SendBotChatPrompt`: daemon `deliver_owner_prompt` waits up to
/// `PREAMBLE_SERIAL_WAIT` (32s) plus `deliver_bot_input` submit confirmation (`DAEMON-2`/`CHAT-3`).
const BOT_RPC_PROMPT_TIMEOUT: Duration = Duration::from_secs(50);
/// Budget for group messages that may wake multiple member bots sequentially.
const BOT_RPC_GROUP_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
/// Tighter read timeout for lightweight read-only daemon state queries (prevents hung remote polls).
const BOT_RPC_FAST_READ_TIMEOUT: Duration = Duration::from_secs(8);
const BOT_RPC_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum idle persistent control connections kept per host target.
const MAX_IDLE_CONNS_PER_HOST: usize = 2;
const REMOTE_MAX_IDLE_CONNS_PER_HOST: usize = 1;
/// Drop pooled idle bot connections after this duration so stale remote streams don't linger.
const POOL_IDLE_TTL: Duration = Duration::from_secs(60);
const REMOTE_POOL_IDLE_TTL: Duration = Duration::from_secs(60);

fn pool_limits(allow_local_launch: bool) -> (usize, Duration) {
    if allow_local_launch {
        (MAX_IDLE_CONNS_PER_HOST, POOL_IDLE_TTL)
    } else {
        (REMOTE_MAX_IDLE_CONNS_PER_HOST, REMOTE_POOL_IDLE_TTL)
    }
}
/// Pipeline read-only frames in one `write_all` only when total encoded payload stays small,
/// preventing socket send-buffer deadlocks on large bodies.
const MAX_PIPELINE_WRITE_BYTES: usize = 16 * 1024;
/// Maximum number of `GetBotAvatar` frames pipelined in one round-trip.
const AVATAR_PIPELINE_CHUNK: usize = 4;

/// Pool lookup key that intentionally excludes `RemoteConnector` so transport resources are not retained.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PoolKey {
    host: HostId,
    socket: PathBuf,
    allow_local_launch: bool,
}

impl PoolKey {
    fn of(target: &HostTarget) -> Self {
        Self {
            host: target.host().clone(),
            socket: target.socket().to_owned(),
            allow_local_launch: target.allow_local_launch(),
        }
    }
}

struct PooledConn {
    stream: UnixStream,
    epoch: u64,
    idle_since: Instant,
}

type PoolMap = Mutex<BTreeMap<PoolKey, VecDeque<PooledConn>>>;

fn connection_pool() -> &'static PoolMap {
    static POOL: OnceLock<PoolMap> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Drops any idle pooled bot RPC connections for `host` (call on host disconnect/target change).
pub fn invalidate_host_connections(host: &HostId) {
    if let Ok(mut pool) = connection_pool().lock() {
        pool.retain(|key, _| &key.host != host);
    }
}

fn checkout_pooled_conn(target: &HostTarget) -> Option<PooledConn> {
    let key = PoolKey::of(target);
    let (_, ttl) = pool_limits(key.allow_local_launch);
    let epoch = target.transport_epoch();
    let now = Instant::now();
    let mut pool = connection_pool().lock().ok()?;
    pool.retain(|k, q| {
        let (_, k_ttl) = pool_limits(k.allow_local_launch);
        q.retain(|c| now.saturating_duration_since(c.idle_since) < k_ttl);
        !q.is_empty()
    });
    let queue = pool.get_mut(&key)?;
    while let Some(conn) = queue.pop_front() {
        if conn.epoch == epoch && now.saturating_duration_since(conn.idle_since) < ttl {
            if queue.is_empty() {
                pool.remove(&key);
            }
            return Some(conn);
        }
    }
    pool.remove(&key);
    None
}

fn return_pooled_conn(target: &HostTarget, stream: UnixStream, epoch: u64) {
    if !target.is_current() || target.transport_epoch() != epoch {
        return;
    }
    let key = PoolKey::of(target);
    let (max_idle, ttl) = pool_limits(key.allow_local_launch);
    let Ok(mut pool) = connection_pool().lock() else {
        return;
    };
    let now = Instant::now();
    let queue = pool.entry(key).or_default();
    queue.retain(|c| c.epoch == epoch && now.saturating_duration_since(c.idle_since) < ttl);
    while queue.len() >= max_idle {
        queue.pop_back();
    }
    queue.push_front(PooledConn {
        stream,
        epoch,
        idle_since: now,
    });
}

fn unwrap_capabilities(mut req: &BotRpcRequest) -> &BotRpcRequest {
    while let BotRpcRequest::WithCapabilities { request, .. } = req {
        req = request;
    }
    req
}

/// Returns `true` for side-effect-free read RPCs that can safely retry once on a fresh control
/// connection after a transient pooled-stream error and use the fast read timeout.
///
/// Kept separate from [`BotRpcRequest::is_read_only`], which is the `Role::Observer` RBAC
/// allowlist and intentionally excludes `ListAccessRequests` because replies carry pairing tokens.
fn is_idempotent_read(req: &BotRpcRequest) -> bool {
    req.is_read_only()
        || matches!(
            unwrap_capabilities(req),
            BotRpcRequest::ListAccessRequests { .. }
        )
}

/// RPCs whose daemon handler may wake or start a bot session (or deliver to an external
/// channel) before it replies, so they share `SendBotChatPrompt`'s longer budget (`FLOW-10`).
fn wakes_session(req: &BotRpcRequest) -> bool {
    matches!(
        req,
        BotRpcRequest::SendBotChatPrompt { .. }
            | BotRpcRequest::AnswerBotItem { .. }
            | BotRpcRequest::AnswerBotItemWithOptions { .. }
            | BotRpcRequest::RerouteBotItem { .. }
            | BotRpcRequest::SendGroupMessage { .. }
            | BotRpcRequest::SendGroupMessageWithAudience { .. }
            | BotRpcRequest::StartBotSession { .. }
            | BotRpcRequest::StartSuggestion { .. }
            | BotRpcRequest::RunScheduleNow { .. }
            | BotRpcRequest::DecideAccessRequest { .. }
            | BotRpcRequest::RedeemPairingCode { .. }
            | BotRpcRequest::RetryBotKickoff { .. }
            | BotRpcRequest::SendBotRunAgain { .. }
            | BotRpcRequest::SendBotMail { .. }
            | BotRpcRequest::ResetBotChat { .. }
            | BotRpcRequest::RestartBotSession { .. }
            | BotRpcRequest::SwitchBotSessionAgent { .. }
            | BotRpcRequest::TakeoverBotTerminal { .. }
            | BotRpcRequest::SendBotParallelTurn { .. }
            | BotRpcRequest::SendBotParallelTurnFollowUp { .. }
            | BotRpcRequest::PromoteQueuedBotPrompt { .. }
            | BotRpcRequest::DelegateBotTask { .. }
    )
}

fn read_timeout_for(req: &BotRpcRequest) -> Duration {
    let inner = unwrap_capabilities(req);
    if matches!(
        inner,
        BotRpcRequest::SendGroupMessage { .. } | BotRpcRequest::SendGroupMessageWithAudience { .. }
    ) {
        return BOT_RPC_GROUP_PROMPT_TIMEOUT;
    }
    if wakes_session(inner) {
        return BOT_RPC_PROMPT_TIMEOUT;
    }
    if !is_idempotent_read(inner) {
        return BOT_RPC_READ_TIMEOUT;
    }
    match inner {
        BotRpcRequest::ListAgentModels { .. }
        | BotRpcRequest::ImportExternalBots { .. }
        | BotRpcRequest::McpOAuthStatus { .. }
        | BotRpcRequest::ListComposioConnections { .. } => BOT_RPC_READ_TIMEOUT,
        _ => BOT_RPC_FAST_READ_TIMEOUT,
    }
}

fn is_transient_stream_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock
    )
}

/// Connection-level drop errors where a freshly dialed SSH relay/ControlMaster socket died
/// mid-handshake or before sending a reply (distinct from `TimedOut` so slow hosts aren't
/// waited on twice).
fn is_dead_stream_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    )
}

fn connect_bot_stream(target: &HostTarget) -> io::Result<(UnixStream, u64)> {
    let hello = daemon::client_hello(ClientRole::App, "krill-app-bots");
    let (conn, epoch) = target.connect_with_epoch(&hello).map_err(|err| match err {
        daemon::Error::Io(io_err) => {
            if crate::hosts::HostManager::is_backoff_active_error(&io_err) {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("cannot talk to krilld: {io_err}"),
                )
            } else if io_err.kind() == io::ErrorKind::WouldBlock {
                io::Error::new(io::ErrorKind::TimedOut, "cannot talk to krilld: timed out")
            } else {
                io::Error::new(io_err.kind(), format!("cannot talk to krilld: {io_err}"))
            }
        }
        other => io::Error::other(other),
    })?;
    let need = FEAT_CONTROL | FEAT_BOTS;
    if conn.negotiated.features & need != need {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            unsupported_error(&conn.server.build),
        ));
    }
    Ok((conn.stream, epoch))
}

fn map_socket_io_error(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::WouldBlock {
        io::Error::new(io::ErrorKind::TimedOut, "bot RPC timed out")
    } else {
        err
    }
}

/// Sends one or more `BotRpcRequest` frames on an open control stream.
/// When every frame fits inside [`MAX_PIPELINE_WRITE_BYTES`], writes all frames in a single
/// `write_all` so remote hosts pay only one network RTT instead of N sequential RTTs.
fn exchange_batch_on_stream(
    sock: &mut UnixStream,
    reqs: &[BotRpcRequest],
    read_timeout: Duration,
) -> io::Result<Vec<Result<BotRpcResponse, String>>> {
    sock.set_read_timeout(Some(read_timeout)).ok();
    sock.set_write_timeout(Some(BOT_RPC_WRITE_TIMEOUT)).ok();

    let mut encoded = Vec::with_capacity(reqs.len());
    let mut total_bytes = 0usize;
    for req in reqs {
        let frame = Request::Bot(req.clone()).encode()?;
        total_bytes = total_bytes.saturating_add(frame.len());
        encoded.push(frame);
    }

    let mut replies = Vec::with_capacity(reqs.len());
    if encoded.len() > 1 && total_bytes <= MAX_PIPELINE_WRITE_BYTES {
        let mut combined = Vec::with_capacity(total_bytes);
        for frame in &encoded {
            combined.extend_from_slice(frame);
        }
        sock.write_all(&combined).map_err(map_socket_io_error)?;
        for _ in 0..encoded.len() {
            let (kind, body) = ipc::read_frame(sock)
                .map_err(map_socket_io_error)?
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            match Reply::decode(kind, &body)? {
                Reply::Bot(resp) => replies.push(Ok(resp)),
                Reply::Failed(failure) => replies.push(Err(failure.to_string())),
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
    } else {
        for frame in &encoded {
            sock.write_all(frame).map_err(map_socket_io_error)?;
            let (kind, body) = ipc::read_frame(sock)
                .map_err(map_socket_io_error)?
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            match Reply::decode(kind, &body)? {
                Reply::Bot(resp) => replies.push(Ok(resp)),
                Reply::Failed(failure) => replies.push(Err(failure.to_string())),
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
    }
    Ok(replies)
}

/// Capabilities advertised by the Krill Desktop client so `Waiting` items are never downgraded
/// (`#47429`) and `v0.5.20` structured-first bot sessions are negotiated with compatible daemons.
pub const DESKTOP_BOT_CAPABILITIES: &[&str] =
    &[BOTS_ITEM_WAITING_CAPABILITY, BOTS_STRUCTURED_CAPABILITY];

fn needs_desktop_capabilities(req: &BotRpcRequest) -> bool {
    matches!(
        req,
        BotRpcRequest::ListItems { .. }
            | BotRpcRequest::ListItemsPage { .. }
            | BotRpcRequest::GetBotItem { .. }
    )
}

fn wrap_with_desktop_capabilities(req: &BotRpcRequest) -> BotRpcRequest {
    if needs_desktop_capabilities(req) {
        BotRpcRequest::WithCapabilities {
            capabilities: DESKTOP_BOT_CAPABILITIES
                .iter()
                .map(|cap| (*cap).to_owned())
                .collect(),
            request: Box::new(req.clone()),
        }
    } else {
        req.clone()
    }
}

fn is_capability_fallback_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::Unsupported
    )
}

fn is_capability_rejection_slot(slot: &Result<BotRpcResponse, String>) -> bool {
    let Err(msg) = slot else {
        return false;
    };
    msg == &krill_proto::control::Failure::BadRequest.to_string()
}

fn can_fallback_capability_rejected_replies(
    reqs: &[BotRpcRequest],
    replies: &[Result<BotRpcResponse, String>],
) -> bool {
    reqs.len() == replies.len()
        && reqs
            .iter()
            .all(|req| is_idempotent_read(req) || needs_desktop_capabilities(req))
        && reqs.iter().zip(replies.iter()).any(|(req, slot)| {
            needs_desktop_capabilities(req) && is_capability_rejection_slot(slot)
        })
        && reqs
            .iter()
            .zip(replies.iter())
            .all(|(req, slot)| is_idempotent_read(req) || is_capability_rejection_slot(slot))
}

/// Executes a batch of `BotRpcRequest`s against `target` using a pooled persistent control
/// connection and pipelining when possible.
///
/// Advertises [`DESKTOP_BOT_CAPABILITIES`] on item-read requests and Home-reuse capability on
/// `StartBotSession { cwd: None, .. }`, transparently falling back once to raw requests when an
/// older daemon rejects every wrapped non-idempotent request unexecuted with `Failure::BadRequest`
/// at `WithCapabilities` decode time (never retrying mixed batches containing unwrapped mutations).
///
/// If a reused pooled connection fails with a transient stream error and all requests are
/// read-only, transparently reconnects once on a fresh stream. Non-idempotent mutations always
/// dial a fresh connection so stale pooled sockets cannot drop or hide dead transports.
pub fn call_daemon_bot_batch(
    target: &HostTarget,
    reqs: &[BotRpcRequest],
) -> io::Result<Vec<Result<BotRpcResponse, String>>> {
    if reqs.is_empty() {
        return Ok(Vec::new());
    }
    let any_wrapped = reqs.iter().any(needs_desktop_capabilities);
    let all_idempotent_read = reqs.iter().all(is_idempotent_read);
    if any_wrapped {
        let wrapped: Vec<BotRpcRequest> = reqs.iter().map(wrap_with_desktop_capabilities).collect();
        match call_daemon_bot_batch_raw(target, &wrapped) {
            Ok(replies)
                if !target.is_current()
                    || !can_fallback_capability_rejected_replies(reqs, &replies) =>
            {
                return Ok(replies);
            }
            Err(err)
                if !all_idempotent_read
                    || !target.is_current()
                    || !is_capability_fallback_error(&err) =>
            {
                return Err(err);
            }
            Ok(_) | Err(_) => {}
        }
    }
    call_daemon_bot_batch_raw(target, reqs)
}

fn call_daemon_bot_batch_raw(
    target: &HostTarget,
    reqs: &[BotRpcRequest],
) -> io::Result<Vec<Result<BotRpcResponse, String>>> {
    if reqs.is_empty() {
        return Ok(Vec::new());
    }
    if !target.is_current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let read_timeout = reqs
        .iter()
        .map(read_timeout_for)
        .max()
        .unwrap_or(BOT_RPC_FAST_READ_TIMEOUT);
    let all_idempotent_read = reqs.iter().all(is_idempotent_read);

    let (mut stream, mut epoch, mut from_pool) =
        if all_idempotent_read && let Some(pooled) = checkout_pooled_conn(target) {
            (pooled.stream, pooled.epoch, true)
        } else {
            let connected = match connect_bot_stream(target) {
                Ok(pair) => Ok(pair),
                Err(err)
                    if all_idempotent_read && is_dead_stream_error(&err) && target.is_current() =>
                {
                    // `connect_with_epoch` already rotated the dying SSH relay socket on error;
                    // retry once on the fresh tunnel for idempotent reads.
                    connect_bot_stream(target)
                }
                Err(err) => Err(err),
            }?;
            (connected.0, connected.1, false)
        };

    let mut result = exchange_batch_on_stream(&mut stream, reqs, read_timeout);
    let mut outcome_recorded = false;
    if let Err(ref err) = result
        && all_idempotent_read
        && target.is_current()
    {
        let retry_pooled = from_pool && is_transient_stream_error(err);
        let retry_fresh = if !from_pool && is_dead_stream_error(err) {
            // Report the dead stream once to let the SSH connector rotate tunnels; only retry
            // on a fresh stream when the tunnel actually rotated (new epoch) or on an un-epoched
            // socket (`epoch == 0`), avoiding duplicate attempts on an unrotated failing epoch.
            target.record_outcome_for_epoch(epoch, false, Some(err));
            outcome_recorded = true;
            epoch == 0 || target.transport_epoch() != epoch
        } else {
            false
        };
        if retry_pooled || retry_fresh {
            drop(stream);
            let (fresh_stream, fresh_epoch) = connect_bot_stream(target)?;
            stream = fresh_stream;
            epoch = fresh_epoch;
            from_pool = false;
            outcome_recorded = false;
            result = exchange_batch_on_stream(&mut stream, reqs, read_timeout);
        }
    }

    if !target.is_current() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    match result {
        Ok(replies) => {
            target.record_outcome_for_epoch(epoch, true, None);
            return_pooled_conn(target, stream, epoch);
            Ok(replies)
        }
        Err(err) => {
            if !from_pool
                && !outcome_recorded
                && err.kind() != io::ErrorKind::Unsupported
                && err.kind() != io::ErrorKind::Interrupted
                && err.kind() != io::ErrorKind::TimedOut
            {
                target.record_outcome_for_epoch(epoch, false, Some(&err));
            }
            Err(err)
        }
    }
}

/// Builds a live daemon RPC caller talking to `krilld` via `Request::Bot` / `Reply::Bot`.
#[must_use]
pub fn daemon_bot_rpc(target: Option<HostTarget>) -> BotRpcCall {
    #[cfg(test)]
    if target.is_none() {
        return Arc::new(|_| Err(text::DAEMON_UNAVAILABLE.get().to_owned()));
    }
    Arc::new(move |req| call_daemon_bot(target.as_ref(), req).map_err(|e| e.to_string()))
}

/// Builds a live daemon RPC caller bound to `host`, refusing to fall back to the local daemon
/// when `host` is remote and no `target` is currently available.
#[must_use]
pub fn daemon_bot_rpc_for_host(host: &HostId, target: Option<HostTarget>) -> BotRpcCall {
    if host.is_remote() && target.is_none() {
        return Arc::new(|_| Err(text::DAEMON_UNAVAILABLE.get().to_owned()));
    }
    daemon_bot_rpc(target)
}

fn call_daemon_bot(target: Option<&HostTarget>, req: &BotRpcRequest) -> io::Result<BotRpcResponse> {
    let resolved = match target {
        Some(t) => t.clone(),
        None => HostTarget::local_dev()?,
    };
    let mut replies = call_daemon_bot_batch(&resolved, std::slice::from_ref(req))?;
    match replies.pop() {
        Some(Ok(resp)) => Ok(resp),
        Some(Err(msg)) => Err(io::Error::other(msg)),
        None => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// Executes `reqs` as a single pipelined daemon batch when `target` is `Some`, or sequentially
/// through `fallback` otherwise (mock RPCs pass `target = None`). Promotes
/// [`BotRpcResponse::Error`] and [`BotRpcResponse::SessionRefused`] per slot just like
/// [`call_checked_on`].
pub fn call_checked_batch_on(
    target: Option<&HostTarget>,
    fallback: &BotRpcCall,
    reqs: &[BotRpcRequest],
    host_name: Option<&str>,
) -> Result<Vec<Result<BotRpcResponse, String>>, String> {
    if reqs.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(target) = target {
        let raw = call_daemon_bot_batch(target, reqs).map_err(|e| e.to_string())?;
        return Ok(raw
            .into_iter()
            .map(|slot| match slot {
                Ok(BotRpcResponse::Error(msg)) | Err(msg) => Err(msg),
                Ok(BotRpcResponse::SessionRefused(refusal)) => {
                    Err(bot_refusal_text(&refusal, host_name))
                }
                Ok(other) => Ok(other),
            })
            .collect());
    }
    Ok(reqs
        .iter()
        .map(|req| call_checked_on(fallback, req, host_name))
        .collect())
}

/// Start of the error a daemon without bots answers with; [`unsupported_version`] reads it back.
// ponytail: the RPC error is a plain String, so the "no bots here" case rides in its text.
const UNSUPPORTED: &str = "krilld does not support FEAT_BOTS";

pub(super) fn unsupported_error(build: &str) -> String {
    format!("{UNSUPPORTED} (krilld {build})")
}

/// The daemon's version when `err` says that daemon has no bots (`""` if it didn't say).
#[must_use]
pub fn unsupported_version(err: &str) -> Option<&str> {
    let rest = err.strip_prefix(UNSUPPORTED)?;
    let build = rest
        .trim()
        .strip_prefix("(krilld ")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or("");
    Some(build.split_once('+').map_or(build, |(version, _)| version))
}

/// One banner line for several failed loads: each distinct message once, in first-seen order.
#[must_use]
pub fn join_errors(errors: &[String]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for err in errors {
        if !seen.contains(&err.as_str()) {
            seen.push(err);
        }
    }
    seen.join(" | ")
}

/// Localized name for the local computer when wording host-side bot refusals.
#[must_use]
pub fn local_host_label() -> &'static str {
    crate::i18n::catalog::bots::LOCAL_HOST_NAME.get()
}

/// Formats a structured [`krill_proto::bots::BotSessionRefusal`] from the reader's perspective,
/// naming `host_name` (e.g. `"this computer"` / `"이 컴퓨터"` locally, or the paired server's
/// display name remotely, or `None` for unnamed paired servers so a remote host is never called
/// "this computer"). Mirrors Orca `botRefusalText` (`b10792b6`, `e1779f39`).
#[must_use]
pub fn bot_refusal_text(
    refusal: &krill_proto::bots::BotSessionRefusal,
    host_name: Option<&str>,
) -> String {
    match crate::i18n::language() {
        crate::i18n::Language::Ko => crate::i18n::format_bot_refusal_ko(refusal, host_name),
        crate::i18n::Language::En => refusal.message_en(host_name),
    }
}

/// Invokes a bot RPC call and promotes [`BotRpcResponse::Error`] and
/// [`BotRpcResponse::SessionRefused`] into `Err(msg)`, wording refusals for `host_name`.
pub fn call_checked_on(
    call: &BotRpcCall,
    req: &BotRpcRequest,
    host_name: Option<&str>,
) -> Result<BotRpcResponse, String> {
    match call(req)? {
        BotRpcResponse::Error(msg) => Err(msg),
        BotRpcResponse::SessionRefused(refusal) => Err(bot_refusal_text(&refusal, host_name)),
        other => Ok(other),
    }
}

/// Sends `req` wrapped with `capabilities`, transparently falling back once to raw `req` when an
/// older N-1 daemon rejects `WithCapabilities` unexecuted with `Failure::BadRequest`.
pub fn call_checked_with_capabilities_on(
    call: &BotRpcCall,
    capabilities: &[&str],
    req: &BotRpcRequest,
    host_name: Option<&str>,
) -> Result<BotRpcResponse, String> {
    let wrapped = BotRpcRequest::WithCapabilities {
        capabilities: capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
        request: Box::new(req.clone()),
    };
    match call_checked_on(call, &wrapped, host_name) {
        Err(err) if err == krill_proto::control::Failure::BadRequest.to_string() => {
            call_checked_on(call, req, host_name)
        }
        other => other,
    }
}

/// Invokes a bot RPC call and promotes [`BotRpcResponse::Error`] and
/// [`BotRpcResponse::SessionRefused`] into `Err(msg)`.
pub fn call_checked(call: &BotRpcCall, req: &BotRpcRequest) -> Result<BotRpcResponse, String> {
    call_checked_on(call, req, Some(local_host_label()))
}

/// Outcome when cancelling a single queued follow-up prompt waiting behind an active turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelQueuedError {
    /// The prompt already started running or is no longer in `pending_turns`.
    NotQueued,
    /// The connected daemon predates `CancelQueuedBotPrompt`.
    Unsupported,
    /// Any other RPC or transport error.
    Failed(String),
}

/// Cancels at most one queued follow-up prompt matching `prompt.trim()` on `session_id`.
pub fn cancel_queued_prompt(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
    prompt: String,
) -> Result<(), CancelQueuedError> {
    let req = BotRpcRequest::CancelQueuedBotPrompt {
        bot_id,
        session_id,
        prompt,
    };
    match call_checked_on(call, &req, None) {
        Ok(BotRpcResponse::Ok) => Ok(()),
        Ok(_) => Err(CancelQueuedError::Failed(unexpected_response_error())),
        Err(err) if is_unsupported_structured_error(&err) => Err(CancelQueuedError::Unsupported),
        Err(err) if err.contains("already running") || err.contains("no longer queued") => {
            Err(CancelQueuedError::NotQueued)
        }
        Err(err) => Err(CancelQueuedError::Failed(err)),
    }
}

/// Outcome when promoting a single queued follow-up prompt into its own parallel work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromoteQueuedError {
    /// The prompt already started running or is no longer in `pending_turns`.
    AlreadyStarted,
    /// The connected daemon predates `PromoteQueuedBotPrompt`.
    Unsupported,
    /// Any other RPC or transport error.
    Failed(String),
}

/// Promotes at most one queued follow-up prompt matching `prompt.trim()` on `session_id` into its
/// own parallel work immediately.
pub fn promote_queued_prompt(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
    prompt: String,
) -> Result<Option<String>, PromoteQueuedError> {
    let req = BotRpcRequest::PromoteQueuedBotPrompt {
        bot_id,
        session_id,
        prompt,
    };
    match call_checked_on(call, &req, None) {
        Ok(BotRpcResponse::BotQueuedPromptPromoted(res)) if res.promoted => Ok(res.item_id),
        Ok(BotRpcResponse::BotQueuedPromptPromoted(res)) if res.already_started => {
            Err(PromoteQueuedError::AlreadyStarted)
        }
        Ok(BotRpcResponse::BotQueuedPromptPromoted(_)) => Err(PromoteQueuedError::AlreadyStarted),
        Ok(_) => Err(PromoteQueuedError::Failed(unexpected_response_error())),
        Err(err) if is_unsupported_structured_error(&err) => Err(PromoteQueuedError::Unsupported),
        Err(err) if err.contains("already started") || err.contains("no longer queued") => {
            Err(PromoteQueuedError::AlreadyStarted)
        }
        Err(err) => Err(PromoteQueuedError::Failed(err)),
    }
}

/// Moves what an item was given into the main chat, or into a work of its own. Returns what to
/// tell the owner: `Ok`, with the item, once it moved, `Err` with why it stayed.
pub fn reroute_item(
    call: &BotRpcCall,
    item_id: String,
    mode: BotItemRerouteMode,
) -> Result<(BotItem, String), String> {
    use crate::i18n::catalog::chat_work as work;
    let req = BotRpcRequest::RerouteBotItem {
        item_id,
        mode,
        target_item_id: None,
        request_id: None,
    };
    match call_checked_on(call, &req, None) {
        Ok(BotRpcResponse::BotItemRerouted(moved)) if moved.rerouted => {
            let told = match mode {
                BotItemRerouteMode::MergeInto => work::MOVE_MERGED,
                BotItemRerouteMode::SplitParallel => work::MOVE_WAS_SPLIT,
            };
            Ok((moved.item, told.get().to_owned()))
        }
        Ok(BotRpcResponse::BotItemRerouted(kept)) => Err(kept
            .reason
            .and_then(|reason| crate::i18n::translate_daemon_notice(&reason))
            .unwrap_or_else(|| work::MOVE_REFUSED.get().to_owned())),
        Ok(_) => Err(unexpected_response_error()),
        Err(err) if is_unsupported_structured_error(&err) => {
            Err(work::MOVE_DAEMON_OUTDATED.get().to_owned())
        }
        Err(err) => Err(err),
    }
}

/// Unwraps a [`BotRpcResponse`] where only side-effect success (`Ok` / non-Error reply) matters.
pub fn expect_ok(call: &BotRpcCall, req: &BotRpcRequest) -> Result<(), String> {
    call_checked(call, req).map(|_| ())
}

/// Extracts a strongly-typed variant from a checked RPC call or returns a clear error.
pub fn expect_variant<T>(
    call: &BotRpcCall,
    req: &BotRpcRequest,
    extract: impl FnOnce(BotRpcResponse) -> Option<T>,
    _expected: &'static str,
) -> Result<T, String> {
    let resp = call_checked(call, req)?;
    extract(resp).ok_or_else(unexpected_response_error)
}

/// Built-in models the New bot picker offers until krilld reports the agent's own list
/// ([`BotRpcRequest::ListAgentModels`]). Same list as the chat composer's; "Default" is `None` here.
#[must_use]
pub fn runtime_models(runtime_id: &str) -> Vec<BotAgentModel> {
    let canon = krill_proto::agent::canonical_id(runtime_id);
    if !matches!(canon, "claude" | "codex" | "agy") {
        return Vec::new();
    }
    crate::agent_models::builtin(canon)
        .0
        .iter()
        .filter(|m| m.id != "default")
        .map(|m| BotAgentModel {
            id: m.id.to_owned(),
            label: m.label.to_owned(),
        })
        .collect()
}

/// One bot row in the main window sidebar's Bots section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarBot {
    /// Which Krill host owns and runs this bot (`Local` or `Remote(id)`).
    pub host: HostId,
    pub id: BotId,
    pub name: String,
    pub emoji: Option<String>,
    pub avatar: super::avatar::Avatar,
    pub avatar_color: Option<String>,
    /// SOUL-free one-liner shown when nothing else is going on (Orca's fallback activity line).
    pub description: String,
    /// Folder name under the bots root (`<state>/bots/<slug>`).
    pub slug: String,
    pub paused: bool,
    /// The agent runtime its chats launch (`claude`, `codex`, …).
    pub agent_id: String,
    /// Whether its chats ask before edits and commands (shown in the chat composer).
    pub permission: krill_proto::agent::Permission,
    /// Whether this bot is allowed to delegate tasks to and read chats of other bots.
    pub can_orchestrate_bots: bool,
    /// The folder its chats run in when it isn't the bot's own home.
    pub workspace: Option<String>,
    /// `needs_you` items plus pending access requests owned by this bot.
    pub attention: usize,
    /// Open (non-done, non-canceled) items owned by this bot.
    pub items_open: usize,
    /// Its `needs_you` items (the hover card's "items it flagged for you").
    pub items_need_you: usize,
    /// Who asked for access and waits (the hover card's "Asked for access" lines).
    pub access_requesters: Vec<String>,
    /// Live chats, Home Chat (no external link) first, then newest.
    pub sessions: Vec<BotSessionSummary>,
    pub updated_at_ms: u64,
    /// Its schedules' names and prompts: a turn one started reads as Orca's "Scheduled · name".
    pub schedules: Vec<(String, String)>,
}

impl SidebarBot {
    /// The bot's active or at-rest Home Chat (`CHAT-1`): its openable session (`is_active_or_at_rest`)
    /// that no external thread or group chat owns (`s.link_id.is_none() && s.kind == BotSessionKind::Home`).
    #[must_use]
    pub fn home_session(&self) -> Option<&BotSessionSummary> {
        self.sessions
            .iter()
            .find(|s| is_active_or_at_rest(s) && is_home_chat_session(s))
    }

    #[must_use]
    pub fn working(&self) -> usize {
        self.sessions.iter().filter(|s| s.working).count()
    }

    /// Identity the sidebar and tabs use to label this bot's sessions.
    #[must_use]
    pub fn session_meta(&self) -> BotSessionMeta {
        BotSessionMeta {
            bot_id: self.id.clone(),
            bot_name: self.name.clone(),
            emoji: self.emoji.clone(),
            avatar_color: self.avatar_color.clone(),
        }
    }
}

/// What the sidebar shows for bots: the rows and the total attention badge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SidebarSnapshot {
    pub bots: Vec<SidebarBot>,
    pub attention: usize,
}

#[must_use]
pub fn sidebar_snapshot(
    bots: &[BotConfig],
    items: &[BotItem],
    access: &[BotAccessRequest],
    sessions: &[BotSessionSummary],
) -> SidebarSnapshot {
    sidebar_snapshot_on(&HostId::Local, bots, items, access, sessions)
}

#[must_use]
pub fn sidebar_snapshot_on(
    host: &HostId,
    bots: &[BotConfig],
    items: &[BotItem],
    access: &[BotAccessRequest],
    sessions: &[BotSessionSummary],
) -> SidebarSnapshot {
    let now = super::now_unix_ms();
    let needs: Vec<&BotId> = items
        .iter()
        .filter(|item| {
            item.status == BotItemStatus::NeedsYou && !super::home::is_snoozed(item, now)
        })
        .map(|item| &item.owner_bot_id)
        .chain(
            access
                .iter()
                .filter(|req| req.status == BotAccessRequestStatus::Pending)
                .map(|req| &req.bot_id),
        )
        .collect();
    SidebarSnapshot {
        bots: bots
            .iter()
            .map(|bot| {
                let mut chats: Vec<BotSessionSummary> = sessions
                    .iter()
                    .filter(|s| {
                        s.bot_id == bot.id
                            && krill_proto::bots::session_belongs_to_bot(
                                bot.created_at_ms,
                                s.created_at_ms,
                            )
                    })
                    .cloned()
                    .collect();
                chats.sort_by_key(|s| {
                    (
                        !is_home_chat_session(s),
                        !is_active_or_at_rest(s),
                        std::cmp::Reverse(s.created_at_ms),
                    )
                });
                SidebarBot {
                    host: host.clone(),
                    id: bot.id.clone(),
                    name: bot.name.clone(),
                    emoji: bot.emoji.clone().filter(|e| !e.trim().is_empty()),
                    avatar: super::avatar::Avatar::of(bot),
                    avatar_color: bot.avatar_color.clone(),
                    description: super::templates::localized_bot_description(&bot.description),
                    slug: bot.slug.as_str().to_owned(),
                    paused: bot.paused,
                    agent_id: bot.agent_id.clone(),
                    permission: bot.permission_mode,
                    can_orchestrate_bots: bot.can_orchestrate_bots,
                    workspace: bot
                        .workspace
                        .as_deref()
                        .map(str::trim)
                        .filter(|w| !w.is_empty())
                        .map(str::to_owned),
                    attention: needs.iter().filter(|id| **id == &bot.id).count(),
                    items_open: items
                        .iter()
                        .filter(|i| i.status.is_open() && i.owner_bot_id == bot.id)
                        .count(),
                    items_need_you: items
                        .iter()
                        .filter(|i| {
                            i.status == BotItemStatus::NeedsYou
                                && !super::home::is_snoozed(i, now)
                                && i.owner_bot_id == bot.id
                        })
                        .count(),
                    access_requesters: access
                        .iter()
                        .filter(|r| {
                            r.status == BotAccessRequestStatus::Pending && r.bot_id == bot.id
                        })
                        .map(|r| {
                            if r.sender_name.trim().is_empty() {
                                r.sender_id.clone()
                            } else {
                                r.sender_name.clone()
                            }
                        })
                        .collect(),
                    sessions: chats,
                    updated_at_ms: bot.updated_at_ms,
                    schedules: bot
                        .schedules
                        .iter()
                        .map(|s| (s.name.clone(), s.prompt.clone()))
                        .collect(),
                }
            })
            .collect(),
        attention: needs.len(),
    }
}

/// Everything the sidebar Bots section shows, read in one pass.
#[derive(Debug, Clone, Default)]
pub struct SidebarState {
    pub snapshot: SidebarSnapshot,
    pub groups: Vec<krill_proto::bots::BotGroupSummary>,
    pub folders: Vec<BotFolder>,
    pub sessions: BTreeMap<SessionId, BotSessionMeta>,
    /// Newly read `avatar.png` bytes: bot, the config time they belong to, PNG (empty when
    /// it couldn't be read).
    pub avatars: Vec<(BotId, u64, Vec<u8>)>,
}

/// Failure classification when refreshing one host's sidebar bots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarFetchError {
    /// Host's `krilld` does not advertise `FEAT_BOTS` (contains daemon version or `""`).
    Unsupported(String),
    /// Transient transport/timeout/RPC error — keep previously loaded bots and retry with backoff.
    Transient(String),
}

fn classify_sidebar_error(err: String) -> SidebarFetchError {
    if let Some(version) = unsupported_version(&err) {
        SidebarFetchError::Unsupported(version.to_owned())
    } else {
        SidebarFetchError::Transient(err)
    }
}

fn build_sidebar_state(
    host: &HostId,
    bots: &[BotConfig],
    items: &[BotItem],
    access: &[BotAccessRequest],
    summaries: &[BotSessionSummary],
    groups: Vec<krill_proto::bots::BotGroupSummary>,
    avatars: Vec<(BotId, u64, Vec<u8>)>,
) -> SidebarState {
    let metas: HashMap<&BotId, (u64, BotSessionMeta)> = bots
        .iter()
        .map(|b| (&b.id, (b.created_at_ms, BotSessionMeta::from_bot(b))))
        .collect();
    let sessions = summaries
        .iter()
        .filter_map(|s| {
            let (bot_created, meta) = metas.get(&s.bot_id)?;
            krill_proto::bots::session_belongs_to_bot(*bot_created, s.created_at_ms)
                .then(|| (s.session_id, meta.clone()))
        })
        .collect();
    SidebarState {
        snapshot: sidebar_snapshot_on(host, bots, items, access, summaries),
        groups,
        folders: Vec::new(),
        sessions,
        avatars,
    }
}

fn wrap_legacy_groups(
    raw: Vec<krill_proto::bots::BotGroupChat>,
) -> Vec<krill_proto::bots::BotGroupSummary> {
    raw.into_iter()
        .map(|group| krill_proto::bots::BotGroupSummary {
            group,
            reply_audience: krill_proto::bots::BotGroupReplyAudience::default(),
            threads: Vec::new(),
            latest_message: None,
            active_turns: Vec::new(),
        })
        .collect()
}

/// Pipelined, single-connection sidebar state fetch for a live [`HostTarget`].
///
/// Pipelines `ListBots`, `ListItems`, `ListAccessRequests`, `ListBotSessions`,
/// `ListGroupSummaries`, and `ListBotFolders` in one round-trip over a pooled control connection,
/// falling back to `ListGroups` only when an older daemon rejects `ListGroupSummaries` and
/// treating `ListBotFolders` errors from older daemons as an empty folder list. Never substitutes
/// empty collections on a transport error (preserving previously loaded chats and badges).
pub fn fetch_sidebar_state_for_target<S: std::hash::BuildHasher>(
    host: &HostId,
    target: &HostTarget,
    known_avatars: &HashMap<BotId, u64, S>,
) -> Result<SidebarState, SidebarFetchError> {
    let primary = [
        BotRpcRequest::ListBots,
        BotRpcRequest::ListItems {
            bot_id: None,
            include_closed: false,
        },
        BotRpcRequest::ListAccessRequests { bot_id: None },
        BotRpcRequest::ListBotSessions { bot_id: None },
        BotRpcRequest::ListGroupSummaries,
        BotRpcRequest::ListBotFolders,
    ];
    let mut replies = call_daemon_bot_batch(target, &primary)
        .map_err(|e| classify_sidebar_error(e.to_string()))?
        .into_iter();

    let bots = match replies.next() {
        Some(Ok(BotRpcResponse::Bots(bots))) => bots,
        Some(Ok(BotRpcResponse::Error(msg)) | Err(msg)) => {
            return Err(classify_sidebar_error(msg));
        }
        _ => {
            return Err(SidebarFetchError::Transient(unexpected_response_error()));
        }
    };
    let items = match replies.next() {
        Some(Ok(BotRpcResponse::Items(items))) => items,
        Some(Ok(BotRpcResponse::Ok)) => Vec::new(),
        Some(Ok(BotRpcResponse::Error(msg)) | Err(msg)) => {
            return Err(SidebarFetchError::Transient(msg));
        }
        _ => {
            return Err(SidebarFetchError::Transient(unexpected_response_error()));
        }
    };
    let access = match replies.next() {
        Some(Ok(BotRpcResponse::AccessRequests(reqs))) => reqs,
        Some(Ok(BotRpcResponse::Ok)) => Vec::new(),
        Some(Ok(BotRpcResponse::Error(msg)) | Err(msg)) => {
            return Err(SidebarFetchError::Transient(msg));
        }
        _ => {
            return Err(SidebarFetchError::Transient(unexpected_response_error()));
        }
    };
    let summaries = match replies.next() {
        Some(Ok(BotRpcResponse::BotSessions(list))) => list,
        Some(Ok(BotRpcResponse::Ok)) => Vec::new(),
        Some(Ok(BotRpcResponse::Error(msg)) | Err(msg)) => {
            return Err(SidebarFetchError::Transient(msg));
        }
        _ => {
            return Err(SidebarFetchError::Transient(unexpected_response_error()));
        }
    };
    let groups = match replies.next() {
        Some(Ok(BotRpcResponse::GroupSummaries(groups))) => groups,
        Some(Ok(BotRpcResponse::Ok)) => Vec::new(),
        // Older `FEAT_BOTS` daemon predates `ListGroupSummaries` (answers BadRequest): fall back
        // once to `ListGroups` on the same pooled connection.
        Some(Err(_) | Ok(BotRpcResponse::Error(_))) => {
            match call_daemon_bot_batch(target, &[BotRpcRequest::ListGroups])
                .map_err(|e| SidebarFetchError::Transient(e.to_string()))?
                .into_iter()
                .next()
            {
                Some(Ok(BotRpcResponse::Groups(raw))) => wrap_legacy_groups(raw),
                Some(Ok(BotRpcResponse::Ok)) => Vec::new(),
                Some(Ok(BotRpcResponse::Error(msg)) | Err(msg)) => {
                    return Err(SidebarFetchError::Transient(msg));
                }
                _ => {
                    return Err(SidebarFetchError::Transient(unexpected_response_error()));
                }
            }
        }
        _ => {
            return Err(SidebarFetchError::Transient(unexpected_response_error()));
        }
    };

    let folders = match replies.next() {
        Some(Ok(BotRpcResponse::BotFolders(folders))) => folders,
        // Older `FEAT_BOTS` daemons predate `ListBotFolders`: treat missing/rejected slot as empty.
        _ => Vec::new(),
    };

    let missing_avatars: Vec<(BotId, u64)> = bots
        .iter()
        .filter(|b| super::avatar::Avatar::of(b) == super::avatar::Avatar::Upload)
        .filter(|b| known_avatars.get(&b.id) != Some(&b.updated_at_ms))
        .map(|b| (b.id.clone(), b.updated_at_ms))
        .collect();
    let mut avatars = Vec::with_capacity(missing_avatars.len());
    for chunk in missing_avatars.chunks(AVATAR_PIPELINE_CHUNK) {
        let reqs: Vec<BotRpcRequest> = chunk
            .iter()
            .map(|(bot_id, _)| BotRpcRequest::GetBotAvatar {
                bot_id: bot_id.clone(),
            })
            .collect();
        // A transient transport error fetching avatars should not discard the bot list itself;
        // omit them so the next refresh retries cleanly.
        let Ok(chunk_replies) = call_daemon_bot_batch(target, &reqs) else {
            break;
        };
        for ((bot_id, updated_at_ms), reply) in chunk.iter().zip(chunk_replies) {
            match reply {
                Ok(BotRpcResponse::BotAvatar(data)) => {
                    avatars.push((bot_id.clone(), *updated_at_ms, data.png_bytes));
                }
                // Missing/unreadable avatar file on daemon: cache empty so we stop re-fetching
                // until `updated_at_ms` changes.
                Ok(BotRpcResponse::Error(_) | BotRpcResponse::Ok) => {
                    avatars.push((bot_id.clone(), *updated_at_ms, Vec::new()));
                }
                _ => {}
            }
        }
    }

    let mut state = build_sidebar_state(host, &bots, &items, &access, &summaries, groups, avatars);
    state.folders = folders;
    Ok(state)
}

/// Reads bots, open items, access requests and bot sessions for the sidebar via an injectable
/// [`BotRpcCall`] (used by tests and mock transports).
pub fn fetch_sidebar_state_detailed_with_rpc<S: std::hash::BuildHasher>(
    host: &HostId,
    call: &BotRpcCall,
    known_avatars: &HashMap<BotId, u64, S>,
) -> Result<SidebarState, SidebarFetchError> {
    let bots = match call(&BotRpcRequest::ListBots) {
        Ok(BotRpcResponse::Bots(bots)) => bots,
        Ok(BotRpcResponse::Error(msg)) | Err(msg) => return Err(classify_sidebar_error(msg)),
        _ => {
            return Err(SidebarFetchError::Transient(unexpected_response_error()));
        }
    };
    let items = match call(&BotRpcRequest::ListItems {
        bot_id: None,
        include_closed: false,
    }) {
        Ok(BotRpcResponse::Items(items)) => items,
        Ok(BotRpcResponse::Error(msg)) | Err(msg) => {
            return Err(SidebarFetchError::Transient(msg));
        }
        _ => Vec::new(),
    };
    let access = match call(&BotRpcRequest::ListAccessRequests { bot_id: None }) {
        Ok(BotRpcResponse::AccessRequests(reqs)) => reqs,
        Ok(BotRpcResponse::Error(msg)) | Err(msg) => {
            return Err(SidebarFetchError::Transient(msg));
        }
        _ => Vec::new(),
    };
    let summaries = match call(&BotRpcRequest::ListBotSessions { bot_id: None }) {
        Ok(BotRpcResponse::BotSessions(list)) => list,
        Ok(BotRpcResponse::Error(msg)) | Err(msg) => {
            return Err(SidebarFetchError::Transient(msg));
        }
        _ => Vec::new(),
    };
    let groups = match call(&BotRpcRequest::ListGroupSummaries) {
        Ok(BotRpcResponse::GroupSummaries(groups)) => groups,
        Ok(BotRpcResponse::Ok) => Vec::new(),
        _ => match call(&BotRpcRequest::ListGroups) {
            Ok(BotRpcResponse::Groups(raw)) => wrap_legacy_groups(raw),
            _ => Vec::new(),
        },
    };
    let folders = match call(&BotRpcRequest::ListBotFolders) {
        Ok(BotRpcResponse::BotFolders(folders)) => folders,
        _ => Vec::new(),
    };
    let avatars = bots
        .iter()
        .filter(|b| super::avatar::Avatar::of(b) == super::avatar::Avatar::Upload)
        .filter(|b| known_avatars.get(&b.id) != Some(&b.updated_at_ms))
        // An unreadable picture comes back empty, so the caller remembers it and stops asking.
        .map(|b| {
            let png = match call(&BotRpcRequest::GetBotAvatar {
                bot_id: b.id.clone(),
            }) {
                Ok(BotRpcResponse::BotAvatar(data)) => data.png_bytes,
                _ => Vec::new(),
            };
            (b.id.clone(), b.updated_at_ms, png)
        })
        .collect();
    let mut state = build_sidebar_state(host, &bots, &items, &access, &summaries, groups, avatars);
    state.folders = folders;
    Ok(state)
}

/// Creates a sidebar bot folder on the daemon.
pub fn create_bot_folder(
    call: &BotRpcCall,
    name: String,
    color: Option<String>,
    bot_ids: Vec<BotId>,
    group_ids: Vec<String>,
) -> Result<BotFolder, String> {
    expect_variant(
        call,
        &BotRpcRequest::CreateBotFolder {
            name,
            color,
            bot_ids,
            group_ids,
        },
        |resp| match resp {
            BotRpcResponse::BotFolder(folder) => Some(folder),
            _ => None,
        },
        "BotFolder",
    )
}

/// Updates an existing sidebar bot folder on the daemon.
pub fn update_bot_folder(
    call: &BotRpcCall,
    folder_id: String,
    name: Option<String>,
    color: FieldPatch<String>,
    collapsed: Option<bool>,
    bot_ids: Option<Vec<BotId>>,
    group_ids: Option<Vec<String>>,
) -> Result<BotFolder, String> {
    expect_variant(
        call,
        &BotRpcRequest::UpdateBotFolder {
            folder_id,
            name,
            color,
            collapsed,
            bot_ids,
            group_ids,
        },
        |resp| match resp {
            BotRpcResponse::BotFolder(folder) => Some(folder),
            _ => None,
        },
        "BotFolder",
    )
}

/// Deletes a sidebar bot folder container without deleting its bots or groups.
pub fn delete_bot_folder(call: &BotRpcCall, folder_id: String) -> Result<(), String> {
    expect_ok(call, &BotRpcRequest::DeleteBotFolder { folder_id })
}

/// Reorders sidebar bot folders according to `folder_ids`.
pub fn reorder_bot_folders(
    call: &BotRpcCall,
    folder_ids: Vec<String>,
) -> Result<Vec<BotFolder>, String> {
    expect_variant(
        call,
        &BotRpcRequest::ReorderBotFolders { folder_ids },
        |resp| match resp {
            BotRpcResponse::BotFolders(folders) => Some(folders),
            _ => None,
        },
        "BotFolders",
    )
}

/// Outcome of [`takeover_bot_terminal`], accepting `SessionStarted`, `BotChatState`, or `Ok`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeoverTerminalOutcome {
    Started {
        bot_id: BotId,
        session_id: SessionId,
        pid: u32,
    },
    State(Box<BotChatStateSnapshot>),
    Ok,
}

/// Switches a bot session's agent/provider in place (or stages the switch if a turn is running).
pub fn switch_bot_session_agent(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
    target_agent_id: String,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<krill_proto::agent::Permission>,
) -> Result<Option<BotChatStateSnapshot>, String> {
    let req = BotRpcRequest::SwitchBotSessionAgent {
        bot_id,
        session_id,
        target_agent_id,
        model,
        effort,
        permission_mode,
    };
    match call_checked(call, &req)? {
        BotRpcResponse::BotChatState(snap) => Ok(Some(*snap)),
        BotRpcResponse::Ok => Ok(None),
        _ => Err(unexpected_response_error()),
    }
}

/// Clears a bot session's context by inserting a `/clear` divider and parking it `AtRest`.
pub fn clear_bot_chat(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
) -> Result<Option<BotChatStateSnapshot>, String> {
    let req = BotRpcRequest::ClearBotChat { bot_id, session_id };
    match call_checked(call, &req)? {
        BotRpcResponse::BotChatState(snap) => Ok(Some(*snap)),
        BotRpcResponse::Ok => Ok(None),
        _ => Err(unexpected_response_error()),
    }
}

/// Transitions an `AtRest` or `Structured` bot session to a live `krill-holder` PTY under the
/// exact same `SessionId`.
pub fn takeover_bot_terminal(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
    force: bool,
) -> Result<TakeoverTerminalOutcome, String> {
    let req = BotRpcRequest::TakeoverBotTerminal {
        bot_id,
        session_id,
        force,
    };
    match call_checked(call, &req)? {
        BotRpcResponse::SessionStarted {
            bot_id,
            session_id,
            pid,
        } => Ok(TakeoverTerminalOutcome::Started {
            bot_id,
            session_id,
            pid,
        }),
        BotRpcResponse::BotChatState(snap) => Ok(TakeoverTerminalOutcome::State(snap)),
        BotRpcResponse::Ok => Ok(TakeoverTerminalOutcome::Ok),
        _ => Err(unexpected_response_error()),
    }
}

/// Fetches the live structured runtime, streaming preview, staged switch, and pending prompt state
/// for a bot chat session.
pub fn get_bot_chat_state(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
) -> Result<BotChatStateSnapshot, String> {
    expect_variant(
        call,
        &BotRpcRequest::GetBotChatState { bot_id, session_id },
        |resp| match resp {
            BotRpcResponse::BotChatState(snap) => Some(*snap),
            _ => None,
        },
        "BotChatState",
    )
}

/// Answers an active structured permission or question prompt on a bot chat session.
pub fn respond_bot_structured_prompt(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
    request_id: String,
    approved: bool,
    answer_text: Option<String>,
    selected_options: Vec<String>,
) -> Result<Option<BotChatStateSnapshot>, String> {
    let req = BotRpcRequest::RespondBotStructuredPrompt {
        bot_id,
        session_id,
        request_id,
        approved,
        answer_text,
        selected_options,
    };
    match call_checked(call, &req)? {
        BotRpcResponse::BotChatState(snap) => Ok(Some(*snap)),
        BotRpcResponse::Ok => Ok(None),
        _ => Err(unexpected_response_error()),
    }
}

/// Interrupts an in-flight structured turn on a bot chat session.
pub fn interrupt_bot_turn(
    call: &BotRpcCall,
    bot_id: BotId,
    session_id: SessionId,
) -> Result<Option<BotChatStateSnapshot>, String> {
    let req = BotRpcRequest::InterruptBotTurn { bot_id, session_id };
    match call_checked(call, &req)? {
        BotRpcResponse::BotChatState(snap) => Ok(Some(*snap)),
        BotRpcResponse::Ok => Ok(None),
        _ => Err(unexpected_response_error()),
    }
}

/// Reads bots, open items, access requests and bot sessions for the sidebar, listing bots once.
/// Uploaded pictures are read only for bots whose config time isn't in `known_avatars`.
/// `None` when the bot list is unavailable, so the caller keeps what it last showed instead of
/// flashing an empty section.
#[must_use]
pub fn fetch_sidebar_state<S: std::hash::BuildHasher>(
    call: &BotRpcCall,
    known_avatars: &HashMap<BotId, u64, S>,
) -> Option<SidebarState> {
    fetch_sidebar_state_detailed_with_rpc(&HostId::Local, call, known_avatars).ok()
}

/// Canonical scoped keychain secret reference (`<bot_id>:<key>`) aligned with daemon `SecretVault::scoped_ref`.
#[must_use]
pub fn connector_secret_ref(bot_id: &str, key: &str) -> String {
    format!("{bot_id}:{key}")
}

/// Canonical scoped keychain secret reference (`<bot_id>:mcp-<tool_id>`) for an MCP tool credential.
#[must_use]
pub fn mcp_secret_ref(bot_id: &str, tool_id: &str) -> String {
    format!("{bot_id}:mcp-{tool_id}")
}

/// Parses comma/newline-separated string IDs, dropping blanks and deduplicating while preserving order.
#[must_use]
pub fn parse_csv_strings(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', '\n']) {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Parses comma/newline-separated signed 64-bit integer IDs (for Telegram chat/user IDs).
#[must_use]
pub fn parse_csv_i64s(raw: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for part in raw.split([',', '\n']) {
        if let Ok(val) = part.trim().parse::<i64>()
            && !out.contains(&val)
        {
            out.push(val);
        }
    }
    out
}

/// Formats a slice of string IDs as a comma-separated string.
#[must_use]
pub fn format_csv_strings(items: &[String]) -> String {
    items.join(", ")
}

/// Formats a slice of `i64` IDs as a comma-separated string.
#[must_use]
pub fn format_csv_i64s(items: &[i64]) -> String {
    items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use krill_proto::bots::{BotAvatarData, BotGroupChat, BotRpcRequest, BotRpcResponse};
    use krill_proto::control::{Failure, Reply, Request};
    use krill_proto::ipc::{ClientHello, ServerHello};
    use krill_proto::os::net::UnixListener;

    use super::*;

    type MockBotHandler = Arc<dyn Fn(usize, &BotRpcRequest) -> Option<Reply> + Send + Sync>;

    static TEST_SOCK_SEQ: AtomicUsize = AtomicUsize::new(0);

    struct MockBotDaemon {
        socket: PathBuf,
        accepted: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl MockBotDaemon {
        #[expect(clippy::expect_used, reason = "test helper binds ephemeral socket")]
        fn start(features: u64, build: &str, handler: MockBotHandler) -> Self {
            let seq = TEST_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
            let socket = std::env::temp_dir()
                .join(format!("krill-bot-rpc-{}-{seq}.sock", std::process::id()));
            std::fs::remove_file(&socket).ok();
            let listener = UnixListener::bind(&socket).expect("bind unix socket");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let accepted = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let accepted_bg = Arc::clone(&accepted);
            let stop_bg = Arc::clone(&stop);
            let build = build.to_owned();
            let thread = std::thread::spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let conn_idx = accepted_bg.fetch_add(1, Ordering::AcqRel) + 1;
                            let handler = Arc::clone(&handler);
                            let build_conn = build.clone();
                            std::thread::spawn(move || {
                                stream.set_nonblocking(false).ok();
                                stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
                                let hello = ServerHello {
                                    proto_min: ipc::PROTO_MIN,
                                    proto_max: ipc::PROTO_MAX,
                                    features,
                                    build: build_conn,
                                    instance_id: 99,
                                };
                                let Ok(hello_frame) = hello.encode() else {
                                    return;
                                };
                                if stream.write_all(&hello_frame).is_err() {
                                    return;
                                }
                                let Ok(Some((kind, body))) = ipc::read_frame(&mut stream) else {
                                    return;
                                };
                                if ClientHello::decode(kind, &body).is_err() {
                                    return;
                                }
                                while let Ok(Some((k, payload))) = ipc::read_frame(&mut stream) {
                                    let Ok(Request::Bot(bot_req)) = Request::decode(k, &payload)
                                    else {
                                        break;
                                    };
                                    let Some(reply) = handler(conn_idx, &bot_req) else {
                                        // Simulate abrupt connection drop mid-stream.
                                        break;
                                    };
                                    let Ok(frame) = reply.encode() else {
                                        break;
                                    };
                                    if stream.write_all(&frame).is_err() {
                                        break;
                                    }
                                    stream.flush().ok();
                                }
                            });
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                socket,
                accepted,
                stop,
                thread: Some(thread),
            }
        }

        fn target(&self, id: &str) -> HostTarget {
            HostTarget::remote(id, self.socket.clone())
        }
    }

    impl Drop for MockBotDaemon {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            UnixStream::connect(&self.socket).ok();
            if let Some(t) = self.thread.take() {
                t.join().ok();
            }
            std::fs::remove_file(&self.socket).ok();
        }
    }

    #[test]
    fn pooled_connection_reused_and_sidebar_fetch_pipelines_over_single_stream() {
        let mut mascot_bot = BotConfig::new(
            BotId::new("bot-mascot").unwrap(),
            "Mascot Bot",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        mascot_bot.avatar = Some("A1".to_owned());

        let mut upload_bot = BotConfig::new(
            BotId::new("bot-upload").unwrap(),
            "Upload Bot",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        upload_bot.avatar = Some(crate::bots::avatar::UPLOAD_AVATAR.to_owned());
        upload_bot.updated_at_ms = 42;

        let avatar_calls = Arc::new(AtomicUsize::new(0));
        let avatar_calls_bg = Arc::clone(&avatar_calls);
        let bots = vec![mascot_bot.clone(), upload_bot.clone()];
        let session = BotSessionSummary {
            session_id: SessionId(701),
            bot_id: mascot_bot.id.clone(),
            link_id: None,
            pid: 500,
            live: true,
            working: false,
            label: "Home".to_owned(),
            created_at_ms: 1_700_000_000_100,
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let sessions = vec![session];

        let daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.3.24+test",
            Arc::new(move |_conn, req| {
                let resp = match req {
                    BotRpcRequest::ListBots => BotRpcResponse::Bots(bots.clone()),
                    BotRpcRequest::ListItems { .. } => BotRpcResponse::Items(Vec::new()),
                    BotRpcRequest::ListAccessRequests { .. } => {
                        BotRpcResponse::AccessRequests(Vec::new())
                    }
                    BotRpcRequest::ListBotSessions { .. } => {
                        BotRpcResponse::BotSessions(sessions.clone())
                    }
                    BotRpcRequest::ListGroupSummaries => BotRpcResponse::GroupSummaries(Vec::new()),
                    BotRpcRequest::GetBotAvatar { bot_id } => {
                        avatar_calls_bg.fetch_add(1, Ordering::AcqRel);
                        assert_eq!(
                            bot_id, &upload_bot.id,
                            "built-in mascot must never trigger GetBotAvatar"
                        );
                        BotRpcResponse::BotAvatar(BotAvatarData {
                            bot_id: bot_id.clone(),
                            mime: "image/png".to_owned(),
                            png_bytes: vec![0x89, b'P', b'N', b'G'],
                        })
                    }
                    _ => BotRpcResponse::Ok,
                };
                Some(Reply::Bot(resp))
            }),
        );

        let host_id = "pool-reuse-macmini";
        let host = HostId::Remote(host_id.to_owned());
        let target = daemon.target(host_id);
        invalidate_host_connections(&host);

        let first = fetch_sidebar_state_for_target(&host, &target, &HashMap::new())
            .expect("first pipelined sidebar fetch");
        assert_eq!(first.snapshot.bots.len(), 2);
        assert!(first.snapshot.bots.iter().all(|b| b.host == host));
        assert_eq!(first.sessions.len(), 1);
        assert_eq!(first.avatars.len(), 1);
        assert_eq!(avatar_calls.load(Ordering::Acquire), 1);
        assert_eq!(
            daemon.accepted.load(Ordering::Acquire),
            1,
            "all sidebar RPCs + avatar batch must share 1 connection"
        );

        let known: HashMap<BotId, u64> = first
            .avatars
            .iter()
            .map(|(id, at, _)| (id.clone(), *at))
            .collect();
        let second = fetch_sidebar_state_for_target(&host, &target, &known)
            .expect("second pooled sidebar fetch");
        assert_eq!(second.snapshot.bots.len(), 2);
        assert!(second.avatars.is_empty());
        assert_eq!(
            avatar_calls.load(Ordering::Acquire),
            1,
            "known avatar timestamp must skip re-fetch"
        );
        assert_eq!(
            daemon.accepted.load(Ordering::Acquire),
            1,
            "second refresh must reuse the pooled connection with zero new handshakes"
        );

        invalidate_host_connections(&host);
        let third = fetch_sidebar_state_for_target(&host, &target, &known)
            .expect("post-invalidation fetch");
        assert_eq!(third.snapshot.bots.len(), 2);
        assert_eq!(
            daemon.accepted.load(Ordering::Acquire),
            2,
            "invalidate_host_connections must drop pooled streams"
        );
        invalidate_host_connections(&host);
    }

    #[test]
    fn pooled_connection_retries_once_on_stale_eof_for_read_only_only() {
        let conn1_reqs = Arc::new(AtomicUsize::new(0));
        let conn1_reqs_bg = Arc::clone(&conn1_reqs);
        let daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.3.24+test",
            Arc::new(move |conn, req| match (conn, req) {
                (1, BotRpcRequest::ListBots) => {
                    let n = conn1_reqs_bg.fetch_add(1, Ordering::AcqRel);
                    if n == 0 {
                        Some(Reply::Bot(BotRpcResponse::Bots(Vec::new())))
                    } else {
                        // Drop conn #1 when reused from the pool.
                        None
                    }
                }
                (2, BotRpcRequest::ListBots) => Some(Reply::Bot(BotRpcResponse::Bots(Vec::new()))),
                (3, BotRpcRequest::DeleteBot { .. }) => {
                    // Drop fresh conn #3 mid-mutation: client MUST NOT retry a mutating RPC.
                    None
                }
                _ => Some(Reply::Bot(BotRpcResponse::Ok)),
            }),
        );

        let host_id = "pool-retry-macmini";
        let host = HostId::Remote(host_id.to_owned());
        let target = daemon.target(host_id);
        invalidate_host_connections(&host);

        // Prime pool with conn #1.
        let r1 = call_daemon_bot_batch(&target, &[BotRpcRequest::ListBots]).expect("prime");
        assert_eq!(r1.len(), 1);
        assert_eq!(daemon.accepted.load(Ordering::Acquire), 1);

        // Reuse dead conn #1 on a read-only call -> must retry transparently on conn #2.
        let r2 = call_daemon_bot_batch(&target, &[BotRpcRequest::ListBots])
            .expect("read-only must retry once on fresh connection");
        assert_eq!(r2.len(), 1);
        assert_eq!(daemon.accepted.load(Ordering::Acquire), 2);

        // Mutating call skips the pooled conn #2 and dials fresh conn #3; when conn #3 drops
        // mid-flight -> MUST error, NOT open conn #4.
        let mut_res = call_daemon_bot_batch(
            &target,
            &[BotRpcRequest::DeleteBot {
                bot_id: BotId::new("bot-x").unwrap(),
                delete_home: false,
            }],
        );
        assert!(mut_res.is_err(), "dropped mutation must return error");
        assert_eq!(
            daemon.accepted.load(Ordering::Acquire),
            3,
            "mutating RPC must dial fresh conn #3 and never auto-retry on conn #4"
        );
        invalidate_host_connections(&host);
    }

    #[test]
    fn remote_host_without_target_never_falls_back_to_local_daemon() {
        let rpc = daemon_bot_rpc_for_host(&HostId::Remote("offline-macmini".into()), None);
        let err = rpc(&BotRpcRequest::ListBots).expect_err("must fail without remote target");
        assert!(!err.is_empty());
    }

    #[test]
    fn sidebar_fetch_classifies_unsupported_transient_and_legacy_groups() {
        // 1. Missing FEAT_BOTS -> SidebarFetchError::Unsupported(version)
        let old_daemon = MockBotDaemon::start(
            FEAT_CONTROL,
            "0.3.6+old",
            Arc::new(|_, _| Some(Reply::Failed(Failure::BadRequest))),
        );
        let old_host = HostId::Remote("old-macmini".into());
        let err = fetch_sidebar_state_for_target(
            &old_host,
            &old_daemon.target("old-macmini"),
            &HashMap::new(),
        )
        .expect_err("missing FEAT_BOTS");
        assert_eq!(err, SidebarFetchError::Unsupported("0.3.6".to_owned()));

        // 2. Partial sub-RPC failure (ListBotSessions error) -> Transient (never wipes sessions)
        let bot = BotConfig::new(BotId::new("bot-1").unwrap(), "Shop", "claude", 1_000).unwrap();
        let bots_for_partial = vec![bot.clone()];
        let partial_daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.3.24+test",
            Arc::new(move |_, req| match req {
                BotRpcRequest::ListBots => {
                    Some(Reply::Bot(BotRpcResponse::Bots(bots_for_partial.clone())))
                }
                BotRpcRequest::ListItems { .. } => {
                    Some(Reply::Bot(BotRpcResponse::Items(Vec::new())))
                }
                BotRpcRequest::ListAccessRequests { .. } => {
                    Some(Reply::Bot(BotRpcResponse::AccessRequests(Vec::new())))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Some(Reply::Bot(BotRpcResponse::Error("db busy".into())))
                }
                BotRpcRequest::ListGroupSummaries => {
                    Some(Reply::Bot(BotRpcResponse::GroupSummaries(Vec::new())))
                }
                _ => Some(Reply::Bot(BotRpcResponse::Ok)),
            }),
        );
        let partial_host = HostId::Remote("partial-macmini".into());
        let err = fetch_sidebar_state_for_target(
            &partial_host,
            &partial_daemon.target("partial-macmini"),
            &HashMap::new(),
        )
        .expect_err("partial sub-RPC error must fail batch instead of returning empty sessions");
        assert!(matches!(err, SidebarFetchError::Transient(_)));
        invalidate_host_connections(&partial_host);

        // 3. Legacy daemon without ListGroupSummaries falls back to ListGroups on same pooled stream
        let legacy_called = Arc::new(AtomicUsize::new(0));
        let legacy_called_bg = Arc::clone(&legacy_called);
        let bots_for_legacy = vec![bot.clone()];
        let legacy_group = BotGroupChat {
            id: "grp-legacy".into(),
            name: "Ops".into(),
            bot_ids: vec![bot.id.clone()],
            description: String::new(),
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        let legacy_daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.3.20+legacy",
            Arc::new(move |_, req| match req {
                BotRpcRequest::ListBots => {
                    Some(Reply::Bot(BotRpcResponse::Bots(bots_for_legacy.clone())))
                }
                BotRpcRequest::ListItems { .. } => {
                    Some(Reply::Bot(BotRpcResponse::Items(Vec::new())))
                }
                BotRpcRequest::ListAccessRequests { .. } => {
                    Some(Reply::Bot(BotRpcResponse::AccessRequests(Vec::new())))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Some(Reply::Bot(BotRpcResponse::BotSessions(Vec::new())))
                }
                BotRpcRequest::ListGroupSummaries => Some(Reply::Failed(Failure::BadRequest)),
                BotRpcRequest::ListGroups => {
                    legacy_called_bg.fetch_add(1, Ordering::AcqRel);
                    Some(Reply::Bot(BotRpcResponse::Groups(vec![
                        legacy_group.clone(),
                    ])))
                }
                _ => Some(Reply::Bot(BotRpcResponse::Ok)),
            }),
        );
        let legacy_host = HostId::Remote("legacy-macmini".into());
        let state = fetch_sidebar_state_for_target(
            &legacy_host,
            &legacy_daemon.target("legacy-macmini"),
            &HashMap::new(),
        )
        .expect("legacy group fallback must succeed");
        assert_eq!(legacy_called.load(Ordering::Acquire), 1);
        assert_eq!(state.groups.len(), 1);
        assert_eq!(state.groups[0].group.id, "grp-legacy");
        assert_eq!(
            legacy_daemon.accepted.load(Ordering::Acquire),
            1,
            "legacy ListGroups fallback must reuse the same pooled connection"
        );
        invalidate_host_connections(&legacy_host);
    }

    #[test]
    fn would_block_socket_error_maps_to_timed_out() {
        let mapped = map_socket_io_error(io::Error::from(io::ErrorKind::WouldBlock));
        assert_eq!(mapped.kind(), io::ErrorKind::TimedOut);
        assert_eq!(mapped.to_string(), "bot RPC timed out");

        let eof = map_socket_io_error(io::Error::from(io::ErrorKind::UnexpectedEof));
        assert_eq!(eof.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn list_access_requests_is_idempotent_read_without_widening_observer_rbac() {
        let list_access = BotRpcRequest::ListAccessRequests { bot_id: None };
        assert!(
            !list_access.is_read_only(),
            "Observer RBAC allowlist must continue excluding ListAccessRequests"
        );
        assert!(is_idempotent_read(&list_access));
        assert_eq!(read_timeout_for(&list_access), BOT_RPC_FAST_READ_TIMEOUT);

        let wrapped_access = BotRpcRequest::WithCapabilities {
            capabilities: vec!["items.waiting".into()],
            request: Box::new(list_access),
        };
        assert!(is_idempotent_read(&wrapped_access));
        assert_eq!(read_timeout_for(&wrapped_access), BOT_RPC_FAST_READ_TIMEOUT);

        let wrapped_prompt = BotRpcRequest::WithCapabilities {
            capabilities: vec!["items.waiting".into()],
            request: Box::new(BotRpcRequest::SendBotChatPrompt {
                bot_id: BotId::new("bot-1").unwrap(),
                session_id: SessionId(1),
                prompt: "hi".into(),
            }),
        };
        assert!(!is_idempotent_read(&wrapped_prompt));
        assert_eq!(read_timeout_for(&wrapped_prompt), BOT_RPC_PROMPT_TIMEOUT);
    }

    #[test]
    fn session_waking_rpcs_use_prompt_timeout() {
        let bot_id = BotId::new("bot-1").unwrap();
        let answer = BotRpcRequest::AnswerBotItem {
            item_id: "i".into(),
            answer_text: Some("go".into()),
            option_index: None,
            decision_id: None,
            request_id: None,
        };
        assert_eq!(read_timeout_for(&answer), BOT_RPC_PROMPT_TIMEOUT);
        let start = BotRpcRequest::StartBotSession {
            bot_id: bot_id.clone(),
            cwd: None,
            prompt: None,
        };
        assert_eq!(read_timeout_for(&start), BOT_RPC_PROMPT_TIMEOUT);
        let unwrapped = wrap_with_desktop_capabilities(&start);
        assert_eq!(unwrapped, start);
        assert!(!is_idempotent_read(&unwrapped));
        assert_eq!(read_timeout_for(&unwrapped), BOT_RPC_PROMPT_TIMEOUT);
        let wrapped = BotRpcRequest::WithCapabilities {
            capabilities: vec!["items.waiting".into()],
            request: Box::new(answer),
        };
        assert_eq!(read_timeout_for(&wrapped), BOT_RPC_PROMPT_TIMEOUT);
        let mark = BotRpcRequest::MarkBotItemsOpened {
            bot_id,
            up_to_event_id: None,
        };
        assert_eq!(read_timeout_for(&mark), BOT_RPC_READ_TIMEOUT);
    }

    #[test]
    fn sidebar_fetch_retries_once_when_pooled_connection_closes_with_eof() {
        let bot = BotConfig::new(BotId::new("bot-stale").unwrap(), "Stale", "claude", 1_000)
            .expect("valid bot");
        let bots_for_reply = vec![bot.clone()];
        let list_bots_calls = Arc::new(AtomicUsize::new(0));
        let list_bots_calls_bg = Arc::clone(&list_bots_calls);
        let daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.4.11+test",
            Arc::new(move |_, req| match req {
                BotRpcRequest::ListBots => {
                    let call = list_bots_calls_bg.fetch_add(1, Ordering::AcqRel);
                    // Second poll hits the pooled stream; drop the server end to simulate a
                    // stale remote tunnel/socket EOF before returning a reply.
                    if call == 1 {
                        return None;
                    }
                    Some(Reply::Bot(BotRpcResponse::Bots(bots_for_reply.clone())))
                }
                BotRpcRequest::ListItems { .. } => {
                    Some(Reply::Bot(BotRpcResponse::Items(Vec::new())))
                }
                BotRpcRequest::ListAccessRequests { .. } => {
                    Some(Reply::Bot(BotRpcResponse::AccessRequests(Vec::new())))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Some(Reply::Bot(BotRpcResponse::BotSessions(Vec::new())))
                }
                BotRpcRequest::ListGroupSummaries => {
                    Some(Reply::Bot(BotRpcResponse::GroupSummaries(Vec::new())))
                }
                _ => Some(Reply::Bot(BotRpcResponse::Ok)),
            }),
        );
        let host = HostId::Remote("stale-pool-host".into());
        let target = daemon.target("stale-pool-host");

        let first = fetch_sidebar_state_for_target(&host, &target, &HashMap::new())
            .expect("initial sidebar fetch populates pool");
        assert_eq!(first.snapshot.bots.len(), 1);
        assert_eq!(daemon.accepted.load(Ordering::Acquire), 1);

        let second = fetch_sidebar_state_for_target(&host, &target, &HashMap::new())
            .expect("stale pooled EOF on sidebar batch must transparently reconnect and succeed");
        assert_eq!(second.snapshot.bots.len(), 1);
        assert_eq!(
            daemon.accepted.load(Ordering::Acquire),
            2,
            "transparent retry must open exactly one replacement connection"
        );
        invalidate_host_connections(&host);
    }

    #[test]
    fn sidebar_snapshot_keeps_dormant_post_reboot_sessions_and_sorts_live_first() {
        let bot = BotConfig::new(
            BotId::new("bot-reboot").unwrap(),
            "크릴",
            "agy",
            1_700_000_000_000,
        )
        .unwrap();
        let dormant_home = BotSessionSummary {
            session_id: SessionId(41_800),
            bot_id: bot.id.clone(),
            link_id: None,
            pid: 0,
            live: false,
            working: false,
            label: "크릴".to_owned(),
            created_at_ms: 1_700_000_001_000,
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let live_other = BotSessionSummary {
            session_id: SessionId(41_900),
            bot_id: bot.id.clone(),
            link_id: Some("slack-1".to_owned()),
            pid: 5002,
            live: true,
            working: false,
            label: "Slack".to_owned(),
            created_at_ms: 1_700_000_002_000,
            kind: krill_proto::bots::BotSessionKind::External,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };

        let snap = sidebar_snapshot(&[bot], &[], &[], &[live_other, dormant_home]);
        assert_eq!(snap.bots.len(), 1);
        let row = &snap.bots[0];
        assert_eq!(
            row.sessions.len(),
            2,
            "dormant post-reboot chat must stay visible in sidebar instead of disappearing"
        );
        assert_eq!(
            row.home_session(),
            None,
            "CHAT-1: dormant (`live: false`) Home Chat must not be returned by home_session() so opening routes through StartBotSession/DAEMON-10 instead of cold-resuming a login shell"
        );
        assert_eq!(row.sessions[0].session_id, SessionId(41_800));
        assert_eq!(row.sessions[1].session_id, SessionId(41_900));
    }

    /// CHAT-1: `SidebarBot::home_session()` must strictly require `live == true`,
    /// `link_id.is_none()`, and `kind == BotSessionKind::Home`, never falling back to exited,
    /// linked, Group, Chat, or Schedule sessions.
    #[test]
    fn chat1_home_session_requires_live_unlinked_home_kind() {
        use krill_proto::bots::BotSessionKind;

        let bot = BotConfig::new(
            BotId::new("chat1-home").unwrap(),
            "Chat1 Home",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let mk =
            |id: u64, live: bool, link_id: Option<&str>, kind: BotSessionKind| BotSessionSummary {
                session_id: SessionId(id),
                bot_id: bot.id.clone(),
                link_id: link_id.map(str::to_owned),
                pid: if live {
                    1000 + u32::try_from(id).unwrap()
                } else {
                    0
                },
                live,
                working: false,
                label: format!("s-{id}"),
                created_at_ms: 1_700_000_000_000 + id,
                kind,
                last_error: None,
                last_message: None,
                last_activity_at_ms: 0,
                engine_mode: krill_proto::bots::BotEngineMode::Pty,
                lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                active_agent_id: None,
                staged_agent_id: None,
            };

        let non_home_sessions = vec![
            mk(10, false, None, BotSessionKind::Home),
            mk(11, true, Some("slack-1"), BotSessionKind::Home),
            mk(12, true, Some("group:grp-1"), BotSessionKind::Group),
            mk(13, true, None, BotSessionKind::Group),
            mk(14, true, None, BotSessionKind::Chat),
            mk(15, true, None, BotSessionKind::Schedule),
            mk(16, true, None, BotSessionKind::External),
        ];
        let snap = sidebar_snapshot(std::slice::from_ref(&bot), &[], &[], &non_home_sessions);
        assert_eq!(
            snap.bots[0].home_session(),
            None,
            "exited, linked, or non-Home sessions must never be treated as Home Chat"
        );

        let mut with_live_home = non_home_sessions;
        with_live_home.push(mk(17, true, None, BotSessionKind::Home));
        let snap_live = sidebar_snapshot(&[bot], &[], &[], &with_live_home);
        assert_eq!(
            snap_live.bots[0].home_session().map(|s| s.session_id),
            Some(SessionId(17)),
            "only the live unlinked BotSessionKind::Home session may be returned"
        );
    }

    /// DAEMON-2 / CHAT-3: `SendBotChatPrompt` must allow longer than `krilld`'s 32s
    /// `PREAMBLE_SERIAL_WAIT` + submit confirmation margin so slow bot startups never time out
    /// prematurely and trigger draft restore / double delivery.
    #[test]
    fn daemon2_send_bot_chat_prompt_timeout_exceeds_preamble_wait() {
        let req = BotRpcRequest::SendBotChatPrompt {
            bot_id: BotId::new("slow-boot").unwrap(),
            session_id: SessionId(42),
            prompt: "hello".into(),
        };
        let timeout = read_timeout_for(&req);
        assert!(
            timeout >= Duration::from_secs(45),
            "SendBotChatPrompt read timeout must exceed daemon PREAMBLE_SERIAL_WAIT (32s) + confirm margin, got {timeout:?}"
        );
    }

    #[test]
    fn call_daemon_bot_batch_does_not_retry_transport_eof_and_fences_epoch_outcomes() {
        use std::sync::atomic::AtomicU64;

        let host = HostId::Remote("rem02-eof-host".into());
        invalidate_host_connections(&host);

        // Daemon accepts, completes handshake, and immediately closes with EOF on the first RPC.
        let daemon =
            MockBotDaemon::start(FEAT_CONTROL | FEAT_BOTS, "0.3.33", Arc::new(|_, _| None));
        let outcome_epochs = Arc::new(Mutex::new(Vec::<(u64, bool)>::new()));
        let epoch_counter = Arc::new(AtomicU64::new(7));
        let sock = daemon.socket.clone();
        let epochs_for_cb = Arc::clone(&outcome_epochs);
        let epoch_for_ensure = Arc::clone(&epoch_counter);
        let connector = crate::hosts::RemoteConnector::new(
            {
                let sock = sock.clone();
                move || Ok(sock.clone())
            },
            |_, _| {},
        )
        .with_ensure_socket_epoch(move || {
            Ok((sock.clone(), epoch_for_ensure.load(Ordering::Acquire)))
        })
        .with_epoch_outcome(move |ep, ok, _| {
            epochs_for_cb.lock().unwrap().push((ep, ok));
        })
        .with_transport_epoch({
            let epoch_counter = Arc::clone(&epoch_counter);
            move || epoch_counter.load(Ordering::Acquire)
        });
        let target =
            HostTarget::remote_with_connector("rem02-eof-host", daemon.socket.clone(), connector);

        let err = call_daemon_bot_batch(
            &target,
            &[BotRpcRequest::ListItems {
                bot_id: None,
                include_closed: false,
            }],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(
            daemon.accepted.load(Ordering::Acquire),
            1,
            "UnexpectedEof must NOT trigger a duplicate WithCapabilities fallback connection"
        );
        assert_eq!(
            *outcome_epochs.lock().unwrap(),
            vec![(7, false)],
            "post-handshake failure must report epoch-fenced outcome for epoch 7"
        );
        invalidate_host_connections(&host);
    }

    #[test]
    fn effort_options_for_runtime_matches_protocol_validation() {
        // BOT-11: every effort option offered in UI must pass `validate_launch_overrides`,
        // and unsupported runtimes (`opencode`, `cursor`, `gemini`) offer only default `""`.
        for rt in ["opencode", "cursor", "gemini"] {
            assert_eq!(
                effort_options_for_runtime(rt),
                &[""],
                "{rt} must not advertise unsupported effort levels"
            );
        }
        let agents = krill_proto::agent::Agents::load(None).expect("built-in agent profiles");
        for rt in ["claude", "openclaude", "codex", "agy", "grok", "pi", "omp"] {
            let opts = effort_options_for_runtime(rt);
            assert!(opts.len() > 1, "{rt} must advertise effort levels");
            let (_, profile) = agents.resolve(rt).expect("built-in agent profile");
            for &eff in opts {
                if eff.is_empty() {
                    continue;
                }
                let ov = krill_proto::agent::LaunchOverrides {
                    model: None,
                    effort: Some(eff.to_owned()),
                };
                assert!(
                    krill_proto::agent::validate_launch_overrides(rt, profile, &ov).is_ok(),
                    "UI offered effort {eff:?} for {rt} rejected by validate_launch_overrides"
                );
            }
        }
    }

    #[test]
    fn u02_u03_u20_timeouts_pool_ttl_and_strict_capability_fallback() {
        assert!(
            REMOTE_POOL_IDLE_TTL >= Duration::from_secs(45),
            "remote pool idle TTL must prevent rapid reconnect thrashing"
        );
        let bot_id = BotId::new("bot-1").unwrap();
        for req in [
            BotRpcRequest::RetryBotKickoff {
                bot_id: bot_id.clone(),
            },
            BotRpcRequest::SendBotRunAgain {
                bot_id: bot_id.clone(),
                session_id: krill_proto::SessionId(1),
            },
            BotRpcRequest::SendBotMail {
                from: "owner".into(),
                to_bot: bot_id.to_string(),
                subject: String::new(),
                body: "hi".into(),
                thread_id: None,
            },
            BotRpcRequest::ResetBotChat {
                bot_id: bot_id.clone(),
                session_id: None,
            },
        ] {
            assert!(wakes_session(&req), "must wake session: {req:?}");
            assert_eq!(read_timeout_for(&req), BOT_RPC_PROMPT_TIMEOUT);
        }
        let group_req = BotRpcRequest::SendGroupMessage {
            group_id: "g1".into(),
            thread_id: None,
            sender: "owner".into(),
            text: "hi".into(),
            reply_mode: None,
        };
        assert!(
            read_timeout_for(&group_req) >= Duration::from_secs(90),
            "group send must allow multi-bot wake budget"
        );

        // U-20: non-BadRequest Failure (e.g. PermissionDenied / NoHolder) must NOT trigger
        // WithCapabilities fallback re-execution, and batches containing mutations must NEVER
        // re-execute on capability fallback.
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&calls);
        let daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.4.29+test",
            Arc::new(move |_conn, _req| {
                calls_bg.fetch_add(1, Ordering::AcqRel);
                Some(Reply::Failed(Failure::NoHolder))
            }),
        );
        let host = HostId::Remote("u20-noholder".into());
        let target = daemon.target("u20-noholder");
        invalidate_host_connections(&host);
        let replies = call_daemon_bot_batch(
            &target,
            &[BotRpcRequest::ListItems {
                bot_id: None,
                include_closed: false,
            }],
        )
        .expect("batch returns per-slot Err");
        assert!(replies[0].is_err());
        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "non-BadRequest failure must not trigger WithCapabilities fallback retry"
        );

        // Mixed batch with a mutation + ListItems must NEVER re-run the mutation even on BadRequest.
        let mixed_calls = Arc::new(AtomicUsize::new(0));
        let mixed_calls_bg = Arc::clone(&mixed_calls);
        let mixed_daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.4.29+test",
            Arc::new(move |_conn, req| {
                mixed_calls_bg.fetch_add(1, Ordering::AcqRel);
                match req {
                    BotRpcRequest::WithCapabilities { .. } => {
                        Some(Reply::Failed(Failure::BadRequest))
                    }
                    _ => Some(Reply::Bot(BotRpcResponse::Ok)),
                }
            }),
        );
        let mixed_host = HostId::Remote("u20-mixed".into());
        let mixed_target = mixed_daemon.target("u20-mixed");
        invalidate_host_connections(&mixed_host);
        let _ = call_daemon_bot_batch(
            &mixed_target,
            &[
                BotRpcRequest::DeleteBot {
                    bot_id,
                    delete_home: false,
                },
                BotRpcRequest::ListItems {
                    bot_id: None,
                    include_closed: false,
                },
            ],
        )
        .expect("mixed batch returns replies without re-executing");
        assert_eq!(
            mixed_calls.load(Ordering::Acquire),
            2,
            "batch containing mutation must never be re-executed on capability fallback"
        );

        // Older remote daemon rejecting `WithCapabilities(StartBotSession { cwd: None })` at decode
        // time with `BadRequest` must safely fall back once to raw `StartBotSession`, whereas a
        // mixed batch containing an unwrapped mutation (`[DeleteBot, StartBotSession]`) must NOT.
        let legacy_start_calls = Arc::new(AtomicUsize::new(0));
        let legacy_start_bg = Arc::clone(&legacy_start_calls);
        let legacy_bot_id = BotId::new("bot-legacy-start").unwrap();
        let legacy_daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.4.20+legacy",
            Arc::new(move |_conn, req| {
                legacy_start_bg.fetch_add(1, Ordering::AcqRel);
                match req {
                    BotRpcRequest::WithCapabilities { .. } => {
                        Some(Reply::Failed(Failure::BadRequest))
                    }
                    BotRpcRequest::StartBotSession { bot_id, cwd, .. } => {
                        assert_eq!(cwd.as_deref(), None);
                        Some(Reply::Bot(BotRpcResponse::SessionStarted {
                            bot_id: bot_id.clone(),
                            session_id: SessionId(909),
                            pid: 3333,
                        }))
                    }
                    _ => Some(Reply::Bot(BotRpcResponse::Ok)),
                }
            }),
        );
        let legacy_host = HostId::Remote("u20-legacy-start".into());
        let legacy_target = legacy_daemon.target("u20-legacy-start");
        invalidate_host_connections(&legacy_host);
        let start_replies = call_daemon_bot_batch(
            &legacy_target,
            &[BotRpcRequest::StartBotSession {
                bot_id: legacy_bot_id.clone(),
                cwd: None,
                prompt: None,
            }],
        )
        .expect("legacy StartBotSession batch succeeds via raw fallback");
        assert!(
            matches!(
                start_replies.as_slice(),
                [Ok(BotRpcResponse::SessionStarted {
                    session_id: SessionId(909),
                    ..
                })]
            ),
            "expected raw fallback SessionStarted(909), got {start_replies:?}"
        );
        assert_eq!(
            legacy_start_calls.load(Ordering::Acquire),
            1,
            "Orca parity: bare StartBotSession is NOT auto-wrapped with BOTS_REUSE_HOME_CAPABILITY"
        );

        legacy_start_calls.store(0, Ordering::Release);
        let _ = call_daemon_bot_batch(
            &legacy_target,
            &[
                BotRpcRequest::DeleteBot {
                    bot_id: legacy_bot_id.clone(),
                    delete_home: false,
                },
                BotRpcRequest::StartBotSession {
                    bot_id: legacy_bot_id,
                    cwd: None,
                    prompt: None,
                },
            ],
        )
        .expect("mixed unwrapped mutation + wrapped StartBotSession must not retry");
        assert_eq!(
            legacy_start_calls.load(Ordering::Acquire),
            2,
            "mixed batch with unwrapped DeleteBot must execute 1 pass of 2 requests without retry"
        );

        invalidate_host_connections(&legacy_host);
        invalidate_host_connections(&host);
        invalidate_host_connections(&mixed_host);
    }

    #[test]
    fn fetch_sidebar_state_loads_folders_and_falls_back_on_legacy_daemon() {
        let bot = BotConfig::new(
            BotId::new("folder-bot").unwrap(),
            "Folder Bot",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let sample_folder = BotFolder {
            id: "fld-1".into(),
            name: "Work".into(),
            color: None,
            collapsed: false,
            bot_ids: vec![bot.id.clone()],
            group_ids: Vec::new(),
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };

        // 1. Modern daemon returning BotFolders.
        let bots_ok = vec![bot.clone()];
        let folders_ok = vec![sample_folder.clone()];
        let modern_daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.5.14",
            Arc::new(move |_, req| match req {
                BotRpcRequest::ListBots => Some(Reply::Bot(BotRpcResponse::Bots(bots_ok.clone()))),
                BotRpcRequest::ListItems { .. } => {
                    Some(Reply::Bot(BotRpcResponse::Items(Vec::new())))
                }
                BotRpcRequest::ListAccessRequests { .. } => {
                    Some(Reply::Bot(BotRpcResponse::AccessRequests(Vec::new())))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Some(Reply::Bot(BotRpcResponse::BotSessions(Vec::new())))
                }
                BotRpcRequest::ListGroupSummaries => {
                    Some(Reply::Bot(BotRpcResponse::GroupSummaries(Vec::new())))
                }
                BotRpcRequest::ListBotFolders => {
                    Some(Reply::Bot(BotRpcResponse::BotFolders(folders_ok.clone())))
                }
                _ => Some(Reply::Bot(BotRpcResponse::Ok)),
            }),
        );
        let modern_host = HostId::Remote("folders-modern".into());
        let state = fetch_sidebar_state_for_target(
            &modern_host,
            &modern_daemon.target("folders-modern"),
            &HashMap::new(),
        )
        .expect("modern fetch with folders must succeed");
        assert_eq!(state.folders, vec![sample_folder.clone()]);
        invalidate_host_connections(&modern_host);

        // 2. Older daemon returning BadRequest for ListBotFolders degrades cleanly to empty.
        let bots_legacy = vec![bot];
        let legacy_daemon = MockBotDaemon::start(
            FEAT_CONTROL | FEAT_BOTS,
            "0.5.12+legacy",
            Arc::new(move |_, req| match req {
                BotRpcRequest::ListBots => {
                    Some(Reply::Bot(BotRpcResponse::Bots(bots_legacy.clone())))
                }
                BotRpcRequest::ListItems { .. } => {
                    Some(Reply::Bot(BotRpcResponse::Items(Vec::new())))
                }
                BotRpcRequest::ListAccessRequests { .. } => {
                    Some(Reply::Bot(BotRpcResponse::AccessRequests(Vec::new())))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Some(Reply::Bot(BotRpcResponse::BotSessions(Vec::new())))
                }
                BotRpcRequest::ListGroupSummaries => {
                    Some(Reply::Bot(BotRpcResponse::GroupSummaries(Vec::new())))
                }
                BotRpcRequest::ListBotFolders => Some(Reply::Failed(Failure::BadRequest)),
                _ => Some(Reply::Bot(BotRpcResponse::Ok)),
            }),
        );
        let legacy_host = HostId::Remote("folders-legacy".into());
        let legacy_state = fetch_sidebar_state_for_target(
            &legacy_host,
            &legacy_daemon.target("folders-legacy"),
            &HashMap::new(),
        )
        .expect("legacy fetch without ListBotFolders must succeed");
        assert!(legacy_state.folders.is_empty());
        invalidate_host_connections(&legacy_host);

        // 3. Injectable RPC fallback + CRUD wrappers.
        let sample_for_rpc = sample_folder.clone();
        let rpc: BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
            BotRpcRequest::ListAccessRequests { .. } => {
                Ok(BotRpcResponse::AccessRequests(Vec::new()))
            }
            BotRpcRequest::ListBotSessions { .. } => Ok(BotRpcResponse::BotSessions(Vec::new())),
            BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
            BotRpcRequest::ListBotFolders => Err("unsupported".into()),
            BotRpcRequest::CreateBotFolder { name, .. } => {
                let mut f = sample_for_rpc.clone();
                f.name.clone_from(name);
                Ok(BotRpcResponse::BotFolder(f))
            }
            BotRpcRequest::UpdateBotFolder { collapsed, .. } => {
                let mut f = sample_for_rpc.clone();
                if let Some(c) = collapsed {
                    f.collapsed = *c;
                }
                Ok(BotRpcResponse::BotFolder(f))
            }
            BotRpcRequest::ReorderBotFolders { .. } => {
                Ok(BotRpcResponse::BotFolders(vec![sample_for_rpc.clone()]))
            }
            _ => Ok(BotRpcResponse::Ok),
        });
        let rpc_state =
            fetch_sidebar_state_detailed_with_rpc(&HostId::Local, &rpc, &HashMap::new())
                .expect("injectable RPC fallback must succeed");
        assert!(rpc_state.folders.is_empty());
        let created = create_bot_folder(&rpc, "Projects".into(), None, Vec::new(), Vec::new())
            .expect("create_bot_folder");
        assert_eq!(created.name, "Projects");
        let updated = update_bot_folder(
            &rpc,
            "fld-1".into(),
            None,
            FieldPatch::Unchanged,
            Some(true),
            None,
            None,
        )
        .expect("update_bot_folder");
        assert!(updated.collapsed);
        delete_bot_folder(&rpc, "fld-1".into()).expect("delete_bot_folder");
        let reordered =
            reorder_bot_folders(&rpc, vec!["fld-1".into()]).expect("reorder_bot_folders");
        assert_eq!(reordered.len(), 1);
    }

    #[test]
    fn v0520_structured_rpc_helpers_capabilities_and_at_rest_home_session() {
        use krill_proto::agent::Permission;
        use krill_proto::bots::{
            BotChatStateSnapshot, BotEngineMode, BotSessionKind, BotSessionLifecycle,
            StagedBotSwitch,
        };

        assert!(
            DESKTOP_BOT_CAPABILITIES.contains(&BOTS_ITEM_WAITING_CAPABILITY),
            "desktop capabilities must advertise waiting capability"
        );
        assert!(
            DESKTOP_BOT_CAPABILITIES.contains(&BOTS_STRUCTURED_CAPABILITY),
            "desktop capabilities must advertise structured capability"
        );
        let bot_id = BotId::new("structured-bot").unwrap();
        let sid = SessionId(901);
        assert!(wakes_session(&BotRpcRequest::SwitchBotSessionAgent {
            bot_id: bot_id.clone(),
            session_id: sid,
            target_agent_id: "codex".to_owned(),
            model: None,
            effort: None,
            permission_mode: None,
        }));
        assert!(wakes_session(&BotRpcRequest::TakeoverBotTerminal {
            bot_id: bot_id.clone(),
            session_id: sid,
            force: false,
        }));

        let snap = BotChatStateSnapshot {
            bot_id: bot_id.clone(),
            session_id: sid,
            engine_mode: BotEngineMode::Structured,
            lifecycle: BotSessionLifecycle::AtRest,
            active_agent_id: "codex".to_owned(),
            model: Some("gpt-5.4".to_owned()),
            effort: Some("high".to_owned()),
            permission_mode: Permission::Yolo,
            working: false,
            staged_switch: Some(StagedBotSwitch {
                agent_id: "claude".to_owned(),
                model: Some("opus".to_owned()),
                effort: None,
                permission_mode: None,
                model_label: Some("Opus".to_owned()),
            }),
            pending_prompt: None,
            streaming_text: String::new(),
            streaming_reasoning: String::new(),
            streaming_reasoning_translated: None,
            runtime_fence: 3,
        };

        let snap_rpc = snap.clone();
        let rpc: BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::SwitchBotSessionAgent { .. }
            | BotRpcRequest::ClearBotChat { .. }
            | BotRpcRequest::GetBotChatState { .. } => {
                Ok(BotRpcResponse::BotChatState(Box::new(snap_rpc.clone())))
            }
            BotRpcRequest::TakeoverBotTerminal {
                bot_id,
                session_id,
                force,
            } => {
                if *force {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id: bot_id.clone(),
                        session_id: *session_id,
                        pid: 4242,
                    })
                } else {
                    Err(
                        "Cannot switch to terminal while a turn is active (busy); pass force=true to interrupt first."
                            .to_owned(),
                    )
                }
            }
            BotRpcRequest::RespondBotStructuredPrompt { .. }
            | BotRpcRequest::InterruptBotTurn { .. } => Ok(BotRpcResponse::Ok),
            other => Err(format!("unexpected: {other:?}")),
        });

        let switched = switch_bot_session_agent(
            &rpc,
            bot_id.clone(),
            sid,
            "codex".to_owned(),
            Some("gpt-5.4".to_owned()),
            Some("high".to_owned()),
            None,
        )
        .expect("switch_bot_session_agent");
        assert_eq!(
            switched.as_ref().map(|s| s.active_agent_id.as_str()),
            Some("codex")
        );

        let cleared = clear_bot_chat(&rpc, bot_id.clone(), sid).expect("clear_bot_chat");
        assert_eq!(cleared.as_ref().map(|s| s.runtime_fence), Some(3));

        let fetched = get_bot_chat_state(&rpc, bot_id.clone(), sid).expect("get_bot_chat_state");
        assert_eq!(fetched.lifecycle, BotSessionLifecycle::AtRest);

        let busy_err = takeover_bot_terminal(&rpc, bot_id.clone(), sid, false)
            .expect_err("force=false on busy turn must return busy error");
        assert!(
            is_takeover_busy_error(&busy_err),
            "expected busy error classification: {busy_err}"
        );
        let forced = takeover_bot_terminal(&rpc, bot_id.clone(), sid, true)
            .expect("force=true takeover must succeed");
        assert!(matches!(
            forced,
            TakeoverTerminalOutcome::Started {
                session_id,
                pid: 4242,
                ..
            } if session_id == sid
        ));

        respond_bot_structured_prompt(
            &rpc,
            bot_id.clone(),
            sid,
            "req-1".to_owned(),
            true,
            None,
            vec!["Approve".to_owned()],
        )
        .expect("respond_bot_structured_prompt");
        interrupt_bot_turn(&rpc, bot_id.clone(), sid).expect("interrupt_bot_turn");

        // SidebarBot::home_session() reuses AtRest (pid=0) sessions while still treating
        // legacy exited PTY sessions (live=false, lifecycle=Live) as exited (CHAT-1).
        let cfg = BotConfig::new(bot_id.clone(), "Struct", "claude", 1_700_000_000_000).unwrap();
        let make_sess =
            |id: u64, pid: u32, live: bool, mode: BotEngineMode, lc: BotSessionLifecycle| {
                BotSessionSummary {
                    session_id: SessionId(id),
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid,
                    live,
                    working: false,
                    label: "Home".to_owned(),
                    created_at_ms: 1_700_000_000_100,
                    kind: BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: mode,
                    lifecycle: lc,
                    active_agent_id: Some("claude".to_owned()),
                    staged_agent_id: None,
                }
            };

        let at_rest = make_sess(
            10,
            0,
            false,
            BotEngineMode::Structured,
            BotSessionLifecycle::AtRest,
        );
        let row_at_rest = sidebar_snapshot(std::slice::from_ref(&cfg), &[], &[], &[at_rest])
            .bots
            .remove(0);
        assert_eq!(
            row_at_rest.home_session().map(|s| s.session_id),
            Some(SessionId(10))
        );

        let legacy_dead = make_sess(11, 0, false, BotEngineMode::Pty, BotSessionLifecycle::Live);
        let row_dead = sidebar_snapshot(std::slice::from_ref(&cfg), &[], &[], &[legacy_dead])
            .bots
            .remove(0);
        assert_eq!(row_dead.home_session(), None);

        let closed = make_sess(
            12,
            0,
            false,
            BotEngineMode::Structured,
            BotSessionLifecycle::Closed,
        );
        let row_closed = sidebar_snapshot(std::slice::from_ref(&cfg), &[], &[], &[closed])
            .bots
            .remove(0);
        assert_eq!(row_closed.home_session(), None);
    }

    #[test]
    fn call_checked_with_capabilities_falls_back_once_on_bad_request() {
        let seen = Arc::new(Mutex::new(Vec::<BotRpcRequest>::new()));
        let seen_bg = Arc::clone(&seen);
        let bot_id = BotId::new("bot-cap-fallback").unwrap();
        let rpc: BotRpcCall = Arc::new(move |req| {
            seen_bg.lock().unwrap().push(req.clone());
            match req {
                BotRpcRequest::WithCapabilities { .. } => {
                    Err(krill_proto::control::Failure::BadRequest.to_string())
                }
                BotRpcRequest::StartBotSession { bot_id, .. } => {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id: bot_id.clone(),
                        session_id: SessionId(321),
                        pid: 42,
                    })
                }
                _ => Ok(BotRpcResponse::Ok),
            }
        });
        let req = BotRpcRequest::StartBotSession {
            bot_id: bot_id.clone(),
            cwd: None,
            prompt: None,
        };
        let resp = call_checked_with_capabilities_on(
            &rpc,
            &[BOTS_STRUCTURED_CAPABILITY],
            &req,
            Some("Local"),
        )
        .expect("N-1 BadRequest must fall back once to raw StartBotSession");
        assert!(matches!(
            resp,
            BotRpcResponse::SessionStarted {
                session_id: SessionId(321),
                ..
            }
        ));
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(matches!(calls[0], BotRpcRequest::WithCapabilities { .. }));
        assert!(matches!(calls[1], BotRpcRequest::StartBotSession { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn fresh_idempotent_read_retries_once_on_unexpected_eof_while_mutation_does_not() {
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir =
            std::env::temp_dir().join(format!("krill-bot-rpc-fresh-eof-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        // Case 1: Idempotent read (`ListBots`) hits UnexpectedEof on connection #1, retries 1x and succeeds on #2.
        let sock_read = dir.join("read.sock");
        let listener_read = UnixListener::bind(&sock_read).unwrap();
        let accepts_read = Arc::new(AtomicUsize::new(0));
        let accepts_read_bg = Arc::clone(&accepts_read);
        let read_server = std::thread::spawn(move || {
            for attempt in 0..2 {
                let (mut stream, _) = listener_read.accept().unwrap();
                accepts_read_bg.fetch_add(1, Ordering::SeqCst);
                let hello = krill_proto::ipc::ServerHello {
                    proto_min: krill_proto::ipc::PROTO_MIN,
                    proto_max: krill_proto::ipc::PROTO_MAX,
                    features: FEAT_CONTROL | FEAT_BOTS,
                    build: "test".into(),
                    instance_id: 1,
                };
                stream.write_all(&hello.encode().unwrap()).unwrap();
                ipc::read_frame(&mut stream).ok();
                if attempt == 0 {
                    // Simulate dying SSH relay socket closing immediately after handshake.
                    drop(stream);
                    continue;
                }
                let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
                assert!(matches!(
                    Request::decode(kind, &body).unwrap(),
                    Request::Bot(BotRpcRequest::ListBots)
                ));
                let reply = Reply::Bot(BotRpcResponse::Bots(Vec::new()));
                stream.write_all(&reply.encode().unwrap()).unwrap();
            }
        });
        let target_read = HostTarget::remote("ssh-eof-read", sock_read);
        invalidate_host_connections(target_read.host());
        let replies = call_daemon_bot_batch(&target_read, &[BotRpcRequest::ListBots])
            .expect("fresh idempotent read must retry once on UnexpectedEof and succeed");
        assert_eq!(replies.len(), 1);
        assert!(matches!(replies[0], Ok(BotRpcResponse::Bots(ref b)) if b.is_empty()));
        assert_eq!(accepts_read.load(Ordering::SeqCst), 2);
        read_server.join().unwrap();

        // Case 2: Non-idempotent mutation (`DeleteBot`) must NOT retry after UnexpectedEof.
        let sock_mut = dir.join("mut.sock");
        let listener_mut = UnixListener::bind(&sock_mut).unwrap();
        let accepts_mut = Arc::new(AtomicUsize::new(0));
        let accepts_mut_bg = Arc::clone(&accepts_mut);
        let mut_server = std::thread::spawn(move || {
            let (mut stream, _) = listener_mut.accept().unwrap();
            accepts_mut_bg.fetch_add(1, Ordering::SeqCst);
            let hello = krill_proto::ipc::ServerHello {
                proto_min: krill_proto::ipc::PROTO_MIN,
                proto_max: krill_proto::ipc::PROTO_MAX,
                features: FEAT_CONTROL | FEAT_BOTS,
                build: "test".into(),
                instance_id: 1,
            };
            stream.write_all(&hello.encode().unwrap()).unwrap();
            ipc::read_frame(&mut stream).ok();
            ipc::read_frame(&mut stream).ok();
            drop(stream);
        });
        let target_mut = HostTarget::remote("ssh-eof-mut", sock_mut);
        invalidate_host_connections(target_mut.host());
        let bot_id = BotId::new("bot-no-retry").unwrap();
        let err = call_daemon_bot_batch(
            &target_mut,
            &[BotRpcRequest::DeleteBot {
                bot_id,
                delete_home: false,
            }],
        )
        .unwrap_err();
        assert!(
            is_dead_stream_error(&err),
            "expected dead-stream error for DeleteBot, got {err:?}"
        );
        assert_eq!(accepts_mut.load(Ordering::SeqCst), 1);
        mut_server.join().unwrap();

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn not_connected_counts_as_transient_and_dead_stream_error() {
        // On macOS, a Unix domain socket closed by the peer right after handshake can surface
        // as ENOTCONN (ErrorKind::NotConnected) instead of UnexpectedEof/ConnectionReset.
        let not_connected = io::Error::from(io::ErrorKind::NotConnected);
        assert!(is_transient_stream_error(&not_connected));
        assert!(is_dead_stream_error(&not_connected));

        for kind in [
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
        ] {
            let err = io::Error::from(kind);
            assert!(is_transient_stream_error(&err), "{kind:?}");
            assert!(is_dead_stream_error(&err), "{kind:?}");
        }

        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock] {
            let err = io::Error::from(kind);
            assert!(is_transient_stream_error(&err), "{kind:?}");
            assert!(!is_dead_stream_error(&err), "{kind:?}");
        }

        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::InvalidData] {
            let err = io::Error::from(kind);
            assert!(!is_transient_stream_error(&err), "{kind:?}");
            assert!(!is_dead_stream_error(&err), "{kind:?}");
        }
    }

    #[test]
    fn connect_bot_stream_preserves_backoff_active_would_block_distinct_from_timeout() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir =
            std::env::temp_dir().join(format!("krill-bot-rpc-backoff-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let bad_ssh = dir.join("fail-ssh");
        std::fs::write(&bad_ssh, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&bad_ssh, std::fs::Permissions::from_mode(0o700)).unwrap();

        let manager =
            crate::hosts::HostManager::with_ssh_program(dir.clone(), bad_ssh.into_os_string());
        manager.sync_specs(&[crate::hosts::RemoteHostSpec {
            id: "backoff-host".into(),
            label: "Backoff".into(),
            address: "owen@backoff.local".into(),
            port: None,
            identity_file: None,
            remote_socket: Some("/tmp/remote.sock".into()),
        }]);
        let target = manager
            .target_for(&HostId::Remote("backoff-host".into()), None)
            .unwrap();
        // First connect fails and arms backoff.
        assert!(connect_bot_stream(&target).is_err());
        // Second connect hits active backoff -> must remain ErrorKind::WouldBlock, NOT TimedOut.
        let err = connect_bot_stream(&target).unwrap_err();
        assert_eq!(
            err.kind(),
            io::ErrorKind::WouldBlock,
            "BackoffActiveError must stay ErrorKind::WouldBlock, got {err:?}"
        );
        assert!(
            !err.to_string().contains("timed out"),
            "BackoffActiveError must not be mislabeled as a timeout: {err}"
        );

        drop(manager);
        std::fs::remove_dir_all(&dir).ok();
    }
}
