// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! External messaging connectors subsystem (`Telegram` long-polling, `Slack` Socket Mode,
//! `Discord` Gateway v10) built on zero-`tokio` std threads (128 KiB stacks) and `rustls`.
//!
//! Strictly lazy: spawns zero threads and opens zero sockets until at least one unpaused bot
//! enables Telegram, Slack, or Discord with configured credentials.

pub mod discord;
pub mod github;
pub mod linear;
pub mod router;
pub mod slack;
pub mod telegram;
pub mod ws_client;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::hash::{Hash as _, Hasher as _};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::bots::{
    ActsFor, BotAccessRequest, BotConfig, BotConnectorStatus, BotConnectorTestResult,
    BotErrorCategory, BotId, ConnectorHealthState, ExternalConversationLink, ExternalSource,
};
use ring::digest;
use zeroize::Zeroizing;

use crate::bots::connectors::discord::{
    DEFAULT_DISCORD_API_BASE, DiscordSender, spawn_discord_worker,
};
use crate::bots::connectors::github::{DEFAULT_GITHUB_API_BASE, GitHubSender};
use crate::bots::connectors::linear::{DEFAULT_LINEAR_GRAPHQL_URL, LinearSender};
use crate::bots::connectors::router::{ConversationRouter, PlatformSender, TurnFailureKind};
use crate::bots::connectors::slack::{DEFAULT_SLACK_API_BASE, SlackSender, spawn_slack_worker};
use crate::bots::connectors::telegram::{
    DEFAULT_TELEGRAM_API_BASE, TelegramSender, spawn_telegram_worker,
};
pub use crate::bots::http_client;
use crate::session::lock;

/// Normalized inbound message delivered by an external messaging connector to a Krill Bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundExternalMessage {
    pub bot_id: BotId,
    pub source: ExternalSource,
    pub workspace_id: Option<String>,
    pub channel_id: String,
    pub thread_id: Option<String>,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub attachments: Vec<String>,
    pub external_message_id: Option<String>,
    pub acts_for: ActsFor,
}

/// Result of dispatching an inbound external message into a bot session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchOutcome {
    pub link: ExternalConversationLink,
    pub session_id: SessionId,
    pub started_new_session: bool,
}

/// Result of evaluating whether an external sender is authorized to talk to a bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessDecision {
    Allowed,
    Pending(BotAccessRequest),
    Denied(String),
}

/// Outbound reply requested by a bot (explicit `krill bot reply` or turn completion).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundBotReply {
    pub bot_id: BotId,
    pub link_id: Option<String>,
    pub text: String,
    pub files: Vec<String>,
    pub reaction: Option<String>,
}

/// Outcome of attempting to resume a failed or restart-cut external turn (Orca #47233, #47898).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalResumeResult {
    Resumed {
        link: Box<ExternalConversationLink>,
        session_id: SessionId,
        turn_seq: u64,
        queued_count: usize,
    },
    NotFailed,
    BotPaused,
}

/// Callback interface exposed by `daemon-core` (`BotsManager` + `Registry`) for messaging
/// connector workers (`telegram.rs`, `slack.rs`, `discord.rs`).
pub trait ConnectorBridge: Send + Sync {
    /// Routes an authorized inbound external message to the bot's bound session (starting one if needed).
    fn dispatch_external_message(&self, msg: InboundExternalMessage)
    -> io::Result<DispatchOutcome>;

    /// Routes an authorized inbound external message with pre-delivery registration and rollback
    /// hooks so the caller can register its active turn BEFORE async `bot-preamble` delivery runs
    /// and cleanly roll back BEFORE queued turns are drained on synchronous delivery failure.
    fn dispatch_external_message_with_hooks(
        &self,
        msg: InboundExternalMessage,
        on_bound: &mut dyn FnMut(SessionId, Option<u64>),
        _on_rollback: &mut dyn FnMut(SessionId, Option<u64>),
    ) -> io::Result<DispatchOutcome> {
        let outcome = self.dispatch_external_message(msg)?;
        on_bound(outcome.session_id, None);
        Ok(outcome)
    }

    /// Verifies sender allow-lists / approved members, or creates a pending [`BotAccessRequest`].
    fn check_or_request_access(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        sender_id: &str,
        sender_name: &str,
        channel_id: &str,
    ) -> io::Result<AccessDecision>;

    /// Verifies sender access including external workspace/team/guild context.
    fn check_or_request_access_with_workspace(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        workspace_id: Option<&str>,
        sender_id: &str,
        sender_name: &str,
        channel_id: &str,
    ) -> io::Result<AccessDecision> {
        let _ = workspace_id;
        self.check_or_request_access(bot_id, source, sender_id, sender_name, channel_id)
    }

    /// Optional bot home directory path for staging bounded inbound attachments (`<bot_home>/inbox/`).
    fn bot_home_dir(&self, _bot_id: &BotId) -> Option<PathBuf> {
        None
    }

    /// Optional persistent directory root (`bots_root`) for connector cursor/offset persistence.
    fn connector_state_root(&self) -> Option<PathBuf> {
        None
    }

    /// Resolves a secret from `SecretVault` (checking `explicit_ref` then `<bot_id>:<fallback_key>`).
    fn resolve_secret(
        &self,
        bot_id: &BotId,
        explicit_ref: Option<&str>,
        fallback_key: &str,
    ) -> io::Result<Option<Zeroizing<String>>>;

    /// Looks up or creates a persistent [`ExternalConversationLink`] for `(bot, source, channel, thread)`.
    fn lookup_or_create_link(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        workspace_id: Option<&str>,
        channel_id: &str,
        thread_id: Option<&str>,
        acts_for: ActsFor,
    ) -> io::Result<ExternalConversationLink>;

    /// Resolves a pending orchestration decision gate from an external quick-reply / button action.
    fn reply_orchestration_gate(
        &self,
        gate_id: &str,
        decision: &str,
        rationale: Option<String>,
        resolved_by: &str,
    ) -> io::Result<()>;

    /// Returns the `origin_link_id` persisted for `item_uid`, if any (used to fence external
    /// quick-reply question card callbacks to the originating thread).
    fn get_item_origin_link(&self, _item_uid: &str) -> io::Result<Option<String>> {
        Ok(None)
    }

    /// Answers a bot item from an authorized external interactive button click (idempotent via `request_id`).
    fn answer_bot_item(
        &self,
        _item_id: &str,
        _option_index: u32,
        _decision_id: Option<&str>,
        _request_id: &str,
    ) -> io::Result<krill_proto::bots::BotItem> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "external item answers are not supported by this bridge",
        ))
    }

    /// Updates the live connector health snapshot surfaced by `BotRpcRequest::ConnectorStatus`.
    fn update_connector_status(&self, status: BotConnectorStatus);

    /// Returns the current [`BotConfig`] snapshot for `bot_id`, if present.
    fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig>;

    /// Lists all configured bots.
    fn list_bots(&self) -> Vec<BotConfig>;

    /// Looks up a persistent [`ExternalConversationLink`] by ID (used by interactive Resume
    /// ownership checks and restart-cut recovery).
    fn get_link(&self, _link_id: &str) -> io::Result<Option<ExternalConversationLink>> {
        Ok(None)
    }

    /// Lists persisted [`ExternalConversationLink`] records (optionally scoped to `bot_id`),
    /// used to seed participated thread membership across restarts and resolve Discord threads
    /// on transient REST lookup failures.
    fn list_links(&self, _bot_id: Option<&BotId>) -> io::Result<Vec<ExternalConversationLink>> {
        Ok(Vec::new())
    }

    /// Retries a failed or restart-interrupted bot turn on `link_id` (fenced by `turn_seq`) and
    /// preserves any queued messages behind it so they drain automatically (Orca #47233, #47898).
    fn resume_failed_external_turn(
        &self,
        _bot_id: &BotId,
        _link_id: &str,
        _turn_seq: u64,
        _sender_id: &str,
        _sender_name: &str,
    ) -> io::Result<ExternalResumeResult> {
        Ok(ExternalResumeResult::NotFailed)
    }

    /// Hooked variant of [`Self::resume_failed_external_turn`] invoking `on_bound` BEFORE PTY
    /// delivery or `bot-preamble` spawn and `on_rollback` on delivery failure so active turn
    /// registration never races fast hooks or fast failures.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors resume_failed_external_turn plus pre-delivery registration hooks"
    )]
    fn resume_failed_external_turn_with_hooks(
        &self,
        bot_id: &BotId,
        link_id: &str,
        turn_seq: u64,
        sender_id: &str,
        sender_name: &str,
        on_bound: &mut dyn FnMut(SessionId, Option<u64>),
        _on_rollback: &mut dyn FnMut(SessionId, Option<u64>),
    ) -> io::Result<ExternalResumeResult> {
        let res =
            self.resume_failed_external_turn(bot_id, link_id, turn_seq, sender_id, sender_name)?;
        if let ExternalResumeResult::Resumed {
            session_id,
            turn_seq: resumed_seq,
            ..
        } = &res
        {
            on_bound(*session_id, (*resumed_seq > 0).then_some(*resumed_seq));
        }
        Ok(res)
    }
}

/// Configurable API base URLs for messaging & tracker connectors (overridable for mock tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorEndpoints {
    pub telegram: String,
    pub slack: String,
    pub discord: String,
    pub github: String,
    pub linear: String,
}

impl Default for ConnectorEndpoints {
    fn default() -> Self {
        Self {
            telegram: DEFAULT_TELEGRAM_API_BASE.to_owned(),
            slack: DEFAULT_SLACK_API_BASE.to_owned(),
            discord: DEFAULT_DISCORD_API_BASE.to_owned(),
            github: DEFAULT_GITHUB_API_BASE.to_owned(),
            linear: DEFAULT_LINEAR_GRAPHQL_URL.to_owned(),
        }
    }
}

/// Determines outbound SSRF policy for a connector HTTP/WS API base URL.
pub(crate) fn policy_for_api_base(api_base: &str) -> http_client::SsrfPolicy {
    if cfg!(test)
        && (api_base.starts_with("http://127.0.0.1")
            || api_base.starts_with("http://localhost")
            || api_base.starts_with("http://[::1]")
            || api_base.starts_with("ws://127.0.0.1")
            || api_base.starts_with("ws://localhost")
            || api_base.starts_with("ws://[::1]"))
    {
        http_client::SsrfPolicy::AllowLoopback
    } else {
        http_client::SsrfPolicy::StrictExternal
    }
}

const WORKER_JOIN_TIMEOUT: Duration = Duration::from_secs(3);
const INBOUND_DISPATCH_MAX_WORKERS: usize = 4;
const INBOUND_DISPATCH_MAX_QUEUED: usize = 128;
const INBOUND_DISPATCH_STACK_SIZE: usize = 256 * 1024;
pub(crate) const INBOUND_DISPATCH_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// RAII registration of an in-flight TCP socket slot on [`StopFlag`] so concurrent HTTP/WS
/// calls are all cancelled immediately on stop without clobbering each other's cancel slots.
pub(crate) struct StopSocketSlot {
    stop: Arc<StopFlag>,
    slot: http_client::RequestCancelSlot,
}

impl StopSocketSlot {
    pub(crate) fn slot(&self) -> &http_client::RequestCancelSlot {
        &self.slot
    }
}

impl Drop for StopSocketSlot {
    fn drop(&mut self) {
        let mut list = lock(&self.stop.extra_sockets);
        list.retain(|s| !Arc::ptr_eq(s, &self.slot));
    }
}

/// Condvar-backed cooperative stop signal waking backoff sleeps AND aborting blocking polls/HTTP/WS.
#[derive(Debug, Default)]
pub(crate) struct StopFlag {
    stopped: Mutex<bool>,
    changed: Condvar,
    fatal: AtomicBool,
    cancel_flag: Arc<AtomicBool>,
    active_socket: http_client::RequestCancelSlot,
    extra_sockets: Mutex<Vec<http_client::RequestCancelSlot>>,
}

impl StopFlag {
    pub(crate) fn is_stopped(&self) -> bool {
        *lock(&self.stopped)
    }

    pub(crate) fn mark_fatal(&self) {
        self.fatal.store(true, Ordering::Release);
    }

    pub(crate) fn is_fatal(&self) -> bool {
        self.fatal.load(Ordering::Acquire)
    }

    pub(crate) fn cancel_flag(&self) -> &Arc<AtomicBool> {
        &self.cancel_flag
    }

    pub(crate) fn cancel_slot(&self) -> &http_client::RequestCancelSlot {
        &self.active_socket
    }

    pub(crate) fn register_socket_slot(self: &Arc<Self>) -> StopSocketSlot {
        let slot: http_client::RequestCancelSlot = Arc::new(Mutex::new(None));
        {
            lock(&self.extra_sockets).push(Arc::clone(&slot));
        }
        if self.is_stopped() {
            http_client::cancel_active_request(&slot);
        }
        StopSocketSlot {
            stop: Arc::clone(self),
            slot,
        }
    }

    pub(crate) fn signal(&self) {
        self.cancel_flag.store(true, Ordering::Release);
        *lock(&self.stopped) = true;
        self.changed.notify_all();
        http_client::cancel_active_request(&self.active_socket);
        let slots: Vec<http_client::RequestCancelSlot> = lock(&self.extra_sockets).clone();
        for slot in slots {
            http_client::cancel_active_request(&slot);
        }
    }

    pub(crate) fn wait(&self, delay: Duration) -> bool {
        let guard = lock(&self.stopped);
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, delay, |stopped| !*stopped)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

/// Condvar signal set by a worker thread's RAII guard upon exit (normal or panic) so callers
/// can perform bounded joins without ever blocking `reload_lock` indefinitely.
#[derive(Debug, Default)]
pub(crate) struct WorkerDoneSignal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl WorkerDoneSignal {
    pub(crate) fn mark_done(&self) {
        *lock(&self.done) = true;
        self.cv.notify_all();
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> bool {
        let guard = lock(&self.done);
        if *guard {
            return true;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return false;
        }
        let (guard, _) = self
            .cv
            .wait_timeout_while(guard, rem, |done| !*done)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

pub(crate) struct WorkerDoneGuard(Arc<WorkerDoneSignal>);

impl WorkerDoneGuard {
    pub(crate) fn new(signal: Arc<WorkerDoneSignal>) -> Self {
        Self(signal)
    }
}

impl Drop for WorkerDoneGuard {
    fn drop(&mut self) {
        self.0.mark_done();
    }
}

type InboundJob = Box<dyn FnOnce() + Send + 'static>;

struct DispatcherState {
    pending: VecDeque<(String, InboundJob)>,
    in_flight_keys: BTreeSet<String>,
    active_workers: usize,
    closed: bool,
}

/// Strictly-lazy bounded executor offloading inbound message & interaction dispatch from
/// WS/polling loops while preserving per-conversation FIFO ordering and isolating panics.
pub(crate) struct InboundDispatcher {
    state: Arc<Mutex<DispatcherState>>,
    idle_cv: Arc<Condvar>,
    max_workers: usize,
    max_queued: usize,
    thread_prefix: String,
}

impl InboundDispatcher {
    pub(crate) fn new(thread_prefix: impl Into<String>) -> Self {
        Self {
            state: Arc::new(Mutex::new(DispatcherState {
                pending: VecDeque::new(),
                in_flight_keys: BTreeSet::new(),
                active_workers: 0,
                closed: false,
            })),
            idle_cv: Arc::new(Condvar::new()),
            max_workers: INBOUND_DISPATCH_MAX_WORKERS,
            max_queued: INBOUND_DISPATCH_MAX_QUEUED,
            thread_prefix: thread_prefix.into(),
        }
    }

    /// Enqueues `job` under conversation `key` (FIFO per key, parallel across distinct keys).
    /// Returns `false` if the dispatcher is closed or its bounded queue is full.
    pub(crate) fn submit<F>(&self, key: String, job: F) -> bool
    where
        F: FnOnce() + Send + 'static,
    {
        let spawn_needed = {
            let mut st = lock(&self.state);
            if st.closed || st.pending.len() >= self.max_queued {
                return false;
            }
            let runnable = !st.in_flight_keys.contains(&key);
            st.pending.push_back((key, Box::new(job)));
            if runnable && st.active_workers < self.max_workers {
                st.active_workers = st.active_workers.saturating_add(1);
                true
            } else {
                false
            }
        };

        if spawn_needed {
            let state = Arc::clone(&self.state);
            let idle_cv = Arc::clone(&self.idle_cv);
            let prefix = self.thread_prefix.clone();
            let thread_name = format!("{prefix}-disp");
            let spawned = thread::Builder::new()
                .name(thread_name)
                .stack_size(INBOUND_DISPATCH_STACK_SIZE)
                .spawn(move || {
                    run_inbound_dispatcher_worker(&state, &idle_cv, &prefix);
                });
            if spawned.is_err() {
                // Thread spawn failed (e.g. OS resource cap): keep invariant intact and run inline
                // only if no other worker thread is alive to drain the queue.
                let run_inline = {
                    let mut st = lock(&self.state);
                    st.active_workers = st.active_workers.saturating_sub(1);
                    if st.active_workers == 0 {
                        st.active_workers = 1;
                        true
                    } else {
                        false
                    }
                };
                if run_inline {
                    run_inbound_dispatcher_worker(&self.state, &self.idle_cv, &self.thread_prefix);
                }
            }
        }
        true
    }

    /// Rejects new jobs, drops unstarted queued jobs, and waits up to `timeout` for active jobs.
    pub(crate) fn shutdown_and_drain(&self, timeout: Duration) {
        let mut st = lock(&self.state);
        st.closed = true;
        st.pending.clear();
        if st.active_workers == 0 || timeout.is_zero() {
            return;
        }
        let (_guard, _) = self
            .idle_cv
            .wait_timeout_while(st, timeout, |s| s.active_workers > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

fn run_inbound_dispatcher_worker(
    state: &Arc<Mutex<DispatcherState>>,
    idle_cv: &Arc<Condvar>,
    prefix: &str,
) {
    struct ActiveWorkerGuard {
        state: Arc<Mutex<DispatcherState>>,
        idle_cv: Arc<Condvar>,
        released: bool,
    }
    impl Drop for ActiveWorkerGuard {
        fn drop(&mut self) {
            if self.released {
                return;
            }
            let mut st = lock(&self.state);
            st.active_workers = st.active_workers.saturating_sub(1);
            if st.active_workers == 0 {
                self.idle_cv.notify_all();
            }
        }
    }

    let mut guard = ActiveWorkerGuard {
        state: Arc::clone(state),
        idle_cv: Arc::clone(idle_cv),
        released: false,
    };
    loop {
        let next = {
            let mut st = lock(state);
            let idx = st
                .pending
                .iter()
                .position(|(k, _)| !st.in_flight_keys.contains(k));
            let claimed = idx.and_then(|i| st.pending.remove(i)).map(|(key, job)| {
                st.in_flight_keys.insert(key.clone());
                (key, job)
            });
            if claimed.is_none() {
                // Decrement `active_workers` atomically under `state` before releasing the lock
                // so a concurrent `submit` can never observe a stale `active_workers == max_workers`
                // and leave a pending job stranded with zero running workers.
                st.active_workers = st.active_workers.saturating_sub(1);
                if st.active_workers == 0 {
                    idle_cv.notify_all();
                }
                guard.released = true;
            }
            claimed
        };
        let Some((key, job)) = next else {
            break;
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        if outcome.is_err() {
            tracing::warn!(
                dispatcher = prefix,
                conversation = key.as_str(),
                "inbound connector dispatch panicked; isolated"
            );
        }
        lock(state).in_flight_keys.remove(&key);
    }
}

struct WorkerHandle {
    fingerprint: u64,
    stop: Arc<StopFlag>,
    done: Arc<WorkerDoneSignal>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.stop.signal();
        }
    }
}

fn join_workers_bounded(handles: Vec<WorkerHandle>, total_timeout: Duration) {
    if handles.is_empty() {
        return;
    }
    let deadline = Instant::now() + total_timeout;
    for mut handle in handles {
        handle.stop.signal();
        if let Some(jh) = handle.handle.take() {
            if jh.is_finished() || handle.done.wait_until(deadline) {
                jh.join().ok();
            } else {
                tracing::warn!(
                    "connector worker did not exit within {:?}; detaching after stop signal",
                    total_timeout
                );
            }
        }
    }
}

/// Lifecycle coordinator for local-first Telegram, Slack Socket Mode, and Discord Gateway workers.
pub struct ConnectorManager {
    bridge: Arc<dyn ConnectorBridge>,
    endpoints: ConnectorEndpoints,
    router: Arc<ConversationRouter>,
    reload_lock: Mutex<()>,
    workers: Mutex<BTreeMap<(BotId, ExternalSource), WorkerHandle>>,
    statuses: Mutex<BTreeMap<(BotId, ExternalSource), BotConnectorStatus>>,
}

impl fmt::Debug for ConnectorManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let worker_count = self.workers.lock().map_or(0, |w| w.len());
        let status_count = self.statuses.lock().map_or(0, |s| s.len());
        f.debug_struct("ConnectorManager")
            .field("active_workers", &worker_count)
            .field("tracked_statuses", &status_count)
            .finish_non_exhaustive()
    }
}

impl Drop for ConnectorManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl ConnectorManager {
    /// Creates a strictly lazy manager. Spawns zero threads and opens zero sockets until `reload`
    /// finds enabled chat connectors with credentials.
    #[must_use]
    pub fn new(bridge: Arc<dyn ConnectorBridge>) -> Self {
        Self::with_endpoints(bridge, ConnectorEndpoints::default())
    }

    /// Creates a manager with custom connector API endpoints (for loopback mock server tests).
    #[must_use]
    pub fn with_endpoints(bridge: Arc<dyn ConnectorBridge>, endpoints: ConnectorEndpoints) -> Self {
        let router = Arc::new(ConversationRouter::new(Arc::clone(&bridge)));
        Self {
            bridge,
            endpoints,
            router,
            reload_lock: Mutex::new(()),
            workers: Mutex::new(BTreeMap::new()),
            statuses: Mutex::new(BTreeMap::new()),
        }
    }

    /// Access to the underlying [`ConversationRouter`] (useful for tests and diagnostics).
    #[must_use]
    pub fn router(&self) -> &Arc<ConversationRouter> {
        &self.router
    }

    /// Reconciles messaging connector workers (`Telegram`, `Slack`, `Discord`) for `bot_id` (or all bots).
    #[expect(
        clippy::unnecessary_wraps,
        reason = "preserves ConnectorManager::reload fallible API contract for callers"
    )]
    pub fn reload(&self, bot_id: Option<&BotId>) -> io::Result<()> {
        let reload_guard = lock(&self.reload_lock);
        let bots: Vec<BotConfig> = match bot_id {
            Some(id) => self.bridge.get_bot_config(id).into_iter().collect(),
            None => self.bridge.list_bots(),
        };
        let active_bot_ids: Option<BTreeSet<BotId>> = bot_id
            .is_none()
            .then(|| bots.iter().map(|b| b.id.clone()).collect());
        let target_bot_deleted = bot_id.is_some() && bots.is_empty();

        let mut desired: BTreeMap<(BotId, ExternalSource), DesiredWorker> = BTreeMap::new();
        let mut missing_secret_statuses: Vec<BotConnectorStatus> = Vec::new();
        let mut enabled_keys: BTreeSet<(BotId, ExternalSource)> = BTreeSet::new();

        for bot in bots {
            if bot.paused {
                self.router
                    .unregister_sender(&bot.id, ExternalSource::GitHub);
                self.router
                    .unregister_sender(&bot.id, ExternalSource::Linear);
                continue;
            }
            if bot.connectors.github.enabled {
                if let Ok(Some(tok)) = resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.github.token_secret_ref.as_deref(),
                    "github_token",
                    "github",
                ) {
                    let sender = Arc::new(GitHubSender::new(&self.endpoints.github, tok));
                    self.router.register_sender(
                        bot.id.clone(),
                        ExternalSource::GitHub,
                        sender as Arc<dyn PlatformSender>,
                    );
                } else if bot.connectors.github.use_gh_cli {
                    let sender = Arc::new(GitHubSender::new_with_gh_cli(&self.endpoints.github));
                    self.router.register_sender(
                        bot.id.clone(),
                        ExternalSource::GitHub,
                        sender as Arc<dyn PlatformSender>,
                    );
                } else {
                    self.router
                        .unregister_sender(&bot.id, ExternalSource::GitHub);
                }
            } else {
                self.router
                    .unregister_sender(&bot.id, ExternalSource::GitHub);
            }
            if bot.connectors.linear.enabled {
                if let Ok(Some(key)) = resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.linear.api_key_secret_ref.as_deref(),
                    "linear_api_key",
                    "linear",
                ) {
                    let sender = Arc::new(LinearSender::new(&self.endpoints.linear, key));
                    self.router.register_sender(
                        bot.id.clone(),
                        ExternalSource::Linear,
                        sender as Arc<dyn PlatformSender>,
                    );
                } else {
                    self.router
                        .unregister_sender(&bot.id, ExternalSource::Linear);
                }
            } else {
                self.router
                    .unregister_sender(&bot.id, ExternalSource::Linear);
            }
            if bot.connectors.telegram.enabled {
                let key = (bot.id.clone(), ExternalSource::Telegram);
                enabled_keys.insert(key.clone());
                match resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.telegram.secret_ref.as_deref(),
                    "telegram",
                    "telegram_token",
                ) {
                    Ok(Some(token)) => {
                        let fp = hash_telegram(&bot, token.as_str());
                        desired.insert(
                            key,
                            DesiredWorker::Telegram {
                                bot: bot.clone(),
                                token,
                                fp,
                            },
                        );
                    }
                    Ok(None) => {
                        missing_secret_statuses.push(not_set_up_status(
                            &bot.id,
                            ExternalSource::Telegram,
                            "Missing Telegram bot token in secret vault",
                        ));
                    }
                    Err(err) => {
                        missing_secret_statuses.push(not_set_up_status(
                            &bot.id,
                            ExternalSource::Telegram,
                            &format!("Failed reading Telegram secret: {}", err.kind()),
                        ));
                    }
                }
            }
            if bot.connectors.slack.enabled {
                let key = (bot.id.clone(), ExternalSource::Slack);
                enabled_keys.insert(key.clone());
                let app_res = resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.slack.app_token_secret_ref.as_deref(),
                    "slack-app",
                    "slack_app_token",
                );
                let bot_res = resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.slack.bot_token_secret_ref.as_deref(),
                    "slack-bot",
                    "slack_bot_token",
                );
                match (app_res, bot_res) {
                    (Ok(Some(app_token)), Ok(Some(bot_token))) => {
                        let fp = hash_slack(&bot, app_token.as_str(), bot_token.as_str());
                        desired.insert(
                            key,
                            DesiredWorker::Slack {
                                bot: bot.clone(),
                                app_token,
                                bot_token,
                                fp,
                            },
                        );
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        missing_secret_statuses.push(not_set_up_status(
                            &bot.id,
                            ExternalSource::Slack,
                            &format!("Failed reading Slack secret: {}", err.kind()),
                        ));
                    }
                    _ => {
                        missing_secret_statuses.push(not_set_up_status(
                            &bot.id,
                            ExternalSource::Slack,
                            "Missing Slack app (xapp-) or bot (xoxb-) token in secret vault",
                        ));
                    }
                }
            }
            if bot.connectors.discord.enabled {
                let key = (bot.id.clone(), ExternalSource::Discord);
                enabled_keys.insert(key.clone());
                match resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.discord.bot_token_secret_ref.as_deref(),
                    "discord",
                    "discord_token",
                ) {
                    Ok(Some(token)) => {
                        let fp = hash_discord(&bot, token.as_str());
                        desired.insert(
                            key,
                            DesiredWorker::Discord {
                                bot: bot.clone(),
                                token,
                                fp,
                            },
                        );
                    }
                    Ok(None) => {
                        missing_secret_statuses.push(not_set_up_status(
                            &bot.id,
                            ExternalSource::Discord,
                            "Missing Discord bot token in secret vault",
                        ));
                    }
                    Err(err) => {
                        missing_secret_statuses.push(not_set_up_status(
                            &bot.id,
                            ExternalSource::Discord,
                            &format!("Failed reading Discord secret: {}", err.kind()),
                        ));
                    }
                }
            }
        }

        // Stop workers in scope that are no longer desired, changed config/secrets, or finished
        // (respawning crashed/non-fatal finished workers on `reload(None)` while avoiding infinite
        // retry loops on unchanged fatal auth/intent closes unless explicitly per-bot reloaded).
        let mut replaced_to_stop: Vec<WorkerHandle> = Vec::new();
        let mut removed_to_stop: Vec<WorkerHandle> = Vec::new();
        {
            let mut workers = lock(&self.workers);
            let stale_keys: Vec<(BotId, ExternalSource)> = workers
                .iter()
                .filter(|(key, handle)| {
                    if let Some(target_id) = bot_id
                        && &key.0 != target_id
                    {
                        return false;
                    }
                    let desired_matches = desired
                        .get(key)
                        .is_some_and(|spec| spec.fingerprint() == handle.fingerprint);
                    let finished = handle.handle.as_ref().is_some_and(JoinHandle::is_finished);
                    if finished {
                        if !handle.stop.is_fatal() {
                            return true;
                        }
                        return bot_id.is_some() || !desired_matches;
                    }
                    !desired_matches
                })
                .map(|(k, _)| k.clone())
                .collect();

            for key in stale_keys {
                if let Some(handle) = workers.remove(&key) {
                    handle.stop.signal();
                    if desired.contains_key(&key) {
                        replaced_to_stop.push(handle);
                    } else {
                        removed_to_stop.push(handle);
                    }
                }
                self.router.unregister_sender(&key.0, key.1);
            }
        }

        // Join workers being replaced before spawning replacements (bounded so reload_lock cannot
        // wedge forever if a worker is stuck in kernel DNS).
        join_workers_bounded(replaced_to_stop, WORKER_JOIN_TIMEOUT);

        // Prune stateless senders (e.g. GitHub/Linear) for deleted bots so decrypted tokens never leak.
        if let Some(ref active_ids) = active_bot_ids {
            self.router.prune_senders_not_in(active_ids);
        } else if target_bot_deleted && let Some(deleted_id) = bot_id {
            self.router.unregister_all_for_bot(deleted_id);
            telegram::prune_bot_state(self.bridge.connector_state_root().as_deref(), deleted_id);
        }

        // Remove status rows for disabled/removed connectors in scope.
        {
            let mut st = lock(&self.statuses);
            st.retain(|key, _| {
                if let Some(target_id) = bot_id
                    && &key.0 != target_id
                {
                    return true;
                }
                enabled_keys.contains(key)
            });
            for missing in missing_secret_statuses {
                st.insert((missing.bot_id.clone(), missing.source), missing);
            }
        }

        // Start any newly desired workers that are not already running.
        for (key, spec) in desired {
            let already_running = lock(&self.workers).contains_key(&key);
            if already_running {
                continue;
            }
            let stop = Arc::new(StopFlag::default());
            let done = Arc::new(WorkerDoneSignal::default());
            let fp = spec.fingerprint();
            let (source, handle_res) = match spec {
                DesiredWorker::Telegram { bot, token, .. } => {
                    let sender = Arc::new(
                        TelegramSender::new(&self.endpoints.telegram, token)
                            .with_stop(Arc::clone(&stop)),
                    );
                    self.router.register_sender(
                        bot.id.clone(),
                        ExternalSource::Telegram,
                        Arc::clone(&sender) as Arc<dyn PlatformSender>,
                    );
                    self.update_status(connecting_status(&bot.id, ExternalSource::Telegram));
                    let res = spawn_telegram_worker(
                        bot,
                        sender,
                        Arc::clone(&self.bridge),
                        Arc::clone(&self.router),
                        Arc::clone(&stop),
                        Arc::clone(&done),
                    );
                    (ExternalSource::Telegram, res)
                }
                DesiredWorker::Slack {
                    bot,
                    app_token,
                    bot_token,
                    ..
                } => {
                    let sender = Arc::new(
                        SlackSender::new(&self.endpoints.slack, bot_token)
                            .with_stop(Arc::clone(&stop)),
                    );
                    self.router.register_sender(
                        bot.id.clone(),
                        ExternalSource::Slack,
                        Arc::clone(&sender) as Arc<dyn PlatformSender>,
                    );
                    self.update_status(connecting_status(&bot.id, ExternalSource::Slack));
                    let res = spawn_slack_worker(
                        bot,
                        app_token,
                        sender,
                        Arc::clone(&self.bridge),
                        Arc::clone(&self.router),
                        Arc::clone(&stop),
                        Arc::clone(&done),
                    );
                    (ExternalSource::Slack, res)
                }
                DesiredWorker::Discord { bot, token, .. } => {
                    let sender = Arc::new(
                        DiscordSender::new(&self.endpoints.discord, token.clone())
                            .with_stop(Arc::clone(&stop)),
                    );
                    self.router.register_sender(
                        bot.id.clone(),
                        ExternalSource::Discord,
                        Arc::clone(&sender) as Arc<dyn PlatformSender>,
                    );
                    self.update_status(connecting_status(&bot.id, ExternalSource::Discord));
                    let res = spawn_discord_worker(
                        bot,
                        token,
                        sender,
                        Arc::clone(&self.bridge),
                        Arc::clone(&self.router),
                        Arc::clone(&stop),
                        Arc::clone(&done),
                    );
                    (ExternalSource::Discord, res)
                }
            };

            if let Ok(jh) = handle_res {
                let replaced = lock(&self.workers).insert(
                    key,
                    WorkerHandle {
                        fingerprint: fp,
                        stop,
                        done,
                        handle: Some(jh),
                    },
                );
                if let Some(old) = replaced {
                    removed_to_stop.push(old);
                }
            } else {
                self.router.unregister_sender(&key.0, source);
                self.update_status(BotConnectorStatus {
                    bot_id: key.0,
                    source,
                    enabled: true,
                    connected: false,
                    state: ConnectorHealthState::Error,
                    account_label: None,
                    last_sync_ms: None,
                    last_error: Some("failed to spawn connector worker thread".to_owned()),
                    error_category: Some(BotErrorCategory::AgentError),
                });
            }
        }

        // Release `reload_lock` BEFORE waiting on purely-removed workers.
        drop(reload_guard);
        join_workers_bounded(removed_to_stop, WORKER_JOIN_TIMEOUT);

        Ok(())
    }

    /// Detects any connector worker threads that finished or panicked without a fatal auth/intent
    /// error and respawns them cleanly. Fast-paths to zero IO when all workers are healthy.
    pub fn respawn_finished_workers(&self) -> io::Result<usize> {
        let finished_keys: Vec<(BotId, ExternalSource)> = {
            let workers = lock(&self.workers);
            workers
                .iter()
                .filter(|(_, h)| {
                    h.handle.as_ref().is_some_and(JoinHandle::is_finished) && !h.stop.is_fatal()
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        if finished_keys.is_empty() {
            return Ok(0);
        }
        let bots_to_reload: BTreeSet<BotId> =
            finished_keys.iter().map(|(id, _)| id.clone()).collect();
        for bot_id in &bots_to_reload {
            self.reload(Some(bot_id))?;
        }
        let workers = lock(&self.workers);
        let respawned = finished_keys
            .iter()
            .filter(|key| {
                workers
                    .get(*key)
                    .is_some_and(|h| !h.handle.as_ref().is_some_and(JoinHandle::is_finished))
            })
            .count();
        Ok(respawned)
    }

    /// Prunes persisted connector cursor/offset state for a deleted `bot_id`.
    pub fn prune_bot_state(&self, bot_id: &BotId) {
        telegram::prune_bot_state(self.bridge.connector_state_root().as_deref(), bot_id);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn insert_finished_worker_for_test(
        &self,
        bot_id: BotId,
        source: ExternalSource,
        fatal: bool,
    ) {
        let stop = Arc::new(StopFlag::default());
        if fatal {
            stop.mark_fatal();
        }
        let done = Arc::new(WorkerDoneSignal::default());
        done.mark_done();
        let jh = std::thread::spawn(|| {});
        while !jh.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        lock(&self.workers).insert(
            (bot_id, source),
            WorkerHandle {
                fingerprint: 0,
                stop,
                done,
                handle: Some(jh),
            },
        );
    }

    #[cfg(all(test, unix))]
    pub(crate) fn has_live_worker_for_test(&self, bot_id: &BotId, source: ExternalSource) -> bool {
        lock(&self.workers)
            .get(&(bot_id.clone(), source))
            .and_then(|h| h.handle.as_ref())
            .is_some_and(|jh| !jh.is_finished())
    }

    /// Returns current messaging connector statuses, optionally filtered by `bot_id`.
    #[must_use]
    pub fn statuses(&self, bot_id: Option<&BotId>) -> Vec<BotConnectorStatus> {
        let map = lock(&self.statuses);
        map.values()
            .filter(|s| bot_id.is_none_or(|id| &s.bot_id == id))
            .cloned()
            .collect()
    }

    /// Records a status update reported by a connector worker.
    pub fn update_status(&self, status: BotConnectorStatus) {
        let key = (status.bot_id.clone(), status.source);
        lock(&self.statuses).insert(key, status);
    }

    /// Posts an explicit bot reply back to an external conversation link.
    pub fn post_reply(
        &self,
        link: Option<&ExternalConversationLink>,
        reply: &OutboundBotReply,
    ) -> io::Result<Option<String>> {
        self.router.post_reply(link, reply)
    }

    /// Posts a Block Kit interactive card (e.g. Slack origin question card) to `link`.
    pub fn send_item_question_card(
        &self,
        link: &ExternalConversationLink,
        text: &str,
        blocks: &serde_json::Value,
    ) -> io::Result<String> {
        self.router.send_blocks_to_link(link, text, blocks)
    }

    /// Updates an existing Block Kit card message on `link` in place.
    pub fn update_item_question_card(
        &self,
        link: &ExternalConversationLink,
        message_ts: &str,
        text: &str,
        blocks: &serde_json::Value,
    ) -> io::Result<()> {
        self.router
            .edit_blocks_on_link(link, message_ts, text, blocks)
    }

    /// Receives live tool/activity updates from a bot turn (3s-throttled in-place status edit).
    pub fn on_turn_activity(&self, bot_id: &BotId, session_id: SessionId, activity: &str) {
        self.router.on_turn_activity(bot_id, session_id, activity);
    }

    /// Sequence-correlated variant of [`Self::on_turn_activity`] so non-connector turns never
    /// leak status edits into queued external chats.
    pub fn on_turn_activity_seq(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        activity: &str,
    ) {
        self.router
            .on_turn_activity_seq(bot_id, session_id, turn_seq, activity);
    }

    /// Runs an on-demand live connectivity test (`TestConnector`) for `(bot, source)`.
    pub fn test_connector(
        &self,
        bot: &BotConfig,
        source: ExternalSource,
    ) -> BotConnectorTestResult {
        let endpoints = &self.endpoints;
        match source {
            ExternalSource::Telegram => {
                let tok = match resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.telegram.secret_ref.as_deref(),
                    "telegram",
                    "telegram_token",
                ) {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: "Missing Telegram bot token in secret vault".to_owned(),
                        };
                    }
                    Err(err) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: format!("Failed reading Telegram secret: {}", err.kind()),
                        };
                    }
                };
                TelegramSender::new(&endpoints.telegram, tok).test_connection()
            }
            ExternalSource::Slack => {
                let bot_tok = match resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.slack.bot_token_secret_ref.as_deref(),
                    "slack-bot",
                    "slack_bot_token",
                ) {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: "Missing Slack bot token (xoxb-) in secret vault".to_owned(),
                        };
                    }
                    Err(err) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: format!("Failed reading Slack secret: {}", err.kind()),
                        };
                    }
                };
                let app_tok = match resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.slack.app_token_secret_ref.as_deref(),
                    "slack-app",
                    "slack_app_token",
                ) {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: "Missing Slack app token (xapp-) in secret vault".to_owned(),
                        };
                    }
                    Err(err) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: format!("Failed reading Slack app secret: {}", err.kind()),
                        };
                    }
                };
                SlackSender::new(&endpoints.slack, bot_tok)
                    .test_connection_with_app_token(app_tok.as_str())
            }
            ExternalSource::Discord => {
                let tok = match resolve_with_fallback(
                    self.bridge.as_ref(),
                    &bot.id,
                    bot.connectors.discord.bot_token_secret_ref.as_deref(),
                    "discord",
                    "discord_token",
                ) {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: "Missing Discord bot token in secret vault".to_owned(),
                        };
                    }
                    Err(err) => {
                        return BotConnectorTestResult {
                            source,
                            ok: false,
                            account_label: None,
                            detail: format!("Failed reading Discord secret: {}", err.kind()),
                        };
                    }
                };
                DiscordSender::new(&endpoints.discord, tok).test_connection()
            }
            other => BotConnectorTestResult {
                source: other,
                ok: false,
                account_label: None,
                detail: "handled by connector subsystem".to_owned(),
            },
        }
    }

    /// Notifies a newly approved sender and replays their held blocked message once.
    pub fn on_access_approved(&self, req: &BotAccessRequest) {
        self.router.on_access_approved(req);
    }

    /// Discards any held inbound message associated with a denied access request.
    pub fn discard_held_message(&self, token: &str) {
        self.router.discard_held_message(token);
    }

    /// Receives turn-completion notifications with the extracted final reply text (if not quiet).
    pub fn on_turn_complete(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        final_reply: Option<&str>,
    ) {
        self.router
            .on_turn_complete(bot_id, session_id, final_reply);
    }

    /// Sequence-correlated variant of [`Self::on_turn_complete`] so non-connector turns never
    /// pop or leak replies into queued external chats.
    pub fn on_turn_complete_seq(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        final_reply: Option<&str>,
    ) {
        self.router
            .on_turn_complete_seq(bot_id, session_id, turn_seq, final_reply);
    }

    /// Cleans up queued active turn states when a bot session exits or is killed (MB-10).
    pub fn on_session_removed(&self, session_id: SessionId) {
        self.router.on_session_removed(session_id);
    }

    /// Re-keys active external turns when a bot session is rebound (`old -> new`) during account switch.
    pub fn rebind_session(&self, old: SessionId, new: SessionId) {
        self.router.rebind_session(old, new);
    }

    /// Receives turn-completion notifications with explicit `turn_seq` and `workers_running`
    /// context so written answers deliver immediately while helper workers keep running without
    /// duplicate delivery or silent overwrite (Orca #47532).
    pub fn on_turn_complete_with_context(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        final_reply: Option<&str>,
        workers_running: bool,
    ) {
        self.router.on_turn_complete_with_context(
            bot_id,
            session_id,
            turn_seq,
            final_reply,
            workers_running,
        );
    }

    /// Origin-aware variant of [`Self::on_turn_complete_with_context`] gating Slack
    /// `mirror_desktop` strictly to desktop `Home`/`Chat` sessions (`allow_desktop_mirror == true`)
    /// so external, group, cron, or post-restart sessions never leak into `allowed_channel_ids[0]`.
    pub fn on_turn_complete_with_mirror(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        final_reply: Option<&str>,
        workers_running: bool,
        allow_desktop_mirror: bool,
    ) {
        self.router.on_turn_complete_with_mirror(
            bot_id,
            session_id,
            turn_seq,
            final_reply,
            workers_running,
            allow_desktop_mirror,
        );
    }

    /// Rehydrates or ensures active external turn tracking for a surviving live session (e.g.
    /// during `boot_recover` after a `krilld` restart).
    pub fn ensure_active_turn_seq(
        &self,
        bot_id: BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        link: &ExternalConversationLink,
    ) {
        self.router
            .ensure_active_turn_seq(bot_id, session_id, turn_seq, link);
    }

    /// Variant of [`Self::ensure_active_turn_seq`] preserving a persisted `status_message_id`.
    pub fn ensure_active_turn_seq_with_status(
        &self,
        bot_id: BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
        link: &ExternalConversationLink,
        status_message_id: Option<String>,
    ) {
        self.router.ensure_active_turn_seq_with_status(
            bot_id,
            session_id,
            turn_seq,
            link,
            status_message_id,
        );
    }

    /// Returns the in-place status message ID tracked for `(bot_id, session_id, turn_seq)`.
    #[must_use]
    pub fn status_message_id_for_seq(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        turn_seq: Option<u64>,
    ) -> Option<String> {
        self.router
            .status_message_id_for_seq(bot_id, session_id, turn_seq)
    }

    /// Reports a failed, rate-limited, or interrupted bot turn to its linked external conversation,
    /// attaching an interactive `Resume` button on Slack (Orca #47233).
    pub fn on_turn_failed(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        link_id: Option<&str>,
        turn_seq: u64,
        kind: TurnFailureKind,
        raw_error: &str,
    ) {
        self.router
            .on_turn_failed(bot_id, session_id, link_id, turn_seq, kind, raw_error);
    }

    /// Reports an in-flight bot turn cut off by a daemon restart to its linked external
    /// conversation, offering an interactive `Resume` button on Slack (Orca #47898).
    pub fn report_restart_cut_turn(
        &self,
        bot: &BotConfig,
        link: &ExternalConversationLink,
        turn_seq: u64,
        status_message_id: Option<&str>,
    ) -> bool {
        self.router
            .report_restart_cut_turn(bot, link, turn_seq, status_message_id)
    }

    /// Stops all connector workers and unregisters all senders/statuses for a deleted `bot_id`.
    pub fn unregister_bot(&self, bot_id: &BotId) {
        let to_stop: Vec<WorkerHandle> = {
            let _reload_guard = lock(&self.reload_lock);
            let drained = {
                let mut workers = lock(&self.workers);
                let keys: Vec<(BotId, ExternalSource)> = workers
                    .keys()
                    .filter(|(id, _)| id == bot_id)
                    .cloned()
                    .collect();
                let mut out = Vec::with_capacity(keys.len());
                for key in keys {
                    if let Some(handle) = workers.remove(&key) {
                        handle.stop.signal();
                        out.push(handle);
                    }
                }
                out
            };
            self.router.unregister_all_for_bot(bot_id);
            lock(&self.statuses).retain(|(id, _), _| id != bot_id);
            telegram::prune_bot_state(self.bridge.connector_state_root().as_deref(), bot_id);
            drained
        };
        // Join stopped workers OUTSIDE `reload_lock` with bounded timeout.
        join_workers_bounded(to_stop, WORKER_JOIN_TIMEOUT);
    }

    /// Stops all connector workers cleanly and clears runtime state.
    pub fn shutdown(&self) {
        let drained: Vec<WorkerHandle> = {
            let _reload_guard = lock(&self.reload_lock);
            let out = {
                let mut workers = lock(&self.workers);
                workers.values().for_each(|w| w.stop.signal());
                std::mem::take(&mut *workers).into_values().collect()
            };
            self.router.clear_all();
            lock(&self.statuses).clear();
            out
        };
        // Join stopped workers OUTSIDE `reload_lock` with bounded timeout.
        join_workers_bounded(drained, WORKER_JOIN_TIMEOUT);
    }
}

enum DesiredWorker {
    Telegram {
        bot: BotConfig,
        token: Zeroizing<String>,
        fp: u64,
    },
    Slack {
        bot: BotConfig,
        app_token: Zeroizing<String>,
        bot_token: Zeroizing<String>,
        fp: u64,
    },
    Discord {
        bot: BotConfig,
        token: Zeroizing<String>,
        fp: u64,
    },
}

impl DesiredWorker {
    const fn fingerprint(&self) -> u64 {
        match self {
            Self::Telegram { fp, .. } | Self::Slack { fp, .. } | Self::Discord { fp, .. } => *fp,
        }
    }
}

fn resolve_with_fallback(
    bridge: &dyn ConnectorBridge,
    bot_id: &BotId,
    explicit_ref: Option<&str>,
    primary_key: &str,
    secondary_key: &str,
) -> io::Result<Option<Zeroizing<String>>> {
    if let Some(val) = bridge.resolve_secret(bot_id, explicit_ref, primary_key)? {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Ok(Some(Zeroizing::new(trimmed.to_owned())));
        }
    }
    if let Some(val) = bridge.resolve_secret(bot_id, None, secondary_key)? {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Ok(Some(Zeroizing::new(trimmed.to_owned())));
        }
    }
    Ok(None)
}

fn connecting_status(bot_id: &BotId, source: ExternalSource) -> BotConnectorStatus {
    BotConnectorStatus {
        bot_id: bot_id.clone(),
        source,
        enabled: true,
        connected: false,
        state: ConnectorHealthState::Connecting,
        account_label: None,
        last_sync_ms: None,
        last_error: None,
        error_category: None,
    }
}

fn not_set_up_status(bot_id: &BotId, source: ExternalSource, msg: &str) -> BotConnectorStatus {
    BotConnectorStatus {
        bot_id: bot_id.clone(),
        source,
        enabled: true,
        connected: false,
        state: ConnectorHealthState::Error,
        account_label: None,
        last_sync_ms: None,
        last_error: Some(msg.to_owned()),
        error_category: Some(BotErrorCategory::NotSetUp),
    }
}

fn hash_telegram(bot: &BotConfig, token: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "telegram".hash(&mut h);
    bot.id.hash(&mut h);
    bot.connectors.telegram.secret_ref.hash(&mut h);
    digest::digest(&digest::SHA256, token.as_bytes())
        .as_ref()
        .hash(&mut h);
    h.finish()
}

fn hash_slack(bot: &BotConfig, app_token: &str, bot_token: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "slack".hash(&mut h);
    bot.id.hash(&mut h);
    bot.connectors.slack.app_token_secret_ref.hash(&mut h);
    bot.connectors.slack.bot_token_secret_ref.hash(&mut h);
    digest::digest(&digest::SHA256, app_token.as_bytes())
        .as_ref()
        .hash(&mut h);
    digest::digest(&digest::SHA256, bot_token.as_bytes())
        .as_ref()
        .hash(&mut h);
    h.finish()
}

fn hash_discord(bot: &BotConfig, token: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    "discord".hash(&mut h);
    bot.id.hash(&mut h);
    bot.connectors.discord.bot_token_secret_ref.hash(&mut h);
    digest::digest(&digest::SHA256, token.as_bytes())
        .as_ref()
        .hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EmptyBridge {
        bots: Mutex<Vec<BotConfig>>,
    }

    impl ConnectorBridge for EmptyBridge {
        fn dispatch_external_message(
            &self,
            _msg: InboundExternalMessage,
        ) -> io::Result<DispatchOutcome> {
            Err(io::Error::other("unused"))
        }
        fn check_or_request_access(
            &self,
            _bot_id: &BotId,
            _source: ExternalSource,
            _sender_id: &str,
            _sender_name: &str,
            _channel_id: &str,
        ) -> io::Result<AccessDecision> {
            Ok(AccessDecision::Denied("unused".to_owned()))
        }
        fn resolve_secret(
            &self,
            _bot_id: &BotId,
            _explicit_ref: Option<&str>,
            _fallback_key: &str,
        ) -> io::Result<Option<Zeroizing<String>>> {
            Ok(None)
        }
        fn lookup_or_create_link(
            &self,
            _bot_id: &BotId,
            _source: ExternalSource,
            _workspace_id: Option<&str>,
            _channel_id: &str,
            _thread_id: Option<&str>,
            _acts_for: ActsFor,
        ) -> io::Result<ExternalConversationLink> {
            Err(io::Error::other("unused"))
        }
        fn reply_orchestration_gate(
            &self,
            _gate_id: &str,
            _decision: &str,
            _rationale: Option<String>,
            _resolved_by: &str,
        ) -> io::Result<()> {
            Ok(())
        }
        fn update_connector_status(&self, _status: BotConnectorStatus) {}
        fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
            lock(&self.bots).iter().find(|b| &b.id == bot_id).cloned()
        }
        fn list_bots(&self) -> Vec<BotConfig> {
            lock(&self.bots).clone()
        }
    }

    #[test]
    fn connector_manager_is_strictly_lazy_and_reports_missing_secrets_without_spawning_threads() {
        let bot_id = BotId::new("lazy-bot").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "Lazy Bot", "claude", 1_000).unwrap();
        let bridge = Arc::new(EmptyBridge {
            bots: Mutex::new(vec![bot.clone()]),
        });
        let mgr = ConnectorManager::new(Arc::clone(&bridge) as Arc<dyn ConnectorBridge>);

        // Zero enabled connectors -> zero workers, zero statuses.
        mgr.reload(None).unwrap();
        assert!(lock(&mgr.workers).is_empty());
        assert!(mgr.statuses(None).is_empty());

        // Enabling Telegram without storing a token records NotSetUp status with ZERO threads.
        bot.connectors.telegram.enabled = true;
        *lock(&bridge.bots) = vec![bot];
        mgr.reload(Some(&bot_id)).unwrap();
        assert!(lock(&mgr.workers).is_empty());
        let statuses = mgr.statuses(Some(&bot_id));
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].state, ConnectorHealthState::Error);
        assert_eq!(statuses[0].error_category, Some(BotErrorCategory::NotSetUp));

        mgr.shutdown();
    }

    #[test]
    fn reload_isolates_secret_vault_errors_per_connector_and_test_slack_requires_app_token() {
        struct MixedSecretBridge {
            bots: Mutex<Vec<BotConfig>>,
            fail_bot: BotId,
            slack_bot_only: BotId,
        }
        impl ConnectorBridge for MixedSecretBridge {
            fn dispatch_external_message(
                &self,
                _msg: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                _sender_id: &str,
                _sender_name: &str,
                _channel_id: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Denied("unused".to_owned()))
            }
            fn resolve_secret(
                &self,
                bot_id: &BotId,
                _explicit_ref: Option<&str>,
                fallback_key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                if bot_id == &self.fail_bot {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "corrupt ref"));
                }
                if bot_id == &self.slack_bot_only && fallback_key == "slack-bot" {
                    return Ok(Some(Zeroizing::new("xoxb-only".to_owned())));
                }
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                _workspace_id: Option<&str>,
                _channel_id: &str,
                _thread_id: Option<&str>,
                _acts_for: ActsFor,
            ) -> io::Result<ExternalConversationLink> {
                Err(io::Error::other("unused"))
            }
            fn reply_orchestration_gate(
                &self,
                _gate_id: &str,
                _decision: &str,
                _rationale: Option<String>,
                _resolved_by: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _status: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                lock(&self.bots).iter().find(|b| &b.id == bot_id).cloned()
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                lock(&self.bots).clone()
            }
        }

        let bad_id = BotId::new("bot-bad-sec").unwrap();
        let mut bad_bot = BotConfig::new(bad_id.clone(), "BadSec", "claude", 1_000).unwrap();
        bad_bot.connectors.telegram.enabled = true;

        let ok_id = BotId::new("bot-ok-sec").unwrap();
        let mut ok_bot = BotConfig::new(ok_id.clone(), "OkSec", "claude", 1_000).unwrap();
        ok_bot.connectors.slack.enabled = true;

        let bridge = Arc::new(MixedSecretBridge {
            bots: Mutex::new(vec![bad_bot, ok_bot.clone()]),
            fail_bot: bad_id.clone(),
            slack_bot_only: ok_id.clone(),
        });
        let mgr = ConnectorManager::new(Arc::clone(&bridge) as Arc<dyn ConnectorBridge>);

        // Reload must NOT abort on bad_bot's vault error; both bots get reconciled statuses.
        mgr.reload(None).unwrap();
        let bad_st = mgr.statuses(Some(&bad_id));
        assert_eq!(bad_st.len(), 1);
        assert_eq!(bad_st[0].state, ConnectorHealthState::Error);
        assert!(
            bad_st[0]
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("Failed reading Telegram secret")
        );
        let ok_st = mgr.statuses(Some(&ok_id));
        assert_eq!(ok_st.len(), 1);
        assert_eq!(ok_st[0].error_category, Some(BotErrorCategory::NotSetUp));

        // D-35f: Slack connector test must fail when xapp- app token is missing even if xoxb- exists.
        let test_res = mgr.test_connector(&ok_bot, ExternalSource::Slack);
        assert!(!test_res.ok);
        assert!(test_res.detail.contains("xapp-"));

        mgr.shutdown();
    }

    #[test]
    fn resolve_with_fallback_trims_surrounding_whitespace_and_newlines() {
        struct WhitespaceBridge;
        impl ConnectorBridge for WhitespaceBridge {
            fn dispatch_external_message(
                &self,
                _: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                if key == "primary" {
                    Ok(Some(Zeroizing::new("  xoxb-secret-val\r\n ".to_owned())))
                } else {
                    Ok(None)
                }
            }
            fn lookup_or_create_link(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: Option<&str>,
                _: &str,
                _: Option<&str>,
                _: ActsFor,
            ) -> io::Result<ExternalConversationLink> {
                Err(io::Error::other("unused"))
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _: BotConnectorStatus) {}
            fn get_bot_config(&self, _: &BotId) -> Option<BotConfig> {
                None
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                Vec::new()
            }
        }
        let bot_id = BotId::new("bot-trim").unwrap();
        let resolved =
            resolve_with_fallback(&WhitespaceBridge, &bot_id, None, "primary", "secondary")
                .unwrap()
                .unwrap();
        assert_eq!(&*resolved, "xoxb-secret-val");
    }

    #[test]
    fn reload_and_unregister_bot_prune_stateless_github_and_linear_senders() {
        struct TokenBridge {
            bots: Mutex<Vec<BotConfig>>,
        }
        impl ConnectorBridge for TokenBridge {
            fn dispatch_external_message(
                &self,
                _: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                match key {
                    "github_token" => Ok(Some(Zeroizing::new("ghp_secret".to_owned()))),
                    "linear_api_key" => Ok(Some(Zeroizing::new("lin_secret".to_owned()))),
                    _ => Ok(None),
                }
            }
            fn lookup_or_create_link(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: Option<&str>,
                _: &str,
                _: Option<&str>,
                _: ActsFor,
            ) -> io::Result<ExternalConversationLink> {
                Err(io::Error::other("unused"))
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                lock(&self.bots).iter().find(|b| &b.id == bot_id).cloned()
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                lock(&self.bots).clone()
            }
        }

        let bot_a_id = BotId::new("bot-del-a").unwrap();
        let mut bot_a = BotConfig::new(bot_a_id.clone(), "DelA", "claude", 1_000).unwrap();
        bot_a.connectors.github.enabled = true;
        bot_a.connectors.linear.enabled = true;

        let bot_b_id = BotId::new("bot-del-b").unwrap();
        let mut bot_b = BotConfig::new(bot_b_id.clone(), "DelB", "claude", 1_000).unwrap();
        bot_b.connectors.github.enabled = true;
        bot_b.connectors.linear.enabled = true;

        let bridge = Arc::new(TokenBridge {
            bots: Mutex::new(vec![bot_a, bot_b.clone()]),
        });
        let mgr = ConnectorManager::new(Arc::clone(&bridge) as Arc<dyn ConnectorBridge>);
        mgr.reload(None).unwrap();
        assert!(
            mgr.router()
                .sender_for(&bot_a_id, ExternalSource::GitHub)
                .is_some()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_a_id, ExternalSource::Linear)
                .is_some()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_b_id, ExternalSource::GitHub)
                .is_some()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_b_id, ExternalSource::Linear)
                .is_some()
        );

        // Delete bot_a from store and run reload(None): bot_a senders must be pruned while bot_b stays.
        *lock(&bridge.bots) = vec![bot_b];
        mgr.reload(None).unwrap();
        assert!(
            mgr.router()
                .sender_for(&bot_a_id, ExternalSource::GitHub)
                .is_none()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_a_id, ExternalSource::Linear)
                .is_none()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_b_id, ExternalSource::GitHub)
                .is_some()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_b_id, ExternalSource::Linear)
                .is_some()
        );

        // Direct unregister_bot removes bot_b senders and statuses immediately.
        mgr.unregister_bot(&bot_b_id);
        assert!(
            mgr.router()
                .sender_for(&bot_b_id, ExternalSource::GitHub)
                .is_none()
        );
        assert!(
            mgr.router()
                .sender_for(&bot_b_id, ExternalSource::Linear)
                .is_none()
        );
        assert!(mgr.statuses(Some(&bot_b_id)).is_empty());

        mgr.shutdown();
    }

    #[test]
    fn reload_registers_github_sender_when_use_gh_cli_without_vault_token() {
        let bot_id = BotId::new("bot-gh-cli").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "GhCliBot", "claude", 1_000).unwrap();
        bot.connectors.github.enabled = true;
        bot.connectors.github.use_gh_cli = true;

        let bridge = Arc::new(EmptyBridge {
            bots: Mutex::new(vec![bot.clone()]),
        });
        let mgr = ConnectorManager::new(Arc::clone(&bridge) as Arc<dyn ConnectorBridge>);
        mgr.reload(None).unwrap();
        assert!(
            mgr.router()
                .sender_for(&bot_id, ExternalSource::GitHub)
                .is_some(),
            "GitHubSender must register when use_gh_cli=true without a vault token"
        );

        bot.connectors.github.use_gh_cli = false;
        *lock(&bridge.bots) = vec![bot];
        mgr.reload(Some(&bot_id)).unwrap();
        assert!(
            mgr.router()
                .sender_for(&bot_id, ExternalSource::GitHub)
                .is_none()
        );
        mgr.shutdown();
    }

    #[test]
    fn respawn_finished_workers_and_reload_recover_non_fatal_workers_but_skip_unchanged_fatal() {
        struct TgTokenBridge {
            bots: Mutex<Vec<BotConfig>>,
        }
        impl ConnectorBridge for TgTokenBridge {
            fn dispatch_external_message(
                &self,
                _: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                if key == "telegram" {
                    Ok(Some(Zeroizing::new("12345:tg-respawn-tok".to_owned())))
                } else {
                    Ok(None)
                }
            }
            fn lookup_or_create_link(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: Option<&str>,
                _: &str,
                _: Option<&str>,
                _: ActsFor,
            ) -> io::Result<ExternalConversationLink> {
                Err(io::Error::other("unused"))
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                lock(&self.bots).iter().find(|b| &b.id == bot_id).cloned()
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                lock(&self.bots).clone()
            }
        }

        // Loopback listener that responds to getUpdates with brief delay so spawned worker stays alive.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let srv_stop = Arc::new(StopFlag::default());
        let srv_stop_bg = Arc::clone(&srv_stop);
        let srv = thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            while !srv_stop_bg.is_stopped() {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        sock.set_nonblocking(false).ok();
                        sock.set_read_timeout(Some(Duration::from_millis(200))).ok();
                        let mut buf = [0u8; 2048];
                        let _n = sock.read(&mut buf).unwrap_or(0);
                        let body = r#"{"ok":true,"result":[]}"#;
                        let wire = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        sock.write_all(wire.as_bytes()).ok();
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let bot_id = BotId::new("bot-respawn").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "RespawnBot", "claude", 1_000).unwrap();
        bot.connectors.telegram.enabled = true;
        let fp = hash_telegram(&bot, "12345:tg-respawn-tok");
        let bridge = Arc::new(TgTokenBridge {
            bots: Mutex::new(vec![bot]),
        });
        let mgr = ConnectorManager::with_endpoints(
            Arc::clone(&bridge) as Arc<dyn ConnectorBridge>,
            ConnectorEndpoints {
                telegram: format!("http://{addr}"),
                ..ConnectorEndpoints::default()
            },
        );

        // 1. Insert an already-finished non-fatal worker handle -> respawn_finished_workers must revive it.
        let dead_done = Arc::new(WorkerDoneSignal::default());
        dead_done.mark_done();
        let dead_jh = thread::spawn(|| {});
        while !dead_jh.is_finished() {
            thread::sleep(Duration::from_millis(5));
        }
        lock(&mgr.workers).insert(
            (bot_id.clone(), ExternalSource::Telegram),
            WorkerHandle {
                fingerprint: fp,
                stop: Arc::new(StopFlag::default()),
                done: dead_done,
                handle: Some(dead_jh),
            },
        );
        let respawned = mgr.respawn_finished_workers().unwrap();
        assert_eq!(respawned, 1);
        assert!(
            lock(&mgr.workers)
                .get(&(bot_id.clone(), ExternalSource::Telegram))
                .and_then(|h| h.handle.as_ref())
                .is_some_and(|jh| !jh.is_finished())
        );

        // 2. Replace with a finished FATAL worker handle -> respawn_finished_workers & reload(None)
        // must NOT hot-loop respawn it, while explicit reload(Some(&bot_id)) DOES respawn it.
        mgr.shutdown();
        let fatal_stop = Arc::new(StopFlag::default());
        fatal_stop.mark_fatal();
        let fatal_done = Arc::new(WorkerDoneSignal::default());
        fatal_done.mark_done();
        let fatal_jh = thread::spawn(|| {});
        while !fatal_jh.is_finished() {
            thread::sleep(Duration::from_millis(5));
        }
        lock(&mgr.workers).insert(
            (bot_id.clone(), ExternalSource::Telegram),
            WorkerHandle {
                fingerprint: fp,
                stop: fatal_stop,
                done: fatal_done,
                handle: Some(fatal_jh),
            },
        );
        assert_eq!(mgr.respawn_finished_workers().unwrap(), 0);
        mgr.reload(None).unwrap();
        assert!(
            lock(&mgr.workers)
                .get(&(bot_id.clone(), ExternalSource::Telegram))
                .is_some_and(|h| h.stop.is_fatal()),
            "reload(None) must not hot-loop respawn unchanged fatal workers"
        );
        mgr.reload(Some(&bot_id)).unwrap();
        assert!(
            lock(&mgr.workers)
                .get(&(bot_id, ExternalSource::Telegram))
                .is_some_and(|h| !h.stop.is_fatal()),
            "explicit reload(Some(bot_id)) must respawn a fatal-stopped worker"
        );

        mgr.shutdown();
        srv_stop.signal();
        srv.join().unwrap();
    }

    #[test]
    fn inbound_dispatcher_preserves_per_key_fifo_runs_distinct_keys_concurrently_and_isolates_panics()
     {
        let dispatcher = InboundDispatcher::new("test-disp");
        let order = Arc::new(Mutex::new(Vec::<u32>::new()));
        let blocker = Arc::new((Mutex::new(false), Condvar::new()));
        let key_b_done = Arc::new((Mutex::new(false), Condvar::new()));

        // Submit slow blocking job on Key A.
        let b1 = Arc::clone(&blocker);
        let ord1 = Arc::clone(&order);
        assert!(dispatcher.submit("conv:A".to_owned(), move || {
            let mut g = lock(&b1.0);
            while !*g {
                g = b1.1.wait(g).unwrap();
            }
            lock(&ord1).push(1);
        }));
        // Submit panicking job then normal job on Key A (must run strictly after job 1!).
        assert!(dispatcher.submit("conv:A".to_owned(), || {
            panic!("simulated handler panic");
        }));
        let ord3 = Arc::clone(&order);
        assert!(dispatcher.submit("conv:A".to_owned(), move || {
            lock(&ord3).push(3);
        }));

        // Submit fast job on distinct Key B (e.g. Discord interaction) while Key A is blocked.
        let kb = Arc::clone(&key_b_done);
        assert!(dispatcher.submit("int:B".to_owned(), move || {
            *lock(&kb.0) = true;
            kb.1.notify_all();
        }));

        // Key B MUST complete immediately even while Key A is still blocked!
        {
            let g = lock(&key_b_done.0);
            let (g, _) = key_b_done
                .1
                .wait_timeout_while(g, Duration::from_secs(2), |done| !*done)
                .unwrap();
            assert!(*g, "Key B must not be head-of-line blocked by Key A");
        }

        // Unblock Key A and drain: jobs 1 and 3 must execute in strict FIFO order despite job 2 panicking.
        {
            *lock(&blocker.0) = true;
            blocker.1.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while lock(&order).len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        dispatcher.shutdown_and_drain(Duration::from_secs(2));
        assert_eq!(*lock(&order), vec![1, 3]);
    }

    #[test]
    fn inbound_dispatcher_never_strands_jobs_across_worker_exit_boundaries() {
        const TOTAL: usize = 120;
        let dispatcher = InboundDispatcher {
            state: Arc::new(Mutex::new(DispatcherState {
                pending: VecDeque::new(),
                in_flight_keys: BTreeSet::new(),
                active_workers: 0,
                closed: false,
            })),
            idle_cv: Arc::new(Condvar::new()),
            max_workers: 1,
            max_queued: 256,
            thread_prefix: "test-toctou".to_owned(),
        };
        let completed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // Rapidly submit single-job waves spaced tightly around worker exit to hammer the
        // `active_workers` decrement / `submit` TOCTOU window.
        for i in 0..TOTAL {
            let c = Arc::clone(&completed);
            assert!(dispatcher.submit(format!("k:{i}"), move || {
                c.fetch_add(1, Ordering::AcqRel);
            }));
            if i % 3 == 0 {
                thread::yield_now();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while completed.load(Ordering::Acquire) < TOTAL && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            completed.load(Ordering::Acquire),
            TOTAL,
            "every submitted job must run with zero stranded pending items"
        );
        dispatcher.shutdown_and_drain(Duration::from_secs(2));
    }
}
