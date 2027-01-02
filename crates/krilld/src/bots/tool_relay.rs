// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Strictly-lazy loopback credential-injecting MCP tool relay (`BotToolRelay`).
//!
//! Security & memory invariants:
//! - Binds `127.0.0.1:0` and spawns a 128 KiB accept thread ONLY when at least one bot with
//!   enabled MCP tools or Composio starts a session or registers a tool route. Stops automatically
//!   when unused or shut down.
//! - Agents receive only `KRILL_BOT_TOOLS_URL` (`http://127.0.0.1:<port>`) and an ephemeral
//!   per-launch `KRILL_BOT_TOOLS_TOKEN` Bearer token. Raw API keys / OAuth tokens live only in
//!   [`SecretVault`] and are injected locally on outbound upstream requests to
//!   `/bot-tools/<cred_id>/mcp`.
//! - Bearer tokens are checked with constant-time byte comparison (`constant_time_eq`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use krill_proto::bots::{
    BotConfig, BotId, BotItemDecision, BotMcpAuthKind, BotToolRelayStatus, BotToolServerStatus,
    bot_item_ask_advice,
};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::bots::http_client::{self, HttpMethod, HttpRequest, SsrfPolicy};
use crate::bots::mcp_oauth;
use crate::bots::secrets::SecretVault;
use crate::session::lock;
use krill_proto::SessionId;

const STACK_SIZE: usize = 128 * 1024;
const ACCEPT_POLL_SLEEP: Duration = Duration::from_millis(25);
const LOCAL_IO_TIMEOUT: Duration = Duration::from_secs(15);
const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LOCAL_HEADER_BYTES: usize = 64 * 1024;
const MAX_LOCAL_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_SSE_INSPECT_BYTES: usize = 512 * 1024;
const MAX_RELAY_WORKERS: usize = 32;
pub const BUILTIN_KRILL_CRED_ID: &str = "krill";
pub const BUILTIN_MCP_TOOL_COUNT: u32 = 13;

/// Origin category of a registered [`ToolRoute`] so custom MCP tools can never collide with
/// or inherit the lifecycle of built-in Composio Tool Router routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RouteKind {
    #[default]
    McpTool,
    Composio,
}

/// A single registered upstream MCP endpoint served through `/bot-tools/<cred_id>/mcp`.
#[derive(Clone)]
pub struct ToolRoute {
    pub cred_id: String,
    pub bot_id: BotId,
    pub tool_id: String,
    pub kind: RouteKind,
    pub name: String,
    pub upstream_url: String,
    pub auth_kind: BotMcpAuthKind,
    pub header_names: Vec<String>,
    pub secret_ref: Option<String>,
    pub fallback_secret_key: String,
}

impl fmt::Debug for ToolRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRoute")
            .field("cred_id", &self.cred_id)
            .field("bot_id", &self.bot_id)
            .field("tool_id", &self.tool_id)
            .field("kind", &self.kind)
            .field("auth_kind", &self.auth_kind)
            .finish_non_exhaustive()
    }
}

/// Caller identity bound to a built-in `/bot-tools/krill/mcp` JSON-RPC call.
#[derive(Debug, Clone)]
pub struct BuiltinMcpCallContext {
    pub bot_id: BotId,
    pub session_id: Option<SessionId>,
    pub link: Option<String>,
}

/// Callback handler invoked by `/bot-tools/krill/mcp` for built-in bot tool calls.
pub trait BuiltinMcpHandler: Send + Sync {
    fn call_tool(
        &self,
        ctx: &BuiltinMcpCallContext,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<String, String>;

    /// Returns `true` when `(bot_id, session_id)` is an owner-private session of an orchestrator
    /// bot (`can_orchestrate_bots = true`) so `tools/list` exposes bot-delegation and cross-bot
    /// read tools only to authorized sessions.
    fn can_orchestrate_bots(&self, _bot_id: &BotId, _session_id: Option<SessionId>) -> bool {
        false
    }
}

/// Resolved stdio MCP server ready to be handed cleanly to agent launch configuration.
#[derive(Clone)]
pub struct ResolvedStdioMcpTool {
    pub id: String,
    pub name: String,
    pub command: Vec<String>,
    pub env: Vec<(String, Zeroizing<String>)>,
}

impl fmt::Debug for ResolvedStdioMcpTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("ResolvedStdioMcpTool")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("command_len", &self.command.len())
            .field("env_keys", &env_keys)
            .finish()
    }
}

/// Ephemeral per-session credentials handed to a launched bot process.
#[derive(Clone)]
pub struct BotToolLaunchGrant {
    pub base_url: String,
    pub token: Zeroizing<String>,
    pub cred_ids: Vec<String>,
    pub stdio_tools: Vec<ResolvedStdioMcpTool>,
}

impl fmt::Debug for BotToolLaunchGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotToolLaunchGrant")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .field("cred_ids", &self.cred_ids)
            .field("stdio_tools", &self.stdio_tools.len())
            .finish()
    }
}

#[derive(Clone)]
struct TokenGrant {
    bot_id: BotId,
    token: Zeroizing<String>,
    allowed_creds: BTreeSet<String>,
    session_id: Option<SessionId>,
    link_id: Option<String>,
}

struct RelayState {
    routes: BTreeMap<String, ToolRoute>,
    grants: Vec<TokenGrant>,
    last_errors: BTreeMap<String, String>,
    tool_counts: BTreeMap<String, u32>,
    last_relay_error: Option<String>,
    builtin_handler: Option<Arc<dyn BuiltinMcpHandler>>,
    upstream_ssrf_policy: SsrfPolicy,
}

impl Default for RelayState {
    fn default() -> Self {
        Self {
            routes: BTreeMap::new(),
            grants: Vec::new(),
            last_errors: BTreeMap::new(),
            tool_counts: BTreeMap::new(),
            last_relay_error: None,
            builtin_handler: None,
            upstream_ssrf_policy: SsrfPolicy::StrictExternal,
        }
    }
}

struct RunningServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Strictly-lazy loopback MCP credential-injecting relay.
pub struct BotToolRelay {
    secrets: Arc<SecretVault>,
    state: Arc<Mutex<RelayState>>,
    server: Mutex<Option<RunningServer>>,
}

impl fmt::Debug for BotToolRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let running = self.server.lock().is_ok_and(|g| g.is_some());
        let route_count = self.state.lock().map_or(0, |s| s.routes.len());
        f.debug_struct("BotToolRelay")
            .field("running", &running)
            .field("routes", &route_count)
            .finish_non_exhaustive()
    }
}

impl Drop for BotToolRelay {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl BotToolRelay {
    /// Creates a lazy relay with zero sockets and zero threads.
    #[must_use]
    pub fn new(secrets: Arc<SecretVault>) -> Self {
        Self {
            secrets,
            state: Arc::new(Mutex::new(RelayState::default())),
            server: Mutex::new(None),
        }
    }

    /// Attaches the built-in `/bot-tools/krill/mcp` handler (called once on daemon startup).
    pub fn set_builtin_handler(&self, handler: Arc<dyn BuiltinMcpHandler>) {
        lock(&self.state).builtin_handler = Some(handler);
    }

    /// Configures outbound SSRF validation policy for proxied remote MCP endpoints (tests only).
    pub fn set_upstream_ssrf_policy(&self, policy: SsrfPolicy) {
        lock(&self.state).upstream_ssrf_policy = policy;
    }

    /// Registers a single upstream MCP route (used by MCP tools and Composio).
    pub fn register_route(&self, route: ToolRoute) {
        let mut st = lock(&self.state);
        st.last_errors.remove(&route.cred_id);
        st.routes.insert(route.cred_id.clone(), route);
    }

    /// Removes a single registered route by `cred_id`, strips it from live grants, and stops the
    /// relay if unused.
    pub fn unregister_route(&self, cred_id: &str) {
        {
            let mut st = lock(&self.state);
            st.routes.remove(cred_id);
            st.last_errors.remove(cred_id);
            st.tool_counts.remove(cred_id);
            for grant in &mut st.grants {
                grant.allowed_creds.remove(cred_id);
            }
        }
        self.stop_if_unused();
    }

    /// Reconciles `RouteKind::McpTool` routes for `bot` in place, prunes metrics for removed
    /// credentials, strips removed `cred_id`s from live launch grants for `bot`, and stops the
    /// loopback listener if unused.
    pub fn sync_bot_routes(&self, bot: &BotConfig) {
        {
            let mut st = lock(&self.state);
            sync_bot_routes_locked(&mut st, bot);
        }
        self.stop_if_unused();
    }

    #[cfg(test)]
    pub(crate) fn grant_allows_cred_for_test(&self, token: &str, cred_id: &str) -> bool {
        lock(&self.state).grants.iter().any(|g| {
            constant_time_eq(g.token.as_bytes(), token.as_bytes())
                && g.allowed_creds.contains(cred_id)
        })
    }

    /// Updates `(session_id, link_id)` metadata attached to an active launch grant token.
    pub fn bind_grant_session(&self, token: &str, session_id: SessionId, link_id: Option<&str>) {
        let mut st = lock(&self.state);
        for grant in &mut st.grants {
            if constant_time_eq(grant.token.as_bytes(), token.as_bytes()) {
                grant.session_id = Some(session_id);
                if let Some(id) = link_id {
                    grant.link_id = Some(id.to_owned());
                }
            }
        }
    }

    /// Updates `link_id` on grants matching `(bot_id, session_id)`.
    pub fn update_session_link(&self, bot_id: &BotId, session_id: SessionId, link_id: &str) {
        let mut st = lock(&self.state);
        for grant in &mut st.grants {
            if &grant.bot_id == bot_id && grant.session_id == Some(session_id) {
                grant.link_id = Some(link_id.to_owned());
            }
        }
    }

    /// Resolves enabled stdio [`BotMcpToolConfig`] servers and their secret env vars cleanly.
    #[must_use]
    pub fn resolve_stdio_tools(&self, bot: &BotConfig) -> Vec<ResolvedStdioMcpTool> {
        let mut out = Vec::new();
        for tool in &bot.mcp_tools {
            if !tool.enabled || tool.command.is_empty() {
                continue;
            }
            let mut env = Vec::new();
            if let Ok(Some(secret_val)) = self.secrets.resolve_secret(
                &bot.id,
                tool.secret_ref.as_deref(),
                &format!("mcp:{}", tool.id),
            ) {
                if tool.header_names.is_empty() {
                    let fallback_var = format!(
                        "KRILL_MCP_{}_TOKEN",
                        tool.id
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() {
                                    c.to_ascii_uppercase()
                                } else {
                                    '_'
                                }
                            })
                            .collect::<String>()
                    );
                    env.push((fallback_var, secret_val));
                } else {
                    for env_name in &tool.header_names {
                        let trimmed = env_name.trim();
                        if !trimmed.is_empty() {
                            env.push((trimmed.to_owned(), secret_val.clone()));
                        }
                    }
                }
            }
            out.push(ResolvedStdioMcpTool {
                id: tool.id.clone(),
                name: tool.name.clone(),
                command: tool.command.clone(),
                env,
            });
        }
        out
    }

    /// Synchronizes all enabled HTTP and stdio MCP tool routes for `bot` and mints an ephemeral
    /// launch token if any HTTP/Composio routes, stdio tools, or built-in handler are active.
    pub fn prepare_launch_for_bot(
        &self,
        bot: &BotConfig,
    ) -> io::Result<Option<BotToolLaunchGrant>> {
        let stdio_tools = self.resolve_stdio_tools(bot);
        let mut cred_ids = Vec::new();
        let has_builtin = {
            let mut st = lock(&self.state);
            sync_bot_routes_locked(&mut st, bot);
            for (cid, r) in &st.routes {
                if r.bot_id == bot.id {
                    cred_ids.push(cid.clone());
                }
            }
            st.builtin_handler.is_some()
        };

        if cred_ids.is_empty() && stdio_tools.is_empty() && !has_builtin {
            self.stop_if_unused();
            return Ok(None);
        }

        let token = mint_ephemeral_token()?;
        let addr = {
            let mut srv = lock(&self.server);
            let addr = Self::ensure_started_locked(&mut srv, &self.state, &self.secrets)?;
            let mut st = lock(&self.state);
            let mut allowed_creds: BTreeSet<String> = cred_ids.iter().cloned().collect();
            allowed_creds.insert(BUILTIN_KRILL_CRED_ID.to_owned());
            st.grants.push(TokenGrant {
                bot_id: bot.id.clone(),
                token: token.clone(),
                allowed_creds,
                session_id: None,
                link_id: None,
            });
            addr
        };

        Ok(Some(BotToolLaunchGrant {
            base_url: format!("http://{addr}"),
            token,
            cred_ids,
            stdio_tools,
        }))
    }

    /// Mints an ephemeral Bearer token for a specific set of already-registered `cred_ids`
    /// and ensures the loopback listener is running.
    pub fn mint_grant_for_creds(
        &self,
        bot_id: &BotId,
        cred_ids: Vec<String>,
    ) -> io::Result<BotToolLaunchGrant> {
        let token = mint_ephemeral_token()?;
        let addr = {
            let mut srv = lock(&self.server);
            let addr = Self::ensure_started_locked(&mut srv, &self.state, &self.secrets)?;
            let mut st = lock(&self.state);
            let mut allowed_creds: BTreeSet<String> = cred_ids.iter().cloned().collect();
            allowed_creds.insert(BUILTIN_KRILL_CRED_ID.to_owned());
            st.grants.push(TokenGrant {
                bot_id: bot_id.clone(),
                token: token.clone(),
                allowed_creds,
                session_id: None,
                link_id: None,
            });
            addr
        };
        Ok(BotToolLaunchGrant {
            base_url: format!("http://{addr}"),
            token,
            cred_ids,
            stdio_tools: Vec::new(),
        })
    }

    /// Revokes a single launch token (called when a bot session ends) and stops the relay if unused.
    pub fn revoke_token(&self, token: &str) {
        {
            let mut st = lock(&self.state);
            st.grants
                .retain(|g| !constant_time_eq(g.token.as_bytes(), token.as_bytes()));
        }
        self.stop_if_unused();
    }

    /// Removes all routes and launch tokens for `bot_id` and stops the relay if unused.
    pub fn unregister_bot(&self, bot_id: &BotId) {
        {
            let mut guard = lock(&self.state);
            let st = &mut *guard;
            st.routes.retain(|_, r| &r.bot_id != bot_id);
            st.grants.retain(|g| &g.bot_id != bot_id);
            let routes = &st.routes;
            st.last_errors.retain(|cid, _| routes.contains_key(cid));
            st.tool_counts.retain(|cid, _| routes.contains_key(cid));
        }
        self.stop_if_unused();
    }

    /// Returns a live [`BotToolRelayStatus`] snapshot without starting the server.
    #[must_use]
    pub fn status(&self) -> BotToolRelayStatus {
        let addr = lock(&self.server).as_ref().map(|s| s.addr);
        let st = lock(&self.state);
        let mut connected_tools: Vec<BotToolServerStatus> = Vec::new();
        if let Some(a) = addr
            && (st.builtin_handler.is_some() || !st.grants.is_empty())
        {
            connected_tools.push(BotToolServerStatus {
                id: BUILTIN_KRILL_CRED_ID.to_owned(),
                name: "Krill Built-in Bot Tools".to_owned(),
                endpoint_url: format!("http://{a}/bot-tools/{BUILTIN_KRILL_CRED_ID}/mcp"),
                connected: true,
                tool_count: BUILTIN_MCP_TOOL_COUNT,
                last_error: None,
                bot_id: None,
                tool_id: None,
            });
        }
        for r in st.routes.values() {
            let err = st.last_errors.get(&r.cred_id).cloned();
            let tool_count = st.tool_counts.get(&r.cred_id).copied().unwrap_or(0);
            connected_tools.push(BotToolServerStatus {
                id: r.cred_id.clone(),
                name: r.name.clone(),
                endpoint_url: addr.map_or_else(
                    || r.upstream_url.clone(),
                    |a| format!("http://{a}/bot-tools/{}/mcp", r.cred_id),
                ),
                connected: addr.is_some() && err.is_none(),
                tool_count,
                last_error: err,
                bot_id: Some(r.bot_id.clone()),
                tool_id: Some(r.tool_id.clone()),
            });
        }
        BotToolRelayStatus {
            running: addr.is_some(),
            listen_addr: addr.map(|a| a.to_string()),
            endpoint_url: addr.map(|a| format!("http://{a}/bot-tools")),
            connected_tools,
            last_error: st.last_relay_error.clone(),
        }
    }

    /// Ensures the loopback listener is bound and serving.
    pub fn ensure_started(&self) -> io::Result<SocketAddr> {
        let mut guard = lock(&self.server);
        Self::ensure_started_locked(&mut guard, &self.state, &self.secrets)
    }

    fn ensure_started_locked(
        guard: &mut Option<RunningServer>,
        state: &Arc<Mutex<RelayState>>,
        secrets: &Arc<SecretVault>,
    ) -> io::Result<SocketAddr> {
        if let Some(ref running) = *guard {
            return Ok(running.addr);
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let state_bg = Arc::clone(state);
        let secrets_bg = Arc::clone(secrets);

        let handle = thread::Builder::new()
            .name("bot-tool-relay".to_owned())
            .stack_size(STACK_SIZE)
            .spawn(move || {
                run_relay_loop(&listener, addr, &stop_bg, &state_bg, &secrets_bg);
            })?;

        *guard = Some(RunningServer {
            addr,
            stop,
            thread: Some(handle),
        });
        Ok(addr)
    }

    /// Stops the listener when no active routes or launch grants remain.
    pub fn stop_if_unused(&self) {
        let running = {
            let mut srv = lock(&self.server);
            let empty = {
                let st = lock(&self.state);
                st.routes.is_empty() && st.grants.is_empty()
            };
            if empty { srv.take() } else { None }
        };
        if let Some(mut srv) = running {
            srv.stop.store(true, Ordering::Release);
            if let Some(handle) = srv.thread.take() {
                handle.join().ok();
            }
        }
    }

    /// Stops the loopback listener and joins its thread cleanly.
    pub fn shutdown(&self) {
        let running = lock(&self.server).take();
        if let Some(mut srv) = running {
            srv.stop.store(true, Ordering::Release);
            if let Some(handle) = srv.thread.take() {
                handle.join().ok();
            }
        }
    }
}

fn sync_bot_routes_locked(st: &mut RelayState, bot: &BotConfig) {
    let mut prev_mcp_routes: BTreeMap<String, ToolRoute> = BTreeMap::new();
    st.routes.retain(|cid, r| {
        if r.bot_id != bot.id {
            return true;
        }
        if r.kind == RouteKind::Composio && bot.connectors.composio.enabled {
            return true;
        }
        if r.kind == RouteKind::McpTool {
            prev_mcp_routes.insert(cid.clone(), r.clone());
        }
        false
    });

    for tool in &bot.mcp_tools {
        if !tool.enabled {
            continue;
        }
        let Some(url) = tool
            .endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        else {
            continue;
        };
        let cred_id = make_cred_id(&bot.id, &tool.id);
        let next = ToolRoute {
            cred_id: cred_id.clone(),
            bot_id: bot.id.clone(),
            tool_id: tool.id.clone(),
            kind: RouteKind::McpTool,
            name: tool.name.clone(),
            upstream_url: url.to_owned(),
            auth_kind: tool.auth_kind,
            header_names: tool.header_names.clone(),
            secret_ref: tool.secret_ref.clone(),
            fallback_secret_key: format!("mcp:{}", tool.id),
        };
        if let Some(prev) = prev_mcp_routes.get(&cred_id)
            && (prev.upstream_url != next.upstream_url
                || prev.auth_kind != next.auth_kind
                || prev.header_names != next.header_names
                || prev.secret_ref != next.secret_ref)
        {
            st.last_errors.remove(&cred_id);
            st.tool_counts.remove(&cred_id);
        }
        st.routes.insert(cred_id, next);
    }

    let routes = &st.routes;
    st.last_errors.retain(|cid, _| routes.contains_key(cid));
    st.tool_counts.retain(|cid, _| routes.contains_key(cid));
    for grant in &mut st.grants {
        if grant.bot_id == bot.id {
            grant
                .allowed_creds
                .retain(|cid| cid == BUILTIN_KRILL_CRED_ID || routes.contains_key(cid));
        }
    }
}

/// Builds a deterministic, URL-safe, collision-resistant credential route ID for `(bot_id, tool_id)`.
#[must_use]
pub fn make_cred_id(bot_id: &BotId, tool_id: &str) -> String {
    let mut out = String::with_capacity(bot_id.as_str().len() + tool_id.len() + 14);
    for ch in bot_id.as_str().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out.push('-');
    for ch in tool_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    // Append a 12-hex SHA-256 disambiguator over `(bot_id, '\0', tool_id)` so distinct pairs
    // can never collide after sanitization or hyphen splitting (MB-15).
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(bot_id.as_str().as_bytes());
    ctx.update(b"\0");
    ctx.update(tool_id.as_bytes());
    let digest = ctx.finish();
    out.push('-');
    for &b in digest.as_ref().get(..6).unwrap_or_default() {
        write!(out, "{b:02x}").ok();
    }
    out
}

/// Builds a distinct, collision-proof credential route ID reserved for Composio Tool Router
/// so a custom MCP tool with `id == "composio"` can never collide with or overwrite Composio.
#[must_use]
pub fn make_composio_cred_id(bot_id: &BotId) -> String {
    let mut out = String::with_capacity(bot_id.as_str().len() + 24);
    for ch in bot_id.as_str().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out.push_str("-composio-");
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(b"composio\x01");
    ctx.update(bot_id.as_str().as_bytes());
    let digest = ctx.finish();
    for &b in digest.as_ref().get(..6).unwrap_or_default() {
        write!(out, "{b:02x}").ok();
    }
    out
}

fn mint_ephemeral_token() -> io::Result<Zeroizing<String>> {
    let mut raw = Zeroizing::new([0u8; 32]);
    SystemRandom::new()
        .fill(raw.as_mut())
        .map_err(|_| io::Error::other("tool relay token RNG failure"))?;
    Ok(Zeroizing::new(crate::mobile::devices::hex(raw.as_ref())))
}

/// Constant-time equality comparison for secrets and Bearer tokens.
#[must_use]
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

struct WorkerSlotGuard(Arc<AtomicUsize>);

impl Drop for WorkerSlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn run_relay_loop(
    listener: &TcpListener,
    bound_addr: SocketAddr,
    stop: &Arc<AtomicBool>,
    state: &Arc<Mutex<RelayState>>,
    secrets: &Arc<SecretVault>,
) {
    let active_workers = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                let prev = active_workers.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_RELAY_WORKERS {
                    active_workers.fetch_sub(1, Ordering::AcqRel);
                    stream.set_nonblocking(false).ok();
                    write_simple_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        b"relay worker limit reached",
                    )
                    .ok();
                    continue;
                }
                let state_w = Arc::clone(state);
                let secrets_w = Arc::clone(secrets);
                let stop_w = Arc::clone(stop);
                let workers_w = Arc::clone(&active_workers);
                let spawned = thread::Builder::new()
                    .name("bot-tool-relay-worker".to_owned())
                    .stack_size(STACK_SIZE)
                    .spawn(move || {
                        let _slot = WorkerSlotGuard(workers_w);
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            handle_connection(stream, bound_addr, &state_w, &secrets_w, &stop_w);
                        }));
                        if res.is_err() {
                            tracing::warn!("bot tool relay handler panicked; continuing");
                        }
                    });
                if let Err(err) = spawned {
                    active_workers.fetch_sub(1, Ordering::AcqRel);
                    tracing::warn!(kind = ?err.kind(), "failed to spawn bot tool relay worker");
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_SLEEP);
            }
            Err(err) => {
                tracing::warn!(kind = ?err.kind(), "bot tool relay accept error");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

struct ParsedLocalRequest {
    method: HttpMethod,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn validate_local_host_and_origin(
    headers: &[(String, String)],
    bound_addr: SocketAddr,
) -> Result<(), &'static str> {
    if headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("origin"))
    {
        return Err("Origin header forbidden on local tool relay");
    }
    let Some((_, host_raw)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host")) else {
        return Err("missing Host header");
    };
    let host = host_raw.trim();
    let port = bound_addr.port();
    let ok = host == format!("127.0.0.1:{port}")
        || host.eq_ignore_ascii_case(&format!("localhost:{port}"))
        || host == format!("[::1]:{port}");
    if !ok {
        return Err("Host header mismatch");
    }
    Ok(())
}

fn handle_connection(
    mut stream: TcpStream,
    bound_addr: SocketAddr,
    state: &Mutex<RelayState>,
    secrets: &SecretVault,
    stop: &AtomicBool,
) {
    stream.set_nonblocking(false).ok();
    stream.set_read_timeout(Some(LOCAL_IO_TIMEOUT)).ok();
    stream.set_write_timeout(Some(LOCAL_IO_TIMEOUT)).ok();

    let Ok(req) = read_local_request(&mut stream) else {
        write_simple_response(&mut stream, 400, "Bad Request", b"bad request").ok();
        return;
    };

    if let Err(reason) = validate_local_host_and_origin(&req.headers, bound_addr) {
        write_simple_response(&mut stream, 403, "Forbidden", reason.as_bytes()).ok();
        return;
    }

    let Some((cred_id, suffix_and_query)) = parse_relay_target(&req.target) else {
        write_simple_response(&mut stream, 404, "Not Found", b"unknown tool route").ok();
        return;
    };

    let Some(token) = extract_bearer_token(&req.headers) else {
        write_simple_response(&mut stream, 401, "Unauthorized", b"missing bearer token").ok();
        return;
    };

    let (grant_opt, route_opt, builtin_handler, upstream_policy) = {
        let st = lock(state);
        let grant = st
            .grants
            .iter()
            .find(|g| {
                constant_time_eq(g.token.as_bytes(), token.as_bytes())
                    && (cred_id == BUILTIN_KRILL_CRED_ID || g.allowed_creds.contains(cred_id))
            })
            .cloned();
        let route = if let Some(ref g) = grant
            && cred_id != BUILTIN_KRILL_CRED_ID
        {
            st.routes
                .get(cred_id)
                .filter(|r| r.bot_id == g.bot_id)
                .cloned()
        } else {
            None
        };
        (
            grant,
            route,
            st.builtin_handler.clone(),
            st.upstream_ssrf_policy,
        )
    };

    let Some(grant) = grant_opt else {
        write_simple_response(
            &mut stream,
            401,
            "Unauthorized",
            b"invalid token or tool route",
        )
        .ok();
        return;
    };

    if cred_id == BUILTIN_KRILL_CRED_ID {
        handle_builtin_mcp_request(&mut stream, &req, &grant, builtin_handler.as_deref());
        return;
    }

    let Some(route) = route_opt else {
        write_simple_response(
            &mut stream,
            401,
            "Unauthorized",
            b"invalid token or tool route",
        )
        .ok();
        return;
    };

    let is_tools_list = request_is_tools_list(&req.body);
    let upstream_url = combine_upstream_url(&route.upstream_url, suffix_and_query);
    let mut upstream_req = HttpRequest::new(req.method, upstream_url)
        .with_body(req.body)
        .with_ssrf_policy(upstream_policy);

    for (name, value) in &req.headers {
        if is_hop_by_hop_or_auth_header(name) {
            continue;
        }
        upstream_req.headers.push((name.clone(), value.clone()));
    }

    if route.auth_kind != BotMcpAuthKind::None {
        let secret_res = if route.auth_kind == BotMcpAuthKind::BrowserOAuth {
            mcp_oauth::resolve_or_refresh_token(
                secrets,
                &route.bot_id,
                &route.tool_id,
                route.secret_ref.as_deref(),
                &route.fallback_secret_key,
                upstream_policy,
            )
        } else {
            secrets.resolve_secret(
                &route.bot_id,
                route.secret_ref.as_deref(),
                &route.fallback_secret_key,
            )
        };
        match secret_res {
            Ok(Some(secret_val)) => {
                inject_auth_header(&mut upstream_req.headers, &route, &secret_val);
            }
            Ok(None) => {
                if matches!(
                    route.auth_kind,
                    BotMcpAuthKind::BearerHeader | BotMcpAuthKind::BrowserOAuth
                ) {
                    lock(state)
                        .last_errors
                        .insert(route.cred_id.clone(), "missing tool credential".to_owned());
                    write_simple_response(
                        &mut stream,
                        502,
                        "Bad Gateway",
                        b"configured tool credential missing in vault",
                    )
                    .ok();
                    return;
                }
            }
            Err(_) => {
                lock(state)
                    .last_errors
                    .insert(route.cred_id.clone(), "vault read error".to_owned());
                write_simple_response(
                    &mut stream,
                    502,
                    "Bad Gateway",
                    b"failed to read tool credential",
                )
                .ok();
                return;
            }
        }
    }

    match http_client::send_streaming(&upstream_req) {
        Ok(mut streaming) => {
            if (300..400).contains(&streaming.status) {
                lock(state).last_errors.insert(
                    route.cred_id.clone(),
                    format!("upstream redirect blocked (HTTP {})", streaming.status),
                );
                write_simple_response(
                    &mut stream,
                    502,
                    "Bad Gateway",
                    b"upstream MCP redirect blocked",
                )
                .ok();
                return;
            }
            if streaming.is_event_stream() {
                if streaming.status >= 400 {
                    lock(state).last_errors.insert(
                        route.cred_id.clone(),
                        format!("upstream HTTP {}", streaming.status),
                    );
                } else {
                    lock(state).last_errors.remove(&route.cred_id);
                }
                if write_streaming_response_head(&mut stream, streaming.status, &streaming.headers)
                    .is_err()
                {
                    return;
                }
                let mut sse_inspect =
                    (is_tools_list && streaming.status < 400).then(Vec::<u8>::new);
                let mut counted = false;
                while !stop.load(Ordering::Acquire) {
                    match streaming.read_next_stream_chunk(SSE_IDLE_TIMEOUT, Some(stop)) {
                        Ok(Some(chunk)) => {
                            if !counted
                                && let Some(buf) = sse_inspect.as_mut()
                                && buf.len() < MAX_SSE_INSPECT_BYTES
                            {
                                let take = chunk
                                    .len()
                                    .min(MAX_SSE_INSPECT_BYTES.saturating_sub(buf.len()));
                                buf.extend_from_slice(chunk.get(..take).unwrap_or_default());
                                if let Some(count) = extract_tools_list_count_from_sse(buf) {
                                    lock(state).tool_counts.insert(route.cred_id.clone(), count);
                                    counted = true;
                                    sse_inspect = None;
                                }
                            }
                            if stream.write_all(&chunk).is_err() || stream.flush().is_err() {
                                break;
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
                if !counted
                    && let Some(buf) = sse_inspect
                    && let Some(count) = extract_tools_list_count_from_sse(&buf)
                {
                    lock(state).tool_counts.insert(route.cred_id.clone(), count);
                }
                return;
            }
            match streaming.into_response(MAX_LOCAL_BODY_BYTES) {
                Ok(resp) => {
                    if resp.status >= 400 {
                        lock(state).last_errors.insert(
                            route.cred_id.clone(),
                            format!("upstream HTTP {}", resp.status),
                        );
                    } else {
                        if is_tools_list && let Some(count) = extract_tools_list_count(&resp.body) {
                            lock(state).tool_counts.insert(route.cred_id.clone(), count);
                        }
                        lock(state).last_errors.remove(&route.cred_id);
                    }
                    write_forwarded_response(&mut stream, resp.status, &resp.headers, &resp.body)
                        .ok();
                }
                Err(err) => {
                    lock(state).last_errors.insert(
                        route.cred_id.clone(),
                        format!("upstream read error: {}", err.kind()),
                    );
                    write_simple_response(
                        &mut stream,
                        502,
                        "Bad Gateway",
                        b"upstream MCP response error",
                    )
                    .ok();
                }
            }
        }
        Err(err) => {
            lock(state).last_errors.insert(
                route.cred_id.clone(),
                format!("upstream error: {}", err.kind()),
            );
            write_simple_response(
                &mut stream,
                502,
                "Bad Gateway",
                b"upstream MCP server unreachable",
            )
            .ok();
        }
    }
}

fn handle_builtin_mcp_request(
    stream: &mut TcpStream,
    req: &ParsedLocalRequest,
    grant: &TokenGrant,
    handler: Option<&dyn BuiltinMcpHandler>,
) {
    let mcp_session_id = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("mcp-session-id"))
        .map_or_else(
            || format!("krill-{}", grant.bot_id.as_str()),
            |(_, v)| v.clone(),
        );
    let extra_headers = vec![
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Mcp-Session-Id".to_owned(), mcp_session_id),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ];

    if req.method != HttpMethod::Post {
        let err = json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32600, "message": "HTTP POST required for /bot-tools/krill/mcp" }
        });
        let body = serde_json::to_vec(&err).unwrap_or_default();
        write_forwarded_response(stream, 405, &extra_headers, &body).ok();
        return;
    }

    let Ok(rpc) = serde_json::from_slice::<Value>(&req.body) else {
        let err = json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32700, "message": "Parse error" }
        });
        let body = serde_json::to_vec(&err).unwrap_or_default();
        write_forwarded_response(stream, 400, &extra_headers, &body).ok();
        return;
    };

    let id = rpc.get("id").cloned();
    let method = rpc
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));

    if (method.starts_with("notifications/")
        || id.is_none()
        || id.as_ref().is_some_and(Value::is_null))
        && (method == "notifications/initialized" || id.is_none())
    {
        write_forwarded_response(stream, 202, &extra_headers, b"").ok();
        return;
    }
    let resp_id = id.unwrap_or(Value::Null);

    let payload = match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            json!({
                "jsonrpc": "2.0",
                "id": resp_id,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "krill-bot-mcp",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }
            })
        }
        "ping" => json!({ "jsonrpc": "2.0", "id": resp_id, "result": {} }),
        "tools/list" => {
            let include_orchestrator =
                handler.is_some_and(|h| h.can_orchestrate_bots(&grant.bot_id, grant.session_id));
            json!({
                "jsonrpc": "2.0",
                "id": resp_id,
                "result": { "tools": builtin_tools_schema_for(include_orchestrator) }
            })
        }
        "tools/call" => {
            let tool_name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if tool_name.is_empty() {
                json!({
                    "jsonrpc": "2.0",
                    "id": resp_id,
                    "error": { "code": -32602, "message": "missing tool name" }
                })
            } else if !is_builtin_tool_name(tool_name) {
                json!({
                    "jsonrpc": "2.0",
                    "id": resp_id,
                    "error": { "code": -32602, "message": format!("unknown built-in tool: {tool_name}") }
                })
            } else if let Some(h) = handler {
                let ctx = BuiltinMcpCallContext {
                    bot_id: grant.bot_id.clone(),
                    session_id: grant.session_id,
                    link: grant.link_id.clone(),
                };
                match h.call_tool(&ctx, tool_name, &arguments) {
                    Ok(text) => {
                        let text = attach_ask_advice_to_mcp_result(tool_name, &arguments, text);
                        json!({
                            "jsonrpc": "2.0",
                            "id": resp_id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }
                        })
                    }
                    Err(err_text) => json!({
                        "jsonrpc": "2.0",
                        "id": resp_id,
                        "result": {
                            "content": [{ "type": "text", "text": err_text }],
                            "isError": true
                        }
                    }),
                }
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": resp_id,
                    "error": { "code": -32603, "message": "built-in MCP handler not attached" }
                })
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": resp_id,
            "error": { "code": -32601, "message": format!("Method not found: {other}") }
        }),
    };

    let body = serde_json::to_vec(&payload).unwrap_or_default();
    write_forwarded_response(stream, 200, &extra_headers, &body).ok();
}

fn is_builtin_tool_name(name: &str) -> bool {
    matches!(
        name,
        "items_list"
            | "items_create"
            | "items_update"
            | "memory_get"
            | "memory_update"
            | "memory_forget"
            | "memory_history"
            | "mail_send"
            | "group_list"
            | "group_send"
            | "access_list"
            | "ask_owner"
            | "reply"
            | "bot_delegate"
            | "bot_delegations_list"
            | "bot_chat_read"
    )
}

fn builtin_tools_schema_for(include_orchestrator: bool) -> Value {
    let mut tools = builtin_tools_schema();
    if include_orchestrator && let Some(arr) = tools.as_array_mut() {
        arr.extend(orchestrator_builtin_tools_schema());
    }
    tools
}

fn orchestrator_builtin_tools_schema() -> Vec<Value> {
    vec![
        json!({
            "name": "bot_delegate",
            "description": "Delegate a task to another bot. Structured targets route automatically through their Home placement router (running immediately when idle or spawning a parallel work item when busy). Requires can_orchestrate_bots permission.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to_bot": { "type": "string", "description": "Target bot ID, slug, or display name." },
                    "prompt": { "type": "string", "description": "Clear task prompt to send to the target bot." },
                    "title": { "type": "string", "description": "Optional short title for the delegated task." }
                },
                "required": ["to_bot", "prompt"]
            }
        }),
        json!({
            "name": "bot_delegations_list",
            "description": "List bot-to-bot delegations or inspect a single delegation by delegation_id. Requires can_orchestrate_bots permission.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "delegation_id": { "type": "string", "description": "Optional specific delegation ID to fetch." },
                    "active_only": { "type": "boolean", "description": "When true, return only running or needs_you delegations." },
                    "limit": { "type": "integer", "description": "Maximum number of delegations to return." }
                }
            }
        }),
        json!({
            "name": "bot_chat_read",
            "description": "Read bounded recent messages from another bot's chat session (defaults to its latest active or Home session). When session_id is omitted, also returns a summary of recent chats. Requires can_orchestrate_bots permission.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot": { "type": "string", "description": "Target bot ID, slug, or display name." },
                    "session_id": { "type": "integer", "description": "Optional session ID belonging to the target bot." },
                    "limit": { "type": "integer", "description": "Maximum number of messages to return (default 20, max 100)." }
                },
                "required": ["bot"]
            }
        }),
    ]
}

fn builtin_tools_schema() -> Value {
    json!([
        {
            "name": "items_list",
            "description": "List tracked deliverables and owner-decision items for this bot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_closed": { "type": "boolean" },
                    "include_snoozed": { "type": "boolean" },
                    "limit": { "type": "integer" },
                    "cursor": { "type": "string" }
                }
            }
        },
        {
            "name": "items_create",
            "description": "Create a tracked deliverable/work item for this bot. Use status 'waiting' with waiting_reason only for external waits (CI, review, deploy, external reply, usage-limit reset); your own running worker counts as 'working'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "done_means": { "type": "string" },
                    "status": { "type": "string", "enum": ["planned", "working", "waiting", "needs_you", "done", "canceled"] },
                    "waiting_reason": { "type": "string", "description": "Required single-line reason (max 200 chars) when status is 'waiting'." },
                    "note": { "type": "string", "description": "Alias for waiting_reason when status is 'waiting'." },
                    "ask": { "type": "string", "description": "Optional owner question (sets status to needs_you if omitted)." },
                    "question": { "type": "string", "description": "Alias for ask." },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "recommended": { "type": "integer" },
                    "multi": { "type": "boolean", "description": "Set true to let the owner pick multiple options." }
                },
                "required": ["title"]
            }
        },
        {
            "name": "items_update",
            "description": "Update an existing tracked item (status, waiting_reason/note, comment, title, description, done_means, close_note, ask/question). Use 'waiting' with waiting_reason only for external waits (CI, review, deploy, external reply, usage-limit reset); your own running worker counts as 'working'. When setting status to 'needs_you', ALWAYS provide a plain-language title (no paths/worker slugs), a brief comment explaining what happened and what the owner needs to decide, an explicit ask/question, and concrete options with recommended.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "done_means": { "type": "string" },
                    "status": { "type": "string", "enum": ["planned", "working", "waiting", "needs_you", "done", "canceled"] },
                    "waiting_reason": { "type": "string", "description": "Required single-line reason (max 200 chars) when status is 'waiting'." },
                    "note": { "type": "string", "description": "Alias for waiting_reason when status is 'waiting'." },
                    "comment": { "type": "string" },
                    "ask": { "type": "string", "description": "Optional owner question (sets status to needs_you if omitted)." },
                    "question": { "type": "string", "description": "Alias for ask." },
                    "options": { "type": "array", "items": { "type": "string" } },
                    "recommended": { "type": "integer" },
                    "multi": { "type": "boolean", "description": "Set true to let the owner pick multiple options." },
                    "close_note": { "type": "string" }
                },
                "required": ["item_id"]
            }
        },
        {
            "name": "memory_get",
            "description": "Read this bot's durable MEMORY.md contents.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "memory_update",
            "description": "Update this bot's MEMORY.md by adding or updating facts without deleting existing lines. To remove or replace an existing fact, call memory_forget first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": { "type": "string" }
                },
                "required": ["content"]
            }
        },
        {
            "name": "memory_forget",
            "description": "Explicitly forget facts matching a text query from MEMORY.md.",
            "inputSchema": {
                "type": "object",
                "properties": { "fact": { "type": "string" } },
                "required": ["fact"]
            }
        },
        {
            "name": "memory_history",
            "description": "Inspect audit history entries for MEMORY.md changes.",
            "inputSchema": {
                "type": "object",
                "properties": { "limit": { "type": "integer" } }
            }
        },
        {
            "name": "mail_send",
            "description": "Send asynchronous bot-to-bot mail to another bot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to_bot": { "type": "string" },
                    "subject": { "type": "string" },
                    "body": { "type": "string" },
                    "thread_id": { "type": "string" }
                },
                "required": ["to_bot", "subject", "body"]
            }
        },
        {
            "name": "group_list",
            "description": "List bot group chat rooms available to this bot.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "group_send",
            "description": "Post a message into a multi-bot group chat room.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "group_id": { "type": "string" },
                    "text": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "reply_mode": { "type": "string", "enum": ["mentions", "all", "selected"] }
                },
                "required": ["group_id", "text"]
            }
        },
        {
            "name": "access_list",
            "description": "List pending or resolved external access requests for this bot.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "ask_owner",
            "description": "Escalate a clear, low-cognitive-load decision gate (NeedsYou item) to the human owner in their language. Always include a plain-language title (no worker slugs or file paths), brief context stating what happened and why their decision is needed, a concrete question, and 2-4 selectable options with recommended.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "title": { "type": "string" },
                    "question": { "type": "string" },
                    "comment": { "type": "string" },
                    "context": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" }, "minItems": 2 },
                    "recommended": { "type": "integer" },
                    "multi": { "type": "boolean", "description": "Set true to allow selecting multiple options." },
                    "done_means": { "type": "string" }
                },
                "required": ["question", "options"]
            }
        },
        {
            "name": "reply",
            "description": "Send an explicit reply, file attachment, or reaction back to the active external conversation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "reaction": { "type": "string" },
                    "link_id": { "type": "string" }
                }
            }
        }
    ])
}

/// Evaluates [`bot_item_ask_advice`] for MCP item tools (`ask_owner`, `items_update`,
/// `items_create`) when an ask/question or `NeedsYou` write is performed, attaching `"advice"`
/// onto the JSON tool result object if triggered.
pub(crate) fn attach_ask_advice_to_mcp_result(
    tool_name: &str,
    arguments: &Value,
    text: String,
) -> String {
    if !matches!(tool_name, "ask_owner" | "items_update" | "items_create") {
        return text;
    }

    let question = arguments
        .get("ask")
        .or_else(|| arguments.get("question"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let comment = arguments
        .get("comment")
        .or_else(|| arguments.get("context"))
        .and_then(Value::as_str);

    let is_needs_you = arguments
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            let norm = s.trim();
            norm.eq_ignore_ascii_case("needs_you") || norm.eq_ignore_ascii_case("needs-you")
        });

    let advice = if let Some(q) = question {
        let options: Vec<String> = arguments
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let recommended = arguments
            .get("recommended")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let multi = arguments
            .get("multi")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let decision = BotItemDecision {
            question: q.to_owned(),
            options,
            recommended,
            multi,
        };
        bot_item_ask_advice(comment, &[decision])
    } else if tool_name != "ask_owner" && is_needs_you {
        let prose_text = comment.or_else(|| arguments.get("description").and_then(Value::as_str));
        bot_item_ask_advice(prose_text, &[])
    } else {
        None
    };

    let Some(advice) = advice else {
        return text;
    };

    let Ok(mut val) = serde_json::from_str::<Value>(&text) else {
        return text;
    };
    let Some(obj) = val.as_object_mut() else {
        return text;
    };
    if obj.contains_key("advice") {
        return text;
    }
    if let Ok(advice_val) = serde_json::to_value(&advice) {
        obj.insert("advice".to_owned(), advice_val);
        if let Ok(updated) = serde_json::to_string(&val) {
            return updated;
        }
    }
    text
}

fn request_is_tools_list(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("method")
                .and_then(Value::as_str)
                .map(|m| m == "tools/list")
        })
        .unwrap_or(false)
}

fn extract_tools_list_count(body: &[u8]) -> Option<u32> {
    let val = serde_json::from_slice::<Value>(body).ok()?;
    let tools = val.get("result")?.get("tools")?.as_array()?;
    u32::try_from(tools.len()).ok()
}

fn extract_tools_list_count_from_sse(raw: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut data_buf = String::new();
    for line in text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            if !data_buf.is_empty() {
                if let Some(count) = extract_tools_list_count(data_buf.as_bytes()) {
                    return Some(count);
                }
                data_buf.clear();
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(payload);
        }
    }
    if !data_buf.is_empty() {
        return extract_tools_list_count(data_buf.as_bytes());
    }
    None
}

fn inject_auth_header(
    headers: &mut Vec<(String, String)>,
    route: &ToolRoute,
    secret_val: &Zeroizing<String>,
) {
    let header_name = route
        .header_names
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .find(|h| !h.is_empty())
        .unwrap_or("Authorization");
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(header_name));

    let header_value = if header_name.eq_ignore_ascii_case("authorization") {
        let trimmed = secret_val.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("bearer ")
            || lower.starts_with("basic ")
            || lower.starts_with("token ")
        {
            trimmed.to_owned()
        } else {
            format!("Bearer {trimmed}")
        }
    } else {
        secret_val.trim().to_owned()
    };
    headers.push((header_name.to_owned(), header_value));
}

fn parse_relay_target(target: &str) -> Option<(&str, &str)> {
    if target.contains('#') || target.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\') {
        return None;
    }
    let rest = target.strip_prefix("/bot-tools/")?;
    let slash = rest.find('/')?;
    let cred_id = rest.get(..slash)?;
    if cred_id.is_empty()
        || !cred_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    let after = rest.get(slash..)?;
    let tail = after.strip_prefix("/mcp")?;
    if !(tail.is_empty() || tail.starts_with('/') || tail.starts_with('?')) {
        return None;
    }
    let path_part = tail.split('?').next().unwrap_or("");
    if !is_safe_relay_subpath(path_part) {
        return None;
    }
    Some((cred_id, tail))
}

fn is_safe_relay_subpath(path: &str) -> bool {
    if path.is_empty() {
        return true;
    }
    if path.contains("//") || path.contains('\\') {
        return false;
    }
    for seg in path.trim_start_matches('/').split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return false;
        }
        let Some(decoded) = percent_decode_segment(seg) else {
            return false;
        };
        if decoded == "."
            || decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.contains('\0')
        {
            return false;
        }
    }
    true
}

fn percent_decode_segment(seg: &str) -> Option<String> {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%') {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else if let Some(&b) = bytes.get(i) {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn combine_upstream_url(base: &str, suffix_and_query: &str) -> String {
    if suffix_and_query.is_empty() {
        return base.to_owned();
    }
    let (base_path, base_query) = match base.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (base, None),
    };
    let (sub_path, sub_query) = match suffix_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (suffix_and_query, None),
    };
    let mut url = if sub_path.is_empty() {
        base_path.to_owned()
    } else {
        format!("{}{sub_path}", base_path.trim_end_matches('/'))
    };
    match (base_query, sub_query) {
        (Some(bq), Some(sq)) if !bq.is_empty() && !sq.is_empty() => {
            url.push('?');
            url.push_str(bq);
            url.push('&');
            url.push_str(sq);
        }
        (Some(bq), _) if !bq.is_empty() => {
            url.push('?');
            url.push_str(bq);
        }
        (_, Some(sq)) if !sq.is_empty() => {
            url.push('?');
            url.push_str(sq);
        }
        _ => {}
    }
    url
}

fn extract_bearer_token(headers: &[(String, String)]) -> Option<&str> {
    let raw = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .map(|(_, v)| v.trim())?;
    let prefix = raw.get(..7)?;
    if !prefix.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let tok = raw.get(7..)?.trim();
    (!tok.is_empty()).then_some(tok)
}

fn is_hop_by_hop_or_auth_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("keep-alive")
        || name.eq_ignore_ascii_case("proxy-connection")
        || name.eq_ignore_ascii_case("accept-encoding")
}

fn read_local_request(stream: &mut TcpStream) -> io::Result<ParsedLocalRequest> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_LOCAL_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "local relay request headers too large",
            ));
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF reading local relay request",
            ));
        }
        buf.extend_from_slice(tmp.get(..n).unwrap_or_default());
    };

    let head = std::str::from_utf8(buf.get(..header_end).unwrap_or_default())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 header"))?;
    let mut lines = head.split("\r\n");
    let req_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = req_line.split_whitespace();
    let method_str = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?;
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing target"))?
        .to_owned();
    let method = HttpMethod::parse(method_str)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsupported HTTP method"))?;

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }

    let is_chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding")
            && v.split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
    });
    let body_start = header_end.saturating_add(4);
    let initial = buf.get(body_start..).unwrap_or_default().to_vec();

    let body = if is_chunked {
        read_local_chunked_body(stream, initial, MAX_LOCAL_BODY_BYTES)?
    } else {
        let content_len = match headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        {
            Some((_, v)) => v.trim().parse::<usize>().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid local Content-Length")
            })?,
            None => 0,
        };
        if content_len > MAX_LOCAL_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "local relay request body too large",
            ));
        }

        let mut body = initial;
        while body.len() < content_len {
            let remaining = content_len.saturating_sub(body.len());
            let chunk_len = remaining.min(tmp.len());
            let n = stream.read(tmp.get_mut(..chunk_len).unwrap_or(&mut []))?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated local relay body",
                ));
            }
            body.extend_from_slice(tmp.get(..n).unwrap_or_default());
        }
        body.truncate(content_len);
        body
    };

    Ok(ParsedLocalRequest {
        method,
        target,
        headers,
        body,
    })
}

fn read_local_chunked_body(
    stream: &mut TcpStream,
    mut raw: Vec<u8>,
    max_body_bytes: usize,
) -> io::Result<Vec<u8>> {
    const MAX_CHUNK_LINE_BYTES: usize = 1024;
    let mut cursor = 0usize;
    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];

    loop {
        if cursor >= 8192 {
            raw.drain(..cursor);
            cursor = 0;
        }
        let crlf_rel = loop {
            let slice = raw.get(cursor..).unwrap_or_default();
            if let Some(pos) = slice.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if slice.len() > MAX_CHUNK_LINE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunk header line too long",
                ));
            }
            let n = stream.read(&mut tmp)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "EOF reading local chunked request size",
                ));
            }
            raw.extend_from_slice(tmp.get(..n).unwrap_or_default());
        };

        let line_bytes = raw
            .get(cursor..cursor.saturating_add(crlf_rel))
            .unwrap_or_default();
        let line = std::str::from_utf8(line_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk line UTF-8"))?;
        let hex_part = line.split(';').next().unwrap_or(line).trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size hex"))?;
        cursor = cursor.saturating_add(crlf_rel).saturating_add(2);

        if chunk_len == 0 {
            let mut trailer_bytes = 0usize;
            loop {
                let t_crlf = loop {
                    let slice = raw.get(cursor..).unwrap_or_default();
                    if let Some(pos) = slice.windows(2).position(|w| w == b"\r\n") {
                        break pos;
                    }
                    if trailer_bytes.saturating_add(slice.len()) > MAX_LOCAL_HEADER_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "local chunked trailers exceed limit",
                        ));
                    }
                    let n = stream.read(&mut tmp)?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "EOF reading local chunked trailers",
                        ));
                    }
                    raw.extend_from_slice(tmp.get(..n).unwrap_or_default());
                };
                cursor = cursor.saturating_add(t_crlf).saturating_add(2);
                trailer_bytes = trailer_bytes.saturating_add(t_crlf).saturating_add(2);
                if trailer_bytes > MAX_LOCAL_HEADER_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "local chunked trailers exceed limit",
                    ));
                }
                if t_crlf == 0 {
                    break;
                }
            }
            break;
        }

        if out.len().saturating_add(chunk_len) > max_body_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "local relay chunked body too large",
            ));
        }

        let needed = chunk_len.saturating_add(2);
        while raw.len().saturating_sub(cursor) < needed {
            let n = stream.read(&mut tmp)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated local chunked request body",
                ));
            }
            raw.extend_from_slice(tmp.get(..n).unwrap_or_default());
        }
        let data_end = cursor.saturating_add(chunk_len);
        out.extend_from_slice(raw.get(cursor..data_end).unwrap_or_default());
        if raw.get(data_end..data_end.saturating_add(2)) != Some(b"\r\n".as_slice()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing CRLF after local HTTP chunk",
            ));
        }
        cursor = data_end.saturating_add(2);
    }

    Ok(out)
}

fn write_simple_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &[u8],
) -> io::Result<()> {
    let mut head = String::new();
    write!(
        head,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .ok();
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn http_status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Response",
    }
}

fn sanitize_header_token(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

fn write_streaming_response_head(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
) -> io::Result<()> {
    let reason = http_status_reason(status);
    let mut head = String::with_capacity(256);
    write!(head, "HTTP/1.1 {status} {reason}\r\n").ok();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("transfer-encoding")
            || k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        let ck = sanitize_header_token(k);
        let cv = sanitize_header_token(v);
        if !ck.is_empty() {
            write!(head, "{ck}: {cv}\r\n").ok();
        }
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

fn write_forwarded_response(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> io::Result<()> {
    let reason = http_status_reason(status);
    let mut head = String::with_capacity(256);
    write!(head, "HTTP/1.1 {status} {reason}\r\n").ok();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("transfer-encoding")
            || k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        let ck = sanitize_header_token(k);
        let cv = sanitize_header_token(v);
        if !ck.is_empty() {
            write!(head, "{ck}: {cv}\r\n").ok();
        }
    }
    write!(
        head,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .ok();
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::bots::BotMcpToolConfig;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krilld-bot-relay-{label}-{}-{n}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn relay_is_lazy_validates_bearer_and_injects_vault_secret_upstream() {
        let dir = temp_dir("inject");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x55; 32]));
        let relay = BotToolRelay::new(Arc::clone(&secrets));
        relay.set_upstream_ssrf_policy(SsrfPolicy::AllowLoopback);
        assert!(!relay.status().running);

        // Mock upstream MCP server capturing received Authorization / x-api-key header.
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_bg = Arc::clone(&captured);
        let upstream_thread = thread::spawn(move || {
            for idx in 0..2 {
                let (mut sock, _) = upstream.accept().unwrap();
                let mut req_buf = [0u8; 4096];
                let n = sock.read(&mut req_buf).unwrap();
                let txt =
                    String::from_utf8_lossy(req_buf.get(..n).unwrap_or_default()).into_owned();
                if idx == 0 {
                    *lock(&captured_bg) = txt;
                }
                let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"search"},{"name":"create"}]}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: up-sess-42\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).unwrap();
            }
        });

        let bot_id = BotId::new("bot-mcp").unwrap();
        secrets
            .set_ref(
                "mcp-secret-1",
                Zeroizing::new("upstream-api-key-xyz".to_owned()),
            )
            .unwrap();

        let mut bot = BotConfig::new(bot_id.clone(), "MCP Bot", "claude", 1_000).unwrap();
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "linear".to_owned(),
            name: "Linear".to_owned(),
            endpoint_url: Some(format!("http://{upstream_addr}/mcp")),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: vec!["x-api-key".to_owned()],
            secret_ref: Some("mcp-secret-1".to_owned()),
            enabled: true,
        });

        let grant = relay.prepare_launch_for_bot(&bot).unwrap().unwrap();
        assert!(relay.status().running);
        let cred_id = grant.cred_ids.first().unwrap();
        let relay_url = format!("{}/bot-tools/{cred_id}/mcp", grant.base_url);

        // Rejects wrong Host or present Origin with 403 Forbidden.
        let origin_bad = http_client::send(
            &HttpRequest::post_json(&relay_url, b"{}".to_vec())
                .with_header("Authorization", format!("Bearer {}", *grant.token))
                .with_header("Origin", "https://evil.example")
                .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(origin_bad.status, 403);

        // Rejects wrong bearer token.
        let bad = http_client::send(
            &HttpRequest::post_json(&relay_url, b"{}".to_vec())
                .with_header("Authorization", "Bearer wrong-token")
                .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(bad.status, 401);

        // Accepts valid launch token, forwards Mcp-Session-Id, injects key, updates tool_count.
        let ok = http_client::send(
            &HttpRequest::post_json(
                &relay_url,
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_header("Mcp-Session-Id", "client-sess-9")
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(ok.status, 200);
        assert_eq!(ok.header("Mcp-Session-Id"), Some("up-sess-42"));
        assert!(ok.text().contains("tools"));

        // Verify tool_count updated to 2 for linear route.
        let st = relay.status();
        let linear_st = st
            .connected_tools
            .iter()
            .find(|t| t.id == *cred_id)
            .unwrap();
        assert_eq!(linear_st.tool_count, 2);

        // Also send second request so mock finishes cleanly.
        let ok2 = http_client::send(
            &HttpRequest::post_json(
                &relay_url,
                br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(ok2.status, 200);

        upstream_thread.join().unwrap();
        let seen = lock(&captured).clone();
        assert!(seen.contains("x-api-key: upstream-api-key-xyz"));
        assert!(seen.contains("Mcp-Session-Id: client-sess-9"));
        assert!(!seen.contains(&*grant.token));

        relay.unregister_bot(&bot_id);
        assert!(!relay.status().running);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relay_builtin_krill_mcp_redirect_block_sse_stream_and_stdio_work() {
        struct MockBuiltin;
        impl BuiltinMcpHandler for MockBuiltin {
            fn call_tool(
                &self,
                ctx: &BuiltinMcpCallContext,
                tool_name: &str,
                arguments: &Value,
            ) -> Result<String, String> {
                Ok(format!(
                    "bot={} link={:?} tool={} args={arguments}",
                    ctx.bot_id.as_str(),
                    ctx.link,
                    tool_name
                ))
            }
        }

        let dir = temp_dir("builtin-sse");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x77; 32]));
        let relay = BotToolRelay::new(Arc::clone(&secrets));
        relay.set_builtin_handler(Arc::new(MockBuiltin));

        // Mock upstream that serves a 302 redirect on first call and SSE stream on second call.
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let up_addr = upstream.local_addr().unwrap();
        let up_thread = thread::spawn(move || {
            for idx in 0..2 {
                let (mut sock, _) = upstream.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                assert!(n > 0);
                if idx == 0 {
                    sock.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\n\r\n",
                    )
                    .unwrap();
                } else {
                    sock.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sse-1\r\nTransfer-Encoding: chunked\r\n\r\n19\r\nevent: message\ndata: ok\n\n\r\n0\r\n\r\n",
                    )
                    .unwrap();
                }
            }
        });

        let bot_id = BotId::new("bot-k").unwrap();
        secrets
            .set_ref("stdio-tok", Zeroizing::new("std-secret-val".to_owned()))
            .unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "Krill Builtin Bot", "claude", 1_000).unwrap();
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "redir".to_owned(),
            name: "Redir".to_owned(),
            endpoint_url: Some(format!("http://{up_addr}/mcp")),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::None,
            header_names: Vec::new(),
            secret_ref: None,
            enabled: true,
        });
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "local-fs".to_owned(),
            name: "Local FS".to_owned(),
            endpoint_url: None,
            command: vec!["npx".to_owned(), "-y".to_owned(), "mcp-fs".to_owned()],
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: vec!["FS_API_TOKEN".to_owned()],
            secret_ref: Some("stdio-tok".to_owned()),
            enabled: true,
        });

        let grant = relay.prepare_launch_for_bot(&bot).unwrap().unwrap();
        assert_eq!(grant.stdio_tools.len(), 1);
        assert_eq!(grant.stdio_tools[0].command, vec!["npx", "-y", "mcp-fs"]);
        assert_eq!(grant.stdio_tools[0].env[0].0, "FS_API_TOKEN");
        assert_eq!(&*grant.stdio_tools[0].env[0].1, "std-secret-val");
        relay.bind_grant_session(&grant.token, SessionId(55), Some("link-abc"));

        // 1. StrictExternal blocks loopback upstream by default -> 502 Bad Gateway.
        let cred_id = make_cred_id(&bot_id, "redir");
        let blocked = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_id}/mcp", grant.base_url),
                b"{}".to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(blocked.status, 502);

        // 2. Allow loopback on upstream -> 302 redirect still blocked with 502; SSE streamed cleanly.
        relay.set_upstream_ssrf_policy(SsrfPolicy::AllowLoopback);
        let redir = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_id}/mcp", grant.base_url),
                b"{}".to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(redir.status, 502);
        assert!(redir.text().contains("redirect blocked"));

        let sse = http_client::send(
            &HttpRequest::get(format!("{}/bot-tools/{cred_id}/mcp", grant.base_url))
                .with_header("Authorization", format!("Bearer {}", *grant.token))
                .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(sse.status, 200);
        assert_eq!(sse.header("Mcp-Session-Id"), Some("sse-1"));
        assert_eq!(sse.text(), "event: message\ndata: ok\n\n");

        // 3. Built-in /bot-tools/krill/mcp JSON-RPC initialize, tools/list, tools/call.
        let krill_url = format!("{}/bot-tools/krill/mcp", grant.base_url);
        let list_resp = http_client::send(
            &HttpRequest::post_json(
                &krill_url,
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(list_resp.status, 200);
        let list_json: Value = list_resp.json().unwrap();
        assert_eq!(
            list_json["result"]["tools"].as_array().unwrap().len(),
            BUILTIN_MCP_TOOL_COUNT as usize
        );

        let call_resp = http_client::send(
            &HttpRequest::post_json(
                &krill_url,
                br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"reply","arguments":{"text":"hi"}}}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(call_resp.status, 200);
        let call_json: Value = call_resp.json().unwrap();
        let text = call_json["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("bot=bot-k link=Some(\"link-abc\") tool=reply"));

        up_thread.join().unwrap();
        relay.unregister_bot(&bot_id);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn builtin_tools_list_checks_session_privacy_for_orchestrator_tools() {
        struct PrivateOnlyOrchHandler(SessionId);
        impl BuiltinMcpHandler for PrivateOnlyOrchHandler {
            fn call_tool(
                &self,
                _ctx: &BuiltinMcpCallContext,
                _tool_name: &str,
                _arguments: &Value,
            ) -> Result<String, String> {
                Ok("ok".to_owned())
            }

            fn can_orchestrate_bots(&self, _bot_id: &BotId, session_id: Option<SessionId>) -> bool {
                session_id == Some(self.0)
            }
        }

        let dir = temp_dir("tools-list-privacy");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x55; 32]));
        let private_sid = SessionId(11);
        let group_sid = SessionId(22);
        let relay = BotToolRelay::new(secrets);
        relay.set_builtin_handler(Arc::new(PrivateOnlyOrchHandler(private_sid)));
        let bot_id = BotId::new("bot-orch").unwrap();
        let grant_priv = relay
            .mint_grant_for_creds(&bot_id, vec!["krill".to_owned()])
            .unwrap();
        relay.bind_grant_session(&grant_priv.token, private_sid, None);
        let grant_grp = relay
            .mint_grant_for_creds(&bot_id, vec!["krill".to_owned()])
            .unwrap();
        relay.bind_grant_session(&grant_grp.token, group_sid, None);
        let grant_unbound = relay
            .mint_grant_for_creds(&bot_id, vec!["krill".to_owned()])
            .unwrap();

        let list_tools = |grant: &BotToolLaunchGrant| {
            let url = format!("{}/bot-tools/krill/mcp", grant.base_url);
            let resp = http_client::send(
                &HttpRequest::post_json(
                    &url,
                    br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec(),
                )
                .with_header("Authorization", format!("Bearer {}", *grant.token))
                .with_ssrf_policy(SsrfPolicy::AllowLoopback),
            )
            .unwrap();
            assert_eq!(resp.status, 200);
            let json: Value = resp.json().unwrap();
            json["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["name"].as_str().map(ToOwned::to_owned))
                .collect::<Vec<_>>()
        };

        let priv_tools = list_tools(&grant_priv);
        assert!(priv_tools.iter().any(|t| t == "bot_delegate"));
        assert!(priv_tools.iter().any(|t| t == "bot_delegations_list"));
        assert!(priv_tools.iter().any(|t| t == "bot_chat_read"));

        for denied in [&grant_grp, &grant_unbound] {
            let tools = list_tools(denied);
            assert!(!tools.iter().any(|t| t == "bot_delegate"), "{tools:?}");
            assert!(
                !tools.iter().any(|t| t == "bot_delegations_list"),
                "{tools:?}"
            );
            assert!(!tools.iter().any(|t| t == "bot_chat_read"), "{tools:?}");
            assert_eq!(tools.len(), BUILTIN_MCP_TOOL_COUNT as usize);
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn local_relay_accepts_chunked_post_and_shutdown_interrupts_idle_sse_worker() {
        let dir = temp_dir("chunked-sse-stop");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x5a; 32]));
        let relay = BotToolRelay::new(Arc::clone(&secrets));
        relay.set_upstream_ssrf_policy(SsrfPolicy::AllowLoopback);

        // Upstream that holds an SSE stream open until closed.
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let up_addr = upstream.local_addr().unwrap();
        let sse_connected = Arc::new(AtomicBool::new(false));
        let sse_connected_bg = Arc::clone(&sse_connected);
        let up_stop = Arc::new(AtomicBool::new(false));
        let up_stop_bg = Arc::clone(&up_stop);
        let up_thread = thread::spawn(move || {
            let (mut sock, _) = upstream.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).unwrap_or(0);
            assert!(n > 0);
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .ok();
            sock.write_all(b"b\r\ndata: init\n\r\n").ok();
            sock.flush().ok();
            sse_connected_bg.store(true, Ordering::Release);
            while !up_stop_bg.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(20));
            }
        });

        let bot_id = BotId::new("bot-chunk").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "ChunkBot", "claude", 1_000).unwrap();
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "sse".to_owned(),
            name: "SSE".to_owned(),
            endpoint_url: Some(format!("http://{up_addr}/mcp")),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::None,
            header_names: Vec::new(),
            secret_ref: None,
            enabled: true,
        });
        let grant = relay.prepare_launch_for_bot(&bot).unwrap().unwrap();
        let host = grant.base_url.trim_start_matches("http://");

        // 1. Send chunked POST JSON-RPC `ping` to built-in `/bot-tools/krill/mcp`.
        let mut client = TcpStream::connect(host).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let p1 = br#"{"jsonrpc":"2.0","id":7,"#;
        let p2 = br#""method":"ping"}"#;
        let wire = format!(
            "POST /bot-tools/krill/mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            *grant.token,
            p1.len(),
            std::str::from_utf8(p1).unwrap(),
            p2.len(),
            std::str::from_utf8(p2).unwrap(),
        );
        client.write_all(wire.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut resp_bytes = Vec::new();
        client.read_to_end(&mut resp_bytes).unwrap();
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        assert!(resp_str.starts_with("HTTP/1.1 200 OK"), "{resp_str}");
        assert!(resp_str.contains("\"id\":7"), "{resp_str}");

        // 2. Open an SSE stream to the upstream and confirm `shutdown()` cancels it promptly (<2s).
        let cred_id = grant.cred_ids.first().unwrap().clone();
        let mut sse_client = TcpStream::connect(host).unwrap();
        sse_client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let sse_req = format!(
            "GET /bot-tools/{cred_id}/mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\n\r\n",
            *grant.token
        );
        sse_client.write_all(sse_req.as_bytes()).unwrap();
        sse_client.flush().unwrap();
        let mut head_buf = [0u8; 512];
        let n = sse_client.read(&mut head_buf).unwrap();
        assert!(String::from_utf8_lossy(&head_buf[..n]).contains("200 OK"));

        let started = std::time::Instant::now();
        relay.shutdown();
        let mut tail = Vec::new();
        sse_client.read_to_end(&mut tail).ok();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "SSE worker was not interrupted promptly on shutdown: {:?}",
            started.elapsed()
        );

        up_stop.store(true, Ordering::Release);
        up_thread.join().ok();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relay_blocks_path_traversal_merges_queries_and_isolates_cred_ids() {
        // MB-14: Reject traversal, encoded separators, double slashes, backslashes, bad escapes, fragments.
        assert_eq!(parse_relay_target("/bot-tools/abc/mcp"), Some(("abc", "")));
        assert_eq!(
            parse_relay_target("/bot-tools/abc/mcp/sse?cursor=1"),
            Some(("abc", "/sse?cursor=1"))
        );
        assert!(parse_relay_target("/bot-tools/abc/mcp/../admin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/./secret").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/%2e%2e/admin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/%2E%2e/admin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/%2fadmin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/%5cadmin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/%00admin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp//admin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/\\admin").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/%ZZ").is_none());
        assert!(parse_relay_target("/bot-tools/abc/mcp/sub#frag").is_none());

        // MB-14: Combine upstream base URL containing query string with sub-path + sub-query.
        assert_eq!(
            combine_upstream_url("https://api.example.com/mcp?tenant=1", "/sse?stream=true"),
            "https://api.example.com/mcp/sse?tenant=1&stream=true"
        );
        assert_eq!(
            combine_upstream_url("https://api.example.com/mcp?tenant=1", "/messages"),
            "https://api.example.com/mcp/messages?tenant=1"
        );
        assert_eq!(
            combine_upstream_url("https://api.example.com/mcp?tenant=1", "?a=2"),
            "https://api.example.com/mcp?tenant=1&a=2"
        );

        // MB-15: Previously colliding `(bot_id, tool_id)` pairs must produce distinct `cred_id`s.
        let b1 = BotId::new("a").unwrap();
        let b2 = BotId::new("a-b").unwrap();
        assert_ne!(make_cred_id(&b1, "b-c"), make_cred_id(&b2, "c"));
        let b3 = BotId::new("bot-1").unwrap();
        assert_ne!(make_cred_id(&b3, "foo:bar"), make_cred_id(&b3, "foo_bar"));
    }

    #[test]
    fn r2m05_r2m15_composio_route_isolation_and_header_trimming() {
        let dir = temp_dir("r2m05-15");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x55; 32]));
        let relay = BotToolRelay::new(secrets);
        let bot_id = BotId::new("bot-comp").unwrap();

        // R2M-05: Custom MCP tool named "composio" has a distinct cred_id from Composio Tool Router.
        assert_ne!(
            make_composio_cred_id(&bot_id),
            make_cred_id(&bot_id, "composio")
        );

        let mut bot = BotConfig::new(bot_id.clone(), "CompBot", "claude", 1_000).unwrap();
        bot.connectors.composio.enabled = true;
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "composio".to_owned(),
            name: "Custom Composio".to_owned(),
            endpoint_url: Some("https://custom.example.com/mcp".to_owned()),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: vec!["x-api-key".to_owned()],
            secret_ref: None,
            enabled: true,
        });
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "composio-docs".to_owned(),
            name: "Composio Docs".to_owned(),
            endpoint_url: Some("https://docs.example.com/mcp".to_owned()),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: vec!["x-api-key".to_owned()],
            secret_ref: None,
            enabled: true,
        });

        let comp_cred = make_composio_cred_id(&bot_id);
        relay.register_route(ToolRoute {
            cred_id: comp_cred.clone(),
            bot_id: bot_id.clone(),
            tool_id: "composio".to_owned(),
            kind: RouteKind::Composio,
            name: "Composio MCP".to_owned(),
            upstream_url: "https://backend.composio.dev/mcp".to_owned(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: vec!["x-api-key".to_owned()],
            secret_ref: None,
            fallback_secret_key: "composio_api_key".to_owned(),
        });

        let grant1 = relay.prepare_launch_for_bot(&bot).unwrap().unwrap();
        assert!(grant1.cred_ids.contains(&comp_cred));
        assert!(grant1.cred_ids.contains(&make_cred_id(&bot_id, "composio")));
        assert!(
            grant1
                .cred_ids
                .contains(&make_cred_id(&bot_id, "composio-docs"))
        );

        // Disable both custom composio* MCP tools -> their routes MUST be removed while real Composio remains.
        for tool in &mut bot.mcp_tools {
            tool.enabled = false;
        }
        let grant2 = relay.prepare_launch_for_bot(&bot).unwrap().unwrap();
        assert_eq!(grant2.cred_ids, vec![comp_cred.clone()]);

        // Disable Composio connector -> Composio route is pruned too and relay stops when unused.
        bot.connectors.composio.enabled = false;
        let grant3 = relay.prepare_launch_for_bot(&bot).unwrap();
        assert!(grant3.is_none());
        assert!(lock(&relay.state).routes.is_empty());

        // R2M-15: inject_auth_header trims whitespace and skips blank leading entries.
        let route = ToolRoute {
            cred_id: "c1".to_owned(),
            bot_id,
            tool_id: "t1".to_owned(),
            kind: RouteKind::McpTool,
            name: "T1".to_owned(),
            upstream_url: "https://example.com/mcp".to_owned(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: vec!["   ".to_owned(), "  x-api-key  ".to_owned()],
            secret_ref: None,
            fallback_secret_key: "mcp:t1".to_owned(),
        };
        let mut headers = vec![("X-API-KEY".to_owned(), "spoofed".to_owned())];
        inject_auth_header(
            &mut headers,
            &route,
            &Zeroizing::new(" real-key ".to_owned()),
        );
        assert_eq!(
            headers,
            vec![("x-api-key".to_owned(), "real-key".to_owned())]
        );

        relay.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bots10_status_populates_bot_id_and_tool_id_on_registered_routes() {
        let dir = std::env::temp_dir().join(format!("bots10-relay-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x55; 32]));
        let relay = BotToolRelay::new(secrets);

        let bot_id = BotId::new("bot-relay-id").unwrap();
        let cred_id = make_cred_id(&bot_id, "sentry");
        relay.register_route(ToolRoute {
            cred_id: cred_id.clone(),
            bot_id: bot_id.clone(),
            tool_id: "sentry".to_owned(),
            kind: RouteKind::McpTool,
            name: "Sentry".to_owned(),
            upstream_url: "https://mcp.sentry.dev/mcp".to_owned(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: Vec::new(),
            secret_ref: None,
            fallback_secret_key: "mcp:sentry".to_owned(),
        });
        let _grant = relay
            .mint_grant_for_creds(&bot_id, vec![cred_id.clone()])
            .unwrap();

        let status = relay.status();
        assert!(status.running);
        let builtin = status
            .connected_tools
            .iter()
            .find(|t| t.id == BUILTIN_KRILL_CRED_ID)
            .expect("built-in krill tool status");
        assert_eq!(builtin.bot_id, None);
        assert_eq!(builtin.tool_id, None);

        let sentry = status
            .connected_tools
            .iter()
            .find(|t| t.id == cred_id)
            .expect("registered sentry tool status");
        assert_eq!(sentry.bot_id.as_ref(), Some(&bot_id));
        assert_eq!(sentry.tool_id.as_deref(), Some("sentry"));

        relay.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unregister_bot_prunes_last_errors_and_tool_counts_for_removed_bot_only() {
        let dir = temp_dir("daemon24-unregister-prune");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x55; 32]));
        let relay = BotToolRelay::new(secrets);

        let bot_a = BotId::new("bot-a").unwrap();
        let bot_b = BotId::new("bot-b").unwrap();
        let cred_a = make_cred_id(&bot_a, "sentry");
        let cred_b = make_cred_id(&bot_b, "sentry");

        for (cred_id, bot_id) in [(&cred_a, &bot_a), (&cred_b, &bot_b)] {
            relay.register_route(ToolRoute {
                cred_id: cred_id.clone(),
                bot_id: bot_id.clone(),
                tool_id: "sentry".to_owned(),
                kind: RouteKind::McpTool,
                name: "Sentry".to_owned(),
                upstream_url: "https://mcp.sentry.dev/mcp".to_owned(),
                auth_kind: BotMcpAuthKind::BearerHeader,
                header_names: Vec::new(),
                secret_ref: None,
                fallback_secret_key: "mcp:sentry".to_owned(),
            });
        }
        {
            let mut st = lock(&relay.state);
            st.last_errors
                .insert(cred_a.clone(), "upstream 502".to_owned());
            st.last_errors
                .insert(cred_b.clone(), "upstream 503".to_owned());
            st.tool_counts.insert(cred_a.clone(), 4);
            st.tool_counts.insert(cred_b.clone(), 7);
        }

        relay.unregister_bot(&bot_a);

        let st = lock(&relay.state);
        assert!(!st.routes.contains_key(&cred_a));
        assert!(!st.last_errors.contains_key(&cred_a));
        assert!(!st.tool_counts.contains_key(&cred_a));
        assert!(st.routes.contains_key(&cred_b));
        assert_eq!(
            st.last_errors.get(&cred_b).map(String::as_str),
            Some("upstream 503")
        );
        assert_eq!(st.tool_counts.get(&cred_b).copied(), Some(7));
        drop(st);

        relay.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn attach_ask_advice_to_mcp_result_attaches_only_when_triggered() {
        let base_item = json!({ "uid": "b#1", "status": "needs_you" }).to_string();

        // Clean ask_owner -> unchanged (no "advice" field).
        let clean = attach_ask_advice_to_mcp_result(
            "ask_owner",
            &json!({ "question": "Deploy v2?", "options": ["Yes", "No"] }),
            base_item.clone(),
        );
        let clean_v: Value = serde_json::from_str(&clean).unwrap();
        assert!(clean_v.get("advice").is_none());

        // Prose choices without options -> attaches prose_choices advice.
        let prose = attach_ask_advice_to_mcp_result(
            "ask_owner",
            &json!({ "question": "Deploy now? Reply **yes** or **no**." }),
            base_item.clone(),
        );
        let prose_v: Value = serde_json::from_str(&prose).unwrap();
        assert_eq!(prose_v["advice"]["code"], "prose_choices");
        assert!(
            prose_v["advice"]["tip"]
                .as_str()
                .unwrap()
                .contains("--option")
        );

        // items_update with --ask missing question mark -> attaches no_question advice.
        let upd = attach_ask_advice_to_mcp_result(
            "items_update",
            &json!({ "item_id": "1", "ask": "Please approve deployment", "options": ["Approve", "Hold"] }),
            base_item.clone(),
        );
        let upd_v: Value = serde_json::from_str(&upd).unwrap();
        assert_eq!(upd_v["advice"]["code"], "no_question");

        // Idempotent: calling twice does not fail or alter existing advice.
        let again = attach_ask_advice_to_mcp_result(
            "items_update",
            &json!({ "item_id": "1", "ask": "Please approve deployment", "options": ["Approve", "Hold"] }),
            upd,
        );
        assert_eq!(serde_json::from_str::<Value>(&again).unwrap(), upd_v);

        // Unrelated tool -> untouched.
        let other = attach_ask_advice_to_mcp_result(
            "memory_get",
            &json!({ "question": "No question mark" }),
            base_item,
        );
        assert!(
            serde_json::from_str::<Value>(&other)
                .unwrap()
                .get("advice")
                .is_none()
        );
    }

    #[test]
    fn d13_sync_bot_routes_reconciles_routes_prunes_metrics_and_strips_live_grants() {
        let dir = temp_dir("d13-sync-routes");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x57; 32]));
        let relay = BotToolRelay::new(Arc::clone(&secrets));
        relay.set_upstream_ssrf_policy(SsrfPolicy::AllowLoopback);

        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let stop_up = Arc::new(AtomicBool::new(false));
        let stop_up_bg = Arc::clone(&stop_up);
        upstream.set_nonblocking(true).unwrap();
        let up_thread = thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !stop_up_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                let Ok((mut sock, _)) = upstream.accept() else {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let mut buf = [0u8; 4096];
                let _n = sock.read(&mut buf).unwrap_or(0);
                let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"ping"}]}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).ok();
            }
        });

        let bot_a_id = BotId::new("bot-sync-a").unwrap();
        let bot_b_id = BotId::new("bot-sync-b").unwrap();
        let mut bot_a = BotConfig::new(bot_a_id.clone(), "SyncA", "claude", 1_000).unwrap();
        bot_a.mcp_tools = vec![
            BotMcpToolConfig {
                id: "alpha".to_owned(),
                name: "Alpha".to_owned(),
                endpoint_url: Some(format!("http://{upstream_addr}/alpha")),
                command: Vec::new(),
                auth_kind: BotMcpAuthKind::None,
                header_names: Vec::new(),
                secret_ref: None,
                enabled: true,
            },
            BotMcpToolConfig {
                id: "beta".to_owned(),
                name: "Beta".to_owned(),
                endpoint_url: Some(format!("http://{upstream_addr}/beta")),
                command: Vec::new(),
                auth_kind: BotMcpAuthKind::None,
                header_names: Vec::new(),
                secret_ref: None,
                enabled: true,
            },
        ];

        // Register an unrelated bot route + metrics to ensure sync_bot_routes isolates by bot_id.
        let cred_b = make_cred_id(&bot_b_id, "other");
        relay.register_route(ToolRoute {
            cred_id: cred_b.clone(),
            bot_id: bot_b_id.clone(),
            tool_id: "other".to_owned(),
            kind: RouteKind::McpTool,
            name: "Other".to_owned(),
            upstream_url: format!("http://{upstream_addr}/other"),
            auth_kind: BotMcpAuthKind::None,
            header_names: Vec::new(),
            secret_ref: None,
            fallback_secret_key: "mcp:other".to_owned(),
        });

        let grant = relay.prepare_launch_for_bot(&bot_a).unwrap().unwrap();
        let cred_alpha = make_cred_id(&bot_a_id, "alpha");
        let cred_beta = make_cred_id(&bot_a_id, "beta");

        {
            let mut st = lock(&relay.state);
            st.last_errors
                .insert(cred_alpha.clone(), "err-a".to_owned());
            st.tool_counts.insert(cred_alpha.clone(), 3);
            st.last_errors.insert(cred_beta.clone(), "err-b".to_owned());
            st.tool_counts.insert(cred_beta.clone(), 5);
            st.last_errors
                .insert(cred_b.clone(), "err-other".to_owned());
            st.tool_counts.insert(cred_b.clone(), 9);
        }

        // Before update, live grant can reach alpha.
        let ok_resp = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_alpha}/mcp", grant.base_url),
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(ok_resp.status, 200);

        // Disable alpha and remove beta from bot_a, then reconcile live relay routes.
        bot_a.mcp_tools[0].enabled = false;
        bot_a.mcp_tools.truncate(1);
        relay.sync_bot_routes(&bot_a);

        // Both routes & metrics are removed for bot_a, live grant stripped, bot_b untouched.
        {
            let st = lock(&relay.state);
            assert!(!st.routes.contains_key(&cred_alpha));
            assert!(!st.routes.contains_key(&cred_beta));
            assert!(!st.last_errors.contains_key(&cred_alpha));
            assert!(!st.tool_counts.contains_key(&cred_alpha));
            assert!(!st.last_errors.contains_key(&cred_beta));
            assert!(!st.tool_counts.contains_key(&cred_beta));
            assert!(st.routes.contains_key(&cred_b));
            assert_eq!(
                st.last_errors.get(&cred_b).map(String::as_str),
                Some("err-other")
            );
            assert_eq!(st.tool_counts.get(&cred_b).copied(), Some(9));
            let live_grant = st.grants.iter().find(|g| g.bot_id == bot_a_id).unwrap();
            assert!(!live_grant.allowed_creds.contains(&cred_alpha));
            assert!(!live_grant.allowed_creds.contains(&cred_beta));
            assert!(live_grant.allowed_creds.contains(BUILTIN_KRILL_CRED_ID));
        }

        // Live session calling disabled alpha must immediately be rejected with 401.
        let denied = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_alpha}/mcp", grant.base_url),
                br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(denied.status, 401);

        let status = relay.status();
        assert!(
            status
                .connected_tools
                .iter()
                .all(|t| t.id != cred_alpha && t.id != cred_beta)
        );

        stop_up.store(true, Ordering::Release);
        up_thread.join().ok();
        relay.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn d35_relay_strips_accept_encoding_records_http_errors_and_counts_sse_tools() {
        let dir = temp_dir("d35-relay-diag");
        let secrets = Arc::new(SecretVault::with_static_key(dir.clone(), [0x58; 32]));
        let relay = BotToolRelay::new(Arc::clone(&secrets));
        relay.set_upstream_ssrf_policy(SsrfPolicy::AllowLoopback);

        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let captured_headers = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_bg = Arc::clone(&captured_headers);
        let up_thread = thread::spawn(move || {
            for idx in 0..3 {
                let (mut sock, _) = upstream.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let raw = String::from_utf8_lossy(buf.get(..n).unwrap_or_default()).into_owned();
                lock(&captured_bg).push(raw);
                let resp = match idx {
                    0 => {
                        let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"t1"},{"name":"t2"}]}}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    1 => {
                        let body = r#"{"error":"unauthorized"}"#;
                        format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    _ => {
                        let sse = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"tools\":[{\"name\":\"a\"},{\"name\":\"b\"},{\"name\":\"c\"}]}}\r\n\r\n";
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        )
                    }
                };
                sock.write_all(resp.as_bytes()).unwrap();
            }
        });

        let bot_id = BotId::new("bot-d35").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "DiagBot", "claude", 1_000).unwrap();
        bot.mcp_tools.push(BotMcpToolConfig {
            id: "diag".to_owned(),
            name: "Diag".to_owned(),
            endpoint_url: Some(format!("http://{upstream_addr}/mcp")),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::None,
            header_names: Vec::new(),
            secret_ref: None,
            enabled: true,
        });
        let grant = relay.prepare_launch_for_bot(&bot).unwrap().unwrap();
        let cred_id = make_cred_id(&bot_id, "diag");

        // 1. Client sends Accept-Encoding: gzip, br -> relay strips it so upstream gets identity.
        let r1 = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_id}/mcp", grant.base_url),
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_header("Accept-Encoding", "gzip, deflate, br")
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(r1.status, 200);
        let st1 = relay.status();
        let tool1 = st1
            .connected_tools
            .iter()
            .find(|t| t.id == cred_id)
            .unwrap();
        assert_eq!(tool1.tool_count, 2);
        assert_eq!(tool1.last_error, None);

        // 2. Upstream returns HTTP 401 -> relay records last_errors instead of clearing it.
        let r2 = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_id}/mcp", grant.base_url),
                br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(r2.status, 401);
        let st2 = relay.status();
        let tool2 = st2
            .connected_tools
            .iter()
            .find(|t| t.id == cred_id)
            .unwrap();
        assert_eq!(tool2.last_error.as_deref(), Some("upstream HTTP 401"));

        // 3. Upstream returns SSE 200 tools/list -> clears last_error and updates tool_count to 3.
        let r3 = http_client::send(
            &HttpRequest::post_json(
                format!("{}/bot-tools/{cred_id}/mcp", grant.base_url),
                br#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(r3.status, 200);
        let st3 = relay.status();
        let tool3 = st3
            .connected_tools
            .iter()
            .find(|t| t.id == cred_id)
            .unwrap();
        assert_eq!(tool3.last_error, None);
        assert_eq!(tool3.tool_count, 3);

        up_thread.join().unwrap();
        let first_req = lock(&captured_headers)[0].to_ascii_lowercase();
        assert!(
            !first_req.contains("gzip") && !first_req.contains("br"),
            "relay must strip client Accept-Encoding upstream: {first_req}"
        );
        assert!(
            first_req.contains("accept-encoding: identity"),
            "upstream should receive Accept-Encoding: identity: {first_req}"
        );

        relay.shutdown();
        fs::remove_dir_all(&dir).ok();
    }
}
