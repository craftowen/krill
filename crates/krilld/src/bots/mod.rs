// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Krill Bots daemon subsystem (`BotsManager`): strictly-lazy facade owning bot persistence,
//! encrypted secret vault, SQLite items inbox, memory history/topics, loopback MCP tool relay,
//! local Google/GitHub/Linear/Composio integrations, group chats, session runtime hooks, and the
//! [`connectors::ConnectorBridge`].

pub mod chat_log;
pub mod composio;
pub mod connectors;
pub(crate) mod delegations;
pub mod events;
pub mod google;
pub mod groups;
pub mod http_client;
pub mod items;
pub mod journal;
pub mod look_around;
pub mod mcp_oauth;
pub mod memory_history;
pub mod memory_tidy;
pub(crate) mod native_import;
mod orchestrator;
mod parallel;
#[cfg(test)]
#[cfg(unix)]
mod parallel_tests;
pub mod recent_chats;
pub mod rollover;
mod router;
pub mod runtime;
#[cfg(test)]
#[cfg(unix)]
mod schedule_tests;
pub mod secrets;
pub mod store;
pub mod structured;
pub mod sync;
pub mod title_gen;
pub mod tool_relay;
pub mod trackers;
pub mod workroom;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krill_proto::SessionId;
use krill_proto::bots::{
    ActsFor, BotAccessRequestStatus, BotChatStateSnapshot, BotConfig, BotConnectorStatus,
    BotEngineMode, BotId, BotItemActor, BotItemDecision, BotItemStatus, BotPendingPromptRequest,
    BotRpcRequest, BotRpcResponse, BotSessionKind, BotSessionLifecycle, BotSlug,
    ConnectorHealthState, CreateBotItemParams, ExternalConversationLink, ExternalSource,
    FieldPatch, StagedBotSwitch, UpdateBotItemParams, UpdateBotParams,
    client_supports_item_waiting, client_supports_structured_bots,
    downgrade_response_for_legacy_client,
};
use krill_proto::hook::HookEvent;
use krill_proto::orchestration::OrchestrationStore;
use krill_proto::schedule::Cron;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::bots::connectors::{
    AccessDecision, ConnectorBridge, ConnectorEndpoints, ConnectorManager, DispatchOutcome,
    ExternalResumeResult, InboundExternalMessage, OutboundBotReply,
};
use crate::bots::google::{GoogleEndpoints, GoogleTriggerChecker};
use crate::bots::groups::GroupCoordinator;
use crate::bots::items::BotItemsStore;
use crate::bots::look_around::{LookAroundTracker, SchedulerStateStore};
use crate::bots::memory_tidy::MemoryTidyTracker;
use crate::bots::runtime::{BotRuntime, RestartCutTurn};
use crate::bots::secrets::SecretVault;
use crate::bots::store::{BotStore, MemoryUpdateError};
use crate::bots::tool_relay::{BotToolRelay, BuiltinMcpCallContext, BuiltinMcpHandler};
use crate::bots::trackers::{TrackerEndpoints, TrackerPoller};
use crate::registry::Registry;
use crate::session::lock;

/// Daemon-wide Krill Bots manager, lazily instantiated inside [`Registry`].
///
/// Guarantees zero background threads, zero loopback sockets, and zero SQLite connections until
/// a bot feature actually needs them.
pub struct BotsManager {
    state_dir: PathBuf,
    store: Arc<BotStore>,
    items: Arc<BotItemsStore>,
    journal: Arc<journal::BotChatJournal>,
    structured: Arc<structured::StructuredEngine>,
    sync_locks: Arc<sync::BotSyncLocks>,
    secrets: Arc<SecretVault>,
    tool_relay: Arc<BotToolRelay>,
    pub(crate) runtime: Arc<BotRuntime>,
    groups: Arc<GroupCoordinator>,
    delegations: Arc<delegations::DelegationStore>,
    scheduler_state: Arc<SchedulerStateStore>,
    connectors: OnceLock<Arc<ConnectorManager>>,
    google_poller: OnceLock<Arc<GoogleTriggerChecker>>,
    tracker_poller: OnceLock<Arc<TrackerPoller>>,
    mcp_oauth: OnceLock<Arc<mcp_oauth::McpOAuthManager>>,
    composio_statuses: Mutex<BTreeMap<BotId, BotConnectorStatus>>,
    composio_last_poll_ms: Mutex<BTreeMap<BotId, u64>>,
    memory_tidy_tracker: MemoryTidyTracker,
    look_around_tracker: LookAroundTracker,
    active_cron_sessions: Mutex<HashMap<(BotId, String), SessionId>>,
    workroom_seen_requests: Mutex<HashSet<String>>,
    workroom_event_cursors: Mutex<HashMap<BotId, u64>>,
    /// Sessions whose next turn is being handed to their CLI, with that turn's prompt.
    starting_turns: Arc<Mutex<HashMap<SessionId, String>>>,
    /// Orders "nothing is queued, close the item" against "queue one more message".
    lane_order: Mutex<()>,
    /// Held while one message is placed, before `lane_order`.
    route_order: Mutex<()>,
    last_persisted_context_usage:
        Mutex<HashMap<SessionId, krill_proto::agent_history::ContextUsageSnapshot>>,
    rollover_policy: Mutex<rollover::RolloverPolicy>,
    precomputed_rollover_summaries: Mutex<HashMap<SessionId, PrecomputedEpisodeSummary>>,
    in_flight_rollover_summaries: Mutex<HashSet<SessionId>>,
    in_flight_composio: Mutex<HashSet<BotId>>,
    in_flight_tidies: Mutex<HashSet<BotId>>,
    in_flight_schedules: Mutex<HashSet<(BotId, String)>>,
    in_flight_suggestions: Mutex<HashSet<(BotId, String)>>,
    runtime_rehydrated: OnceLock<()>,
    boot_reconciled: OnceLock<()>,
    connectors_boot_reconciled: AtomicBool,
    submission_seq: AtomicU64,
    idle_evict_last_tick_ms: AtomicU64,
    google_endpoints: GoogleEndpoints,
    tracker_endpoints: TrackerEndpoints,
    composio_base_url: String,
    registry: Mutex<Weak<Registry>>,
    self_weak: OnceLock<Weak<Self>>,
    #[cfg(test)]
    idle_stop_override: Mutex<IdleStopTestOverride>,
    #[cfg(test)]
    structured_bin_overrides: Mutex<HashMap<String, PathBuf>>,
    #[cfg(test)]
    rollover_summary_cli_override: Mutex<Option<PathBuf>>,
    #[cfg(test)]
    turn_router_override: Mutex<Option<Arc<dyn router::TurnRouter>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptOrigin {
    Owner,
    NonOwner,
}

/// What a message does to a turn that is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MidTurn {
    /// Waits for it to end.
    Queue,
    /// Joins it at its next step.
    Join,
    /// Cuts in at once.
    Interrupt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PrecomputedEpisodeSummary {
    boundary_seq: u64,
    covered_through_seq: u64,
    summary_text: String,
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum IdleStopTestOverride {
    Unset,
    Never,
    After(Duration),
}

impl fmt::Debug for BotsManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotsManager")
            .field("connectors_init", &self.connectors.get().is_some())
            .field("google_init", &self.google_poller.get().is_some())
            .field("trackers_init", &self.tracker_poller.get().is_some())
            .field("tool_relay", &self.tool_relay)
            .finish_non_exhaustive()
    }
}

impl BotsManager {
    /// Creates a strictly-lazy [`BotsManager`] rooted at `<state_dir>/bots/`.
    /// Opens zero SQLite connections, binds zero sockets, and spawns zero threads.
    #[must_use]
    pub fn new(state_dir: PathBuf, registry: Weak<Registry>) -> Arc<Self> {
        Self::with_endpoints(
            state_dir,
            registry,
            GoogleEndpoints::default(),
            TrackerEndpoints::default(),
            composio::DEFAULT_COMPOSIO_BASE_URL.to_owned(),
        )
    }

    /// Creates a [`BotsManager`] with custom API endpoints (for loopback mock HTTP tests).
    #[must_use]
    pub fn with_endpoints(
        state_dir: PathBuf,
        registry: Weak<Registry>,
        google_endpoints: GoogleEndpoints,
        tracker_endpoints: TrackerEndpoints,
        composio_base_url: String,
    ) -> Arc<Self> {
        let bots_root = state_dir.join("bots");
        let store = Arc::new(BotStore::new(bots_root.clone()));
        let items = Arc::new(BotItemsStore::new(bots_root.join("bot-items.db")));
        let journal = Arc::new(journal::BotChatJournal::new(bots_root.join("bot-chats.db")));
        let structured = structured::StructuredEngine::new(Some(state_dir.clone()));
        let sync_locks = Arc::new(sync::BotSyncLocks::default());
        let secrets = Arc::new(SecretVault::new(bots_root.clone()));
        let tool_relay = Arc::new(BotToolRelay::new(Arc::clone(&secrets)));
        let runtime = Arc::new(BotRuntime::with_root_and_structured(
            bots_root.clone(),
            Arc::clone(&journal),
            Arc::clone(&structured),
        ));
        let groups = Arc::new(GroupCoordinator::new(bots_root.clone()));
        let delegations = Arc::new(delegations::DelegationStore::new(bots_root.clone()));
        let scheduler_state = Arc::new(SchedulerStateStore::new(bots_root));

        let manager = Arc::new(Self {
            state_dir,
            store,
            items,
            journal,
            structured,
            sync_locks,
            secrets,
            tool_relay,
            runtime,
            groups,
            delegations,
            scheduler_state,
            connectors: OnceLock::new(),
            google_poller: OnceLock::new(),
            tracker_poller: OnceLock::new(),
            mcp_oauth: OnceLock::new(),
            composio_statuses: Mutex::new(BTreeMap::new()),
            composio_last_poll_ms: Mutex::new(BTreeMap::new()),
            memory_tidy_tracker: MemoryTidyTracker::default(),
            look_around_tracker: LookAroundTracker::default(),
            active_cron_sessions: Mutex::new(HashMap::new()),
            workroom_seen_requests: Mutex::new(HashSet::new()),
            workroom_event_cursors: Mutex::new(HashMap::new()),
            starting_turns: Arc::new(Mutex::new(HashMap::new())),
            lane_order: Mutex::new(()),
            route_order: Mutex::new(()),
            last_persisted_context_usage: Mutex::new(HashMap::new()),
            rollover_policy: Mutex::new(rollover::RolloverPolicy::default()),
            precomputed_rollover_summaries: Mutex::new(HashMap::new()),
            in_flight_rollover_summaries: Mutex::new(HashSet::new()),
            in_flight_composio: Mutex::new(HashSet::new()),
            in_flight_tidies: Mutex::new(HashSet::new()),
            in_flight_schedules: Mutex::new(HashSet::new()),
            in_flight_suggestions: Mutex::new(HashSet::new()),
            runtime_rehydrated: OnceLock::new(),
            boot_reconciled: OnceLock::new(),
            connectors_boot_reconciled: AtomicBool::new(false),
            submission_seq: AtomicU64::new(1),
            idle_evict_last_tick_ms: AtomicU64::new(0),
            google_endpoints,
            tracker_endpoints,
            composio_base_url,
            registry: Mutex::new(registry.clone()),
            self_weak: OnceLock::new(),
            #[cfg(test)]
            idle_stop_override: Mutex::new(IdleStopTestOverride::Unset),
            #[cfg(test)]
            structured_bin_overrides: Mutex::new(HashMap::new()),
            #[cfg(test)]
            rollover_summary_cli_override: Mutex::new(None),
            #[cfg(test)]
            turn_router_override: Mutex::new(None),
        });
        manager.self_weak.set(Arc::downgrade(&manager)).ok();
        let mgr_weak_events = Arc::downgrade(&manager);
        manager.structured.set_event_sink(Arc::new(move |event| {
            if let Some(mgr) = mgr_weak_events.upgrade()
                && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mgr.on_structured_event(event);
                }))
                .is_err()
            {
                tracing::error!("structured bot event handler panicked; isolated");
            }
        }));
        manager.runtime.attach_callbacks(
            registry.clone(),
            Arc::downgrade(&manager.store),
            Arc::downgrade(&manager.groups),
        );
        let mgr_weak_dlg = Arc::downgrade(&manager);
        manager.runtime.attach_delegation_sink(Arc::new(
            move |reg, session_id, turn_seq, is_error, detail| {
                if let Some(mgr) = mgr_weak_dlg.upgrade() {
                    mgr.on_delegation_session_turn_finished(
                        reg, session_id, turn_seq, is_error, detail,
                    );
                }
            },
        ));
        manager
            .tool_relay
            .set_builtin_handler(Arc::new(DaemonBuiltinMcpHandler {
                registry,
                manager: Arc::downgrade(&manager),
            }));
        manager
    }

    fn registry_weak(&self) -> Weak<Registry> {
        lock(&self.registry).clone()
    }

    /// Patches the live `Weak<Registry>` reference once [`Registry::bind_self_arc`] runs
    /// after synchronous startup rehydration (`DAEMON-8`).
    pub(crate) fn bind_registry(&self, registry: Weak<Registry>) {
        *lock(&self.registry) = registry.clone();
        self.runtime.bind_registry(registry.clone());
        if let Some(mgr_weak) = self.self_weak.get().cloned() {
            self.tool_relay
                .set_builtin_handler(Arc::new(DaemonBuiltinMcpHandler {
                    registry,
                    manager: mgr_weak,
                }));
        }
    }

    /// Rehydrates persisted bot session bindings once before any bot RPC or session resume runs.
    /// Uses `OnceLock::get_or_init` so concurrent callers block until rehydration finishes.
    pub fn ensure_runtime_rehydrated(&self, registry: &Registry) {
        self.runtime_rehydrated.get_or_init(|| {
            let (_rehydrated, _cuts) = self
                .runtime
                .rehydrate_from_disk_with_cuts(&self.store, registry);
            self.adopt_schedule_sessions(registry);
        });
    }

    /// Rehydrates kept bot session bindings, starts any configured connectors/pollers once on boot,
    /// and notifies linked external conversations of any in-flight turns cut off by restart (Orca #47898).
    pub fn boot_recover(&self, registry: &Registry) {
        if self.boot_reconciled.set(()).is_err() {
            return;
        }
        let boot_ts = now_ms();
        // v0.5.20 boot recovery: mark ambiguous `dispatching` submissions failed (never blindly
        // double-send) and reap stale orphan structured child processes before rehydrating.
        let ambiguous_subs = self
            .journal
            .fail_ambiguous_dispatching_on_boot(
                "daemon restarted before provider confirmed receipt",
                boot_ts,
            )
            .unwrap_or_default();
        let orphaned_queued = self
            .journal
            .fail_orphaned_queued_on_boot(
                "daemon restarted before queued submission was dispatched",
                boot_ts,
            )
            .unwrap_or_default();
        let reaped_orphans = self.structured.reap_orphans_on_boot();
        for orphan in &reaped_orphans {
            let sid = SessionId(orphan.session_id);
            self.journal
                .fail_all_active_for_session(
                    sid,
                    None,
                    "orphan structured process reaped on boot",
                    boot_ts,
                )
                .ok();
            self.journal
                .update_session_lifecycle(
                    sid,
                    None,
                    BotSessionLifecycle::AtRest,
                    FieldPatch::Unchanged,
                    boot_ts,
                )
                .ok();
        }
        if !ambiguous_subs.is_empty() {
            tracing::warn!(
                count = ambiguous_subs.len(),
                "marked ambiguous in-flight bot submissions as failed on boot"
            );
        }
        if !orphaned_queued.is_empty() {
            tracing::warn!(
                count = orphaned_queued.len(),
                "marked orphaned queued bot submissions as failed on boot"
            );
        }
        self.ensure_runtime_rehydrated(registry);
        // D-08: Reconcile persisted active group turns against active/queued runtime turns,
        // recovering any final reply written while `krilld` was restarting before pruning orphans.
        self.groups.reconcile_active_turns(
            |sid, seq| {
                registry.is_bot_session_live(sid) && self.runtime.is_turn_active_or_queued(sid, seq)
            },
            |bot_id, sid, _seq| {
                self.runtime
                    .extract_missed_reply_for_session(registry, &self.store, bot_id, sid)
            },
            boot_ts,
        );
        self.reconcile_enabled_workers();
        // D-10: Re-register surviving live `owner_turn_pending` external-linked turns in
        // `ConversationRouter::active_turns` so their replies route back to the originating
        // Telegram/Discord/Slack thread instead of being dropped or mirrored to Slack desktop.
        let pending_external = self.runtime.live_pending_external_turns(registry);
        if !pending_external.is_empty() {
            let mgr = self.connectors.get().cloned().or_else(|| {
                let cm = self.connector_manager();
                if !self.connectors_boot_reconciled.swap(true, Ordering::AcqRel) {
                    cm.reload(None).ok();
                }
                Some(Arc::clone(cm))
            });
            if let Some(mgr) = mgr {
                for turn in pending_external {
                    if let Ok(Some(link)) = self.store.get_link(&turn.link_id) {
                        mgr.ensure_active_turn_seq_with_status(
                            turn.bot_id,
                            turn.session_id,
                            turn.active_seq,
                            &link,
                            turn.status_message_id,
                        );
                    }
                }
            }
        }
        // DAEMON-11: Drain any persisted queued turns on live idle sessions (e.g. whose
        // in-flight turn finished during restart and was reconciled to `owner_turn_pending = false`).
        self.runtime.drain_pending_idle_turns(
            registry,
            &self.store,
            Some(self.groups.as_ref()),
            self.connectors.get().map(Arc::as_ref),
        );
        let cut_turns = self.runtime.pending_unnotified_restart_cuts();
        if !cut_turns.is_empty() {
            self.report_pending_restart_cuts(&cut_turns);
        }
        self.report_cut_lanes(registry, boot_ts);
        self.reconcile_delegations_on_boot(registry, boot_ts);
    }

    pub(crate) fn reconcile_delegations_on_boot(&self, registry: &Registry, boot_ts: u64) {
        let dead_delegations = self
            .delegations
            .reconcile_live_sessions(|sid| self.has_work(sid), boot_ts)
            .unwrap_or_default();
        if !dead_delegations.is_empty() {
            tracing::warn!(
                count = dead_delegations.len(),
                "marked interrupted bot delegations as failed on boot"
            );
            for delegation in &dead_delegations {
                self.emit_delegation_callback(registry, delegation);
            }
            registry.notify_orch();
        }
    }

    fn report_pending_restart_cuts(&self, cuts: &[RestartCutTurn]) {
        if cuts.is_empty() {
            return;
        }
        let had_connectors = self.connectors.get().is_some();
        let mgr = self.connector_manager();
        if !had_connectors {
            mgr.reload(None).ok();
        }
        for cut in cuts {
            if cut.notified {
                continue;
            }
            let Ok(Some(bot)) = self.store.get_bot(&cut.bot_id) else {
                self.runtime
                    .mark_restart_cut_notified(&cut.bot_id, &cut.link_id, cut.turn_seq);
                continue;
            };
            let Ok(Some(link)) = self.store.get_link(&cut.link_id) else {
                self.runtime
                    .mark_restart_cut_notified(&cut.bot_id, &cut.link_id, cut.turn_seq);
                continue;
            };
            if mgr.report_restart_cut_turn(
                &bot,
                &link,
                cut.turn_seq,
                cut.status_message_id.as_deref(),
            ) {
                self.runtime
                    .mark_restart_cut_notified(&cut.bot_id, &cut.link_id, cut.turn_seq);
            }
        }
    }

    /// Access to the persistent bot store.
    #[must_use]
    pub fn store(&self) -> &Arc<BotStore> {
        &self.store
    }

    #[cfg(test)]
    pub(crate) fn delegations(&self) -> &Arc<delegations::DelegationStore> {
        &self.delegations
    }

    /// Access to the lazily-opened SQLite items store.
    #[must_use]
    pub fn items(&self) -> &Arc<BotItemsStore> {
        &self.items
    }

    /// Access to the encrypted secret vault.
    #[must_use]
    pub fn secrets(&self) -> &Arc<SecretVault> {
        &self.secrets
    }

    /// Access to the strictly-lazy loopback MCP tool relay.
    #[must_use]
    pub fn tool_relay(&self) -> &Arc<BotToolRelay> {
        &self.tool_relay
    }

    /// Access to the group coordinator.
    #[must_use]
    pub fn groups(&self) -> &Arc<GroupCoordinator> {
        &self.groups
    }

    /// Access to the bot runtime session tracker.
    #[must_use]
    pub(crate) fn runtime(&self) -> &Arc<BotRuntime> {
        &self.runtime
    }

    /// Access to the lazily-opened SQLite conversation journal (`bot-chats.db`).
    #[must_use]
    pub fn journal(&self) -> &Arc<journal::BotChatJournal> {
        &self.journal
    }

    /// Access to the strictly-lazy structured bot driver coordinator.
    #[must_use]
    pub fn structured(&self) -> &Arc<structured::StructuredEngine> {
        &self.structured
    }

    /// Access to per-bot configuration sync locks and loop guards.
    #[must_use]
    pub(crate) fn sync_locks(&self) -> &Arc<sync::BotSyncLocks> {
        &self.sync_locks
    }

    pub(crate) fn clear_active_cron_sessions_for_bot(&self, bot_id: &BotId) {
        lock(&self.active_cron_sessions).retain(|(bid, _), _| bid != bot_id);
    }

    /// Overrides the idle eviction window in unit tests.
    #[cfg(test)]
    pub(crate) fn set_idle_stop_override_for_test(&self, setting: IdleStopTestOverride) {
        *lock(&self.idle_stop_override) = setting;
    }

    /// Configures the automatic Home session rollover policy.
    pub fn set_rollover_policy(&self, policy: rollover::RolloverPolicy) {
        *lock(&self.rollover_policy) = policy;
    }

    /// Overrides the CLI binary invoked for rollover episode summarization in unit tests.
    #[cfg(all(test, unix))]
    pub(crate) fn set_rollover_summary_cli_override_for_test(&self, path: Option<PathBuf>) {
        *lock(&self.rollover_summary_cli_override) = path;
    }

    /// Overrides the executable path for a structured provider (`"claude"` / `"codex"`) in tests.
    #[cfg(test)]
    pub(crate) fn set_structured_binary_override_for_test(
        &self,
        provider: &str,
        binary: Option<PathBuf>,
    ) {
        let canon = krill_proto::agent::canonical_id(provider).to_owned();
        let mut map = lock(&self.structured_bin_overrides);
        if let Some(bin) = binary {
            map.insert(canon, bin);
        } else {
            map.remove(&canon);
        }
    }

    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "uses test override map under cfg(test)")
    )]
    fn structured_binary_override(&self, provider: &str) -> Option<PathBuf> {
        #[cfg(test)]
        {
            let canon = krill_proto::agent::canonical_id(provider);
            lock(&self.structured_bin_overrides).get(canon).cloned()
        }
        #[cfg(not(test))]
        {
            let _ = provider;
            None
        }
    }

    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "checks test binary override under cfg(test)"
        )
    )]
    fn structured_spawn_permitted(&self, registry: &Registry, agent_id: &str) -> bool {
        #[cfg(test)]
        {
            registry.is_holder_connected() || self.structured_binary_override(agent_id).is_some()
        }
        #[cfg(not(test))]
        {
            let _ = (registry, agent_id);
            true
        }
    }

    /// Returns the working directory of an `AtRest` or `Structured` bot session, if known.
    #[must_use]
    pub(crate) fn session_cwd(&self, session_id: SessionId) -> Option<String> {
        if let Ok(Some(rec)) = self.journal.get_session(session_id)
            && !rec.cwd.trim().is_empty()
        {
            return Some(rec.cwd);
        }
        self.runtime.session_cwd(session_id)
    }

    /// Returns `true` when `bot`'s Home session is managed by the structured engine or at rest
    /// (no live PTY coordinator target).
    pub(crate) fn is_structured_or_at_rest_home(
        &self,
        registry: &Registry,
        bot: &BotConfig,
    ) -> bool {
        if let Some(sid) = self.runtime.active_or_at_rest_home_session_for_bot_since(
            registry,
            &bot.id,
            bot.created_at_ms,
        ) {
            return self
                .journal
                .get_session(sid)
                .ok()
                .flatten()
                .is_some_and(|rec| {
                    rec.lifecycle != BotSessionLifecycle::Closed
                        && (rec.engine_mode == BotEngineMode::Structured
                            || rec.lifecycle == BotSessionLifecycle::AtRest)
                });
        }
        sync::engine_mode_for_provider(&bot.agent_id) == BotEngineMode::Structured
    }

    /// Returns `true` when `session_id` has a non-closed journal row in `Structured` or `AtRest` state.
    #[must_use]
    pub(crate) fn is_journal_or_structured_session(&self, session_id: SessionId) -> bool {
        if self.structured.has_live_session(session_id) {
            return true;
        }
        self.journal
            .get_session(session_id)
            .ok()
            .flatten()
            .is_some_and(|rec| {
                rec.lifecycle != BotSessionLifecycle::Closed
                    && (rec.engine_mode == BotEngineMode::Structured
                        || rec.lifecycle == BotSessionLifecycle::AtRest)
            })
    }

    /// Cheap order-independent fingerprint of active cron sessions for `bots.workspace` cache checks.
    #[must_use]
    pub(crate) fn active_cron_fingerprint(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let guard = lock(&self.active_cron_sessions);
        let mut xor_acc = 0u64;
        let mut sum_acc = 0u64;
        for ((bot_id, sched_id), sid) in guard.iter() {
            let mut eh = std::collections::hash_map::DefaultHasher::new();
            bot_id.as_str().hash(&mut eh);
            sched_id.hash(&mut eh);
            sid.0.hash(&mut eh);
            let v = eh.finish();
            xor_acc ^= v;
            sum_acc = sum_acc.wrapping_add(v);
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        guard.len().hash(&mut h);
        xor_acc.hash(&mut h);
        sum_acc.hash(&mut h);
        h.finish()
    }

    /// Returns `true` when `session_id` is backed by a live structured driver that is actively
    /// processing a turn or awaiting a pending interactive prompt.
    #[must_use]
    pub(crate) fn is_structured_session_working(&self, session_id: SessionId) -> bool {
        if !self.structured.has_live_session(session_id) {
            return false;
        }
        self.runtime.turn_running(session_id)
            || !self.structured.is_idle(session_id)
            || self.structured.pending_prompt(session_id).is_some()
    }

    /// Returns `true` when `session_id` is currently busy with an active turn or pending prompt.
    #[must_use]
    pub(crate) fn is_session_busy_for_control(
        &self,
        registry: &Registry,
        session_id: SessionId,
    ) -> bool {
        self.runtime.turn_running(session_id)
            || self.is_structured_session_working(session_id)
            || (registry.is_bot_session_live(session_id) && registry.agent_working(session_id))
    }

    /// Synthesizes a non-blocking [`krill_proto::control::AgentStatus`] for `AtRest` and
    /// `Structured` bot sessions that have no PTY entry in `Registry::state`.
    #[must_use]
    pub(crate) fn structured_or_at_rest_agent_status(
        &self,
        session_id: SessionId,
    ) -> Option<krill_proto::control::AgentStatus> {
        let rec = self.journal.get_session(session_id).ok().flatten()?;
        if rec.lifecycle == BotSessionLifecycle::Closed {
            return None;
        }
        let working = self.is_structured_session_working(session_id);
        let state = if self.structured.pending_prompt(session_id).is_some() {
            krill_proto::control::AgentState::Waiting
        } else if working {
            krill_proto::control::AgentState::Working
        } else {
            krill_proto::control::AgentState::Done
        };
        Some(krill_proto::control::AgentStatus {
            state,
            source: Some(krill_proto::control::Source::Hook),
            confidence: krill_proto::control::Confidence::High,
            agent: rec.provider,
            foreground: None,
            title: (!rec.label.is_empty()).then_some(rec.label),
            since_unix_ns: rec.last_activity_at_ms.saturating_mul(1_000_000),
            subagents: Vec::new(),
            root_shell: None,
            startup_stall: None,
            turn_error: rec.last_error,
        })
    }

    fn effective_session_pid(&self, registry: &Registry, session_id: SessionId) -> u32 {
        if let Some(driver) = self.structured.driver(session_id) {
            return driver.pid();
        }
        registry.session_pid(session_id).unwrap_or(0)
    }

    /// Ensures `session_id` has a durable row in `bot-chats.db`, upgrading any legacy PTY binding
    /// idempotently on demand.
    pub(crate) fn ensure_journal_session_for_binding(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        now_ms: u64,
    ) -> io::Result<journal::JournalSessionRecord> {
        self.ensure_journal_session_for_binding_seeded(registry, bot, None, session_id, now_ms)
    }

    /// Like [`Self::ensure_journal_session_for_binding`], while seeding the initial journal row's
    /// provider/model/effort/permission fields from `seed_bot` (e.g. `prev_bot` during a provider
    /// switch) without overwriting `bot.json` with stale config.
    pub(crate) fn ensure_journal_session_for_binding_seeded(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        seed_bot: Option<&BotConfig>,
        session_id: SessionId,
        now_ms: u64,
    ) -> io::Result<journal::JournalSessionRecord> {
        if let Some(existing) = self.journal.get_session(session_id)? {
            return Ok(existing);
        }
        // Bind a still-unidentified live PTY to its conversation while its process can be asked.
        registry.resolve_chat_transcript(session_id);
        let rec =
            self.create_journal_session_for_binding(registry, bot, seed_bot, session_id, now_ms)?;
        native_import::import(self, registry, session_id, now_ms);
        Ok(self.journal.get_session(session_id)?.unwrap_or(rec))
    }

    /// Inserts the bare journal row for a legacy binding, leaving its earlier conversation behind.
    fn create_journal_session_for_binding(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        seed_bot: Option<&BotConfig>,
        session_id: SessionId,
        now_ms: u64,
    ) -> io::Result<journal::JournalSessionRecord> {
        if let Some(existing) = self.journal.get_session(session_id)? {
            return Ok(existing);
        }
        let Some((owner, kind, link_id, label, label_source, _created_at_ms)) =
            self.runtime.binding_snapshot_for_journal(session_id)
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "session {} is not bound to bot {}",
                    session_id.0,
                    bot.id.as_str()
                ),
            ));
        };
        if owner != bot.id {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("session {} belongs to another bot", session_id.0),
            ));
        }
        let home = krill_proto::bots::init_bot_home(self.store.root(), bot, None)?;
        let cwd = self
            .session_cwd(session_id)
            .or_else(|| {
                registry
                    .mobile_session_cwd(session_id)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| {
                runtime::resolve_launch_cwd(bot, &home, None)
                    .to_string_lossy()
                    .into_owned()
            });
        let seed = seed_bot.unwrap_or(bot);
        let provider = krill_proto::agent::canonical_id(&seed.agent_id).to_owned();
        let is_live_pty = registry.is_bot_session_live(session_id);
        let engine_mode = if is_live_pty {
            BotEngineMode::Pty
        } else {
            sync::engine_mode_for_provider(&provider)
        };
        let account_home = registry
            .resolve_bot_account_home(&provider)
            .map(|p| p.to_string_lossy().into_owned());
        let rec = self.journal.upsert_at_rest_session(
            &journal::UpsertAtRestSessionParams {
                session_id,
                bot_id: bot.id.clone(),
                kind,
                link_id,
                cwd,
                engine_mode,
                provider,
                model: seed.model.clone(),
                effort: seed.effort.clone(),
                permission_mode: Some(seed.permission_mode),
                account_home,
                label,
                label_source,
            },
            now_ms,
        )?;
        if is_live_pty
            && let Some(updated) = self.journal.update_session_lifecycle(
                session_id,
                Some(BotEngineMode::Pty),
                BotSessionLifecycle::Live,
                FieldPatch::Unchanged,
                now_ms,
            )?
        {
            return Ok(updated);
        }
        Ok(rec)
    }

    /// Reserves a durable `SessionId`, inserts an `AtRest` row in `bot-chats.db`, and binds it in
    /// `BotRuntime` with ZERO child processes spawned (`pid = 0`).
    #[expect(clippy::too_many_arguments, reason = "at-rest session creation inputs")]
    pub(crate) fn create_at_rest_bot_session(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        cwd_override: Option<&str>,
        kind: BotSessionKind,
        link_id: Option<String>,
        group_key: Option<(String, String)>,
        now_ms: u64,
    ) -> Result<SessionId, runtime::BotStartError> {
        let home = krill_proto::bots::init_bot_home(self.store.root(), bot, None)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
        let launch_cwd = runtime::resolve_launch_cwd(bot, &home, cwd_override);
        let cwd_str = launch_cwd.to_string_lossy().into_owned();
        let session_id = registry.reserve_bot_session_id().map_err(|err| {
            runtime::BotStartError::Other(format!("failed to reserve session id: {err}"))
        })?;
        let provider = krill_proto::agent::canonical_id(&bot.agent_id).to_owned();
        let engine_mode = sync::engine_mode_for_provider(&provider);
        let account_home = registry
            .resolve_bot_account_home(&provider)
            .map(|p| p.to_string_lossy().into_owned());
        let label = if let Some(ref l) = link_id {
            format!("{} ({l})", bot.name)
        } else if let Some((ref gid, ref tid)) = group_key {
            format!("{} (group:{gid}:{tid})", bot.name)
        } else {
            bot.name.clone()
        };
        let memory = self.store.get_memory(&bot.id).unwrap_or_default();
        self.journal
            .upsert_at_rest_session(
                &journal::UpsertAtRestSessionParams {
                    session_id,
                    bot_id: bot.id.clone(),
                    kind,
                    link_id: link_id.clone(),
                    cwd: cwd_str.clone(),
                    engine_mode,
                    provider: provider.clone(),
                    model: bot.model.clone(),
                    effort: bot.effort.clone(),
                    permission_mode: Some(bot.permission_mode),
                    account_home,
                    label,
                    label_source: "default".to_owned(),
                },
                now_ms,
            )
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
        self.runtime.register_at_rest_session(
            session_id,
            bot,
            kind,
            link_id,
            group_key,
            &cwd_str,
            engine_mode,
            &provider,
            &memory,
            now_ms,
        );
        Ok(session_id)
    }

    /// Pure rollover evaluation executed ONLY for explicit owner messages on Home Structured
    /// sessions. Computes the 4-hour idle gap strictly from `last_owner_message_at_ms` (never
    /// worker completion mail, cron runs, or background tool activity).
    fn check_auto_rollover_home_session(
        &self,
        session: &journal::JournalSessionRecord,
        prompt: &str,
        ts: u64,
    ) -> Option<rollover::RolloverDecision> {
        let policy = *lock(&self.rollover_policy);
        let has_epoch_messages = self
            .journal
            .has_conversation_items_after(session.session_id, session.context_boundary_seq)
            .unwrap_or(false);
        let input = rollover::RolloverCheckInput {
            session_kind: session.kind,
            engine_mode: session.engine_mode,
            is_command: prompt.starts_with('/'),
            has_pending_provider_handoff: session
                .provider_handoff
                .as_ref()
                .is_some_and(|h| h.context_required),
            context_usage: session.context_usage.as_ref(),
            last_owner_message_at_ms: session.last_owner_message_at_ms,
            now_ms: ts,
            has_epoch_messages,
        };
        rollover::evaluate_rollover(&input, policy)
    }

    /// Executes an already-decided Home session rollover **after** the incoming owner message has
    /// been safely committed to `bot-chats.db` (at `pending_user_seq`).
    ///
    /// Uses a precomputed `idle_evict` CLI summary when its `(boundary_seq, covered_through_seq)`
    /// matches exactly, otherwise builds a deterministic 2 KiB UTF-8 summary in 0ms with zero
    /// external CLI invocations. Serializes concurrent attempts with `expected_runtime_fence` CAS.
    fn execute_auto_rollover_home_session(
        &self,
        session: &journal::JournalSessionRecord,
        decision: rollover::RolloverDecision,
        pending_user_seq: u64,
        ts: u64,
    ) -> Option<journal::JournalSessionRecord> {
        let sid = session.session_id;
        let idle_elapsed_ms = ts.saturating_sub(session.last_owner_message_at_ms);

        // Stop the old execution process only; `session_id` remains identical.
        self.structured
            .stop_session(sid, structured::DEFAULT_SHUTDOWN_TIMEOUT);
        lock(&self.last_persisted_context_usage).remove(&sid);
        self.runtime.clear_session_turn_state_for_clear(sid, true);

        let upper_bound = pending_user_seq.saturating_sub(1);
        let epoch_items = self
            .journal
            .recent_conversation_excerpt(sid, session.context_boundary_seq, Some(upper_bound), 24)
            .unwrap_or_default();
        let epoch_last_seq = epoch_items.last().map_or(0, |r| r.seq);

        let cached_summary = lock(&self.precomputed_rollover_summaries)
            .remove(&sid)
            .filter(|cached| {
                cached.boundary_seq == session.context_boundary_seq
                    && cached.covered_through_seq == epoch_last_seq
                    && !cached.summary_text.trim().is_empty()
            });
        let summary_text = if let Some(cached) = cached_summary {
            cached.summary_text
        } else {
            let epoch_refs: Vec<&journal::JournalItemRecord> = epoch_items.iter().collect();
            rollover::build_deterministic_summary(&epoch_refs)
        };
        let divider_title = rollover::rollover_divider_title(decision, idle_elapsed_ms);

        match self.journal.commit_rollover(
            &journal::CommitRolloverParams {
                session_id: sid,
                expected_runtime_fence: session.runtime_fence,
                exclude_from_seq: Some(pending_user_seq),
                trigger_reason: decision.reason,
                summary_text,
                divider_title,
                context_usage_pct: decision.context_usage_pct,
            },
            ts,
        ) {
            Ok(outcome) => {
                crate::mobile::pwa_rpc::notify_chat_session(sid.0);
                Some(outcome.session)
            }
            Err(err) => {
                tracing::warn!(
                    session_id = sid.0,
                    reason = decision.reason.as_str(),
                    expected_fence = session.runtime_fence,
                    error = %err,
                    "automatic bot session rollover skipped or failed; continuing turn with persisted message"
                );
                None
            }
        }
    }

    /// Asynchronously precomputes an optional lightweight CLI episode summary after `idle_evict`
    /// so a future rollover on the send path can reuse it without blocking.
    fn spawn_idle_rollover_summary_precompute(&self, session_id: SessionId) {
        let Some(mgr_weak) = self.self_weak.get().cloned() else {
            return;
        };
        #[cfg(test)]
        let cli_override = lock(&self.rollover_summary_cli_override).clone();
        #[cfg(not(test))]
        let cli_override: Option<PathBuf> = None;
        // Avoid spawning background threads in offline unit tests unless a test override is set.
        if cfg!(test) && cli_override.is_none() {
            return;
        }
        let Ok(Some(session)) = self.journal.get_session(session_id) else {
            return;
        };
        if session.kind != BotSessionKind::Home || session.engine_mode != BotEngineMode::Structured
        {
            return;
        }
        let boundary_seq = session.context_boundary_seq;
        let epoch_items = self
            .journal
            .recent_conversation_excerpt(session_id, boundary_seq, None, 24)
            .unwrap_or_default();
        let Some(covered_through_seq) = epoch_items.last().map(|r| r.seq) else {
            return;
        };
        if lock(&self.precomputed_rollover_summaries)
            .get(&session_id)
            .is_some_and(|c| {
                c.boundary_seq == boundary_seq && c.covered_through_seq == covered_through_seq
            })
        {
            return;
        }
        if !lock(&self.in_flight_rollover_summaries).insert(session_id) {
            return;
        }
        let provider = session.provider;
        std::thread::Builder::new()
            .name(format!("krill-rollover-sum-{}", session_id.0))
            .spawn(move || {
                struct InFlightGuard {
                    mgr: Weak<BotsManager>,
                    sid: SessionId,
                }
                impl Drop for InFlightGuard {
                    fn drop(&mut self) {
                        if let Some(mgr) = self.mgr.upgrade() {
                            lock(&mgr.in_flight_rollover_summaries).remove(&self.sid);
                        }
                    }
                }
                let _guard = InFlightGuard {
                    mgr: mgr_weak.clone(),
                    sid: session_id,
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let Some(summary_text) = rollover::summarize_episode_cli_only(
                        &provider,
                        &epoch_items,
                        cli_override.as_deref(),
                    ) else {
                        return;
                    };
                    let Some(mgr) = mgr_weak.upgrade() else {
                        return;
                    };
                    if let Ok(Some(current)) = mgr.journal.get_session(session_id)
                        && current.context_boundary_seq == boundary_seq
                    {
                        lock(&mgr.precomputed_rollover_summaries).insert(
                            session_id,
                            PrecomputedEpisodeSummary {
                                boundary_seq,
                                covered_through_seq,
                                summary_text,
                            },
                        );
                    }
                }))
                .is_err()
                {
                    tracing::warn!(
                        session_id = session_id.0,
                        "idle rollover summary precompute panicked; isolated"
                    );
                }
            })
            .ok();
    }

    fn next_submission_id(&self, session_id: SessionId, fence: u64, ts: u64) -> String {
        let seq = self.submission_seq.fetch_add(1, Ordering::Relaxed);
        format!("sub-{}-{fence}-{ts}-{seq}", session_id.0)
    }

    /// Lazily wakes a structured driver (`ClaudeStreamDriver` or `CodexAppServerDriver`) for
    /// `session_id` if none is currently running. Never holds `BotRuntime` or `Registry` locks
    /// across child spawning or handshakes.
    fn ensure_structured_driver_awake(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session: &journal::JournalSessionRecord,
        ts: u64,
    ) -> Result<Arc<dyn structured::StructuredDriver>, runtime::BotStartError> {
        let sid = session.session_id;
        if let Some(existing) = self.structured.driver(sid) {
            return Ok(existing);
        }
        let canon = krill_proto::agent::canonical_id(&session.provider).to_owned();
        if !structured::supports_structured_provider(&canon) {
            return Err(runtime::BotStartError::Other(format!(
                "provider {canon} does not support structured engine"
            )));
        }
        let binary = if let Some(override_bin) = self.structured_binary_override(&canon) {
            Some(override_bin)
        } else {
            if !self.structured_spawn_permitted(registry, &canon) {
                return Err(runtime::BotStartError::Refused(
                    krill_proto::bots::BotSessionRefusal::host_unsupported(
                        "Daemon session holder is unavailable.",
                    ),
                ));
            }
            registry.resolve_bot_cli_for_structured(&canon)?
        };

        let home = krill_proto::bots::init_bot_home(self.store.root(), bot, None)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
        let soul = self.store.get_soul(&bot.id).unwrap_or_default();
        let memory = self.store.get_memory(&bot.id).unwrap_or_default();
        let launch_cwd = if !session.cwd.trim().is_empty() && Path::new(&session.cwd).is_dir() {
            PathBuf::from(&session.cwd)
        } else {
            runtime::resolve_launch_cwd(bot, &home, None)
        };
        let personal_home = session.kind == BotSessionKind::Home && session.link_id.is_none();
        let mut preamble = krill_proto::bots::build_session_preamble(
            bot,
            Some(&soul),
            Some(&memory),
            Some(&home),
            Some(&launch_cwd),
            personal_home,
        );
        runtime::apply_korean_thinking_directive(&mut preamble, registry.is_korean_ui());
        if session.kind == BotSessionKind::Home
            && session
                .context_boundary_id
                .starts_with(journal::ROLLOVER_BOUNDARY_PREFIX)
            && session
                .provider_handoff
                .as_ref()
                .is_none_or(|h| !h.context_required)
            && let Ok(Some(episode)) = self.journal.latest_episode(sid)
            && episode.trigger_reason != journal::EpisodeTriggerReason::ManualClear
        {
            let open_items = self
                .items
                .list_items(Some(&bot.id), None, false, true, ts)
                .unwrap_or_default();
            let dispatch_cwds = self.load_dispatch_cwds_for_items(&open_items);
            let tail_items = self
                .journal
                .recent_conversation_excerpt(
                    sid,
                    episode.item_seq_start.saturating_sub(1),
                    Some(episode.item_seq_end),
                    rollover::MAX_ROLLOVER_TAIL_TURNS,
                )
                .unwrap_or_default();
            if let Some(addendum) = rollover::build_rollover_context_addendum_with_dispatches(
                &open_items,
                &dispatch_cwds,
                Some(&episode),
                &tail_items,
            ) {
                preamble.push_str("\n\n");
                preamble.push_str(&addendum);
            }
        }
        if personal_home {
            let chats =
                self.runtime
                    .list_recent_chats(&self.store, registry, &bot.id, Some(sid), ts);
            if let Some(recent) = recent_chats::format_recent_chats_context(&bot.name, &chats, ts) {
                preamble.push_str("\n\n");
                preamble.push_str(&recent.text);
            }
        }

        if bot.connectors.composio.enabled {
            composio::resolve_and_register_composio_with_root(
                bot,
                &self.secrets,
                &self.tool_relay,
                Some(self.store.root()),
                &self.composio_base_url,
                ts,
            )
            .ok();
        }
        let grant = match self.tool_relay.prepare_launch_for_bot(bot) {
            Ok(Some(g)) => Some(g),
            Ok(None) => Some(
                self.tool_relay
                    .mint_grant_for_creds(&bot.id, vec!["krill".to_owned()])
                    .map_err(|err| {
                        runtime::BotStartError::Other(format!(
                            "failed to prepare bot tool relay: {err}"
                        ))
                    })?,
            ),
            Err(err) => {
                return Err(runtime::BotStartError::Other(format!(
                    "failed to prepare bot tool relay: {err}"
                )));
            }
        };
        let mcp_cfg =
            runtime::build_bot_mcp_launch_config(bot, &home, grant.as_ref(), &self.secrets);

        let mut extra_env: Vec<(String, String)> = vec![
            ("KRILL_BOT_ID".to_owned(), bot.id.as_str().to_owned()),
            (
                "KRILL_BOT_HOME".to_owned(),
                home.to_string_lossy().into_owned(),
            ),
        ];
        // Ensure loopback MCP calls bypass corporate HTTP proxies.
        let no_proxy_base = std::env::var("NO_PROXY")
            .or_else(|_| std::env::var("no_proxy"))
            .unwrap_or_default();
        let mut loopback_parts: Vec<String> = no_proxy_base
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        for host in ["127.0.0.1", "localhost", "::1"] {
            if !loopback_parts.iter().any(|p| p.eq_ignore_ascii_case(host)) {
                loopback_parts.push(host.to_owned());
            }
        }
        let joined_no_proxy = loopback_parts.join(",");
        extra_env.push(("NO_PROXY".to_owned(), joined_no_proxy.clone()));
        extra_env.push(("no_proxy".to_owned(), joined_no_proxy));

        if let Some(ref g) = grant {
            extra_env.push(("KRILL_BOT_TOOLS_URL".to_owned(), g.base_url.clone()));
            extra_env.push(("KRILL_BOT_TOOLS_TOKEN".to_owned(), (*g.token).clone()));
        }

        let mut mcp_config_path: Option<PathBuf> = None;
        let mut codex_config_overrides: BTreeMap<String, Value> = BTreeMap::new();
        let mut acp_mcp_servers: Vec<Value> = Vec::new();
        if canon == "claude"
            && (!mcp_cfg.http_servers.is_empty() || !mcp_cfg.stdio_servers.is_empty())
        {
            if let Ok(path) = crate::agent::claude::create_mcp_config(
                &self.state_dir,
                sid,
                &mcp_cfg.http_servers,
                &mcp_cfg.stdio_servers,
            ) {
                mcp_config_path = Some(path);
            }
        } else if canon == "codex"
            && (!mcp_cfg.http_servers.is_empty() || !mcp_cfg.stdio_servers.is_empty())
        {
            let mut servers_map = serde_json::Map::new();
            for (idx, srv) in mcp_cfg.http_servers.iter().enumerate() {
                let key: String = srv
                    .id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let key = if key.is_empty() {
                    format!("server_{idx}")
                } else {
                    key
                };
                let mut entry = serde_json::Map::new();
                entry.insert("url".to_owned(), Value::String(srv.url.clone()));
                if !srv.bearer_token.is_empty() {
                    let env_name = format!(
                        "KRILL_BOT_MCP_TOKEN_{}_{}",
                        idx,
                        key.to_ascii_uppercase().replace('-', "_")
                    );
                    extra_env.push((env_name.clone(), srv.bearer_token.clone()));
                    entry.insert("bearer_token_env_var".to_owned(), Value::String(env_name));
                }
                servers_map.insert(key, Value::Object(entry));
            }
            for srv in &mcp_cfg.stdio_servers {
                let Some((prog, cmd_args)) = srv.command.split_first() else {
                    continue;
                };
                let key: String = srv
                    .id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let key = if key.is_empty() {
                    "server".to_owned()
                } else {
                    key
                };
                let mut entry = serde_json::Map::new();
                entry.insert("command".to_owned(), Value::String(prog.clone()));
                if !cmd_args.is_empty() {
                    entry.insert(
                        "args".to_owned(),
                        Value::Array(cmd_args.iter().cloned().map(Value::String).collect()),
                    );
                }
                if !srv.env.is_empty() {
                    let mut names = Vec::with_capacity(srv.env.len());
                    for (k, v) in &srv.env {
                        extra_env.push((k.clone(), v.clone()));
                        names.push(Value::String(k.clone()));
                    }
                    entry.insert("env_vars".to_owned(), Value::Array(names));
                }
                servers_map.insert(key, Value::Object(entry));
            }
            if !servers_map.is_empty() {
                codex_config_overrides.insert("mcp_servers".to_owned(), Value::Object(servers_map));
            }
        } else if structured::acp::acp_spec(&canon).is_some()
            && (!mcp_cfg.http_servers.is_empty() || !mcp_cfg.stdio_servers.is_empty())
        {
            for srv in &mcp_cfg.http_servers {
                let mut headers = Vec::new();
                if !srv.bearer_token.is_empty() {
                    headers.push(serde_json::json!({
                        "name": "Authorization",
                        "value": format!("Bearer {}", srv.bearer_token),
                    }));
                }
                acp_mcp_servers.push(serde_json::json!({
                    "type": "http",
                    "name": srv.id,
                    "url": srv.url,
                    "headers": headers,
                }));
            }
            for srv in &mcp_cfg.stdio_servers {
                let Some((prog, cmd_args)) = srv.command.split_first() else {
                    continue;
                };
                let env_arr: Vec<Value> = srv
                    .env
                    .iter()
                    .map(|(k, v)| serde_json::json!({ "name": k, "value": v }))
                    .collect();
                acp_mcp_servers.push(serde_json::json!({
                    "name": srv.id,
                    "command": prog,
                    "args": cmd_args,
                    "env": env_arr,
                }));
            }
        }

        let account_home = session
            .account_home
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| registry.resolve_bot_account_home(&canon));
        let resume_native_id = session
            .provider_handles
            .iter()
            .rev()
            .find(|h| krill_proto::agent::canonical_id(&h.provider) == canon.as_str())
            .map(|h| h.native_id.clone());

        let cfg = structured::StructuredLaunchConfig {
            session_id: sid,
            provider: canon.clone(),
            binary,
            cwd: launch_cwd,
            account_home,
            model: session.model.clone().or_else(|| bot.model.clone()),
            effort: session.effort.clone().or_else(|| bot.effort.clone()),
            permission: session.permission_mode.unwrap_or(bot.permission_mode),
            permission_mode_override: None,
            append_system_prompt: Some(preamble),
            mcp_config_path,
            codex_config_overrides,
            acp_mcp_servers,
            context_boundary_id: session.context_boundary_id.clone(),
            resume_native_id,
            extra_env,
            extra_args: Vec::new(),
            search_path: None,
            control_timeout: None,
            initialize_timeout: None,
        };

        let driver = match self.structured.start_session(&cfg) {
            Ok(driver) => driver,
            Err(err) => {
                if let Some(ref g) = grant {
                    self.tool_relay.revoke_token(&g.token);
                }
                if err.kind() == io::ErrorKind::NotFound {
                    return Err(runtime::BotStartError::Refused(
                        krill_proto::bots::BotSessionRefusal::cli_not_installed(&canon),
                    ));
                }
                return Err(runtime::BotStartError::Refused(
                    krill_proto::bots::BotSessionRefusal::spawn_failed(&canon, err.to_string()),
                ));
            }
        };

        // The provider opened a new conversation instead of resuming: hand it the journal tail.
        if let Some(wanted) = cfg.resume_native_id.as_deref()
            && driver
                .native_session_id()
                .is_some_and(|got| !got.trim().is_empty() && got != wanted)
        {
            self.journal.require_context_handoff(sid, &canon, ts).ok();
        }

        if let Some(ref g) = grant {
            self.tool_relay
                .bind_grant_session(&g.token, sid, session.link_id.as_deref());
        }
        self.journal
            .update_session_lifecycle(
                sid,
                Some(BotEngineMode::Structured),
                BotSessionLifecycle::Live,
                FieldPatch::Clear,
                ts,
            )
            .ok();
        self.runtime.set_structured_live_state(
            sid,
            driver.pid(),
            grant.map(|g| g.token),
            &self.tool_relay,
        );
        Ok(driver)
    }

    /// Lazily wakes an `AtRest` structured bot session (or uses its live driver), commits the
    /// prompt submission to `bot_chat_submissions` BEFORE writing stdin, attaches a prioritized
    /// bounded cross-provider handoff when `provider_handoff.context_required == true`, and clears
    /// `context_required` ONLY after dispatch succeeds.
    fn load_dispatch_cwds_for_items(
        &self,
        items: &[krill_proto::bots::BotItem],
    ) -> HashMap<String, String> {
        let has_dispatch_link = items.iter().any(|item| {
            item.links
                .iter()
                .any(|link| matches!(link, krill_proto::bots::BotItemLink::Dispatch(_)))
        });
        if !has_dispatch_link
            || !self
                .state_dir
                .join(krill_proto::orchestration::ORCH_FILE)
                .exists()
        {
            return HashMap::new();
        }
        let Ok(store) = OrchestrationStore::load(&self.state_dir) else {
            return HashMap::new();
        };
        let mut out = HashMap::new();
        for dispatch in store.dispatches {
            let cwd = dispatch.cwd.trim();
            if !cwd.is_empty() {
                out.insert(dispatch.id, cwd.to_owned());
            }
        }
        out
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured owner prompt dispatch context"
    )]
    fn deliver_owner_prompt_structured(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        prompt: &str,
        steer: bool,
        link_id: Option<String>,
        mail_hop: u32,
    ) -> Result<u32, runtime::BotStartError> {
        self.deliver_prompt_structured_with_hooks(
            registry,
            bot,
            session_id,
            prompt,
            steer,
            link_id,
            mail_hop,
            PromptOrigin::Owner,
            None,
            None,
        )
        .map(|(pid, _seq)| pid)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured prompt dispatch context"
    )]
    fn deliver_prompt_structured(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        prompt: &str,
        steer: bool,
        link_id: Option<String>,
        mail_hop: u32,
    ) -> Result<u32, runtime::BotStartError> {
        self.deliver_prompt_structured_with_hooks(
            registry,
            bot,
            session_id,
            prompt,
            steer,
            link_id,
            mail_hop,
            PromptOrigin::NonOwner,
            None,
            None,
        )
        .map(|(pid, _seq)| pid)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured prompt dispatch with origin and turn_seq bind/rollback hooks"
    )]
    fn deliver_prompt_structured_with_hooks(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        prompt: &str,
        steer: bool,
        link_id: Option<String>,
        mail_hop: u32,
        origin: PromptOrigin,
        on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
        on_rollback: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<(u32, u64), runtime::BotStartError> {
        self.deliver_prompt_structured_with_context_and_hooks(
            registry,
            bot,
            session_id,
            prompt,
            None,
            if steer {
                MidTurn::Interrupt
            } else {
                MidTurn::Queue
            },
            link_id,
            mail_hop,
            origin,
            None,
            on_bound,
            on_rollback,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured prompt dispatch with model-only context, origin, delegation, and turn_seq hooks"
    )]
    fn deliver_prompt_structured_with_context_and_hooks(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        prompt: &str,
        model_context_prefix: Option<&str>,
        mid_turn: MidTurn,
        link_id: Option<String>,
        mail_hop: u32,
        origin: PromptOrigin,
        delegation_id: Option<&str>,
        mut on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
        mut on_rollback: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<(u32, u64), runtime::BotStartError> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Err(runtime::BotStartError::Other(
                "prompt must not be empty".to_owned(),
            ));
        }
        let ts = now_ms();

        // If an idle session has a pending staged switch, commit it before waking!
        if !self.is_session_busy_for_control(registry, session_id) {
            sync::apply_staged_switch_if_idle(self, registry, &bot.id, session_id, ts).ok();
        }

        let session = self
            .journal
            .get_session(session_id)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?
            .ok_or_else(|| {
                runtime::BotStartError::Other(format!(
                    "bot chat session {} not found",
                    session_id.0
                ))
            })?;

        // If the staged switch moved this session onto a PTY-only provider, wake via PTY fallback!
        if session.engine_mode != BotEngineMode::Structured {
            let pid = self.wake_at_rest_pty_session_with_hooks(
                registry,
                bot,
                session_id,
                Some(trimmed),
                ts,
                delegation_id,
                on_bound,
                on_rollback,
            )?;
            if mail_hop > 0 {
                self.runtime.set_active_mail_hop(session_id, mail_hop);
            }
            if origin == PromptOrigin::Owner {
                self.journal
                    .set_last_owner_message_at_ms(session_id, ts)
                    .ok();
            }
            let seq = self.runtime.active_turn_seq(session_id).unwrap_or(1);
            return Ok((pid, seq));
        }

        // ACP agents take no input during a turn: a second prompt would replace the running one, so
        // the message waits, and an interrupt ends the turn to let it through.
        let provider = krill_proto::agent::canonical_id(&session.provider);
        let takes_input = matches!(provider, "claude" | "codex" | "pi");
        let waits = mid_turn == MidTurn::Queue || !takes_input;
        // Claude joins a plain message to the running turn by itself; `steer` there means "now".
        let steer = !waits && (mid_turn == MidTurn::Interrupt || provider != "claude");

        // If a turn is already active and the message cannot or should not enter it, enqueue.
        if waits && !trimmed.starts_with('/') && self.runtime.turn_running(session_id) {
            if origin == PromptOrigin::Owner {
                self.journal
                    .set_last_owner_message_at_ms(session_id, ts)
                    .ok();
            }
            let seq = self.runtime.enqueue_structured_turn_with_delegation(
                session_id,
                trimmed.to_owned(),
                model_context_prefix,
                delegation_id,
                link_id,
                mail_hop,
            );
            if let Some(cb) = on_bound.as_mut() {
                cb(session_id, seq);
            }
            if mid_turn == MidTurn::Interrupt
                && let Some(driver) = self.structured.driver(session_id)
            {
                driver.interrupt().ok();
            }
            return Ok((self.effective_session_pid(registry, session_id), seq));
        }

        // Evaluate automatic session rollover ONLY for explicit owner messages on idle Home
        // Structured sessions (pure check — no CLI blocking, no driver stop yet).
        // Cross-provider handoffs (`provider_handoff.context_required`) take precedence.
        let rollover_decision =
            if origin == PromptOrigin::Owner && waits && !self.runtime.turn_running(session_id) {
                self.check_auto_rollover_home_session(&session, trimmed, ts)
            } else {
                None
            };

        let user_display_text =
            krill_proto::bots::parse_soul_onboarding_purpose(trimmed).unwrap_or(trimmed);

        // Crash-safe persistence ordering: when rolling over, commit the submission AND the
        // owner's user message FIRST so a crash during rollover never loses the message.
        // Cross-provider handoff paths leave `rollover_decision == None` and continue building
        // continuation context before appending the new user row.
        let (submission_id, session, pre_persisted) = if let Some(decision) = rollover_decision {
            let sub_id = self.next_submission_id(session_id, session.runtime_fence, ts);
            self.journal
                .create_submission(&sub_id, session_id, session.runtime_fence, trimmed, ts)
                .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
            let user_item = journal::JournalItemInput {
                item_key: format!("user:{sub_id}"),
                turn_id: sub_id.clone(),
                fence: session.runtime_fence,
                kind: journal::JournalItemKind::User,
                text: user_display_text.to_owned(),
                title: String::new(),
                tool_name: String::new(),
                tool_id: String::new(),
                file_path: String::new(),
                is_error: false,
                multi_select: false,
                options: Vec::new(),
                meta_json: "{}".to_owned(),
            };
            let user_seq = self
                .journal
                .append_item(session_id, &user_item, ts)
                .map_err(|err| {
                    self.journal
                        .mark_failed(&sub_id, &err.to_string(), now_ms())
                        .ok();
                    runtime::BotStartError::Other(err.to_string())
                })?;
            self.journal
                .set_last_owner_message_at_ms(session_id, ts)
                .ok();
            crate::mobile::pwa_rpc::notify_chat_session(session_id.0);

            let updated_session = self
                .execute_auto_rollover_home_session(&session, decision, user_seq, ts)
                .unwrap_or_else(|| {
                    self.journal
                        .get_session(session_id)
                        .ok()
                        .flatten()
                        .unwrap_or(session)
                });
            (Some(sub_id), updated_session, true)
        } else {
            (None, session, false)
        };

        let driver = match self.ensure_structured_driver_awake(registry, bot, &session, ts) {
            Ok(driver) => driver,
            Err(err) => {
                if let Some(ref sub_id) = submission_id {
                    self.journal
                        .mark_failed(sub_id, &err.message(), now_ms())
                        .ok();
                }
                return Err(err);
            }
        };
        let fresh_session = self
            .journal
            .get_session(session_id)
            .ok()
            .flatten()
            .unwrap_or(session);

        // Build bounded 128 KiB / 36K prioritized handoff BEFORE appending the new user item
        // (and ONLY for non-command user prompts when `context_required == true`).
        let mut attached_handoff = false;
        let mut wire_prompt = if !trimmed.starts_with('/')
            && let Some(ref handoff) = fresh_session.provider_handoff
            && handoff.context_required
        {
            let rows = self
                .journal
                .continuation_context(
                    session_id,
                    fresh_session.context_boundary_seq,
                    journal::DEFAULT_CONTINUATION_MAX_BYTES,
                    journal::DEFAULT_CONTINUATION_MAX_ROWS,
                )
                .unwrap_or_default();
            let items: Vec<krill_proto::agent_history::ChatItem> = rows
                .iter()
                .map(journal::JournalItemRecord::to_chat_item)
                .collect();
            let input = structured::handoff::HandoffInput {
                from_provider: &handoff.from_provider,
                to_provider: &handoff.to_provider,
                items: &items,
                cwd: (!fresh_session.cwd.trim().is_empty()).then_some(fresh_session.cwd.as_str()),
            };
            if let Some(built) = structured::handoff::build_handoff_context(&input) {
                attached_handoff = true;
                structured::handoff::prepend_handoff_to_prompt(&built.text, trimmed)
            } else {
                // Nothing prior to hand off; still mark satisfied once dispatch succeeds.
                attached_handoff = true;
                trimmed.to_owned()
            }
        } else {
            trimmed.to_owned()
        };

        // Must-Fix #3: Sync recent item events into the bot Home coordinator's model prompt only
        // (never polluting the user bubble in `bot-chats.db`), advancing the cursor only after
        // dispatch succeeds.
        let mut pending_sync_cursor: Option<u64> = None;
        if !trimmed.starts_with('/')
            && self.runtime.session_kind(session_id) == Some(BotSessionKind::Home)
        {
            let last_cursor = lock(&self.workroom_event_cursors)
                .get(&bot.id)
                .copied()
                .unwrap_or(0);
            if let Some((sync_block, next_cursor)) =
                workroom::build_home_item_events_sync_block(&self.items, &bot.id, last_cursor)
            {
                wire_prompt = format!("{sync_block}\n\n{wire_prompt}");
                pending_sync_cursor = Some(next_cursor);
            }
        }
        // Must-Fix #5: Prepend fenced reply context strictly to the model prompt only.
        if !trimmed.starts_with('/')
            && let Some(ctx_prefix) = model_context_prefix.filter(|s| !s.trim().is_empty())
        {
            wire_prompt = format!("{ctx_prefix}\n\n{wire_prompt}");
        }

        let submission_id = if let Some(sub_id) = submission_id {
            sub_id
        } else {
            let sub_id = self.next_submission_id(session_id, fresh_session.runtime_fence, ts);
            // 1. Commit submission BEFORE stdin write (crash-safe ledger).
            self.journal
                .create_submission(
                    &sub_id,
                    session_id,
                    fresh_session.runtime_fence,
                    trimmed,
                    ts,
                )
                .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;

            // 2. Append clean user bubble (NEVER showing raw handoff preamble or onboarding prompt in UI!).
            let user_item = journal::JournalItemInput {
                item_key: format!("user:{sub_id}"),
                turn_id: sub_id.clone(),
                fence: fresh_session.runtime_fence,
                kind: journal::JournalItemKind::User,
                text: user_display_text.to_owned(),
                title: String::new(),
                tool_name: String::new(),
                tool_id: String::new(),
                file_path: String::new(),
                is_error: false,
                multi_select: false,
                options: Vec::new(),
                meta_json: "{}".to_owned(),
            };
            self.journal.append_item(session_id, &user_item, ts).ok();
            if origin == PromptOrigin::Owner {
                self.journal
                    .set_last_owner_message_at_ms(session_id, ts)
                    .ok();
            }
            crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
            sub_id
        };
        let _ = pre_persisted;

        let fresh_memory = self.store.get_memory(&bot.id).ok();
        let (rollback, turn_seq) = match self.runtime.mark_structured_turn_started(
            session_id,
            &bot.id,
            fresh_memory.as_deref(),
            trimmed,
            &submission_id,
            link_id,
            mail_hop,
            ts,
        ) {
            Ok(started) => started,
            Err(err) => {
                // Fail the newly created `'queued'` submission immediately so it is never
                // orphaned and cannot wedge idle eviction.
                self.journal
                    .mark_failed(&submission_id, &err.message(), now_ms())
                    .ok();
                return Err(err);
            }
        };

        // Invoke `on_bound` BEFORE writing stdin so a fast `TurnFinished` on the child's stdout
        // reader thread never races ahead of group/external turn registration.
        if let Some(cb) = on_bound.as_mut() {
            cb(session_id, turn_seq);
        }

        self.journal.mark_dispatching(&submission_id, ts).ok();

        let send_res = self
            .structured
            .send_prompt(session_id, &submission_id, &wire_prompt, steer);
        match send_res {
            Ok(structured::StructuredSendOutcome::Accepted { .. }) => {
                if !trimmed.starts_with('/') {
                    registry.agent_control().clear_rate_limited(session_id);
                }
                // The turn now ends under the new message, so nothing else closes the older one.
                if let Some(joined) = rollback.joined_submission() {
                    self.journal.mark_completed(joined, now_ms()).ok();
                }
                if attached_handoff {
                    // Clear `context_required` ONLY AFTER dispatch succeeded!
                    self.journal
                        .clear_handoff_required(session_id, now_ms())
                        .ok();
                }
                if let Some(next_cursor) = pending_sync_cursor {
                    lock(&self.workroom_event_cursors).insert(bot.id.clone(), next_cursor);
                }
                self.runtime
                    .maybe_title_chat_from_prompt(&self.store, session_id, trimmed, false);
                Ok((driver.pid(), turn_seq))
            }
            Ok(structured::StructuredSendOutcome::ProvablyUnwritten { reason }) => {
                // Provably unwritten: stop dead child and retry once cleanly.
                self.structured
                    .stop_session(session_id, structured::DEFAULT_SHUTDOWN_TIMEOUT);
                match self.ensure_structured_driver_awake(registry, bot, &fresh_session, now_ms()) {
                    Ok(retry_driver) => match self.structured.send_prompt(
                        session_id,
                        &submission_id,
                        &wire_prompt,
                        steer,
                    ) {
                        Ok(structured::StructuredSendOutcome::Accepted { .. }) => {
                            if !trimmed.starts_with('/') {
                                registry.agent_control().clear_rate_limited(session_id);
                            }
                            if attached_handoff {
                                self.journal
                                    .clear_handoff_required(session_id, now_ms())
                                    .ok();
                            }
                            if let Some(next_cursor) = pending_sync_cursor {
                                lock(&self.workroom_event_cursors)
                                    .insert(bot.id.clone(), next_cursor);
                            }
                            self.runtime.maybe_title_chat_from_prompt(
                                &self.store,
                                session_id,
                                trimmed,
                                false,
                            );
                            Ok((retry_driver.pid(), turn_seq))
                        }
                        Ok(structured::StructuredSendOutcome::ProvablyUnwritten { reason: r2 }) => {
                            self.journal.mark_failed(&submission_id, &r2, now_ms()).ok();
                            self.runtime
                                .rollback_structured_turn_start(session_id, rollback);
                            if let Some(rb) = on_rollback.as_mut() {
                                rb(session_id, turn_seq);
                            }
                            Err(runtime::BotStartError::Other(r2))
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            self.journal
                                .mark_failed(&submission_id, &msg, now_ms())
                                .ok();
                            self.runtime
                                .rollback_structured_turn_start(session_id, rollback);
                            if let Some(rb) = on_rollback.as_mut() {
                                rb(session_id, turn_seq);
                            }
                            Err(runtime::BotStartError::Other(msg))
                        }
                    },
                    Err(err) => {
                        self.journal
                            .mark_failed(&submission_id, &reason, now_ms())
                            .ok();
                        self.runtime
                            .rollback_structured_turn_start(session_id, rollback);
                        if let Some(rb) = on_rollback.as_mut() {
                            rb(session_id, turn_seq);
                        }
                        Err(err)
                    }
                }
            }
            Err(err) => {
                let msg = err.to_string();
                self.journal
                    .mark_failed(&submission_id, &msg, now_ms())
                    .ok();
                self.runtime
                    .rollback_structured_turn_start(session_id, rollback);
                if let Some(rb) = on_rollback.as_mut() {
                    rb(session_id, turn_seq);
                }
                Err(runtime::BotStartError::Other(msg))
            }
        }
    }

    /// Lazily wakes an `AtRest` PTY-fallback bot session (`agy`/`pi`/`opencode`/custom) by
    /// spawning a real `krill-holder` PTY under the exact same reserved `SessionId`.
    fn wake_at_rest_pty_session(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        prompt: Option<&str>,
        ts: u64,
    ) -> Result<u32, runtime::BotStartError> {
        self.wake_at_rest_pty_session_with_hooks(
            registry, bot, session_id, prompt, ts, None, None, None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "PTY wake with optional delegation turn hooks"
    )]
    fn wake_at_rest_pty_session_with_hooks(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        prompt: Option<&str>,
        ts: u64,
        delegation_id: Option<&str>,
        on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
        on_rollback: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<u32, runtime::BotStartError> {
        let session = self
            .journal
            .get_session(session_id)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?
            .ok_or_else(|| {
                runtime::BotStartError::Other(format!(
                    "bot chat session {} not found",
                    session_id.0
                ))
            })?;
        let home = krill_proto::bots::init_bot_home(self.store.root(), bot, None)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
        let soul = self.store.get_soul(&bot.id).unwrap_or_default();
        let memory = self.store.get_memory(&bot.id).unwrap_or_default();
        let launch_cwd = if !session.cwd.trim().is_empty() && Path::new(&session.cwd).is_dir() {
            PathBuf::from(&session.cwd)
        } else {
            runtime::resolve_launch_cwd(bot, &home, None)
        };
        let personal_home = session.kind == BotSessionKind::Home && session.link_id.is_none();
        let mut preamble = krill_proto::bots::build_session_preamble(
            bot,
            Some(&soul),
            Some(&memory),
            Some(&home),
            Some(&launch_cwd),
            personal_home,
        );
        runtime::apply_korean_thinking_directive(&mut preamble, registry.is_korean_ui());
        let grant = match self.tool_relay.prepare_launch_for_bot(bot) {
            Ok(Some(g)) => Some(g),
            Ok(None) => Some(
                self.tool_relay
                    .mint_grant_for_creds(&bot.id, vec!["krill".to_owned()])
                    .map_err(|err| {
                        runtime::BotStartError::Other(format!(
                            "failed to prepare bot tool relay: {err}"
                        ))
                    })?,
            ),
            Err(err) => {
                return Err(runtime::BotStartError::Other(format!(
                    "failed to prepare bot tool relay: {err}"
                )));
            }
        };
        let mut extra_env: Vec<(Vec<u8>, Vec<u8>)> = vec![
            (
                b"KRILL_BOT_ID".to_vec(),
                bot.id.as_str().as_bytes().to_vec(),
            ),
            (
                b"KRILL_BOT_HOME".to_vec(),
                home.to_string_lossy().as_bytes().to_vec(),
            ),
        ];
        if let Some(ref g) = grant {
            extra_env.push((
                b"KRILL_BOT_TOOLS_URL".to_vec(),
                g.base_url.as_bytes().to_vec(),
            ));
            extra_env.push((
                b"KRILL_BOT_TOOLS_TOKEN".to_vec(),
                g.token.as_bytes().to_vec(),
            ));
        }
        let mut mcp_cfg =
            runtime::build_bot_mcp_launch_config(bot, &home, grant.as_ref(), &self.secrets);
        mcp_cfg.instructions = Some(preamble);

        let canon = krill_proto::agent::canonical_id(&session.provider).to_owned();
        let resume_native_id = session
            .provider_handles
            .iter()
            .rev()
            .find(|h| krill_proto::agent::canonical_id(&h.provider) == canon.as_str())
            .map(|h| h.native_id.clone());
        let account_home = session
            .account_home
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let (_sid, pid, _instructions_given) = registry
            .spawn_bot_agent_session_with_id(
                Some(session_id),
                &session.provider,
                session.model.as_deref().or(bot.model.as_deref()),
                session.effort.as_deref().or(bot.effort.as_deref()),
                session.permission_mode.unwrap_or(bot.permission_mode),
                &launch_cwd,
                extra_env,
                Some(&mcp_cfg),
                resume_native_id.as_deref(),
                account_home.as_deref(),
            )
            .inspect_err(|_| {
                if let Some(ref g) = grant {
                    self.tool_relay.revoke_token(&g.token);
                }
            })?;
        if let Some(ref g) = grant {
            self.tool_relay
                .bind_grant_session(&g.token, session_id, session.link_id.as_deref());
        }
        self.journal
            .update_session_lifecycle(
                session_id,
                Some(BotEngineMode::Pty),
                BotSessionLifecycle::Live,
                FieldPatch::Clear,
                ts,
            )
            .ok();
        self.runtime.takeover_binding_to_pty(
            session_id,
            pid,
            grant.map(|g| g.token),
            &self.tool_relay,
        );
        if let Some(text) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
            let mut outbound = text.to_owned();
            let mut attached_handoff = false;
            if !text.starts_with('/')
                && let Some(ref handoff) = session.provider_handoff
                && handoff.context_required
            {
                let rows = self
                    .journal
                    .continuation_context(
                        session_id,
                        session.context_boundary_seq,
                        journal::DEFAULT_CONTINUATION_MAX_BYTES,
                        journal::DEFAULT_CONTINUATION_MAX_ROWS,
                    )
                    .unwrap_or_default();
                let items: Vec<krill_proto::agent_history::ChatItem> = rows
                    .iter()
                    .map(journal::JournalItemRecord::to_chat_item)
                    .collect();
                if let Some(built) =
                    structured::handoff::build_handoff_context(&structured::handoff::HandoffInput {
                        from_provider: &handoff.from_provider,
                        to_provider: &handoff.to_provider,
                        items: &items,
                        cwd: (!session.cwd.trim().is_empty()).then_some(session.cwd.as_str()),
                    })
                {
                    outbound = structured::handoff::prepend_handoff_to_prompt(&built.text, text);
                }
                attached_handoff = true;
            }
            self.runtime.deliver_owner_prompt_with_hooks(
                registry,
                &self.store,
                &bot.id,
                session_id,
                &outbound,
                delegation_id,
                on_bound,
                on_rollback,
            )?;
            if attached_handoff {
                self.journal
                    .clear_handoff_required(session_id, now_ms())
                    .ok();
            }
        }
        Ok(pid)
    }

    /// Central downstream sink handling all [`structured::StructuredEvent`]s emitted by live
    /// `ClaudeStreamDriver` and `CodexAppServerDriver` instances.
    ///
    /// Runs on the driver's stdout reader thread; NEVER calls `stop_session` or waits on control
    /// RPCs inline (post-turn staged switches & queued drains are handed off to a tiny thread).
    fn on_structured_event(&self, event: structured::StructuredEvent) {
        let ts = now_ms();
        match event {
            structured::StructuredEvent::SessionInitialized {
                session_id,
                provider,
                native_id,
                account_home,
                ..
            } => {
                if !native_id.trim().is_empty() {
                    let account_home = account_home
                        .or_else(|| self.structured.session_account_home(session_id))
                        .map(|p| p.to_string_lossy().into_owned())
                        .or_else(|| {
                            self.journal
                                .get_session(session_id)
                                .ok()
                                .flatten()
                                .and_then(|rec| rec.account_home)
                        });
                    self.journal
                        .upsert_provider_handle(
                            session_id,
                            journal::ProviderHandle {
                                provider,
                                native_id,
                                leaf_uuid: None,
                                account_home,
                                updated_at_ms: ts,
                            },
                            ts,
                        )
                        .ok();
                }
                self.journal
                    .update_session_lifecycle(
                        session_id,
                        Some(BotEngineMode::Structured),
                        BotSessionLifecycle::Live,
                        FieldPatch::Unchanged,
                        ts,
                    )
                    .ok();
            }
            structured::StructuredEvent::StreamDelta {
                session_id,
                is_reasoning,
                ..
            } => {
                // Streaming preview is already buffered in memory (64 KiB cap) by `StructuredEngine`;
                // wake subscribed mobile feeds (80ms debounce inside `feed.rs`) with 0 SQLite I/O.
                if is_reasoning
                    && let Some(reg) = self.registry_weak().upgrade()
                    && let Some(stream) = self.structured.active_stream(session_id)
                    && !stream.reasoning.is_empty()
                {
                    reg.thinking_translator().warm_for_session(
                        Some(session_id),
                        &stream.reasoning,
                        true,
                    );
                }
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
            }
            structured::StructuredEvent::ItemCommitted {
                session_id,
                item_key,
                turn_id,
                item,
            } => {
                if item.kind == krill_proto::agent_history::ChatItemKind::Reasoning
                    && let Some(reg) = self.registry_weak().upgrade()
                {
                    reg.thinking_translator()
                        .warm_for_session(Some(session_id), &item.text, false);
                }
                let fence = self
                    .journal
                    .get_session(session_id)
                    .ok()
                    .flatten()
                    .map_or(1, |s| s.runtime_fence);
                let input =
                    journal::JournalItemInput::from_chat_item(item_key, turn_id, fence, &item);
                self.journal.append_item(session_id, &input, ts).ok();
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
            }
            structured::StructuredEvent::PromptEchoObserved { submission_id, .. } => {
                self.journal.mark_echo_observed(&submission_id, ts).ok();
            }
            structured::StructuredEvent::PermissionRequested { session_id, req } => {
                let session_rec = self.journal.get_session(session_id).ok().flatten();
                let fence = session_rec.as_ref().map_or(1, |s| s.runtime_fence);
                let pending_push = self.registry_weak().upgrade().and_then(|reg| {
                    if !reg.has_web_push_subscriptions() {
                        return None;
                    }
                    let bid = session_rec
                        .as_ref()
                        .map(|s| s.bot_id.clone())
                        .or_else(|| self.runtime.bot_for_session(session_id))?;
                    Some((
                        reg,
                        self.build_bot_permission_push(&bid, session_id, &req, ts),
                    ))
                });
                let kind = if req.kind.eq_ignore_ascii_case("question") {
                    journal::JournalItemKind::Question
                } else {
                    journal::JournalItemKind::Permission
                };
                if let Some(ref reg) = self.registry_weak().upgrade() {
                    if let Some(lane) = self.runtime.parallel_lane(session_id) {
                        self.ask_for_lane(reg, &lane, &req);
                    } else {
                        let active_seq = self.runtime.active_turn_seq(session_id);
                        self.on_delegation_session_needs_you(reg, session_id, active_seq, &req);
                    }
                }
                let input = journal::JournalItemInput {
                    item_key: format!("prompt:{}", req.request_id),
                    turn_id: String::new(),
                    fence,
                    kind,
                    text: req.text,
                    title: req.title,
                    tool_name: req.tool_name,
                    tool_id: req.request_id,
                    file_path: String::new(),
                    is_error: false,
                    multi_select: req.multi_select,
                    options: req.options,
                    meta_json: "{}".to_owned(),
                };
                self.journal.append_item(session_id, &input, ts).ok();
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
                if let Some((reg, notif)) = pending_push {
                    reg.notify_web_push(notif);
                }
            }
            structured::StructuredEvent::ContextUsage { session_id, usage } => {
                let proto_usage = usage.to_proto();
                let should_write = {
                    let mut cache = lock(&self.last_persisted_context_usage);
                    if cache.get(&session_id) == Some(&proto_usage) {
                        false
                    } else {
                        if cache.len() >= 256 && !cache.contains_key(&session_id) {
                            cache.clear();
                        }
                        cache.insert(session_id, proto_usage.clone());
                        true
                    }
                };
                if should_write {
                    self.journal
                        .set_context_usage(session_id, Some(&proto_usage), ts)
                        .ok();
                }
            }
            structured::StructuredEvent::RateLimited {
                session_id,
                reset_at_secs,
                message,
            } => {
                let now_secs = ts / 1_000;
                self.runtime
                    .set_rate_limit_pause(session_id, reset_at_secs, now_secs);
                self.journal
                    .update_session_lifecycle(
                        session_id,
                        None,
                        BotSessionLifecycle::Live,
                        FieldPatch::Set(message),
                        ts,
                    )
                    .ok();
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
            }
            structured::StructuredEvent::TurnFinished {
                session_id,
                turn_id,
                is_error,
                error_text,
                leaf_uuid,
            } => {
                if let Some(ref leaf) = leaf_uuid
                    && !leaf.trim().is_empty()
                    && let Ok(Some(rec)) = self.journal.get_session(session_id)
                {
                    let mut handles = rec.provider_handles;
                    let canon = krill_proto::agent::canonical_id(&rec.provider);
                    if let Some(last) = handles
                        .iter_mut()
                        .rev()
                        .find(|h| krill_proto::agent::canonical_id(&h.provider) == canon)
                    {
                        last.leaf_uuid = Some(leaf.clone());
                        last.updated_at_ms = ts;
                        self.journal
                            .set_provider_handles(session_id, &handles, ts)
                            .ok();
                    }
                }
                if let Some(sub_id) = self.runtime.active_submission_id(session_id) {
                    if is_error {
                        let err_str = error_text.as_deref().unwrap_or("turn failed");
                        self.journal.mark_failed(&sub_id, err_str, ts).ok();
                    } else {
                        self.journal.mark_completed(&sub_id, ts).ok();
                    }
                } else if is_error && !turn_id.trim().is_empty() {
                    let err_str = error_text.as_deref().unwrap_or("turn failed");
                    self.journal
                        .mark_late_turn_error(&turn_id, err_str, ts)
                        .ok();
                }
                if is_error {
                    let err_msg = error_text
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("turn failed")
                        .to_owned();
                    self.record_active_cron_error(session_id, &err_msg);
                    self.journal
                        .update_session_lifecycle(
                            session_id,
                            None,
                            BotSessionLifecycle::Live,
                            FieldPatch::Set(err_msg),
                            ts,
                        )
                        .ok();
                } else {
                    self.journal
                        .update_session_lifecycle(
                            session_id,
                            None,
                            BotSessionLifecycle::Live,
                            FieldPatch::Clear,
                            ts,
                        )
                        .ok();
                }
                let completed = if let Some(reg) = self.registry_weak().upgrade() {
                    self.runtime.on_structured_turn_finished_with_seq(
                        &reg,
                        &self.store,
                        self.connectors.get().map(Arc::as_ref),
                        Some(self.groups.as_ref()),
                        session_id,
                        is_error,
                        error_text.as_deref(),
                        ts,
                    )
                } else {
                    None
                };
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);

                // Hand off staged-switch auto-commit and queued-turn drain OFF the driver's stdout
                // reader thread so we never deadlock joining or awaiting the current driver.
                let delegation_error_copy = error_text.clone();
                if let Some((bot_id, completed_seq)) = completed {
                    let has_staged = self
                        .journal
                        .get_session(session_id)
                        .ok()
                        .flatten()
                        .is_some_and(|s| s.staged_switch.is_some());
                    let has_queued = self.runtime.has_queued_turns(session_id);
                    // Read here: the next turn may add rows before the thread gets to them.
                    let lane_turn = self.runtime.parallel_lane(session_id).map(|lane| {
                        let outcome = if is_error {
                            Err(error_text.unwrap_or_else(|| "turn failed".to_owned()))
                        } else {
                            Ok(self.lane_answer(session_id))
                        };
                        (lane, outcome)
                    });
                    if lane_turn.is_none()
                        && let Some(reg) = self.registry_weak().upgrade()
                    {
                        self.on_delegation_session_turn_finished(
                            &reg,
                            session_id,
                            completed_seq,
                            is_error,
                            delegation_error_copy.as_deref(),
                        );
                    }
                    if has_staged || has_queued || lane_turn.is_some() {
                        self.in_background("bot-post-turn", move |mgr, reg| {
                            let is_lane = lane_turn.is_some();
                            if let Some((lane, outcome)) = lane_turn {
                                mgr.finish_lane_turn(reg, session_id, &lane, outcome);
                            }
                            sync::apply_staged_switch_if_idle(
                                mgr,
                                reg,
                                &bot_id,
                                session_id,
                                now_ms(),
                            )
                            .ok();
                            if is_lane {
                                mgr.start_waiting_lanes(reg, &bot_id);
                            } else if let Some(claim) = mgr.claim_turn(session_id, "") {
                                mgr.run_queued_turn(reg, claim);
                            }
                        });
                    }
                }
            }
            structured::StructuredEvent::Exited {
                session_id,
                exit_code,
                unexpected,
            } => {
                let fence = self
                    .journal
                    .get_session(session_id)
                    .ok()
                    .flatten()
                    .map(|s| (s.runtime_fence, s.lifecycle));
                self.journal
                    .fail_all_active_for_session(
                        session_id,
                        fence.map(|(f, _)| f),
                        if unexpected {
                            "structured bot process exited unexpectedly"
                        } else {
                            "structured bot process stopped"
                        },
                        ts,
                    )
                    .ok();
                if unexpected && let Some(reg) = self.registry_weak().upgrade() {
                    let err = self.runtime.on_session_exited(
                        &reg,
                        &self.store,
                        self.connectors.get().map(Arc::as_ref),
                        Some(self.groups.as_ref()),
                        session_id,
                        exit_code,
                    );
                    if let Some(ref err_text) = err {
                        self.record_active_cron_error(session_id, err_text);
                        if let Some(lane) = self.runtime.parallel_lane(session_id) {
                            let failed = Err(err_text.clone());
                            self.in_background("bot-lane-exit", move |mgr, reg| {
                                mgr.finish_lane_turn(reg, session_id, &lane, failed);
                                if let Some(bot_id) = mgr.runtime.bot_for_session(session_id) {
                                    mgr.start_waiting_lanes(reg, &bot_id);
                                }
                            });
                        } else {
                            self.on_delegation_session_exited(&reg, session_id, err_text);
                        }
                    }
                    if !matches!(
                        fence.map(|(_, lc)| lc),
                        Some(BotSessionLifecycle::Closed | BotSessionLifecycle::PtyTakeover)
                    ) {
                        self.journal
                            .update_session_lifecycle(
                                session_id,
                                None,
                                BotSessionLifecycle::AtRest,
                                err.map_or(FieldPatch::Unchanged, FieldPatch::Set),
                                ts,
                            )
                            .ok();
                        self.runtime.set_binding_at_rest(session_id);
                        self.resume_queue(session_id);
                    }
                } else if !matches!(
                    fence.map(|(_, lc)| lc),
                    Some(BotSessionLifecycle::Closed | BotSessionLifecycle::PtyTakeover)
                ) {
                    self.journal
                        .update_session_lifecycle(
                            session_id,
                            None,
                            BotSessionLifecycle::AtRest,
                            FieldPatch::Unchanged,
                            ts,
                        )
                        .ok();
                    self.runtime.set_binding_at_rest(session_id);
                }
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
            }
        }
    }

    /// Piggybacked 60s idle eviction pass for live structured drivers (zero extra threads).
    pub(crate) fn maybe_evict_idle_structured_sessions(&self, ts_ms: u64) -> Vec<SessionId> {
        #[cfg(test)]
        let idle_after = match *lock(&self.idle_stop_override) {
            IdleStopTestOverride::Never => return Vec::new(),
            IdleStopTestOverride::After(d) => Some(d),
            IdleStopTestOverride::Unset => {
                let last = self.idle_evict_last_tick_ms.load(Ordering::Relaxed);
                if last != 0 && ts_ms.saturating_sub(last) < 60_000 {
                    return Vec::new();
                }
                self.idle_evict_last_tick_ms.store(ts_ms, Ordering::Relaxed);
                sync::read_structured_idle_stop_duration(&self.state_dir, self.store.root())
            }
        };
        #[cfg(not(test))]
        let idle_after = {
            let last = self.idle_evict_last_tick_ms.load(Ordering::Relaxed);
            if last != 0 && ts_ms.saturating_sub(last) < 60_000 {
                return Vec::new();
            }
            self.idle_evict_last_tick_ms.store(ts_ms, Ordering::Relaxed);
            sync::read_structured_idle_stop_duration(&self.state_dir, self.store.root())
        };
        let quiet = |sid: SessionId| {
            !self.is_busy(sid)
                && !self.runtime.has_queued_turns(sid)
                && !self.runtime.has_active_external_or_group_turn(sid)
                && !self.journal.has_active_submissions(sid).unwrap_or(false)
        };
        let mut evicted = self
            .structured
            .evict_idle_if(parallel::FINISHED_LANE_IDLE_STOP, |sid| {
                self.runtime.parallel_lane(sid).is_some() && quiet(sid)
            });
        if let Some(idle_after) = idle_after {
            evicted.extend(self.structured.evict_idle_if(idle_after, quiet));
        }
        for &sid in &evicted {
            self.journal
                .update_session_lifecycle(
                    sid,
                    None,
                    BotSessionLifecycle::AtRest,
                    FieldPatch::Unchanged,
                    ts_ms,
                )
                .ok();
            self.runtime.set_binding_at_rest(sid);
            self.spawn_idle_rollover_summary_precompute(sid);
            crate::mobile::pwa_rpc::notify_chat_session(sid.0);
        }
        evicted
    }

    /// Builds a [`BotChatStateSnapshot`] combining `BotChatJournal`, `StructuredEngine`, and
    /// `BotRuntime` state for `GetBotChatState` (118) and Mobile `bots.chat.state`.
    pub(crate) fn build_bot_chat_state_snapshot(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
    ) -> io::Result<BotChatStateSnapshot> {
        let bot = self.store.get_bot(bot_id)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("bot not found: {bot_id}"))
        })?;
        let jrec = self.journal.get_session(session_id)?;
        if let Some(ref rec) = jrec {
            if &rec.bot_id != bot_id {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("session {} belongs to another bot", session_id.0),
                ));
            }
        } else if !self.runtime.session_belongs_to_bot(session_id, bot_id) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "session {} is not bound to bot {}",
                    session_id.0,
                    bot_id.as_str()
                ),
            ));
        }

        let live_driver = self.structured.driver(session_id);
        let live_pty = registry.is_bot_session_live(session_id);
        let stream = self.structured.active_stream(session_id);
        let pending_prompt =
            self.structured
                .pending_prompt(session_id)
                .map(|p| BotPendingPromptRequest {
                    request_id: p.request_id,
                    kind: p.kind,
                    title: p.title,
                    text: p.text,
                    tool_name: p.tool_name,
                    options: p.options,
                    multi_select: p.multi_select,
                });

        let (engine_mode, lifecycle, active_agent_id, model, effort, perm, staged_switch, fence) =
            if let Some(rec) = jrec {
                let lc = if live_driver.is_some() {
                    BotSessionLifecycle::Live
                } else if live_pty {
                    if rec.lifecycle == BotSessionLifecycle::PtyTakeover {
                        BotSessionLifecycle::PtyTakeover
                    } else {
                        BotSessionLifecycle::Live
                    }
                } else {
                    rec.lifecycle
                };
                (
                    rec.engine_mode,
                    lc,
                    rec.provider,
                    rec.model,
                    rec.effort,
                    rec.permission_mode.unwrap_or(bot.permission_mode),
                    rec.staged_switch,
                    rec.runtime_fence,
                )
            } else {
                (
                    BotEngineMode::Pty,
                    if registry.is_session_closed(session_id) {
                        BotSessionLifecycle::Closed
                    } else {
                        BotSessionLifecycle::Live
                    },
                    krill_proto::agent::canonical_id(&bot.agent_id).to_owned(),
                    bot.model.clone(),
                    bot.effort.clone(),
                    bot.permission_mode,
                    None,
                    1,
                )
            };

        let working = if live_driver.is_some() {
            self.is_structured_session_working(session_id)
        } else if lifecycle == BotSessionLifecycle::AtRest {
            false
        } else {
            self.runtime.turn_running(session_id)
                || (live_pty && registry.agent_working(session_id))
        };

        let streaming_reasoning = stream
            .as_ref()
            .map_or_else(String::new, |s| s.reasoning.clone());
        let streaming_reasoning_translated = registry
            .thinking_translator()
            .translate_or_enqueue_for_session(Some(session_id), &streaming_reasoning, true);

        Ok(BotChatStateSnapshot {
            bot_id: bot_id.clone(),
            session_id,
            engine_mode,
            lifecycle,
            active_agent_id,
            model,
            effort,
            permission_mode: perm,
            working,
            staged_switch,
            pending_prompt,
            streaming_text: stream.as_ref().map_or_else(String::new, |s| s.text.clone()),
            streaming_reasoning,
            streaming_reasoning_translated,
            runtime_fence: fence,
        })
    }

    /// Handles `BotRpcRequest::SwitchBotSessionAgent` (tag 115).
    #[expect(
        clippy::too_many_arguments,
        reason = "in-place agent switch parameters"
    )]
    fn handle_switch_bot_session_agent(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        target_agent_id: &str,
        model: Option<String>,
        effort: Option<String>,
        permission_mode: Option<krill_proto::agent::Permission>,
        ts: u64,
    ) -> BotRpcResponse {
        if let Err(err) = validate_agent_profile(registry, target_agent_id) {
            return BotRpcResponse::Error(err);
        }
        let target_canon = krill_proto::agent::canonical_id(target_agent_id).to_owned();
        if let Err(err) = validate_bot_launch_overrides(
            registry,
            &target_canon,
            model.as_deref(),
            effort.as_deref(),
        ) {
            return BotRpcResponse::Error(err);
        }
        let bot = match self.store.get_bot(bot_id) {
            Ok(Some(b)) => b,
            Ok(None) => return BotRpcResponse::Error(format!("bot not found: {bot_id}")),
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        let session = match self.ensure_journal_session_for_binding(registry, &bot, session_id, ts)
        {
            Ok(rec) => rec,
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        let effective_perm = permission_mode
            .or(session.permission_mode)
            .unwrap_or(bot.permission_mode);
        if let Err(err) = sync::validate_provider_switch_approval(&target_canon, effective_perm) {
            return BotRpcResponse::Error(err);
        }

        let sync_lock = self.sync_locks.launch_sync_lock(bot_id);
        let sync_guard = lock(&sync_lock);
        let is_home = session.kind == BotSessionKind::Home;
        let home_lock = is_home.then(|| self.runtime.home_launch_lock(bot_id));
        let home_guard = home_lock.as_ref().map(|m| lock(m));

        if self.is_session_busy_for_control(registry, session_id) {
            let staged = StagedBotSwitch {
                agent_id: target_canon,
                model,
                effort,
                permission_mode: Some(effective_perm),
                model_label: None,
            };
            if let Err(err) = self
                .journal
                .set_staged_switch(session_id, Some(&staged), ts)
            {
                return BotRpcResponse::Error(err.to_string());
            }
            crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
            return match self.build_bot_chat_state_snapshot(registry, bot_id, session_id) {
                Ok(snap) => BotRpcResponse::BotChatState(Box::new(snap)),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            };
        }

        let same_provider =
            krill_proto::agent::canonical_id(&session.provider) == target_canon.as_str();
        let model_patch = match model {
            Some(m) if !m.trim().is_empty() => FieldPatch::Set(m),
            _ if same_provider => FieldPatch::Unchanged,
            _ => FieldPatch::Clear,
        };
        let effort_patch = match effort {
            Some(e) if !e.trim().is_empty() => FieldPatch::Set(e),
            _ if same_provider => FieldPatch::Unchanged,
            _ => FieldPatch::Clear,
        };
        let outcome = match sync::commit_in_place_session_switch(
            self,
            registry,
            &sync::InPlaceSwitchRequest {
                bot_id: bot_id.clone(),
                session_id,
                target_agent_id: target_canon,
                model: model_patch.clone(),
                effort: effort_patch.clone(),
                permission_mode: Some(effective_perm),
            },
            ts,
        ) {
            Ok(out) => out,
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        drop(home_guard);
        drop(sync_guard);

        if is_home {
            sync::keep_home_agent_switch_on_bot(
                self,
                bot_id,
                &outcome.session.provider,
                outcome
                    .session
                    .model
                    .clone()
                    .map_or(FieldPatch::Clear, FieldPatch::Set),
                outcome
                    .session
                    .effort
                    .clone()
                    .map_or(FieldPatch::Clear, FieldPatch::Set),
                outcome.session.permission_mode,
                ts,
            );
        }

        match self.build_bot_chat_state_snapshot(registry, bot_id, session_id) {
            Ok(snap) => BotRpcResponse::BotChatState(Box::new(snap)),
            Err(err) => BotRpcResponse::Error(err.to_string()),
        }
    }

    /// Handles `BotRpcRequest::ClearBotChat` (tag 116) and structured `/clear`.
    ///
    /// Stops any live child/PTY while keeping `session_id`, appends a `context_clear` hairline
    /// divider in `bot-chats.db`, bumps `runtime_fence`, stays `AtRest` (zero respawn), and bumps
    /// the bot's chat timestamp.
    pub(crate) fn clear_bot_chat_session(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        ts: u64,
    ) -> io::Result<BotChatStateSnapshot> {
        let bot = self.store.get_bot(bot_id)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("bot not found: {bot_id}"))
        })?;
        // `/clear` discards the conversation, so a legacy binding must not import it first.
        self.create_journal_session_for_binding(registry, &bot, None, session_id, ts)?;

        self.structured
            .stop_session(session_id, structured::DEFAULT_SHUTDOWN_TIMEOUT);
        if registry.is_session_live(session_id) {
            registry.kill_bot_session_keep_id(session_id);
        }
        self.on_delegation_session_canceled(registry, session_id, "chat context cleared");
        self.journal
            .fail_all_active_for_session(session_id, None, "chat context cleared", ts)
            .ok();
        self.runtime
            .clear_session_turn_state_for_clear(session_id, false);
        lock(&self.precomputed_rollover_summaries).remove(&session_id);
        lock(&self.last_persisted_context_usage).remove(&session_id);

        let _outcome = self
            .journal
            .clear_chat(session_id, Some("Context cleared"), ts)?;
        registry.record_bot_chat_cleared(session_id);
        // Touch bot's `updated_at_ms` so caches/UI notice the fresh chat boundary.
        self.store
            .update_bot(
                UpdateBotParams {
                    bot_id: bot_id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                ts,
            )
            .ok();

        crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
        self.build_bot_chat_state_snapshot(registry, bot_id, session_id)
    }

    /// Handles `BotRpcRequest::TakeoverBotTerminal` (tag 117): stops any live structured child and
    /// spawns a real `krill-holder` PTY under the **EXACT SAME `SessionId`** with `--resume <uuid>`
    /// / `codex resume <thread_id>`.
    fn handle_takeover_bot_terminal(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        force: bool,
        ts: u64,
    ) -> BotRpcResponse {
        let bot = match self.store.get_bot(bot_id) {
            Ok(Some(b)) => b,
            Ok(None) => return BotRpcResponse::Error(format!("bot not found: {bot_id}")),
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        if bot.paused {
            return runtime::BotStartError::Refused(
                krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
            )
            .into_rpc_response();
        }
        let session = match self.ensure_journal_session_for_binding(registry, &bot, session_id, ts)
        {
            Ok(rec) => rec,
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        if session.lifecycle == BotSessionLifecycle::Closed
            || registry.is_session_closed(session_id)
        {
            return BotRpcResponse::Error(format!("session {} is already closed", session_id.0));
        }

        // Idempotent: if a live PTY already runs under this exact SessionId, mark PtyTakeover and return it.
        if registry.is_bot_session_live(session_id) {
            self.journal
                .update_session_lifecycle(
                    session_id,
                    Some(BotEngineMode::Pty),
                    BotSessionLifecycle::PtyTakeover,
                    FieldPatch::Clear,
                    ts,
                )
                .ok();
            let pid = registry.session_pid(session_id).unwrap_or(0);
            return BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id,
                pid,
            };
        }

        if self.is_session_busy_for_control(registry, session_id) {
            if !force {
                return BotRpcResponse::Error(
                    "Cannot switch to terminal while a turn is active (busy); pass force=true to interrupt first."
                        .to_owned(),
                );
            }
            if let Some(driver) = self.structured.driver(session_id) {
                driver.interrupt().ok();
                std::thread::sleep(Duration::from_millis(150));
            }
        }

        // Flush latest native handle from the live structured driver before stopping it.
        if let Some(driver) = self.structured.driver(session_id)
            && let Some(native_id) = driver.native_session_id()
            && !native_id.trim().is_empty()
        {
            self.journal
                .upsert_provider_handle(
                    session_id,
                    journal::ProviderHandle {
                        provider: session.provider.clone(),
                        native_id,
                        leaf_uuid: None,
                        account_home: session.account_home.clone(),
                        updated_at_ms: ts,
                    },
                    ts,
                )
                .ok();
        }
        self.structured
            .stop_session(session_id, structured::DEFAULT_SHUTDOWN_TIMEOUT);

        // Reload fresh session (including flushed `provider_handles`) and spawn PTY under SAME SessionId.
        let fresh = self
            .journal
            .get_session(session_id)
            .ok()
            .flatten()
            .unwrap_or(session);
        let home = match krill_proto::bots::init_bot_home(self.store.root(), &bot, None) {
            Ok(h) => h,
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        let soul = self.store.get_soul(&bot.id).unwrap_or_default();
        let memory = self.store.get_memory(&bot.id).unwrap_or_default();
        let launch_cwd = if !fresh.cwd.trim().is_empty() && Path::new(&fresh.cwd).is_dir() {
            PathBuf::from(&fresh.cwd)
        } else {
            runtime::resolve_launch_cwd(&bot, &home, None)
        };
        let personal_home = fresh.kind == BotSessionKind::Home && fresh.link_id.is_none();
        let mut preamble = krill_proto::bots::build_session_preamble(
            &bot,
            Some(&soul),
            Some(&memory),
            Some(&home),
            Some(&launch_cwd),
            personal_home,
        );
        runtime::apply_korean_thinking_directive(&mut preamble, registry.is_korean_ui());
        if bot.connectors.composio.enabled {
            composio::resolve_and_register_composio_with_root(
                &bot,
                &self.secrets,
                &self.tool_relay,
                Some(self.store.root()),
                &self.composio_base_url,
                ts,
            )
            .ok();
        }
        let grant = match self.tool_relay.prepare_launch_for_bot(&bot) {
            Ok(Some(g)) => Some(g),
            Ok(None) => match self
                .tool_relay
                .mint_grant_for_creds(&bot.id, vec!["krill".to_owned()])
            {
                Ok(g) => Some(g),
                Err(err) => {
                    return BotRpcResponse::Error(format!(
                        "failed to prepare bot tool relay: {err}"
                    ));
                }
            },
            Err(err) => {
                return BotRpcResponse::Error(format!("failed to prepare bot tool relay: {err}"));
            }
        };
        let mut extra_env: Vec<(Vec<u8>, Vec<u8>)> = vec![
            (
                b"KRILL_BOT_ID".to_vec(),
                bot.id.as_str().as_bytes().to_vec(),
            ),
            (
                b"KRILL_BOT_HOME".to_vec(),
                home.to_string_lossy().as_bytes().to_vec(),
            ),
        ];
        if let Some(ref g) = grant {
            extra_env.push((
                b"KRILL_BOT_TOOLS_URL".to_vec(),
                g.base_url.as_bytes().to_vec(),
            ));
            extra_env.push((
                b"KRILL_BOT_TOOLS_TOKEN".to_vec(),
                g.token.as_bytes().to_vec(),
            ));
        }
        let mut mcp_cfg =
            runtime::build_bot_mcp_launch_config(&bot, &home, grant.as_ref(), &self.secrets);
        mcp_cfg.instructions = Some(preamble);

        let canon = krill_proto::agent::canonical_id(&fresh.provider).to_owned();
        let resume_native_id = fresh
            .provider_handles
            .iter()
            .rev()
            .find(|h| krill_proto::agent::canonical_id(&h.provider) == canon.as_str())
            .map(|h| h.native_id.clone());
        let account_home = fresh
            .account_home
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let spawn_res = registry.spawn_bot_agent_session_with_id(
            Some(session_id),
            &fresh.provider,
            fresh.model.as_deref().or(bot.model.as_deref()),
            fresh.effort.as_deref().or(bot.effort.as_deref()),
            fresh.permission_mode.unwrap_or(bot.permission_mode),
            &launch_cwd,
            extra_env,
            Some(&mcp_cfg),
            resume_native_id.as_deref(),
            account_home.as_deref(),
        );
        let (spawned_sid, pid, _instructions_given) = match spawn_res {
            Ok(ok) => ok,
            Err(err) => {
                if let Some(ref g) = grant {
                    self.tool_relay.revoke_token(&g.token);
                }
                return err.into_rpc_response();
            }
        };
        if let Some(ref g) = grant {
            self.tool_relay
                .bind_grant_session(&g.token, spawned_sid, fresh.link_id.as_deref());
        }
        self.journal
            .update_session_lifecycle(
                spawned_sid,
                Some(BotEngineMode::Pty),
                BotSessionLifecycle::PtyTakeover,
                FieldPatch::Clear,
                ts,
            )
            .ok();
        self.runtime.takeover_binding_to_pty(
            spawned_sid,
            pid,
            grant.map(|g| g.token),
            &self.tool_relay,
        );
        crate::mobile::pwa_rpc::notify_chat_session(spawned_sid.0);
        BotRpcResponse::SessionStarted {
            bot_id: bot_id.clone(),
            session_id: spawned_sid,
            pid,
        }
    }

    /// Handles `BotRpcRequest::RespondBotStructuredPrompt` (tag 119).
    #[expect(clippy::too_many_arguments, reason = "mirrors the RPC's fields")]
    fn handle_respond_bot_structured_prompt(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        request_id: &str,
        approved: bool,
        answer_text: Option<&str>,
        selected_options: &[String],
    ) -> BotRpcResponse {
        let belongs = self.runtime.session_belongs_to_bot(session_id, bot_id)
            || self
                .journal
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some_and(|s| &s.bot_id == bot_id);
        if !belongs {
            return BotRpcResponse::Error(format!(
                "session {} is not bound to bot {}",
                session_id.0,
                bot_id.as_str()
            ));
        }
        match self.structured.respond_prompt(
            session_id,
            request_id,
            approved,
            answer_text,
            selected_options,
        ) {
            Ok(()) => {
                self.lane_prompt_answered(registry, session_id);
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
                BotRpcResponse::Ok
            }
            Err(err) => BotRpcResponse::Error(err.to_string()),
        }
    }

    /// Handles `BotRpcRequest::InterruptBotTurn` (tag 120).
    fn handle_interrupt_bot_turn(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
    ) -> BotRpcResponse {
        let belongs = self.runtime.session_belongs_to_bot(session_id, bot_id)
            || self
                .journal
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some_and(|s| &s.bot_id == bot_id);
        if !belongs {
            return BotRpcResponse::Error(format!(
                "session {} is not bound to bot {}",
                session_id.0,
                bot_id.as_str()
            ));
        }
        // Stopping the turn of a parallel work stops the work.
        if let Some(stopped) = self.stop_open_lane(registry, session_id) {
            return match stopped {
                Ok(()) => BotRpcResponse::Ok,
                Err(err) => BotRpcResponse::Error(err.to_string()),
            };
        }
        if let Some(driver) = self.structured.driver(session_id) {
            match driver.interrupt() {
                Ok(()) => {
                    crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
                    return BotRpcResponse::Ok;
                }
                Err(err) => return BotRpcResponse::Error(err.to_string()),
            }
        }
        match registry.mobile_interrupt(session_id) {
            Ok(_) => {
                crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
                BotRpcResponse::Ok
            }
            Err(err) => BotRpcResponse::Error(err.to_string()),
        }
    }

    /// Handles `BotRpcRequest::CancelQueuedBotPrompt` (tag 125).
    /// Removes at most one queued turn matching `prompt.trim()` so duplicates stay intact.
    fn handle_cancel_queued_bot_prompt(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
    ) -> BotRpcResponse {
        let belongs = self.runtime.session_belongs_to_bot(session_id, bot_id)
            || self
                .journal
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some_and(|s| &s.bot_id == bot_id);
        if !belongs {
            return BotRpcResponse::Error(format!(
                "session {} is not bound to bot {}",
                session_id.0,
                bot_id.as_str()
            ));
        }
        let target = prompt.trim();
        if target.is_empty() {
            return BotRpcResponse::Error("queued prompt is empty".to_owned());
        }
        let removed = std::cell::Cell::new(false);
        let taken = self.runtime.take_queued_turns(session_id, |_, queued| {
            if !removed.get() && queued.trim() == target {
                removed.set(true);
                true
            } else {
                false
            }
        });
        if taken.is_empty() {
            return BotRpcResponse::Error(
                "prompt is already running or no longer queued".to_owned(),
            );
        }
        crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
        BotRpcResponse::Ok
    }

    /// Computes upcoming schedule / Look Around metadata for `bot` without re-reading `bots.json`.
    #[must_use]
    pub(crate) fn bot_upcoming_for(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        ts: u64,
    ) -> krill_proto::bots::BotUpcoming {
        let extras = self.store.settings_extras(&bot.id).unwrap_or_default();
        krill_proto::bots::BotUpcoming {
            items_seen_event_id: self.items.items_seen_event_id(&bot.id).unwrap_or(0),
            ..look_around::bot_upcoming_with_extras(
                bot,
                extras,
                &self.scheduler_state,
                |id| self.schedule_running(registry, &bot.id, id),
                ts,
            )
        }
    }

    /// Collects connector statuses across all active bots or one `bot_id`.
    #[must_use]
    pub(crate) fn connector_statuses(&self, bot_id: Option<&BotId>) -> Vec<BotConnectorStatus> {
        self.collect_connector_statuses(bot_id)
    }

    /// Lazily initializes and returns the Wave 2B [`ConnectorManager`].
    #[must_use]
    pub fn connector_manager(&self) -> &Arc<ConnectorManager> {
        self.connectors.get_or_init(|| {
            let bridge: Arc<dyn ConnectorBridge> = Arc::new(DaemonConnectorBridge {
                registry: self.registry_weak(),
                manager: self.self_weak.get().cloned().unwrap_or_default(),
            });
            let endpoints = ConnectorEndpoints {
                github: self.tracker_endpoints.github_api_base.clone(),
                linear: self.tracker_endpoints.linear_graphql_url.clone(),
                ..ConnectorEndpoints::default()
            };
            let cm = Arc::new(ConnectorManager::with_endpoints(bridge, endpoints));
            self.runtime.attach_connectors(Arc::downgrade(&cm));
            cm
        })
    }

    fn mcp_oauth_mgr(&self) -> &Arc<mcp_oauth::McpOAuthManager> {
        self.mcp_oauth
            .get_or_init(|| Arc::new(mcp_oauth::McpOAuthManager::new(Arc::clone(&self.secrets))))
    }

    fn google_checker(&self) -> &Arc<GoogleTriggerChecker> {
        self.google_poller.get_or_init(|| {
            let checker = Arc::new(GoogleTriggerChecker::new(
                Arc::clone(&self.store),
                Arc::clone(&self.secrets),
                Arc::clone(&self.items),
                self.google_endpoints.clone(),
            ));
            let reg_w = self.registry_weak();
            let mgr_w = self.self_weak.get().cloned().unwrap_or_default();
            checker.set_on_events(Arc::new({
                let reg_w = reg_w.clone();
                let mgr_w = mgr_w.clone();
                move |bot, events| {
                    if let (Some(reg), Some(mgr)) = (reg_w.upgrade(), mgr_w.upgrade()) {
                        mgr.dispatch_detected_events(&reg, bot, events, now_ms())
                    } else {
                        0
                    }
                }
            }));
            checker.set_on_new_items(Arc::new(move |bot, count| {
                if let (Some(reg), Some(mgr)) = (reg_w.upgrade(), mgr_w.upgrade()) {
                    let prompt = format!(
                        "[{count} new Google Workspace item(s) detected. Inspect `items_list` and act or summarize if important.]"
                    );
                    mgr.deliver_or_wake_bot_in(&reg, &bot.id, &prompt, now_ms())
                        .ok();
                }
            }));
            checker
        })
    }

    fn tracker_poller(&self) -> &Arc<TrackerPoller> {
        self.tracker_poller.get_or_init(|| {
            let poller = Arc::new(TrackerPoller::new(
                Arc::clone(&self.store),
                Arc::clone(&self.secrets),
                Arc::clone(&self.items),
                self.tracker_endpoints.clone(),
            ));
            let reg_w = self.registry_weak();
            let mgr_w = self.self_weak.get().cloned().unwrap_or_default();
            poller.set_on_events(Arc::new({
                let reg_w = reg_w.clone();
                let mgr_w = mgr_w.clone();
                move |bot, _source, events| {
                    if let (Some(reg), Some(mgr)) = (reg_w.upgrade(), mgr_w.upgrade()) {
                        mgr.dispatch_detected_events(&reg, bot, events, now_ms())
                    } else {
                        0
                    }
                }
            }));
            poller.set_on_new_items(Arc::new(move |bot, source, count| {
                if let (Some(reg), Some(mgr)) = (reg_w.upgrade(), mgr_w.upgrade()) {
                    let prompt = format!(
                        "[{count} new {} tracker item(s) synced. Review `items_list` for NeedsYou or open tasks.]",
                        source.as_str()
                    );
                    mgr.deliver_or_wake_bot_in(&reg, &bot.id, &prompt, now_ms())
                        .ok();
                }
            }));
            poller
        })
    }

    /// Dispatches any [`BotRpcRequest`] as owner (`Full`) with `catch_unwind` panic isolation.
    #[must_use]
    pub fn handle_rpc(&self, registry: &Registry, req: BotRpcRequest) -> BotRpcResponse {
        self.handle_rpc_for_peer(registry, None, false, req)
    }

    /// Dispatches any [`BotRpcRequest`] with explicit IPC session/observer context and `catch_unwind`.
    #[must_use]
    pub fn handle_rpc_for_peer(
        &self,
        registry: &Registry,
        peer_session: Option<SessionId>,
        is_observer: bool,
        req: BotRpcRequest,
    ) -> BotRpcResponse {
        // Unwrap `WithCapabilities` iteratively BEFORE entering the large `dispatch_rpc`
        // stack frame so dev builds never double-stack `dispatch_rpc` (LIVE-01 / CORE-05).
        let mut caps: Option<Vec<String>> = None;
        let mut depth = 0usize;
        let mut current = req;
        while let BotRpcRequest::WithCapabilities {
            capabilities,
            request,
        } = current
        {
            depth += 1;
            if depth > 1 {
                return BotRpcResponse::Error(
                    "nested WithCapabilities request is not allowed".to_owned(),
                );
            }
            caps = Some(capabilities);
            current = *request;
        }
        let req_kind = bot_rpc_variant_name(&current);
        let mut resp = if let Ok(resp) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let reuse_home = caps.as_ref().is_some_and(|tokens| {
                    tokens
                        .iter()
                        .any(|token| token == krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY)
                });
                let supports_structured =
                    caps.as_deref().is_some_and(client_supports_structured_bots);
                self.dispatch_rpc(
                    registry,
                    peer_session,
                    is_observer,
                    current,
                    reuse_home,
                    supports_structured,
                )
            })) {
            resp
        } else {
            tracing::warn!(rpc = req_kind, "bot RPC handler panicked; isolated");
            BotRpcResponse::Error("internal bot RPC panic".to_owned())
        };
        // L-04: Emit redacted structured diagnostics when a bot RPC fails or is refused.
        match &resp {
            BotRpcResponse::Error(msg) => {
                let err_kind = redacted_err_kind(msg);
                if is_expected_bot_rpc_error(msg) {
                    tracing::debug!(
                        rpc = req_kind,
                        kind = err_kind,
                        "bot RPC returned expected error"
                    );
                } else {
                    tracing::warn!(rpc = req_kind, kind = err_kind, "bot RPC returned error");
                }
            }
            BotRpcResponse::SessionRefused(refusal) => {
                tracing::warn!(
                    rpc = req_kind,
                    code = ?refusal.code,
                    "bot RPC refused session launch"
                );
            }
            _ => {}
        }
        if let Some(capabilities) = caps
            && !client_supports_item_waiting(&capabilities)
        {
            downgrade_response_for_legacy_client(&mut resp);
        }
        resp
    }

    /// Dispatches a [`BotRpcRequest`] while enforcing backward-compatible item downgrades for
    /// clients whose `capabilities` do not include [`krill_proto::bots::BOTS_ITEM_WAITING_CAPABILITY`].
    #[must_use]
    pub fn handle_rpc_for_peer_with_capabilities(
        &self,
        registry: &Registry,
        peer_session: Option<SessionId>,
        is_observer: bool,
        capabilities: &[String],
        req: BotRpcRequest,
    ) -> BotRpcResponse {
        let mut resp = self.handle_rpc_for_peer(registry, peer_session, is_observer, req);
        if !client_supports_item_waiting(capabilities) {
            downgrade_response_for_legacy_client(&mut resp);
        }
        resp
    }

    /// Records a direct owner prompt submitted to a live bot session (`SendInput` / mobile `Prompt`).
    pub fn on_owner_prompt_submitted(&self, session_id: SessionId, prompt: &str) {
        if let Some(reg) = self.registry_weak().upgrade() {
            self.ensure_runtime_rehydrated(&reg);
        }
        self.runtime
            .on_owner_prompt_submitted_with_store(Some(&self.store), session_id, prompt);
    }

    /// Registry-explicit variant of [`Self::on_owner_prompt_submitted`] so startup callers always
    /// rehydrate before `bind_self_arc` (`DAEMON-8`).
    pub(crate) fn on_owner_prompt_submitted_in(
        &self,
        registry: &Registry,
        session_id: SessionId,
        prompt: &str,
    ) {
        self.ensure_runtime_rehydrated(registry);
        self.runtime
            .on_owner_prompt_submitted_with_store(Some(&self.store), session_id, prompt);
    }

    /// Returns the owning [`BotId`] for `session_id` after ensuring persisted bindings are
    /// rehydrated (`DAEMON-2` / `DAEMON-8`).
    pub(crate) fn bot_id_for_session_in(
        &self,
        registry: &Registry,
        session_id: SessionId,
    ) -> Option<BotId> {
        self.ensure_runtime_rehydrated(registry);
        self.runtime.bot_for_session(session_id)
    }

    /// Builds a fenced model-only reply context header from an explicit `BotItem` ID and
    /// optional excerpt (`Action::Prompt`). Returns `None` when no valid item matches.
    #[must_use]
    pub(crate) fn build_model_reply_context(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        reply_to_item_id: Option<&str>,
        reply_to_excerpt: Option<&str>,
    ) -> Option<String> {
        workroom::build_model_reply_context_header(
            &self.items,
            registry.state_dir().as_deref(),
            bot_id,
            reply_to_item_id,
            reply_to_excerpt,
        )
    }

    /// Returns `true` if `session_id` is currently bound to a bot runtime session.
    pub(crate) fn is_bot_session(&self, session_id: SessionId) -> bool {
        self.runtime.is_bot_session(session_id)
    }

    /// Returns `true` while `session_id` has an active bot turn (`owner_turn_pending`).
    pub(crate) fn has_pending_turn(&self, session_id: SessionId) -> bool {
        self.runtime.turn_running(session_id)
    }

    /// Returns `true` while `session_id` has queued bot follow-up turns (`pending_turns`).
    pub(crate) fn has_queued_turns(&self, session_id: SessionId) -> bool {
        self.runtime.has_queued_turns(session_id)
    }

    /// Non-blocking quiescence check for idle hibernation re-validation under session locks.
    pub(crate) fn try_session_quiescent(&self, session_id: SessionId) -> Option<bool> {
        self.runtime.try_session_quiescent(session_id)
    }

    /// Routes an owner prompt through [`BotRuntime::deliver_owner_prompt`] (or lazy-wakes an
    /// `AtRest` / `Structured` bot session) after ensuring runtime bindings are rehydrated (`DAEMON-2`).
    pub(crate) fn deliver_owner_prompt_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
    ) -> Result<(), runtime::BotStartError> {
        self.deliver_or_resume_owner_prompt_with_pid_in(registry, bot_id, session_id, prompt)
            .map(|_| ())
    }

    /// Delivers an owner prompt to a live bot session, or transparently wakes/resumes an `AtRest`,
    /// `Structured`, or dormant PTY bot session with the prompt (`BOT-2`, `v0.5.20`).
    ///
    /// Returns `Ok(Some(new_sid))` when the session was transparently auto-resumed and rebound to
    /// `new_sid`, or `Ok(None)` when delivered to the same `session_id`.
    pub(crate) fn deliver_or_resume_owner_prompt_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
    ) -> Result<Option<SessionId>, runtime::BotStartError> {
        self.deliver_or_resume_owner_prompt_with_pid_in(registry, bot_id, session_id, prompt)
            .map(|resumed| resumed.map(|(sid, _pid)| sid))
    }

    /// Same as [`Self::deliver_or_resume_owner_prompt_in`], attaching an optional
    /// fenced `model_context_prefix` only to the model prompt (never to the `bot-chats.db`
    /// user bubble).
    pub(crate) fn deliver_or_resume_owner_prompt_with_context_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
        model_context_prefix: Option<&str>,
        steer: bool,
    ) -> Result<Option<SessionId>, runtime::BotStartError> {
        self.deliver_or_resume_owner_prompt_with_pid_and_context_in(
            registry,
            bot_id,
            session_id,
            prompt,
            model_context_prefix,
            steer,
        )
        .map(|resumed| resumed.map(|(sid, _pid)| sid))
    }

    /// Same as [`Self::deliver_or_resume_owner_prompt_in`], but also returns the resumed
    /// session's pid so RPC callers can report the rebind (`FLOW-4`).
    pub(crate) fn deliver_or_resume_owner_prompt_with_pid_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
    ) -> Result<Option<(SessionId, u32)>, runtime::BotStartError> {
        self.deliver_or_resume_owner_prompt_with_pid_and_context_in(
            registry, bot_id, session_id, prompt, None, false,
        )
    }

    fn deliver_or_resume_owner_prompt_with_pid_and_context_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
        model_context_prefix: Option<&str>,
        steer: bool,
    ) -> Result<Option<(SessionId, u32)>, runtime::BotStartError> {
        self.ensure_runtime_rehydrated(registry);
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Err(runtime::BotStartError::Other(
                "prompt must not be empty".to_owned(),
            ));
        }
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?
            .ok_or_else(|| {
                runtime::BotStartError::Other(format!("bot not found: {}", bot_id.as_str()))
            })?;
        // D-19: Always enforce `bot.paused` BEFORE delivering to a live session so paused bots
        // with still-live PTYs or structured drivers reject prompts consistently.
        if bot.paused {
            return Err(runtime::BotStartError::Refused(
                krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
            ));
        }
        // v0.5.20: Journal-backed `Structured` or `AtRest` sessions wake/dispatch in place on the
        // exact same `SessionId` without requiring a `krill-holder` PTY unless falling back to PTY.
        if let Ok(Some(jrec)) = self.journal.get_session(session_id)
            && jrec.lifecycle != BotSessionLifecycle::Closed
        {
            if &jrec.bot_id != bot_id {
                return Err(runtime::BotStartError::Other(format!(
                    "session {} belongs to another bot",
                    session_id.0
                )));
            }
            if trimmed.eq_ignore_ascii_case("/clear") || trimmed.eq_ignore_ascii_case("/new") {
                self.clear_bot_chat_session(registry, bot_id, session_id, now_ms())
                    .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
                return Ok(None);
            }
            if jrec.engine_mode == BotEngineMode::Structured {
                if model_context_prefix.is_none() && !steer {
                    self.take_owner_message(registry, &bot, &jrec, trimmed)?;
                    return Ok(None);
                }
                let (_pid, _seq) = self.deliver_prompt_structured_with_context_and_hooks(
                    registry,
                    &bot,
                    session_id,
                    trimmed,
                    model_context_prefix,
                    if steer {
                        MidTurn::Interrupt
                    } else {
                        MidTurn::Queue
                    },
                    None,
                    0,
                    PromptOrigin::Owner,
                    None,
                    None,
                    None,
                )?;
                return Ok(None);
            }
            if jrec.lifecycle == BotSessionLifecycle::AtRest {
                self.wake_at_rest_pty_session(registry, &bot, session_id, Some(trimmed), now_ms())?;
                return Ok(None);
            }
        }
        if registry.is_bot_session_live(session_id) {
            self.runtime
                .deliver_owner_prompt(registry, &self.store, bot_id, session_id, prompt)?;
            return Ok(None);
        }
        match self.runtime.bot_for_session(session_id) {
            Some(ref owner) if owner == bot_id => {}
            Some(_) => {
                return Err(runtime::BotStartError::Other(format!(
                    "session {} belongs to another bot",
                    session_id.0
                )));
            }
            None => {
                if self.runtime.was_recently_reset_home(session_id, bot_id) {
                    let home_lock = self.runtime.home_launch_lock(bot_id);
                    let _home_guard = lock(&home_lock);
                    if let Some(live_home_sid) =
                        self.runtime
                            .live_session_for_bot_since(registry, bot_id, bot.created_at_ms)
                    {
                        self.runtime.deliver_owner_prompt(
                            registry,
                            &self.store,
                            bot_id,
                            live_home_sid,
                            prompt,
                        )?;
                        let pid = self.runtime.session_pid(registry, live_home_sid);
                        return Ok(Some((live_home_sid, pid)));
                    }
                    if registry.is_holder_connected() {
                        let (new_sid, pid) = self.runtime.start_bot_session_with_kind(
                            registry,
                            &self.store,
                            &self.secrets,
                            &self.tool_relay,
                            &self.composio_base_url,
                            bot_id,
                            None,
                            Some(trimmed),
                            None,
                            BotSessionKind::Home,
                        )?;
                        return Ok(Some((new_sid, pid)));
                    }
                    return Err(runtime::BotStartError::Other(
                        "bot session is not running; resume or start the session first".to_owned(),
                    ));
                }
                return Err(runtime::BotStartError::Other(format!(
                    "session {} is not bound to bot {}",
                    session_id.0,
                    bot_id.as_str()
                )));
            }
        }
        let is_home_kind = self.runtime.session_kind(session_id) == Some(BotSessionKind::Home);
        let home_lock = is_home_kind.then(|| self.runtime.home_launch_lock(bot_id));
        let _home_guard = home_lock.as_ref().map(|m| lock(m));
        if registry.is_bot_session_live(session_id) {
            self.runtime
                .deliver_owner_prompt(registry, &self.store, bot_id, session_id, prompt)?;
            return Ok(None);
        }
        // D-01 / D-07: Only resume dormant sessions that still have persisted agent launch metadata
        // (`is_bot_session_resumable`); if resume fails or metadata is missing on a Home binding,
        // start a fresh Home session cleanly so 1:1 chat never loops on a dead binding.
        if !registry.is_session_closed(session_id) && registry.is_bot_session_resumable(session_id)
        {
            match registry.resume_bot_session_with_prompt(session_id, Some(trimmed)) {
                Ok((new_sid, pid)) => return Ok(Some((new_sid, pid))),
                Err(err) if is_home_kind && registry.is_holder_connected() => {
                    tracing::warn!(
                        bot_id = %bot_id,
                        session = session_id.0,
                        kind = redacted_err_kind(&err),
                        "dormant home bot session resume failed on SendBotChatPrompt; starting fresh Home session"
                    );
                }
                Err(err) => return Err(runtime::BotStartError::Other(err)),
            }
        }
        if is_home_kind && registry.is_holder_connected() {
            let (new_sid, pid) = self.runtime.start_bot_session_with_kind(
                registry,
                &self.store,
                &self.secrets,
                &self.tool_relay,
                &self.composio_base_url,
                bot_id,
                None,
                Some(trimmed),
                None,
                BotSessionKind::Home,
            )?;
            self.runtime.demote_home_binding(session_id);
            return Ok(Some((new_sid, pid)));
        }
        Err(runtime::BotStartError::Other(
            "bot session is not running; resume or start the session first".to_owned(),
        ))
    }

    /// Serializes `/clear` (or `/new`) delivery on a live or journal-backed bot session (`MODEL-2` / `MOB-5` / `v0.5.20`).
    pub(crate) fn clear_owner_chat_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        clear_cmd: &str,
    ) -> Result<(), runtime::BotStartError> {
        self.ensure_runtime_rehydrated(registry);
        if self.is_journal_or_structured_session(session_id) {
            self.clear_bot_chat_session(registry, bot_id, session_id, now_ms())
                .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
            return Ok(());
        }
        self.runtime
            .clear_owner_chat(registry, &self.store, bot_id, session_id, clear_cmd)
    }

    /// Opens or resumes a specific bot-bound session (including secondary `Chat` sessions)
    /// without hijacking `Home` (`BOT-5`).
    pub(crate) fn open_specific_bot_session_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: Option<&str>,
    ) -> Result<(SessionId, u32), runtime::BotStartError> {
        self.ensure_runtime_rehydrated(registry);
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?
            .ok_or_else(|| {
                runtime::BotStartError::Other(format!("bot not found: {}", bot_id.as_str()))
            })?;
        // Handle non-closed journal/structured/`AtRest` sessions first so mobile/desktop opens
        // never spawn duplicate PTY Home sessions or reject `AtRest` secondary chats as
        // "not resumable".
        if let Ok(Some(rec)) = self.journal.get_session(session_id)
            && rec.lifecycle != BotSessionLifecycle::Closed
        {
            if &rec.bot_id != bot_id {
                return Err(runtime::BotStartError::Other(format!(
                    "session {} belongs to another bot",
                    session_id.0
                )));
            }
            if rec.engine_mode == BotEngineMode::Structured
                || rec.lifecycle == BotSessionLifecycle::AtRest
            {
                let trimmed_prompt = prompt.map(str::trim).filter(|s| !s.is_empty());
                if let Some(p) = trimmed_prompt {
                    if bot.paused {
                        return Err(runtime::BotStartError::Refused(
                            krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                        ));
                    }
                    if p.eq_ignore_ascii_case("/clear") || p.eq_ignore_ascii_case("/new") {
                        self.clear_bot_chat_session(registry, bot_id, session_id, now_ms())
                            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?;
                        return Ok((session_id, 0));
                    }
                    let pid = if rec.engine_mode == BotEngineMode::Structured {
                        self.deliver_owner_prompt_structured(
                            registry,
                            &bot,
                            session_id,
                            p,
                            false,
                            rec.link_id.clone(),
                            0,
                        )?
                    } else {
                        self.wake_at_rest_pty_session(
                            registry,
                            &bot,
                            session_id,
                            Some(p),
                            now_ms(),
                        )?
                    };
                    return Ok((session_id, pid));
                }
                return Ok((session_id, self.effective_session_pid(registry, session_id)));
            }
        }
        match self.runtime.bot_for_session(session_id) {
            Some(ref owner) if owner == bot_id => {}
            Some(_) => {
                return Err(runtime::BotStartError::Other(format!(
                    "session {} belongs to another bot",
                    session_id.0
                )));
            }
            None => {
                if self.runtime.was_recently_reset_home(session_id, bot_id) {
                    let home_lock = self.runtime.home_launch_lock(bot_id);
                    let home_guard = lock(&home_lock);
                    if let Some(live_home_sid) =
                        self.runtime
                            .live_session_for_bot_since(registry, bot_id, bot.created_at_ms)
                    {
                        drop(home_guard);
                        if let Some(p) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
                            if bot.paused {
                                return Err(runtime::BotStartError::Refused(
                                    krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                                ));
                            }
                            self.runtime.deliver_owner_prompt(
                                registry,
                                &self.store,
                                bot_id,
                                live_home_sid,
                                p,
                            )?;
                        }
                        let pid = self.runtime.session_pid(registry, live_home_sid);
                        return Ok((live_home_sid, pid));
                    }
                    if bot.paused {
                        return Err(runtime::BotStartError::Refused(
                            krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                        ));
                    }
                    if structured::supports_structured_provider(&bot.agent_id) {
                        let trimmed_prompt = prompt.map(str::trim).filter(|s| !s.is_empty());
                        if trimmed_prompt.is_none()
                            || self.structured_spawn_permitted(registry, &bot.agent_id)
                        {
                            let new_sid = self.create_at_rest_bot_session(
                                registry,
                                &bot,
                                None,
                                BotSessionKind::Home,
                                None,
                                None,
                                now_ms(),
                            )?;
                            drop(home_guard);
                            let pid = if let Some(p) = trimmed_prompt {
                                self.deliver_owner_prompt_structured(
                                    registry, &bot, new_sid, p, false, None, 0,
                                )?
                            } else {
                                0
                            };
                            return Ok((new_sid, pid));
                        }
                    }
                    return self.runtime.start_bot_session_with_kind(
                        registry,
                        &self.store,
                        &self.secrets,
                        &self.tool_relay,
                        &self.composio_base_url,
                        bot_id,
                        None,
                        prompt.map(str::trim).filter(|s| !s.is_empty()),
                        None,
                        BotSessionKind::Home,
                    );
                }
                return Err(runtime::BotStartError::Other(format!(
                    "session {} is not bound to bot {}",
                    session_id.0,
                    bot_id.as_str()
                )));
            }
        }
        let is_home_kind = self.runtime.session_kind(session_id) == Some(BotSessionKind::Home);
        let home_lock = is_home_kind.then(|| self.runtime.home_launch_lock(bot_id));
        let home_guard = home_lock.as_ref().map(|m| lock(m));
        if registry.is_bot_session_live(session_id) {
            drop(home_guard);
            if let Some(p) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
                if bot.paused {
                    return Err(runtime::BotStartError::Refused(
                        krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                    ));
                }
                self.runtime
                    .deliver_owner_prompt(registry, &self.store, bot_id, session_id, p)?;
            }
            return Ok((session_id, registry.session_pid(session_id).unwrap_or(0)));
        }
        if bot.paused {
            return Err(runtime::BotStartError::Refused(
                krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
            ));
        }
        if !registry.is_session_closed(session_id) && registry.is_bot_session_resumable(session_id)
        {
            let trimmed_prompt = prompt.map(str::trim).filter(|s| !s.is_empty());
            if structured::supports_structured_provider(&bot.agent_id)
                && (trimmed_prompt.is_none()
                    || self.structured_spawn_permitted(registry, &bot.agent_id))
                && let Ok(rec) =
                    self.ensure_journal_session_for_binding(registry, &bot, session_id, now_ms())
            {
                let canon = krill_proto::agent::canonical_id(&bot.agent_id);
                self.journal
                    .update_session_lifecycle(
                        session_id,
                        Some(BotEngineMode::Structured),
                        BotSessionLifecycle::AtRest,
                        FieldPatch::Unchanged,
                        now_ms(),
                    )
                    .ok();
                self.runtime.sync_binding_after_switch(
                    session_id,
                    if rec.provider.is_empty() {
                        canon
                    } else {
                        &rec.provider
                    },
                    BotEngineMode::Structured,
                    BotSessionLifecycle::AtRest,
                );
                drop(home_guard);
                let pid = if let Some(p) = trimmed_prompt {
                    self.deliver_owner_prompt_structured(
                        registry, &bot, session_id, p, false, None, 0,
                    )?
                } else {
                    0
                };
                return Ok((session_id, pid));
            }
            match registry.resume_bot_session_with_prompt(session_id, prompt) {
                Ok(res) => return Ok(res),
                Err(err) if is_home_kind => {
                    tracing::warn!(
                        bot_id = %bot_id,
                        session = session_id.0,
                        kind = redacted_err_kind(&err),
                        "dormant home bot session resume failed on OpenBotSession; starting fresh Home session"
                    );
                }
                Err(err) => return Err(runtime::BotStartError::Other(err)),
            }
        }
        if is_home_kind {
            if structured::supports_structured_provider(&bot.agent_id) {
                let trimmed_prompt = prompt.map(str::trim).filter(|s| !s.is_empty());
                if trimmed_prompt.is_none()
                    || self.structured_spawn_permitted(registry, &bot.agent_id)
                {
                    let new_sid = self.create_at_rest_bot_session(
                        registry,
                        &bot,
                        None,
                        BotSessionKind::Home,
                        None,
                        None,
                        now_ms(),
                    )?;
                    self.runtime.demote_home_binding(session_id);
                    drop(home_guard);
                    let pid = if let Some(p) = trimmed_prompt {
                        self.deliver_owner_prompt_structured(
                            registry, &bot, new_sid, p, false, None, 0,
                        )?
                    } else {
                        0
                    };
                    return Ok((new_sid, pid));
                }
            }
            let (new_sid, pid) = self.runtime.start_bot_session_with_kind(
                registry,
                &self.store,
                &self.secrets,
                &self.tool_relay,
                &self.composio_base_url,
                bot_id,
                None,
                prompt,
                None,
                BotSessionKind::Home,
            )?;
            self.runtime.demote_home_binding(session_id);
            return Ok((new_sid, pid));
        }
        Err(runtime::BotStartError::Other(
            "bot session is not resumable; start a new chat instead".to_owned(),
        ))
    }

    /// Hook event notification forwarded from [`Registry`] (fast-paths out for non-bot sessions).
    pub fn on_hook_event(&self, registry: &Registry, session_id: SessionId, event: &HookEvent) {
        self.ensure_runtime_rehydrated(registry);
        if !self.runtime.is_bot_session(session_id) {
            return;
        }
        // D-02: Invalidate negative transcript lookup cache when a bot hook arrives (especially
        // `Stop`), so both `extract_final_reply` and desktop `chat_poll` see Turn-1 transcripts.
        crate::agent_history::chat::invalidate_negative_transcript_cache();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let turn_err = self.runtime.on_hook_event_with_groups(
                registry,
                &self.store,
                self.connectors.get().map(Arc::as_ref),
                Some(self.groups.as_ref()),
                session_id,
                event,
            );
            if let Some(err_text) = turn_err {
                self.record_active_cron_error(session_id, &err_text);
            }
        }))
        .ok();
    }

    /// Finalizes a hookless bot turn when `status::monitor` infers `Working -> Done` (`DAEMON-7`).
    pub fn on_inferred_turn_done(&self, registry: &Registry, session_id: SessionId) {
        self.ensure_runtime_rehydrated(registry);
        if !self.runtime.is_bot_session(session_id) {
            return;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.runtime.on_inferred_turn_done(
                registry,
                &self.store,
                self.connectors.get().map(Arc::as_ref),
                Some(self.groups.as_ref()),
                session_id,
            );
        }))
        .ok();
    }

    /// Finalizes/fails an in-flight bot turn when the session's agent exits (`agent_exited` or
    /// non-closing `on_exited`, `DAEMON-7`).
    pub fn on_session_exited(
        &self,
        registry: &Registry,
        session_id: SessionId,
        exit_code: Option<i32>,
    ) {
        self.ensure_runtime_rehydrated(registry);
        if !self.runtime.is_bot_session(session_id) {
            return;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let turn_err = self.runtime.on_session_exited(
                registry,
                &self.store,
                self.connectors.get().map(Arc::as_ref),
                Some(self.groups.as_ref()),
                session_id,
                exit_code,
            );
            if let Some(err_text) = turn_err {
                self.record_active_cron_error(session_id, &err_text);
            }
        }))
        .ok();
    }

    fn record_active_cron_error(&self, session_id: SessionId, err_text: &str) {
        let matching_scheds: Vec<(BotId, String)> = lock(&self.active_cron_sessions)
            .iter()
            .filter(|(_, sid)| **sid == session_id)
            .map(|((bid, sched_id), _)| (bid.clone(), sched_id.clone()))
            .collect();
        let ts = now_ms();
        for (bid, sched_id) in matching_scheds {
            let refusal = self
                .store
                .get_bot(&bid)
                .ok()
                .flatten()
                .and_then(|bot| classify_turn_error_refusal(&bot.agent_id, err_text));
            self.scheduler_state
                .record_schedule_error(&bid, &sched_id, err_text.to_owned(), refusal, ts)
                .ok();
        }
    }

    /// Prepares bot launch inputs when `old` is a bot session switching accounts to `new`.
    pub(crate) fn prepare_account_switch_launch(
        &self,
        old: SessionId,
        new: SessionId,
        launch_cwd: &std::path::Path,
    ) -> Result<Option<runtime::BotAccountSwitchLaunch>, String> {
        self.runtime.prepare_account_switch_launch(
            &self.store,
            &self.secrets,
            &self.tool_relay,
            &self.composio_base_url,
            old,
            new,
            launch_cwd,
        )
    }

    /// Prepares bot launch inputs when `old` is a cold/exited bot session resuming into `new`.
    pub(crate) fn prepare_resume_launch(
        &self,
        old: SessionId,
        new: SessionId,
        launch_cwd: &std::path::Path,
        stored_instructions: Option<&str>,
        stored_launched_at_ms: u64,
    ) -> Result<Option<runtime::BotAccountSwitchLaunch>, String> {
        self.runtime.prepare_resume_launch(
            &self.store,
            &self.secrets,
            &self.tool_relay,
            &self.composio_base_url,
            old,
            new,
            launch_cwd,
            stored_instructions,
            stored_launched_at_ms,
        )
    }

    /// Rebinds a bot session across runtime bindings, active group turns, external links, and
    /// cron tracking. Returns `Some(ReboundBotSession)` if `old` was bound to a bot.
    ///
    /// Pass `wait_for_ready = true` when rebinding onto a freshly resumed session (`DAEMON-9`),
    /// and `false` when rolling back to an already-running predecessor session.
    pub(crate) fn rebind_session(
        &self,
        registry: &Registry,
        old: SessionId,
        new: SessionId,
        new_pid: u32,
        new_token: Option<zeroize::Zeroizing<String>>,
        wait_for_ready: bool,
    ) -> Option<runtime::ReboundBotSession> {
        self.rebind_session_with_prompt(
            registry,
            old,
            new,
            new_pid,
            new_token,
            wait_for_ready,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "session rebind with prompt context"
    )]
    pub(crate) fn rebind_session_with_prompt(
        &self,
        registry: &Registry,
        old: SessionId,
        new: SessionId,
        new_pid: u32,
        new_token: Option<zeroize::Zeroizing<String>>,
        wait_for_ready: bool,
        initial_prompt: Option<&str>,
    ) -> Option<runtime::ReboundBotSession> {
        self.rebind_session_with_prompt_and_bound(
            registry,
            old,
            new,
            new_pid,
            new_token,
            wait_for_ready,
            initial_prompt,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "session rebind with prompt and pre-delivery bind hook"
    )]
    pub(crate) fn rebind_session_with_prompt_and_bound(
        &self,
        registry: &Registry,
        old: SessionId,
        new: SessionId,
        new_pid: u32,
        new_token: Option<zeroize::Zeroizing<String>>,
        wait_for_ready: bool,
        initial_prompt: Option<&str>,
        on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Option<runtime::ReboundBotSession> {
        let rebound = self.runtime.rebind_session_with_prompt_and_bound(
            Some(registry),
            Some(&self.store),
            old,
            new,
            new_pid,
            new_token,
            wait_for_ready,
            initial_prompt,
            on_bound,
        )?;
        if let Some(ref link_id) = rebound.link_id {
            self.store.bind_link_session(link_id, new, now_ms()).ok();
        }
        self.groups.rebind_session(old, new);
        if let Some(connectors) = self.connectors.get() {
            connectors.rebind_session(old, new);
        }
        // FLOW-11: offer cards and items asked from `old` follow the chat to `new`.
        self.store.rebind_offer_session(old.0, new.0).ok();
        self.items.rebind_chat_session(old, new).ok();
        for sid in lock(&self.active_cron_sessions).values_mut() {
            if *sid == old {
                *sid = new;
            }
        }
        Some(rebound)
    }

    /// Registers a resumed bot session whose prior binding was missing from disk.
    #[expect(
        clippy::too_many_arguments,
        reason = "adopted resumed session with prompt"
    )]
    pub(crate) fn adopt_resumed_session_with_prompt(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        pid: u32,
        launch_token: Option<zeroize::Zeroizing<String>>,
        created_at_ms: u64,
        initial_prompt: Option<&str>,
    ) {
        self.adopt_resumed_session_with_prompt_and_bound(
            registry,
            bot_id,
            session_id,
            pid,
            launch_token,
            created_at_ms,
            initial_prompt,
            None,
        );
    }

    /// Registers a resumed bot session whose prior binding was missing from disk.
    #[expect(
        clippy::too_many_arguments,
        reason = "adopted resumed session with prompt and pre-delivery bind hook"
    )]
    pub(crate) fn adopt_resumed_session_with_prompt_and_bound(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        pid: u32,
        launch_token: Option<zeroize::Zeroizing<String>>,
        created_at_ms: u64,
        initial_prompt: Option<&str>,
        on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
    ) {
        self.runtime.adopt_resumed_session_with_prompt_and_bound(
            Some(registry),
            &self.store,
            bot_id,
            session_id,
            pid,
            launch_token,
            created_at_ms,
            initial_prompt,
            on_bound,
        );
    }

    /// Revokes an ephemeral bot tool relay launch token.
    pub(crate) fn revoke_launch_token(&self, token: Option<&zeroize::Zeroizing<String>>) {
        if let Some(tok) = token {
            self.tool_relay.revoke_token(tok.as_str());
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn runtime_for_test(&self) -> &runtime::BotRuntime {
        &self.runtime
    }

    /// Unified session removal cleanup helper (`DAEMON-11`): tears down runtime bindings,
    /// tool relay token, active group turns, connector router state, cron session tracking,
    /// external conversation link bindings, and daemon chat turn log.
    pub(crate) fn cleanup_removed_session(&self, session_id: SessionId, ts: u64) {
        if let Some(reg) = self.registry_weak().upgrade() {
            self.on_delegation_session_canceled(&reg, session_id, "session stopped or removed");
        }
        self.cancel_removed_lane(session_id);
        self.runtime
            .on_session_removed(&self.tool_relay, session_id);
        self.groups.on_session_removed(session_id);
        if let Some(connectors) = self.connectors.get() {
            connectors.on_session_removed(session_id);
        }
        lock(&self.active_cron_sessions).retain(|_, &mut sid| sid != session_id);
        lock(&self.precomputed_rollover_summaries).remove(&session_id);
        lock(&self.last_persisted_context_usage).remove(&session_id);
        self.store.unbind_session_links(session_id, ts).ok();
        chat_log::remove_log(&self.state_dir, session_id);
    }

    /// Session cleanup hook forwarded from [`Registry::remove`].
    pub fn on_session_removed(&self, registry: Option<&Registry>, session_id: SessionId) {
        if let Some(reg) = registry {
            self.ensure_runtime_rehydrated(reg);
        }
        self.cleanup_removed_session(session_id, now_ms());
    }

    /// Periodic scheduler tick called on an independent bot scheduler loop ONLY when bots exist.
    pub fn tick_periodic(&self, registry: &Registry, now: SystemTime) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.boot_recover(registry);

            let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let ts_ms = secs.saturating_mul(1_000);
            let minute = secs / 60;

            let Ok(bots) = self.store.list_bots() else {
                return;
            };
            if bots.is_empty() {
                return;
            }

            self.reconcile_enabled_workers_for(&bots);
            // v0.5.20: Piggyback 60s idle eviction for live structured drivers onto the existing
            // bot scheduler tick (zero extra threads).
            self.maybe_evict_idle_structured_sessions(ts_ms);
            // D-05: Reconcile any hookless bot session whose `AgentState::Done` settled without
            // emitting a `Working -> Done` monitor edge so `owner_turn_pending` & queues unstick.
            self.runtime.reconcile_settled_hookless_turns(
                registry,
                &self.store,
                self.connectors.get().map(Arc::as_ref),
                Some(self.groups.as_ref()),
            );
            let pending_cuts = self.runtime.pending_unnotified_restart_cuts();
            if !pending_cuts.is_empty() {
                self.report_pending_restart_cuts(&pending_cuts);
            }
            if self.runtime.has_pending_rate_limit_pauses() {
                let auto_continue_enabled =
                    crate::rejoin::recovery::read_chat_auto_continue_setting(&self.state_dir);
                if auto_continue_enabled {
                    let home = crate::usage::accounts::default_home();
                    let accounts_snap =
                        crate::usage::accounts::refresh_accounts(&home, Some(&self.state_dir));
                    self.poll_rate_limit_auto_continues_in(
                        registry,
                        auto_continue_enabled,
                        &accounts_snap,
                        secs,
                    );
                }
            }

            for bot in &bots {
                if bot.paused {
                    continue;
                }
                // Messages left waiting by a restart, a pause or a failed start.
                self.start_waiting_lanes(registry, &bot.id);
                for sid in self.runtime.session_ids_for_bot(&bot.id) {
                    self.resume_queue(sid);
                }
                let bot_tz = bot
                    .schedules
                    .iter()
                    .find_map(|s| {
                        s.timezone
                            .as_deref()
                            .filter(|tz| look_around::cron_calendar_for_tz(0, Some(tz)).is_ok())
                            .map(ToOwned::to_owned)
                    })
                    .or_else(look_around::local_tz);
                let bot_tz = bot_tz.as_deref();
                let extras = self.store.settings_extras(&bot.id).unwrap_or_default();
                if bot.memory_tidy.enabled
                    && self
                        .scheduler_state
                        .tidy_is_due(&bot.id, extras.tidy_every, bot_tz, ts_ms)
                    && self
                        .memory_tidy_tracker
                        .is_due(&bot.id, extras.tidy_every, bot_tz, ts_ms)
                    && lock(&self.in_flight_tidies).insert(bot.id.clone())
                {
                    self.memory_tidy_tracker.record(&bot.id, ts_ms);
                    self.spawn_scheduled_memory_tidy(bot.id.clone(), bot.slug.as_str(), ts_ms);
                }
                if bot.look_around.enabled
                    && self.scheduler_state.look_around_is_due(
                        &bot.id,
                        extras.look_around_every,
                        bot.look_around.weekdays_only,
                        bot_tz,
                        ts_ms,
                    )
                    && self.look_around_tracker.is_due(
                        &bot.id,
                        extras.look_around_every,
                        bot.look_around.weekdays_only,
                        bot_tz,
                        ts_ms,
                    )
                    && look_around::run_look_around_tracked(
                        &self.store,
                        &self.items,
                        Some(&self.scheduler_state),
                        &bot.id,
                        ts_ms,
                    )
                    .is_ok()
                {
                    self.look_around_tracker.record(&bot.id, ts_ms);
                }

                if bot.connectors.composio.enabled {
                    let last = lock(&self.composio_last_poll_ms)
                        .get(&bot.id)
                        .copied()
                        .unwrap_or(0);
                    if ts_ms.saturating_sub(last) >= 60_000
                        && lock(&self.in_flight_composio).insert(bot.id.clone())
                    {
                        lock(&self.composio_last_poll_ms).insert(bot.id.clone(), ts_ms);
                        self.spawn_composio_poll(bot.clone(), ts_ms);
                    }
                }

                for sched in &bot.schedules {
                    if !sched.enabled {
                        continue;
                    }
                    if sched.once
                        && let Some(run_at_ms) = sched.run_at_ms
                        && ts_ms >= run_at_ms
                    {
                        self.spawn_due_schedule(bot.id.clone(), sched.clone(), minute);
                        continue;
                    }
                    if sched.cron.trim().is_empty() {
                        continue;
                    }
                    let Ok(cal) =
                        look_around::cron_calendar_for_tz(secs, sched.timezone.as_deref())
                    else {
                        continue;
                    };
                    if let Ok(cron) = Cron::parse(&sched.cron)
                        && cron.matches(cal)
                    {
                        self.spawn_due_schedule(bot.id.clone(), sched.clone(), minute);
                    }
                }
            }
        }))
        .ok();
    }

    fn spawn_scheduled_memory_tidy(&self, bot_id: BotId, slug: &str, ts_ms: u64) {
        let Some(mgr_w) = self.self_weak.get().cloned() else {
            lock(&self.in_flight_tidies).remove(&bot_id);
            return;
        };
        let bid_err = bot_id.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("bot-tidy-{slug}"))
            .stack_size(256 * 1024)
            .spawn(move || {
                struct InFlightGuard {
                    mgr: Weak<BotsManager>,
                    bot_id: BotId,
                }
                impl Drop for InFlightGuard {
                    fn drop(&mut self) {
                        if let Some(m) = self.mgr.upgrade() {
                            lock(&m.in_flight_tidies).remove(&self.bot_id);
                        }
                    }
                }
                let _guard = InFlightGuard {
                    mgr: mgr_w.clone(),
                    bot_id: bot_id.clone(),
                };
                let Some(mgr) = mgr_w.upgrade() else {
                    return;
                };
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if memory_tidy::run_memory_tidy_tracked(
                        &mgr.store,
                        Some(&mgr.scheduler_state),
                        &bot_id,
                        ts_ms,
                    )
                    .is_ok()
                        && let Ok(content) = mgr.store.get_memory(&bot_id)
                    {
                        mgr.runtime.refresh_memory_snapshot(&bot_id, &content);
                    }
                }))
                .ok();
            });
        if spawned.is_err() {
            lock(&self.in_flight_tidies).remove(&bid_err);
        }
    }

    fn spawn_composio_poll(&self, bot: BotConfig, ts_ms: u64) {
        let Some(mgr_w) = self.self_weak.get().cloned() else {
            lock(&self.in_flight_composio).remove(&bot.id);
            return;
        };
        let reg_w = self.registry_weak();
        let bid = bot.id.clone();
        let bid_err = bid.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("bot-composio-{}", bot.slug.as_str()))
            .stack_size(256 * 1024)
            .spawn(move || {
                struct InFlightGuard {
                    mgr: Weak<BotsManager>,
                    bot_id: BotId,
                }
                impl Drop for InFlightGuard {
                    fn drop(&mut self) {
                        if let Some(m) = self.mgr.upgrade() {
                            lock(&m.in_flight_composio).remove(&self.bot_id);
                        }
                    }
                }
                let _guard = InFlightGuard {
                    mgr: mgr_w.clone(),
                    bot_id: bid,
                };
                let (Some(mgr), Some(reg)) = (mgr_w.upgrade(), reg_w.upgrade()) else {
                    return;
                };
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Ok((created, detected)) = composio::poll_composio_triggers_events(
                        &bot,
                        &mgr.secrets,
                        &mgr.items,
                        &mgr.composio_base_url,
                        ts_ms,
                    ) {
                        let handled = if detected.is_empty() {
                            0
                        } else {
                            mgr.dispatch_detected_events(&reg, &bot, &detected, ts_ms)
                        };
                        if created.len() > handled {
                            let remaining = created.len() - handled;
                            let prompt = format!(
                                "[{remaining} new Composio trigger item(s) arrived. Review `items_list` and take action if needed.]"
                            );
                            mgr.deliver_or_wake_bot_in(&reg, &bot.id, &prompt, ts_ms)
                                .ok();
                        }
                    }
                }))
                .ok();
            });
        if spawned.is_err() {
            lock(&self.in_flight_composio).remove(&bid_err);
        }
    }

    /// Dispatches structured external events against `bot`'s `events.json` rules.
    /// Skips paused bots, persists deduplication (7-day TTL) and 60s per-rule cooldown, coalesces
    /// multiple matching events per `(bot_id, rule_id)` into one fenced prompt, and returns the
    /// number of distinct events handled by a matched rule.
    pub(crate) fn dispatch_detected_events(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        events: &[events::DetectedBotEvent],
        now_ms: u64,
    ) -> usize {
        if bot.paused || events.is_empty() {
            return 0;
        }
        let Ok(rules) = self.store.get_events(&bot.id) else {
            return 0;
        };
        if rules.iter().all(|r| !r.enabled) {
            return 0;
        }
        let mut grouped: std::collections::BTreeMap<
            String,
            (
                krill_proto::bots::BotEventRuleConfig,
                Vec<events::DetectedBotEvent>,
            ),
        > = std::collections::BTreeMap::new();
        let mut matched_event_keys = std::collections::BTreeSet::new();
        for ev in events {
            let matching_rules = events::match_event_rules(&rules, ev);
            if matching_rules.is_empty() {
                continue;
            }
            let claimed = self
                .scheduler_state
                .try_claim_event_dedup(&bot.id, &ev.dedup_key, now_ms)
                .unwrap_or(true);
            if !claimed {
                // Already dispatched earlier within TTL; still suppress redundant generic sync wake.
                matched_event_keys.insert(ev.dedup_key.clone());
                continue;
            }
            matched_event_keys.insert(ev.dedup_key.clone());
            for rule in matching_rules {
                grouped
                    .entry(rule.id.clone())
                    .or_insert_with(|| (rule, Vec::new()))
                    .1
                    .push(ev.clone());
            }
        }
        for (rule_id, (rule, batch)) in grouped {
            if batch.is_empty() {
                continue;
            }
            let cooldown_ok = self
                .scheduler_state
                .try_claim_event_rule(&bot.id, &rule_id, now_ms)
                .unwrap_or(true);
            if !cooldown_ok {
                continue;
            }
            let prompt = events::build_event_trigger_prompt(&rule, &batch);
            self.deliver_or_wake_bot_in(registry, &bot.id, &prompt, now_ms)
                .ok();
        }
        matched_event_keys.len()
    }

    fn spawn_due_schedule(
        &self,
        bot_id: BotId,
        sched: krill_proto::bots::BotScheduleConfig,
        minute: u64,
    ) {
        let key = (bot_id.clone(), sched.id.clone());
        if !lock(&self.in_flight_schedules).insert(key.clone()) {
            return;
        }
        let Some(mgr_w) = self.self_weak.get().cloned() else {
            lock(&self.in_flight_schedules).remove(&key);
            return;
        };
        let reg_w = self.registry_weak();
        let key_err = key.clone();
        let sched_thread_token: String = sched
            .id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(32)
            .collect();
        let sched_thread_name = if sched_thread_token.is_empty() {
            "bot-sched".to_owned()
        } else {
            format!("bot-sched-{sched_thread_token}")
        };
        let spawned = std::thread::Builder::new()
            .name(sched_thread_name)
            .stack_size(256 * 1024)
            .spawn(move || {
                struct SchedGuard {
                    mgr: Weak<BotsManager>,
                    key: (BotId, String),
                }
                impl Drop for SchedGuard {
                    fn drop(&mut self) {
                        if let Some(m) = self.mgr.upgrade() {
                            lock(&m.in_flight_schedules).remove(&self.key);
                        }
                    }
                }
                let _guard = SchedGuard {
                    mgr: mgr_w.clone(),
                    key,
                };
                let (Some(mgr), Some(reg)) = (mgr_w.upgrade(), reg_w.upgrade()) else {
                    return;
                };
                // L-01 / L-04: Log scheduled run errors and panics instead of dropping via `.ok()`.
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mgr.run_schedule_locked(&reg, &bot_id, &sched, Some(minute))
                })) {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(
                            bot_id = %bot_id,
                            schedule_id = %sched.id,
                            code = ?err.refusal().map(|r| r.code),
                            "scheduled bot run failed"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(
                            bot_id = %bot_id,
                            schedule_id = %sched.id,
                            "scheduled bot run panicked; isolated"
                        );
                    }
                }
            });
        if spawned.is_err() {
            lock(&self.in_flight_schedules).remove(&key_err);
        }
    }

    /// Runs one due schedule as its bot, acquiring the `in_flight_schedules` guard so concurrent
    /// cron ticks and manual `RunScheduleNow` calls are mutually excluded.
    #[cfg(all(test, unix))]
    fn run_schedule(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        sched: &krill_proto::bots::BotScheduleConfig,
        minute: Option<u64>,
    ) -> Result<(), runtime::BotStartError> {
        let key = (bot_id.clone(), sched.id.clone());
        if !lock(&self.in_flight_schedules).insert(key.clone()) {
            return Ok(());
        }
        let _guard = InFlightScheduleGuard {
            in_flight: &self.in_flight_schedules,
            key,
        };
        self.run_schedule_locked(registry, bot_id, sched, minute)
    }

    /// Runs one due schedule as its bot while the caller holds `(bot_id, sched.id)` in
    /// `self.in_flight_schedules`. While the schedule's conversation is still on its last
    /// turn this minute is skipped; once idle, the prompt becomes its next turn instead of a new session.
    /// `minute` is the cron minute it fires for; `None` runs it now (Run now), unclaimed.
    fn run_schedule_locked(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        sched: &krill_proto::bots::BotScheduleConfig,
        minute: Option<u64>,
    ) -> Result<(), runtime::BotStartError> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(|err| runtime::BotStartError::Other(err.to_string()))?
            .ok_or_else(|| {
                runtime::BotStartError::Other(format!("bot not found: {}", bot_id.as_str()))
            })?;
        if bot.paused {
            let err = runtime::BotStartError::Refused(
                krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
            );
            self.scheduler_state
                .record_schedule_error(
                    bot_id,
                    &sched.id,
                    err.message(),
                    err.refusal().cloned(),
                    now_ms(),
                )
                .ok();
            return Err(err);
        }
        if self.schedule_session_turn_running(registry, bot_id, &sched.id) {
            return Ok(());
        }
        self.runtime.reset_mail_hops_for_bot(bot_id);
        let structured_ok = structured::supports_structured_provider(&bot.agent_id)
            && self.structured_spawn_permitted(registry, &bot.agent_id);
        let key = (bot_id.clone(), sched.id.clone());
        let bound = lock(&self.active_cron_sessions).get(&key).copied();
        // An idle PTY left by an older daemon stays open but gets no more scheduled turns, unless
        // the owner moved that conversation to a terminal themselves.
        let target = bound.filter(|&sid| {
            self.schedule_session_usable(registry, sid)
                && !(structured_ok
                    && registry.is_bot_session_live(sid)
                    && !self.is_pty_takeover(sid))
        });
        if target.is_none() && bound.is_some() {
            lock(&self.active_cron_sessions).remove(&key);
        }
        // L-01: Check holder liveness BEFORE claiming `cron_claimed_minute` when a fresh spawn is
        // needed, so a transient `NoHolder` / orphaned daemon does not burn the schedule slot.
        if let Some(m) = minute {
            if target.is_none() && !structured_ok && !registry.is_holder_connected() {
                let err = runtime::BotStartError::Refused(
                    krill_proto::bots::BotSessionRefusal::spawn_failed(
                        &bot.agent_id,
                        "krill-holder is not connected; cannot create sessions",
                    ),
                );
                tracing::warn!(
                    bot_id = %bot_id,
                    schedule_id = %sched.id,
                    "deferring cron minute claim while krill-holder is disconnected"
                );
                self.scheduler_state
                    .record_schedule_error(
                        bot_id,
                        &sched.id,
                        err.message(),
                        err.refusal().cloned(),
                        now_ms(),
                    )
                    .ok();
                return Err(err);
            }
            if !self
                .scheduler_state
                .try_claim_cron_minute(bot_id, &sched.id, m)
                .unwrap_or(false)
            {
                return Ok(());
            }
        }
        // Cleared before delivery: a structured turn can fail before the call below returns.
        self.scheduler_state
            .clear_schedule_error(bot_id, &sched.id)
            .ok();
        if let Some(sid) = target {
            let delivered = if registry.is_bot_session_live(sid) {
                self.runtime
                    .deliver_turn(registry, &self.store, sid, bot_id, &sched.prompt)
                    .map_err(runtime::BotStartError::Other)
            } else {
                self.deliver_prompt_structured(registry, &bot, sid, &sched.prompt, false, None, 0)
                    .map(|_pid| ())
                    .inspect_err(|_| {
                        // The prompt may have been read before the send failed: stop the child so
                        // the next firing never runs beside it.
                        self.structured
                            .stop_session(sid, structured::DEFAULT_SHUTDOWN_TIMEOUT);
                    })
            };
            match delivered {
                Ok(()) => {
                    self.store
                        .mark_schedule_fired(
                            bot_id,
                            &sched.id,
                            minute.is_some() && sched.once,
                            now_ms(),
                        )
                        .ok();
                    return Ok(());
                }
                Err(err) => {
                    if self.schedule_session_usable(registry, sid) {
                        self.scheduler_state
                            .record_schedule_error(
                                bot_id,
                                &sched.id,
                                err.message(),
                                err.refusal().cloned(),
                                now_ms(),
                            )
                            .ok();
                        return Err(err);
                    }
                    let mut active = lock(&self.active_cron_sessions);
                    if active.get(&key).copied() == Some(sid) {
                        active.remove(&key);
                    }
                }
            }
        }
        let started = if structured_ok {
            self.start_structured_schedule(registry, &bot, key, &sched.prompt)
        } else {
            self.runtime
                .start_bot_session_with_kind(
                    registry,
                    &self.store,
                    &self.secrets,
                    &self.tool_relay,
                    &self.composio_base_url,
                    bot_id,
                    None,
                    Some(&sched.prompt),
                    None,
                    BotSessionKind::Schedule,
                )
                .map(|(sid, _pid)| {
                    lock(&self.active_cron_sessions).insert(key, sid);
                })
        };
        match started {
            Ok(()) => {
                self.store
                    .mark_schedule_fired(
                        bot_id,
                        &sched.id,
                        minute.is_some() && sched.once,
                        now_ms(),
                    )
                    .ok();
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    bot_id = %bot_id,
                    schedule_id = %sched.id,
                    code = ?err.refusal().map(|r| r.code),
                    "scheduled bot session start failed"
                );
                self.scheduler_state
                    .record_schedule_error(
                        bot_id,
                        &sched.id,
                        err.message(),
                        err.refusal().cloned(),
                        now_ms(),
                    )
                    .ok();
                Err(err)
            }
        }
    }

    /// Opens a structured conversation for a schedule and sends its first prompt, leaving nothing
    /// behind when the prompt cannot be delivered.
    fn start_structured_schedule(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        key: (BotId, String),
        prompt: &str,
    ) -> Result<(), runtime::BotStartError> {
        let sid = self.create_at_rest_bot_session(
            registry,
            bot,
            None,
            BotSessionKind::Schedule,
            None,
            None,
            now_ms(),
        )?;
        // Bound before delivery so an error from a turn that ends at once finds its schedule.
        lock(&self.active_cron_sessions).insert(key, sid);
        self.deliver_prompt_structured(registry, bot, sid, prompt, false, None, 0)
            .map(|_pid| ())
            .inspect_err(|_| self.cleanup_removed_session(sid, now_ms()))
    }

    /// Binds each schedule back to its conversation after a daemon restart, so the next firing
    /// continues it, or waits while a PTY that outlived the old daemon is still on its turn.
    // ponytail: matched by the last prompt sent, so an edited prompt or an owner follow-up starts a
    // new conversation after a restart; persist the binding if that matters.
    fn adopt_schedule_sessions(&self, registry: &Registry) {
        let Ok(bots) = self.store.list_bots() else {
            return;
        };
        for bot in &bots {
            for sched in &bot.schedules {
                let candidates = self
                    .runtime
                    .schedule_sessions_by_prompt(&bot.id, &sched.prompt);
                let found = candidates.into_iter().find(|&sid| {
                    self.schedule_session_usable(registry, sid)
                        && !lock(&self.active_cron_sessions).values().any(|&s| s == sid)
                });
                if let Some(sid) = found {
                    lock(&self.active_cron_sessions)
                        .entry((bot.id.clone(), sched.id.clone()))
                        .or_insert(sid);
                }
            }
        }
    }

    /// `sid` can take a schedule's next turn: a live PTY, or a structured conversation that is
    /// open, whether or not its process is running.
    fn schedule_session_usable(&self, registry: &Registry, sid: SessionId) -> bool {
        registry.is_bot_session_live(sid)
            || self
                .journal
                .get_session(sid)
                .ok()
                .flatten()
                .is_some_and(|rec| {
                    rec.engine_mode == BotEngineMode::Structured
                        && rec.lifecycle != BotSessionLifecycle::Closed
                })
    }

    fn is_pty_takeover(&self, sid: SessionId) -> bool {
        self.journal
            .get_session(sid)
            .ok()
            .flatten()
            .is_some_and(|rec| rec.lifecycle == BotSessionLifecycle::PtyTakeover)
    }

    /// The schedule's bound conversation currently has an active turn.
    fn schedule_session_turn_running(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        sched_id: &str,
    ) -> bool {
        lock(&self.active_cron_sessions)
            .get(&(bot_id.clone(), sched_id.to_owned()))
            .copied()
            .is_some_and(|sid| {
                self.runtime.turn_running(sid) && self.schedule_session_usable(registry, sid)
            })
    }

    /// The schedule is either launching in-flight or its conversation is still on a turn.
    fn schedule_running(&self, registry: &Registry, bot_id: &BotId, sched_id: &str) -> bool {
        lock(&self.in_flight_schedules).contains(&(bot_id.clone(), sched_id.to_owned()))
            || self.schedule_session_turn_running(registry, bot_id, sched_id)
    }

    /// Cleanly shuts down all lazy background components.
    pub fn shutdown(&self) {
        if let Some(mgr) = self.connectors.get() {
            mgr.shutdown();
        }
        if let Some(oauth) = self.mcp_oauth.get() {
            oauth.cancel_all();
        }
        google::cancel_all_google_oauth();
        if let Some(g) = self.google_poller.get() {
            g.stop();
        }
        google::cancel_all_google_oauth();
        if let Some(oauth) = self.mcp_oauth.get() {
            oauth.cancel_all();
        }
        if let Some(t) = self.tracker_poller.get() {
            t.stop();
        }
        self.structured
            .shutdown_all(structured::DEFAULT_SHUTDOWN_TIMEOUT);
        self.tool_relay.shutdown();
        self.journal.shutdown();
        self.items.shutdown();
    }

    fn dispatch_rpc(
        &self,
        registry: &Registry,
        peer_session: Option<SessionId>,
        is_observer: bool,
        req: BotRpcRequest,
        reuse_home: bool,
        supports_structured: bool,
    ) -> BotRpcResponse {
        if is_observer && !req.is_read_only() {
            return BotRpcResponse::Error("permission denied".to_owned());
        }
        self.ensure_runtime_rehydrated(registry);

        let caller_bot = peer_session.and_then(|sid| {
            self.runtime
                .bot_for_session(sid)
                .map(|bot_id| (bot_id, sid))
        });

        if let Some((ref caller_bot_id, caller_sid)) = caller_bot {
            let caller_is_owner_private = self
                .runtime
                .is_owner_private_session(caller_bot_id, caller_sid);
            if let Err(reason) = authorize_bot_session_rpc(
                &self.store,
                &self.items,
                caller_bot_id,
                caller_is_owner_private,
                &req,
            ) {
                return BotRpcResponse::Error(reason);
            }
        }

        let default_actor = match &caller_bot {
            Some((bot_id, sid)) => BotItemActor::Bot {
                bot_id: bot_id.clone(),
                session_id: Some(*sid),
            },
            None => BotItemActor::Owner { device: None },
        };
        let memory_actor = match &caller_bot {
            Some((bot_id, _)) => format!("bot:{}", bot_id.as_str()),
            None => "owner".to_owned(),
        };

        let ts = now_ms();
        match req {
            BotRpcRequest::WithCapabilities { .. } => {
                BotRpcResponse::Error("nested WithCapabilities request is not allowed".to_owned())
            }
            BotRpcRequest::ListBots => match self.store.list_bots() {
                Ok(bots) => BotRpcResponse::Bots(bots),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::GetBot { bot_id } => match self.store.get_bot(&bot_id) {
                Ok(Some(bot)) => BotRpcResponse::Bot(Box::new(bot)),
                Ok(None) => BotRpcResponse::Error(format!("bot not found: {}", bot_id.as_str())),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::CreateBot(mut params) => {
                if !params.agent_id.trim().is_empty()
                    && let Err(err) = validate_agent_profile(registry, &params.agent_id)
                {
                    return BotRpcResponse::Error(err);
                }
                if let Some(ref raw_ws) = params.workspace {
                    match store::validate_workspace_path(raw_ws) {
                        Ok(normalized) => params.workspace = normalized,
                        Err(err) => return BotRpcResponse::Error(err),
                    }
                }
                if params.permission_mode.is_none() {
                    params.permission_mode = Some(
                        registry
                            .agent_control()
                            .agents()
                            .map(|a| a.permission)
                            .unwrap_or_default(),
                    );
                }
                if krill_proto::agent::canonical_id(params.agent_id.trim()) == "agy"
                    && let Some(ref model) = params.model
                    && let Some((family, eff)) = crate::mobile::fold_agy_model_selection(
                        None,
                        model,
                        params.effort.as_deref(),
                    )
                {
                    params.model = Some(family);
                    params.effort = Some(eff);
                }
                if let Err(err) = validate_bot_launch_overrides(
                    registry,
                    &params.agent_id,
                    params.model.as_deref(),
                    params.effort.as_deref(),
                ) {
                    return BotRpcResponse::Error(err);
                }
                match self.store.create_bot(*params, ts) {
                    Ok(bot) => {
                        self.reconcile_for_bot(&bot);
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::CreateBotV2(mut params) => {
                if !params.base.agent_id.trim().is_empty()
                    && let Err(err) = validate_agent_profile(registry, &params.base.agent_id)
                {
                    return BotRpcResponse::Error(err);
                }
                if let Some(ref raw_ws) = params.base.workspace {
                    match store::validate_workspace_path(raw_ws) {
                        Ok(normalized) => params.base.workspace = normalized,
                        Err(err) => return BotRpcResponse::Error(err),
                    }
                }
                if params.base.permission_mode.is_none() {
                    params.base.permission_mode = Some(
                        registry
                            .agent_control()
                            .agents()
                            .map(|a| a.permission)
                            .unwrap_or_default(),
                    );
                }
                if krill_proto::agent::canonical_id(params.base.agent_id.trim()) == "agy"
                    && let Some(ref model) = params.base.model
                    && let Some((family, eff)) = crate::mobile::fold_agy_model_selection(
                        None,
                        model,
                        params.base.effort.as_deref(),
                    )
                {
                    params.base.model = Some(family);
                    params.base.effort = Some(eff);
                }
                if let Err(err) = validate_bot_launch_overrides(
                    registry,
                    &params.base.agent_id,
                    params.base.model.as_deref(),
                    params.base.effort.as_deref(),
                ) {
                    return BotRpcResponse::Error(err);
                }
                match self.store.create_bot_v2(*params, ts) {
                    Ok(bot) => {
                        self.reconcile_for_bot(&bot);
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::UpdateBot(mut params) => {
                if let Some(ref raw_agent) = params.agent_id
                    && let Err(err) = validate_agent_profile(registry, raw_agent)
                {
                    return BotRpcResponse::Error(err);
                }
                let prev_bot = self.store.get_bot(&params.bot_id).ok().flatten();
                let prev_agent = prev_bot
                    .as_ref()
                    .map(|b| krill_proto::agent::canonical_id(&b.agent_id).to_owned());
                if let krill_proto::bots::FieldPatch::Set(ref raw_ws) = params.workspace
                    && let Err(err) = store::validate_workspace_path(raw_ws)
                {
                    return BotRpcResponse::Error(err);
                }
                let effective_agent = params
                    .agent_id
                    .as_deref()
                    .map(|a| krill_proto::agent::canonical_id(a.trim()))
                    .or(prev_agent.as_deref());
                let provider_changed = prev_agent.as_deref() != effective_agent;
                if provider_changed {
                    if params.effort.is_unchanged() {
                        params.effort = krill_proto::bots::FieldPatch::Clear;
                    }
                    // DAEMON-6: Switching provider (`agent_id`) without explicitly setting a new
                    // model must clear the previous provider's model override so validation does
                    // not fail or carry an incompatible model onto the new provider.
                    if params.model.is_unchanged() {
                        params.model = krill_proto::bots::FieldPatch::Clear;
                    }
                }
                if effective_agent == Some("agy")
                    && let krill_proto::bots::FieldPatch::Set(ref model) = params.model
                {
                    let req_effort = match &params.effort {
                        krill_proto::bots::FieldPatch::Set(e) => Some(e.as_str()),
                        krill_proto::bots::FieldPatch::Clear => None,
                        krill_proto::bots::FieldPatch::Unchanged => {
                            if krill_proto::agent::strip_agy_effort_suffix(model)
                                .1
                                .is_some()
                            {
                                None
                            } else {
                                prev_bot.as_ref().and_then(|b| b.effort.as_deref())
                            }
                        }
                    };
                    if let Some((family, eff)) =
                        crate::mobile::fold_agy_model_selection(None, model, req_effort)
                    {
                        params.model = krill_proto::bots::FieldPatch::Set(family);
                        params.effort = krill_proto::bots::FieldPatch::Set(eff);
                    }
                }
                if let Some(eff_agent_raw) = params
                    .agent_id
                    .as_deref()
                    .or_else(|| prev_bot.as_ref().map(|b| b.agent_id.as_str()))
                {
                    let next_model = match &params.model {
                        krill_proto::bots::FieldPatch::Set(m) => Some(m.as_str()),
                        krill_proto::bots::FieldPatch::Clear => None,
                        krill_proto::bots::FieldPatch::Unchanged => {
                            prev_bot.as_ref().and_then(|b| b.model.as_deref())
                        }
                    };
                    let next_effort = match &params.effort {
                        krill_proto::bots::FieldPatch::Set(e) => Some(e.as_str()),
                        krill_proto::bots::FieldPatch::Clear => None,
                        krill_proto::bots::FieldPatch::Unchanged => {
                            prev_bot.as_ref().and_then(|b| b.effort.as_deref())
                        }
                    };
                    if let Err(err) = validate_bot_launch_overrides(
                        registry,
                        eff_agent_raw,
                        next_model,
                        next_effort,
                    ) {
                        return BotRpcResponse::Error(err);
                    }
                }
                if let Some(ref schedules) = params.schedules {
                    for sched in schedules {
                        if let Err(err) =
                            look_around::cron_calendar_for_tz(0, sched.timezone.as_deref())
                        {
                            return BotRpcResponse::Error(err.to_string());
                        }
                    }
                }
                match self.store.update_bot(*params, ts) {
                    Ok(bot) => {
                        if let Some(ref prev) = prev_bot {
                            sync::sync_bot_launch_options(self, registry, prev, &bot, ts);
                        }
                        if bot.memory_tidy.enabled {
                            self.scheduler_state.reset_tidy_auto_disabled(&bot.id).ok();
                        }
                        // D-12: Revoke OAuth bundles & cancel pending flows for removed MCP tools.
                        if let Some(ref prev) = prev_bot {
                            let next_ids: std::collections::HashSet<&str> =
                                bot.mcp_tools.iter().map(|t| t.id.as_str()).collect();
                            for old_tool in &prev.mcp_tools {
                                if !next_ids.contains(old_tool.id.as_str())
                                    && let Err(err) =
                                        self.mcp_oauth_mgr().revoke_tool(&bot.id, &old_tool.id)
                                {
                                    tracing::warn!(
                                        bot = %bot.id,
                                        tool = %old_tool.id,
                                        kind = ?err.kind(),
                                        "failed to revoke removed MCP tool OAuth credentials"
                                    );
                                }
                            }
                        }
                        self.reconcile_for_bot(&bot);
                        if prev_bot.as_ref().is_some_and(|prev| prev.paused)
                            && !bot.paused
                            && let Some(reg) = self.registry_weak().upgrade()
                        {
                            let bot_id_for_log = bot.id.clone();
                            std::thread::Builder::new()
                                .name(format!("bot-unpause-wake-{}", bot.id.as_str()))
                                .stack_size(512 * 1024)
                                .spawn(move || {
                                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || {
                                            reg.notify_pending_bot_worker_mail();
                                        },
                                    ))
                                    .is_err()
                                    {
                                        tracing::warn!(
                                            bot_id = %bot_id_for_log,
                                            "unpause orchestration mail wake panicked; isolated"
                                        );
                                    }
                                })
                                .ok();
                        }
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::UpdateBotExtras(params) => {
                match self.store.update_bot_extras(*params, ts) {
                    Ok(bot) => BotRpcResponse::Bot(Box::new(bot)),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::DeleteBot {
                bot_id,
                delete_home,
            } => {
                match self.store.get_bot(&bot_id) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                }
                // Cancel any pending OAuth sign-in listeners and stop all live PTY sessions
                // BEFORE removing the bot and deleting its secrets so nothing races back in.
                if let Some(oauth) = self.mcp_oauth.get() {
                    oauth.cancel_bot(&bot_id);
                }
                google::cancel_google_oauth(&bot_id);
                let stopped = self
                    .runtime
                    .stop_all_for_bot(registry, &self.tool_relay, &bot_id);
                for sid in stopped {
                    self.cleanup_removed_session(sid, ts);
                }
                google::cancel_google_oauth(&bot_id);
                if let Some(oauth) = self.mcp_oauth.get() {
                    oauth.cancel_bot(&bot_id);
                }
                lock(&self.active_cron_sessions).retain(|(bid, _), _| bid != &bot_id);
                match self.store.delete_bot_with_cleanup(&bot_id, delete_home) {
                    Ok((removed, removed_group_ids, home_err)) => {
                        self.groups.on_bot_deleted(&bot_id, &removed_group_ids);
                        self.journal.delete_bot_sessions(&bot_id).ok();
                        self.sync_locks.forget_bot(&bot_id);
                        self.items.delete_bot_items(&bot_id).ok();
                        let mut extra_refs = collect_bot_secret_refs(&removed);
                        if let Ok(remaining_bots) = self.store.list_bots() {
                            let in_use: std::collections::HashSet<String> = remaining_bots
                                .iter()
                                .flat_map(collect_bot_secret_refs)
                                .collect();
                            extra_refs.retain(|r| !in_use.contains(r));
                        }
                        self.secrets.delete_bot_secrets(&bot_id, &extra_refs).ok();
                        self.tool_relay.unregister_bot(&bot_id);
                        if let Some(mgr) = self.connectors.get() {
                            mgr.unregister_bot(&bot_id);
                        }
                        // D-28: Always prune persisted Telegram offset state even if connectors
                        // were never lazily initialized during this daemon lifetime.
                        connectors::telegram::prune_bot_state(Some(self.store.root()), &bot_id);
                        composio::cleanup_composio_bot(
                            &bot_id,
                            Some(self.store.root()),
                            &self.tool_relay,
                        );
                        self.scheduler_state.forget_bot(&bot_id).ok();
                        lock(&self.composio_statuses).remove(&bot_id);
                        lock(&self.composio_last_poll_ms).remove(&bot_id);
                        self.reconcile_all_lazy_workers();
                        if let Some(err) = home_err {
                            BotRpcResponse::Error(err.to_string())
                        } else {
                            BotRpcResponse::Deleted { bot_id }
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::StartBotSession {
                bot_id,
                cwd,
                prompt,
            } => {
                let bot_opt = match self.store.get_bot(&bot_id) {
                    Ok(b) => b,
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                let bot_created_at_ms = bot_opt.as_ref().map_or(0, |b| b.created_at_ms);
                let trimmed_prompt = prompt.as_deref().map(str::trim).filter(|s| !s.is_empty());
                // DAEMON-2: Serialize Home lookup/resume/spawn per bot so concurrent
                // `StartBotSession` / `deliver_or_wake_bot` callers never spawn duplicate Home PTYs.
                let home_lock = (cwd.is_none()).then(|| self.runtime.home_launch_lock(&bot_id));
                let home_guard = home_lock.as_ref().map(|m| lock(m));
                // A different device may have opened Home since the client's last snapshot.
                // Resolve under the same launch lock as resume/spawn, never by label or PID.
                if reuse_home
                    && cwd.is_none()
                    && let Some(bot) = &bot_opt
                {
                    if bot.paused {
                        return runtime::BotStartError::Refused(
                            krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                        )
                        .into_rpc_response();
                    }
                    if let Some(session_id) =
                        self.runtime.active_or_at_rest_home_session_for_bot_since(
                            registry,
                            &bot_id,
                            bot_created_at_ms,
                        )
                    {
                        // Lock ordering invariant: release `home_launch_lock` before I/O / spawn.
                        drop(home_guard);
                        if let Some(text) = trimmed_prompt
                            && let Err(err) = self.deliver_or_resume_owner_prompt_with_pid_in(
                                registry, &bot_id, session_id, text,
                            )
                        {
                            return err.into_rpc_response();
                        }
                        return BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id,
                            pid: self.effective_session_pid(registry, session_id),
                        };
                    }
                }
                // v0.5.23 Zero-PTY At-Rest Creation: when opening a chat without an initial prompt
                // (and the caller understands reuse-home or structured bots), reserve a durable
                // `SessionId`, persist an `AtRest` row in `bot-chats.db`, and return `pid: 0` with
                // ZERO spawned child processes for all 8 structured providers.
                if trimmed_prompt.is_none()
                    && (supports_structured || reuse_home)
                    && let Some(bot) = &bot_opt
                {
                    if bot.paused {
                        return runtime::BotStartError::Refused(
                            krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                        )
                        .into_rpc_response();
                    }
                    let dormant_home = if cwd.is_none()
                        && self
                            .runtime
                            .active_or_at_rest_home_session_for_bot_since(
                                registry,
                                &bot_id,
                                bot_created_at_ms,
                            )
                            .is_none()
                    {
                        self.runtime.dormant_home_session_for_bot_since(
                            registry,
                            &bot_id,
                            bot_created_at_ms,
                        )
                    } else {
                        None
                    };
                    // Promote dormant legacy Home binding into `bot-chats.db` (`Structured`,
                    // `AtRest`, `pid: 0`) when reusing Home instead of spawning a PTY.
                    if reuse_home
                        && let Some(dormant_sid) = dormant_home
                        && structured::supports_structured_provider(&bot.agent_id)
                        && let Ok(rec) =
                            self.ensure_journal_session_for_binding(registry, bot, dormant_sid, ts)
                    {
                        let canon = krill_proto::agent::canonical_id(&bot.agent_id);
                        self.journal
                            .update_session_lifecycle(
                                dormant_sid,
                                Some(BotEngineMode::Structured),
                                BotSessionLifecycle::AtRest,
                                FieldPatch::Unchanged,
                                ts,
                            )
                            .ok();
                        self.runtime.sync_binding_after_switch(
                            dormant_sid,
                            if rec.provider.is_empty() {
                                canon
                            } else {
                                &rec.provider
                            },
                            BotEngineMode::Structured,
                            BotSessionLifecycle::AtRest,
                        );
                        return BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id: dormant_sid,
                            pid: 0,
                        };
                    }
                    let kind = if cwd.is_none()
                        && self
                            .runtime
                            .active_or_at_rest_home_session_for_bot_since(
                                registry,
                                &bot_id,
                                bot_created_at_ms,
                            )
                            .is_none()
                        && dormant_home.is_none()
                    {
                        BotSessionKind::Home
                    } else if !reuse_home || cwd.is_some() {
                        BotSessionKind::Chat
                    } else {
                        BotSessionKind::Home
                    };
                    // If there is a resumable dormant PTY Home session and this is a Home open,
                    // let dormant resume below run ONLY if the bot is non-structured legacy PTY.
                    let prefer_at_rest = kind == BotSessionKind::Chat
                        || structured::supports_structured_provider(&bot.agent_id)
                        || dormant_home.is_none();
                    if prefer_at_rest {
                        return match self.create_at_rest_bot_session(
                            registry,
                            bot,
                            cwd.as_deref(),
                            kind,
                            None,
                            None,
                            ts,
                        ) {
                            Ok(session_id) => BotRpcResponse::SessionStarted {
                                bot_id,
                                session_id,
                                pid: 0,
                            },
                            Err(err) => err.into_rpc_response(),
                        };
                    }
                }
                // DAEMON-10 / DAEMON-5: When starting a bot's Home chat (no custom cwd) and no
                // live Home session exists, resume a dormant resumable Home binding (promoting
                // structured providers into `bot-chats.db` with ZERO PTY spawn).
                let mut failed_dormant_home: Option<SessionId> = None;
                if cwd.is_none()
                    && let Some(bot) = &bot_opt
                    && !bot.paused
                    && self
                        .runtime
                        .active_or_at_rest_home_session_for_bot_since(
                            registry,
                            &bot_id,
                            bot_created_at_ms,
                        )
                        .is_none()
                    && let Some(dormant_sid) = self.runtime.dormant_home_session_for_bot_since(
                        registry,
                        &bot_id,
                        bot_created_at_ms,
                    )
                {
                    if structured::supports_structured_provider(&bot.agent_id)
                        && (trimmed_prompt.is_none()
                            || self.structured_spawn_permitted(registry, &bot.agent_id))
                        && let Ok(rec) =
                            self.ensure_journal_session_for_binding(registry, bot, dormant_sid, ts)
                    {
                        let canon = krill_proto::agent::canonical_id(&bot.agent_id);
                        self.journal
                            .update_session_lifecycle(
                                dormant_sid,
                                Some(BotEngineMode::Structured),
                                BotSessionLifecycle::AtRest,
                                FieldPatch::Unchanged,
                                ts,
                            )
                            .ok();
                        self.runtime.sync_binding_after_switch(
                            dormant_sid,
                            if rec.provider.is_empty() {
                                canon
                            } else {
                                &rec.provider
                            },
                            BotEngineMode::Structured,
                            BotSessionLifecycle::AtRest,
                        );
                        drop(home_guard);
                        if let Some(prompt_text) = trimmed_prompt {
                            match self.deliver_owner_prompt_structured(
                                registry,
                                bot,
                                dormant_sid,
                                prompt_text,
                                false,
                                None,
                                0,
                            ) {
                                Ok(pid) => {
                                    return BotRpcResponse::SessionStarted {
                                        bot_id,
                                        session_id: dormant_sid,
                                        pid,
                                    };
                                }
                                Err(err) => return err.into_rpc_response(),
                            }
                        }
                        return BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id: dormant_sid,
                            pid: 0,
                        };
                    }
                    match registry.resume_bot_session_with_prompt(dormant_sid, prompt.as_deref()) {
                        Ok((session_id, pid)) => {
                            return BotRpcResponse::SessionStarted {
                                bot_id,
                                session_id,
                                pid,
                            };
                        }
                        Err(reason) => {
                            failed_dormant_home = Some(dormant_sid);
                            tracing::warn!(
                                session = dormant_sid.0,
                                bot_id = %bot_id,
                                reason = %reason,
                                "dormant home bot session resume failed; starting fresh Home session"
                            );
                        }
                    }
                }
                // DAEMON-6 / DAEMON-10: Tag secondary chats cleanly as `Chat` when a live/at-rest
                // Home session already exists or a custom cwd was requested.
                let kind = if cwd.is_none()
                    && self
                        .runtime
                        .active_or_at_rest_home_session_for_bot_since(
                            registry,
                            &bot_id,
                            bot_created_at_ms,
                        )
                        .is_none()
                {
                    BotSessionKind::Home
                } else {
                    BotSessionKind::Chat
                };
                // v0.5.20: When starting a structured-capable bot with an initial prompt, create
                // the journal session and lazily wake the structured driver directly.
                if let Some(prompt_text) = trimmed_prompt
                    && let Some(bot) = &bot_opt
                    && structured::supports_structured_provider(&bot.agent_id)
                    && self.structured_spawn_permitted(registry, &bot.agent_id)
                {
                    if bot.paused {
                        return runtime::BotStartError::Refused(
                            krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                        )
                        .into_rpc_response();
                    }
                    let session_id = match self.create_at_rest_bot_session(
                        registry,
                        bot,
                        cwd.as_deref(),
                        kind,
                        None,
                        None,
                        ts,
                    ) {
                        Ok(sid) => sid,
                        Err(err) => return err.into_rpc_response(),
                    };
                    // Lock ordering invariant: session is registered; release `home_launch_lock` before spawn/I/O.
                    drop(home_guard);
                    match self.deliver_owner_prompt_structured(
                        registry,
                        bot,
                        session_id,
                        prompt_text,
                        false,
                        None,
                        0,
                    ) {
                        Ok(pid) => {
                            if kind == BotSessionKind::Home
                                && let Some(old_home_sid) = failed_dormant_home
                            {
                                self.runtime.demote_home_binding(old_home_sid);
                            }
                            return BotRpcResponse::SessionStarted {
                                bot_id,
                                session_id,
                                pid,
                            };
                        }
                        Err(err) => {
                            self.cleanup_removed_session(session_id, now_ms());
                            return err.into_rpc_response();
                        }
                    }
                }
                match self.runtime.start_bot_session_with_kind(
                    registry,
                    &self.store,
                    &self.secrets,
                    &self.tool_relay,
                    &self.composio_base_url,
                    &bot_id,
                    cwd.as_deref(),
                    prompt.as_deref(),
                    None,
                    kind,
                ) {
                    Ok((session_id, pid)) => {
                        if kind == BotSessionKind::Home
                            && let Some(old_home_sid) = failed_dormant_home
                        {
                            self.runtime.demote_home_binding(old_home_sid);
                        }
                        BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id,
                            pid,
                        }
                    }
                    Err(err) => err.into_rpc_response(),
                }
            }
            BotRpcRequest::SendBotChatPrompt {
                bot_id,
                session_id,
                prompt,
            } => {
                // D-06 / v0.5.20: Route `/clear` and `/new` cleanly on both journal-backed and
                // live PTY bot sessions without wedging `owner_turn_pending = true`.
                let trimmed_cmd = prompt.trim();
                if (trimmed_cmd.eq_ignore_ascii_case("/clear")
                    || trimmed_cmd.eq_ignore_ascii_case("/new"))
                    && (self.is_journal_or_structured_session(session_id)
                        || registry.is_bot_session_live(session_id))
                {
                    let is_journal = self.is_journal_or_structured_session(session_id);
                    return match self.clear_owner_chat_in(
                        registry,
                        &bot_id,
                        session_id,
                        trimmed_cmd,
                    ) {
                        Ok(()) => {
                            if !is_journal {
                                registry.clear_chat_session(session_id).ok();
                            }
                            BotRpcResponse::Ok
                        }
                        Err(err) => err.into_rpc_response(),
                    };
                }
                match self.deliver_or_resume_owner_prompt_with_pid_in(
                    registry, &bot_id, session_id, &prompt,
                ) {
                    Ok(resumed) => {
                        let target_sid = resumed.map_or(session_id, |(sid, _)| sid);
                        // DAEMON-21: Match `SendInput` parity by acknowledging retained handoff
                        // and recording prompt history in `session-prompts.json`.
                        registry.acknowledge_retained_handoff(target_sid);
                        if !prompt.trim().is_empty()
                            && let Some(dir) = registry.state_dir()
                        {
                            krill_proto::git::record_session_prompt(
                                &dir,
                                target_sid,
                                &prompt,
                                crate::status::now_ns(),
                            )
                            .ok();
                        }
                        // FLOW-4: a dormant chat that auto-resumed into a new session reports the
                        // rebind so the client polls the new session instead of the dead one.
                        match resumed {
                            Some((new_sid, pid)) if new_sid != session_id => {
                                BotRpcResponse::SessionStarted {
                                    bot_id,
                                    session_id: new_sid,
                                    pid,
                                }
                            }
                            _ => BotRpcResponse::Ok,
                        }
                    }
                    Err(err) => err.into_rpc_response(),
                }
            }
            BotRpcRequest::RenameBotChat {
                bot_id,
                session_id,
                title,
            } => match self
                .runtime
                .rename_chat(&self.store, &bot_id, session_id, &title)
            {
                Ok(new_title) => BotRpcResponse::Text(new_title),
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::RegenerateBotChatTitle { bot_id, session_id } => match self
                .runtime
                .regenerate_chat_title(registry, &self.store, &bot_id, session_id)
            {
                Ok(new_title) => BotRpcResponse::Text(new_title),
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::ListBotSessions { bot_id } => BotRpcResponse::BotSessions(
                self.runtime
                    .list_sessions_for_store(&self.store, registry, bot_id.as_ref()),
            ),
            BotRpcRequest::ListBotRecentChats {
                bot_id,
                exclude_session_id,
            } => BotRpcResponse::BotRecentChats(self.runtime.list_recent_chats(
                &self.store,
                registry,
                &bot_id,
                exclude_session_id,
                ts,
            )),
            BotRpcRequest::DelegateBotTask {
                from_bot_id,
                from_session_id,
                to_bot,
                title,
                prompt,
            } => {
                let effective_from_bot = caller_bot
                    .as_ref()
                    .map(|(id, _)| id.clone())
                    .or(from_bot_id);
                let effective_from_sid =
                    caller_bot.as_ref().map(|(_, sid)| *sid).or(from_session_id);
                match self.delegate_bot_task(
                    registry,
                    effective_from_bot.as_ref(),
                    effective_from_sid,
                    &to_bot,
                    title,
                    &prompt,
                ) {
                    Ok(delegation) => BotRpcResponse::BotDelegation(Box::new(delegation)),
                    Err(err) => BotRpcResponse::Error(err),
                }
            }
            BotRpcRequest::ListBotDelegations {
                bot_id,
                active_only,
                limit,
            } => match self.delegations.list(bot_id.as_ref(), active_only, limit) {
                Ok(list) => {
                    BotRpcResponse::BotDelegations(orchestrator::cap_delegations_response_bytes(
                        list,
                        orchestrator::MAX_LIST_BOT_DELEGATIONS_BYTES,
                    ))
                }
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::GetBotDelegation { delegation_id } => {
                match self.delegations.get(&delegation_id) {
                    Ok(Some(delegation)) => BotRpcResponse::BotDelegation(Box::new(delegation)),
                    Ok(None) => {
                        BotRpcResponse::Error(format!("delegation not found: {delegation_id}"))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ReadBotChat {
                bot_id,
                session_id,
                limit,
            } => match self.read_bot_chat(registry, &bot_id, session_id, limit) {
                Ok(transcript) => BotRpcResponse::BotChatTranscript(Box::new(transcript)),
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::ResetBotChat { bot_id, session_id } => {
                match self.runtime.reset_chat(
                    registry,
                    &self.store,
                    &self.tool_relay,
                    &bot_id,
                    session_id,
                    ts,
                ) {
                    Ok(stopped) => {
                        for sid in stopped {
                            self.cleanup_removed_session(sid, ts);
                        }
                        BotRpcResponse::Ok
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::RestartBotSession { bot_id, session_id } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => return BotRpcResponse::Error(format!("bot not found: {bot_id}")),
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                if bot.paused {
                    return runtime::BotStartError::Refused(
                        krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
                    )
                    .into_rpc_response();
                }
                let is_home_lock = match session_id {
                    None => true,
                    Some(sid) => {
                        self.runtime.session_kind(sid) == Some(BotSessionKind::Home)
                            || self
                                .journal
                                .get_session(sid)
                                .ok()
                                .flatten()
                                .is_some_and(|rec| rec.kind == BotSessionKind::Home)
                    }
                };
                let home_lock = is_home_lock.then(|| self.runtime.home_launch_lock(&bot_id));
                let _home_guard = home_lock.as_ref().map(|m| lock(m));
                let target_sid = if let Some(req_sid) = session_id {
                    match self.journal.get_session(req_sid) {
                        Ok(Some(rec)) if rec.lifecycle != BotSessionLifecycle::Closed => {
                            if rec.bot_id != bot_id {
                                return BotRpcResponse::Error(format!(
                                    "session {} is not bound to bot {}",
                                    req_sid.0,
                                    bot_id.as_str()
                                ));
                            }
                            Some(req_sid)
                        }
                        _ => {
                            match self
                                .runtime
                                .resolve_restart_target(registry, &bot, Some(req_sid))
                            {
                                Ok((sid, _)) => sid,
                                Err(err) => return BotRpcResponse::Error(err),
                            }
                        }
                    }
                } else {
                    match self.runtime.resolve_restart_target(registry, &bot, None) {
                        Ok((sid, _)) => sid,
                        Err(err) => return BotRpcResponse::Error(err),
                    }
                };
                if let Some(old_sid) = target_sid {
                    if let Ok(Some(rec)) = self.journal.get_session(old_sid)
                        && rec.lifecycle != BotSessionLifecycle::Closed
                    {
                        self.structured
                            .stop_session(old_sid, structured::DEFAULT_SHUTDOWN_TIMEOUT);
                        if registry.is_session_live(old_sid) {
                            registry.kill_bot_session_keep_id(old_sid);
                        }
                        native_import::import(self, registry, old_sid, ts);
                        self.on_delegation_session_canceled(
                            registry,
                            old_sid,
                            "bot session restarted",
                        );
                        self.journal
                            .fail_all_active_for_session(old_sid, None, "bot session restarted", ts)
                            .ok();
                        self.runtime
                            .clear_session_turn_state_for_clear(old_sid, false);
                        let target_mode = sync::engine_mode_for_provider(&rec.provider);
                        self.journal
                            .update_session_lifecycle(
                                old_sid,
                                Some(target_mode),
                                BotSessionLifecycle::AtRest,
                                FieldPatch::Clear,
                                ts,
                            )
                            .ok();
                        self.runtime.set_binding_at_rest(old_sid);
                        crate::mobile::pwa_rpc::notify_chat_session(old_sid.0);
                        return BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id: old_sid,
                            pid: 0,
                        };
                    }
                    match registry.restart_live_bot_session(old_sid) {
                        Ok((new_sid, pid)) => {
                            self.on_delegation_session_canceled(
                                registry,
                                old_sid,
                                "bot session restarted",
                            );
                            BotRpcResponse::SessionStarted {
                                bot_id,
                                session_id: new_sid,
                                pid,
                            }
                        }
                        Err(err) => BotRpcResponse::Error(err),
                    }
                } else if structured::supports_structured_provider(&bot.agent_id) {
                    match self.create_at_rest_bot_session(
                        registry,
                        &bot,
                        None,
                        BotSessionKind::Home,
                        None,
                        None,
                        ts,
                    ) {
                        Ok(new_sid) => BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id: new_sid,
                            pid: 0,
                        },
                        Err(err) => err.into_rpc_response(),
                    }
                } else {
                    match self.runtime.start_bot_session_with_kind(
                        registry,
                        &self.store,
                        &self.secrets,
                        &self.tool_relay,
                        &self.composio_base_url,
                        &bot_id,
                        None,
                        None,
                        None,
                        BotSessionKind::Home,
                    ) {
                        Ok((new_sid, pid)) => BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id: new_sid,
                            pid,
                        },
                        Err(err) => err.into_rpc_response(),
                    }
                }
            }
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id,
                session_id,
                target_agent_id,
                model,
                effort,
                permission_mode,
            } => self.handle_switch_bot_session_agent(
                registry,
                &bot_id,
                session_id,
                &target_agent_id,
                model,
                effort,
                permission_mode,
                ts,
            ),
            BotRpcRequest::ClearBotChat { bot_id, session_id } => {
                match self.clear_bot_chat_session(registry, &bot_id, session_id, ts) {
                    Ok(snap) => BotRpcResponse::BotChatState(Box::new(snap)),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::TakeoverBotTerminal {
                bot_id,
                session_id,
                force,
            } => self.handle_takeover_bot_terminal(registry, &bot_id, session_id, force, ts),
            BotRpcRequest::GetBotChatState { bot_id, session_id } => {
                match self.build_bot_chat_state_snapshot(registry, &bot_id, session_id) {
                    Ok(snap) => BotRpcResponse::BotChatState(Box::new(snap)),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::RespondBotStructuredPrompt {
                bot_id,
                session_id,
                request_id,
                approved,
                answer_text,
                selected_options,
            } => self.handle_respond_bot_structured_prompt(
                registry,
                &bot_id,
                session_id,
                &request_id,
                approved,
                answer_text.as_deref(),
                &selected_options,
            ),
            BotRpcRequest::InterruptBotTurn { bot_id, session_id } => {
                self.handle_interrupt_bot_turn(registry, &bot_id, session_id)
            }
            BotRpcRequest::CancelQueuedBotPrompt {
                bot_id,
                session_id,
                prompt,
            } => self.handle_cancel_queued_bot_prompt(&bot_id, session_id, &prompt),
            BotRpcRequest::PromoteQueuedBotPrompt {
                bot_id,
                session_id,
                prompt,
            } => self.promote_queued_prompt(registry, &bot_id, session_id, &prompt),
            BotRpcRequest::StopBotSession { bot_id, session_id } => {
                let owned = self.runtime.session_belongs_to_bot(session_id, &bot_id);
                if owned {
                    self.cancel_removed_lane(session_id);
                }
                match self
                    .runtime
                    .stop_session(registry, &self.tool_relay, &bot_id, session_id)
                {
                    Ok(()) => {
                        self.cleanup_removed_session(session_id, ts);
                        BotRpcResponse::Ok
                    }
                    Err(err) => {
                        if owned {
                            self.cleanup_removed_session(session_id, ts);
                        }
                        BotRpcResponse::Error(err.to_string())
                    }
                }
            }
            BotRpcRequest::RetryBotKickoff { bot_id } => {
                let (stopped, started) = self.runtime.retry_kickoff(
                    registry,
                    &self.store,
                    &self.secrets,
                    &self.tool_relay,
                    &self.composio_base_url,
                    &bot_id,
                    ts,
                );
                for sid in stopped {
                    self.cleanup_removed_session(sid, ts);
                }
                match started {
                    Ok((session_id, pid)) => BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    },
                    Err(err) => err.into_rpc_response(),
                }
            }
            BotRpcRequest::TakeOverWorkspace { bot_id, session_id } => {
                match self.runtime.take_over_workspace(
                    registry,
                    &self.tool_relay,
                    &bot_id,
                    session_id,
                ) {
                    Ok(()) => {
                        self.structured
                            .stop_session(session_id, structured::DEFAULT_SHUTDOWN_TIMEOUT);
                        self.journal.mark_closed(session_id, ts).ok();
                        self.store.unbind_session_links(session_id, ts).ok();
                        lock(&self.active_cron_sessions).retain(|_, &mut sid| sid != session_id);
                        lock(&self.precomputed_rollover_summaries).remove(&session_id);
                        lock(&self.last_persisted_context_usage).remove(&session_id);
                        self.groups.on_session_removed(session_id);
                        if let Some(connectors) = self.connectors.get() {
                            connectors.on_session_removed(session_id);
                        }
                        BotRpcResponse::Ok
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::SendBotRunAgain { bot_id, session_id } => {
                match self
                    .runtime
                    .send_run_again(registry, &self.store, &bot_id, session_id)
                {
                    Ok(()) => BotRpcResponse::Ok,
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetSoul { bot_id } => match self.store.get_soul(&bot_id) {
                Ok(text) => BotRpcResponse::Text(text),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::SetSoul { bot_id, content } => {
                match self.store.set_soul(&bot_id, &content, ts) {
                    Ok(()) => BotRpcResponse::Ok,
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetMemory { bot_id } => match self.store.get_memory(&bot_id) {
                Ok(text) => BotRpcResponse::Text(text),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::UpdateMemory {
                bot_id,
                content,
                allow_deletions,
            } => {
                // Apply 14-day Re-add Guard for bot sessions only (never blocking owner edits).
                let (effective_content, blocked_readds) = if caller_bot.is_some() {
                    let before = self.store.get_memory(&bot_id).unwrap_or_default();
                    self.store
                        .filter_readd_guarded(&bot_id, &before, &content, None, ts)
                } else {
                    (content, Vec::new())
                };
                match self.store.apply_memory_with_history(
                    &bot_id,
                    &effective_content,
                    allow_deletions,
                    &memory_actor,
                    "update",
                    ts,
                ) {
                    Ok(_) => {
                        if !blocked_readds.is_empty() {
                            let before_raw = self.store.get_memory(&bot_id).unwrap_or_default();
                            self.store.record_readd_guard_entry(
                                &bot_id,
                                &before_raw,
                                &effective_content,
                                ts,
                            );
                            tracing::info!(
                                bot_id = %bot_id,
                                blocked = blocked_readds.len(),
                                "blocked re-addition of recently removed MEMORY.md facts via UpdateMemory"
                            );
                        }
                        if caller_bot.is_none() {
                            self.runtime
                                .refresh_memory_snapshot(&bot_id, &effective_content);
                        }
                        BotRpcResponse::MemoryUpdated {
                            content: effective_content,
                            restored_facts: Vec::new(),
                            removed_count: 0,
                        }
                    }
                    Err(MemoryUpdateError::DeletionBlocked(violation)) => {
                        BotRpcResponse::Error(format!(
                            "MemoryDeletionViolation: {violation} ({})",
                            violation.deleted_facts.join("; ")
                        ))
                    }
                    Err(MemoryUpdateError::Io(err)) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ForgetMemoryFact { bot_id, fact } => {
                match self.store.forget_memory_fact(&bot_id, &fact, &memory_actor) {
                    Ok((content, removed_count)) => {
                        self.runtime.refresh_memory_snapshot(&bot_id, &content);
                        BotRpcResponse::MemoryUpdated {
                            content,
                            restored_facts: Vec::new(),
                            removed_count,
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetMemoryHistory { bot_id, limit } => {
                match self.store.get_memory_history(&bot_id, limit) {
                    Ok(entries) => BotRpcResponse::MemoryHistory(entries),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::EditMemoryFact {
                bot_id,
                old_fact,
                new_fact,
            } => match self
                .store
                .edit_memory_fact(&bot_id, &old_fact, &new_fact, &memory_actor, ts)
            {
                Ok(content) => {
                    self.runtime.refresh_memory_snapshot(&bot_id, &content);
                    BotRpcResponse::MemoryUpdated {
                        content,
                        restored_facts: Vec::new(),
                        removed_count: 0,
                    }
                }
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::UndoMemoryChange { bot_id, entry_id } => {
                match self
                    .store
                    .undo_memory_entry(&bot_id, &entry_id, &memory_actor, ts)
                {
                    Ok(content) => {
                        self.runtime.refresh_memory_snapshot(&bot_id, &content);
                        BotRpcResponse::MemoryUpdated {
                            content,
                            restored_facts: Vec::new(),
                            removed_count: 0,
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::RunMemoryTidy { bot_id } => {
                match memory_tidy::run_memory_tidy_tracked(
                    &self.store,
                    Some(&self.scheduler_state),
                    &bot_id,
                    ts,
                ) {
                    Ok((summary, changes)) => {
                        if let Ok(content) = self.store.get_memory(&bot_id) {
                            self.runtime.refresh_memory_snapshot(&bot_id, &content);
                        }
                        self.memory_tidy_tracker.record(&bot_id, ts);
                        BotRpcResponse::MemoryTidyResult {
                            bot_id,
                            summary,
                            changes,
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetMemoryTidyStatus { bot_id } => {
                match memory_tidy::get_memory_tidy_status(
                    &self.store,
                    &self.scheduler_state,
                    &bot_id,
                ) {
                    Ok(status) => BotRpcResponse::MemoryTidyStatus(status),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::UndoMemoryTidy { bot_id, tidy_id } => {
                match memory_tidy::undo_memory_tidy(
                    &self.store,
                    &self.scheduler_state,
                    &bot_id,
                    tidy_id.as_deref(),
                    &memory_actor,
                    ts,
                ) {
                    Ok((content, restored_facts, removed_count)) => {
                        self.runtime.refresh_memory_snapshot(&bot_id, &content);
                        BotRpcResponse::MemoryUpdated {
                            content,
                            restored_facts,
                            removed_count,
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ListMemoryTopics { bot_id } => {
                match self.store.list_memory_topics(&bot_id) {
                    Ok(topics) => BotRpcResponse::MemoryTopics(topics),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetMemoryTopic { bot_id, topic } => {
                match self.store.get_memory_topic(&bot_id, &topic) {
                    Ok(text) => BotRpcResponse::Text(text),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::SetMemoryTopic {
                bot_id,
                topic,
                content,
            } => match self.store.set_memory_topic(&bot_id, &topic, &content) {
                Ok(_) => BotRpcResponse::Ok,
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::RunLookAround { bot_id } => {
                match look_around::run_look_around_tracked(
                    &self.store,
                    &self.items,
                    Some(&self.scheduler_state),
                    &bot_id,
                    ts,
                ) {
                    Ok(suggestions) => {
                        self.look_around_tracker.record(&bot_id, ts);
                        BotRpcResponse::LookAroundResult {
                            bot_id,
                            suggestions,
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::CreateSuggestion {
                bot_id,
                title,
                why,
                ask,
                link,
            } => match look_around::create_suggestion(
                &self.store,
                &bot_id,
                &title,
                &why,
                &ask,
                link.as_deref(),
                ts,
            ) {
                Ok(suggestion) => BotRpcResponse::Suggestions(vec![suggestion]),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ListSuggestions {
                bot_id,
                include_dismissed,
            } => {
                match look_around::list_suggestions(&self.store, bot_id.as_ref(), include_dismissed)
                {
                    Ok(list) => BotRpcResponse::Suggestions(list),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::DismissSuggestion {
                bot_id,
                suggestion_id,
            } => match look_around::dismiss_suggestion(
                &self.store,
                &self.scheduler_state,
                &bot_id,
                &suggestion_id,
                ts,
            ) {
                Ok(_) => BotRpcResponse::Ok,
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::StartSuggestion {
                bot_id,
                suggestion_id,
            } => {
                // FLOW-16 / D-34: Guard `in_flight_suggestions` with a Drop guard so a panic
                // caught by `catch_unwind` never permanently wedges the suggestion.
                let key = (bot_id.clone(), suggestion_id.clone());
                if !lock(&self.in_flight_suggestions).insert(key.clone()) {
                    return BotRpcResponse::Error(format!(
                        "suggestion is already starting: {suggestion_id}"
                    ));
                }
                let _guard = InFlightScheduleGuard {
                    in_flight: &self.in_flight_suggestions,
                    key,
                };
                self.start_suggestion(registry, bot_id, &suggestion_id, ts)
            }
            BotRpcRequest::MarkUpNextSeen { bot_id } => {
                match look_around::mark_up_next_seen(&self.scheduler_state, bot_id.as_ref(), ts) {
                    Ok(()) => BotRpcResponse::Ok,
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ListItems {
                bot_id,
                include_closed,
            } => match self
                .items
                .list_items(bot_id.as_ref(), None, include_closed, true, ts)
            {
                Ok(list) => BotRpcResponse::Items(list),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ListItemsPage {
                bot_id,
                include_closed,
                include_snoozed,
                limit,
                cursor,
            } => match self.items.list_items_page(
                bot_id.as_ref(),
                include_closed,
                include_snoozed,
                limit,
                cursor.as_deref(),
                ts,
            ) {
                Ok(page) => BotRpcResponse::ItemsPage(page),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::GetBotItem { item_id } => {
                let effective_id = match &caller_bot {
                    Some((bot_id, _)) => qualify_bot_item_id(bot_id, &item_id),
                    None => item_id.clone(),
                };
                match self.items.get_item(&effective_id) {
                    Ok(Some(item)) => BotRpcResponse::Item(Box::new(item)),
                    Ok(None) => BotRpcResponse::Error(format!("bot item not found: {item_id}")),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetBotItemWorkroom { item_id } => {
                match workroom::compute_workroom(self, registry, &item_id, ts) {
                    Ok(snap) => BotRpcResponse::BotItemWorkroom(Box::new(snap)),
                    Err(err) => BotRpcResponse::Error(err),
                }
            }
            BotRpcRequest::FollowUpBotItem {
                item_id,
                text,
                request_id,
            } => match workroom::followup_item(
                self,
                registry,
                &item_id,
                &text,
                request_id.as_deref(),
                &default_actor,
                ts,
            ) {
                Ok(res) => BotRpcResponse::BotItemFollowUp(Box::new(res)),
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::StopBotItemWorker {
                item_id,
                request_id,
            } => match workroom::stop_item_worker(
                self,
                registry,
                &item_id,
                request_id.as_deref(),
                &default_actor,
                ts,
            ) {
                Ok(res) => BotRpcResponse::BotItemWorkerStopped(Box::new(res)),
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::RerouteBotItem {
                item_id,
                mode,
                target_item_id,
                request_id,
            } => match workroom::reroute_item(
                self,
                registry,
                &item_id,
                mode,
                target_item_id.as_deref(),
                request_id.as_deref(),
                &default_actor,
            ) {
                Ok(res) => BotRpcResponse::BotItemRerouted(Box::new(res)),
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::AnswerBotItem {
                item_id,
                answer_text,
                option_index,
                decision_id,
                request_id,
            } => self.handle_answer_bot_item(
                registry,
                &item_id,
                answer_text.as_deref(),
                option_index,
                decision_id.as_deref(),
                request_id.as_deref(),
                false,
                &default_actor,
                ts,
            ),
            BotRpcRequest::AnswerBotItemWithOptions {
                item_id,
                answer_text,
                option_index,
                decision_id,
                request_id,
                skip_remaining,
            } => self.handle_answer_bot_item(
                registry,
                &item_id,
                answer_text.as_deref(),
                option_index,
                decision_id.as_deref(),
                request_id.as_deref(),
                skip_remaining,
                &default_actor,
                ts,
            ),
            BotRpcRequest::MarkBotItemsOpened {
                bot_id,
                up_to_event_id,
            } => match self
                .items
                .mark_items_opened(&bot_id, up_to_event_id.as_deref(), ts)
            {
                Ok(()) => BotRpcResponse::Ok,
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::CreateItem(mut params) => {
                let group_link = caller_bot.as_ref().and_then(|(_, sid)| {
                    self.runtime.group_key_for_session(*sid).map(|(gid, tid)| {
                        krill_proto::bots::BotItemLink::Dispatch(format!("group:{gid}:{tid}"))
                    })
                });
                if let Some(ref link) = group_link
                    && !params.links.contains(link)
                {
                    params.links.push(link.clone());
                }
                match self.items.create_item(&params, &default_actor, ts) {
                    Ok(item) => {
                        let item = if let Some((ref bot_id, sid)) = caller_bot {
                            if let Some(lid) = self.runtime.session_link_for_bot(sid, bot_id) {
                                self.items.set_origin_link(&item.uid, &lid).ok();
                            }
                            self.items
                                .record_session_and_group_provenance(&item.uid, sid, None)
                                .ok()
                                .flatten()
                                .unwrap_or(item)
                        } else {
                            item
                        };
                        self.maybe_post_slack_question_card(&item);
                        if item.status == krill_proto::bots::BotItemStatus::NeedsYou {
                            self.notify_bot_item_needs_you_push(registry, &item, ts);
                        }
                        registry.notify_orch();
                        BotRpcResponse::Item(Box::new(item))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::UpdateItem(mut params) => {
                if let Some((ref bot_id, _)) = caller_bot {
                    params.item_id = qualify_bot_item_id(bot_id, &params.item_id);
                }
                let had_decisions = !params.decisions.is_empty();
                let was_needs_you = registry.has_web_push_subscriptions()
                    && self
                        .items
                        .get_item(&params.item_id)
                        .ok()
                        .flatten()
                        .is_some_and(|i| i.status == krill_proto::bots::BotItemStatus::NeedsYou);
                let allow_wake = !self.item_bot_paused(&params.item_id);
                match self
                    .items
                    .update_item_with_outcome(&params, &default_actor, allow_wake, ts)
                {
                    Ok(mut outcome) => {
                        if let Some((ref bot_id, sid)) = caller_bot {
                            if let Some(lid) = self.runtime.session_link_for_bot(sid, bot_id) {
                                self.items.set_origin_link(&outcome.item.uid, &lid).ok();
                            }
                            let group_link =
                                self.runtime.group_key_for_session(sid).map(|(gid, tid)| {
                                    krill_proto::bots::BotItemLink::Dispatch(format!(
                                        "group:{gid}:{tid}"
                                    ))
                                });
                            if let Ok(Some(updated)) =
                                self.items.record_session_and_group_provenance(
                                    &outcome.item.uid,
                                    sid,
                                    group_link.as_ref(),
                                )
                            {
                                outcome.item = updated;
                            }
                        }
                        if caller_bot.is_some()
                            && outcome.item.status == krill_proto::bots::BotItemStatus::NeedsYou
                        {
                            self.maybe_post_slack_question_card(&outcome.item);
                        }
                        if outcome.item.status == krill_proto::bots::BotItemStatus::NeedsYou
                            && (!was_needs_you || had_decisions)
                        {
                            self.notify_bot_item_needs_you_push(registry, &outcome.item, ts);
                        }
                        self.finish_owner_reply_on_item(registry, outcome, ts)
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::AddItemComment {
                item_id,
                author,
                text,
            } => {
                let effective_id = match &caller_bot {
                    Some((bot_id, _)) => qualify_bot_item_id(bot_id, &item_id),
                    None => item_id,
                };
                // FLOW-14: only an existing bot's id (optionally `bot:`-prefixed) is a bot
                // author; any other slug-shaped name is an owner device label.
                let author_bot = || {
                    BotId::new(author.trim().trim_start_matches("bot:"))
                        .ok()
                        .filter(|bid| self.store.get_bot(bid).ok().flatten().is_some())
                };
                let actor = if let Some((bot_id, sid)) = caller_bot {
                    BotItemActor::Bot {
                        bot_id,
                        session_id: Some(sid),
                    }
                } else if author.eq_ignore_ascii_case("owner") || author.trim().is_empty() {
                    BotItemActor::Owner { device: None }
                } else if let Some(bid) = author_bot() {
                    BotItemActor::Bot {
                        bot_id: bid,
                        session_id: None,
                    }
                } else {
                    BotItemActor::Owner {
                        device: Some(author),
                    }
                };
                let allow_wake = !self.item_bot_paused(&effective_id);
                match self.items.add_comment_with_outcome(
                    &effective_id,
                    &actor,
                    &text,
                    &[],
                    allow_wake,
                    ts,
                ) {
                    Ok(outcome) => self.finish_owner_reply_on_item(registry, outcome, ts),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::AddItemLink { item_id, link } => {
                let effective_id = match &caller_bot {
                    Some((bot_id, _)) => qualify_bot_item_id(bot_id, &item_id),
                    None => item_id,
                };
                match self
                    .items
                    .add_link(&effective_id, &link, &default_actor, ts)
                {
                    Ok(item) => BotRpcResponse::Item(Box::new(item)),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ListGroups => match self.store.list_groups() {
                Ok(groups) => BotRpcResponse::Groups(groups),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::CreateGroup {
                name,
                bot_ids,
                description,
            } => match self.store.create_group(&name, bot_ids, description, ts) {
                Ok(group) => BotRpcResponse::Group(group),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::UpdateGroup {
                group_id,
                name,
                description,
                bot_ids,
            } => {
                let prev_bot_ids = self
                    .store
                    .get_group(&group_id)
                    .ok()
                    .flatten()
                    .map(|g| g.bot_ids)
                    .unwrap_or_default();
                match GroupCoordinator::update_group(
                    &self.store,
                    &group_id,
                    name.as_deref(),
                    description,
                    bot_ids,
                    ts,
                ) {
                    Ok(group) => {
                        // DAEMON-19: Cancel active turns/placeholders and stop bound group
                        // sessions for any member bots removed from this group.
                        let _ = self.groups.prune_removed_members_for_updated_group(&group);
                        let removed: Vec<BotId> = prev_bot_ids
                            .into_iter()
                            .filter(|bid| !group.bot_ids.contains(bid))
                            .collect();
                        if !removed.is_empty() {
                            let stopped = self.runtime.stop_sessions_for_group_bots(
                                registry,
                                &self.tool_relay,
                                &group_id,
                                &removed,
                            );
                            for sid in stopped {
                                self.cleanup_removed_session(sid, ts);
                            }
                        }
                        BotRpcResponse::Group(group)
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::DeleteGroup { group_id } => {
                match self.groups.delete_group(&self.store, &group_id) {
                    Ok(()) => {
                        let stopped = self.runtime.stop_sessions_for_group(
                            registry,
                            &self.tool_relay,
                            &group_id,
                            None,
                        );
                        for sid in stopped {
                            self.cleanup_removed_session(sid, ts);
                        }
                        BotRpcResponse::Ok
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ReorderGroups { group_ids } => {
                match GroupCoordinator::reorder_groups(&self.store, &group_ids) {
                    Ok(groups) => BotRpcResponse::Groups(groups),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::NewGroupThread { group_id, title } => {
                match self
                    .groups
                    .new_thread(&self.store, &group_id, title.as_deref(), ts)
                {
                    Ok(thread) => match self.groups.read_group(
                        &self.store,
                        &group_id,
                        Some(&thread.thread_id),
                        None,
                    ) {
                        Ok(view) => BotRpcResponse::GroupView(view),
                        Err(err) => BotRpcResponse::Error(err.to_string()),
                    },
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ReadGroup {
                group_id,
                thread_id,
                limit,
            } => match self
                .groups
                .read_group(&self.store, &group_id, thread_id.as_deref(), limit)
            {
                Ok(view) => BotRpcResponse::GroupView(view),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::SendGroupMessage {
                group_id,
                thread_id,
                sender,
                text,
                reply_mode,
            } => {
                if caller_bot.is_none() && text.trim().eq_ignore_ascii_case("/clear") {
                    return self.handle_clear_group_thread(
                        registry,
                        &group_id,
                        thread_id.as_deref(),
                        ts,
                    );
                }
                let effective_sender = if sender.trim().is_empty() {
                    caller_bot.as_ref().map_or("", |(bid, _)| bid.as_str())
                } else {
                    sender.as_str()
                };
                match self.groups.prepare_message_dispatch(
                    &self.store,
                    &group_id,
                    thread_id.as_deref(),
                    effective_sender,
                    &text,
                    reply_mode,
                    ts,
                ) {
                    Ok(plan) => self.execute_group_dispatch(registry, plan, ts),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::StopGroup {
                group_id,
                thread_id,
            } => match self
                .groups
                .stop_group(&self.store, &group_id, thread_id.as_deref())
            {
                Ok(stopped) => {
                    for (bid, sid) in stopped {
                        if self
                            .runtime
                            .interrupt_group_turn(registry, &self.store, &bid, sid)
                            .is_err()
                        {
                            tracing::warn!(
                                bot_id = %bid,
                                session = sid.0,
                                "failed to interrupt group turn"
                            );
                        }
                    }
                    BotRpcResponse::Ok
                }
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ListGroupSummaries => {
                match self.groups.list_group_summaries(&self.store) {
                    Ok(summaries) => BotRpcResponse::GroupSummaries(summaries),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ReadGroupRoom {
                group_id,
                thread_id,
                before_message_id,
                limit,
            } => match self.groups.read_group_room(
                &self.store,
                &group_id,
                thread_id.as_deref(),
                before_message_id.as_deref(),
                limit,
            ) {
                Ok(room) => BotRpcResponse::GroupRoom(room),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::SetGroupReplyAudience { group_id, audience } => {
                match self
                    .groups
                    .set_reply_audience(&self.store, &group_id, audience)
                {
                    Ok(saved) => BotRpcResponse::GroupReplyAudienceUpdated {
                        group_id,
                        audience: saved,
                    },
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::SendGroupMessageWithAudience {
                group_id,
                thread_id,
                sender,
                text,
                audience,
            } => {
                if caller_bot.is_none() && text.trim().eq_ignore_ascii_case("/clear") {
                    return self.handle_clear_group_thread(
                        registry,
                        &group_id,
                        thread_id.as_deref(),
                        ts,
                    );
                }
                let effective_sender = if sender.trim().is_empty() {
                    caller_bot.as_ref().map_or("", |(bid, _)| bid.as_str())
                } else {
                    sender.as_str()
                };
                match self.groups.prepare_message_dispatch_with_audience(
                    &self.store,
                    &group_id,
                    thread_id.as_deref(),
                    effective_sender,
                    &text,
                    audience,
                    ts,
                ) {
                    Ok(plan) => self.execute_group_dispatch(registry, plan, ts),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::StopGroupMember {
                group_id,
                thread_id,
                bot_id,
            } => match self.groups.stop_group_member(
                &self.store,
                &group_id,
                thread_id.as_deref(),
                bot_id.as_ref(),
            ) {
                Ok(stopped) => {
                    for (bid, sid) in stopped {
                        if self
                            .runtime
                            .interrupt_group_turn(registry, &self.store, &bid, sid)
                            .is_err()
                        {
                            tracing::warn!(
                                bot_id = %bid,
                                session = sid.0,
                                "failed to interrupt group member turn"
                            );
                        }
                    }
                    BotRpcResponse::Ok
                }
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ClearGroupThread {
                group_id,
                thread_id,
            } => self.handle_clear_group_thread(registry, &group_id, thread_id.as_deref(), ts),
            BotRpcRequest::SendBotMail {
                from,
                to_bot,
                subject,
                body,
                thread_id,
            } => match self.send_bot_mail_from_session(
                registry,
                peer_session,
                &from,
                &to_bot,
                &subject,
                &body,
                thread_id.as_deref(),
            ) {
                Ok(message_id) => BotRpcResponse::MailSent { message_id },
                Err(err) => BotRpcResponse::Error(err),
            },
            BotRpcRequest::PostBotReply {
                bot_id,
                link_id,
                text,
                files,
                reaction,
            } => {
                // Validate bot, link, and attachment paths BEFORE initializing the lazy ConnectorManager threads.
                let canon_files = match validate_reply_target(
                    &self.store,
                    &self.runtime,
                    peer_session,
                    &bot_id,
                    link_id.as_deref(),
                    &files,
                ) {
                    Ok(resolved) => resolved,
                    Err(err) => return BotRpcResponse::Error(err),
                };
                let mgr = self.connector_manager();
                match self.runtime.post_bot_reply_for_session(
                    &self.store,
                    mgr,
                    peer_session,
                    &OutboundBotReply {
                        bot_id,
                        link_id,
                        text,
                        files: canon_files,
                        reaction,
                    },
                ) {
                    Ok(external_ref) => BotRpcResponse::ReplyPosted { external_ref },
                    Err(err) => BotRpcResponse::Error(err),
                }
            }
            BotRpcRequest::SetConnectorConfig { bot_id, connectors } => {
                match self.store.set_connector_config(&bot_id, *connectors, ts) {
                    Ok(bot) => {
                        self.reconcile_for_bot(&bot);
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::SetSecret { secret_ref, value } => {
                match self.secrets.set_ref(&secret_ref, Zeroizing::new(value)) {
                    Ok(()) => {
                        self.reconcile_enabled_workers();
                        self.reconcile_all_lazy_workers();
                        BotRpcResponse::Ok
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::DeleteSecret { secret_ref } => {
                match self.secrets.delete_ref(&secret_ref) {
                    Ok(_) => {
                        // D-12: Revoke any MCP OAuth bundle & pending flow tied to `secret_ref`.
                        let bots = self.store.list_bots().unwrap_or_default();
                        if let Err(err) = self
                            .mcp_oauth_mgr()
                            .revoke_by_secret_ref(&bots, &secret_ref)
                        {
                            tracing::warn!(
                                kind = ?err.kind(),
                                "failed to revoke MCP OAuth credentials after secret deletion"
                            );
                        }
                        self.reconcile_all_lazy_workers();
                        BotRpcResponse::Ok
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ConnectorStatus { bot_id } => {
                BotRpcResponse::ConnectorStatuses(self.collect_connector_statuses(bot_id.as_ref()))
            }
            BotRpcRequest::ReloadConnectors { bot_id } => {
                if let Err(err) = self.reload_connectors(bot_id.as_ref(), ts) {
                    return BotRpcResponse::Error(err.to_string());
                }
                BotRpcResponse::ConnectorStatuses(self.collect_connector_statuses(bot_id.as_ref()))
            }
            BotRpcRequest::ListAccessRequests { bot_id } => {
                match self.store.list_access_requests(bot_id.as_ref()) {
                    Ok(reqs) => BotRpcResponse::AccessRequests(if is_observer {
                        store::redact_access_requests_for_observer(reqs)
                    } else {
                        reqs
                    }),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::DecideAccessRequest { token, approve } => {
                match self.store.decide_access_request(&token, approve, ts) {
                    Ok(decided) => {
                        // FLOW-13: connectors start lazily; make sure the approval notice can
                        // be sent even when this is the first connector work since boot.
                        if approve && self.connectors.get().is_none() {
                            self.reconcile_enabled_workers();
                        }
                        if let Some(mgr) = self.connectors.get() {
                            if decided.status == BotAccessRequestStatus::Approved {
                                mgr.on_access_approved(&decided);
                            } else {
                                mgr.discard_held_message(&decided.token);
                            }
                        }
                        BotRpcResponse::AccessRequestDecided(decided)
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::RedeemPairingCode { code } => {
                match self.store.redeem_pairing_code(&code, ts) {
                    Ok(decided) => {
                        if self.connectors.get().is_none() {
                            self.reconcile_enabled_workers();
                        }
                        if let Some(mgr) = self.connectors.get()
                            && decided.status == BotAccessRequestStatus::Approved
                        {
                            mgr.on_access_approved(&decided);
                        }
                        BotRpcResponse::AccessRequestDecided(decided)
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::StartGoogleOAuth { bot_id } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                let checker = Arc::clone(self.google_checker());
                let cb = Arc::new(move |st: BotConnectorStatus| {
                    checker.record_status(st);
                });
                match google::start_google_oauth(
                    &bot,
                    Arc::clone(&self.secrets),
                    self.google_endpoints.clone(),
                    Some(cb),
                ) {
                    Ok((auth_url, state)) => BotRpcResponse::GoogleOAuthStarted { auth_url, state },
                    Err(err) => BotRpcResponse::Error(err),
                }
            }
            BotRpcRequest::TriggerSyncNow { bot_id, source } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                let (sources_synced, failures) = self.sync_bot_sources(&bot, source, ts);
                // FLOW-18: a sync where nothing succeeded is an error, not an empty success.
                if sources_synced.is_empty() && !failures.is_empty() {
                    return BotRpcResponse::Error(format!("sync failed: {}", failures.join("; ")));
                }
                BotRpcResponse::SyncTriggered {
                    bot_id,
                    sources_synced,
                }
            }
            BotRpcRequest::ToolRelayStatus => {
                BotRpcResponse::ToolRelayStatus(self.tool_relay.status())
            }
            BotRpcRequest::ExportBotZip { bot_id, options } => {
                match self.store.export_bot_zip(&bot_id, options) {
                    Ok((filename, zip_bytes)) => BotRpcResponse::ExportedZip {
                        filename,
                        zip_bytes,
                    },
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ImportBotZip {
                zip_bytes,
                name_override,
                agent_override,
            } => {
                if let Some(ref raw_agent) = agent_override
                    && !raw_agent.trim().is_empty()
                    && let Err(err) = validate_agent_profile(registry, raw_agent)
                {
                    return BotRpcResponse::Error(err);
                }
                match self.store.import_bot_zip(
                    &zip_bytes,
                    name_override.as_deref(),
                    agent_override.as_deref(),
                    ts,
                ) {
                    Ok(bot) => {
                        self.reconcile_for_bot(&bot);
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ImportBotZipV2 {
                zip_bytes,
                slug_override,
                name_override,
                agent_override,
            } => {
                if let Some(ref raw_agent) = agent_override
                    && !raw_agent.trim().is_empty()
                    && let Err(err) = validate_agent_profile(registry, raw_agent)
                {
                    return BotRpcResponse::Error(err);
                }
                match self.store.import_bot_zip_v2(
                    &zip_bytes,
                    slug_override.as_ref().map(BotSlug::as_str),
                    name_override.as_deref(),
                    agent_override.as_deref(),
                    ts,
                ) {
                    Ok(bot) => {
                        self.reconcile_for_bot(&bot);
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::UploadBotAvatar { bot_id, png_bytes } => {
                match self.store.upload_avatar(&bot_id, &png_bytes, ts) {
                    Ok(data) => BotRpcResponse::BotAvatar(data),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetBotAvatar { bot_id } => match self.store.get_avatar(&bot_id) {
                Ok(data) => BotRpcResponse::BotAvatar(data),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ImportExternalBots {
                source,
                path,
                dry_run,
            } => {
                let custom = path
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(Path::new);
                match self.store.import_external_bots(source, custom, dry_run, ts) {
                    Ok((candidates, imported)) => {
                        if !imported.is_empty() {
                            for bot in &imported {
                                self.reconcile_for_bot(bot);
                            }
                            self.reconcile_enabled_workers();
                        }
                        BotRpcResponse::ImportedExternalBots {
                            candidates,
                            imported,
                        }
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::SetDefaultTrackerBot { source, bot_id } => {
                match self.store.set_default_tracker_bot(source, bot_id) {
                    Ok(defaults) => {
                        self.reconcile_enabled_workers();
                        BotRpcResponse::DefaultTrackerBots(defaults)
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetBotUpcoming { bot_id } => match self.store.get_bot(&bot_id) {
                Ok(Some(bot)) => {
                    let extras = self.store.settings_extras(&bot_id).unwrap_or_default();
                    BotRpcResponse::Upcoming(krill_proto::bots::BotUpcoming {
                        items_seen_event_id: self.items.items_seen_event_id(&bot_id).unwrap_or(0),
                        ..look_around::bot_upcoming_with_extras(
                            &bot,
                            extras,
                            &self.scheduler_state,
                            |id| self.schedule_running(registry, &bot_id, id),
                            ts,
                        )
                    })
                }
                Ok(None) => BotRpcResponse::Error(format!("bot not found: {}", bot_id.as_str())),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::RunScheduleNow {
                bot_id,
                schedule_id,
            } => match self.store.get_bot(&bot_id) {
                Ok(Some(bot)) => match bot.schedules.iter().find(|s| s.id == schedule_id) {
                    Some(sched) => {
                        let key = (bot_id.clone(), schedule_id.clone());
                        if !lock(&self.in_flight_schedules).insert(key.clone()) {
                            return BotRpcResponse::Error(format!(
                                "{} is already running",
                                sched.name
                            ));
                        }
                        let _guard = InFlightScheduleGuard {
                            in_flight: &self.in_flight_schedules,
                            key,
                        };
                        if self.schedule_session_turn_running(registry, &bot_id, &schedule_id) {
                            return BotRpcResponse::Error(format!(
                                "{} is already running",
                                sched.name
                            ));
                        }
                        match self.run_schedule_locked(registry, &bot_id, sched, None) {
                            Ok(()) => BotRpcResponse::Ok,
                            Err(err) => err.into_rpc_response(),
                        }
                    }
                    None => BotRpcResponse::Error(format!("schedule not found: {schedule_id}")),
                },
                Ok(None) => BotRpcResponse::Error(format!("bot not found: {}", bot_id.as_str())),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::OfferBot {
                bot_id,
                name,
                purpose,
            } => match self.store.offer_bot(
                &bot_id,
                caller_bot.as_ref().map(|(_, sid)| sid.0),
                &name,
                &purpose,
                ts,
            ) {
                Ok(_) => BotRpcResponse::Text(format!(
                    "Your owner now sees a card proposing {}. Nothing is created until they press Create bot; if they create it, it starts with this purpose in its SOUL.md.",
                    name.trim()
                )),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ListBotOffers { bot_id } => match self.store.list_bot_offers(&bot_id) {
                Ok(offers) => BotRpcResponse::BotOffers(offers),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ResolveBotOffer { offer_id, created } => {
                match self.store.resolve_bot_offer(&offer_id, created) {
                    Ok(()) => BotRpcResponse::Ok,
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::SendBotParallelTurn { .. }
            | BotRpcRequest::CancelBotParallelTurn { .. }
            | BotRpcRequest::SendBotParallelTurnFollowUp { .. }
            | BotRpcRequest::UpdateBotWorkerConfig { .. } => BotRpcResponse::Error(
                "parallel turns removed; use standard chat steer/queue or side chats".to_owned(),
            ),
            BotRpcRequest::ListBotParallelTurns { .. } => BotRpcResponse::ParallelTurns(Vec::new()),
            BotRpcRequest::GetBotEvents { bot_id } => match self.store.get_events(&bot_id) {
                Ok(events) => BotRpcResponse::BotEvents(events),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ListBotFolders => match self.store.list_folders() {
                Ok(folders) => BotRpcResponse::BotFolders(folders),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::CreateBotFolder {
                name,
                color,
                bot_ids,
                group_ids,
            } => match self
                .store
                .create_folder(&name, color, bot_ids, group_ids, ts)
            {
                Ok(folder) => BotRpcResponse::BotFolder(folder),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::UpdateBotFolder {
                folder_id,
                name,
                color,
                collapsed,
                bot_ids,
                group_ids,
            } => match self
                .store
                .update_folder(&folder_id, name, color, collapsed, bot_ids, group_ids, ts)
            {
                Ok(folder) => BotRpcResponse::BotFolder(folder),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::DeleteBotFolder { folder_id } => {
                match self.store.delete_folder(&folder_id) {
                    Ok(folders) => BotRpcResponse::BotFolders(folders),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ReorderBotFolders { folder_ids } => {
                match self.store.reorder_folders(&folder_ids) {
                    Ok(folders) => BotRpcResponse::BotFolders(folders),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetDefaultTrackerBots => match self.store.get_default_tracker_bots() {
                Ok(defaults) => BotRpcResponse::DefaultTrackerBots(defaults),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ListAgentModels { agent_id } => {
                let Some(home) = krill_proto::os::home_dir() else {
                    return BotRpcResponse::Error("home directory unavailable".to_owned());
                };
                match registry.agent_control().agents() {
                    Ok(agents) => BotRpcResponse::AgentModels(crate::mobile::bot_launch_models(
                        &home, &agents, &agent_id,
                    )),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::GetBotSettingsExtras { bot_id } => {
                match self.store.settings_extras(&bot_id) {
                    Ok(extras) => BotRpcResponse::BotSettingsExtras(extras),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::UpdateBotSettingsExtras {
                bot_id,
                items_stale,
                look_around_every,
                tidy_every,
            } => match self.store.update_settings_extras(
                &bot_id,
                items_stale,
                look_around_every,
                tidy_every,
            ) {
                Ok(extras) => BotRpcResponse::BotSettingsExtras(extras),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::RemoveBotMember { bot_id, member } => {
                match self.store.remove_member(&bot_id, &member, now_ms()) {
                    Ok(bot) => BotRpcResponse::Bot(Box::new(bot)),
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::ListImportedSources => match self.store.list_imported_sources() {
                Ok(sources) => BotRpcResponse::ImportedSources(sources),
                Err(err) => BotRpcResponse::Error(err.to_string()),
            },
            BotRpcRequest::ImportExternalBotCopy {
                source,
                path,
                mut params,
            } => {
                if !params.base.agent_id.trim().is_empty()
                    && let Err(err) = validate_agent_profile(registry, &params.base.agent_id)
                {
                    return BotRpcResponse::Error(err);
                }
                if params.base.permission_mode.is_none() {
                    params.base.permission_mode = Some(
                        registry
                            .agent_control()
                            .agents()
                            .map(|a| a.permission)
                            .unwrap_or_default(),
                    );
                }
                if krill_proto::agent::canonical_id(params.base.agent_id.trim()) == "agy"
                    && let Some(ref model) = params.base.model
                    && let Some((family, eff)) = crate::mobile::fold_agy_model_selection(
                        None,
                        model,
                        params.base.effort.as_deref(),
                    )
                {
                    params.base.model = Some(family);
                    params.base.effort = Some(eff);
                }
                if !params.base.agent_id.trim().is_empty()
                    && let Err(err) = validate_bot_launch_overrides(
                        registry,
                        &params.base.agent_id,
                        params.base.model.as_deref(),
                        params.base.effort.as_deref(),
                    )
                {
                    return BotRpcResponse::Error(err);
                }
                match self
                    .store
                    .import_external_bot_copy(source, &path, *params, ts)
                {
                    Ok(bot) => {
                        self.reconcile_for_bot(&bot);
                        BotRpcResponse::Bot(Box::new(bot))
                    }
                    Err(err) => BotRpcResponse::Error(err.to_string()),
                }
            }
            BotRpcRequest::TestConnector { bot_id, source } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                let result = match source {
                    ExternalSource::Telegram | ExternalSource::Slack | ExternalSource::Discord => {
                        self.connector_manager().test_connector(&bot, source)
                    }
                    ExternalSource::Google => {
                        google::test_google(&bot, &self.secrets, &self.google_endpoints, ts)
                    }
                    ExternalSource::GitHub => {
                        trackers::test_github(&bot, &self.secrets, &self.tracker_endpoints)
                    }
                    ExternalSource::Linear => {
                        trackers::test_linear(&bot, &self.secrets, &self.tracker_endpoints)
                    }
                    ExternalSource::Composio => {
                        composio::test_composio(&bot, &self.secrets, &self.composio_base_url)
                    }
                };
                BotRpcResponse::ConnectorTest(result)
            }
            BotRpcRequest::StartMcpOAuth { bot_id, tool_id } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                match self.mcp_oauth_mgr().start_oauth(&bot, &tool_id) {
                    Ok(st) => BotRpcResponse::McpOAuth(st),
                    Err(err) => BotRpcResponse::Error(err),
                }
            }
            BotRpcRequest::McpOAuthStatus { bot_id, tool_id } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                let mut status = self.mcp_oauth_mgr().status(&bot, &tool_id);
                // D-35: Do not expose live pending OAuth `auth_url` (`state`/`code_challenge`)
                // to read-only observers.
                if is_observer {
                    status.auth_url = None;
                }
                BotRpcResponse::McpOAuth(status)
            }
            BotRpcRequest::CancelMcpOAuth { bot_id, tool_id } => {
                match self.store.get_bot(&bot_id) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                }
                BotRpcResponse::McpOAuth(self.mcp_oauth_mgr().cancel(&bot_id, &tool_id))
            }
            BotRpcRequest::ListComposioConnections { bot_id } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                match composio::list_connected_accounts(
                    &bot,
                    &self.secrets,
                    &self.composio_base_url,
                ) {
                    Ok(conns) => BotRpcResponse::ComposioConnections(conns),
                    Err(detail) => BotRpcResponse::Error(detail.message),
                }
            }
            BotRpcRequest::StartComposioConnect { bot_id, app_id } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                match composio::start_composio_connect(
                    &bot,
                    &self.secrets,
                    &self.tool_relay,
                    Some(self.store.root()),
                    &self.composio_base_url,
                    &app_id,
                    ts,
                ) {
                    Ok((connection_id, redirect_url)) => BotRpcResponse::ComposioConnectStarted {
                        connection_id,
                        redirect_url,
                    },
                    Err(detail) => BotRpcResponse::Error(detail.message),
                }
            }
            BotRpcRequest::DisconnectComposioAccount {
                bot_id,
                connection_id,
            } => {
                let bot = match self.store.get_bot(&bot_id) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        return BotRpcResponse::Error(format!(
                            "bot not found: {}",
                            bot_id.as_str()
                        ));
                    }
                    Err(err) => return BotRpcResponse::Error(err.to_string()),
                };
                match composio::disconnect_composio_account(
                    &bot,
                    &self.secrets,
                    &self.composio_base_url,
                    &connection_id,
                ) {
                    Ok(()) => BotRpcResponse::Ok,
                    Err(detail) => BotRpcResponse::Error(detail.message),
                }
            }
        }
    }

    fn handle_clear_group_thread(
        &self,
        registry: &Registry,
        group_id: &str,
        thread_id: Option<&str>,
        ts: u64,
    ) -> BotRpcResponse {
        match self
            .groups
            .clear_group_thread(&self.store, group_id, thread_id, ts)
        {
            Ok((cleared_tid, room)) => {
                if let Some(tid) = cleared_tid {
                    let stopped = self.runtime.stop_sessions_for_group(
                        registry,
                        &self.tool_relay,
                        group_id,
                        Some(&tid),
                    );
                    for sid in stopped {
                        self.cleanup_removed_session(sid, ts);
                    }
                }
                BotRpcResponse::GroupRoom(room)
            }
            Err(err) => BotRpcResponse::Error(err.to_string()),
        }
    }

    fn execute_group_dispatch(
        &self,
        registry: &Registry,
        plan: groups::GroupDispatchPlan,
        ts: u64,
    ) -> BotRpcResponse {
        if plan.target_bots.is_empty() {
            return BotRpcResponse::GroupMessagePosted {
                message: plan.posted_message,
                dispatched_bots: Vec::new(),
            };
        }

        // L-03 / D-09: Reserve pending `in_progress` turn slots synchronously and fan out multi-bot
        // wakes concurrently on background threads so the IPC RPC returns promptly instead of
        // blocking `N * PREAMBLE_SERIAL_WAIT` (exceeding 30s CLI / 50s Desktop timeouts).
        if let (Some(mgr), Some(reg)) = (
            self.self_weak.get().and_then(Weak::upgrade),
            self.registry_weak().upgrade(),
        ) {
            let mut dispatched_bots = Vec::with_capacity(plan.target_bots.len());
            for target in plan.target_bots {
                let placeholder_id = match self.groups.record_pending_dispatch(
                    &plan.group.id,
                    &plan.thread.thread_id,
                    &target,
                    ts,
                ) {
                    Ok(id) => id,
                    Err(err) => {
                        tracing::warn!(
                            group = %plan.group.id,
                            bot = %target.id.as_str(),
                            kind = ?err.kind(),
                            "failed reserving pending group dispatch slot"
                        );
                        continue;
                    }
                };
                let target_id = target.id.clone();
                let target_on_spawn_err = target.clone();
                let mgr_t = Arc::clone(&mgr);
                let reg_t = Arc::clone(&reg);
                let group_id = plan.group.id.clone();
                let thread_id = plan.thread.thread_id.clone();
                let prompt = plan.prompt_for_bot.clone();
                let placeholder_t = placeholder_id.clone();
                let spawned = std::thread::Builder::new()
                    .name(format!("bot-grp-dispatch-{}", target_id.as_str()))
                    .stack_size(512 * 1024)
                    .spawn(move || {
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            mgr_t.deliver_group_target_with_placeholder(
                                &reg_t,
                                &group_id,
                                &thread_id,
                                &target,
                                &prompt,
                                ts,
                                Some(&placeholder_t),
                            )
                        }));
                        match res {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    group = %group_id,
                                    bot = %target.id.as_str(),
                                    kind = redacted_err_kind(&err),
                                    "group dispatch failed for target bot"
                                );
                                mgr_t
                                    .groups
                                    .record_dispatch_failure_for_pending(
                                        &group_id,
                                        &thread_id,
                                        &target,
                                        &placeholder_t,
                                        &err,
                                        now_ms(),
                                    )
                                    .ok();
                            }
                            Err(_) => {
                                tracing::warn!(
                                    group = %group_id,
                                    bot = %target.id.as_str(),
                                    "group dispatch panicked for target bot; isolated"
                                );
                                mgr_t
                                    .groups
                                    .record_dispatch_failure_for_pending(
                                        &group_id,
                                        &thread_id,
                                        &target,
                                        &placeholder_t,
                                        "internal dispatch panic",
                                        now_ms(),
                                    )
                                    .ok();
                            }
                        }
                    });
                if spawned.is_ok() {
                    dispatched_bots.push(target_id);
                } else {
                    tracing::warn!(
                        group = %plan.group.id,
                        bot = %target_id.as_str(),
                        "failed spawning async group dispatch thread"
                    );
                    self.groups
                        .record_dispatch_failure_for_pending(
                            &plan.group.id,
                            &plan.thread.thread_id,
                            &target_on_spawn_err,
                            &placeholder_id,
                            "failed to spawn group dispatch worker",
                            ts,
                        )
                        .ok();
                }
            }
            return BotRpcResponse::GroupMessagePosted {
                message: plan.posted_message,
                dispatched_bots,
            };
        }

        // Fallback for standalone unit tests without a bound `Weak<Registry>`.
        let mut dispatched_bots = Vec::new();
        for target in &plan.target_bots {
            match self.deliver_group_target(
                registry,
                &plan.group.id,
                &plan.thread.thread_id,
                target,
                &plan.prompt_for_bot,
                ts,
            ) {
                Ok(()) => dispatched_bots.push(target.id.clone()),
                Err(err) => {
                    tracing::warn!(
                        group = %plan.group.id,
                        bot = %target.id.as_str(),
                        kind = redacted_err_kind(&err),
                        "group dispatch failed for target bot"
                    );
                    self.groups
                        .record_dispatch_failure(
                            &plan.group.id,
                            &plan.thread.thread_id,
                            target,
                            &err,
                            ts,
                        )
                        .ok();
                }
            }
        }
        // FLOW-17: the message and per-bot failure notes are already in the room, so report the
        // post (with no dispatched bots) instead of an error that makes clients send it again.
        BotRpcResponse::GroupMessagePosted {
            message: plan.posted_message,
            dispatched_bots,
        }
    }

    /// Delivers `prompt` to `target`'s session for one group thread and registers the group turn
    /// so the bot's reply is relayed into the room.
    fn deliver_group_target(
        &self,
        registry: &Registry,
        group_id: &str,
        thread_id: &str,
        target: &BotConfig,
        prompt: &str,
        ts: u64,
    ) -> Result<(), String> {
        self.deliver_group_target_with_placeholder(
            registry, group_id, thread_id, target, prompt, ts, None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "group target delivery with optional pending placeholder"
    )]
    fn deliver_group_target_with_placeholder(
        &self,
        registry: &Registry,
        group_id: &str,
        thread_id: &str,
        target: &BotConfig,
        prompt: &str,
        ts: u64,
        pending_placeholder_id: Option<&str>,
    ) -> Result<(), String> {
        if let Some(pid) = pending_placeholder_id
            && !self.groups.is_pending_dispatch_active(pid)
        {
            return Ok(());
        }
        let registered = std::cell::Cell::new(None::<(SessionId, u64)>);
        let cancelled_mid_wake = std::cell::Cell::new(None::<(SessionId, u64)>);
        let mut on_bound = |sid: SessionId, turn_seq: u64| {
            if registered.get().is_some() || cancelled_mid_wake.get().is_some() {
                return;
            }
            if let Some(pid) = pending_placeholder_id {
                match self.groups.record_turn_started_for_pending(
                    group_id,
                    thread_id,
                    target,
                    pid,
                    sid,
                    Some(turn_seq),
                    ts,
                ) {
                    Ok(true) => registered.set(Some((sid, turn_seq))),
                    Ok(false) => cancelled_mid_wake.set(Some((sid, turn_seq))),
                    Err(err) => {
                        tracing::warn!(
                            group = %group_id,
                            bot = %target.id.as_str(),
                            kind = ?err.kind(),
                            "failed binding pending group dispatch slot"
                        );
                    }
                }
            } else {
                self.groups
                    .record_turn_started_seq(group_id, thread_id, target, sid, Some(turn_seq), ts)
                    .ok();
                registered.set(Some((sid, turn_seq)));
            }
        };
        let mut on_rollback = |sid: SessionId, turn_seq: u64| {
            if registered.get() == Some((sid, turn_seq)) {
                registered.set(None);
                self.groups
                    .on_bot_turn_finished_seq(&target.id, sid, Some(turn_seq), "", ts)
                    .ok();
            }
        };
        match self.deliver_group_turn_in(
            registry,
            &target.id,
            group_id,
            thread_id,
            prompt,
            ts,
            Some(&mut on_bound),
            Some(&mut on_rollback),
        ) {
            Ok((sid, turn_seq, _)) => {
                if registered.get().is_none() && cancelled_mid_wake.get().is_none() {
                    on_bound(sid, turn_seq);
                }
                if let Some((cancel_sid, _)) = cancelled_mid_wake.get() {
                    // The pending dispatch was cancelled mid-wake by StopGroup/StopGroupMember/
                    // ClearGroupThread/DeleteGroup/UpdateGroup/DeleteBot: stop or interrupt the
                    // session cleanly without creating a ghost group bubble.
                    let still_member = self
                        .store
                        .get_group(group_id)
                        .ok()
                        .flatten()
                        .is_some_and(|g| g.bot_ids.contains(&target.id));
                    if still_member {
                        self.runtime
                            .interrupt_group_turn(registry, &self.store, &target.id, cancel_sid)
                            .ok();
                    } else {
                        let stopped = self.runtime.stop_sessions_for_group_bots(
                            registry,
                            &self.tool_relay,
                            group_id,
                            std::slice::from_ref(&target.id),
                        );
                        for stopped_sid in stopped {
                            self.cleanup_removed_session(stopped_sid, now_ms());
                        }
                    }
                }
                Ok(())
            }
            Err(err) => {
                if let Some((sid, turn_seq)) = registered.get() {
                    on_rollback(sid, turn_seq);
                }
                Err(err)
            }
        }
    }

    fn reconcile_enabled_workers(&self) {
        if let Ok(bots) = self.store.list_bots() {
            self.reconcile_enabled_workers_for(&bots);
        }
    }

    fn reconcile_enabled_workers_for(&self, bots: &[BotConfig]) {
        let any_google = bots
            .iter()
            .any(|b| !b.paused && b.connectors.google.enabled);
        if any_google || self.google_poller.get().is_some() {
            self.google_checker().reconcile();
        }
        let any_tracker = bots
            .iter()
            .any(|b| !b.paused && (b.connectors.github.enabled || b.connectors.linear.enabled));
        if any_tracker || self.tracker_poller.get().is_some() {
            self.tracker_poller().reconcile();
        }
        let any_chat_conn = bots.iter().any(|b| {
            !b.paused
                && (b.connectors.telegram.enabled
                    || b.connectors.slack.enabled
                    || b.connectors.discord.enabled
                    || b.connectors.github.enabled
                    || b.connectors.linear.enabled)
        });
        // D-25: Track `connectors_boot_reconciled` separately from `self.connectors.get()` so
        // an early `TestConnector` / `PostBotReply` / single-bot `reconcile_for_bot` call before
        // `boot_recover` never causes all other bots' connectors to stay permanently unstarted.
        if any_chat_conn
            && (self.connectors.get().is_none()
                || !self.connectors_boot_reconciled.load(Ordering::Acquire))
        {
            self.connectors_boot_reconciled
                .store(true, Ordering::Release);
            self.connector_manager().reload(None).ok();
        } else if let Some(mgr) = self.connectors.get()
            && let Err(err) = mgr.respawn_finished_workers()
        {
            tracing::warn!(
                kind = ?err.kind(),
                "failed to respawn finished connector workers"
            );
        }
    }

    fn reconcile_for_bot(&self, bot: &BotConfig) {
        // D-13: Keep loopback MCP tool relay routes, metrics, and live grants synchronized.
        self.tool_relay.sync_bot_routes(bot);
        if bot.connectors.telegram.enabled
            || bot.connectors.slack.enabled
            || bot.connectors.discord.enabled
            || bot.connectors.github.enabled
            || bot.connectors.linear.enabled
            || self.connectors.get().is_some()
        {
            self.connector_manager().reload(Some(&bot.id)).ok();
        }
        if bot.connectors.google.enabled || self.google_poller.get().is_some() {
            self.google_checker().reconcile();
        }
        if bot.connectors.github.enabled
            || bot.connectors.linear.enabled
            || self.tracker_poller.get().is_some()
        {
            self.tracker_poller().reconcile();
        }
        if !bot.connectors.composio.enabled {
            lock(&self.composio_statuses).remove(&bot.id);
            lock(&self.composio_last_poll_ms).remove(&bot.id);
            composio::cleanup_composio_bot(&bot.id, Some(self.store.root()), &self.tool_relay);
        }
    }

    fn reconcile_all_lazy_workers(&self) {
        if let Some(mgr) = self.connectors.get() {
            mgr.reload(None).ok();
        }
        if let Some(g) = self.google_poller.get() {
            g.reconcile();
        }
        if let Some(t) = self.tracker_poller.get() {
            t.reconcile();
        }
    }

    fn reload_connectors(&self, bot_id: Option<&BotId>, ts: u64) -> io::Result<()> {
        let bots = match bot_id {
            Some(id) => self.store.get_bot(id)?.into_iter().collect(),
            None => self.store.list_bots()?,
        };
        let has_chat = bots.iter().any(|b| {
            b.connectors.telegram.enabled
                || b.connectors.slack.enabled
                || b.connectors.discord.enabled
                || b.connectors.github.enabled
                || b.connectors.linear.enabled
        });
        if has_chat || self.connectors.get().is_some() {
            self.connector_manager().reload(bot_id)?;
        }
        let has_google = bots.iter().any(|b| b.connectors.google.enabled);
        if has_google || self.google_poller.get().is_some() {
            self.google_checker().reconcile();
        }
        let has_tracker = bots
            .iter()
            .any(|b| b.connectors.github.enabled || b.connectors.linear.enabled);
        if has_tracker || self.tracker_poller.get().is_some() {
            self.tracker_poller().reconcile();
        }
        for bot in &bots {
            if bot.connectors.composio.enabled {
                let st = composio::sync_composio_bot_with_root(
                    bot,
                    &self.secrets,
                    &self.tool_relay,
                    Some(self.store.root()),
                    &self.composio_base_url,
                    ts,
                );
                lock(&self.composio_statuses).insert(bot.id.clone(), st);
            } else {
                lock(&self.composio_statuses).remove(&bot.id);
                composio::cleanup_composio_bot(&bot.id, Some(self.store.root()), &self.tool_relay);
            }
        }
        Ok(())
    }

    fn sync_bot_sources(
        &self,
        bot: &BotConfig,
        filter: Option<ExternalSource>,
        ts: u64,
    ) -> (Vec<ExternalSource>, Vec<String>) {
        let mut synced = Vec::new();
        let mut failures = Vec::new();
        let want = |src: ExternalSource, enabled: bool| -> bool {
            match filter {
                Some(target) => target == src,
                None => enabled,
            }
        };

        if want(ExternalSource::Google, bot.connectors.google.enabled) {
            let st = self.google_checker().sync_bot_now(bot, ts);
            if let Some(err) = &st.last_error {
                tracing::warn!(
                    bot_id = %bot.id,
                    category = ?st.error_category,
                    "manual Google sync failed"
                );
                failures.push(format!("Google: {err}"));
            } else {
                synced.push(ExternalSource::Google);
            }
        }
        if want(ExternalSource::GitHub, bot.connectors.github.enabled) {
            let st = self.tracker_poller().sync_github_now(bot, ts);
            if let Some(err) = &st.last_error {
                tracing::warn!(
                    bot_id = %bot.id,
                    category = ?st.error_category,
                    "manual GitHub sync failed"
                );
                failures.push(format!("GitHub: {err}"));
            } else {
                synced.push(ExternalSource::GitHub);
            }
        }
        if want(ExternalSource::Linear, bot.connectors.linear.enabled) {
            let st = self.tracker_poller().sync_linear_now(bot, ts);
            if let Some(err) = &st.last_error {
                tracing::warn!(
                    bot_id = %bot.id,
                    category = ?st.error_category,
                    "manual Linear sync failed"
                );
                failures.push(format!("Linear: {err}"));
            } else {
                synced.push(ExternalSource::Linear);
            }
        }
        if want(ExternalSource::Composio, bot.connectors.composio.enabled) {
            let st = composio::sync_composio_bot_with_root(
                bot,
                &self.secrets,
                &self.tool_relay,
                Some(self.store.root()),
                &self.composio_base_url,
                ts,
            );
            let ok = st.last_error.is_none();
            if let Some(err) = &st.last_error {
                tracing::warn!(
                    bot_id = %bot.id,
                    category = ?st.error_category,
                    "manual Composio sync failed"
                );
                failures.push(format!("Composio: {err}"));
            }
            lock(&self.composio_statuses).insert(bot.id.clone(), st);
            if ok {
                synced.push(ExternalSource::Composio);
            }
        }
        (synced, failures)
    }

    fn collect_connector_statuses(&self, bot_id: Option<&BotId>) -> Vec<BotConnectorStatus> {
        let mut map: BTreeMap<(BotId, ExternalSource), BotConnectorStatus> = BTreeMap::new();

        let bots = match bot_id {
            Some(id) => self.store.get_bot(id).ok().flatten().into_iter().collect(),
            None => self.store.list_bots().unwrap_or_default(),
        };
        for bot in bots {
            for source in bot.connectors.enabled_sources() {
                map.insert(
                    (bot.id.clone(), source),
                    BotConnectorStatus {
                        bot_id: bot.id.clone(),
                        source,
                        enabled: true,
                        connected: false,
                        state: ConnectorHealthState::Disconnected,
                        account_label: None,
                        last_sync_ms: None,
                        last_error: None,
                        error_category: None,
                    },
                );
            }
        }

        if let Some(mgr) = self.connectors.get() {
            for st in mgr.statuses(bot_id) {
                map.insert((st.bot_id.clone(), st.source), st);
            }
        }
        if let Some(g) = self.google_poller.get() {
            for st in g.statuses(bot_id) {
                map.insert((st.bot_id.clone(), st.source), st);
            }
        }
        if let Some(t) = self.tracker_poller.get() {
            for st in t.statuses(bot_id) {
                map.insert((st.bot_id.clone(), st.source), st);
            }
        }
        for st in lock(&self.composio_statuses)
            .values()
            .filter(|s| bot_id.is_none_or(|id| &s.bot_id == id))
        {
            map.insert((st.bot_id.clone(), st.source), st.clone());
        }

        map.into_values().collect()
    }

    #[expect(clippy::too_many_arguments, reason = "item answer dispatch context")]
    fn handle_answer_bot_item(
        &self,
        registry: &Registry,
        item_id: &str,
        answer_text: Option<&str>,
        option_index: Option<u32>,
        decision_id: Option<&str>,
        request_id: Option<&str>,
        skip_remaining: bool,
        actor: &BotItemActor,
        ts: u64,
    ) -> BotRpcResponse {
        // FLOW-1: refuse before mutating so a paused bot never leaves an answered item stuck in
        // `Working` with nobody woken.
        if let Ok(Some(item)) = self.items.get_item(item_id)
            && let Ok(Some(bot)) = self.store.get_bot(&item.owner_bot_id)
            && bot.paused
        {
            return BotRpcResponse::SessionRefused(Box::new(
                krill_proto::bots::BotSessionRefusal::bot_paused(&bot.name),
            ));
        }
        match self.items.answer_item_with_options(
            item_id,
            answer_text,
            option_index,
            decision_id,
            request_id,
            actor,
            ts,
            skip_remaining,
        ) {
            Ok(outcome) => self.finish_owner_reply_on_item(registry, outcome, ts),
            Err(err) => BotRpcResponse::Error(err.to_string()),
        }
    }

    fn start_suggestion(
        &self,
        registry: &Registry,
        bot_id: BotId,
        suggestion_id: &str,
        ts: u64,
    ) -> BotRpcResponse {
        match look_around::preview_start_suggestion(&self.store, &bot_id, suggestion_id) {
            Ok((_sugg, prompt)) => {
                if let Ok(Some(bot)) = self.store.get_bot(&bot_id)
                    && !bot.paused
                    && structured::supports_structured_provider(&bot.agent_id)
                    && self.structured_spawn_permitted(registry, &bot.agent_id)
                {
                    let session_id = match self.create_at_rest_bot_session(
                        registry,
                        &bot,
                        None,
                        BotSessionKind::Suggestion,
                        None,
                        None,
                        ts,
                    ) {
                        Ok(sid) => sid,
                        Err(err) => return err.into_rpc_response(),
                    };
                    return match self.deliver_prompt_structured(
                        registry, &bot, session_id, &prompt, false, None, 0,
                    ) {
                        Ok(pid) => {
                            look_around::dismiss_suggestion(
                                &self.store,
                                &self.scheduler_state,
                                &bot_id,
                                suggestion_id,
                                ts,
                            )
                            .ok();
                            BotRpcResponse::SessionStarted {
                                bot_id,
                                session_id,
                                pid,
                            }
                        }
                        Err(err) => {
                            self.cleanup_removed_session(session_id, now_ms());
                            err.into_rpc_response()
                        }
                    };
                }
                match self.runtime.start_bot_session_with_kind(
                    registry,
                    &self.store,
                    &self.secrets,
                    &self.tool_relay,
                    &self.composio_base_url,
                    &bot_id,
                    None,
                    Some(&prompt),
                    None,
                    BotSessionKind::Suggestion,
                ) {
                    Ok((session_id, pid)) => {
                        look_around::dismiss_suggestion(
                            &self.store,
                            &self.scheduler_state,
                            &bot_id,
                            suggestion_id,
                            ts,
                        )
                        .ok();
                        BotRpcResponse::SessionStarted {
                            bot_id,
                            session_id,
                            pid,
                        }
                    }
                    Err(err) => err.into_rpc_response(),
                }
            }
            Err(err) => BotRpcResponse::Error(err.to_string()),
        }
    }

    /// `true` when `item_id` belongs to a paused bot, so an owner comment must stay a plain
    /// comment instead of answering a `NeedsYou` item nobody can be woken for (`FLOW-1`).
    fn item_bot_paused(&self, item_id: &str) -> bool {
        self.items
            .get_item(item_id)
            .ok()
            .flatten()
            .and_then(|item| self.store.get_bot(&item.owner_bot_id).ok().flatten())
            .is_some_and(|bot| bot.paused)
    }

    /// Wakes the bot after an owner answer or comment settled a `NeedsYou` item (`FLOW-1`,
    /// `FLOW-2`), and auto-dismisses any stale `"Unblock #N:"` Look Around suggestions (`C-02`).
    /// The answer is already committed to SQLite, so bot wake is dispatched asynchronously when
    /// running inside a live daemon (`C-06`) so `AnswerBotItem` returns promptly without blocking
    /// desktop/mobile UIs for 10s+.
    fn finish_owner_reply_on_item(
        &self,
        registry: &Registry,
        outcome: items::AnswerItemOutcome,
        ts: u64,
    ) -> BotRpcResponse {
        registry.notify_orch();
        if outcome.item.status != krill_proto::bots::BotItemStatus::NeedsYou {
            look_around::dismiss_unblock_suggestions_for_item(
                &self.store,
                &self.scheduler_state,
                &outcome.item.owner_bot_id,
                outcome.item.number,
                ts,
            )
            .ok();
            self.maybe_update_slack_question_card(&outcome.item);
        }
        if outcome.should_wake_bot {
            if let (Some(mgr), Some(reg)) = (
                self.self_weak.get().and_then(Weak::upgrade),
                self.registry_weak().upgrade(),
            ) {
                let item_reply = outcome.item.clone();
                let item_num = outcome.item.number;
                let outcome_for_wake = items::AnswerItemOutcome {
                    item: item_reply.clone(),
                    should_wake_bot: outcome.should_wake_bot,
                    answer_summary: outcome.answer_summary.clone(),
                    origin_session_id: outcome.origin_session_id,
                };
                let spawned = std::thread::Builder::new()
                    .name(format!("bot-item-wake-{item_num}"))
                    .stack_size(512 * 1024)
                    .spawn(move || {
                        // D-34: Isolate panics inside the async item-answer wake thread.
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            mgr.wake_bot_for_item_answer(&reg, &outcome_for_wake, ts)
                        })) {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                tracing::warn!(
                                    bot_id = %outcome_for_wake.item.owner_bot_id,
                                    item_uid = %outcome_for_wake.item.uid,
                                    "failed to deliver async item answer wake prompt"
                                );
                            }
                            Err(_) => {
                                tracing::warn!(
                                    bot_id = %outcome_for_wake.item.owner_bot_id,
                                    item_uid = %outcome_for_wake.item.uid,
                                    "async item answer wake panicked; isolated"
                                );
                            }
                        }
                    });
                if spawned.is_ok() {
                    return BotRpcResponse::Item(Box::new(item_reply));
                }
            }
            if self
                .wake_bot_for_item_answer(registry, &outcome, ts)
                .is_err()
            {
                tracing::warn!(
                    bot_id = %outcome.item.owner_bot_id,
                    item_uid = %outcome.item.uid,
                    "failed to deliver item answer wake prompt"
                );
            }
        }
        BotRpcResponse::Item(Box::new(outcome.item))
    }

    /// Asynchronously posts a Slack Block Kit quick-reply question card when a Slack-origin item
    /// enters `NeedsYou` with decision options, persisting the posted `origin_card_ts`.
    fn maybe_post_slack_question_card(&self, item: &krill_proto::bots::BotItem) {
        if item.status != krill_proto::bots::BotItemStatus::NeedsYou {
            return;
        }
        let has_options = item
            .events
            .iter()
            .rev()
            .find(|ev| !ev.decisions.is_empty())
            .is_some_and(|ev| ev.decisions.iter().any(|d| d.options.len() >= 2));
        if !has_options {
            return;
        }
        let Ok((Some(link_id), existing_card_ts)) = self.items.get_origin_link_and_card(&item.uid)
        else {
            return;
        };
        if existing_card_ts.is_some() {
            return;
        }
        let Ok(Some(link)) = self.store.get_link(&link_id) else {
            return;
        };
        if link.source != ExternalSource::Slack {
            return;
        }
        let Some(connectors) = self.connectors.get().cloned() else {
            return;
        };
        let Some(mgr_w) = self.self_weak.get().cloned() else {
            return;
        };
        let item_clone = item.clone();
        let blocks = connectors::slack::SlackSender::build_item_question_blocks(&item_clone);
        let fallback = format!("Item #{}: {}", item_clone.number, item_clone.title);
        std::thread::Builder::new()
            .name(format!("bot-slack-card-{}", item_clone.number))
            .stack_size(256 * 1024)
            .spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Ok(card_ts) =
                        connectors.send_item_question_card(&link, &fallback, &blocks)
                        && let Some(mgr) = mgr_w.upgrade()
                    {
                        mgr.items.set_origin_card_ts(&item_clone.uid, &card_ts).ok();
                    }
                }))
                .ok();
            })
            .ok();
    }

    fn bot_display_name(&self, bot_id: &BotId) -> String {
        self.store
            .get_bot(bot_id)
            .ok()
            .flatten()
            .map(|b| b.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| bot_id.as_str().to_owned())
    }

    fn notify_bot_item_needs_you_push(
        &self,
        registry: &Registry,
        item: &krill_proto::bots::BotItem,
        ts: u64,
    ) {
        if !registry.has_web_push_subscriptions() {
            return;
        }
        let bot_name = self.bot_display_name(&item.owner_bot_id);
        let question_preview = item
            .events
            .iter()
            .rev()
            .find_map(|ev| {
                ev.decisions
                    .iter()
                    .find(|d| !d.question.trim().is_empty())
                    .map(|d| d.question.as_str())
                    .or_else(|| {
                        let t = ev.text.trim();
                        (!t.is_empty()).then_some(t)
                    })
            })
            .or_else(|| {
                item.waiting_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                item.description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let title_clean = crate::mobile::push::preview_text(&item.title, 80);
        let body = match question_preview
            .map(|q| crate::mobile::push::preview_text(q, 120))
            .filter(|q| !q.is_empty() && q != &title_clean)
        {
            Some(q) if !title_clean.is_empty() => {
                crate::mobile::push::preview_text(&format!("{title_clean}: {q}"), 160)
            }
            Some(q) => q,
            None if !title_clean.is_empty() => title_clean,
            None => "Needs your input".to_owned(),
        };
        registry.notify_web_push(crate::mobile::push::PushNotification {
            title: bot_name,
            body,
            tag: format!("bot-needs:{}", item.uid),
            hash: format!("#/bots/{}/item/{}", item.owner_bot_id.as_str(), item.uid),
            category: crate::mobile::push::PushCategory::BotNeeds,
            bot_id: Some(item.owner_bot_id.as_str().to_owned()),
            session_id: None,
            item_uid: Some(item.uid.clone()),
            ts,
        });
    }

    fn build_bot_permission_push(
        &self,
        bot_id: &BotId,
        session_id: SessionId,
        req: &structured::StructuredPendingPrompt,
        ts: u64,
    ) -> crate::mobile::push::PushNotification {
        let bot_name = self.bot_display_name(bot_id);
        let title_part = crate::mobile::push::preview_text(&req.title, 80);
        let tool_part = crate::mobile::push::preview_text(&req.tool_name, 60);
        let text_part = crate::mobile::push::preview_text(&req.text, 120);
        let lead = if title_part.is_empty() {
            tool_part
        } else {
            title_part
        };
        let body = if !lead.is_empty() && !text_part.is_empty() && lead != text_part {
            crate::mobile::push::preview_text(&format!("{lead}: {text_part}"), 140)
        } else if !lead.is_empty() {
            lead
        } else if !text_part.is_empty() {
            text_part
        } else if req.kind.eq_ignore_ascii_case("question") {
            "Question awaiting your answer".to_owned()
        } else {
            "Permission approval requested".to_owned()
        };
        crate::mobile::push::PushNotification {
            title: bot_name,
            body,
            tag: format!("bot-permission:{}:{}", session_id.0, req.request_id),
            hash: format!("#/bots/{}/chat/{}", bot_id.as_str(), session_id.0),
            category: crate::mobile::push::PushCategory::BotPermission,
            bot_id: Some(bot_id.as_str().to_owned()),
            session_id: Some(session_id.0),
            item_uid: None,
            ts,
        }
    }

    fn notify_bot_access_request_push(
        &self,
        registry: &Registry,
        req: &krill_proto::bots::BotAccessRequest,
        ts: u64,
    ) {
        if !registry.has_web_push_subscriptions() {
            return;
        }
        let bot_name = self.bot_display_name(&req.bot_id);
        let sender = {
            let trimmed = req.sender_name.trim();
            if trimmed.is_empty() {
                req.sender_id.trim()
            } else {
                trimmed
            }
        };
        let source_label = match req.source {
            ExternalSource::Telegram => "Telegram",
            ExternalSource::Slack => "Slack",
            ExternalSource::Discord => "Discord",
            ExternalSource::Google => "Google",
            ExternalSource::GitHub => "GitHub",
            ExternalSource::Linear => "Linear",
            ExternalSource::Composio => "Composio",
        };
        let body = if sender.is_empty() {
            format!("New {source_label} access request")
        } else {
            crate::mobile::push::preview_text(
                &format!("{sender} requested {source_label} access"),
                120,
            )
        };
        registry.notify_web_push(crate::mobile::push::PushNotification {
            title: bot_name,
            body,
            tag: format!("bot-access:{}:{}", req.bot_id.as_str(), req.token),
            hash: format!("#/bots/{}", req.bot_id.as_str()),
            category: crate::mobile::push::PushCategory::BotAccess,
            bot_id: Some(req.bot_id.as_str().to_owned()),
            session_id: None,
            item_uid: None,
            ts,
        });
    }

    /// Asynchronously updates an existing Slack Block Kit question card (e.g. clearing buttons
    /// after the owner answers from desktop or mobile).
    fn maybe_update_slack_question_card(&self, item: &krill_proto::bots::BotItem) {
        let Ok((Some(link_id), Some(card_ts))) = self.items.get_origin_link_and_card(&item.uid)
        else {
            return;
        };
        let Ok(Some(link)) = self.store.get_link(&link_id) else {
            return;
        };
        if link.source != ExternalSource::Slack {
            return;
        }
        let Some(connectors) = self.connectors.get().cloned() else {
            return;
        };
        let blocks = connectors::slack::SlackSender::build_item_question_blocks(item);
        let fallback = format!("Item #{}: {}", item.number, item.title);
        std::thread::Builder::new()
            .name(format!("bot-slack-card-upd-{}", item.number))
            .stack_size(256 * 1024)
            .spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    connectors
                        .update_item_question_card(&link, &card_ts, &fallback, &blocks)
                        .ok();
                }))
                .ok();
            })
            .ok();
    }

    /// Delivers the owner's answer to the session that asked: its group thread (`FLOW-5`), the
    /// live session, or a dormant non-Home chat resumed in place (`FLOW-8`), falling back to the
    /// bot's Home session.
    fn wake_bot_for_item_answer(
        &self,
        registry: &Registry,
        outcome: &items::AnswerItemOutcome,
        ts: u64,
    ) -> Result<(), String> {
        let bot = self
            .store
            .get_bot(&outcome.item.owner_bot_id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("bot not found: {}", outcome.item.owner_bot_id.as_str()))?;
        self.runtime.reset_mail_hops_for_bot(&bot.id);
        let wake_prompt = format!(
            "[Owner answered item #{}: {}]\nDecision: {}",
            outcome.item.number, outcome.item.title, outcome.answer_summary
        );
        if let Some(origin) = outcome.origin_session_id
            && self.runtime.parallel_lane(origin).is_some()
        {
            self.answer_lane(
                registry,
                &bot,
                origin,
                &wake_prompt,
                &outcome.answer_summary,
            );
            return Ok(());
        }
        if let Some(origin) = outcome.origin_session_id
            && self.runtime.session_belongs_to_bot(origin, &bot.id)
        {
            let delivered = if let Some((group_id, thread_id)) =
                self.runtime.group_key_for_session(origin)
            {
                // D-18: Validate that the group still exists and `bot` is still a member before
                // dispatching into the group room; otherwise fall back cleanly to Home.
                let group_still_valid = self
                    .store
                    .get_group(&group_id)
                    .ok()
                    .flatten()
                    .is_some_and(|g| g.bot_ids.contains(&bot.id));
                if group_still_valid {
                    self.deliver_group_target(
                        registry,
                        &group_id,
                        &thread_id,
                        &bot,
                        &wake_prompt,
                        ts,
                    )
                } else {
                    Err("originating group was deleted or bot was removed".to_owned())
                }
            } else if let Ok(Some(rec)) = self.journal.get_session(origin)
                && rec.lifecycle != BotSessionLifecycle::Closed
                && (rec.engine_mode == BotEngineMode::Structured
                    || rec.lifecycle == BotSessionLifecycle::AtRest)
            {
                if rec.engine_mode == BotEngineMode::Structured {
                    self.deliver_prompt_structured(
                        registry,
                        &bot,
                        origin,
                        &wake_prompt,
                        false,
                        rec.link_id.clone(),
                        0,
                    )
                    .map(|_| ())
                    .map_err(|err| err.message())
                } else {
                    self.wake_at_rest_pty_session(registry, &bot, origin, Some(&wake_prompt), ts)
                        .map(|_| ())
                        .map_err(|err| err.message())
                }
            } else if registry.is_bot_session_live(origin) {
                self.runtime
                    .deliver_turn(registry, &self.store, origin, &bot.id, &wake_prompt)
            } else if self.runtime.session_kind(origin) != Some(BotSessionKind::Home)
                && !registry.is_session_closed(origin)
                && registry.is_bot_session_resumable(origin)
            {
                registry
                    .resume_bot_session_with_prompt(origin, Some(&wake_prompt))
                    .map(|_| ())
            } else {
                Err("originating session is gone".to_owned())
            };
            if delivered.is_ok() {
                return Ok(());
            }
            tracing::warn!(
                bot_id = %bot.id,
                item_uid = %outcome.item.uid,
                session = origin.0,
                "item answer could not reach the originating session; waking Home"
            );
        }
        self.deliver_or_wake_bot_in(registry, &bot.id, &wake_prompt, ts)
            .map(|_| ())
    }

    /// Evaluates rate-limit auto-continues across both live PTY and `Structured`/`AtRest`
    /// bot sessions.
    pub(crate) fn poll_rate_limit_auto_continues_in(
        &self,
        registry: &Registry,
        auto_continue_enabled: bool,
        accounts: &krill_proto::usage::AccountsSnapshot,
        now_secs: u64,
    ) -> Vec<SessionId> {
        self.runtime.poll_rate_limit_auto_continues_with_structured(
            registry,
            &self.store,
            self.connectors.get().map(Arc::as_ref),
            auto_continue_enabled,
            accounts,
            now_secs,
            |sid, bot_id| {
                let rec = self.journal.get_session(sid).ok().flatten()?;
                if &rec.bot_id != bot_id
                    || rec.lifecycle == BotSessionLifecycle::Closed
                    || rec.engine_mode != BotEngineMode::Structured
                {
                    return None;
                }
                if self.is_session_busy_for_control(registry, sid) {
                    return None;
                }
                let acct_id = rec.account_home.as_deref().and_then(|home| {
                    accounts
                        .accounts
                        .iter()
                        .find(|a| a.profile_dir == home)
                        .map(|a| a.id.clone())
                });
                Some(acct_id)
            },
            |bot, sid, prompt, link_id| {
                self.deliver_prompt_structured_with_hooks(
                    registry,
                    bot,
                    sid,
                    prompt,
                    false,
                    link_id,
                    0,
                    PromptOrigin::NonOwner,
                    None,
                    None,
                )
                .map(|(_pid, seq)| seq)
                .map_err(|err| err.message())
            },
        )
    }

    /// Sends inter-bot mail and wakes target bots through structured/`AtRest`-aware routing.
    #[expect(clippy::too_many_arguments, reason = "inter-bot mail routing context")]
    pub(crate) fn send_bot_mail_from_session(
        &self,
        registry: &Registry,
        caller_session: Option<SessionId>,
        from: &str,
        to_bot: &str,
        subject: &str,
        body: &str,
        thread_id: Option<&str>,
    ) -> Result<String, String> {
        self.runtime.send_bot_mail_from_session_with_wake(
            registry,
            &self.store,
            caller_session,
            from,
            to_bot,
            subject,
            body,
            thread_id,
            |target, notice, next_hop, ts| {
                self.deliver_or_wake_bot_with_mail_hop_in(
                    registry, &target.id, notice, next_hop, ts,
                )
                .ok();
            },
        )
    }

    /// Wakes or delivers a prompt into a bot's Home session, supporting both `AtRest`/structured
    /// sessions (lazy wake) and legacy PTY sessions cleanly.
    pub(crate) fn deliver_or_wake_bot_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        prompt: &str,
        ts: u64,
    ) -> Result<(SessionId, bool), String> {
        self.deliver_or_wake_bot_with_mail_hop_in(registry, bot_id, prompt, 0, ts)
    }

    /// Wakes or delivers a prompt into a bot's Home session with explicit `mail_hop` propagation.
    pub(crate) fn deliver_or_wake_bot_with_mail_hop_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        prompt: &str,
        mail_hop: u32,
        ts: u64,
    ) -> Result<(SessionId, bool), String> {
        self.deliver_or_wake_bot_with_mail_hop_in_with_hooks(
            registry, bot_id, prompt, mail_hop, ts, None, None, None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "home delivery/wake with optional hooks and delegation id"
    )]
    pub(crate) fn deliver_or_wake_bot_with_mail_hop_in_with_hooks(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        prompt: &str,
        mail_hop: u32,
        ts: u64,
        delegation_id: Option<&str>,
        on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
        on_rollback: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<(SessionId, bool), String> {
        let bot = self.store.get_bot(bot_id).ok().flatten();
        if let Some(ref b) = bot
            && b.paused
        {
            return Err(format!("bot {} is paused", b.name));
        }
        let bot_created_at_ms = bot.as_ref().map_or(0, |b| b.created_at_ms);
        let home_lock = self.runtime.home_launch_lock(bot_id);
        let home_guard = lock(&home_lock);
        if let Some(sid) = self.runtime.active_or_at_rest_home_session_for_bot_since(
            registry,
            bot_id,
            bot_created_at_ms,
        ) && let Ok(Some(rec)) = self.journal.get_session(sid)
            && rec.lifecycle != BotSessionLifecycle::Closed
            && (rec.engine_mode == BotEngineMode::Structured
                || rec.lifecycle == BotSessionLifecycle::AtRest)
            && let Some(ref b) = bot
        {
            drop(home_guard);
            if rec.engine_mode == BotEngineMode::Structured {
                self.deliver_prompt_structured_with_hooks(
                    registry,
                    b,
                    sid,
                    prompt,
                    false,
                    None,
                    mail_hop,
                    PromptOrigin::NonOwner,
                    on_bound,
                    on_rollback,
                )
                .map_err(|err| err.message())?;
                return Ok((sid, rec.lifecycle == BotSessionLifecycle::AtRest));
            }
            self.wake_at_rest_pty_session_with_hooks(
                registry,
                b,
                sid,
                Some(prompt),
                ts,
                delegation_id,
                on_bound,
                on_rollback,
            )
            .map_err(|err| err.message())?;
            if mail_hop > 0 {
                self.runtime.set_active_mail_hop(sid, mail_hop);
            }
            return Ok((sid, true));
        }
        if let Some(ref b) = bot
            && self
                .runtime
                .live_session_for_bot_since(registry, bot_id, bot_created_at_ms)
                .is_none()
            && sync::engine_mode_for_provider(&b.agent_id) == BotEngineMode::Structured
            && self.structured_spawn_permitted(registry, &b.agent_id)
        {
            let sid = self
                .create_at_rest_bot_session(registry, b, None, BotSessionKind::Home, None, None, ts)
                .map_err(|err| err.message())?;
            drop(home_guard);
            self.deliver_prompt_structured_with_hooks(
                registry,
                b,
                sid,
                prompt,
                false,
                None,
                mail_hop,
                PromptOrigin::NonOwner,
                on_bound,
                on_rollback,
            )
            .map_err(|err| err.message())?;
            return Ok((sid, true));
        }
        drop(home_guard);
        self.runtime.deliver_or_wake_bot_with_mail_hop_and_hooks(
            registry,
            &self.store,
            &self.secrets,
            &self.tool_relay,
            &self.composio_base_url,
            bot_id,
            prompt,
            mail_hop,
            ts,
            delegation_id,
            on_bound,
            on_rollback,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "group bot turn dispatch context")]
    fn deliver_group_turn_in(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        group_id: &str,
        thread_id: &str,
        prompt: &str,
        ts: u64,
        on_bound: Option<&mut dyn FnMut(SessionId, u64)>,
        on_rollback: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<(SessionId, u64, bool), String> {
        let bot = self.store.get_bot(bot_id).ok().flatten();
        let group_lock = self.runtime.group_launch_lock(bot_id, group_id, thread_id);
        let group_guard = lock(&group_lock);
        if let Some(sid) = self
            .runtime
            .active_or_at_rest_group_session_for_bot(registry, bot_id, group_id, thread_id)
            && let Ok(Some(rec)) = self.journal.get_session(sid)
            && rec.lifecycle != BotSessionLifecycle::Closed
            && (rec.engine_mode == BotEngineMode::Structured
                || rec.lifecycle == BotSessionLifecycle::AtRest)
            && let Some(ref b) = bot
        {
            drop(group_guard);
            let started = rec.lifecycle == BotSessionLifecycle::AtRest;
            if rec.engine_mode == BotEngineMode::Structured {
                let (_pid, seq) = self
                    .deliver_prompt_structured_with_hooks(
                        registry,
                        b,
                        sid,
                        prompt,
                        false,
                        None,
                        0,
                        PromptOrigin::NonOwner,
                        on_bound,
                        on_rollback,
                    )
                    .map_err(|err| err.message())?;
                return Ok((sid, seq, started));
            }
            self.wake_at_rest_pty_session(registry, b, sid, Some(prompt), ts)
                .map_err(|err| err.message())?;
            let seq = self.runtime.active_turn_seq(sid).unwrap_or(1);
            if let Some(cb) = on_bound {
                cb(sid, seq);
            }
            return Ok((sid, seq, started));
        }
        if let Some(ref b) = bot
            && self
                .runtime
                .active_or_at_rest_group_session_for_bot(registry, bot_id, group_id, thread_id)
                .is_none()
            && sync::engine_mode_for_provider(&b.agent_id) == BotEngineMode::Structured
            && self.structured_spawn_permitted(registry, &b.agent_id)
        {
            let sid = self
                .create_at_rest_bot_session(
                    registry,
                    b,
                    None,
                    BotSessionKind::Group,
                    None,
                    Some((group_id.to_owned(), thread_id.to_owned())),
                    ts,
                )
                .map_err(|err| err.message())?;
            drop(group_guard);
            let (_pid, seq) = self
                .deliver_prompt_structured_with_hooks(
                    registry,
                    b,
                    sid,
                    prompt,
                    false,
                    None,
                    0,
                    PromptOrigin::NonOwner,
                    on_bound,
                    on_rollback,
                )
                .map_err(|err| err.message())?;
            return Ok((sid, seq, true));
        }
        drop(group_guard);
        self.runtime.deliver_group_turn_with_hooks(
            registry,
            &self.store,
            &self.secrets,
            &self.tool_relay,
            &self.composio_base_url,
            bot_id,
            group_id,
            thread_id,
            prompt,
            ts,
            on_bound,
            on_rollback,
        )
    }

    fn dispatch_external_message_in(
        &self,
        registry: &Registry,
        msg: &InboundExternalMessage,
        ts: u64,
        mut on_bound: Option<&mut dyn FnMut(SessionId, Option<u64>)>,
        mut on_rollback: Option<&mut dyn FnMut(SessionId, Option<u64>)>,
    ) -> io::Result<DispatchOutcome> {
        let bot = self.store.get_bot(&msg.bot_id).ok().flatten();
        let has_existing_journal_external = self
            .journal
            .list_bot_sessions(Some(&msg.bot_id), false)
            .unwrap_or_default()
            .iter()
            .any(|s| {
                s.kind == BotSessionKind::External
                    && s.lifecycle != BotSessionLifecycle::Closed
                    && (s.engine_mode == BotEngineMode::Structured
                        || s.lifecycle == BotSessionLifecycle::AtRest)
            });
        let prefer_structured = bot.as_ref().is_some_and(|b| {
            sync::engine_mode_for_provider(&b.agent_id) == BotEngineMode::Structured
                && self.structured_spawn_permitted(registry, &b.agent_id)
        });
        if (prefer_structured || has_existing_journal_external)
            && let Some(ref b) = bot
        {
            let initial_link = self.store.lookup_or_create_link(
                &msg.bot_id,
                msg.source,
                msg.workspace_id.as_deref(),
                &msg.channel_id,
                msg.thread_id.as_deref(),
                msg.acts_for.clone(),
                ts,
            )?;
            // Hold a per-link lock across re-read + `create_at_rest_bot_session` + `bind_link_session`
            // so concurrent inbound messages on an unbound external link never create duplicate sessions.
            let link_lock = self.runtime.external_link_lock(&initial_link.id);
            let link_guard = lock(&link_lock);
            let mut link = self
                .store
                .get_link(&initial_link.id)?
                .unwrap_or(initial_link);
            let existing_structured = link.session_id.and_then(|sid| {
                if self.runtime.is_taken_over(sid) {
                    return None;
                }
                let rec = self.journal.get_session(sid).ok().flatten()?;
                (rec.lifecycle != BotSessionLifecycle::Closed
                    && (rec.engine_mode == BotEngineMode::Structured
                        || rec.lifecycle == BotSessionLifecycle::AtRest))
                    .then_some((sid, rec))
            });
            if existing_structured.is_some()
                || (prefer_structured
                    && link
                        .session_id
                        .is_none_or(|sid| !registry.is_bot_session_live(sid)))
            {
                let formatted = runtime::format_external_prompt(msg);
                self.runtime.reset_mail_hops_for_bot(&msg.bot_id);
                self.runtime
                    .clear_restart_cuts_for_link(&msg.bot_id, &link.id);
                let (sid, rec, started_new) = if let Some((sid, rec)) = existing_structured {
                    (sid, rec, false)
                } else {
                    let sid = self
                        .create_at_rest_bot_session(
                            registry,
                            b,
                            None,
                            BotSessionKind::External,
                            Some(link.id.clone()),
                            None,
                            ts,
                        )
                        .map_err(|err| io::Error::other(err.message()))?;
                    if let Some(updated) = self.store.bind_link_session(&link.id, sid, ts)? {
                        link = updated;
                    }
                    let rec = self
                        .journal
                        .get_session(sid)
                        .map_err(io::Error::other)?
                        .ok_or_else(|| {
                            io::Error::other("external bot session missing in journal")
                        })?;
                    (sid, rec, true)
                };
                self.tool_relay
                    .update_session_link(&msg.bot_id, sid, &link.id);
                drop(link_guard);

                if rec.engine_mode == BotEngineMode::Structured {
                    let mut bound_adapt = |s: SessionId, seq: u64| {
                        if let Some(cb) = on_bound.as_deref_mut() {
                            cb(s, Some(seq));
                        }
                    };
                    let mut rollback_adapt = |s: SessionId, seq: u64| {
                        if let Some(rb) = on_rollback.as_deref_mut() {
                            rb(s, Some(seq));
                        }
                    };
                    self.deliver_prompt_structured_with_hooks(
                        registry,
                        b,
                        sid,
                        &formatted,
                        false,
                        Some(link.id.clone()),
                        0,
                        PromptOrigin::NonOwner,
                        Some(&mut bound_adapt),
                        Some(&mut rollback_adapt),
                    )
                    .map_err(|err| io::Error::other(err.message()))?;
                    return Ok(DispatchOutcome {
                        link,
                        session_id: sid,
                        started_new_session: started_new,
                    });
                }
                self.wake_at_rest_pty_session(registry, b, sid, Some(&formatted), ts)
                    .map_err(|err| io::Error::other(err.message()))?;
                let seq = self.runtime.active_turn_seq(sid);
                if let Some(cb) = on_bound {
                    cb(sid, seq);
                }
                return Ok(DispatchOutcome {
                    link,
                    session_id: sid,
                    started_new_session: started_new,
                });
            }
            drop(link_guard);
        }
        let (link, session_id, started_new_session) =
            self.runtime.dispatch_external_message_with_hooks(
                registry,
                &self.store,
                &self.secrets,
                &self.tool_relay,
                &self.composio_base_url,
                msg,
                ts,
                on_bound,
                on_rollback,
            )?;
        Ok(DispatchOutcome {
            link,
            session_id,
            started_new_session,
        })
    }
}

/// Authorizes a request coming from inside a live bot session (`Scope::Session(bot_sid)`).
/// Enforces owner-only secrets/bot-management isolation and restricts self-targeted mutations.
fn authorize_bot_session_rpc(
    store: &BotStore,
    items: &BotItemsStore,
    caller_bot: &BotId,
    caller_is_owner_private: bool,
    req: &BotRpcRequest,
) -> Result<(), String> {
    let deny = |why: &str| Err(format!("permission denied for bot session: {why}"));
    match req {
        BotRpcRequest::WithCapabilities { request, .. } => {
            authorize_bot_session_rpc(store, items, caller_bot, caller_is_owner_private, request)
        }
        // Safe reads:
        BotRpcRequest::ListBots
        | BotRpcRequest::GetBot { .. }
        | BotRpcRequest::GetSoul { .. }
        | BotRpcRequest::GetMemory { .. }
        | BotRpcRequest::GetMemoryHistory { .. }
        | BotRpcRequest::GetMemoryTidyStatus { .. }
        | BotRpcRequest::ListMemoryTopics { .. }
        | BotRpcRequest::GetMemoryTopic { .. }
        | BotRpcRequest::ListSuggestions { .. }
        | BotRpcRequest::ListItems { .. }
        | BotRpcRequest::ListItemsPage { .. }
        | BotRpcRequest::GetBotItem { .. }
        | BotRpcRequest::GetBotItemWorkroom { .. }
        | BotRpcRequest::ListGroups
        | BotRpcRequest::ReadGroup { .. }
        | BotRpcRequest::ListGroupSummaries
        | BotRpcRequest::ReadGroupRoom { .. }
        | BotRpcRequest::ConnectorStatus { .. }
        | BotRpcRequest::ToolRelayStatus
        | BotRpcRequest::ListBotSessions { .. }
        | BotRpcRequest::GetBotAvatar { .. }
        | BotRpcRequest::GetDefaultTrackerBots
        | BotRpcRequest::ListAgentModels { .. }
        | BotRpcRequest::GetBotUpcoming { .. }
        | BotRpcRequest::GetBotSettingsExtras { .. }
        | BotRpcRequest::ListBotOffers { .. }
        | BotRpcRequest::ListImportedSources => Ok(()),
        BotRpcRequest::SendBotMail { from, .. } => {
            let trimmed = from.trim();
            if trimmed == caller_bot.as_str() || trimmed == format!("bot:{}", caller_bot.as_str()) {
                Ok(())
            } else {
                deny("bot cannot spoof SendBotMail sender")
            }
        }
        // A bot proposes bots only from its own chat; the owner answers them.
        BotRpcRequest::OfferBot { bot_id, .. } if bot_id == caller_bot => Ok(()),
        BotRpcRequest::OfferBot { .. } => deny("cannot propose a bot for another bot"),
        BotRpcRequest::SendGroupMessage {
            group_id,
            sender,
            text,
            ..
        }
        | BotRpcRequest::SendGroupMessageWithAudience {
            group_id,
            sender,
            text,
            ..
        } => {
            if text.trim().eq_ignore_ascii_case("/clear") {
                return deny("owner-only bot RPC");
            }
            let group = store
                .get_group(group_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("group not found: {group_id}"))?;
            if !group.bot_ids.contains(caller_bot) {
                return deny("bot is not a member of target group");
            }
            let trimmed = sender.trim();
            if trimmed.is_empty() {
                return deny("bot group message sender cannot be empty");
            }
            if trimmed == caller_bot.as_str() || trimmed == format!("bot:{}", caller_bot.as_str()) {
                Ok(())
            } else {
                deny("bot cannot impersonate another group sender")
            }
        }

        // A bot may only propose Up Next suggestions for itself (`FLOW-7`).
        BotRpcRequest::CreateSuggestion { bot_id, .. } => {
            if bot_id == caller_bot {
                Ok(())
            } else {
                deny("cannot create suggestions for another bot")
            }
        }
        // Self-scoped read: only a bot's owner-private non-group session (`Home`/`Chat`,
        // unlinked, no `group_key`) may inspect its own recent owner-private chats.
        // Bots with `can_orchestrate_bots = true` may also inspect other bots' recent chats
        // from their owner-private session.
        BotRpcRequest::ListBotRecentChats { bot_id, .. } => {
            if !caller_is_owner_private {
                deny("only owner-private bot sessions can read recent chats")
            } else if bot_id == caller_bot || caller_can_orchestrate_bots(store, caller_bot) {
                Ok(())
            } else {
                deny("cannot read another bot's recent chats")
            }
        }
        BotRpcRequest::ReadBotChat { bot_id, .. } => {
            if !caller_is_owner_private {
                deny("only owner-private bot sessions can read chat transcripts")
            } else if bot_id == caller_bot || caller_can_orchestrate_bots(store, caller_bot) {
                Ok(())
            } else {
                deny("cannot read another bot's chat transcript")
            }
        }
        BotRpcRequest::DelegateBotTask { from_bot_id, .. } => {
            if !caller_is_owner_private {
                deny("only owner-private bot sessions can delegate tasks")
            } else if !caller_can_orchestrate_bots(store, caller_bot) {
                deny("bot does not have can_orchestrate_bots permission")
            } else if from_bot_id.as_ref().is_some_and(|id| id != caller_bot) {
                deny("bot cannot spoof DelegateBotTask sender")
            } else {
                Ok(())
            }
        }
        BotRpcRequest::ListBotDelegations { .. } | BotRpcRequest::GetBotDelegation { .. } => {
            if !caller_is_owner_private {
                deny("only owner-private bot sessions can view delegations")
            } else if caller_can_orchestrate_bots(store, caller_bot) {
                Ok(())
            } else {
                deny("bot does not have can_orchestrate_bots permission")
            }
        }

        // Self-scoped safe actions:
        BotRpcRequest::SetSoul { bot_id, .. }
        | BotRpcRequest::ForgetMemoryFact { bot_id, .. }
        | BotRpcRequest::EditMemoryFact { bot_id, .. }
        | BotRpcRequest::UndoMemoryChange { bot_id, .. }
        | BotRpcRequest::RunMemoryTidy { bot_id }
        | BotRpcRequest::UndoMemoryTidy { bot_id, .. }
        | BotRpcRequest::SetMemoryTopic { bot_id, .. }
        | BotRpcRequest::RunLookAround { bot_id }
        | BotRpcRequest::RunScheduleNow { bot_id, .. }
        | BotRpcRequest::DismissSuggestion { bot_id, .. }
        | BotRpcRequest::MarkBotItemsOpened { bot_id, .. }
        | BotRpcRequest::PostBotReply { bot_id, .. } => {
            if bot_id == caller_bot {
                Ok(())
            } else {
                deny("cannot modify another bot's resources")
            }
        }
        BotRpcRequest::UpdateMemory {
            bot_id,
            allow_deletions,
            ..
        } => {
            if *allow_deletions {
                deny("bots cannot bypass MemoryGuard allow_deletions")
            } else if bot_id != caller_bot {
                deny("cannot update another bot's memory")
            } else {
                Ok(())
            }
        }
        BotRpcRequest::MarkUpNextSeen { bot_id } => match bot_id {
            Some(id) if id == caller_bot => Ok(()),
            _ => deny("cannot mark another bot's Up Next state"),
        },
        BotRpcRequest::CreateItem(params) => {
            if &params.bot_id == caller_bot {
                Ok(())
            } else {
                deny("cannot create items for another bot")
            }
        }
        BotRpcRequest::UpdateItem(params) => {
            ensure_bot_owns_item(items, caller_bot, &params.item_id)
        }
        // A bot manages its own schedules (Orca `automations create --bot <self>`). A schedule only
        // wakes the bot with a prompt in its own session, so it grants nothing the bot lacks.
        BotRpcRequest::UpdateBot(params) if params.schedules.is_some() => {
            if &params.bot_id != caller_bot {
                deny("cannot modify another bot's schedules")
            } else if updates_only_schedules(params) {
                Ok(())
            } else {
                deny("owner-only bot RPC")
            }
        }
        BotRpcRequest::AddItemComment { item_id, .. }
        | BotRpcRequest::AddItemLink { item_id, .. } => {
            ensure_bot_owns_item(items, caller_bot, item_id)
        }

        // Owner-only RPCs denied to bot sessions:
        BotRpcRequest::CreateBot(_)
        | BotRpcRequest::CreateBotV2(_)
        | BotRpcRequest::UpdateBot(_)
        | BotRpcRequest::UpdateBotExtras(_)
        | BotRpcRequest::DeleteBot { .. }
        | BotRpcRequest::StartBotSession { .. }
        | BotRpcRequest::SendBotChatPrompt { .. }
        | BotRpcRequest::RenameBotChat { .. }
        | BotRpcRequest::RegenerateBotChatTitle { .. }
        | BotRpcRequest::StartSuggestion { .. }
        | BotRpcRequest::ResetBotChat { .. }
        | BotRpcRequest::RestartBotSession { .. }
        | BotRpcRequest::SwitchBotSessionAgent { .. }
        | BotRpcRequest::ClearBotChat { .. }
        | BotRpcRequest::TakeoverBotTerminal { .. }
        | BotRpcRequest::GetBotChatState { .. }
        | BotRpcRequest::RespondBotStructuredPrompt { .. }
        | BotRpcRequest::InterruptBotTurn { .. }
        | BotRpcRequest::CancelQueuedBotPrompt { .. }
        | BotRpcRequest::PromoteQueuedBotPrompt { .. }
        | BotRpcRequest::FollowUpBotItem { .. }
        | BotRpcRequest::StopBotItemWorker { .. }
        | BotRpcRequest::RerouteBotItem { .. }
        | BotRpcRequest::StopBotSession { .. }
        | BotRpcRequest::RetryBotKickoff { .. }
        | BotRpcRequest::TakeOverWorkspace { .. }
        | BotRpcRequest::SendBotRunAgain { .. }
        | BotRpcRequest::AnswerBotItem { .. }
        | BotRpcRequest::AnswerBotItemWithOptions { .. }
        | BotRpcRequest::CreateGroup { .. }
        | BotRpcRequest::UpdateGroup { .. }
        | BotRpcRequest::DeleteGroup { .. }
        | BotRpcRequest::ReorderGroups { .. }
        | BotRpcRequest::NewGroupThread { .. }
        | BotRpcRequest::StopGroup { .. }
        | BotRpcRequest::SetGroupReplyAudience { .. }
        | BotRpcRequest::StopGroupMember { .. }
        | BotRpcRequest::ClearGroupThread { .. }
        | BotRpcRequest::SetConnectorConfig { .. }
        | BotRpcRequest::SetSecret { .. }
        | BotRpcRequest::DeleteSecret { .. }
        | BotRpcRequest::ReloadConnectors { .. }
        | BotRpcRequest::ListAccessRequests { .. }
        | BotRpcRequest::DecideAccessRequest { .. }
        | BotRpcRequest::RedeemPairingCode { .. }
        | BotRpcRequest::StartGoogleOAuth { .. }
        | BotRpcRequest::TriggerSyncNow { .. }
        | BotRpcRequest::ExportBotZip { .. }
        | BotRpcRequest::ImportBotZip { .. }
        | BotRpcRequest::ImportBotZipV2 { .. }
        | BotRpcRequest::UploadBotAvatar { .. }
        | BotRpcRequest::ImportExternalBots { .. }
        | BotRpcRequest::ImportExternalBotCopy { .. }
        | BotRpcRequest::SetDefaultTrackerBot { .. }
        | BotRpcRequest::TestConnector { .. }
        | BotRpcRequest::StartMcpOAuth { .. }
        | BotRpcRequest::McpOAuthStatus { .. }
        | BotRpcRequest::CancelMcpOAuth { .. }
        | BotRpcRequest::ListComposioConnections { .. }
        | BotRpcRequest::StartComposioConnect { .. }
        | BotRpcRequest::DisconnectComposioAccount { .. }
        | BotRpcRequest::UpdateBotSettingsExtras { .. }
        | BotRpcRequest::RemoveBotMember { .. }
        | BotRpcRequest::ResolveBotOffer { .. }
        | BotRpcRequest::SendBotParallelTurn { .. }
        | BotRpcRequest::ListBotParallelTurns { .. }
        | BotRpcRequest::CancelBotParallelTurn { .. }
        | BotRpcRequest::SendBotParallelTurnFollowUp { .. }
        | BotRpcRequest::UpdateBotWorkerConfig { .. }
        | BotRpcRequest::GetBotEvents { .. }
        | BotRpcRequest::ListBotFolders
        | BotRpcRequest::CreateBotFolder { .. }
        | BotRpcRequest::UpdateBotFolder { .. }
        | BotRpcRequest::DeleteBotFolder { .. }
        | BotRpcRequest::ReorderBotFolders { .. } => deny("owner-only bot RPC"),
    }
}

/// True when an `UpdateBot` changes nothing but `schedules`. Destructured so a new field must be classified here.
fn updates_only_schedules(params: &UpdateBotParams) -> bool {
    let UpdateBotParams {
        bot_id: _,
        schedules: _,
        name,
        description,
        emoji,
        avatar,
        agent_id,
        model,
        effort,
        permission_mode,
        workspace,
        paused,
        first_run_completed,
        notifications,
        look_around,
        memory_tidy,
        mcp_tools,
        can_orchestrate_bots,
    } = params;
    name.is_none()
        && can_orchestrate_bots.is_none()
        && description.is_none()
        && emoji.is_unchanged()
        && avatar.is_unchanged()
        && agent_id.is_none()
        && model.is_unchanged()
        && effort.is_unchanged()
        && permission_mode.is_none()
        && workspace.is_unchanged()
        && paused.is_none()
        && first_run_completed.is_none()
        && notifications.is_none()
        && look_around.is_none()
        && memory_tidy.is_none()
        && mcp_tools.is_none()
}

fn qualify_bot_item_id(bot_id: &BotId, raw: &str) -> String {
    let trimmed = raw.trim();
    let num_str = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !num_str.is_empty() && num_str.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}#{num_str}", bot_id.as_str())
    } else {
        trimmed.to_owned()
    }
}

fn ensure_bot_owns_item(
    items: &BotItemsStore,
    caller_bot: &BotId,
    item_id: &str,
) -> Result<(), String> {
    let effective_id = qualify_bot_item_id(caller_bot, item_id);
    match items.get_item(&effective_id) {
        Ok(Some(item)) if &item.owner_bot_id == caller_bot => Ok(()),
        Ok(Some(_)) => Err("permission denied: item owned by another bot".to_owned()),
        Ok(None) => Err(format!("bot item not found: {item_id}")),
        Err(err) => Err(err.to_string()),
    }
}

struct InFlightScheduleGuard<'a> {
    in_flight: &'a Mutex<HashSet<(BotId, String)>>,
    key: (BotId, String),
}

impl Drop for InFlightScheduleGuard<'_> {
    fn drop(&mut self) {
        lock(self.in_flight).remove(&self.key);
    }
}

/// Returns `true` for expected client validation or stale-ID lookup errors that should log
/// at `DEBUG` rather than `WARN`.
fn is_expected_bot_rpc_error(msg: &str) -> bool {
    let trimmed = msg.trim();
    trimmed.starts_with("bot not found")
        || trimmed == "send a message first to generate a title"
        || trimmed.starts_with("cannot regenerate title for")
}

/// Returns a redacted, safely truncated diagnostic prefix (up to 64 bytes, stripped of paths
/// and colon-delimited details) for structured L-04 logs instead of collapsing to opaque `"error"`.
fn redacted_err_kind(msg: &str) -> &str {
    let line = msg.lines().next().unwrap_or("").trim();
    let before_colon = line.split(':').next().unwrap_or("").trim();
    let before_path = before_colon.split(['/', '\\']).next().unwrap_or("").trim();
    let mut end = before_path.len().min(64);
    while end > 0 && !before_path.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    let prefix = before_path.get(..end).unwrap_or("").trim();
    if prefix.is_empty() { "error" } else { prefix }
}

const fn bot_rpc_variant_name(req: &BotRpcRequest) -> &'static str {
    match req {
        BotRpcRequest::ListBots => "ListBots",
        BotRpcRequest::GetBot { .. } => "GetBot",
        BotRpcRequest::CreateBot(_) => "CreateBot",
        BotRpcRequest::UpdateBot(_) => "UpdateBot",
        BotRpcRequest::DeleteBot { .. } => "DeleteBot",
        BotRpcRequest::StartBotSession { .. } => "StartBotSession",
        BotRpcRequest::GetSoul { .. } => "GetSoul",
        BotRpcRequest::SetSoul { .. } => "SetSoul",
        BotRpcRequest::GetMemory { .. } => "GetMemory",
        BotRpcRequest::UpdateMemory { .. } => "UpdateMemory",
        BotRpcRequest::ForgetMemoryFact { .. } => "ForgetMemoryFact",
        BotRpcRequest::RunMemoryTidy { .. } => "RunMemoryTidy",
        BotRpcRequest::RunLookAround { .. } => "RunLookAround",
        BotRpcRequest::ListItems { .. } => "ListItems",
        BotRpcRequest::CreateItem(_) => "CreateItem",
        BotRpcRequest::UpdateItem(_) => "UpdateItem",
        BotRpcRequest::AddItemComment { .. } => "AddItemComment",
        BotRpcRequest::AddItemLink { .. } => "AddItemLink",
        BotRpcRequest::ListGroups => "ListGroups",
        BotRpcRequest::CreateGroup { .. } => "CreateGroup",
        BotRpcRequest::SendBotMail { .. } => "SendBotMail",
        BotRpcRequest::PostBotReply { .. } => "PostBotReply",
        BotRpcRequest::SetConnectorConfig { .. } => "SetConnectorConfig",
        BotRpcRequest::SetSecret { .. } => "SetSecret",
        BotRpcRequest::DeleteSecret { .. } => "DeleteSecret",
        BotRpcRequest::ConnectorStatus { .. } => "ConnectorStatus",
        BotRpcRequest::ReloadConnectors { .. } => "ReloadConnectors",
        BotRpcRequest::ListAccessRequests { .. } => "ListAccessRequests",
        BotRpcRequest::DecideAccessRequest { .. } => "DecideAccessRequest",
        BotRpcRequest::StartGoogleOAuth { .. } => "StartGoogleOAuth",
        BotRpcRequest::TriggerSyncNow { .. } => "TriggerSyncNow",
        BotRpcRequest::ToolRelayStatus => "ToolRelayStatus",
        BotRpcRequest::ExportBotZip { .. } => "ExportBotZip",
        BotRpcRequest::ImportBotZip { .. } => "ImportBotZip",
        BotRpcRequest::ImportExternalBots { .. } => "ImportExternalBots",
        BotRpcRequest::CreateBotV2(_) => "CreateBotV2",
        BotRpcRequest::UpdateBotExtras(_) => "UpdateBotExtras",
        BotRpcRequest::ImportBotZipV2 { .. } => "ImportBotZipV2",
        BotRpcRequest::UploadBotAvatar { .. } => "UploadBotAvatar",
        BotRpcRequest::GetBotAvatar { .. } => "GetBotAvatar",
        BotRpcRequest::ListItemsPage { .. } => "ListItemsPage",
        BotRpcRequest::GetBotItem { .. } => "GetBotItem",
        BotRpcRequest::AnswerBotItem { .. } => "AnswerBotItem",
        BotRpcRequest::MarkBotItemsOpened { .. } => "MarkBotItemsOpened",
        BotRpcRequest::GetMemoryHistory { .. } => "GetMemoryHistory",
        BotRpcRequest::EditMemoryFact { .. } => "EditMemoryFact",
        BotRpcRequest::UndoMemoryChange { .. } => "UndoMemoryChange",
        BotRpcRequest::GetMemoryTidyStatus { .. } => "GetMemoryTidyStatus",
        BotRpcRequest::UndoMemoryTidy { .. } => "UndoMemoryTidy",
        BotRpcRequest::ListMemoryTopics { .. } => "ListMemoryTopics",
        BotRpcRequest::GetMemoryTopic { .. } => "GetMemoryTopic",
        BotRpcRequest::SetMemoryTopic { .. } => "SetMemoryTopic",
        BotRpcRequest::ListSuggestions { .. } => "ListSuggestions",
        BotRpcRequest::DismissSuggestion { .. } => "DismissSuggestion",
        BotRpcRequest::StartSuggestion { .. } => "StartSuggestion",
        BotRpcRequest::MarkUpNextSeen { .. } => "MarkUpNextSeen",
        BotRpcRequest::ListBotSessions { .. } => "ListBotSessions",
        BotRpcRequest::ResetBotChat { .. } => "ResetBotChat",
        BotRpcRequest::StopBotSession { .. } => "StopBotSession",
        BotRpcRequest::RetryBotKickoff { .. } => "RetryBotKickoff",
        BotRpcRequest::TakeOverWorkspace { .. } => "TakeOverWorkspace",
        BotRpcRequest::SendBotRunAgain { .. } => "SendBotRunAgain",
        BotRpcRequest::UpdateGroup { .. } => "UpdateGroup",
        BotRpcRequest::DeleteGroup { .. } => "DeleteGroup",
        BotRpcRequest::ReorderGroups { .. } => "ReorderGroups",
        BotRpcRequest::NewGroupThread { .. } => "NewGroupThread",
        BotRpcRequest::ReadGroup { .. } => "ReadGroup",
        BotRpcRequest::SendGroupMessage { .. } => "SendGroupMessage",
        BotRpcRequest::StopGroup { .. } => "StopGroup",
        BotRpcRequest::TestConnector { .. } => "TestConnector",
        BotRpcRequest::RedeemPairingCode { .. } => "RedeemPairingCode",
        BotRpcRequest::StartMcpOAuth { .. } => "StartMcpOAuth",
        BotRpcRequest::McpOAuthStatus { .. } => "McpOAuthStatus",
        BotRpcRequest::CancelMcpOAuth { .. } => "CancelMcpOAuth",
        BotRpcRequest::ListComposioConnections { .. } => "ListComposioConnections",
        BotRpcRequest::StartComposioConnect { .. } => "StartComposioConnect",
        BotRpcRequest::DisconnectComposioAccount { .. } => "DisconnectComposioAccount",
        BotRpcRequest::SetDefaultTrackerBot { .. } => "SetDefaultTrackerBot",
        BotRpcRequest::GetDefaultTrackerBots => "GetDefaultTrackerBots",
        BotRpcRequest::ListAgentModels { .. } => "ListAgentModels",
        BotRpcRequest::GetBotUpcoming { .. } => "GetBotUpcoming",
        BotRpcRequest::RunScheduleNow { .. } => "RunScheduleNow",
        BotRpcRequest::GetBotSettingsExtras { .. } => "GetBotSettingsExtras",
        BotRpcRequest::UpdateBotSettingsExtras { .. } => "UpdateBotSettingsExtras",
        BotRpcRequest::RemoveBotMember { .. } => "RemoveBotMember",
        BotRpcRequest::OfferBot { .. } => "OfferBot",
        BotRpcRequest::ListBotOffers { .. } => "ListBotOffers",
        BotRpcRequest::ResolveBotOffer { .. } => "ResolveBotOffer",
        BotRpcRequest::ListImportedSources => "ListImportedSources",
        BotRpcRequest::ImportExternalBotCopy { .. } => "ImportExternalBotCopy",
        BotRpcRequest::ListGroupSummaries => "ListGroupSummaries",
        BotRpcRequest::ReadGroupRoom { .. } => "ReadGroupRoom",
        BotRpcRequest::SetGroupReplyAudience { .. } => "SetGroupReplyAudience",
        BotRpcRequest::SendGroupMessageWithAudience { .. } => "SendGroupMessageWithAudience",
        BotRpcRequest::StopGroupMember { .. } => "StopGroupMember",
        BotRpcRequest::WithCapabilities { .. } => "WithCapabilities",
        BotRpcRequest::ClearGroupThread { .. } => "ClearGroupThread",
        BotRpcRequest::AnswerBotItemWithOptions { .. } => "AnswerBotItemWithOptions",
        BotRpcRequest::SendBotChatPrompt { .. } => "SendBotChatPrompt",
        BotRpcRequest::RenameBotChat { .. } => "RenameBotChat",
        BotRpcRequest::RegenerateBotChatTitle { .. } => "RegenerateBotChatTitle",
        BotRpcRequest::ListBotRecentChats { .. } => "ListBotRecentChats",
        BotRpcRequest::CreateSuggestion { .. } => "CreateSuggestion",
        BotRpcRequest::SendBotParallelTurn { .. } => "SendBotParallelTurn",
        BotRpcRequest::ListBotParallelTurns { .. } => "ListBotParallelTurns",
        BotRpcRequest::CancelBotParallelTurn { .. } => "CancelBotParallelTurn",
        BotRpcRequest::SendBotParallelTurnFollowUp { .. } => "SendBotParallelTurnFollowUp",
        BotRpcRequest::UpdateBotWorkerConfig { .. } => "UpdateBotWorkerConfig",
        BotRpcRequest::GetBotEvents { .. } => "GetBotEvents",
        BotRpcRequest::ListBotFolders => "ListBotFolders",
        BotRpcRequest::CreateBotFolder { .. } => "CreateBotFolder",
        BotRpcRequest::UpdateBotFolder { .. } => "UpdateBotFolder",
        BotRpcRequest::DeleteBotFolder { .. } => "DeleteBotFolder",
        BotRpcRequest::ReorderBotFolders { .. } => "ReorderBotFolders",
        BotRpcRequest::RestartBotSession { .. } => "RestartBotSession",
        BotRpcRequest::SwitchBotSessionAgent { .. } => "SwitchBotSessionAgent",
        BotRpcRequest::ClearBotChat { .. } => "ClearBotChat",
        BotRpcRequest::TakeoverBotTerminal { .. } => "TakeoverBotTerminal",
        BotRpcRequest::GetBotChatState { .. } => "GetBotChatState",
        BotRpcRequest::RespondBotStructuredPrompt { .. } => "RespondBotStructuredPrompt",
        BotRpcRequest::InterruptBotTurn { .. } => "InterruptBotTurn",
        BotRpcRequest::CancelQueuedBotPrompt { .. } => "CancelQueuedBotPrompt",
        BotRpcRequest::PromoteQueuedBotPrompt { .. } => "PromoteQueuedBotPrompt",
        BotRpcRequest::GetBotItemWorkroom { .. } => "GetBotItemWorkroom",
        BotRpcRequest::FollowUpBotItem { .. } => "FollowUpBotItem",
        BotRpcRequest::StopBotItemWorker { .. } => "StopBotItemWorker",
        BotRpcRequest::RerouteBotItem { .. } => "RerouteBotItem",
        BotRpcRequest::DelegateBotTask { .. } => "DelegateBotTask",
        BotRpcRequest::ListBotDelegations { .. } => "ListBotDelegations",
        BotRpcRequest::GetBotDelegation { .. } => "GetBotDelegation",
        BotRpcRequest::ReadBotChat { .. } => "ReadBotChat",
    }
}

fn caller_can_orchestrate_bots(store: &BotStore, caller_bot: &BotId) -> bool {
    store
        .get_bot(caller_bot)
        .ok()
        .flatten()
        .is_some_and(|b| b.can_orchestrate_bots)
}

/// Validates outbound reply attachment file paths before any connector touches disk,
/// returning canonicalized absolute file paths ready for connector delivery.
///
/// Relative paths are resolved against the bot's own home directory. Rejects empty paths,
/// symlinks, non-files, and paths outside the bot's allowed roots (the bot's own home
/// directory, its configured workspace, or `std::env::temp_dir()`). Any path inside
/// `<state_dir>` (`store.root().parent()`) is strictly restricted to this bot's own home
/// directory so daemon/store secrets, databases, account directories, and sibling bots can
/// never be exfiltrated even when `bot.workspace` is an ancestor of `<state_dir>` or
/// `<state_dir>` resides under `temp_dir()`.
pub(crate) fn validate_reply_files(
    store: &BotStore,
    bot_id: &BotId,
    files: &[String],
) -> Result<Vec<String>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let bot = match store.get_bot(bot_id) {
        Ok(Some(b)) => b,
        Ok(None) => return Err(format!("bot not found: {}", bot_id.as_str())),
        Err(err) => return Err(err.to_string()),
    };

    let canon_store_root = krill_proto::os::canonicalize(store.root())
        .map_err(|err| format!("bot store root cannot be resolved: {err}"))?;
    let canon_state_root = canon_store_root.parent().unwrap_or(&canon_store_root);
    let bot_home = store.bot_home(&bot);
    let canon_bot_home = krill_proto::os::canonicalize(&bot_home).ok();
    let canon_workspace = bot
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|ws| krill_proto::os::canonicalize(Path::new(ws)).ok());
    let canon_temp_dir = krill_proto::os::canonicalize(&std::env::temp_dir()).ok();

    let mut resolved = Vec::with_capacity(files.len());
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("attachment file path cannot be empty".to_owned());
        }
        let candidate = Path::new(trimmed);
        let joined_home;
        let path = if candidate.is_relative() {
            joined_home = bot_home.join(candidate);
            joined_home.as_path()
        } else {
            candidate
        };
        let sym_meta = std::fs::symlink_metadata(path)
            .map_err(|err| format!("attachment file '{trimmed}' is not accessible: {err}"))?;
        if sym_meta.file_type().is_symlink() {
            return Err(format!("attachment file '{trimmed}' must not be a symlink"));
        }
        if !sym_meta.file_type().is_file() {
            return Err(format!(
                "attachment file '{trimmed}' must be a regular file"
            ));
        }
        let canon_path = krill_proto::os::canonicalize(path)
            .map_err(|err| format!("attachment file '{trimmed}' cannot be resolved: {err}"))?;

        let in_own_home = canon_bot_home
            .as_ref()
            .is_some_and(|home| canon_path.starts_with(home));
        if canon_path.starts_with(canon_state_root) {
            if !in_own_home {
                return Err(format!(
                    "attachment file '{trimmed}' is outside allowed bot directories"
                ));
            }
            resolved.push(canon_path.to_string_lossy().into_owned());
            continue;
        }

        let in_workspace = canon_workspace
            .as_ref()
            .is_some_and(|ws| canon_path.starts_with(ws));
        let in_temp = canon_temp_dir
            .as_ref()
            .is_some_and(|tmp| canon_path.starts_with(tmp));

        if !(in_own_home || in_workspace || in_temp) {
            return Err(format!(
                "attachment file '{trimmed}' is outside allowed bot directories"
            ));
        }
        resolved.push(canon_path.to_string_lossy().into_owned());
    }
    Ok(resolved)
}

fn validate_reply_target(
    store: &BotStore,
    runtime: &BotRuntime,
    caller_session: Option<SessionId>,
    bot_id: &BotId,
    explicit_link_id: Option<&str>,
    files: &[String],
) -> Result<Vec<String>, String> {
    match store.get_bot(bot_id) {
        Ok(Some(_)) => {}
        Ok(None) => return Err(format!("bot not found: {}", bot_id.as_str())),
        Err(err) => return Err(err.to_string()),
    }
    let session_link_id = if explicit_link_id.is_none() {
        caller_session.and_then(|sid| runtime.session_link_for_bot(sid, bot_id))
    } else {
        None
    };
    let resolved_link_id = explicit_link_id.or(session_link_id.as_deref());
    if let Some(lid) = resolved_link_id {
        match store.get_link(lid) {
            Ok(Some(l)) if l.bot_id == *bot_id => {}
            Ok(Some(_)) => {
                return Err(format!(
                    "link '{lid}' does not belong to bot {}",
                    bot_id.as_str()
                ));
            }
            Ok(None) => return Err(format!("link not found: {lid}")),
            Err(err) => return Err(err.to_string()),
        }
    } else {
        match store.latest_link_for_bot(bot_id) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(format!(
                    "no external conversation link found for bot {}",
                    bot_id.as_str()
                ));
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    validate_reply_files(store, bot_id, files)
}

/// Concrete [`ConnectorBridge`] implementation wiring channel workers into `BotsManager` + `Registry`.
struct DaemonConnectorBridge {
    registry: Weak<Registry>,
    manager: Weak<BotsManager>,
}

impl ConnectorBridge for DaemonConnectorBridge {
    fn dispatch_external_message(
        &self,
        msg: InboundExternalMessage,
    ) -> io::Result<DispatchOutcome> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        let reg = self
            .registry
            .upgrade()
            .ok_or_else(|| io::Error::other("daemon registry unavailable"))?;
        mgr.dispatch_external_message_in(&reg, &msg, now_ms(), None, None)
    }

    fn dispatch_external_message_with_hooks(
        &self,
        mut msg: InboundExternalMessage,
        on_bound: &mut dyn FnMut(SessionId, Option<u64>),
        on_rollback: &mut dyn FnMut(SessionId, Option<u64>),
    ) -> io::Result<DispatchOutcome> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        let reg = self
            .registry
            .upgrade()
            .ok_or_else(|| io::Error::other("daemon registry unavailable"))?;
        // Fold matching messaging-connector event rules into this message after access allowed
        // instead of double-waking the bot's Home session.
        if let Ok(rules) = mgr.store.get_events(&msg.bot_id)
            && let Some(rule_block) =
                events::build_external_message_rules_block(&rules, msg.source, "message")
        {
            msg.text = format!("{rule_block}\n\n{}", msg.text);
        }
        mgr.dispatch_external_message_in(&reg, &msg, now_ms(), Some(on_bound), Some(on_rollback))
    }

    fn check_or_request_access(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        sender_id: &str,
        sender_name: &str,
        channel_id: &str,
    ) -> io::Result<AccessDecision> {
        self.check_or_request_access_with_workspace(
            bot_id,
            source,
            None,
            sender_id,
            sender_name,
            channel_id,
        )
    }

    fn check_or_request_access_with_workspace(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        workspace_id: Option<&str>,
        sender_id: &str,
        sender_name: &str,
        channel_id: &str,
    ) -> io::Result<AccessDecision> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        let ts = now_ms();
        let decision = mgr.store.check_or_request_access_with_workspace(
            bot_id,
            source,
            workspace_id,
            sender_id,
            sender_name,
            channel_id,
            ts,
        )?;
        if let AccessDecision::Pending(ref req) = decision
            && req.created_at == ts
            && let Some(reg) = mgr.registry_weak().upgrade()
        {
            mgr.notify_bot_access_request_push(&reg, req, ts);
        }
        Ok(decision)
    }

    fn bot_home_dir(&self, bot_id: &BotId) -> Option<PathBuf> {
        self.manager.upgrade().and_then(|mgr| {
            mgr.store
                .get_bot(bot_id)
                .ok()
                .flatten()
                .map(|b| mgr.store.bot_home(&b))
        })
    }

    fn connector_state_root(&self) -> Option<PathBuf> {
        self.manager
            .upgrade()
            .map(|mgr| mgr.store.root().to_path_buf())
    }

    fn resolve_secret(
        &self,
        bot_id: &BotId,
        explicit_ref: Option<&str>,
        fallback_key: &str,
    ) -> io::Result<Option<Zeroizing<String>>> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        mgr.secrets
            .resolve_secret(bot_id, explicit_ref, fallback_key)
    }

    fn lookup_or_create_link(
        &self,
        bot_id: &BotId,
        source: ExternalSource,
        workspace_id: Option<&str>,
        channel_id: &str,
        thread_id: Option<&str>,
        acts_for: ActsFor,
    ) -> io::Result<ExternalConversationLink> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        mgr.store.lookup_or_create_link(
            bot_id,
            source,
            workspace_id,
            channel_id,
            thread_id,
            acts_for,
            now_ms(),
        )
    }

    fn reply_orchestration_gate(
        &self,
        gate_id: &str,
        decision: &str,
        rationale: Option<String>,
        resolved_by: &str,
    ) -> io::Result<()> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        OrchestrationStore::mutate(&mgr.state_dir, |s| {
            s.resolve_gate(gate_id, decision, rationale, resolved_by)?;
            Ok(())
        })?;
        if let Some(reg) = self.registry.upgrade() {
            reg.notify_orch();
        }
        Ok(())
    }

    fn update_connector_status(&self, status: BotConnectorStatus) {
        if let Some(mgr) = self.manager.upgrade()
            && let Some(cm) = mgr.connectors.get()
        {
            cm.update_status(status);
        }
    }

    fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
        self.manager
            .upgrade()
            .and_then(|mgr| mgr.store.get_bot(bot_id).ok().flatten())
    }

    fn list_bots(&self) -> Vec<BotConfig> {
        self.manager
            .upgrade()
            .and_then(|mgr| mgr.store.list_bots().ok())
            .unwrap_or_default()
    }

    fn get_link(&self, link_id: &str) -> io::Result<Option<ExternalConversationLink>> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        mgr.store.get_link(link_id)
    }

    fn get_item_origin_link(&self, item_uid: &str) -> io::Result<Option<String>> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        mgr.items
            .get_origin_link_and_card(item_uid)
            .map(|(lid, _)| lid)
    }

    fn answer_bot_item(
        &self,
        item_id: &str,
        option_index: u32,
        decision_id: Option<&str>,
        request_id: &str,
    ) -> io::Result<krill_proto::bots::BotItem> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        let reg = self
            .registry
            .upgrade()
            .ok_or_else(|| io::Error::other("daemon registry unavailable"))?;
        let ts = now_ms();
        let actor = krill_proto::bots::BotItemActor::Owner {
            device: Some("slack".to_owned()),
        };
        let outcome = mgr.items.answer_item_with_options(
            item_id,
            None,
            Some(option_index),
            decision_id,
            Some(request_id),
            &actor,
            ts,
            false,
        )?;
        let item_copy = outcome.item.clone();
        let _ = mgr.finish_owner_reply_on_item(&reg, outcome, ts);
        Ok(item_copy)
    }

    fn list_links(&self, bot_id: Option<&BotId>) -> io::Result<Vec<ExternalConversationLink>> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        mgr.store.list_links(bot_id)
    }

    fn resume_failed_external_turn(
        &self,
        bot_id: &BotId,
        link_id: &str,
        turn_seq: u64,
        _sender_id: &str,
        _sender_name: &str,
    ) -> io::Result<ExternalResumeResult> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        let reg = self
            .registry
            .upgrade()
            .ok_or_else(|| io::Error::other("daemon registry unavailable"))?;
        mgr.runtime.resume_failed_external_turn(
            &reg,
            &mgr.store,
            &mgr.secrets,
            &mgr.tool_relay,
            &mgr.composio_base_url,
            bot_id,
            link_id,
            turn_seq,
        )
    }

    fn resume_failed_external_turn_with_hooks(
        &self,
        bot_id: &BotId,
        link_id: &str,
        turn_seq: u64,
        _sender_id: &str,
        _sender_name: &str,
        on_bound: &mut dyn FnMut(SessionId, Option<u64>),
        on_rollback: &mut dyn FnMut(SessionId, Option<u64>),
    ) -> io::Result<ExternalResumeResult> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| io::Error::other("bots manager shut down"))?;
        let reg = self
            .registry
            .upgrade()
            .ok_or_else(|| io::Error::other("daemon registry unavailable"))?;
        let mut bound = |sid: SessionId, seq: u64| {
            on_bound(sid, (seq > 0).then_some(seq));
        };
        let mut rollback = |sid: SessionId, seq: u64| {
            on_rollback(sid, (seq > 0).then_some(seq));
        };
        mgr.runtime.resume_failed_external_turn_with_hooks(
            &reg,
            &mgr.store,
            &mgr.secrets,
            &mgr.tool_relay,
            &mgr.composio_base_url,
            bot_id,
            link_id,
            turn_seq,
            Some(&mut bound),
            Some(&mut rollback),
        )
    }
}

struct DaemonBuiltinMcpHandler {
    registry: Weak<Registry>,
    manager: Weak<BotsManager>,
}

impl BuiltinMcpHandler for DaemonBuiltinMcpHandler {
    fn call_tool(
        &self,
        ctx: &BuiltinMcpCallContext,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<String, String> {
        let mgr = self
            .manager
            .upgrade()
            .ok_or_else(|| "bots manager shut down".to_owned())?;
        let reg = self
            .registry
            .upgrade()
            .ok_or_else(|| "daemon registry unavailable".to_owned())?;
        let ts = now_ms();
        let actor = BotItemActor::Bot {
            bot_id: ctx.bot_id.clone(),
            session_id: ctx.session_id,
        };
        let memory_actor = format!("bot:{}", ctx.bot_id.as_str());

        match tool_name {
            "items_list" => {
                let include_closed = arguments
                    .get("include_closed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let include_snoozed = arguments
                    .get("include_snoozed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(50);
                let cursor = arguments.get("cursor").and_then(Value::as_str);
                let page = mgr
                    .items
                    .list_items_page(
                        Some(&ctx.bot_id),
                        include_closed,
                        include_snoozed,
                        Some(limit),
                        cursor,
                        ts,
                    )
                    .map_err(|e| e.to_string())?;
                serde_json::to_string(&page).map_err(|e| e.to_string())
            }
            "items_create" => {
                let title = arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'title'".to_owned())?
                    .to_owned();
                let ask_decision = parse_optional_mcp_decision(arguments);
                let mut status = parse_optional_mcp_status(arguments)?;
                if status.is_none() && ask_decision.is_some() {
                    status = Some(BotItemStatus::NeedsYou);
                }
                let waiting_reason = arguments
                    .get("waiting_reason")
                    .or_else(|| arguments.get("note"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                // FLOW-18: item + optional ask land in one transaction (no orphan `NeedsYou`).
                let ask_comment = ask_decision.as_ref().map(|decision| {
                    arguments
                        .get("comment")
                        .or_else(|| arguments.get("context"))
                        .and_then(Value::as_str)
                        .map_or_else(|| decision.question.clone(), ToOwned::to_owned)
                });
                // D-22: Attach `group:{gid}:{tid}` link and record `items.chat_id` provenance
                // matching RPC `CreateItem` so Group Items panels & resumed-session wakes work.
                let group_link = ctx.session_id.and_then(|sid| {
                    mgr.runtime.group_key_for_session(sid).map(|(gid, tid)| {
                        krill_proto::bots::BotItemLink::Dispatch(format!("group:{gid}:{tid}"))
                    })
                });
                let links = group_link.iter().cloned().collect();
                let item = mgr
                    .items
                    .create_item_with_ask(
                        &CreateBotItemParams {
                            bot_id: ctx.bot_id.clone(),
                            title,
                            description: arguments
                                .get("description")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            done_means: arguments
                                .get("done_means")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            status,
                            links,
                            waiting_reason,
                        },
                        ask_comment.as_deref(),
                        ask_decision.as_slice(),
                        &actor,
                        ts,
                    )
                    .map_err(|e| e.to_string())?;
                let item = if let Some(sid) = ctx.session_id {
                    if let Some(lid) = mgr.runtime.session_link_for_bot(sid, &ctx.bot_id) {
                        mgr.items.set_origin_link(&item.uid, &lid).ok();
                    }
                    mgr.items
                        .record_session_and_group_provenance(&item.uid, sid, group_link.as_ref())
                        .ok()
                        .flatten()
                        .unwrap_or(item)
                } else {
                    item
                };
                mgr.maybe_post_slack_question_card(&item);
                if item.status == krill_proto::bots::BotItemStatus::NeedsYou {
                    mgr.notify_bot_item_needs_you_push(&reg, &item, ts);
                }
                reg.notify_orch();
                let raw = serde_json::to_string(&item).map_err(|e| e.to_string())?;
                Ok(tool_relay::attach_ask_advice_to_mcp_result(
                    "items_create",
                    arguments,
                    raw,
                ))
            }
            "items_update" => {
                let raw_item_id = arguments
                    .get("item_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'item_id'".to_owned())?;
                let item_id = qualify_bot_item_id(&ctx.bot_id, raw_item_id);
                ensure_bot_owns_item(&mgr.items, &ctx.bot_id, &item_id)?;
                let ask_decision = parse_optional_mcp_decision(arguments);
                let mut status = parse_optional_mcp_status(arguments)?;
                if status.is_none() && ask_decision.is_some() {
                    status = Some(BotItemStatus::NeedsYou);
                }
                let waiting_reason = arguments
                    .get("waiting_reason")
                    .or_else(|| arguments.get("note"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let had_decision = ask_decision.is_some();
                let ask_question_text = ask_decision.as_ref().map(|d| d.question.clone());
                let was_needs_you = reg.has_web_push_subscriptions()
                    && mgr
                        .items
                        .get_item(&item_id)
                        .ok()
                        .flatten()
                        .is_some_and(|i| i.status == krill_proto::bots::BotItemStatus::NeedsYou);
                let decisions = ask_decision.into_iter().collect();
                let item = mgr
                    .items
                    .update_item(
                        &UpdateBotItemParams {
                            item_id,
                            title: arguments
                                .get("title")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            description: arguments
                                .get("description")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            done_means: arguments
                                .get("done_means")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            status,
                            comment: arguments
                                .get("comment")
                                .or_else(|| arguments.get("context"))
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            decisions,
                            close_note: arguments
                                .get("close_note")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            snoozed_until_ms: FieldPatch::Unchanged,
                            waiting_reason,
                        },
                        &actor,
                        ts,
                    )
                    .map_err(|e| e.to_string())?;
                // D-22: Record `chat_id` + `group:{gid}:{tid}` provenance on MCP `items_update`.
                let item = if let Some(sid) = ctx.session_id {
                    if let Some(lid) = mgr.runtime.session_link_for_bot(sid, &ctx.bot_id) {
                        mgr.items.set_origin_link(&item.uid, &lid).ok();
                    }
                    let group_link = mgr.runtime.group_key_for_session(sid).map(|(gid, tid)| {
                        krill_proto::bots::BotItemLink::Dispatch(format!("group:{gid}:{tid}"))
                    });
                    mgr.items
                        .record_session_and_group_provenance(&item.uid, sid, group_link.as_ref())
                        .ok()
                        .flatten()
                        .unwrap_or(item)
                } else {
                    item
                };
                if item.status == krill_proto::bots::BotItemStatus::NeedsYou {
                    mgr.maybe_post_slack_question_card(&item);
                    if !was_needs_you || had_decision {
                        mgr.notify_bot_item_needs_you_push(&reg, &item, ts);
                        mgr.on_delegation_item_needs_you(&reg, &item, ask_question_text.as_deref());
                    }
                } else if item.status == krill_proto::bots::BotItemStatus::Done {
                    mgr.on_delegation_item_completed(&reg, &item, item.close_note.as_deref());
                } else if item.status == krill_proto::bots::BotItemStatus::Canceled {
                    mgr.on_delegation_item_canceled(&reg, &item, item.close_note.as_deref());
                }
                reg.notify_orch();
                let raw = serde_json::to_string(&item).map_err(|e| e.to_string())?;
                Ok(tool_relay::attach_ask_advice_to_mcp_result(
                    "items_update",
                    arguments,
                    raw,
                ))
            }
            "memory_get" => {
                let content = mgr
                    .store
                    .get_memory(&ctx.bot_id)
                    .map_err(|e| e.to_string())?;
                serde_json::to_string(&json!({ "content": content })).map_err(|e| e.to_string())
            }
            "memory_update" => {
                let content = arguments
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required 'content'".to_owned())?;
                if arguments
                    .get("allow_deletions")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    return Err(
                        "permission denied for bot session: bots cannot bypass MemoryGuard allow_deletions"
                            .to_owned(),
                    );
                }
                let before = mgr.store.get_memory(&ctx.bot_id).unwrap_or_default();
                let (effective_content, blocked_readds) =
                    mgr.store
                        .filter_readd_guarded(&ctx.bot_id, &before, content, None, ts);
                mgr.store
                    .apply_memory_with_history(
                        &ctx.bot_id,
                        &effective_content,
                        false,
                        &memory_actor,
                        "mcp_update",
                        ts,
                    )
                    .map_err(|e| match e {
                        MemoryUpdateError::DeletionBlocked(v) => {
                            format!("MemoryDeletionViolation: {}", v.deleted_facts.join("; "))
                        }
                        MemoryUpdateError::Io(io_e) => io_e.to_string(),
                    })?;
                if !blocked_readds.is_empty() {
                    mgr.store.record_readd_guard_entry(
                        &ctx.bot_id,
                        &before,
                        &effective_content,
                        ts,
                    );
                    tracing::info!(
                        bot_id = %ctx.bot_id,
                        blocked = blocked_readds.len(),
                        "blocked re-addition of recently removed MEMORY.md facts via MCP memory_update"
                    );
                }
                mgr.runtime
                    .refresh_memory_snapshot(&ctx.bot_id, &effective_content);
                Ok(json!({ "ok": true, "blocked_readds": blocked_readds.len() }).to_string())
            }
            "memory_forget" => {
                let fact = arguments
                    .get("fact")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required 'fact'".to_owned())?;
                let memory_actor = format!("bot:{}", ctx.bot_id.as_str());
                let (content, removed_count) = mgr
                    .store
                    .forget_memory_fact(&ctx.bot_id, fact, &memory_actor)
                    .map_err(|e| e.to_string())?;
                mgr.runtime.refresh_memory_snapshot(&ctx.bot_id, &content);
                Ok(json!({ "removed_count": removed_count, "content": content }).to_string())
            }
            "memory_history" => {
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let entries = mgr
                    .store
                    .get_memory_history(&ctx.bot_id, limit)
                    .map_err(|e| e.to_string())?;
                serde_json::to_string(&entries).map_err(|e| e.to_string())
            }
            "mail_send" => {
                let to_raw = arguments
                    .get("to_bot")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                    .ok_or_else(|| "missing or invalid required 'to_bot'".to_owned())?;
                let subject = arguments
                    .get("subject")
                    .and_then(Value::as_str)
                    .unwrap_or("Bot mail");
                let body = arguments.get("body").and_then(Value::as_str).unwrap_or("");
                let thread_id = arguments.get("thread_id").and_then(Value::as_str);
                let msg_id = mgr.send_bot_mail_from_session(
                    &reg,
                    ctx.session_id,
                    ctx.bot_id.as_str(),
                    to_raw,
                    subject,
                    body,
                    thread_id,
                )?;
                Ok(json!({ "message_id": msg_id }).to_string())
            }
            "group_list" => {
                let groups = mgr.store.list_groups().map_err(|e| e.to_string())?;
                serde_json::to_string(&groups).map_err(|e| e.to_string())
            }
            "group_send" => {
                let group_id = arguments
                    .get("group_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required 'group_id'".to_owned())?;
                let group = mgr
                    .store
                    .get_group(group_id)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("group not found: {group_id}"))?;
                if !group.bot_ids.contains(&ctx.bot_id) {
                    return Err("permission denied: bot is not a member of target group".to_owned());
                }
                let text = arguments
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required 'text'".to_owned())?;
                let thread_id = arguments.get("thread_id").and_then(Value::as_str);
                let reply_mode = match arguments.get("reply_mode").and_then(Value::as_str) {
                    Some("all") => krill_proto::bots::BotGroupReplyMode::All,
                    Some("selected") => krill_proto::bots::BotGroupReplyMode::Selected,
                    _ => krill_proto::bots::BotGroupReplyMode::Mentions,
                };
                let plan = mgr
                    .groups
                    .prepare_message_dispatch(
                        &mgr.store,
                        group_id,
                        thread_id,
                        ctx.bot_id.as_str(),
                        text,
                        Some(reply_mode),
                        ts,
                    )
                    .map_err(|e| e.to_string())?;
                let mut dispatched = Vec::new();
                let mut failed = Vec::new();
                for target in &plan.target_bots {
                    let registered = std::cell::Cell::new(None::<(SessionId, u64)>);
                    let mut on_bound = |sid: SessionId, turn_seq: u64| {
                        if registered.get().is_some() {
                            return;
                        }
                        mgr.groups
                            .record_turn_started_seq(
                                &plan.group.id,
                                &plan.thread.thread_id,
                                target,
                                sid,
                                Some(turn_seq),
                                ts,
                            )
                            .ok();
                        registered.set(Some((sid, turn_seq)));
                    };
                    let mut on_rollback = |sid: SessionId, turn_seq: u64| {
                        if registered.get() == Some((sid, turn_seq)) {
                            registered.set(None);
                            mgr.groups
                                .on_bot_turn_finished_seq(&target.id, sid, Some(turn_seq), "", ts)
                                .ok();
                        }
                    };
                    match mgr.deliver_group_turn_in(
                        &reg,
                        &target.id,
                        &plan.group.id,
                        &plan.thread.thread_id,
                        &plan.prompt_for_bot,
                        ts,
                        Some(&mut on_bound),
                        Some(&mut on_rollback),
                    ) {
                        Ok((sid, turn_seq, _)) => {
                            if registered.get().is_none() {
                                on_bound(sid, turn_seq);
                            }
                            dispatched.push(target.id.clone());
                        }
                        Err(err) => {
                            if let Some((sid, turn_seq)) = registered.get() {
                                on_rollback(sid, turn_seq);
                            }
                            mgr.groups
                                .record_dispatch_failure(
                                    &plan.group.id,
                                    &plan.thread.thread_id,
                                    target,
                                    &err,
                                    ts,
                                )
                                .ok();
                            failed.push(json!({
                                "bot_id": target.id.as_str(),
                                "error": err,
                            }));
                        }
                    }
                }
                let mut resp = json!({
                    "message": plan.posted_message,
                    "dispatched_bots": dispatched,
                    "failed_bots": failed,
                });
                if plan.hop_limit_reached
                    && let Some(obj) = resp.as_object_mut()
                {
                    obj.insert("hop_limit_reached".to_owned(), json!(true));
                    obj.insert(
                        "note".to_owned(),
                        json!(format!(
                            "Bot-to-bot mention hop limit ({}) reached for this thread; message was posted without dispatching further bot turns until the owner replies.",
                            groups::MAX_BOT_TO_BOT_HOPS
                        )),
                    );
                }
                serde_json::to_string(&resp).map_err(|e| e.to_string())
            }
            "access_list" => {
                let reqs = mgr
                    .store
                    .list_access_requests(Some(&ctx.bot_id))
                    .map_err(|e| e.to_string())?;
                let redacted = store::redact_access_requests_for_observer(reqs);
                serde_json::to_string(&redacted).map_err(|e| e.to_string())
            }
            "ask_owner" => {
                let question = arguments
                    .get("question")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'question'".to_owned())?
                    .to_owned();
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
                    question: question.clone(),
                    options,
                    recommended,
                    multi,
                };
                let existing_id = arguments
                    .get("item_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let ask_comment = arguments
                    .get("comment")
                    .or_else(|| arguments.get("context"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or(question.clone());
                // FLOW-18 / D-22: one write per call + record `chat_id` and `group:{gid}:{tid}`.
                let group_link = ctx.session_id.and_then(|sid| {
                    mgr.runtime.group_key_for_session(sid).map(|(gid, tid)| {
                        krill_proto::bots::BotItemLink::Dispatch(format!("group:{gid}:{tid}"))
                    })
                });
                let asked = if let Some(raw_eid) = existing_id {
                    let eid = qualify_bot_item_id(&ctx.bot_id, raw_eid);
                    ensure_bot_owns_item(&mgr.items, &ctx.bot_id, &eid)?;
                    mgr.items
                        .update_item(
                            &UpdateBotItemParams {
                                item_id: eid,
                                title: None,
                                description: None,
                                done_means: None,
                                status: None,
                                comment: Some(ask_comment),
                                decisions: vec![decision],
                                close_note: None,
                                snoozed_until_ms: FieldPatch::Unchanged,
                                waiting_reason: None,
                            },
                            &actor,
                            ts,
                        )
                        .map_err(|e| e.to_string())?
                } else {
                    let title = arguments
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map_or_else(
                            || {
                                let clamped = items::clamp_utf8_bytes_and_chars(
                                    &question,
                                    120,
                                    krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES,
                                );
                                if clamped.is_empty() {
                                    "Question".to_owned()
                                } else {
                                    clamped
                                }
                            },
                            items::clamp_item_title,
                        );
                    mgr.items
                        .create_item_with_ask(
                            &CreateBotItemParams {
                                bot_id: ctx.bot_id.clone(),
                                title,
                                description: None,
                                done_means: arguments
                                    .get("done_means")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned),
                                status: Some(BotItemStatus::NeedsYou),
                                links: group_link.iter().cloned().collect(),
                                waiting_reason: None,
                            },
                            Some(&ask_comment),
                            &[decision],
                            &actor,
                            ts,
                        )
                        .map_err(|e| e.to_string())?
                };
                let asked = if let Some(sid) = ctx.session_id {
                    if let Some(lid) = mgr.runtime.session_link_for_bot(sid, &ctx.bot_id) {
                        mgr.items.set_origin_link(&asked.uid, &lid).ok();
                    }
                    mgr.items
                        .record_session_and_group_provenance(&asked.uid, sid, group_link.as_ref())
                        .ok()
                        .flatten()
                        .unwrap_or(asked)
                } else {
                    asked
                };
                mgr.maybe_post_slack_question_card(&asked);
                if asked.status == krill_proto::bots::BotItemStatus::NeedsYou {
                    mgr.notify_bot_item_needs_you_push(&reg, &asked, ts);
                }
                reg.notify_orch();
                let raw = serde_json::to_string(&asked).map_err(|e| e.to_string())?;
                Ok(tool_relay::attach_ask_advice_to_mcp_result(
                    "ask_owner",
                    arguments,
                    raw,
                ))
            }
            "reply" => {
                let text = arguments
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let files: Vec<String> = arguments
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let reaction = arguments
                    .get("reaction")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let link_id = arguments
                    .get("link_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| ctx.link.clone());
                // Validate bot, link ownership, and attachment paths BEFORE initializing lazy ConnectorManager (MB-05).
                let canon_files = validate_reply_target(
                    &mgr.store,
                    &mgr.runtime,
                    ctx.session_id,
                    &ctx.bot_id,
                    link_id.as_deref(),
                    &files,
                )?;
                let ext_ref = mgr.runtime.post_bot_reply_for_session(
                    &mgr.store,
                    mgr.connector_manager(),
                    ctx.session_id,
                    &OutboundBotReply {
                        bot_id: ctx.bot_id.clone(),
                        link_id,
                        text,
                        files: canon_files,
                        reaction,
                    },
                )?;
                Ok(json!({ "external_ref": ext_ref }).to_string())
            }
            "bot_delegate" => {
                let caller_is_owner_private = ctx
                    .session_id
                    .is_some_and(|sid| mgr.runtime.is_owner_private_session(&ctx.bot_id, sid));
                if !caller_is_owner_private {
                    return Err(
                        "permission denied: only owner-private bot sessions can delegate tasks"
                            .to_owned(),
                    );
                }
                if !caller_can_orchestrate_bots(&mgr.store, &ctx.bot_id) {
                    return Err(
                        "permission denied: bot does not have can_orchestrate_bots permission"
                            .to_owned(),
                    );
                }
                let to_bot = arguments
                    .get("to_bot")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'to_bot'".to_owned())?;
                let prompt = arguments
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'prompt'".to_owned())?;
                let title = arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let delegation = mgr.delegate_bot_task(
                    &reg,
                    Some(&ctx.bot_id),
                    ctx.session_id,
                    to_bot,
                    title,
                    prompt,
                )?;
                serde_json::to_string(&delegation).map_err(|e| e.to_string())
            }
            "bot_delegations_list" => {
                let caller_is_owner_private = ctx
                    .session_id
                    .is_some_and(|sid| mgr.runtime.is_owner_private_session(&ctx.bot_id, sid));
                if !caller_is_owner_private {
                    return Err(
                        "permission denied: only owner-private bot sessions can view delegations"
                            .to_owned(),
                    );
                }
                if !caller_can_orchestrate_bots(&mgr.store, &ctx.bot_id) {
                    return Err(
                        "permission denied: bot does not have can_orchestrate_bots permission"
                            .to_owned(),
                    );
                }
                if let Some(id) = arguments
                    .get("delegation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let d = mgr
                        .delegations
                        .get(id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("delegation not found: {id}"))?;
                    return serde_json::to_string(&d).map_err(|e| e.to_string());
                }
                let active_only = arguments
                    .get("active_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let list = mgr
                    .delegations
                    .list(None, active_only, limit)
                    .map_err(|e| e.to_string())?;
                serde_json::to_string(&list).map_err(|e| e.to_string())
            }
            "bot_chat_read" => {
                let caller_is_owner_private = ctx
                    .session_id
                    .is_some_and(|sid| mgr.runtime.is_owner_private_session(&ctx.bot_id, sid));
                if !caller_is_owner_private {
                    return Err(
                        "permission denied: only owner-private bot sessions can read chat transcripts"
                            .to_owned(),
                    );
                }
                if !caller_can_orchestrate_bots(&mgr.store, &ctx.bot_id) {
                    return Err(
                        "permission denied: bot does not have can_orchestrate_bots permission"
                            .to_owned(),
                    );
                }
                let bot_query = arguments
                    .get("bot")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'bot'".to_owned())?;
                let target_bot = mgr
                    .store
                    .resolve_bot(bot_query)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("bot not found: {bot_query}"))?;
                let session_id = arguments
                    .get("session_id")
                    .and_then(Value::as_u64)
                    .map(SessionId);
                let limit = arguments
                    .get("limit")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let transcript = mgr.read_bot_chat(&reg, &target_bot.id, session_id, limit)?;
                let mut payload = serde_json::to_value(&transcript).map_err(|e| e.to_string())?;
                if session_id.is_none()
                    && let Some(obj) = payload.as_object_mut()
                {
                    let recent = mgr.runtime.list_recent_chats(
                        &mgr.store,
                        &reg,
                        &target_bot.id,
                        Some(transcript.session_id),
                        ts,
                    );
                    obj.insert(
                        "recent_chats".to_owned(),
                        serde_json::to_value(recent).unwrap_or(Value::Null),
                    );
                }
                serde_json::to_string(&payload).map_err(|e| e.to_string())
            }
            other => Err(format!("unknown built-in tool: {other}")),
        }
    }

    fn can_orchestrate_bots(&self, bot_id: &BotId, session_id: Option<SessionId>) -> bool {
        self.manager.upgrade().is_some_and(|mgr| {
            let is_private =
                session_id.is_some_and(|sid| mgr.runtime.is_owner_private_session(bot_id, sid));
            is_private && caller_can_orchestrate_bots(&mgr.store, bot_id)
        })
    }
}

fn validate_agent_profile(registry: &Registry, raw_agent_id: &str) -> Result<(), String> {
    let trimmed = raw_agent_id.trim();
    if trimmed.is_empty() {
        return Err("agent_id cannot be empty".to_owned());
    }
    let agents = registry
        .agent_control()
        .agents()
        .map_err(|err| err.to_string())?;
    if agents.resolve(trimmed).is_some() {
        Ok(())
    } else {
        Err(format!("unknown agent profile: {trimmed}"))
    }
}

fn validate_bot_launch_overrides(
    registry: &Registry,
    raw_agent_id: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<(), String> {
    let overrides = krill_proto::agent::LaunchOverrides {
        model: model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        effort: effort
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
    };
    if overrides.is_empty() {
        return Ok(());
    }
    let trimmed = raw_agent_id.trim();
    let effective_id = if trimmed.is_empty() {
        "claude"
    } else {
        trimmed
    };
    let agents = registry
        .agent_control()
        .agents()
        .map_err(|err| err.to_string())?;
    let Some((_, profile)) = agents.resolve(effective_id) else {
        return Err(format!("unknown agent profile: {effective_id}"));
    };
    krill_proto::agent::validate_launch_overrides(
        krill_proto::agent::canonical_id(effective_id),
        profile,
        &overrides,
    )
    .map(|_| ())
}

fn classify_turn_error_refusal(
    agent_id: &str,
    err_text: &str,
) -> Option<krill_proto::bots::BotSessionRefusal> {
    let lower = err_text.to_ascii_lowercase();
    if lower.contains("quota")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("resource_exhausted")
        || lower.contains("resource exhausted")
        || lower.contains("usage limit")
        || lower.contains("too many requests")
        || lower.contains("429")
    {
        return Some(krill_proto::bots::BotSessionRefusal::quota_exceeded(
            agent_id,
            err_text.to_owned(),
        ));
    }
    if lower.contains("unauthorized")
        || lower.contains("sign in")
        || lower.contains("signed out")
        || lower.contains("not logged in")
        || lower.contains("authentication")
        || lower.contains("401")
    {
        return Some(krill_proto::bots::BotSessionRefusal::auth_required(
            agent_id,
        ));
    }
    None
}

fn parse_item_status(raw: &str) -> Option<BotItemStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "planned" => Some(BotItemStatus::Planned),
        "working" => Some(BotItemStatus::Working),
        "waiting" => Some(BotItemStatus::Waiting),
        "needs_you" | "needs-you" => Some(BotItemStatus::NeedsYou),
        "done" => Some(BotItemStatus::Done),
        "canceled" | "cancelled" => Some(BotItemStatus::Canceled),
        _ => None,
    }
}

fn parse_optional_mcp_status(arguments: &Value) -> Result<Option<BotItemStatus>, String> {
    let Some(val) = arguments.get("status") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let raw = val
        .as_str()
        .ok_or_else(|| "invalid 'status': expected a string".to_owned())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    parse_item_status(trimmed).map(Some).ok_or_else(|| {
        format!(
            "invalid 'status' value '{trimmed}': expected one of planned, working, waiting, needs_you, needs-you, done, canceled"
        )
    })
}

fn parse_optional_mcp_decision(arguments: &Value) -> Option<BotItemDecision> {
    let question = arguments
        .get("ask")
        .or_else(|| arguments.get("question"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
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
    Some(BotItemDecision {
        question,
        options,
        recommended,
        multi,
    })
}

fn collect_bot_secret_refs(bot: &BotConfig) -> Vec<String> {
    let mut refs = Vec::new();
    for r in [
        &bot.connectors.telegram.secret_ref,
        &bot.connectors.slack.app_token_secret_ref,
        &bot.connectors.slack.bot_token_secret_ref,
        &bot.connectors.discord.bot_token_secret_ref,
        &bot.connectors.google.oauth_client_secret_ref,
        &bot.connectors.google.token_secret_ref,
        &bot.connectors.github.token_secret_ref,
        &bot.connectors.linear.api_key_secret_ref,
        &bot.connectors.composio.api_key_secret_ref,
    ]
    .into_iter()
    .flatten()
    {
        refs.push(r.clone());
    }
    for tool in &bot.mcp_tools {
        if let Some(r) = &tool.secret_ref {
            refs.push(r.clone());
        }
    }
    refs
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::bots::{
        BotConnectorConfig, BotItemLink, BotItemStatus, BotPackageExportOptions,
        CreateBotItemParams, CreateBotParams, FieldPatch, UpdateBotItemParams, UpdateBotParams,
    };
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_state(label: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krilld-bots-mgr-{label}-{}-{n}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn reuse_home_returns_live_private_session_and_rejects_observer() {
        let state = temp_state("reuse-home");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = mgr
            .store
            .create_bot(
                CreateBotParams {
                    name: "Personal".into(),
                    agent_id: "claude".into(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1000,
            )
            .unwrap();
        mgr.ensure_runtime_rehydrated(&reg);
        let sid = SessionId(901);
        let _peer = reg
            .insert_dummy_session_for_test(sid, state.clone())
            .unwrap();
        mgr.runtime
            .register_live_session_for_test(sid, bot.id.clone(), BotSessionKind::Home, None);
        let open = || BotRpcRequest::WithCapabilities {
            capabilities: vec![krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into()],
            request: Box::new(BotRpcRequest::StartBotSession {
                bot_id: bot.id.clone(),
                cwd: None,
                prompt: None,
            }),
        };
        assert!(matches!(
            mgr.handle_rpc_for_peer(&reg, None, true, open()),
            BotRpcResponse::Error(_)
        ));
        for _ in 0..2 {
            let response = mgr.handle_rpc(&reg, open());
            assert!(
                matches!(response, BotRpcResponse::SessionStarted { session_id, .. } if session_id == sid),
                "{response:?}"
            );
        }
        assert!(!mgr.runtime.turn_running(sid));
        assert_eq!(lock(mgr.runtime.sessions_for_test()).len(), 1);

        // Pausing the bot refuses `reuse_home` without spawning or delivering.
        mgr.store
            .update_bot(
                UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2000,
            )
            .unwrap();
        assert!(matches!(
            mgr.handle_rpc(&reg, open()),
            BotRpcResponse::SessionRefused(_)
        ));
        mgr.shutdown();
        fs::remove_dir_all(state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn personal_home_coordination_survives_switch_and_resume_without_leaking_to_other_kinds() {
        let state = temp_state("personal-home-preamble");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = mgr
            .store
            .create_bot(
                CreateBotParams {
                    name: "Personal".into(),
                    agent_id: "claude".into(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1000,
            )
            .unwrap();
        let bot_home = mgr.store.bot_home(&bot);
        fs::create_dir_all(&bot_home).unwrap();
        mgr.ensure_runtime_rehydrated(&reg);

        let home_sid = SessionId(910);
        let chat_sid = SessionId(911);
        let ext_sid = SessionId(912);
        let group_sid = SessionId(913);
        mgr.runtime.register_live_session_for_test(
            home_sid,
            bot.id.clone(),
            BotSessionKind::Home,
            None,
        );
        mgr.runtime.register_live_session_for_test(
            chat_sid,
            bot.id.clone(),
            BotSessionKind::Chat,
            None,
        );
        mgr.runtime.register_live_session_for_test(
            ext_sid,
            bot.id.clone(),
            BotSessionKind::External,
            None,
        );
        lock(mgr.runtime.sessions_for_test())
            .get_mut(&ext_sid)
            .unwrap()
            .link_id = Some("slack:C1".into());
        mgr.runtime.register_live_session_for_test(
            group_sid,
            bot.id.clone(),
            BotSessionKind::Group,
            Some(("grp-1".into(), "thr-1".into())),
        );

        let home_switch = mgr
            .prepare_account_switch_launch(home_sid, SessionId(920), &bot_home)
            .unwrap()
            .unwrap();
        assert!(
            home_switch
                .instructions
                .contains("## Personal conversation")
        );
        let home_resume = mgr
            .prepare_resume_launch(home_sid, SessionId(921), &bot_home, None, 1000)
            .unwrap()
            .unwrap();
        assert!(
            home_resume
                .instructions
                .contains("## Personal conversation")
        );

        // Self-healing unbound fallback preserves personal Home coordination if and only if stored
        // instructions had it.
        let unbound_home = mgr
            .prepare_resume_launch(
                SessionId(990),
                SessionId(991),
                &bot_home,
                Some(&home_resume.instructions),
                1000,
            )
            .unwrap()
            .unwrap();
        assert!(
            unbound_home
                .instructions
                .contains("## Personal conversation")
        );

        for (sid, next_switch, next_resume) in [
            (chat_sid, SessionId(930), SessionId(931)),
            (ext_sid, SessionId(940), SessionId(941)),
            (group_sid, SessionId(950), SessionId(951)),
        ] {
            let switched = mgr
                .prepare_account_switch_launch(sid, next_switch, &bot_home)
                .unwrap()
                .unwrap();
            assert!(!switched.instructions.contains("## Personal conversation"));
            let resumed = mgr
                .prepare_resume_launch(sid, next_resume, &bot_home, None, 1000)
                .unwrap()
                .unwrap();
            assert!(!resumed.instructions.contains("## Personal conversation"));
            let unbound_other = mgr
                .prepare_resume_launch(
                    SessionId(995),
                    SessionId(996),
                    &bot_home,
                    Some(&resumed.instructions),
                    1000,
                )
                .unwrap()
                .unwrap();
            assert!(
                !unbound_other
                    .instructions
                    .contains("## Personal conversation")
            );
        }

        mgr.shutdown();
        fs::remove_dir_all(state).ok();
    }

    #[test]
    fn bots_manager_is_strictly_lazy_and_dispatches_all_core_rpcs() {
        let state = temp_state("rpc");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();

        assert!(reg.bots_if_initialized().is_none());
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        assert!(!mgr.items().is_open());
        assert!(!mgr.tool_relay().status().running);
        assert!(mgr.connectors.get().is_none());
        assert!(mgr.google_poller.get().is_none());
        assert!(mgr.tracker_poller.get().is_none());

        let created = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Support Helper".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: Some("S".to_owned()),
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: Some("pr-review".to_owned()),
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => Some(*b),
            _ => None,
        }
        .unwrap();

        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::ListBots),
            BotRpcResponse::Bots(ref list) if list.len() == 1
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::GetBot {
                    bot_id: created.id.clone()
                }
            ),
            BotRpcResponse::Bot(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                    bot_id: created.id.clone(),
                    name: Some("Support Helper v2".to_owned()),
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Set("claude-sonnet-4-5".to_owned()),
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                }))
            ),
            BotRpcResponse::Bot(ref b) if b.name == "Support Helper v2"
        ));

        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SetSoul {
                    bot_id: created.id.clone(),
                    content: "# Support Helper\n\nHelps triage bugs.\n".to_owned(),
                }
            ),
            BotRpcResponse::Ok
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::GetSoul { bot_id: created.id.clone() }),
            BotRpcResponse::Text(ref t) if t.contains("triage bugs")
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateMemory {
                    bot_id: created.id.clone(),
                    content: "# Memory\n\n- 2026-11-20 Fact A\n- 2026-11-20 Fact A\n".to_owned(),
                    allow_deletions: false,
                }
            ),
            BotRpcResponse::MemoryUpdated { .. }
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateMemory {
                    bot_id: created.id.clone(),
                    content: "# Memory\n\n".to_owned(),
                    allow_deletions: false,
                }
            ),
            BotRpcResponse::Error(ref msg) if msg.contains("MemoryDeletionViolation")
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::RunMemoryTidy { bot_id: created.id.clone() }),
            BotRpcResponse::MemoryTidyResult { changes, .. } if changes >= 1
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::ForgetMemoryFact {
                    bot_id: created.id.clone(),
                    fact: "Fact A".to_owned(),
                }
            ),
            BotRpcResponse::MemoryUpdated {
                removed_count: 1,
                ..
            }
        ));

        let item = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: created.id.clone(),
                title: "Check failing CI".to_owned(),
                description: None,
                done_means: None,
                status: Some(BotItemStatus::NeedsYou),
                links: Vec::new(),
                waiting_reason: None,
            })),
        ) {
            BotRpcResponse::Item(i) => Some(*i),
            _ => None,
        }
        .unwrap();
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::AddItemComment {
                    item_id: item.uid.clone(),
                    author: "owner".to_owned(),
                    text: "Investigate timeout".to_owned(),
                }
            ),
            BotRpcResponse::Item(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::AddItemLink {
                    item_id: item.uid.clone(),
                    link: BotItemLink::Pr("https://github.com/craftowen/krill/pull/5".to_owned()),
                }
            ),
            BotRpcResponse::Item(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
                    item_id: item.uid.clone(),
                    title: None,
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Working),
                    comment: None,
                    decisions: Vec::new(),
                    close_note: None,
                    snoozed_until_ms: FieldPatch::Unchanged,
                    waiting_reason: None,
                }))
            ),
            BotRpcResponse::Item(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::ListItems {
                    bot_id: Some(created.id.clone()),
                    include_closed: false,
                }
            ),
            BotRpcResponse::Items(ref items) if items.len() == 1
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::RunLookAround {
                    bot_id: created.id.clone()
                }
            ),
            BotRpcResponse::LookAroundResult { .. }
        ));

        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateGroup {
                    name: "Triage".to_owned(),
                    bot_ids: vec![created.id.clone()],
                    description: "Bug triage group".to_owned(),
                }
            ),
            BotRpcResponse::Group(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::ListGroups),
            BotRpcResponse::Groups(ref gs) if gs.len() == 1
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SendBotMail {
                    from: "owner".to_owned(),
                    to_bot: format!("bot:{}", created.slug.as_str()),
                    subject: "Triage update".to_owned(),
                    body: "Check PR #5".to_owned(),
                    thread_id: None,
                }
            ),
            BotRpcResponse::MailSent { .. }
        ));
        // PostBotReply to an unknown bot returns Error WITHOUT starting ConnectorManager!
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::PostBotReply {
                    bot_id: BotId::new("nonexistent-bot").unwrap(),
                    link_id: None,
                    text: "Should fail lazily".to_owned(),
                    files: Vec::new(),
                    reaction: None,
                }
            ),
            BotRpcResponse::Error(_)
        ));
        assert!(mgr.connectors.get().is_none());

        // PostBotReply must fail closed when no external conversation link matches (zero connectors started).
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::PostBotReply {
                    bot_id: created.id.clone(),
                    link_id: None,
                    text: "On it!".to_owned(),
                    files: Vec::new(),
                    reaction: None,
                }
            ),
            BotRpcResponse::Error(ref e) if e.contains("no external conversation link")
        ));
        assert!(mgr.connectors.get().is_none());
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SetSecret {
                    secret_ref: "test-ref".to_owned(),
                    value: "top-secret".to_owned(),
                }
            ),
            BotRpcResponse::Ok
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::DeleteSecret {
                    secret_ref: "test-ref".to_owned(),
                }
            ),
            BotRpcResponse::Ok
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SetConnectorConfig {
                    bot_id: created.id.clone(),
                    connectors: Box::new(BotConnectorConfig::default()),
                }
            ),
            BotRpcResponse::Bot(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::ConnectorStatus { bot_id: None }),
            BotRpcResponse::ConnectorStatuses(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::ReloadConnectors { bot_id: None }),
            BotRpcResponse::ConnectorStatuses(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::ToolRelayStatus),
            BotRpcResponse::ToolRelayStatus(ref st) if !st.running
        ));

        let zip_bytes = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::ExportBotZip {
                bot_id: created.id.clone(),
                options: BotPackageExportOptions::default(),
            },
        ) {
            BotRpcResponse::ExportedZip { zip_bytes, .. } => Some(zip_bytes),
            _ => None,
        }
        .unwrap();
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::ImportBotZip {
                    zip_bytes,
                    name_override: Some("Imported Clone".to_owned()),
                    agent_override: None,
                }
            ),
            BotRpcResponse::Bot(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::ImportExternalBots {
                    source: None,
                    path: Some(state.to_string_lossy().into_owned()),
                    dry_run: true,
                }
            ),
            BotRpcResponse::ImportedExternalBots { .. }
        ));
        assert!(matches!(
            mgr.handle_rpc(&reg, BotRpcRequest::ListImportedSources),
            BotRpcResponse::ImportedSources(_)
        ));
        // Creating a copy from an external candidate dir records the source and allows a 2nd copy.
        let ext_dir = state.join("ext-copy-src");
        fs::create_dir_all(&ext_dir).unwrap();
        fs::write(ext_dir.join("SOUL.md"), "# Ext\n\nHelps out.\n").unwrap();
        let copy1 = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::ImportExternalBotCopy {
                source: Some(krill_proto::bots::ExternalBotSourceApp::OpenClaw),
                path: ext_dir.to_string_lossy().into_owned(),
                params: Box::new(krill_proto::bots::CreateBotV2Params::from(
                    CreateBotParams {
                        name: "Ext Copy 1".to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: Some("mascot:B1".to_owned()),
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                )),
            },
        ) {
            BotRpcResponse::Bot(b) => Some(b),
            _ => None,
        }
        .unwrap();
        assert_eq!(copy1.name, "Ext Copy 1");
        assert_eq!(copy1.avatar.as_deref(), Some("mascot:B1"));
        let imported_sources = match mgr.handle_rpc(&reg, BotRpcRequest::ListImportedSources) {
            BotRpcResponse::ImportedSources(s) => s,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(imported_sources.len(), 1);
        assert_eq!(imported_sources[0].1, copy1.id);
        let copy2 = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::ImportExternalBotCopy {
                source: Some(krill_proto::bots::ExternalBotSourceApp::OpenClaw),
                path: ext_dir.to_string_lossy().into_owned(),
                params: Box::new(krill_proto::bots::CreateBotV2Params::from(
                    CreateBotParams {
                        name: "Ext Copy 2".to_owned(),
                        agent_id: "codex".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: Some("mascot:B2".to_owned()),
                        model: None,
                        effort: None,
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                )),
            },
        ) {
            BotRpcResponse::Bot(b) => Some(b),
            _ => None,
        }
        .unwrap();
        assert_eq!(copy2.name, "Ext Copy 2");
        assert_ne!(copy1.id, copy2.id);
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::DeleteBot {
                    bot_id: created.id.clone(),
                    delete_home: true,
                }
            ),
            BotRpcResponse::Deleted { .. }
        ));

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn runtime_hook_heals_memory_and_respects_owner_turn_pending_for_first_run_completed() {
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::bots::{MemorySnapshot, parse_memory_facts};
        use krill_proto::hook::{EventId, HookEvent};

        let state = temp_state("hook-bridge");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let created = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Hook Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => Some(*b),
            _ => None,
        }
        .unwrap();
        assert!(!created.first_run_completed);

        let initial_mem = "# Memory\n\n- 2026-11-20 Must never forget this fact\n";
        mgr.store()
            .update_memory(&created.id, initial_mem, true)
            .unwrap();

        let stop_event = HookEvent {
            id: EventId {
                unix_ns: 1_795_000_000_000_000_000,
                pid: 1234,
            },
            ppid: 1234,
            agent: "claude".to_owned(),
            input: krill_proto::hook::Input::Complete,
            payload: br#"{"hook_event_name":"Stop"}"#.to_vec(),
        };

        // Empty no-prompt session (`owner_turn_pending = false`) does NOT complete onboarding.
        let sid_empty = SessionId(41);
        lock(mgr.runtime.sessions_for_test()).insert(
            sid_empty,
            BotSessionBinding {
                bot_id: created.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(initial_mem),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 1234,
                label: "Empty".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        mgr.on_hook_event(&reg, sid_empty, &stop_event);
        assert!(
            !mgr.store()
                .get_bot(&created.id)
                .unwrap()
                .unwrap()
                .first_run_completed
        );

        // Actual owner/kickoff turn (`owner_turn_pending = true`) heals memory AND sets first_run_completed.
        let sid = SessionId(42);
        lock(mgr.runtime.sessions_for_test()).insert(
            sid,
            BotSessionBinding {
                bot_id: created.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(initial_mem),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 1234,
                label: "Kickoff".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_500,
                owner_turn_pending: true,
                last_prompt: Some("Say hello".to_owned()),
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        let mem_path = mgr.store().bot_home(&created).join("MEMORY.md");
        fs::write(&mem_path, "# Memory\n\n").unwrap();

        mgr.on_hook_event(&reg, sid, &stop_event);

        let healed = mgr.store().get_memory(&created.id).unwrap();
        let facts = parse_memory_facts(&healed);
        assert_eq!(facts.len(), 1);
        assert_eq!(
            facts.first().map(|f| f.text.as_str()),
            Some("Must never forget this fact")
        );
        assert!(
            mgr.store()
                .get_bot(&created.id)
                .unwrap()
                .unwrap()
                .first_run_completed
        );

        let gate = OrchestrationStore::mutate(&state, |s| {
            s.create_gate(
                "worker-1",
                "Deploy now?",
                vec!["yes".to_owned(), "no".to_owned()],
                None,
                None,
            )
        })
        .unwrap();

        let bridge = DaemonConnectorBridge {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        assert_eq!(bridge.list_bots().len(), 1);
        assert!(bridge.get_bot_config(&created.id).is_some());

        mgr.secrets()
            .set_secret(
                &created.id,
                "tg_token",
                Zeroizing::new("123:abc".to_owned()),
            )
            .unwrap();
        assert_eq!(
            bridge
                .resolve_secret(&created.id, None, "tg_token")
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("123:abc")
        );

        let access = bridge
            .check_or_request_access(
                &created.id,
                ExternalSource::Telegram,
                "555",
                "Carol",
                "chat-555",
            )
            .unwrap();
        assert!(matches!(access, AccessDecision::Pending(_)));

        let link = bridge
            .lookup_or_create_link(
                &created.id,
                ExternalSource::Telegram,
                None,
                "chat-555",
                None,
                ActsFor::Owner,
            )
            .unwrap();
        assert_eq!(link.channel_id, "chat-555");

        bridge
            .reply_orchestration_gate(
                &gate.id,
                "yes",
                Some("Approved via Telegram".to_owned()),
                "owner",
            )
            .unwrap();
        let orch = OrchestrationStore::load(&state).unwrap();
        assert_eq!(
            orch.gates.first().and_then(|g| g.decision.as_deref()),
            Some("yes")
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn bot_session_scope_denies_owner_rpcs_and_attributes_bot_item_actor() {
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::bots::{CreateBotItemParams, MemorySnapshot};

        let state = temp_state("bot-authz");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let bot_a = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Bot Alpha".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            _ => panic!("create bot_a"),
        };
        let bot_b = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Bot Beta".to_owned(),
                agent_id: "codex".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            _ => panic!("create bot_b"),
        };

        let bot_sid = SessionId(700);
        lock(mgr.runtime.sessions_for_test()).insert(
            bot_sid,
            BotSessionBinding {
                bot_id: bot_a.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 10,
                label: "Alpha".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: true,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );

        // Non-bot session (SessionId(800)) keeps full owner permissions!
        assert!(matches!(
            mgr.handle_rpc_for_peer(
                &reg,
                Some(SessionId(800)),
                false,
                BotRpcRequest::SetSecret {
                    secret_ref: "nonbot-ref".to_owned(),
                    value: "v".to_owned(),
                }
            ),
            BotRpcResponse::Ok
        ));

        // Bot session denied owner-only RPCs and cross-bot mutations:
        assert!(matches!(
            mgr.handle_rpc_for_peer(
                &reg,
                Some(bot_sid),
                false,
                BotRpcRequest::SetSecret {
                    secret_ref: "bot-set".to_owned(),
                    value: "v".to_owned(),
                }
            ),
            BotRpcResponse::Error(ref e) if e.contains("permission denied")
        ));
        assert!(matches!(
            mgr.handle_rpc_for_peer(
                &reg,
                Some(bot_sid),
                false,
                BotRpcRequest::UpdateMemory {
                    bot_id: bot_a.id.clone(),
                    content: "# Memory\n".to_owned(),
                    allow_deletions: true,
                }
            ),
            BotRpcResponse::Error(ref e) if e.contains("permission denied")
        ));
        assert!(matches!(
            mgr.handle_rpc_for_peer(
                &reg,
                Some(bot_sid),
                false,
                BotRpcRequest::DeleteBot {
                    bot_id: bot_b.id.clone(),
                    delete_home: true,
                }
            ),
            BotRpcResponse::Error(ref e) if e.contains("permission denied")
        ));

        // Self-created item attributes actor to BotItemActor::Bot { bot_id, session_id }:
        let item = match mgr.handle_rpc_for_peer(
            &reg,
            Some(bot_sid),
            false,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: bot_a.id.clone(),
                title: "Check deploy".to_owned(),
                description: None,
                done_means: None,
                status: None,
                links: Vec::new(),
                waiting_reason: None,
            })),
        ) {
            BotRpcResponse::Item(i) => *i,
            other => panic!("expected item, got {other:?}"),
        };
        assert!(matches!(
            item.events.first().map(|e| &e.actor),
            Some(BotItemActor::Bot {
                bot_id,
                session_id: Some(sid)
            }) if bot_id == &bot_a.id && *sid == bot_sid
        ));

        // Cross-bot item create denied:
        assert!(matches!(
            mgr.handle_rpc_for_peer(
                &reg,
                Some(bot_sid),
                false,
                BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                    bot_id: bot_b.id,
                    title: "Hijack".to_owned(),
                    description: None,
                    done_means: None,
                    status: None,
                    links: Vec::new(),
                    waiting_reason: None,
                }))
            ),
            BotRpcResponse::Error(ref e) if e.contains("permission denied")
        ));

        // Wave-3 TestConnector reports structured missing-credential result cleanly:
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::TestConnector {
                    bot_id: bot_a.id,
                    source: ExternalSource::Slack,
                }
            ),
            BotRpcResponse::ConnectorTest(ref res) if !res.ok && res.detail.contains("Missing Slack bot token")
        ));

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn bot_session_manages_only_its_own_schedules() {
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::agent::Permission;
        use krill_proto::bots::{BotScheduleConfig, MemorySnapshot};

        let state = temp_state("bot-sched-authz");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let create = |name: &str| match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: name.to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("create {name}: {other:?}"),
        };
        let bot_a = create("Sched Alpha");
        let bot_b = create("Sched Beta");
        let bot_sid = SessionId(710);
        lock(mgr.runtime.sessions_for_test()).insert(
            bot_sid,
            BotSessionBinding {
                bot_id: bot_a.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 10,
                label: "Alpha".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        // Same shape `krill bot schedules add|rm|enable|disable` sends.
        let schedules_only = |bot_id: &BotId, schedules: Vec<BotScheduleConfig>| UpdateBotParams {
            bot_id: bot_id.clone(),
            name: None,
            description: None,
            emoji: FieldPatch::Unchanged,
            avatar: FieldPatch::Unchanged,
            agent_id: None,
            model: FieldPatch::Unchanged,
            effort: FieldPatch::Unchanged,
            permission_mode: None,
            workspace: FieldPatch::Unchanged,
            paused: None,
            first_run_completed: None,
            notifications: None,
            schedules: Some(schedules),
            look_around: None,
            memory_tidy: None,
            mcp_tools: None,
            can_orchestrate_bots: None,
        };
        let call = |params: UpdateBotParams| {
            mgr.handle_rpc_for_peer(
                &reg,
                Some(bot_sid),
                false,
                BotRpcRequest::UpdateBot(Box::new(params)),
            )
        };
        let poke = BotScheduleConfig {
            id: "sched-poke".to_owned(),
            name: "Poke".to_owned(),
            cron: "*/30 * * * *".to_owned(),
            prompt: "Check the Poke thread".to_owned(),
            enabled: true,
            timezone: None,
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        };

        // Add, list, and remove its own schedule.
        assert!(matches!(
            call(schedules_only(&bot_a.id, vec![poke.clone()])),
            BotRpcResponse::Bot(ref b) if b.schedules == vec![poke.clone()]
        ));
        assert!(matches!(
            mgr.handle_rpc_for_peer(
                &reg,
                Some(bot_sid),
                false,
                BotRpcRequest::GetBot {
                    bot_id: bot_a.id.clone()
                }
            ),
            BotRpcResponse::Bot(ref b) if b.schedules.len() == 1
        ));
        assert!(matches!(
            call(schedules_only(&bot_a.id, Vec::new())),
            BotRpcResponse::Bot(ref b) if b.schedules.is_empty()
        ));

        // Another bot's schedules stay out of reach.
        assert!(matches!(
            call(schedules_only(&bot_b.id, vec![poke.clone()])),
            BotRpcResponse::Error(ref e) if e.contains("another bot's schedules")
        ));
        // A schedule edit cannot carry other bot settings with it.
        let mut escalate = schedules_only(&bot_a.id, vec![poke.clone()]);
        escalate.permission_mode = Some(Permission::Manual);
        assert!(matches!(
            call(escalate),
            BotRpcResponse::Error(ref e) if e.contains("owner-only")
        ));
        let mut rename = schedules_only(&bot_a.id, Vec::new());
        rename.schedules = None;
        rename.name = Some("Renamed".to_owned());
        assert!(matches!(
            call(rename),
            BotRpcResponse::Error(ref e) if e.contains("owner-only")
        ));
        let get =
            |id: &BotId| match mgr.handle_rpc(&reg, BotRpcRequest::GetBot { bot_id: id.clone() }) {
                BotRpcResponse::Bot(b) => *b,
                other => panic!("get bot: {other:?}"),
            };
        assert!(get(&bot_b.id).schedules.is_empty());
        let a = get(&bot_a.id);
        assert!(a.schedules.is_empty());
        assert_eq!(a.name, "Sched Alpha");
        assert_eq!(a.permission_mode, bot_a.permission_mode);

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn a_bot_session_proposes_bots_only_for_itself_and_cannot_answer_them() {
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::bots::MemorySnapshot;

        let state = temp_state("bot-offer-authz");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let create = |name: &str| match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: name.to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("create {name}: {other:?}"),
        };
        let alpha = create("Offer Alpha");
        let beta = create("Offer Beta");
        let sid = SessionId(711);
        lock(mgr.runtime.sessions_for_test()).insert(
            sid,
            BotSessionBinding {
                bot_id: alpha.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 11,
                label: "Alpha".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        let as_bot = |req| mgr.handle_rpc_for_peer(&reg, Some(sid), false, req);
        let offer = |bot_id: &BotId| BotRpcRequest::OfferBot {
            bot_id: bot_id.clone(),
            name: "Ledger".to_owned(),
            purpose: "Keeps the spend sheet.".to_owned(),
        };
        assert!(matches!(as_bot(offer(&alpha.id)), BotRpcResponse::Text(_)));
        assert!(matches!(as_bot(offer(&beta.id)), BotRpcResponse::Error(_)));
        let BotRpcResponse::BotOffers(offers) = as_bot(BotRpcRequest::ListBotOffers {
            bot_id: alpha.id.clone(),
        }) else {
            panic!("offers");
        };
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].session_id, Some(sid.0));
        let answer = BotRpcRequest::ResolveBotOffer {
            offer_id: offers[0].offer_id.clone(),
            created: None,
        };
        assert!(matches!(as_bot(answer.clone()), BotRpcResponse::Error(_)));
        assert!(matches!(mgr.handle_rpc(&reg, answer), BotRpcResponse::Ok));
    }

    #[cfg(unix)]
    #[test]
    fn registry_ipc_serves_control_and_standalone_bot_rpc_and_enforces_observer_role() {
        use krill_proto::control::{FEAT_CONTROL, Reply, Request};
        use krill_proto::ipc::{self, FEAT_BOTS, PROTO_MAX, PROTO_MIN, ServerHello};
        use krill_proto::os::net::UnixStream;
        use krill_proto::roles::{self, FEAT_ROLES, Role};
        use krill_proto::screen::Msg as _;
        use std::io::Write as _;

        let state = temp_state("ipc-wire");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();

        let hello = ServerHello {
            proto_min: PROTO_MIN,
            proto_max: PROTO_MAX,
            features: FEAT_CONTROL | FEAT_BOTS | FEAT_ROLES,
            build: "test".to_owned(),
            instance_id: 1,
        };
        let mut client_hello =
            krill_proto::daemon::client_hello(ipc::ClientRole::App, "bots-ipc-test");
        client_hello.features = FEAT_CONTROL | FEAT_BOTS | FEAT_ROLES;

        let (mut client, server) = UnixStream::pair().unwrap();
        let reg_srv = Arc::clone(&reg);
        let h_srv = hello.clone();
        let srv_thread = std::thread::spawn(move || reg_srv.serve(server, &h_srv));

        let _ = ipc::read_frame(&mut client).unwrap().unwrap();
        client.write_all(&client_hello.encode().unwrap()).unwrap();

        let create_req = Request::Bot(BotRpcRequest::CreateBot(Box::new(CreateBotParams {
            name: "IPC Bot".to_owned(),
            agent_id: "claude".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: None,
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        })));
        client.write_all(&create_req.encode().unwrap()).unwrap();
        let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        let reply = Reply::decode(k, &body).unwrap();
        let created_bot = match reply {
            Reply::Bot(BotRpcResponse::Bot(b)) => *b,
            other => panic!("expected Bot reply, got {other:?}"),
        };

        // Add pending access request to test Observer redaction.
        reg.bots()
            .unwrap()
            .store()
            .check_or_request_access(
                &created_bot.id,
                ExternalSource::Slack,
                "U1",
                "Alice",
                "C1",
                1_000,
            )
            .unwrap();

        client
            .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
            .unwrap();
        let _ = ipc::read_frame(&mut client).unwrap().unwrap();

        client
            .write_all(&Request::Bot(BotRpcRequest::ListBots).encode().unwrap())
            .unwrap();
        let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert!(matches!(
            Reply::decode(k, &body).unwrap(),
            Reply::Bot(BotRpcResponse::Bots(ref list)) if list.len() == 1
        ));

        // Security contract: Observer cannot call ListAccessRequests (it is not read-only
        // because access requests carry pairing tokens), AND defense-in-depth redaction works:
        let raw_reqs = reg
            .bots()
            .unwrap()
            .store()
            .list_access_requests(Some(&created_bot.id))
            .unwrap();
        assert_eq!(raw_reqs.len(), 1);
        assert!(!raw_reqs[0].token.is_empty());
        let redacted = store::redact_access_requests_for_observer(raw_reqs);
        assert_eq!(redacted.len(), 1);
        assert!(redacted[0].token.is_empty());

        client
            .write_all(
                &Request::Bot(BotRpcRequest::ListAccessRequests {
                    bot_id: Some(created_bot.id.clone()),
                })
                .encode()
                .unwrap(),
            )
            .unwrap();
        let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert!(matches!(
            Reply::decode(k, &body).unwrap(),
            Reply::Failed(krill_proto::control::Failure::Denied)
        ));

        client.write_all(&create_req.encode().unwrap()).unwrap();
        let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert!(matches!(
            Reply::decode(k, &body).unwrap(),
            Reply::Failed(krill_proto::control::Failure::Denied)
        ));
        drop(client);
        srv_thread.join().ok();

        let (mut client2, server2) = UnixStream::pair().unwrap();
        let reg_srv2 = Arc::clone(&reg);
        let h_srv2 = hello;
        let srv_thread2 = std::thread::spawn(move || reg_srv2.serve(server2, &h_srv2));

        let _ = ipc::read_frame(&mut client2).unwrap().unwrap();
        client2.write_all(&client_hello.encode().unwrap()).unwrap();
        client2
            .write_all(&BotRpcRequest::ListBots.encode().unwrap())
            .unwrap();
        let (k, body) = ipc::read_frame(&mut client2).unwrap().unwrap();
        assert_eq!(k, krill_proto::bots::BOT_REPLY);
        assert!(matches!(
            BotRpcResponse::decode(k, &body).unwrap(),
            BotRpcResponse::Bots(ref list) if list.len() == 1
        ));
        drop(client2);
        srv_thread2.join().ok();

        if let Some(b) = reg.bots_if_initialized() {
            b.shutdown();
        }
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn wave3_builtin_mcp_ask_owner_oauth_and_composio_rpcs_work() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let state = temp_state("wave3-rpcs");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();

        // Loopback mock server supporting Composio v3.1 + GitHub test_connector.
        let mock = TcpListener::bind("127.0.0.1:0").unwrap();
        let mock_addr = mock.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..5 {
                let Ok((mut sock, _)) = mock.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let line = req.lines().next().unwrap_or("");
                let target = line.split_whitespace().nth(1).unwrap_or("/");
                let body = if target.contains("/connected_accounts") && line.starts_with("GET") {
                    r#"{"items":[{"id":"ca-99","toolkit":{"slug":"github","name":"GitHub"},"status":"ACTIVE"}]}"#.to_owned()
                } else if target.ends_with("/tool_router/session") {
                    format!(
                        r#"{{"session_id":"tr-w3","mcp":{{"url":"http://{mock_addr}/mcp/tr-w3"}}}}"#
                    )
                } else if target.contains("/link") {
                    r#"{"connected_account_id":"ca-link-1","redirect_url":"https://connect.composio.dev/go"}"#.to_owned()
                } else if line.starts_with("DELETE ") {
                    r#"{"deleted":true}"#.to_owned()
                } else if target == "/user" {
                    r#"{"login":"wave3_bot"}"#.to_owned()
                } else {
                    r#"{"items":[]}"#.to_owned()
                };
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
            }
        });

        let trk_ep = trackers::TrackerEndpoints {
            github_api_base: format!("http://{mock_addr}"),
            linear_graphql_url: format!("http://{mock_addr}/graphql"),
        };
        let mgr = BotsManager::with_endpoints(
            state.clone(),
            Arc::downgrade(&reg),
            google::GoogleEndpoints::default(),
            trk_ep,
            format!("http://{mock_addr}/api/v3.1"),
        );

        let bot = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Wave3 Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("unexpected: {other:?}"),
        };

        // 1. Built-in /bot-tools/krill/mcp: ask_owner creates NeedsYou decision item.
        let grant = mgr
            .tool_relay()
            .prepare_launch_for_bot(&bot)
            .unwrap()
            .unwrap();
        let krill_mcp_url = format!("{}/bot-tools/krill/mcp", grant.base_url);
        let ask_resp = http_client::send(
            &http_client::HttpRequest::post_json(
                &krill_mcp_url,
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ask_owner","arguments":{"title":"Deploy approval","question":"Ship v2?","options":["Yes","No"],"recommended":0}}}"#.to_vec(),
            )
            .with_header("Authorization", format!("Bearer {}", *grant.token))
            .with_ssrf_policy(http_client::SsrfPolicy::AllowLoopback),
        )
        .unwrap();
        assert_eq!(ask_resp.status, 200);
        let listed = mgr
            .items()
            .list_items(Some(&bot.id), None, true, true, now_ms())
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, BotItemStatus::NeedsYou);
        assert_eq!(
            listed[0].events.last().unwrap().decisions[0].options,
            vec!["Yes", "No"]
        );

        // 2. TestConnector (GitHub), McpOAuthStatus/CancelMcpOAuth, and Composio v3.1 RPCs.
        mgr.secrets()
            .set_secret(
                &bot.id,
                "github_token",
                Zeroizing::new("ghp_mock".to_owned()),
            )
            .unwrap();
        mgr.secrets()
            .set_secret(
                &bot.id,
                "composio_api_key",
                Zeroizing::new("cmp_mock".to_owned()),
            )
            .unwrap();
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::TestConnector {
                    bot_id: bot.id.clone(),
                    source: ExternalSource::GitHub,
                }
            ),
            BotRpcResponse::ConnectorTest(ref t) if t.ok && t.account_label.as_deref() == Some("@wave3_bot")
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::McpOAuthStatus {
                    bot_id: bot.id.clone(),
                    tool_id: "notion".to_owned(),
                }
            ),
            BotRpcResponse::McpOAuth(ref s) if s.status == "idle"
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::CancelMcpOAuth {
                    bot_id: bot.id.clone(),
                    tool_id: "notion".to_owned(),
                }
            ),
            BotRpcResponse::McpOAuth(ref s) if s.status == "cancelled"
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::ListComposioConnections {
                    bot_id: bot.id.clone(),
                }
            ),
            BotRpcResponse::ComposioConnections(ref c) if c.len() == 1 && c[0].id == "ca-99"
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::StartComposioConnect {
                    bot_id: bot.id.clone(),
                    app_id: "github".to_owned(),
                }
            ),
            BotRpcResponse::ComposioConnectStarted { ref connection_id, .. } if connection_id == "ca-link-1"
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::DisconnectComposioAccount {
                    bot_id: bot.id.clone(),
                    connection_id: "ca-99".to_owned(),
                }
            ),
            BotRpcResponse::Ok
        ));

        srv.join().ok();
        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn switching_bot_provider_clears_stale_model_sessions_cron_and_links() {
        let state =
            std::env::temp_dir().join(format!("krilld-bot-provider-switch-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(created) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Switch Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "provider switch test".to_owned(),
                emoji: None,
                avatar: None,
                model: Some("opus".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        assert_eq!(created.agent_id, "claude");
        assert_eq!(created.model.as_deref(), Some("opus"));
        assert_eq!(created.effort.as_deref(), Some("high"));

        // Seed an old-provider session binding, active cron session, and external link session.
        let old_sid = SessionId(701);
        lock(mgr.runtime.sessions_for_test()).insert(
            old_sid,
            crate::bots::runtime::BotSessionBinding {
                bot_id: created.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 0,
                label: "Switch Bot".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        lock(&mgr.active_cron_sessions).insert((created.id.clone(), "daily".to_owned()), old_sid);
        let link = mgr
            .store
            .lookup_or_create_link(
                &created.id,
                ExternalSource::Slack,
                None,
                "C1",
                None,
                ActsFor::Owner,
                1_000,
            )
            .unwrap();
        mgr.store
            .bind_link_session(&link.id, old_sid, 1_100)
            .unwrap();

        // Switch provider from claude -> antigravity (canonicalized to agy) without setting model/effort.
        let BotRpcResponse::Bot(updated) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: created.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: Some("antigravity".to_owned()),
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected updated Bot");
        };
        assert_eq!(updated.agent_id, "agy");
        assert_eq!(updated.model, None, "stale claude model must be cleared");
        assert_eq!(updated.effort, None, "stale claude effort must be cleared");
        assert!(
            mgr.runtime.is_bot_session(old_sid),
            "v0.5.23: provider switch must promote and preserve existing session binding in place"
        );
        let promoted = mgr
            .journal()
            .get_session(old_sid)
            .unwrap()
            .expect("legacy session must be promoted into bot-chats.db on provider switch");
        assert_eq!(promoted.provider, "agy");
        assert_eq!(promoted.engine_mode, BotEngineMode::Structured);
        assert_eq!(promoted.lifecycle, BotSessionLifecycle::AtRest);
        assert!(
            lock(&mgr.active_cron_sessions).is_empty(),
            "old provider cron session binding must be cleared on provider switch"
        );
        assert_eq!(
            mgr.store
                .get_link(&link.id)
                .unwrap()
                .and_then(|l| l.session_id),
            Some(old_sid),
            "external link session binding must stay attached to the in-place switched session"
        );

        // Verify persistence across a fresh BotsManager (simulated daemon restart) and bot.json.
        let mgr2 = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let reloaded = mgr2.store.get_bot(&created.id).unwrap().unwrap();
        assert_eq!(reloaded.agent_id, "agy");
        assert_eq!(reloaded.model, None);
        let bot_json = fs::read_to_string(mgr2.store.bot_home(&reloaded).join("bot.json")).unwrap();
        assert!(bot_json.contains("\"agent_id\": \"agy\""), "{bot_json}");

        mgr2.shutdown();
        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn bot_start_refusals_and_schedule_run_failures_surface_structured_reasons() {
        use krill_proto::bots::{BotRefusalCode, BotScheduleConfig};
        use krill_proto::hook::{EventId, HookEvent, Input};

        let state = std::env::temp_dir().join(format!(
            "krilld-bot-refusal-and-quota-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(created) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Refusal Bot".to_owned(),
                agent_id: "agy".to_owned(),
                description: "refusal test".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // 1. Add a schedule and pause the bot -> StartBotSession and RunScheduleNow return BotPaused refusal.
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: created.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: Some(true),
                first_run_completed: None,
                notifications: None,
                schedules: Some(vec![BotScheduleConfig {
                    id: "nightly".to_owned(),
                    name: "Nightly triage".to_owned(),
                    cron: "0 9 * * *".to_owned(),
                    prompt: "Check inbox".to_owned(),
                    enabled: true,
                    timezone: None,
                    once: false,
                    run_at_ms: None,
                    last_fired_ms: None,
                }]),
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected updated Bot");
        };

        let BotRpcResponse::SessionRefused(refusal) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::StartBotSession {
                bot_id: created.id.clone(),
                cwd: None,
                prompt: None,
            },
        ) else {
            panic!("expected SessionRefused for paused bot");
        };
        assert_eq!(refusal.code, BotRefusalCode::BotPaused);
        assert!(
            refusal
                .message_en(Some("this computer"))
                .contains("Refusal Bot")
        );

        // 2. RunScheduleNow on the paused bot returns SessionRefused AND records it in GetBotUpcoming.
        let BotRpcResponse::SessionRefused(sched_refusal) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::RunScheduleNow {
                bot_id: created.id.clone(),
                schedule_id: "nightly".to_owned(),
            },
        ) else {
            panic!("expected SessionRefused from RunScheduleNow");
        };
        assert_eq!(sched_refusal.code, BotRefusalCode::BotPaused);

        let BotRpcResponse::Upcoming(up) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::GetBotUpcoming {
                bot_id: created.id.clone(),
            },
        ) else {
            panic!("expected Upcoming");
        };
        let sched_up = up
            .schedules
            .iter()
            .find(|s| s.id == "nightly")
            .expect("nightly upcoming");
        assert_eq!(
            sched_up.last_refusal.as_ref().map(|r| r.code),
            Some(BotRefusalCode::BotPaused)
        );
        assert!(
            sched_up
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("Refusal Bot"))
        );

        // 3. Quota-stopped Antigravity Stop hook skips `first_run_completed`, clears pending turn,
        //    and records the quota error on the active schedule instead of stale progress text.
        let sid = SessionId(709);
        lock(mgr.runtime.sessions_for_test()).insert(
            sid,
            crate::bots::runtime::BotSessionBinding {
                bot_id: created.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 0,
                label: "Refusal Bot".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: true,
                last_prompt: Some("Check inbox".to_owned()),
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        lock(&mgr.active_cron_sessions).insert((created.id.clone(), "nightly".to_owned()), sid);

        let quota_err =
            "generating and executing: RESOURCE_EXHAUSTED (code 429): Individual quota reached.";
        let quota_stop = HookEvent {
            id: EventId {
                unix_ns: 100,
                pid: 1,
            },
            agent: "agy".to_owned(),
            ppid: 1,
            input: Input::Complete,
            payload: format!(
                r#"{{"hook_event_name":"Stop","fullyIdle":true,"terminationReason":"ERROR","error":"{quota_err}","last_assistant_message":"Running the baseline benchmarks."}}"#
            )
            .into_bytes(),
        };
        mgr.on_hook_event(&reg, sid, &quota_stop);
        assert!(
            !mgr.runtime.turn_running(sid),
            "quota-stopped turn must clear owner_turn_pending"
        );
        assert!(
            !mgr.store
                .get_bot(&created.id)
                .unwrap()
                .unwrap()
                .first_run_completed,
            "quota-stopped turn must NOT mark first_run_completed"
        );
        let BotRpcResponse::Upcoming(up_after) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::GetBotUpcoming {
                bot_id: created.id.clone(),
            },
        ) else {
            panic!("expected Upcoming");
        };
        let sched_after = up_after
            .schedules
            .iter()
            .find(|s| s.id == "nightly")
            .expect("nightly upcoming after quota stop");
        assert_eq!(sched_after.last_error.as_deref(), Some(quota_err));
        assert_eq!(
            sched_after.last_refusal.as_ref().map(|r| r.code),
            Some(BotRefusalCode::QuotaExceeded)
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn wave2_regressions_delete_memory_hooks_mail_suggestions_refusals_and_groups() {
        use krill_proto::bots::{
            BotGroupReplyMode, BotRefusalCode, CreateBotParams, FieldPatch, UpdateBotParams,
        };
        use krill_proto::hook::{EventId, HookEvent, Input};

        let state =
            std::env::temp_dir().join(format!("krilld-wave2-core-reg-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        // S-02: CreateBot & UpdateBot reject unknown agent_id.
        let bad_create = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Bad Agent".to_owned(),
                agent_id: "nonexistent-agent".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        );
        assert!(
            matches!(bad_create, BotRpcResponse::Error(ref msg) if msg.contains("unknown agent")),
            "{bad_create:?}"
        );

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Core Bot".to_owned(),
                agent_id: "agy".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let bad_update = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: Some("nonexistent-agent".to_owned()),
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        );
        assert!(
            matches!(bad_update, BotRpcResponse::Error(ref msg) if msg.contains("unknown agent")),
            "{bad_update:?}"
        );

        // D-04: MCP memory_update with allow_deletions=true must be blocked.
        let mcp_handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        let mcp_ctx = BuiltinMcpCallContext {
            bot_id: bot.id.clone(),
            session_id: Some(SessionId(501)),
            link: None,
        };
        let mcp_del = mcp_handler.call_tool(
            &mcp_ctx,
            "memory_update",
            &json!({"content": "# Memory\n", "allow_deletions": true}),
        );
        assert!(mcp_del.is_err(), "MCP allow_deletions=true must fail");

        // D-05: Owner ForgetMemoryFact refreshes live session snapshot so Stop does not heal it back.
        mgr.store
            .update_memory(
                &bot.id,
                "# Memory\n\n- 2026-11-20 Secret fact\n- 2026-11-20 Keep fact\n",
                true,
            )
            .unwrap();
        let live_sid = SessionId(501);
        lock(mgr.runtime.sessions_for_test()).insert(
            live_sid,
            crate::bots::runtime::BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(
                    &mgr.store.get_memory(&bot.id).unwrap(),
                ),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 0,
                label: "Core Bot".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        let forgot = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ForgetMemoryFact {
                bot_id: bot.id.clone(),
                fact: "Secret fact".to_owned(),
            },
        );
        assert!(matches!(forgot, BotRpcResponse::MemoryUpdated { .. }));

        // D-06: UserPromptSubmit hook marks owner_turn_pending=true and records last_prompt.
        let submit_ev = HookEvent {
            id: EventId {
                unix_ns: 200,
                pid: 1,
            },
            agent: "agy".to_owned(),
            ppid: 1,
            input: Input::Complete,
            payload: br#"{"hook_event_name":"UserPromptSubmit","prompt":"Hello from chat"}"#
                .to_vec(),
        };
        mgr.on_hook_event(&reg, live_sid, &submit_ev);
        assert!(mgr.runtime.turn_running(live_sid));
        let stop_ok = HookEvent {
            id: EventId {
                unix_ns: 300,
                pid: 1,
            },
            agent: "agy".to_owned(),
            ppid: 1,
            input: Input::Complete,
            payload: br#"{"hook_event_name":"Stop","fullyIdle":true}"#.to_vec(),
        };
        mgr.on_hook_event(&reg, live_sid, &stop_ok);
        assert!(!mgr.runtime.turn_running(live_sid));
        assert!(
            !mgr.store
                .get_memory(&bot.id)
                .unwrap()
                .contains("Secret fact"),
            "owner-forgotten fact must NOT be restored by system:heal"
        );
        assert!(
            mgr.store
                .get_bot(&bot.id)
                .unwrap()
                .unwrap()
                .first_run_completed,
            "clean UserPromptSubmit -> Stop must mark first_run_completed"
        );

        // D-08: SendBotMail sender spoofing denied for bot sessions.
        let spoof = mgr.handle_rpc_for_peer(
            &reg,
            Some(live_sid),
            false,
            BotRpcRequest::SendBotMail {
                from: "owner".to_owned(),
                to_bot: bot.id.as_str().to_owned(),
                subject: "Spoof".to_owned(),
                body: "No".to_owned(),
                thread_id: None,
            },
        );
        assert!(matches!(spoof, BotRpcResponse::Error(ref m) if m.contains("spoof")));

        // D-30: Generic non-quota Antigravity Stop error must NOT record QuotaExceeded refusal.
        assert_eq!(
            classify_turn_error_refusal("agy", "network timeout connecting to backend"),
            None
        );
        assert_eq!(
            classify_turn_error_refusal("agy", "RESOURCE_EXHAUSTED (code 429): quota reached")
                .map(|r| r.code),
            Some(BotRefusalCode::QuotaExceeded)
        );

        // D-13(c): StartSuggestion on paused bot must NOT dismiss the suggestion.
        mgr.store
            .update_bot(
                UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        let sugg = krill_proto::bots::BotSuggestion {
            id: "sugg-keep-1".to_owned(),
            bot_id: bot.id.clone(),
            title: "Check deploy".to_owned(),
            why: "Pending PR".to_owned(),
            ask: "Review it".to_owned(),
            link: None,
            source: None,
            dismissed: false,
            created_at_ms: 2_000,
        };
        mgr.store.save_suggestions(&bot.id, &[sugg]).unwrap();
        let start_sugg = mgr.handle_rpc(
            &reg,
            BotRpcRequest::StartSuggestion {
                bot_id: bot.id.clone(),
                suggestion_id: "sugg-keep-1".to_owned(),
            },
        );
        assert!(matches!(start_sugg, BotRpcResponse::SessionRefused(_)));
        let remaining = look_around::list_suggestions(&mgr.store, Some(&bot.id), false).unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "failed StartSuggestion must keep suggestion active"
        );

        // D-02: DeleteBot removes live session bindings, cron sessions, offers, and 0-member groups.
        let solo_grp = mgr
            .store
            .create_group("Solo Group", vec![bot.id.clone()], String::new(), 3_000)
            .unwrap();
        let _ = mgr
            .groups
            .prepare_message_dispatch(
                &mgr.store,
                &solo_grp.id,
                None,
                "owner",
                "hi",
                Some(BotGroupReplyMode::All),
                3_010,
            )
            .unwrap();
        lock(&mgr.active_cron_sessions).insert((bot.id.clone(), "cron-1".to_owned()), live_sid);
        let del = mgr.handle_rpc(
            &reg,
            BotRpcRequest::DeleteBot {
                bot_id: bot.id.clone(),
                delete_home: true,
            },
        );
        assert!(matches!(del, BotRpcResponse::Deleted { .. }));
        assert!(!mgr.runtime.is_bot_session(live_sid));
        assert!(lock(&mgr.active_cron_sessions).is_empty());
        assert!(
            mgr.store.list_groups().unwrap().is_empty(),
            "0-member zombie group must be pruned when its last bot is deleted"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn bot_security_mcp_and_item_qualification_regressions() {
        let state = temp_state("mb04-05-06-07-09-34-38");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let mk_bot = |name: &str| {
            mgr.store
                .create_bot(
                    CreateBotParams {
                        name: name.to_owned(),
                        agent_id: "claude".to_owned(),
                        description: String::new(),
                        emoji: None,
                        avatar: None,
                        model: None,
                        effort: Some("max".to_owned()),
                        permission_mode: None,
                        workspace: None,
                        template_id: None,
                        initial_soul: None,
                        can_orchestrate_bots: None,
                    },
                    1_000,
                )
                .unwrap()
        };
        let bot_a = mk_bot("Bot Alpha");
        let bot_b = mk_bot("Bot Beta");

        let sid_a = SessionId(9101);
        lock(mgr.runtime.sessions_for_test()).insert(
            sid_a,
            runtime::BotSessionBinding {
                bot_id: bot_a.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 1,
                label: "alpha".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );

        let handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        let ctx_a = tool_relay::BuiltinMcpCallContext {
            bot_id: bot_a.id.clone(),
            session_id: Some(sid_a),
            link: None,
        };

        // MB-04: bot cannot post to a group it isn't a member of, nor with empty sender.
        let group_b_only = mgr
            .store
            .create_group("Beta Only", vec![bot_b.id.clone()], String::new(), 1_100)
            .unwrap();
        let group_both = mgr
            .store
            .create_group(
                "Shared",
                vec![bot_a.id.clone(), bot_b.id.clone()],
                String::new(),
                1_110,
            )
            .unwrap();
        let resp_nonmember = mgr.handle_rpc_for_peer(
            &reg,
            Some(sid_a),
            false,
            BotRpcRequest::SendGroupMessage {
                group_id: group_b_only.id.clone(),
                thread_id: None,
                sender: bot_a.id.as_str().to_owned(),
                text: "intrude".to_owned(),
                reply_mode: None,
            },
        );
        assert!(
            matches!(resp_nonmember, BotRpcResponse::Error(ref e) if e.contains("not a member"))
        );
        let resp_empty_sender = mgr.handle_rpc_for_peer(
            &reg,
            Some(sid_a),
            false,
            BotRpcRequest::SendGroupMessage {
                group_id: group_both.id.clone(),
                thread_id: None,
                sender: String::new(),
                text: "spoof owner".to_owned(),
                reply_mode: None,
            },
        );
        assert!(
            matches!(resp_empty_sender, BotRpcResponse::Error(ref e) if e.contains("cannot be empty"))
        );
        let mcp_nonmember = handler
            .call_tool(
                &ctx_a,
                "group_send",
                &json!({ "group_id": group_b_only.id, "text": "intrude" }),
            )
            .unwrap_err();
        assert!(mcp_nonmember.contains("not a member"), "{mcp_nonmember}");

        // MB-05: MCP `reply` rejects cross-bot link_id WITHOUT initializing lazy ConnectorManager.
        let link_b = mgr
            .store
            .lookup_or_create_link(
                &bot_b.id,
                krill_proto::bots::ExternalSource::Telegram,
                None,
                "tg-chat-b",
                None,
                krill_proto::bots::ActsFor::Owner,
                1_200,
            )
            .unwrap();
        let reply_err = handler
            .call_tool(
                &ctx_a,
                "reply",
                &json!({ "link_id": link_b.id, "text": "cross-bot" }),
            )
            .unwrap_err();
        assert!(reply_err.contains("does not belong to bot"), "{reply_err}");
        assert!(
            mgr.connectors.get().is_none(),
            "rejected MCP reply must not wake lazy ConnectorManager"
        );

        // MB-06: MCP `access_list` must redact access request approval tokens.
        let req = match mgr
            .store
            .check_or_request_access(
                &bot_a.id,
                krill_proto::bots::ExternalSource::Telegram,
                "ext-user-1",
                "Stranger",
                "chat-1",
                1_300,
            )
            .unwrap()
        {
            connectors::AccessDecision::Pending(req) => req,
            other => panic!("expected pending access request, got {other:?}"),
        };
        assert!(!req.token.is_empty());
        let access_json = handler
            .call_tool(&ctx_a, "access_list", &json!({}))
            .unwrap();
        assert!(
            !access_json.contains(&req.token),
            "access_list leaked raw token: {access_json}"
        );

        // MB-07: MCP `ask_owner` with >200B CJK question safely clamps UTF-8 title without failing.
        let long_korean_q = "한국어질문입니다".repeat(25); // 600 bytes
        let ask_res = handler
            .call_tool(
                &ctx_a,
                "ask_owner",
                &json!({ "question": long_korean_q, "options": ["네", "아니오"] }),
            )
            .unwrap();
        let asked_item: krill_proto::bots::BotItem = serde_json::from_str(&ask_res).unwrap();
        assert!(asked_item.title.len() <= krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES);
        assert_eq!(asked_item.status, BotItemStatus::NeedsYou);

        // MB-09: `needs-you` accepted (with 2+ options); bare bot `needs-you` and unrecognized status error cleanly.
        let bare_err = handler
            .call_tool(
                &ctx_a,
                "items_create",
                &json!({ "title": "Bare status", "status": "needs-you" }),
            )
            .unwrap_err();
        assert!(bare_err.contains("needs_you requires"), "{bare_err}");

        let created_json = handler
            .call_tool(
                &ctx_a,
                "items_create",
                &json!({
                    "title": "Hyphen status",
                    "status": "needs-you",
                    "ask": "Proceed?",
                    "options": ["Yes", "No"]
                }),
            )
            .unwrap();
        let created_item: krill_proto::bots::BotItem = serde_json::from_str(&created_json).unwrap();
        assert_eq!(created_item.status, BotItemStatus::NeedsYou);
        let bad_status_err = handler
            .call_tool(
                &ctx_a,
                "items_create",
                &json!({ "title": "Typo status", "status": "in_progress" }),
            )
            .unwrap_err();
        assert!(
            bad_status_err.contains("invalid 'status'"),
            "{bad_status_err}"
        );
        let bad_upd_err = handler
            .call_tool(
                &ctx_a,
                "items_update",
                &json!({ "item_id": created_item.uid, "status": "blocked" }),
            )
            .unwrap_err();
        assert!(bad_upd_err.contains("invalid 'status'"), "{bad_upd_err}");

        // MB-34: Bot-scoped bare "#1" / "1" resolves caller's own item even when another bot also has #1.
        let b_item1 = mgr
            .items
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot_b.id.clone(),
                    title: "Beta item 1".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Planned),
                    links: Vec::new(),
                    waiting_reason: None,
                },
                &BotItemActor::Owner { device: None },
                1_400,
            )
            .unwrap();
        assert_eq!(b_item1.number, 1);
        let upd_bare = handler
            .call_tool(
                &ctx_a,
                "items_update",
                &json!({ "item_id": "#1", "comment": "Self update via bare #1" }),
            )
            .unwrap();
        let upd_item: krill_proto::bots::BotItem = serde_json::from_str(&upd_bare).unwrap();
        assert_eq!(upd_item.owner_bot_id, bot_a.id);
        assert_eq!(upd_item.number, 1);
        // Cross-bot qualified ID still rejected.
        let cross_item_err = handler
            .call_tool(
                &ctx_a,
                "items_update",
                &json!({ "item_id": format!("{}#1", bot_b.id.as_str()), "comment": "nope" }),
            )
            .unwrap_err();
        assert!(
            cross_item_err.contains("owned by another bot"),
            "{cross_item_err}"
        );

        // MB-38: Switching provider from claude (effort="max") to agy with model="gemini-4-carbon"
        // and effort=Unchanged must NOT fold the previous provider's stale "max" effort.
        let switched = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot_a.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: Some("agy".to_owned()),
                model: FieldPatch::Set("gemini-4-carbon".to_owned()),
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        );
        if let BotRpcResponse::Bot(updated_bot) = switched {
            assert_ne!(
                updated_bot.effort.as_deref(),
                Some("max"),
                "stale claude effort must not carry into agy fold"
            );
        }

        // R2M-23: Verify UpdateBot on existing `agy` bot with effort="high" and model=Set("gemini-4-argon-low")
        // + effort=Unchanged passes None (not stale prev_bot.effort) to `antigravity_listed_family_selection`.
        let listed = vec![krill_proto::agent::AgyListedModel {
            id: "gemini-4-argon".to_owned(),
            efforts: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
        }];
        let model_patch = "gemini-4-argon-low";
        let req_effort = if krill_proto::agent::strip_agy_effort_suffix(model_patch)
            .1
            .is_some()
        {
            None
        } else {
            Some("high")
        };
        assert_eq!(
            krill_proto::agent::antigravity_listed_family_selection(
                model_patch,
                req_effort,
                &listed
            ),
            Some(("gemini-4-argon".to_owned(), "low".to_owned()))
        );

        // R2M-11: DeleteBot cancels pending MCP/Google OAuth listeners cleanly and shutdown cancels all.
        let del_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::DeleteBot {
                bot_id: bot_b.id.clone(),
                delete_home: true,
            },
        );
        assert!(matches!(del_resp, BotRpcResponse::Deleted { .. }));

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn s1_07_10_shared_secrets_and_forget_actor() {
        use krill_proto::bots::CreateBotParams;

        let state =
            std::env::temp_dir().join(format!("krill-bots-swarm-s1-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let create_params = |name: &str| CreateBotParams {
            name: name.to_owned(),
            agent_id: "claude".to_owned(),
            description: String::new(),
            emoji: None,
            avatar: None,
            model: None,
            effort: None,
            permission_mode: None,
            workspace: None,
            template_id: None,
            initial_soul: None,
            can_orchestrate_bots: None,
        };
        let bot_a = mgr.store.create_bot(create_params("Alpha"), 1_000).unwrap();
        let bot_b = mgr.store.create_bot(create_params("Beta"), 1_001).unwrap();

        // S1-07: DeleteBot must NOT wipe a shared secret_ref still referenced by another bot.
        mgr.secrets
            .set_ref("shared:org-token", Zeroizing::new("secret-val".to_owned()))
            .unwrap();
        let mut slack_cfg = BotConnectorConfig::default();
        slack_cfg.slack.bot_token_secret_ref = Some("shared:org-token".to_owned());
        mgr.store
            .set_connector_config(&bot_a.id, slack_cfg.clone(), 1_010)
            .unwrap();
        mgr.store
            .set_connector_config(&bot_b.id, slack_cfg, 1_011)
            .unwrap();

        // S1-10: ForgetMemoryFact from a bot session records `bot:<id>`, not `"owner"`.
        mgr.store
            .append_memory_fact_line(
                &bot_b.id,
                "Release target is v0.3.26",
                Some("2026-11-24"),
                None,
            )
            .unwrap();
        let beta_sid = SessionId(777);
        lock(mgr.runtime.sessions_for_test()).insert(
            beta_sid,
            crate::bots::runtime::BotSessionBinding {
                bot_id: bot_b.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(
                    &mgr.store.get_memory(&bot_b.id).unwrap(),
                ),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 0,
                label: "Beta".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_020,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        let forget_res = mgr.handle_rpc_for_peer(
            &reg,
            Some(beta_sid),
            false,
            BotRpcRequest::ForgetMemoryFact {
                bot_id: bot_b.id.clone(),
                fact: "Release target is v0.3.26".to_owned(),
            },
        );
        assert!(matches!(
            forget_res,
            BotRpcResponse::MemoryUpdated {
                removed_count: 1,
                ..
            }
        ));
        let hist = mgr.store.get_memory_history(&bot_b.id, Some(10)).unwrap();
        let forget_entry = hist
            .iter()
            .find(|e| e.action == "forget")
            .expect("forget history");
        assert_eq!(forget_entry.actor, format!("bot:{}", bot_b.id.as_str()));

        // Now delete bot_a and confirm bot_b's shared secret survives.
        let del = mgr.handle_rpc(
            &reg,
            BotRpcRequest::DeleteBot {
                bot_id: bot_a.id.clone(),
                delete_home: true,
            },
        );
        assert!(matches!(del, BotRpcResponse::Deleted { .. }));
        assert_eq!(
            mgr.secrets
                .get_ref("shared:org-token")
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("secret-val"),
            "shared secret referenced by remaining bot must survive DeleteBot"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn with_capabilities_preserves_waiting_for_modern_clients_and_downgrades_legacy() {
        let state = temp_state("wait-caps");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Cap Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };

        let item = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: bot.id.clone(),
                title: "Wait for CI".to_owned(),
                description: None,
                done_means: None,
                status: Some(BotItemStatus::Waiting),
                links: Vec::new(),
                waiting_reason: Some("CI on PR #42".to_owned()),
            })),
        ) {
            BotRpcResponse::Item(i) => *i,
            other => panic!("expected Item, got {other:?}"),
        };
        assert_eq!(item.status, BotItemStatus::Waiting);
        assert_eq!(item.waiting_reason.as_deref(), Some("CI on PR #42"));

        // Legacy client (empty capability list) sees Working without waiting metadata.
        let legacy = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: Vec::new(),
                request: Box::new(BotRpcRequest::ListItems {
                    bot_id: Some(bot.id.clone()),
                    include_closed: false,
                }),
            },
        );
        let BotRpcResponse::Items(legacy_items) = legacy else {
            panic!("expected Items");
        };
        assert_eq!(legacy_items.len(), 1);
        assert_eq!(legacy_items[0].status, BotItemStatus::Working);
        assert_eq!(legacy_items[0].waiting_reason, None);
        assert_eq!(legacy_items[0].waiting_since_ms, None);

        // Modern Desktop/CLI client advertising bots.item-waiting.v1 sees Waiting intact.
        let desktop_caps: Vec<String> = krill_proto::bots::DESKTOP_BOT_CAPABILITIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let modern = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: desktop_caps,
                request: Box::new(BotRpcRequest::ListItems {
                    bot_id: Some(bot.id),
                    include_closed: false,
                }),
            },
        );
        let BotRpcResponse::Items(modern_items) = modern else {
            panic!("expected Items");
        };
        assert_eq!(modern_items.len(), 1);
        assert_eq!(modern_items[0].status, BotItemStatus::Waiting);
        assert_eq!(
            modern_items[0].waiting_reason.as_deref(),
            Some("CI on PR #42")
        );
        assert!(modern_items[0].waiting_since_ms.is_some());

        // Nested WithCapabilities is rejected cleanly without recursing into dispatch_rpc (CORE-05).
        let nested = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: Vec::new(),
                request: Box::new(BotRpcRequest::WithCapabilities {
                    capabilities: Vec::new(),
                    request: Box::new(BotRpcRequest::ListBots),
                }),
            },
        );
        assert!(
            matches!(nested, BotRpcResponse::Error(_)),
            "nested WithCapabilities must be rejected"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn delete_bot_runs_downstream_cleanup_even_when_delete_home_fails() {
        let state = std::env::temp_dir().join(format!("krill-core10-del-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, None));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let bot = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "SymlinkHomeBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };

        // Seed a secret, an item, and a tool-relay registration for this bot.
        mgr.secrets
            .set_secret(
                &bot.id,
                "api_key",
                zeroize::Zeroizing::new("secret-val".to_owned()),
            )
            .unwrap();
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "Clean me up".to_owned(),
                    description: None,
                    done_means: None,
                    status: None,
                    links: Vec::new(),
                    waiting_reason: None,
                })),
            ),
            BotRpcResponse::Item(_)
        ));

        // Replace bot home directory with a symlink so `delete_home` fails cleanly.
        let home = mgr.store.bot_home(&bot);
        let outside = state.join("outside-target");
        fs::create_dir_all(&outside).unwrap();
        fs::remove_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(&outside, &home).unwrap();

        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::DeleteBot {
                bot_id: bot.id.clone(),
                delete_home: true,
            },
        );
        assert!(
            matches!(resp, BotRpcResponse::Error(ref msg) if msg.contains("symlink")),
            "expected symlink delete_home error, got {resp:?}"
        );

        // Downstream cleanup MUST have still removed the bot's secrets and items!
        assert!(
            !mgr.secrets.has_secret(&bot.id, "api_key").unwrap(),
            "bot secrets must be cleaned up even if delete_home fails"
        );
        assert!(
            mgr.items
                .list_items(Some(&bot.id), None, true, true, 10_000)
                .unwrap()
                .is_empty(),
            "bot items must be cleaned up even if delete_home fails"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn create_bot_default_permission_inherits_agent_setting_and_rejects_unsupported_effort() {
        let state = std::env::temp_dir().join(format!("krill-bots-v040-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("agents.toml"), "permission = \"manual\"\n").unwrap();
        let reg = Arc::new(Registry::new(None, Some(state.as_path())));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        // BOT-02: `permission_mode: None` ("Same as chats") must resolve to default agent permission
        // (Manual), never silently escalating to Permission::Yolo.
        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "SafeBot".to_owned(),
                description: String::new(),
                agent_id: "claude".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        );
        let BotRpcResponse::Bot(bot) = resp else {
            panic!("expected BotRpcResponse::Bot, got {resp:?}");
        };
        assert_eq!(
            bot.permission_mode,
            krill_proto::agent::Permission::Manual,
            "permission_mode: None must NOT escalate to Yolo"
        );

        // BOT-11: unsupported effort for `opencode` / `cursor` must be rejected by daemon validation.
        let bad = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "BadEffortBot".to_owned(),
                description: String::new(),
                agent_id: "opencode".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: Some("high".to_owned()),
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        );
        assert!(
            matches!(bad, BotRpcResponse::Error(_)),
            "opencode with effort=high must fail validation, got {bad:?}"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn send_group_message_slash_clear_clears_thread_instead_of_posting_literal() {
        let state = temp_state("group-send-clear");
        let reg = Arc::new(Registry::new(None, Some(state.as_path())));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Reviewer".to_owned(),
                description: String::new(),
                agent_id: "claude".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected BotRpcResponse::Bot");
        };
        let BotRpcResponse::Group(group) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateGroup {
                name: "Team".to_owned(),
                bot_ids: vec![bot.id.clone()],
                description: String::new(),
            },
        ) else {
            panic!("expected BotRpcResponse::Group");
        };

        let posted = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendGroupMessage {
                group_id: group.id.clone(),
                thread_id: None,
                sender: "owner".to_owned(),
                text: "Hello before clear".to_owned(),
                reply_mode: Some(krill_proto::bots::BotGroupReplyMode::Mentions),
            },
        );
        let BotRpcResponse::GroupMessagePosted { message, .. } = posted else {
            panic!("expected GroupMessagePosted, got {posted:?}");
        };
        let old_tid = message.thread_id;

        // Owner sending `/clear` (case-insensitive, trimmed) via SendGroupMessage clears the thread.
        let cleared = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendGroupMessage {
                group_id: group.id.clone(),
                thread_id: Some(old_tid.clone()),
                sender: "owner".to_owned(),
                text: "  /CLEAR  ".to_owned(),
                reply_mode: None,
            },
        );
        let BotRpcResponse::GroupRoom(room) = cleared else {
            panic!("expected GroupRoom on /clear, got {cleared:?}");
        };
        assert_ne!(room.active_thread_id.as_deref(), Some(old_tid.as_str()));
        assert!(room.messages.is_empty());

        // Old thread must NOT contain a literal "/clear" message.
        let old_view = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ReadGroup {
                group_id: group.id.clone(),
                thread_id: Some(old_tid),
                limit: Some(20),
            },
        );
        let BotRpcResponse::GroupView(view) = old_view else {
            panic!("expected GroupView, got {old_view:?}");
        };
        assert!(
            !view
                .messages
                .iter()
                .any(|m| m.body.trim().eq_ignore_ascii_case("/clear")),
            "literal /clear must not be posted: {:?}",
            view.messages
        );

        // SendGroupMessageWithAudience also intercepts `/clear` for owner callers.
        let prev_tid = room.active_thread_id.clone();
        let cleared_aud = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendGroupMessageWithAudience {
                group_id: group.id.clone(),
                thread_id: prev_tid.clone(),
                sender: "owner".to_owned(),
                text: "/clear".to_owned(),
                audience: krill_proto::bots::BotGroupReplyAudience::Mentions,
            },
        );
        let BotRpcResponse::GroupRoom(room2) = cleared_aud else {
            panic!(
                "expected GroupRoom on SendGroupMessageWithAudience /clear, got {cleared_aud:?}"
            );
        };
        assert_ne!(room2.active_thread_id, prev_tid);
        assert!(room2.messages.is_empty());

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn daemon2_and_daemon11_send_bot_chat_prompt_auth_and_unified_cleanup() {
        let state = std::env::temp_dir().join(format!("daemon211-bots-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(krill_proto::bots::CreateBotParams {
                name: "Ops Bot".to_owned(),
                agent_id: "cursor".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let sid = SessionId(950);
        let _term = reg
            .insert_dummy_session_for_test(sid, state.clone())
            .unwrap();
        {
            lock(mgr.runtime.sessions_for_test()).insert(
                sid,
                crate::bots::runtime::BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: Some("link-950".to_owned()),
                    kind: BotSessionKind::Home,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: std::process::id(),
                    label: "Ops Bot".to_owned(),
                    label_source: crate::bots::runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: bot.created_at_ms + 10,
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }
        // DAEMON-2: Bot sessions themselves are denied calling SendBotChatPrompt (owner-only).
        let denied = mgr.handle_rpc_for_peer(
            &reg,
            Some(sid),
            false,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: sid,
                prompt: "spoofed".to_owned(),
            },
        );
        assert!(
            matches!(denied, BotRpcResponse::Error(ref e) if e.contains("owner-only")),
            "bot session peer must be denied SendBotChatPrompt: {denied:?}"
        );

        // DAEMON-11: Seed external link, active cron entry, and daemon chat log on a dormant bot
        // session, then stop via StopBotSession and verify unified cleanup clears ALL of them.
        let sid_stop = SessionId(951);
        {
            lock(mgr.runtime.sessions_for_test()).insert(
                sid_stop,
                crate::bots::runtime::BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Home,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 0,
                    label: "Ops Bot Dormant".to_owned(),
                    label_source: crate::bots::runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: bot.created_at_ms + 20,
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }
        let group = mgr
            .store
            .create_group("Cleanup Group", vec![bot.id.clone()], String::new(), 1_050)
            .unwrap();
        let thread = mgr
            .groups
            .new_thread(&mgr.store, &group.id, None, 1_060)
            .unwrap();
        mgr.groups
            .record_turn_started_seq(&group.id, &thread.thread_id, &bot, sid_stop, Some(1), 1_070)
            .unwrap();
        assert!(
            mgr.groups
                .read_group_room(&mgr.store, &group.id, Some(&thread.thread_id), None, None)
                .unwrap()
                .messages
                .iter()
                .any(|m| m.in_progress)
        );
        let link = mgr
            .store
            .lookup_or_create_link(
                &bot.id,
                ExternalSource::Slack,
                Some("T950"),
                "C950",
                Some("ts950"),
                ActsFor::Owner,
                1_000,
            )
            .unwrap();
        mgr.store
            .bind_link_session(&link.id, sid_stop, 1_100)
            .unwrap();
        assert_eq!(
            mgr.store.get_link(&link.id).unwrap().unwrap().session_id,
            Some(sid_stop)
        );
        lock(&mgr.active_cron_sessions).insert((bot.id.clone(), "daily".to_owned()), sid_stop);
        chat_log::record_turn_if_non_vault(
            Some(&state.join("bots")),
            "cursor",
            sid_stop,
            "user",
            "log entry before stop",
            1_200,
        );
        assert!(chat_log::log_path(&state, sid_stop).exists());

        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::StopBotSession {
                bot_id: bot.id.clone(),
                session_id: sid_stop,
            },
        );
        assert_eq!(resp, BotRpcResponse::Ok);
        assert!(!mgr.runtime.is_bot_session(sid_stop));
        assert_eq!(
            mgr.store.get_link(&link.id).unwrap().unwrap().session_id,
            None,
            "StopBotSession must unbind external conversation links"
        );
        assert!(
            !lock(&mgr.active_cron_sessions)
                .values()
                .any(|&s| s == sid_stop),
            "StopBotSession must clear active_cron_sessions"
        );
        assert!(
            !chat_log::log_path(&state, sid_stop).exists(),
            "StopBotSession must remove daemon chat log"
        );
        assert!(
            mgr.groups
                .read_group_room(&mgr.store, &group.id, Some(&thread.thread_id), None, None)
                .unwrap()
                .messages
                .iter()
                .all(|m| !m.in_progress),
            "StopBotSession must clean up GroupCoordinator active turns"
        );

        // Also verify ResetBotChat and RetryBotKickoff run unified cleanup across links, cron,
        // chat_log, and GroupCoordinator active turns.
        for (idx, use_retry_kickoff) in [(SessionId(952), false), (SessionId(953), true)] {
            {
                lock(mgr.runtime.sessions_for_test()).insert(
                    idx,
                    crate::bots::runtime::BotSessionBinding {
                        bot_id: bot.id.clone(),
                        link_id: None,
                        kind: BotSessionKind::Home,
                        memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                        chat_offset: 0,
                        explicit_reply_posted: false,
                        launch_token: None,
                        pid: 0,
                        label: "Ops Bot Reset".to_owned(),
                        label_source: crate::bots::runtime::BotChatLabelSource::Default,
                        first_prompt: None,
                        created_at_ms: bot.created_at_ms + 30 + idx.0,
                        owner_turn_pending: false,
                        last_prompt: None,
                        status_message_id: None,
                        rate_limit_pause: None,
                    },
                );
            }
            mgr.store.bind_link_session(&link.id, idx, 1_300).unwrap();
            lock(&mgr.active_cron_sessions).insert((bot.id.clone(), "daily".to_owned()), idx);
            mgr.groups
                .record_turn_started_seq(&group.id, &thread.thread_id, &bot, idx, Some(2), 1_310)
                .unwrap();
            chat_log::record_turn_if_non_vault(
                Some(&state.join("bots")),
                "cursor",
                idx,
                "user",
                "log before reset/retry",
                1_320,
            );
            assert!(chat_log::log_path(&state, idx).exists());
            if use_retry_kickoff {
                // Even if replacement spawn fails (no holder in unit test), RetryBotKickoff MUST
                // clean up every stopped session returned by reset_chat.
                let retry_resp = mgr.handle_rpc(
                    &reg,
                    BotRpcRequest::RetryBotKickoff {
                        bot_id: bot.id.clone(),
                    },
                );
                assert!(
                    matches!(
                        retry_resp,
                        BotRpcResponse::Error(_)
                            | BotRpcResponse::SessionRefused(_)
                            | BotRpcResponse::SessionStarted { .. }
                    ),
                    "unexpected RetryBotKickoff response: {retry_resp:?}"
                );
            } else {
                let reset_resp = mgr.handle_rpc(
                    &reg,
                    BotRpcRequest::ResetBotChat {
                        bot_id: bot.id.clone(),
                        session_id: Some(idx),
                    },
                );
                assert_eq!(reset_resp, BotRpcResponse::Ok);
            }
            assert!(!mgr.runtime.is_bot_session(idx));
            assert_eq!(
                mgr.store.get_link(&link.id).unwrap().unwrap().session_id,
                None
            );
            assert!(!lock(&mgr.active_cron_sessions).values().any(|&s| s == idx));
            assert!(!chat_log::log_path(&state, idx).exists());
            assert!(
                mgr.groups
                    .read_group_room(&mgr.store, &group.id, Some(&thread.thread_id), None, None)
                    .unwrap()
                    .messages
                    .iter()
                    .all(|m| !m.in_progress)
            );
        }

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn rename_and_regenerate_bot_chat_title_rpc_and_owner_only_guard() {
        let state =
            std::env::temp_dir().join(format!("krill-bot-title-rpc-guard-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(krill_proto::bots::CreateBotParams {
                name: "GuardBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("CreateBot should succeed");
        };

        let home_sid = SessionId(960);
        let chat_sid = SessionId(961);
        {
            let mut sessions = lock(mgr.runtime.sessions_for_test());
            sessions.insert(
                home_sid,
                crate::bots::runtime::BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Home,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 1,
                    label: bot.name.clone(),
                    label_source: crate::bots::runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: bot.created_at_ms.saturating_add(1),
                    owner_turn_pending: false,
                    last_prompt: Some("home msg".to_owned()),
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
            sessions.insert(
                chat_sid,
                crate::bots::runtime::BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Chat,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 2,
                    label: bot.name.clone(),
                    label_source: crate::bots::runtime::BotChatLabelSource::Default,
                    first_prompt: Some("원래 첫 질문입니다".to_owned()),
                    created_at_ms: bot.created_at_ms.saturating_add(2),
                    owner_turn_pending: false,
                    last_prompt: Some("원래 첫 질문입니다".to_owned()),
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }

        // Bot-session peer is denied both RenameBotChat and RegenerateBotChatTitle (owner-only).
        let denied_rename = mgr.handle_rpc_for_peer(
            &reg,
            Some(home_sid),
            false,
            BotRpcRequest::RenameBotChat {
                bot_id: bot.id.clone(),
                session_id: chat_sid,
                title: "Hijack".to_owned(),
            },
        );
        assert!(
            matches!(denied_rename, BotRpcResponse::Error(_)),
            "bot session peer must be denied RenameBotChat: {denied_rename:?}"
        );
        let denied_regen = mgr.handle_rpc_for_peer(
            &reg,
            Some(home_sid),
            false,
            BotRpcRequest::RegenerateBotChatTitle {
                bot_id: bot.id.clone(),
                session_id: chat_sid,
            },
        );
        assert!(
            matches!(denied_regen, BotRpcResponse::Error(_)),
            "bot session peer must be denied RegenerateBotChatTitle: {denied_regen:?}"
        );

        // Observer peer is denied both write RPCs.
        let obs_rename = mgr.handle_rpc_for_peer(
            &reg,
            None,
            true,
            BotRpcRequest::RenameBotChat {
                bot_id: bot.id.clone(),
                session_id: chat_sid,
                title: "Observer".to_owned(),
            },
        );
        assert!(matches!(obs_rename, BotRpcResponse::Error(_)));

        // Owner can rename non-home chat and regenerate title.
        assert_eq!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::RenameBotChat {
                    bot_id: bot.id.clone(),
                    session_id: chat_sid,
                    title: "  수동 채팅 이름  ".to_owned(),
                },
            ),
            BotRpcResponse::Text("수동 채팅 이름".to_owned())
        );
        assert_eq!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::RegenerateBotChatTitle {
                    bot_id: bot.id.clone(),
                    session_id: chat_sid,
                },
            ),
            BotRpcResponse::Text("원래 첫 질문입니다".to_owned())
        );

        // Home Chat rejects both RPCs cleanly.
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::RenameBotChat {
                    bot_id: bot.id.clone(),
                    session_id: home_sid,
                    title: "Nope".to_owned(),
                },
            ),
            BotRpcResponse::Error(ref msg) if msg.contains("Home Chat")
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::RegenerateBotChatTitle {
                    bot_id: bot.id.clone(),
                    session_id: home_sid,
                },
            ),
            BotRpcResponse::Error(ref msg) if msg.contains("Home Chat")
        ));

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn daemon1_schedule_running_is_false_and_run_schedule_evicts_exited_agent_session() {
        use std::io::Read as _;

        let state =
            std::env::temp_dir().join(format!("krill-daemon1-cron-exited-{}", std::process::id()));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = mgr
            .store()
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Cron Guard".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let sched = krill_proto::bots::BotScheduleConfig {
            id: "sched-hourly".to_owned(),
            name: "Hourly".to_owned(),
            cron: "0 * * * *".to_owned(),
            prompt: "echo cron-check".to_owned(),
            enabled: true,
            timezone: None,
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        };

        let sid = SessionId(981);
        let mut peer = reg
            .insert_dummy_session_for_test(sid, state.clone())
            .unwrap();
        peer.set_nonblocking(true).unwrap();
        reg.set_agent_state_for_test(sid, krill_proto::control::AgentState::Exited);
        {
            lock(mgr.runtime.sessions_for_test()).insert(
                sid,
                runtime::BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Schedule,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: std::process::id(),
                    label: "Cron Guard".to_owned(),
                    label_source: runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: 1_010,
                    owner_turn_pending: true,
                    last_prompt: Some("old cron".to_owned()),
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }
        let key = (bot.id.clone(), sched.id.clone());
        lock(&mgr.active_cron_sessions).insert(key.clone(), sid);

        // Even with owner_turn_pending == true, an exited agent in a live shell must NOT report running.
        assert!(
            !mgr.schedule_running(&reg, &bot.id, &sched.id),
            "schedule_running must return false when the bound session's agent has exited"
        );

        // run_schedule must evict the stale active_cron_sessions entry and write zero bytes to its PTY.
        let run_res = mgr.run_schedule(&reg, &bot.id, &sched, None);
        assert!(
            run_res.is_err(),
            "without a live holder, run_schedule should attempt a fresh spawn rather than reusing exited-agent shell"
        );
        assert!(
            !lock(&mgr.active_cron_sessions).contains_key(&key),
            "stale exited-agent session must be evicted from active_cron_sessions"
        );
        let mut buf = [0u8; 64];
        match peer.read(&mut buf) {
            Ok(0) => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            other => panic!("run_schedule wrote unexpected bytes to exited-agent PTY: {other:?}"),
        }

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn daemon6_update_bot_provider_change_clears_previous_model_and_effort() {
        let state = temp_state("daemon6-provider-switch");
        let reg = Registry::new(None, Some(&state));
        let mgr = BotsManager::new(state.clone(), Weak::new());

        let BotRpcResponse::Bot(created) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Switch Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: Some("claude-sonnet-4-5".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected created bot");
        };
        assert_eq!(created.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(created.effort.as_deref(), Some("high"));

        // Switching agent_id to `codex` without specifying model/effort must clear both.
        let BotRpcResponse::Bot(updated) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: created.id,
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: Some("codex".to_owned()),
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                look_around: None,
                memory_tidy: None,
                schedules: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("provider switch must succeed instead of failing with stale claude model");
        };
        assert_eq!(updated.agent_id, "codex");
        assert_eq!(updated.model, None);
        assert_eq!(updated.effort, None);

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn daemon12_trigger_sync_now_does_not_report_failed_source_as_synced() {
        let state = temp_state("daemon12-sync-errors");
        let reg = Registry::new(None, Some(&state));
        let mgr = BotsManager::new(state.clone(), Weak::new());

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Sync Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected created bot");
        };

        // Trigger Linear sync with no API key configured: must NOT report Linear as synced, and
        // a sync where nothing succeeded surfaces the source's error (FLOW-18).
        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::TriggerSyncNow {
                bot_id: bot.id,
                source: Some(ExternalSource::Linear),
            },
        );
        assert!(
            matches!(&resp, BotRpcResponse::Error(msg) if msg.starts_with("sync failed: Linear: ")),
            "failed sync must be reported as an error: {resp:?}"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn daemon19_and_daemon21_update_group_stops_removed_member_and_send_prompt_records_history() {
        let state = temp_state("daemon19-21");
        let reg = Registry::new(None, Some(&state));
        let mgr = BotsManager::new(state.clone(), Weak::new());

        let mk_bot = |name: &str| {
            let BotRpcResponse::Bot(b) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                    name: name.to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                })),
            ) else {
                panic!("create bot");
            };
            *b
        };
        let bot_a = mk_bot("Alpha");
        let bot_b = mk_bot("Beta");

        let BotRpcResponse::Group(group) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateGroup {
                name: "Team".to_owned(),
                bot_ids: vec![bot_a.id.clone(), bot_b.id.clone()],
                description: String::new(),
            },
        ) else {
            panic!("create group");
        };

        // Bind a live session for bot_b in this group and record an active turn.
        let sid_b = SessionId(982);
        let _peer_b = reg
            .insert_dummy_session_for_test(sid_b, state.clone())
            .unwrap();
        {
            lock(mgr.runtime.sessions_for_test()).insert(
                sid_b,
                runtime::BotSessionBinding {
                    bot_id: bot_b.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Group,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: std::process::id(),
                    label: "Beta (group)".to_owned(),
                    label_source: runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: 1_500,
                    owner_turn_pending: true,
                    last_prompt: Some("hi".to_owned()),
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }
        // Also test DAEMON-21: SendBotChatPrompt records into session-prompts.json.
        let sid_a = SessionId(983);
        let mut peer_a = reg
            .insert_dummy_session_for_test(sid_a, state.clone())
            .unwrap();
        peer_a
            .set_read_timeout(Some(std::time::Duration::from_millis(50)))
            .ok();
        {
            lock(mgr.runtime.sessions_for_test()).insert(
                sid_a,
                runtime::BotSessionBinding {
                    bot_id: bot_a.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Home,
                    memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: std::process::id(),
                    label: "Alpha".to_owned(),
                    label_source: runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: 1_500,
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }
        let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let reader = std::thread::spawn(move || {
            use std::io::Read as _;
            let mut buf = [0u8; 128];
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                if matches!(peer_a.read(&mut buf), Ok(0)) {
                    break;
                }
            }
        });
        let send_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot_a.id.clone(),
                session_id: sid_a,
                prompt: "Record this bot chat prompt".to_owned(),
            },
        );
        stop_flag.store(true, std::sync::atomic::Ordering::Relaxed);
        reader.join().ok();
        assert!(matches!(send_resp, BotRpcResponse::Ok), "{send_resp:?}");
        let histories = krill_proto::git::load_session_prompt_histories(&state);
        assert!(
            histories.get(&sid_a).is_some_and(|h| h
                .turns
                .iter()
                .any(|t| t.text.contains("Record this bot chat prompt"))),
            "SendBotChatPrompt must persist prompt history in session-prompts.json"
        );

        // Remove bot_b from group: active turn + placeholder cleared.
        let plan = mgr
            .groups
            .prepare_message_dispatch(
                &mgr.store,
                &group.id,
                None,
                "owner",
                "ping @Beta",
                None,
                2_000,
            )
            .unwrap();
        mgr.groups
            .record_turn_started_seq(
                &group.id,
                &plan.thread.thread_id,
                &bot_b,
                sid_b,
                Some(1),
                2_001,
            )
            .unwrap();
        let BotRpcResponse::Group(updated_group) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateGroup {
                group_id: group.id.clone(),
                name: None,
                description: None,
                bot_ids: Some(vec![bot_a.id.clone()]),
            },
        ) else {
            panic!("update group");
        };
        assert_eq!(updated_group.bot_ids, vec![bot_a.id]);
        let room = mgr
            .groups
            .read_group_room(
                &mgr.store,
                &group.id,
                Some(&plan.thread.thread_id),
                None,
                None,
            )
            .unwrap();
        assert!(
            room.active_turns.is_empty(),
            "removed group member must have no lingering active_turns: {:?}",
            room.active_turns
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn recent_chats_rpc_and_mcp_ask_advice_end_to_end() {
        let state = std::env::temp_dir().join(format!(
            "krill-bots-ctx-advice-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "ContextAdvisor".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let home_sid = SessionId(810);
        let peer_sid = SessionId(811);
        let _p1 = reg
            .insert_mock_live_session_for_test(home_sid, state.clone())
            .unwrap();
        let _p2 = reg
            .insert_mock_live_session_for_test(peer_sid, state.clone())
            .unwrap();
        let now = now_ms();
        {
            let mut sessions = crate::session::lock(mgr.runtime.sessions_for_test());
            for (sid, label, kind) in [
                (home_sid, "Home".to_owned(), BotSessionKind::Home),
                (
                    peer_sid,
                    "Release checklist".to_owned(),
                    BotSessionKind::Chat,
                ),
            ] {
                sessions.insert(
                    sid,
                    runtime::BotSessionBinding {
                        bot_id: bot.id.clone(),
                        link_id: None,
                        kind,
                        memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                        chat_offset: 0,
                        explicit_reply_posted: false,
                        launch_token: None,
                        pid: std::process::id(),
                        label,
                        label_source: crate::bots::runtime::BotChatLabelSource::User,
                        first_prompt: None,
                        created_at_ms: now,
                        owner_turn_pending: false,
                        last_prompt: None,
                        status_message_id: None,
                        rate_limit_pause: None,
                    },
                );
            }
        }

        // Bot session peer is authorized to call ListBotRecentChats (read-only) and excludes self.
        let resp = mgr.handle_rpc_for_peer(
            &reg,
            Some(home_sid),
            false,
            BotRpcRequest::ListBotRecentChats {
                bot_id: bot.id.clone(),
                exclude_session_id: Some(home_sid),
            },
        );
        let BotRpcResponse::BotRecentChats(chats) = resp else {
            panic!("expected BotRecentChats, got {resp:?}");
        };
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].session_id, peer_sid);
        assert_eq!(chats[0].title, "Release checklist");

        // MCP ask_owner attaches advice when ask fails lint, and omits it when clean.
        let handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        let ctx = tool_relay::BuiltinMcpCallContext {
            bot_id: bot.id.clone(),
            session_id: Some(home_sid),
            link: None,
        };
        // P3 hard validation rejects optionless ask_owner from bot; no_question advice fires with valid options.
        let bare_ask_err = handler
            .call_tool(
                &ctx,
                "ask_owner",
                &json!({
                    "title": "Decision",
                    "question": "Choose one: A) Staging B) Prod?"
                }),
            )
            .unwrap_err();
        assert!(
            bare_ask_err.contains("needs_you requires"),
            "{bare_ask_err}"
        );

        let bad_ask = handler
            .call_tool(
                &ctx,
                "ask_owner",
                &json!({
                    "title": "Decision",
                    "question": "Pick deployment target now",
                    "options": ["Staging", "Prod"]
                }),
            )
            .unwrap();
        let bad_val: Value = serde_json::from_str(&bad_ask).unwrap();
        assert_eq!(bad_val["advice"]["code"], "no_question");

        let good_ask = handler
            .call_tool(
                &ctx,
                "ask_owner",
                &json!({
                    "title": "Clean decision",
                    "question": "Deploy staging now?",
                    "options": ["Yes", "No"]
                }),
            )
            .unwrap();
        let good_val: Value = serde_json::from_str(&good_ask).unwrap();
        assert!(good_val.get("advice").is_none());

        // MCP items_update with ask triggers advice too.
        let uid = good_val["uid"].as_str().unwrap().to_owned();
        let bad_upd = handler
            .call_tool(
                &ctx,
                "items_update",
                &json!({
                    "item_id": uid,
                    "ask": "Review commit a1b2c3d4e5f6?",
                    "options": ["Approve", "Revert"]
                }),
            )
            .unwrap();
        let bad_upd_val: Value = serde_json::from_str(&bad_upd).unwrap();
        assert_eq!(bad_upd_val["advice"]["code"], "jargon");

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn list_bot_recent_chats_rpc_denies_cross_bot_reads_and_hides_external_group() {
        let state = std::env::temp_dir().join(format!(
            "krill-bots-recent-h4-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let mk_bot = |name: &str| {
            let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                    name: name.to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                })),
            ) else {
                panic!("expected Bot");
            };
            bot
        };
        let bot_a = mk_bot("AlphaBot");
        let bot_b = mk_bot("BetaBot");

        let home_a = SessionId(830);
        let chat_a = SessionId(831);
        let ext_a = SessionId(832);
        let group_a = SessionId(833);
        let group_keyed_chat_a = SessionId(836);
        let home_b = SessionId(834);
        let chat_b = SessionId(835);
        let mut peers = Vec::new();
        for sid in [
            home_a,
            chat_a,
            ext_a,
            group_a,
            group_keyed_chat_a,
            home_b,
            chat_b,
        ] {
            peers.push(
                reg.insert_mock_live_session_for_test(sid, state.clone())
                    .unwrap(),
            );
        }

        let now = now_ms();
        {
            let mut sessions = crate::session::lock(mgr.runtime.sessions_for_test());
            let mut mk = |sid: SessionId,
                          bot_id: &BotId,
                          label: &str,
                          kind: BotSessionKind,
                          link_id: Option<&str>| {
                sessions.insert(
                    sid,
                    runtime::BotSessionBinding {
                        bot_id: bot_id.clone(),
                        link_id: link_id.map(ToOwned::to_owned),
                        kind,
                        memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                        chat_offset: 0,
                        explicit_reply_posted: false,
                        launch_token: None,
                        pid: std::process::id(),
                        label: label.to_owned(),
                        label_source: crate::bots::runtime::BotChatLabelSource::User,
                        first_prompt: None,
                        created_at_ms: now,
                        owner_turn_pending: false,
                        last_prompt: None,
                        status_message_id: None,
                        rate_limit_pause: None,
                    },
                );
            };
            mk(home_a, &bot_a.id, "Alpha Home", BotSessionKind::Home, None);
            mk(
                chat_a,
                &bot_a.id,
                "Alpha Private",
                BotSessionKind::Chat,
                None,
            );
            mk(
                ext_a,
                &bot_a.id,
                "Alpha Slack",
                BotSessionKind::External,
                Some("slack:T1:C1:1.0"),
            );
            mk(
                group_a,
                &bot_a.id,
                "Alpha Group",
                BotSessionKind::Group,
                None,
            );
            mk(
                group_keyed_chat_a,
                &bot_a.id,
                "Alpha Group-Keyed Chat",
                BotSessionKind::Chat,
                None,
            );
            mk(home_b, &bot_b.id, "Beta Home", BotSessionKind::Home, None);
            mk(chat_b, &bot_b.id, "Beta Secret", BotSessionKind::Chat, None);
        }
        mgr.runtime
            .set_group_key_for_test(group_keyed_chat_a, "grp-1", "thr-1");

        // Bot A's Home session reading its own recent chats succeeds and excludes External/Group sessions.
        let own_resp = mgr.handle_rpc_for_peer(
            &reg,
            Some(home_a),
            false,
            BotRpcRequest::ListBotRecentChats {
                bot_id: bot_a.id.clone(),
                exclude_session_id: Some(home_a),
            },
        );
        let BotRpcResponse::BotRecentChats(own_chats) = own_resp else {
            panic!("expected BotRecentChats for own Home session, got {own_resp:?}");
        };
        assert_eq!(own_chats.len(), 1);
        assert_eq!(own_chats[0].session_id, chat_a);

        // Bot A's owner-private Chat session reading its own recent chats also succeeds.
        let chat_resp = mgr.handle_rpc_for_peer(
            &reg,
            Some(chat_a),
            false,
            BotRpcRequest::ListBotRecentChats {
                bot_id: bot_a.id.clone(),
                exclude_session_id: Some(chat_a),
            },
        );
        let BotRpcResponse::BotRecentChats(chat_recent) = chat_resp else {
            panic!("expected BotRecentChats for own Chat session, got {chat_resp:?}");
        };
        assert_eq!(chat_recent.len(), 1);
        assert_eq!(chat_recent[0].session_id, home_a);

        // External, Group, and group-keyed sessions of Bot A MUST NOT read Bot A's recent chats.
        for non_private_sid in [ext_a, group_a, group_keyed_chat_a] {
            let denied = mgr.handle_rpc_for_peer(
                &reg,
                Some(non_private_sid),
                false,
                BotRpcRequest::ListBotRecentChats {
                    bot_id: bot_a.id.clone(),
                    exclude_session_id: None,
                },
            );
            match denied {
                BotRpcResponse::Error(msg) => {
                    assert!(
                        msg.contains("permission denied"),
                        "expected permission denied for non-owner-private session, got: {msg}"
                    );
                }
                other => {
                    panic!(
                        "expected permission denied for external/group ListBotRecentChats, got {other:?}"
                    )
                }
            }
        }

        // Bot A attempting to read Bot B's recent chats MUST be denied.
        let cross_resp = mgr.handle_rpc_for_peer(
            &reg,
            Some(home_a),
            false,
            BotRpcRequest::ListBotRecentChats {
                bot_id: bot_b.id.clone(),
                exclude_session_id: None,
            },
        );
        match cross_resp {
            BotRpcResponse::Error(msg) => {
                assert!(
                    msg.contains("permission denied"),
                    "expected permission denied error, got: {msg}"
                );
            }
            other => panic!("expected permission denied for cross-bot read, got {other:?}"),
        }

        // Owner RPC (peer_session = None) can still inspect Bot B's recent chats.
        let owner_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ListBotRecentChats {
                bot_id: bot_b.id.clone(),
                exclude_session_id: Some(home_b),
            },
        );
        let BotRpcResponse::BotRecentChats(b_chats) = owner_resp else {
            panic!("expected owner BotRecentChats for Bot B, got {owner_resp:?}");
        };
        assert_eq!(b_chats.len(), 1);
        assert_eq!(b_chats[0].session_id, chat_b);

        drop(peers);
        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn validate_reply_files_enforces_allowed_roots_and_denies_store_secrets_and_symlinks() {
        let suffix = format!("{}-{}", std::process::id(), now_ms());
        let state = std::env::temp_dir().join(format!("krill-reply-files-state-{suffix}"));
        let workspace = std::env::temp_dir().join(format!("krill-reply-files-ws-{suffix}"));
        let tmp_outside = std::env::temp_dir().join(format!("krill-reply-files-tmp-{suffix}.txt"));
        fs::remove_dir_all(&state).ok();
        fs::remove_dir_all(&workspace).ok();
        fs::remove_file(&tmp_outside).ok();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::write(&tmp_outside, b"temp attachment").unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let bot_a = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "ReplyGuardA".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: Some(workspace.to_string_lossy().into_owned()),
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bot_b = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "ReplyGuardB".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_100,
            )
            .unwrap();
        let link_a = mgr
            .store()
            .lookup_or_create_link(
                &bot_a.id,
                ExternalSource::Telegram,
                None,
                "chat-guard-1",
                None,
                ActsFor::Owner,
                1_200,
            )
            .unwrap();

        let own_file = mgr.store().bot_home(&bot_a).join("report.txt");
        let ws_file = workspace.join("artifact.txt");
        let sibling_file = mgr.store().bot_home(&bot_b).join("private.txt");
        let secret_file = mgr.store().root().join("secrets.enc");
        fs::write(&own_file, b"own").unwrap();
        fs::write(&ws_file, b"workspace").unwrap();
        fs::write(&sibling_file, b"sibling").unwrap();
        fs::write(&secret_file, b"encrypted-secret").unwrap();

        // Allowed: bot's own home, configured workspace, and temp_dir outside store.root().
        assert!(
            validate_reply_files(
                mgr.store(),
                &bot_a.id,
                &[
                    own_file.to_string_lossy().into_owned(),
                    ws_file.to_string_lossy().into_owned(),
                    tmp_outside.to_string_lossy().into_owned(),
                ],
            )
            .is_ok()
        );

        // Denied: empty path, directory, store secrets, bots.json, sibling bot home, and arbitrary repo file.
        assert!(validate_reply_files(mgr.store(), &bot_a.id, &[String::new()]).is_err());
        assert!(
            validate_reply_files(
                mgr.store(),
                &bot_a.id,
                &[mgr.store().bot_home(&bot_a).to_string_lossy().into_owned()],
            )
            .is_err()
        );
        assert!(
            validate_reply_files(
                mgr.store(),
                &bot_a.id,
                &[secret_file.to_string_lossy().into_owned()],
            )
            .is_err()
        );
        assert!(
            validate_reply_files(
                mgr.store(),
                &bot_a.id,
                &[mgr
                    .store()
                    .root()
                    .join("bots.json")
                    .to_string_lossy()
                    .into_owned()],
            )
            .is_err()
        );
        assert!(
            validate_reply_files(
                mgr.store(),
                &bot_a.id,
                &[sibling_file.to_string_lossy().into_owned()],
            )
            .is_err()
        );
        let outside_repo_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(
            validate_reply_files(
                mgr.store(),
                &bot_a.id,
                &[outside_repo_file.to_string_lossy().into_owned()],
            )
            .is_err()
        );

        #[cfg(unix)]
        {
            let link_to_secret = mgr.store().bot_home(&bot_a).join("leak-secret.txt");
            std::os::unix::fs::symlink(&secret_file, &link_to_secret).unwrap();
            assert!(
                validate_reply_files(
                    mgr.store(),
                    &bot_a.id,
                    &[link_to_secret.to_string_lossy().into_owned()],
                )
                .is_err()
            );

            let link_dir_to_sibling = mgr.store().bot_home(&bot_a).join("sibling-dir");
            std::os::unix::fs::symlink(mgr.store().bot_home(&bot_b), &link_dir_to_sibling).unwrap();
            assert!(
                validate_reply_files(
                    mgr.store(),
                    &bot_a.id,
                    &[link_dir_to_sibling
                        .join("private.txt")
                        .to_string_lossy()
                        .into_owned()],
                )
                .is_err()
            );
        }

        // End-to-end PostBotReply rejects disallowed attachment BEFORE starting ConnectorManager.
        let rpc_res = mgr.handle_rpc(
            &reg,
            BotRpcRequest::PostBotReply {
                bot_id: bot_a.id.clone(),
                link_id: Some(link_a.id),
                text: "exfil".to_owned(),
                files: vec![secret_file.to_string_lossy().into_owned()],
                reaction: None,
            },
        );
        assert!(matches!(rpc_res, BotRpcResponse::Error(_)), "{rpc_res:?}");
        assert!(
            mgr.connectors.get().is_none(),
            "disallowed attachment must fail before lazy ConnectorManager starts"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
        fs::remove_dir_all(&workspace).ok();
        fs::remove_file(&tmp_outside).ok();
    }

    #[test]
    fn run_schedule_now_respects_in_flight_schedules_and_releases_guard() {
        let state = std::env::temp_dir().join(format!(
            "krill-sched-inflight-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "SchedRaceBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let sched = krill_proto::bots::BotScheduleConfig {
            id: "sched-race".to_owned(),
            name: "Race Check".to_owned(),
            cron: "0 * * * *".to_owned(),
            prompt: "echo race".to_owned(),
            enabled: true,
            timezone: None,
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        };
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: Some(true),
                first_run_completed: None,
                notifications: None,
                schedules: Some(vec![sched.clone()]),
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected updated bot");
        };

        let key = (bot.id.clone(), sched.id.clone());
        assert!(!mgr.schedule_running(&reg, &bot.id, &sched.id));

        // While a cron tick (or concurrent RunScheduleNow) holds the in-flight slot,
        // schedule_running reports true and RunScheduleNow rejects cleanly without clearing the slot.
        lock(&mgr.in_flight_schedules).insert(key.clone());
        assert!(mgr.schedule_running(&reg, &bot.id, &sched.id));
        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::RunScheduleNow {
                bot_id: bot.id.clone(),
                schedule_id: sched.id.clone(),
            },
        ) {
            BotRpcResponse::Error(msg) => {
                assert!(msg.contains("already running"), "unexpected error: {msg}");
            }
            other => panic!("expected already-running error, got {other:?}"),
        }
        assert!(
            lock(&mgr.in_flight_schedules).contains(&key),
            "rejected RunScheduleNow must not remove another caller's in-flight entry"
        );

        // Once released, RunScheduleNow acquires the guard, hits bot_paused refusal, and drops the guard.
        lock(&mgr.in_flight_schedules).remove(&key);
        assert!(!mgr.schedule_running(&reg, &bot.id, &sched.id));
        let refused = mgr.handle_rpc(
            &reg,
            BotRpcRequest::RunScheduleNow {
                bot_id: bot.id.clone(),
                schedule_id: sched.id.clone(),
            },
        );
        assert!(
            matches!(refused, BotRpcResponse::SessionRefused(_)),
            "expected SessionRefused for paused bot, got {refused:?}"
        );
        assert!(
            !lock(&mgr.in_flight_schedules).contains(&key),
            "in_flight_schedules guard must be released when RunScheduleNow returns an error"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn update_bot_workspace_trims_clears_and_rejects_control_chars() {
        let suffix = std::process::id();
        let state = std::env::temp_dir().join(format!("krill-bot-linked-proj-{suffix}"));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "LinkedProj".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected created bot");
        };
        assert_eq!(bot.workspace, None);

        // Set workspace with surrounding spaces -> trimmed and persisted.
        let make_update = |ws: FieldPatch<String>| {
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: ws,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            }))
        };

        let BotRpcResponse::Bot(linked) = mgr.handle_rpc(
            &reg,
            make_update(FieldPatch::Set("  /tmp/yuntalk  ".to_owned())),
        ) else {
            panic!("expected linked bot");
        };
        assert_eq!(linked.workspace.as_deref(), Some("/tmp/yuntalk"));

        // Control characters in workspace path are rejected cleanly.
        let bad = mgr.handle_rpc(
            &reg,
            make_update(FieldPatch::Set("/tmp/bad\npath".to_owned())),
        );
        assert!(
            matches!(bad, BotRpcResponse::Error(_)),
            "expected error for control char path, got {bad:?}"
        );

        // Blank string normalizes to None (unlinked).
        let BotRpcResponse::Bot(blank) =
            mgr.handle_rpc(&reg, make_update(FieldPatch::Set("   ".to_owned())))
        else {
            panic!("expected unlinked bot");
        };
        assert_eq!(blank.workspace, None);

        // Set again then explicitly Clear.
        let BotRpcResponse::Bot(relinked) =
            mgr.handle_rpc(&reg, make_update(FieldPatch::Set("/tmp/krill".to_owned())))
        else {
            panic!("expected relinked bot");
        };
        assert_eq!(relinked.workspace.as_deref(), Some("/tmp/krill"));

        let BotRpcResponse::Bot(cleared) = mgr.handle_rpc(&reg, make_update(FieldPatch::Clear))
        else {
            panic!("expected cleared bot");
        };
        assert_eq!(cleared.workspace, None);

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn validate_reply_files_blocks_sibling_state_dir_secrets_and_canonicalizes_relative_bot_home_paths()
     {
        let suffix = format!("{}-{}", std::process::id(), now_ms());
        let parent_root = std::env::temp_dir().join(format!("krill-reply-state-parent-{suffix}"));
        let state = parent_root.join(".krill-state");
        fs::remove_dir_all(&parent_root).ok();
        fs::create_dir_all(state.join("claude-settings/other")).unwrap();
        fs::write(state.join("store.key"), b"master-store-key").unwrap();
        fs::write(state.join("mobile-gateway.json"), b"{\"secret\":true}").unwrap();
        fs::write(
            state.join("claude-settings/other/token"),
            b"other-bot-token",
        )
        .unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        // Even when `bot.workspace` is an ancestor of `<state_dir>` (e.g. `$HOME`) AND
        // `<state_dir>` sits under `std::env::temp_dir()`, sibling `<state_dir>` secrets must fail.
        let bot = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "StateGuardBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: Some(parent_root.to_string_lossy().into_owned()),
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        for forbidden in [
            state.join("store.key"),
            state.join("mobile-gateway.json"),
            state.join("claude-settings/other/token"),
        ] {
            let res = validate_reply_files(
                mgr.store(),
                &bot.id,
                &[forbidden.to_string_lossy().into_owned()],
            );
            assert!(
                res.is_err(),
                "expected state_dir secret {} to be blocked even with ancestor workspace, got {res:?}",
                forbidden.display()
            );
        }

        // Relative path inside `bot_home` resolves relative to `bot_home` and returns canonical path.
        let bot_home = mgr.store().bot_home(&bot);
        fs::create_dir_all(bot_home.join("out")).unwrap();
        let rel_target = bot_home.join("out/summary.txt");
        fs::write(&rel_target, b"hello from bot home").unwrap();
        let expected_canon = krill_proto::os::canonicalize(&rel_target)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let resolved =
            validate_reply_files(mgr.store(), &bot.id, &["out/summary.txt".to_owned()]).unwrap();
        assert_eq!(resolved, vec![expected_canon]);

        // Sibling workspace file outside `<state_dir>` remains allowed.
        let safe_ws_file = parent_root.join("project-notes.txt");
        fs::write(&safe_ws_file, b"public notes").unwrap();
        let ws_resolved = validate_reply_files(
            mgr.store(),
            &bot.id,
            &[safe_ws_file.to_string_lossy().into_owned()],
        )
        .unwrap();
        assert_eq!(ws_resolved.len(), 1);

        // Built-in MCP `memory_update` refreshes `runtime` memory snapshot immediately.
        let sid = SessionId(991);
        lock(mgr.runtime.sessions_for_test()).insert(
            sid,
            runtime::BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture("# Memory\n"),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 1,
                label: "Home".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        let handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        let next_mem = "# Memory\n\n- 2026-12-08 Added fact via MCP\n";
        handler
            .call_tool(
                &BuiltinMcpCallContext {
                    bot_id: bot.id.clone(),
                    session_id: Some(sid),
                    link: None,
                },
                "memory_update",
                &json!({ "content": next_mem }),
            )
            .unwrap();
        let snap = &lock(mgr.runtime.sessions_for_test())[&sid].memory_snapshot;
        assert!(
            snap.content().contains("Added fact via MCP"),
            "MCP memory_update must refresh runtime MemorySnapshot: {:?}",
            snap.content()
        );

        mgr.shutdown();
        fs::remove_dir_all(&parent_root).ok();
    }

    #[test]
    #[cfg(unix)]
    fn send_bot_chat_prompt_returns_session_started_when_auto_resuming_exited_session() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::os::unix::net::UnixStream;

        let suffix = format!("{}-{}", std::process::id(), now_ms());
        let state = std::env::temp_dir().join(format!("krill-send-bot-resume-{suffix}"));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(state.join("agent-launches")).unwrap();

        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&state)));
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || reg_reader.run_holder(link_for_reader));

        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "ResumePromptBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        let old_sid = SessionId(740);
        let _old_peer = reg
            .insert_mock_live_session_for_test(old_sid, state.clone())
            .unwrap();
        reg.set_agent_state_for_test(old_sid, krill_proto::control::AgentState::Exited);
        fs::write(
            state.join(format!("agent-launches/{}.json", old_sid.0)),
            serde_json::json!({
                "profile": "claude",
                "permission": "yolo",
                "session_id": "conv-bot-740",
                "cwd": mgr.store().bot_home(&bot).to_string_lossy().as_bytes(),
                "hibernation_blocked": false,
                "launched_at": 1_700_000_000_u64
            })
            .to_string(),
        )
        .unwrap();
        lock(mgr.runtime.sessions_for_test()).insert(
            old_sid,
            runtime::BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 111,
                label: "ResumePromptBot".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );

        let expected_pid = 42_424_u32;
        let holder_worker = std::thread::spawn(move || {
            let pkt_spawn = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn {
                req: req_spawn,
                id: new_id,
                ..
            } = ToHolder::decode(pkt_spawn.frame()).unwrap()
            else {
                panic!("expected Spawn for auto-resumed bot session");
            };
            let (master, peer) = UnixStream::pair().unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req: req_spawn,
                        id: new_id,
                        pid: expected_pid,
                    }
                    .encode()
                    .unwrap(),
                    &[master.as_fd()],
                )
                .unwrap();

            let pkt_term = holder_link.recv().unwrap().unwrap();
            let ToHolder::Terminate { req: req_term, .. } =
                ToHolder::decode(pkt_term.frame()).unwrap()
            else {
                panic!("expected Terminate for exited old PTY");
            };
            holder_link
                .send(&FromHolder::Done { req: req_term }.encode().unwrap(), &[])
                .unwrap();
            (new_id, master, peer)
        });

        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: old_sid,
                prompt: "Hello after agent exit".to_owned(),
            },
        );
        let (spawned_new_id, _master, _peer) = holder_worker.join().unwrap();
        match resp {
            BotRpcResponse::SessionStarted {
                bot_id: got_bot,
                session_id: got_sid,
                pid: got_pid,
            } => {
                assert_eq!(got_bot, bot.id);
                assert_eq!(got_sid, spawned_new_id);
                assert_ne!(got_sid, old_sid);
                assert_eq!(got_pid, expected_pid);
            }
            other => {
                panic!("expected SessionStarted on auto-resumed SendBotChatPrompt, got {other:?}")
            }
        }

        mgr.shutdown();
        drop(reg);
        reader_worker.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    /// FLOW-1 / FLOW-2 / FLOW-14 / FLOW-7 through the RPC surface. Tests have no holder, so wakes
    /// fail and are only logged; a paused bot refuses an answer before anything is written.
    #[test]
    fn owner_answers_and_comments_settle_needs_you_and_paused_bots_refuse_before_writing() {
        let state = temp_state("answer-wake");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Wake Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        let new_item = |title: &str| {
            let BotRpcResponse::Item(item) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: title.to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::NeedsYou),
                    links: Vec::new(),
                    waiting_reason: None,
                })),
            ) else {
                panic!("expected Item");
            };
            item
        };

        // A free answer on a NeedsYou item with no `owed` decision still settles it.
        let asked = new_item("Pick a window");
        let BotRpcResponse::Item(answered) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::AnswerBotItem {
                item_id: asked.uid.clone(),
                answer_text: Some("Tonight".to_owned()),
                option_index: None,
                decision_id: None,
                request_id: None,
            },
        ) else {
            panic!("expected Item");
        };
        assert_eq!(answered.status, BotItemStatus::Working);

        // An owner comment on NeedsYou answers it; a slug-like author that is not a bot stays an
        // owner device (FLOW-14).
        let commented = new_item("Comment answer");
        let BotRpcResponse::Item(after) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::AddItemComment {
                item_id: commented.uid.clone(),
                author: "owen".to_owned(),
                text: "Go with B".to_owned(),
            },
        ) else {
            panic!("expected Item");
        };
        assert_eq!(after.status, BotItemStatus::Working);
        let reply = after.events.iter().find(|e| e.text == "Go with B").unwrap();
        assert_eq!(
            reply.actor,
            BotItemActor::Owner {
                device: Some("owen".to_owned())
            }
        );

        // Paused bot: answers are refused before writing; comments stay plain comments.
        mgr.store
            .update_bot(
                UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        let paused_item = new_item("Paused ask");
        let before = mgr.items.get_item(&paused_item.uid).unwrap().unwrap();
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::AnswerBotItem {
                    item_id: paused_item.uid.clone(),
                    answer_text: Some("Yes".to_owned()),
                    option_index: None,
                    decision_id: None,
                    request_id: None,
                },
            ),
            BotRpcResponse::SessionRefused(_)
        ));
        assert_eq!(
            mgr.items.get_item(&paused_item.uid).unwrap().unwrap(),
            before
        );
        let BotRpcResponse::Item(plain) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::AddItemComment {
                item_id: paused_item.uid.clone(),
                author: "owner".to_owned(),
                text: "noted".to_owned(),
            },
        ) else {
            panic!("expected Item");
        };
        assert_eq!(plain.status, BotItemStatus::NeedsYou);
        assert!(!plain.events.iter().any(|e| e.text == "status -> working"));

        // FLOW-7: CreateSuggestion persists an Up Next card listed by ListSuggestions.
        let BotRpcResponse::Suggestions(created) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateSuggestion {
                bot_id: bot.id.clone(),
                title: "Bump deps".to_owned(),
                why: "3 advisories".to_owned(),
                ask: "Open a PR".to_owned(),
                link: None,
            },
        ) else {
            panic!("expected Suggestions");
        };
        assert_eq!(created.len(), 1);
        let listed = look_around::list_suggestions(&mgr.store, Some(&bot.id), false).unwrap();
        assert!(listed.iter().any(|s| s.id == created[0].id));

        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn d01_d19_d22_d24_d35_l01_daemon_bot_regressions() {
        let state = std::env::temp_dir().join(format!(
            "krill-daemon-bot-reg-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::remove_dir_all(&state).ok();
        std::fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(krill_proto::bots::CreateBotParams {
                name: "Reg Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // D-01: `.noindex`-only dir without stored agent launch metadata is NOT bot-resumable
        // and `resume_bot_session_with_prompt` must refuse instead of spawning `Program::Login`.
        let no_meta_sid = SessionId(7701);
        std::fs::create_dir_all(state.join("sessions/7701.noindex")).unwrap();
        assert!(reg.is_session_resumable(no_meta_sid));
        assert!(!reg.is_bot_session_resumable(no_meta_sid));
        assert!(
            reg.resume_bot_session_with_prompt(no_meta_sid, Some("rm -rf /tmp/nope"))
                .is_err()
        );

        // D-19: Live session of a paused bot must refuse `SendBotChatPrompt`.
        let live_sid = SessionId(7702);
        let _peer = reg
            .insert_mock_live_session_for_test(live_sid, state.clone())
            .unwrap();
        let patch_paused = |paused: bool| UpdateBotParams {
            bot_id: bot.id.clone(),
            name: None,
            description: None,
            agent_id: None,
            emoji: FieldPatch::Unchanged,
            avatar: FieldPatch::Unchanged,
            model: FieldPatch::Unchanged,
            effort: FieldPatch::Unchanged,
            permission_mode: None,
            workspace: FieldPatch::Unchanged,
            paused: Some(paused),
            first_run_completed: None,
            notifications: None,
            look_around: None,
            memory_tidy: None,
            schedules: None,
            mcp_tools: None,
            can_orchestrate_bots: None,
        };
        mgr.store.update_bot(patch_paused(true), now_ms()).unwrap();
        let paused_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: live_sid,
                prompt: "hello while paused".to_owned(),
            },
        );
        assert!(
            matches!(
                paused_resp,
                BotRpcResponse::SessionRefused(ref r)
                    if r.code == krill_proto::bots::BotRefusalCode::BotPaused
            ),
            "D-19: expected BotPaused refusal on live session, got {paused_resp:?}"
        );
        mgr.store.update_bot(patch_paused(false), now_ms()).unwrap();

        // D-22: MCP `items_create` from a group session records both `group:{gid}:{tid}` link
        // and `items.chat_id` provenance (so `rebind_chat_session` updates it).
        let grp = mgr
            .store
            .create_group("MCP Group", vec![bot.id.clone()], String::new(), now_ms())
            .unwrap();
        mgr.runtime.register_live_session_for_test(
            live_sid,
            bot.id.clone(),
            BotSessionKind::Group,
            Some((grp.id.clone(), "thr-mcp-1".to_owned())),
        );
        let handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        let created_json = handler
            .call_tool(
                &BuiltinMcpCallContext {
                    bot_id: bot.id.clone(),
                    session_id: Some(live_sid),
                    link: None,
                },
                "items_create",
                &json!({ "title": "MCP group task" }),
            )
            .expect("items_create via MCP");
        let created_val: Value = serde_json::from_str(&created_json).unwrap();
        let created_uid = created_val["uid"].as_str().unwrap().to_owned();
        let stored_item = mgr.items.get_item(&created_uid).unwrap().unwrap();
        assert!(
            stored_item
                .links
                .contains(&krill_proto::bots::BotItemLink::Dispatch(format!(
                    "group:{}:thr-mcp-1",
                    grp.id
                ))),
            "D-22: MCP items_create must attach group dispatch link: {:?}",
            stored_item.links
        );
        let rebound = mgr
            .items
            .rebind_chat_session(live_sid, SessionId(7799))
            .unwrap();
        assert_eq!(
            rebound, 1,
            "D-22: MCP items_create must record items.chat_id"
        );

        // D-24: Bare `ListItems` via `Registry::on_bot_rpc_for_peer` downgrades `Waiting` -> `Working`.
        let wait_item = mgr
            .items
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "Waiting task".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Waiting),
                    links: Vec::new(),
                    waiting_reason: Some("blocked on CI".to_owned()),
                },
                &BotItemActor::Owner {
                    device: Some("test".to_owned()),
                },
                now_ms(),
            )
            .unwrap();
        assert_eq!(wait_item.status, BotItemStatus::Waiting);
        let legacy_peer = crate::scope::Peer {
            pid: None,
            scope: crate::scope::Scope::Full,
        };
        let bare_resp = reg.on_bot_rpc_for_peer(
            &legacy_peer,
            false,
            BotRpcRequest::ListItems {
                bot_id: Some(bot.id.clone()),
                include_closed: false,
            },
        );
        let BotRpcResponse::Items(bare_items) = bare_resp else {
            panic!("expected Items, got {bare_resp:?}");
        };
        let bare_wait = bare_items.iter().find(|i| i.uid == wait_item.uid).unwrap();
        assert_eq!(
            bare_wait.status,
            BotItemStatus::Working,
            "D-24: bare ListItems from N-1 client must downgrade Waiting -> Working"
        );
        assert_eq!(bare_wait.waiting_reason, None);

        // L-01: Disconnected holder must NOT claim `cron_claimed_minute` during scheduled run.
        let sched = krill_proto::bots::BotScheduleConfig {
            id: "sched-l01".to_owned(),
            name: "Nightly".to_owned(),
            cron: "0 2 * * *".to_owned(),
            prompt: "Run nightly check".to_owned(),
            enabled: true,
            timezone: None,
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        };
        let sched_res = mgr.run_schedule_locked(&reg, &bot.id, &sched, Some(12_345));
        assert!(sched_res.is_err());
        assert!(
            mgr.scheduler_state
                .try_claim_cron_minute(&bot.id, &sched.id, 12_345)
                .unwrap(),
            "L-01: disconnected holder must not burn cron_claimed_minute"
        );

        mgr.shutdown();
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn integration_d12_d13_mcp_oauth_revocation_and_tool_relay_sync() {
        use krill_proto::bots::{BotMcpAuthKind, BotMcpToolConfig};

        let state = temp_state("int-d12-d13");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Mcp Wiring Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let tool_a = BotMcpToolConfig {
            id: "alpha".to_owned(),
            name: "Alpha MCP".to_owned(),
            endpoint_url: Some("https://mcp-alpha.example.com/rpc".to_owned()),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::BrowserOAuth,
            header_names: Vec::new(),
            secret_ref: Some("shared-oauth-secret".to_owned()),
            enabled: true,
        };
        let tool_b = BotMcpToolConfig {
            id: "beta".to_owned(),
            name: "Beta MCP".to_owned(),
            endpoint_url: Some("https://mcp-beta.example.com/rpc".to_owned()),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::BrowserOAuth,
            header_names: Vec::new(),
            secret_ref: None,
            enabled: true,
        };
        let tool_c = BotMcpToolConfig {
            id: "gamma".to_owned(),
            name: "Gamma MCP".to_owned(),
            endpoint_url: Some("https://mcp-gamma.example.com/rpc".to_owned()),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::BearerHeader,
            header_names: Vec::new(),
            secret_ref: None,
            enabled: true,
        };

        let mk_update = |tools: Vec<BotMcpToolConfig>| UpdateBotParams {
            bot_id: bot.id.clone(),
            name: None,
            description: None,
            emoji: FieldPatch::Unchanged,
            avatar: FieldPatch::Unchanged,
            agent_id: None,
            model: FieldPatch::Unchanged,
            effort: FieldPatch::Unchanged,
            permission_mode: None,
            workspace: FieldPatch::Unchanged,
            paused: None,
            first_run_completed: None,
            notifications: None,
            schedules: None,
            look_around: None,
            memory_tidy: None,
            mcp_tools: Some(tools),
            can_orchestrate_bots: None,
        };

        let BotRpcResponse::Bot(updated) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(mk_update(vec![tool_a.clone(), tool_b.clone()]))),
        ) else {
            panic!("expected updated Bot");
        };

        // Mint a live launch grant containing both `alpha` and `beta` cred IDs.
        let grant = mgr
            .tool_relay
            .prepare_launch_for_bot(&updated)
            .unwrap()
            .expect("launch grant");
        let cred_a = tool_relay::make_cred_id(&bot.id, "alpha");
        let cred_b = tool_relay::make_cred_id(&bot.id, "beta");
        let cred_c = tool_relay::make_cred_id(&bot.id, "gamma");
        assert!(
            mgr.tool_relay
                .grant_allows_cred_for_test(&grant.token, &cred_a)
        );
        assert!(
            mgr.tool_relay
                .grant_allows_cred_for_test(&grant.token, &cred_b)
        );

        // Seed OAuth bundles and custom secret for both tools.
        mgr.secrets
            .set_ref("shared-oauth-secret", Zeroizing::new("tok-a".to_owned()))
            .unwrap();
        mgr.secrets
            .set_secret(
                &bot.id,
                "mcp_oauth:alpha",
                Zeroizing::new("{\"access_token\":\"a\"}".to_owned()),
            )
            .unwrap();
        mgr.secrets
            .set_secret(
                &bot.id,
                "mcp_oauth:beta",
                Zeroizing::new("{\"access_token\":\"b\"}".to_owned()),
            )
            .unwrap();

        // D-12a: `DeleteSecret` on custom `secret_ref` revokes `alpha`'s OAuth bundle only.
        assert_eq!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::DeleteSecret {
                    secret_ref: "shared-oauth-secret".to_owned(),
                },
            ),
            BotRpcResponse::Ok
        );
        assert!(
            mgr.secrets
                .get_secret(&bot.id, "mcp_oauth:alpha")
                .unwrap()
                .is_none(),
            "D-12: DeleteSecret must revoke matching custom secret_ref OAuth bundle"
        );
        assert!(
            mgr.secrets
                .get_secret(&bot.id, "mcp_oauth:beta")
                .unwrap()
                .is_some(),
            "D-12: unrelated tool OAuth bundle must remain intact"
        );

        // D-12b + D-13: `UpdateBot` removing `beta` and adding `gamma` revokes `beta`'s OAuth
        // bundle AND syncs `tool_relay` routes + strips `beta` from the live grant.
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(mk_update(vec![tool_a, tool_c]))),
        ) else {
            panic!("expected Bot after UpdateBot");
        };
        assert!(
            mgr.secrets
                .get_secret(&bot.id, "mcp_oauth:beta")
                .unwrap()
                .is_none(),
            "D-12: UpdateBot removing an MCP tool must revoke its OAuth bundle"
        );
        let relay_status = mgr.tool_relay.status();
        assert!(
            relay_status.connected_tools.iter().any(|t| t.id == cred_a),
            "D-13: retained tool route must stay registered"
        );
        assert!(
            relay_status.connected_tools.iter().any(|t| t.id == cred_c),
            "D-13: newly added tool route must be synced by reconcile_for_bot"
        );
        assert!(
            !relay_status.connected_tools.iter().any(|t| t.id == cred_b),
            "D-13: removed tool route must be pruned by reconcile_for_bot"
        );
        assert!(
            !mgr.tool_relay
                .grant_allows_cred_for_test(&grant.token, &cred_b),
            "D-13: removed tool cred_id must be stripped from live launch grants"
        );
        assert!(
            mgr.tool_relay
                .grant_allows_cred_for_test(&grant.token, &cred_a),
            "D-13: retained tool cred_id must remain on live launch grant"
        );

        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn integration_d10_mirror_gating_and_boot_recover_preserves_status_message_id() {
        use crate::bots::connectors::router::{DeliveryTarget, PlatformSender};
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::bots::{ActsFor, MemorySnapshot, SlackConfig};
        use krill_proto::hook::{EventId, HookEvent};

        struct RecordingSender {
            source: ExternalSource,
            sent: Mutex<Vec<(DeliveryTarget, String)>>,
            edited: Mutex<Vec<(DeliveryTarget, String, String)>>,
        }

        impl RecordingSender {
            fn new(source: ExternalSource) -> Self {
                Self {
                    source,
                    sent: Mutex::new(Vec::new()),
                    edited: Mutex::new(Vec::new()),
                }
            }
        }

        impl PlatformSender for RecordingSender {
            fn source(&self) -> ExternalSource {
                self.source
            }
            fn max_chunk_chars(&self) -> usize {
                4000
            }
            fn send_message(&self, target: &DeliveryTarget, text: &str) -> io::Result<String> {
                let mut g = lock(&self.sent);
                g.push((target.clone(), text.to_owned()));
                Ok(format!("sent-{}", g.len()))
            }
            fn edit_message(
                &self,
                target: &DeliveryTarget,
                message_id: &str,
                text: &str,
            ) -> io::Result<()> {
                lock(&self.edited).push((target.clone(), message_id.to_owned(), text.to_owned()));
                Ok(())
            }
        }

        let state = temp_state("int-d10");
        fs::create_dir_all(state.join("agent-launches")).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Mirror Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // Enable Slack mirror_desktop pointing at `C_MIRROR`.
        let mut conns = bot.connectors.clone();
        conns.slack = SlackConfig {
            enabled: true,
            app_token_secret_ref: None,
            bot_token_secret_ref: None,
            allowed_channel_ids: vec!["C_MIRROR".to_owned()],
            allowed_user_ids: Vec::new(),
            mirror_desktop: true,
            acts_for: ActsFor::Owner,
        };
        mgr.store
            .set_connector_config(&bot.id, conns, now_ms())
            .unwrap();

        let slack_sender = Arc::new(RecordingSender::new(ExternalSource::Slack));
        let tg_sender = Arc::new(RecordingSender::new(ExternalSource::Telegram));
        let cm = mgr.connector_manager();
        cm.router().register_sender(
            bot.id.clone(),
            ExternalSource::Slack,
            Arc::clone(&slack_sender) as Arc<dyn PlatformSender>,
        );
        cm.router().register_sender(
            bot.id.clone(),
            ExternalSource::Telegram,
            Arc::clone(&tg_sender) as Arc<dyn PlatformSender>,
        );

        let write_transcript = |sid: SessionId, reply: &str| {
            let transcript = state.join(format!("turn-{}.jsonl", sid.0));
            let line = json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": reply }]
                }
            });
            fs::write(&transcript, format!("{line}\n")).unwrap();
            fs::write(
                state.join(format!("agent-launches/{}.json", sid.0)),
                json!({
                    "profile": "claude",
                    "permission": "yolo",
                    "session_id": format!("d10-{}", sid.0),
                    "transcript_path": transcript.to_string_lossy(),
                    "cwd": mgr.store.bot_home(&bot).to_string_lossy().as_bytes(),
                    "hibernation_blocked": false
                })
                .to_string(),
            )
            .unwrap();
        };

        let stop_event = HookEvent {
            id: EventId {
                unix_ns: 1_795_000_000_000_000_000,
                pid: 2222,
            },
            ppid: 2222,
            agent: "claude".to_owned(),
            input: krill_proto::hook::Input::Complete,
            payload: br#"{"hook_event_name":"Stop"}"#.to_vec(),
        };

        // 1. Group session, Cron session, and unmatched External session MUST NOT mirror to Slack.
        let ext_link = mgr
            .store
            .lookup_or_create_link(
                &bot.id,
                ExternalSource::Telegram,
                None,
                "tg-chat-99",
                None,
                ActsFor::Owner,
                now_ms(),
            )
            .unwrap();

        let cases = [
            (
                SessionId(8101),
                BotSessionKind::Group,
                None,
                Some(("grp-1", "thr-1")),
                "Group secret reply",
            ),
            (
                SessionId(8102),
                BotSessionKind::Schedule,
                None,
                None,
                "Cron background reply",
            ),
            (
                SessionId(8103),
                BotSessionKind::External,
                Some(ext_link.id.clone()),
                None,
                "External unmatched reply",
            ),
        ];
        for (sid, kind, link_id, gkey, text) in cases {
            write_transcript(sid, text);
            lock(mgr.runtime.sessions_for_test()).insert(
                sid,
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id,
                    kind,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 2222,
                    label: "NonMirror".to_owned(),
                    label_source: runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: 1_000,
                    owner_turn_pending: true,
                    last_prompt: Some("prompt".to_owned()),
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
            if let Some((gid, tid)) = gkey {
                mgr.runtime.set_group_key_for_test(sid, gid, tid);
            }
            mgr.runtime.set_turn_meta_for_test(sid, 1, Some(1), None);
            mgr.on_hook_event(&reg, sid, &stop_event);
        }
        assert!(
            lock(&slack_sender.sent).is_empty(),
            "D-10: group/cron/external turns must NEVER mirror into Slack desktop channel, got {:?}",
            lock(&slack_sender.sent)
        );

        // 2. Desktop `Home` session (link_id = None, group_key = None) MUST mirror to Slack `C_MIRROR`.
        let home_sid = SessionId(8104);
        write_transcript(home_sid, "Desktop home summary");
        lock(mgr.runtime.sessions_for_test()).insert(
            home_sid,
            BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 2222,
                label: "Home".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: true,
                last_prompt: Some("prompt".to_owned()),
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        mgr.runtime
            .set_turn_meta_for_test(home_sid, 1, Some(1), None);
        mgr.on_hook_event(&reg, home_sid, &stop_event);
        {
            let sent = lock(&slack_sender.sent);
            assert_eq!(sent.len(), 1, "D-10: desktop Home turn must mirror once");
            assert_eq!(sent[0].0.channel_id, "C_MIRROR");
            assert!(sent[0].1.contains("Desktop home summary"));
        }

        // 3. D-10 boot_recover: surviving live `owner_turn_pending` external turn rehydrates BOTH
        // active_turns AND persisted `status_message_id` via `ensure_active_turn_seq_with_status`.
        let live_ext_sid = SessionId(8105);
        let _peer = reg
            .insert_mock_live_session_for_test(live_ext_sid, state.clone())
            .unwrap();
        reg.set_agent_state_for_test(live_ext_sid, krill_proto::control::AgentState::Working);
        write_transcript(live_ext_sid, "Recovered Telegram reply");
        lock(mgr.runtime.sessions_for_test()).insert(
            live_ext_sid,
            BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: Some(ext_link.id.clone()),
                kind: BotSessionKind::External,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 2222,
                label: "Telegram".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: bot.created_at_ms,
                owner_turn_pending: true,
                last_prompt: Some("continue".to_owned()),
                status_message_id: Some("tg-status-77".to_owned()),
                rate_limit_pause: None,
            },
        );
        mgr.runtime
            .set_turn_meta_for_test(live_ext_sid, 7, Some(7), None);
        mgr.runtime.persist_bindings_for_test();

        // Simulate fresh daemon `BotsManager` booting against the same state dir + live Registry.
        let mgr2 = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let cm2 = mgr2.connector_manager();
        let tg_sender2 = Arc::new(RecordingSender::new(ExternalSource::Telegram));
        let slack_sender2 = Arc::new(RecordingSender::new(ExternalSource::Slack));
        cm2.router().register_sender(
            bot.id.clone(),
            ExternalSource::Telegram,
            Arc::clone(&tg_sender2) as Arc<dyn PlatformSender>,
        );
        cm2.router().register_sender(
            bot.id.clone(),
            ExternalSource::Slack,
            Arc::clone(&slack_sender2) as Arc<dyn PlatformSender>,
        );
        mgr2.connectors_boot_reconciled
            .store(true, Ordering::Release);
        mgr2.boot_recover(&reg);

        assert_eq!(
            cm2.status_message_id_for_seq(&bot.id, live_ext_sid, Some(7))
                .as_deref(),
            Some("tg-status-77"),
            "D-10: boot_recover must preserve persisted status_message_id in ConversationRouter"
        );

        // Activity on the recovered turn must edit the persisted Telegram status message in place.
        let tool_event = HookEvent {
            id: EventId {
                unix_ns: 1_795_000_000_000_000_002,
                pid: 2222,
            },
            ppid: 2222,
            agent: "claude".to_owned(),
            input: krill_proto::hook::Input::Complete,
            payload: br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#.to_vec(),
        };
        mgr2.on_hook_event(&reg, live_ext_sid, &tool_event);
        {
            let edited = lock(&tg_sender2.edited);
            assert_eq!(
                edited.len(),
                1,
                "D-10: activity on recovered turn must edit persisted Telegram status message"
            );
            assert_eq!(edited[0].0.channel_id, "tg-chat-99");
            assert_eq!(edited[0].1, "tg-status-77");
        }

        // When the surviving turn finishes, it must deliver back to Telegram and NOT leak to
        // Slack desktop mirror.
        mgr2.on_hook_event(&reg, live_ext_sid, &stop_event);
        {
            let sent = lock(&tg_sender2.sent);
            assert_eq!(
                sent.len(),
                1,
                "D-10: recovered turn completion must deliver back to originating Telegram chat"
            );
            assert_eq!(sent[0].0.channel_id, "tg-chat-99");
            assert!(sent[0].1.contains("Recovered Telegram reply"));
            assert!(
                lock(&slack_sender2.sent).is_empty(),
                "D-10: recovered external turn must never mirror to Slack desktop"
            );
        }

        mgr2.shutdown();
        mgr.shutdown();
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn integration_d25_d28_d29_d31_connector_bridge_lifecycle_and_wiring() {
        use crate::bots::connectors::router::{DeliveryTarget, PlatformSender, TurnFailureKind};
        use crate::bots::runtime::{BotSessionBinding, FailedTurnState};
        use krill_proto::bots::{ActsFor, MemorySnapshot, TelegramConfig};
        use krill_proto::hook::{EventId, HookEvent};
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        struct StatusSender {
            source: ExternalSource,
            next_id: std::sync::atomic::AtomicUsize,
        }

        impl PlatformSender for StatusSender {
            fn source(&self) -> ExternalSource {
                self.source
            }
            fn max_chunk_chars(&self) -> usize {
                4000
            }
            fn send_message(&self, _target: &DeliveryTarget, _text: &str) -> io::Result<String> {
                let n = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
                Ok(format!("live-status-{n}"))
            }
            fn edit_message(
                &self,
                _target: &DeliveryTarget,
                _message_id: &str,
                _text: &str,
            ) -> io::Result<()> {
                Ok(())
            }
        }

        let state = temp_state("int-d25-d28-d29-d31");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));

        let create_bot = |name: &str| {
            let BotRpcResponse::Bot(b) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                    name: name.to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                })),
            ) else {
                panic!("expected Bot");
            };
            *b
        };
        let bot_a = create_bot("Conn Alpha");
        let bot_b = create_bot("Conn Beta");

        // --- D-28: DeleteBot prunes persisted Telegram offset even while `self.connectors` is None ---
        let state_file = mgr.store.root().join("connectors-state.json");
        fs::write(
            &state_file,
            json!({
                "telegram_offsets": {
                    bot_a.id.as_str(): { "identity": "sha256:aaaa", "offset": 42 },
                    bot_b.id.as_str(): { "identity": "sha256:bbbb", "offset": 99 }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert!(
            mgr.connectors.get().is_none(),
            "D-28 precondition: connectors must remain uninitialized before DeleteBot"
        );
        let BotRpcResponse::Deleted { bot_id: deleted_id } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::DeleteBot {
                bot_id: bot_b.id.clone(),
                delete_home: true,
            },
        ) else {
            panic!("expected Deleted");
        };
        assert_eq!(deleted_id, bot_b.id);
        assert!(
            mgr.connectors.get().is_none(),
            "D-28: DeleteBot must not lazily initialize ConnectorManager"
        );
        let parsed_state: Value =
            serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
        assert!(
            parsed_state["telegram_offsets"]
                .get(bot_b.id.as_str())
                .is_none(),
            "D-28: deleted bot Telegram offset must be pruned from connectors-state.json"
        );
        assert_eq!(
            parsed_state["telegram_offsets"][bot_a.id.as_str()]["offset"],
            json!(42),
            "D-28: surviving bot Telegram offset must remain untouched"
        );

        // --- D-29: DaemonConnectorBridge::list_links -> store.list_links & participated seeding ---
        let link_a = mgr
            .store
            .lookup_or_create_link(
                &bot_a.id,
                ExternalSource::Slack,
                Some("T_WS1"),
                "C_CHAN1",
                Some("1700.001"),
                ActsFor::Owner,
                now_ms(),
            )
            .unwrap();
        let bot_c = create_bot("Conn Gamma");
        let _link_c = mgr
            .store
            .lookup_or_create_link(
                &bot_c.id,
                ExternalSource::Discord,
                Some("G_1"),
                "D_CHAN2",
                Some("D_THR2"),
                ActsFor::Owner,
                now_ms(),
            )
            .unwrap();

        let bridge = DaemonConnectorBridge {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        };
        assert_eq!(bridge.list_links(None).unwrap().len(), 2);
        let only_a = bridge.list_links(Some(&bot_a.id)).unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].id, link_a.id);

        // Set up local mock Telegram HTTP server for D-25 worker respawn check.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mock_addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let srv_stop = Arc::new(AtomicBool::new(false));
        let srv_stop_bg = Arc::clone(&srv_stop);
        let srv = std::thread::spawn(move || {
            while !srv_stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_millis(200)))
                            .ok();
                        let mut buf = [0_u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let body = if req.contains("getMe") {
                            r#"{"ok":true,"result":{"id":1,"is_bot":true,"username":"mock_bot"}}"#
                        } else {
                            r#"{"ok":true,"result":[]}"#
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        stream.write_all(resp.as_bytes()).ok();
                        stream.flush().ok();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let mut conns_a = bot_a.connectors.clone();
        conns_a.telegram = TelegramConfig {
            enabled: true,
            secret_ref: None,
            allowed_chat_ids: Vec::new(),
            allowed_user_ids: Vec::new(),
            acts_for: ActsFor::Owner,
        };
        let bot_a = mgr
            .store
            .set_connector_config(&bot_a.id, conns_a, now_ms())
            .unwrap();
        mgr.secrets
            .set_secret(
                &bot_a.id,
                "telegram",
                Zeroizing::new("12345:mock-tg".to_owned()),
            )
            .unwrap();

        let custom_bridge: Arc<dyn ConnectorBridge> = Arc::new(DaemonConnectorBridge {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(&mgr),
        });
        let cm = Arc::new(ConnectorManager::with_endpoints(
            custom_bridge,
            ConnectorEndpoints {
                telegram: format!("http://{mock_addr}"),
                ..ConnectorEndpoints::default()
            },
        ));
        mgr.runtime.attach_connectors(Arc::downgrade(&cm));
        mgr.connectors.set(Arc::clone(&cm)).ok();
        mgr.connectors_boot_reconciled
            .store(true, Ordering::Release);

        // Verify D-29 lazy participated-thread seeding through the wired DaemonConnectorBridge.
        assert!(
            cm.router().is_participated_thread(
                &bot_a.id,
                ExternalSource::Slack,
                "C_CHAN1",
                "1700.001"
            ),
            "D-29: ConversationRouter must lazily seed participated threads from DaemonConnectorBridge::list_links"
        );

        // --- D-25: reconcile_enabled_workers_for respawns finished non-fatal workers ---
        cm.insert_finished_worker_for_test(bot_a.id.clone(), ExternalSource::Telegram, false);
        assert!(!cm.has_live_worker_for_test(&bot_a.id, ExternalSource::Telegram));
        let bots_now = mgr.store.list_bots().unwrap();
        mgr.reconcile_enabled_workers_for(&bots_now);
        assert!(
            cm.has_live_worker_for_test(&bot_a.id, ExternalSource::Telegram),
            "D-25: reconcile_enabled_workers_for must respawn finished non-fatal connector workers"
        );
        cm.shutdown();

        // --- D-31a: runtime PreToolUse persists status_message_id via status_message_id_for_seq ---
        let status_sender = Arc::new(StatusSender {
            source: ExternalSource::Slack,
            next_id: std::sync::atomic::AtomicUsize::new(0),
        });
        cm.router().register_sender(
            bot_a.id.clone(),
            ExternalSource::Slack,
            Arc::clone(&status_sender) as Arc<dyn PlatformSender>,
        );
        let sid_act = SessionId(8201);
        let peer_act = reg
            .insert_mock_live_session_for_test(sid_act, state.clone())
            .unwrap();
        mgr.store
            .bind_link_session(&link_a.id, sid_act, now_ms())
            .unwrap();
        lock(mgr.runtime.sessions_for_test()).insert(
            sid_act,
            BotSessionBinding {
                bot_id: bot_a.id.clone(),
                link_id: Some(link_a.id.clone()),
                kind: BotSessionKind::External,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 3333,
                label: "Slack Thread".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending: true,
                last_prompt: Some("work".to_owned()),
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        // Seed stale turn seq=1 (with `msg-stale`) and active turn seq=2 (with `msg-active`).
        cm.ensure_active_turn_seq_with_status(
            bot_a.id.clone(),
            sid_act,
            Some(1),
            &link_a,
            Some("msg-stale".to_owned()),
        );
        cm.ensure_active_turn_seq_with_status(
            bot_a.id.clone(),
            sid_act,
            Some(2),
            &link_a,
            Some("msg-active".to_owned()),
        );
        mgr.runtime
            .set_turn_meta_for_test(sid_act, 2, Some(2), None);
        let tool_event = HookEvent {
            id: EventId {
                unix_ns: 1_795_000_000_000_000_001,
                pid: 3333,
            },
            ppid: 3333,
            agent: "claude".to_owned(),
            input: krill_proto::hook::Input::Complete,
            payload: br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#.to_vec(),
        };
        mgr.on_hook_event(&reg, sid_act, &tool_event);
        assert_eq!(
            lock(mgr.runtime.sessions_for_test())
                .get(&sid_act)
                .and_then(|b| b.status_message_id.as_deref()),
            Some("msg-active"),
            "D-31: runtime must persist status_message_id for active_seq, not stale queue front"
        );

        // --- D-31b: DaemonConnectorBridge::resume_failed_external_turn_with_hooks ---
        // Set up failed turn (seq 2) on live session `sid_act` -> `on_bound` fires before return.
        if let Some(b) = lock(mgr.runtime.sessions_for_test()).get_mut(&sid_act) {
            b.owner_turn_pending = false;
        }
        mgr.runtime.set_turn_meta_for_test(
            sid_act,
            2,
            None,
            Some(FailedTurnState {
                turn_seq: 2,
                kind: TurnFailureKind::Error,
                link_id: Some(link_a.id.clone()),
                error_text: Some("provider 500".to_owned()),
            }),
        );
        let mut bound_calls = Vec::new();
        let mut rollback_calls = Vec::new();
        let res = bridge
            .resume_failed_external_turn_with_hooks(
                &bot_a.id,
                &link_a.id,
                2,
                "U_OWNER",
                "Owner",
                &mut |sid, seq| bound_calls.push((sid, seq)),
                &mut |sid, seq| rollback_calls.push((sid, seq)),
            )
            .unwrap();
        assert!(
            matches!(
                res,
                connectors::ExternalResumeResult::Resumed {
                    session_id,
                    turn_seq: 3,
                    ..
                } if session_id == sid_act
            ),
            "D-31: expected Resumed(sid_act, seq=3), got {res:?}"
        );
        assert_eq!(
            bound_calls,
            vec![(sid_act, Some(3))],
            "D-31: DaemonConnectorBridge must forward on_bound before delivery"
        );
        assert!(rollback_calls.is_empty());

        // Rollback check: keep `peer_act` open so the session stays live through Case 1 claim,
        // then mark agent Exited inside `on_bound` (proving `on_bound` fires BEFORE
        // `deliver_serialized_input`), causing PTY delivery to fail and invoke `on_rollback`.
        if let Some(b) = lock(mgr.runtime.sessions_for_test()).get_mut(&sid_act) {
            b.owner_turn_pending = false;
        }
        mgr.runtime.set_turn_meta_for_test(
            sid_act,
            3,
            None,
            Some(FailedTurnState {
                turn_seq: 3,
                kind: TurnFailureKind::Error,
                link_id: Some(link_a.id.clone()),
                error_text: Some("provider 500".to_owned()),
            }),
        );
        let mut bound_fail = Vec::new();
        let mut rollback_fail = Vec::new();
        let err = bridge.resume_failed_external_turn_with_hooks(
            &bot_a.id,
            &link_a.id,
            3,
            "U_OWNER",
            "Owner",
            &mut |sid, seq| {
                bound_fail.push((sid, seq));
                reg.set_agent_state_for_test(sid, krill_proto::control::AgentState::Exited);
            },
            &mut |sid, seq| rollback_fail.push((sid, seq)),
        );
        assert!(
            err.is_err(),
            "D-31: expected delivery failure on exited agent, got {err:?}"
        );
        assert_eq!(bound_fail, vec![(sid_act, Some(4))]);
        assert_eq!(
            rollback_fail,
            vec![(sid_act, Some(4))],
            "D-31: DaemonConnectorBridge must forward on_rollback when PTY write fails"
        );
        drop(peer_act);

        mgr.shutdown();
        srv_stop.store(true, Ordering::Release);
        srv.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn recently_reset_home_is_bounded_and_scoped_per_bot() {
        let rt = runtime::BotRuntime::new();
        let bot_a = BotId::new("bot-a").unwrap();
        let bot_b = BotId::new("bot-b").unwrap();
        for i in 1..=140_u64 {
            rt.record_recently_reset_home(SessionId(i), &bot_a);
        }
        assert!(
            !rt.was_recently_reset_home(SessionId(12), &bot_a),
            "entries beyond 128 capacity must be evicted FIFO"
        );
        assert!(rt.was_recently_reset_home(SessionId(13), &bot_a));
        assert!(rt.was_recently_reset_home(SessionId(140), &bot_a));
        assert!(
            !rt.was_recently_reset_home(SessionId(140), &bot_b),
            "recently reset Home session ID must not match a different bot"
        );
    }

    #[test]
    #[cfg(unix)]
    fn reset_bot_chat_recovers_fresh_and_live_home_on_stale_pane_prompt_without_binding_foreign_ids()
     {
        use crate::holder::Holder;
        use crate::holder::link::Link;
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use krill_proto::os::net::UnixStream;

        let state = temp_state("reset-home-recover");
        fs::create_dir_all(&state).unwrap();
        fs::write(
            state.join("agents.toml"),
            "[agent.claude]\nname = \"Claude Code\"\nlaunch = [\"/bin/sh\"]\n",
        )
        .unwrap();
        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&state)));
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || reg_reader.run_holder(link_for_reader));

        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "ResetHomeBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();

        let old_home_sid = SessionId(850);
        let old_peer = reg
            .insert_mock_live_session_for_test(old_home_sid, state.clone())
            .unwrap();
        mgr.runtime.register_live_session_for_test(
            old_home_sid,
            bot.id.clone(),
            BotSessionKind::Home,
            None,
        );

        let expected_pid = 51_515_u32;
        let (peer_tx, peer_rx) = std::sync::mpsc::channel();
        let holder_worker = std::thread::spawn(move || {
            // 1. ResetBotChat sends Terminate for old_home_sid.
            let pkt_term = holder_link.recv().unwrap().unwrap();
            let ToHolder::Terminate { req: req_term, .. } =
                ToHolder::decode(pkt_term.frame()).unwrap()
            else {
                panic!("expected Terminate on ResetBotChat");
            };
            holder_link
                .send(&FromHolder::Done { req: req_term }.encode().unwrap(), &[])
                .unwrap();

            // 2. First SendBotChatPrompt on old_home_sid spawns a fresh Home session.
            let pkt_spawn = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn {
                req: req_spawn,
                id: new_id,
                ..
            } = ToHolder::decode(pkt_spawn.frame()).unwrap()
            else {
                panic!("expected Spawn for fresh Home session after reset");
            };
            let pty = rustix_openpty::openpty(None, None).unwrap();
            peer_tx.send(pty.user).unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req: req_spawn,
                        id: new_id,
                        pid: expected_pid,
                    }
                    .encode()
                    .unwrap(),
                    &[pty.controller.as_fd()],
                )
                .unwrap();
            new_id
        });

        // ResetBotChat removes old_home_sid from runtime bindings and records it as recently reset.
        drop(old_peer);
        let reset_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ResetBotChat {
                bot_id: bot.id.clone(),
                session_id: None,
            },
        );
        assert!(matches!(reset_resp, BotRpcResponse::Ok), "{reset_resp:?}");
        assert_eq!(mgr.runtime.bot_for_session(old_home_sid), None);
        assert!(mgr.runtime.was_recently_reset_home(old_home_sid, &bot.id));

        // Unrelated arbitrary session_id must STILL fail with "is not bound to bot".
        let unrelated_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: SessionId(999_999),
                prompt: "should fail".to_owned(),
            },
        );
        match unrelated_resp {
            BotRpcResponse::Error(msg) => {
                assert!(msg.contains("is not bound to bot"), "{msg}");
            }
            other => panic!("expected Error for unrelated session, got {other:?}"),
        }

        // First stale open pane sending SendBotChatPrompt with old_home_sid launches a new Home.
        let first_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: old_home_sid,
                prompt: "Hello after reset".to_owned(),
            },
        );
        let (got_bot, got_sid, got_pid) = match first_resp {
            BotRpcResponse::SessionStarted {
                bot_id,
                session_id,
                pid,
            } => (bot_id, session_id, pid),
            other => panic!("expected SessionStarted for recovered reset Home, got {other:?}"),
        };
        let _keep_new_pty_alive = peer_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let new_home_sid = holder_worker.join().unwrap();
        assert_eq!(got_bot, bot.id);
        assert_eq!(got_sid, new_home_sid);
        assert_ne!(got_sid, old_home_sid);
        assert_eq!(got_pid, expected_pid);
        assert_eq!(
            mgr.runtime.session_kind(new_home_sid),
            Some(BotSessionKind::Home)
        );

        // Second stale pane still referencing old_home_sid rebinds to the now-live Home session
        // instead of failing or spawning a duplicate Home session.
        let second_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: old_home_sid,
                prompt: "Second pane follow-up".to_owned(),
            },
        );
        match second_resp {
            BotRpcResponse::SessionStarted {
                bot_id: got_bot,
                session_id: got_sid,
                pid: got_pid,
            } => {
                assert_eq!(got_bot, bot.id);
                assert_eq!(got_sid, new_home_sid);
                assert_eq!(got_pid, expected_pid);
            }
            other => panic!("expected second stale pane to rebind to live Home, got {other:?}"),
        }

        mgr.shutdown();
        drop(reg);
        reader_worker.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn deprecated_parallel_turns_rpcs_return_empty_or_removed_error() {
        let state = temp_state("parallel-removed");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(krill_proto::bots::CreateBotParams {
                name: "OrcaParityBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };

        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::ListBotParallelTurns {
                bot_id: bot.id.clone(),
                home_session_id: None,
                include_finished: true,
            },
        ) {
            BotRpcResponse::ParallelTurns(turns) => assert!(turns.is_empty()),
            other => panic!("expected empty ParallelTurns, got {other:?}"),
        }

        for req in [
            BotRpcRequest::SendBotParallelTurn {
                bot_id: bot.id.clone(),
                home_session_id: SessionId(1),
                prompt: "hi".to_owned(),
            },
            BotRpcRequest::CancelBotParallelTurn {
                bot_id: bot.id.clone(),
                turn_id: "pt-1".to_owned(),
            },
            BotRpcRequest::SendBotParallelTurnFollowUp {
                bot_id: bot.id.clone(),
                turn_id: "pt-1".to_owned(),
                prompt: "more".to_owned(),
            },
            BotRpcRequest::UpdateBotWorkerConfig {
                bot_id: bot.id,
                worker_model: Some("o3".to_owned()),
                clear_worker_model: false,
                worker_effort: None,
                clear_worker_effort: false,
                parallel_turns_enabled: Some(false),
            },
        ] {
            match mgr.handle_rpc(&reg, req) {
                BotRpcResponse::Error(msg) => assert!(msg.contains("parallel turns removed")),
                other => panic!("expected removed error, got {other:?}"),
            }
        }

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    #[cfg(unix)]
    fn restart_bot_session_terminates_live_preserves_binding_and_applies_latest_model() {
        use crate::holder::Holder;
        use crate::holder::link::Link;
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use krill_proto::os::net::UnixStream;

        let state = temp_state("restart-bot-session");
        fs::create_dir_all(&state).unwrap();
        fs::write(
            state.join("agents.toml"),
            "[agent.claude]\nname = \"Claude Code\"\nlaunch = [\"/bin/sh\"]\n",
        )
        .unwrap();
        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&state)));
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || reg_reader.run_holder(link_for_reader));

        let mgr = reg.bots().unwrap().clone();
        let bot = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Restart Test".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Restart flow".to_owned(),
                emoji: None,
                avatar: None,
                model: Some("sonnet".to_owned()),
                effort: Some("medium".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Manual),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => b,
            other => panic!("expected Bot, got {other:?}"),
        };

        // Paused bot refuses RestartBotSession with BotRefused.
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                })),
            ),
            BotRpcResponse::Bot(_)
        ));
        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::RestartBotSession {
                bot_id: bot.id.clone(),
                session_id: None,
            },
        ) {
            BotRpcResponse::SessionRefused(r) => {
                assert_eq!(r.code, krill_proto::bots::BotRefusalCode::BotPaused);
            }
            other => panic!("expected bot_paused refusal, got {other:?}"),
        }
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(false),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                })),
            ),
            BotRpcResponse::Bot(_)
        ));

        let old_sid = SessionId(410);
        let _old_peer = reg
            .insert_mock_live_session_for_test(old_sid, state.clone())
            .unwrap();
        reg.remember_agent_for_test(
            old_sid,
            &krill_proto::control::AgentLaunch {
                profile: "claude".to_owned(),
                permission: krill_proto::agent::Permission::Manual,
            },
            Some("conv-restart-1".to_owned()),
            &state,
        )
        .unwrap();
        lock(mgr.runtime.sessions_for_test()).insert(
            old_sid,
            runtime::BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 4100,
                label: "Home".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: now_ms(),
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        // Seed a daemon chat log line to verify `inherit_log` carries history across restart.
        chat_log::record_turn_if_non_vault(
            Some(mgr.store().root()),
            "grok",
            old_sid,
            "user",
            "hello before restart",
            now_ms(),
        );

        // Foreign session_id is rejected without touching old_sid.
        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::RestartBotSession {
                bot_id: bot.id.clone(),
                session_id: Some(SessionId(999_999)),
            },
        ) {
            BotRpcResponse::Error(msg) => assert!(msg.contains("not bound")),
            other => panic!("expected foreign session error, got {other:?}"),
        }

        // Update model & effort BEFORE restarting.
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Set("opus".to_owned()),
                    effort: FieldPatch::Set("xhigh".to_owned()),
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                })),
            ),
            BotRpcResponse::Bot(_)
        ));

        let spawned_argv = Arc::new(Mutex::new(Vec::<String>::new()));
        let spawned_argv_srv = Arc::clone(&spawned_argv);
        let holder_srv = std::thread::spawn(move || {
            let mut seen_terminate = false;
            let mut seen_spawn = false;
            let mut released_old = false;
            let mut sessions: HashMap<SessionId, (UnixStream, UnixStream)> = HashMap::new();
            while let Some(pkt) = holder_link.recv().unwrap() {
                let msg = ToHolder::decode(pkt.frame()).unwrap();
                match msg {
                    ToHolder::Terminate { req, id } => {
                        assert_eq!(id, old_sid);
                        seen_terminate = true;
                        sessions.remove(&id);
                        holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .unwrap();
                        holder_link
                            .send(&FromHolder::Exited { id, status: 0 }.encode().unwrap(), &[])
                            .unwrap();
                    }
                    ToHolder::Spawn { req, id, argv, .. } => {
                        assert!(
                            seen_terminate,
                            "old live session must be terminated BEFORE new session spawns"
                        );
                        seen_spawn = true;
                        *spawned_argv_srv.lock().unwrap() = argv
                            .into_iter()
                            .map(|a| String::from_utf8_lossy(&a).into_owned())
                            .collect();
                        let (master, peer) = UnixStream::pair().unwrap();
                        holder_link
                            .send(
                                &FromHolder::Spawned { req, id, pid: 4200 }.encode().unwrap(),
                                &[master.as_fd()],
                            )
                            .unwrap();
                        sessions.insert(id, (master, peer));
                    }
                    ToHolder::Release { req, id } => {
                        if id == old_sid {
                            released_old = true;
                        }
                        sessions.remove(&id);
                        holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .unwrap();
                        if seen_spawn && released_old {
                            break;
                        }
                    }
                    ToHolder::Kill { req, id, .. } => {
                        sessions.remove(&id);
                        holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .unwrap();
                    }
                    _ => {}
                }
            }
            sessions
        });

        let new_sid = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::RestartBotSession {
                bot_id: bot.id.clone(),
                session_id: Some(old_sid),
            },
        ) {
            BotRpcResponse::SessionStarted {
                bot_id,
                session_id,
                pid,
            } => {
                assert_eq!(bot_id, bot.id);
                assert_ne!(session_id, old_sid);
                assert_eq!(pid, 4200);
                session_id
            }
            other => panic!("expected SessionStarted, got {other:?}"),
        };
        let _held_sessions = holder_srv.join().unwrap();

        let argv_joined = spawned_argv.lock().unwrap().join(" ");
        assert!(
            argv_joined.contains("opus"),
            "restarted session must carry updated model: {argv_joined}"
        );
        assert!(
            argv_joined.contains("xhigh"),
            "restarted session must carry updated effort: {argv_joined}"
        );
        assert!(
            mgr.runtime().session_belongs_to_bot(new_sid, &bot.id),
            "new session must be bound to bot"
        );
        assert!(
            !mgr.runtime().session_belongs_to_bot(old_sid, &bot.id),
            "old session binding must be moved to new_sid"
        );
        let new_log_path = chat_log::log_path(&state, new_sid);
        let new_log = fs::read_to_string(&new_log_path).expect("inherited chat log must exist");
        assert!(
            new_log.contains("hello before restart"),
            "chat log must be inherited across restart: {new_log}"
        );

        mgr.shutdown();
        drop(reg);
        reader_worker.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    type RecordedPromptResponse = (String, bool, Option<String>, Vec<String>);

    struct MockStructuredDriver {
        provider: &'static str,
        pid: u32,
        native_id: Mutex<Option<String>>,
        idle: AtomicBool,
        sent_prompts: Mutex<Vec<(String, String, bool)>>,
        set_models: Mutex<Vec<String>>,
        set_efforts: Mutex<Vec<String>>,
        set_perms: Mutex<Vec<krill_proto::agent::Permission>>,
        prompt_responses: Mutex<Vec<RecordedPromptResponse>>,
        interrupted: AtomicBool,
        shutdown_called: AtomicBool,
        fail_permission: AtomicBool,
        fail_send: AtomicBool,
        on_send: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    }

    impl MockStructuredDriver {
        fn new(provider: &'static str, pid: u32, native_id: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                provider,
                pid,
                native_id: Mutex::new(native_id.map(str::to_owned)),
                idle: AtomicBool::new(true),
                sent_prompts: Mutex::new(Vec::new()),
                set_models: Mutex::new(Vec::new()),
                set_efforts: Mutex::new(Vec::new()),
                set_perms: Mutex::new(Vec::new()),
                prompt_responses: Mutex::new(Vec::new()),
                interrupted: AtomicBool::new(false),
                shutdown_called: AtomicBool::new(false),
                fail_permission: AtomicBool::new(false),
                fail_send: AtomicBool::new(false),
                on_send: Mutex::new(None),
            })
        }
    }

    impl structured::StructuredDriver for MockStructuredDriver {
        fn provider(&self) -> &'static str {
            self.provider
        }

        fn pid(&self) -> u32 {
            self.pid
        }

        fn native_session_id(&self) -> Option<String> {
            self.native_id.lock().unwrap().clone()
        }

        fn is_idle(&self) -> bool {
            self.idle.load(Ordering::Relaxed)
        }

        fn send_prompt(
            &self,
            submission_id: &str,
            prompt: &str,
            steer: bool,
        ) -> io::Result<structured::StructuredSendOutcome> {
            if let Some(cb) = self.on_send.lock().unwrap().as_ref() {
                cb();
            }
            if self.fail_send.load(Ordering::Relaxed) {
                return Err(io::Error::other("mock stdin write failure"));
            }
            self.idle.store(false, Ordering::Relaxed);
            self.sent_prompts.lock().unwrap().push((
                submission_id.to_owned(),
                prompt.to_owned(),
                steer,
            ));
            Ok(structured::StructuredSendOutcome::Accepted {
                turn_id: Some(format!("turn-{submission_id}")),
                steered: steer,
            })
        }

        fn set_model(&self, model: &str) -> io::Result<structured::LiveOptionApply> {
            self.set_models.lock().unwrap().push(model.to_owned());
            Ok(structured::LiveOptionApply::Applied {
                model: Some(model.to_owned()),
                effort: None,
            })
        }

        fn set_effort(&self, effort: &str) -> io::Result<structured::LiveOptionApply> {
            self.set_efforts.lock().unwrap().push(effort.to_owned());
            Ok(structured::LiveOptionApply::Applied {
                model: None,
                effort: Some(effort.to_owned()),
            })
        }

        fn set_permission_mode(&self, mode: krill_proto::agent::Permission) -> io::Result<()> {
            self.set_perms.lock().unwrap().push(mode);
            if self.fail_permission.load(Ordering::Relaxed) {
                return Err(io::Error::other("bypass_not_launched"));
            }
            Ok(())
        }

        fn respond_prompt(
            &self,
            request_id: &str,
            approved: bool,
            answer: Option<&str>,
            options: &[String],
        ) -> io::Result<()> {
            self.prompt_responses.lock().unwrap().push((
                request_id.to_owned(),
                approved,
                answer.map(str::to_owned),
                options.to_vec(),
            ));
            Ok(())
        }

        fn interrupt(&self) -> io::Result<()> {
            self.interrupted.store(true, Ordering::Relaxed);
            Ok(())
        }

        fn shutdown(&self, _timeout: Duration) {
            self.shutdown_called.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn v0520_at_rest_start_structured_events_chat_poll_and_instant_turn_completion() {
        let state = std::env::temp_dir().join(format!(
            "krilld-v0520-at-rest-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "AtRest Bot".to_owned(),
                description: "structured bot".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: Some("medium".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        // Seed MEMORY.md so we can verify instant turn completion heals unauthorized deletion.
        mgr.store()
            .update_memory(&bot.id, "- [2026-12-23] Always keep this fact\n", true)
            .unwrap();

        // 1. At-Rest open: pid == 0, ZERO spawned child processes, idempotent Home reuse.
        let home_sid = match mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        ) {
            BotRpcResponse::SessionStarted {
                bot_id,
                session_id,
                pid,
            } => {
                assert_eq!(bot_id, bot.id);
                assert_eq!(pid, 0, "AtRest start must not spawn any child process");
                session_id
            }
            other => panic!("expected SessionStarted, got {other:?}"),
        };
        assert!(!mgr.structured().has_live_session(home_sid));

        // Second Home open with reuse_home returns the exact same SessionId.
        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        ) {
            BotRpcResponse::SessionStarted {
                session_id, pid, ..
            } => {
                assert_eq!(session_id, home_sid);
                assert_eq!(pid, 0);
            }
            other => panic!("expected idempotent SessionStarted, got {other:?}"),
        }

        // ListBotSessions populates v0.5.20 fields accurately.
        let BotRpcResponse::BotSessions(list) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ListBotSessions {
                bot_id: Some(bot.id.clone()),
            },
        ) else {
            panic!("expected Sessions");
        };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].session_id, home_sid);
        assert_eq!(list[0].engine_mode, BotEngineMode::Structured);
        assert_eq!(list[0].lifecycle, BotSessionLifecycle::AtRest);
        assert_eq!(list[0].active_agent_id.as_deref(), Some("claude"));
        assert_eq!(list[0].staged_agent_id, None);
        assert!(
            !list[0].live,
            "AtRest bot sessions have no live OS child process until woken"
        );

        // 2. Attach mock structured driver + real production event sink and deliver a prompt.
        let driver = MockStructuredDriver::new("claude", 7701, Some("claude-uuid-1"));
        mgr.structured().attach_driver(
            home_sid,
            "claude",
            None,
            Arc::clone(&driver) as Arc<dyn structured::StructuredDriver>,
        );
        let sink = mgr
            .structured()
            .session_event_sink(home_sid, "claude".to_owned(), None);
        sink(structured::StructuredEvent::SessionInitialized {
            session_id: home_sid,
            provider: "claude".to_owned(),
            native_id: "claude-uuid-1".to_owned(),
            account_home: None,
            models: Vec::new(),
            capabilities: Vec::new(),
        });

        let BotRpcResponse::Ok = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: home_sid,
                prompt: "summarize status".to_owned(),
            },
        ) else {
            panic!("expected Ok from SendBotChatPrompt");
        };
        assert_eq!(driver.sent_prompts.lock().unwrap().len(), 1);
        assert_eq!(driver.sent_prompts.lock().unwrap()[0].1, "summarize status");

        // StreamDelta + PermissionRequested + ContextUsage reflect immediately in GetBotChatState.
        sink(structured::StructuredEvent::StreamDelta {
            session_id: home_sid,
            turn_id: "t1".to_owned(),
            is_reasoning: true,
            text_delta: "checking logs".to_owned(),
        });
        sink(structured::StructuredEvent::StreamDelta {
            session_id: home_sid,
            turn_id: "t1".to_owned(),
            is_reasoning: false,
            text_delta: "All systems ".to_owned(),
        });
        sink(structured::StructuredEvent::PermissionRequested {
            session_id: home_sid,
            req: structured::StructuredPendingPrompt {
                request_id: "perm-1".to_owned(),
                kind: "permission".to_owned(),
                title: "Approve command".to_owned(),
                text: "Run cargo test?".to_owned(),
                tool_name: "Bash".to_owned(),
                options: Vec::new(),
                multi_select: false,
            },
        });
        sink(structured::StructuredEvent::ContextUsage {
            session_id: home_sid,
            usage: structured::StructuredContextUsage {
                input_tokens: 1000,
                cache_creation_input_tokens: 200,
                cache_read_input_tokens: 300,
                output_tokens: 150,
                context_window_tokens: 10_000,
                model: "claude-sonnet-4-6".to_owned(),
                captured_at_ms: now_ms(),
            },
        });

        let BotRpcResponse::BotChatState(snap) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::GetBotChatState {
                bot_id: bot.id.clone(),
                session_id: home_sid,
            },
        ) else {
            panic!("expected BotChatState");
        };
        assert_eq!(snap.engine_mode, BotEngineMode::Structured);
        assert_eq!(snap.lifecycle, BotSessionLifecycle::Live);
        assert!(snap.working);
        assert_eq!(snap.streaming_reasoning, "checking logs");
        assert_eq!(snap.streaming_reasoning_translated, None);
        assert_eq!(snap.streaming_text, "All systems ");

        // Item #59: Korean UI + cached streaming reasoning translation populates `streaming_reasoning_translated`.
        let long_reason = "Inspecting the structured event pipeline and verifying reasoning translation delivery.";
        reg.set_ui_prefs(krill_proto::control::UiPrefs {
            language: "ko".to_owned(),
            translate_thinking: true,
        })
        .unwrap();
        reg.thinking_translator().insert_cached_for_test(
            &format!("checking logs{long_reason}"),
            "로그를 확인하고 구조화 이벤트 파이프라인과 생각 번역 전달을 점검 중입니다.",
        );
        sink(structured::StructuredEvent::StreamDelta {
            session_id: home_sid,
            turn_id: "t1".to_owned(),
            is_reasoning: true,
            text_delta: long_reason.to_owned(),
        });
        let BotRpcResponse::BotChatState(snap_ko) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::GetBotChatState {
                bot_id: bot.id.clone(),
                session_id: home_sid,
            },
        ) else {
            panic!("expected BotChatState with translation");
        };
        assert_eq!(
            snap_ko.streaming_reasoning_translated.as_deref(),
            Some("로그를 확인하고 구조화 이벤트 파이프라인과 생각 번역 전달을 점검 중입니다.")
        );
        reg.set_ui_prefs(krill_proto::control::UiPrefs {
            language: "en".to_owned(),
            translate_thinking: true,
        })
        .unwrap();
        assert_eq!(
            snap.pending_prompt.as_ref().map(|p| p.request_id.as_str()),
            Some("perm-1")
        );

        // RespondBotStructuredPrompt resolves waiter & clears pending prompt.
        let BotRpcResponse::Ok = mgr.handle_rpc(
            &reg,
            BotRpcRequest::RespondBotStructuredPrompt {
                bot_id: bot.id.clone(),
                session_id: home_sid,
                request_id: "perm-1".to_owned(),
                approved: true,
                answer_text: Some("go ahead".to_owned()),
                selected_options: vec!["allow".to_owned()],
            },
        ) else {
            panic!("expected Ok from RespondBotStructuredPrompt");
        };
        assert_eq!(driver.prompt_responses.lock().unwrap().len(), 1);
        assert!(mgr.structured().pending_prompt(home_sid).is_none());

        // InterruptBotTurn calls driver.interrupt().
        let BotRpcResponse::Ok = mgr.handle_rpc(
            &reg,
            BotRpcRequest::InterruptBotTurn {
                bot_id: bot.id.clone(),
                session_id: home_sid,
            },
        ) else {
            panic!("expected Ok from InterruptBotTurn");
        };
        assert!(driver.interrupted.load(Ordering::Relaxed));

        // Simulate unauthorized MEMORY.md erasure during the turn, then commit assistant item & TurnFinished.
        fs::write(mgr.store().bot_home(&bot).join("MEMORY.md"), "").unwrap();
        sink(structured::StructuredEvent::ItemCommitted {
            session_id: home_sid,
            item_key: "asst:t1".to_owned(),
            turn_id: "t1".to_owned(),
            item: krill_proto::agent_history::ChatItem {
                kind: krill_proto::agent_history::ChatItemKind::Assistant,
                text: "All systems green.".to_owned(),
                ..krill_proto::agent_history::ChatItem::default()
            },
        });
        driver.idle.store(true, Ordering::Relaxed);
        sink(structured::StructuredEvent::TurnFinished {
            session_id: home_sid,
            turn_id: "t1".to_owned(),
            is_error: false,
            error_text: None,
            leaf_uuid: Some("leaf-1".to_owned()),
        });

        // Instant MEMORY.md healing verified with 0 polling delay.
        let healed_mem = mgr.store().get_memory(&bot.id).unwrap();
        assert!(
            healed_mem.contains("Always keep this fact"),
            "unauthorized MEMORY.md deletion must heal immediately on structured TurnFinished: {healed_mem}"
        );

        // ChatPoll reads incrementally directly from bot-chats.db!
        let page1 = reg.chat_poll(home_sid, 0);
        assert!(page1.bound);
        assert!(!page1.reset);
        assert!(
            page1.transcript_path.ends_with("bot-chats.db"),
            "watch_path must point at bot-chats.db: {}",
            page1.transcript_path
        );
        assert!(
            page1.items.iter().any(|i| i.text == "summarize status"),
            "user item must appear in SQLite ChatPoll: {:?}",
            page1.items
        );
        assert!(
            page1.items.iter().any(|i| i.text == "All systems green."),
            "assistant item must appear in SQLite ChatPoll: {:?}",
            page1.items
        );
        let page2 = reg.chat_poll(home_sid, page1.next_offset);
        assert!(page2.items.is_empty());
        assert_eq!(page2.next_offset, page1.next_offset);
        assert!(!page2.reset);

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn v0520_in_place_switch_handoff_zero_loss_switch_back_staged_and_clear_divider() {
        let state = std::env::temp_dir().join(format!(
            "krilld-v0520-switch-clear-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "SwitchFlow Bot".to_owned(),
                description: "switch & clear".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Manual),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let BotRpcResponse::SessionStarted {
            session_id: sid, ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected SessionStarted");
        };

        // 1. Approval guard: full-access-only `pi` MUST be refused under `Permission::Manual`.
        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id: bot.id.clone(),
                session_id: sid,
                target_agent_id: "pi".to_owned(),
                model: None,
                effort: None,
                permission_mode: None,
            },
        ) {
            BotRpcResponse::Error(msg) => {
                assert!(
                    msg.to_ascii_lowercase().contains("full access")
                        || msg.to_ascii_lowercase().contains("pi"),
                    "expected actionable pi approval guard message: {msg}"
                );
            }
            other => panic!("expected Error refusing pi under Manual, got {other:?}"),
        }

        // Seed a Claude handle + completed Claude turn in journal.
        let claude_drv = MockStructuredDriver::new("claude", 8101, Some("claude-orig-uuid"));
        mgr.structured().attach_driver(
            sid,
            "claude",
            None,
            Arc::clone(&claude_drv) as Arc<dyn structured::StructuredDriver>,
        );
        let sink = mgr
            .structured()
            .session_event_sink(sid, "claude".to_owned(), None);
        sink(structured::StructuredEvent::SessionInitialized {
            session_id: sid,
            provider: "claude".to_owned(),
            native_id: "claude-orig-uuid".to_owned(),
            account_home: None,
            models: Vec::new(),
            capabilities: Vec::new(),
        });
        let BotRpcResponse::Ok = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: sid,
                prompt: "Design the migration plan".to_owned(),
            },
        ) else {
            panic!("expected Ok");
        };
        sink(structured::StructuredEvent::ItemCommitted {
            session_id: sid,
            item_key: "asst:m1".to_owned(),
            turn_id: "m1".to_owned(),
            item: krill_proto::agent_history::ChatItem {
                kind: krill_proto::agent_history::ChatItemKind::Assistant,
                text: "Step 1: create bot-chats.db".to_owned(),
                ..krill_proto::agent_history::ChatItem::default()
            },
        });
        claude_drv.idle.store(true, Ordering::Relaxed);
        sink(structured::StructuredEvent::TurnFinished {
            session_id: sid,
            turn_id: "m1".to_owned(),
            is_error: false,
            error_text: None,
            leaf_uuid: None,
        });

        // 2. Forward switch claude -> codex on idle Home session.
        let BotRpcResponse::BotChatState(switched) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id: bot.id.clone(),
                session_id: sid,
                target_agent_id: "codex".to_owned(),
                model: Some("gpt-5.4".to_owned()),
                effort: Some("medium".to_owned()),
                permission_mode: None,
            },
        ) else {
            panic!("expected BotChatState");
        };
        assert_eq!(switched.active_agent_id, "codex");
        assert_eq!(switched.engine_mode, BotEngineMode::Structured);
        assert_eq!(switched.lifecycle, BotSessionLifecycle::AtRest);
        assert!(claude_drv.shutdown_called.load(Ordering::Relaxed));
        // Home chat switch updates BotStore.agent_id too!
        assert_eq!(
            mgr.store().get_bot(&bot.id).unwrap().unwrap().agent_id,
            "codex"
        );
        let rec_after_fwd = mgr.journal().get_session(sid).unwrap().unwrap();
        assert!(
            rec_after_fwd
                .provider_handoff
                .as_ref()
                .is_some_and(|h| h.context_required),
            "forward switch must require handoff context"
        );
        // harness_switch divider persisted in journal.
        let after_fwd_poll = reg.chat_poll(sid, 0);
        assert!(
            after_fwd_poll
                .items
                .iter()
                .any(|i| i.tool_name == "krill:divider:harness_switch"),
            "harness_switch divider missing: {:?}",
            after_fwd_poll.items
        );

        // 3. Zero-loss switch-back claude -> codex -> claude with 0 new turns on codex restores
        //    original Claude handle chain with `context_required == false`!
        let BotRpcResponse::BotChatState(restored) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id: bot.id.clone(),
                session_id: sid,
                target_agent_id: "claude".to_owned(),
                model: None,
                effort: None,
                permission_mode: None,
            },
        ) else {
            panic!("expected BotChatState");
        };
        assert_eq!(restored.active_agent_id, "claude");
        let rec_restored = mgr.journal().get_session(sid).unwrap().unwrap();
        assert!(
            rec_restored
                .provider_handoff
                .as_ref()
                .is_none_or(|h| !h.context_required),
            "zero-loss switch-back must NOT require redundant handoff: {:?}",
            rec_restored.provider_handoff
        );

        // 4. Forward switch to codex again and dispatch a real prompt: verify handoff is prepended
        //    ONLY to outbound wire prompt, UI shows clean user bubble, and context_required clears.
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SwitchBotSessionAgent {
                    bot_id: bot.id.clone(),
                    session_id: sid,
                    target_agent_id: "codex".to_owned(),
                    model: Some("gpt-5.4".to_owned()),
                    effort: None,
                    permission_mode: None,
                },
            ),
            BotRpcResponse::BotChatState(_)
        ));
        let codex_drv = MockStructuredDriver::new("codex", 8102, Some("thread-codex-1"));
        mgr.structured().attach_driver(
            sid,
            "codex",
            None,
            Arc::clone(&codex_drv) as Arc<dyn structured::StructuredDriver>,
        );
        let codex_sink = mgr
            .structured()
            .session_event_sink(sid, "codex".to_owned(), None);
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SendBotChatPrompt {
                    bot_id: bot.id.clone(),
                    session_id: sid,
                    prompt: "Continue with step 2".to_owned(),
                },
            ),
            BotRpcResponse::Ok
        ));
        let sent_to_codex = codex_drv.sent_prompts.lock().unwrap();
        assert_eq!(sent_to_codex.len(), 1);
        assert!(
            sent_to_codex[0].1.contains("Design the migration plan")
                && sent_to_codex[0].1.contains("Continue with step 2"),
            "outbound provider prompt must prepend cross-provider handoff: {}",
            sent_to_codex[0].1
        );
        drop(sent_to_codex);
        let poll_clean = reg.chat_poll(sid, 0);
        let last_user = poll_clean
            .items
            .iter()
            .rev()
            .find(|i| i.kind == krill_proto::agent_history::ChatItemKind::User)
            .unwrap();
        assert_eq!(
            last_user.text, "Continue with step 2",
            "UI journal must show clean user bubble without raw handoff preamble"
        );
        assert!(
            mgr.journal()
                .get_session(sid)
                .unwrap()
                .unwrap()
                .provider_handoff
                .as_ref()
                .is_none_or(|h| !h.context_required),
            "context_required must clear after dispatch succeeds"
        );

        // 5. Busy switch stages `StagedBotSwitch` and auto-commits on TurnFinished!
        let BotRpcResponse::BotChatState(staged_snap) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id: bot.id.clone(),
                session_id: sid,
                target_agent_id: "claude".to_owned(),
                model: Some("claude-opus-4-6".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: None,
            },
        ) else {
            panic!("expected BotChatState");
        };
        assert_eq!(staged_snap.active_agent_id, "codex");
        assert_eq!(
            staged_snap
                .staged_switch
                .as_ref()
                .map(|s| s.agent_id.as_str()),
            Some("claude")
        );
        let BotRpcResponse::BotSessions(list_staged) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ListBotSessions {
                bot_id: Some(bot.id.clone()),
            },
        ) else {
            panic!("expected Sessions");
        };
        assert_eq!(list_staged[0].staged_agent_id.as_deref(), Some("claude"));

        codex_drv.idle.store(true, Ordering::Relaxed);
        codex_sink(structured::StructuredEvent::TurnFinished {
            session_id: sid,
            turn_id: "c1".to_owned(),
            is_error: false,
            error_text: None,
            leaf_uuid: None,
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(Some(rec)) = mgr.journal().get_session(sid)
                && rec.provider == "claude"
                && rec.staged_switch.is_none()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let committed = mgr.journal().get_session(sid).unwrap().unwrap();
        assert_eq!(
            committed.provider, "claude",
            "staged switch must auto-commit after turn ends"
        );
        assert_eq!(committed.model.as_deref(), Some("claude-opus-4-6"));
        assert!(committed.staged_switch.is_none());

        // 6. ClearBotChat: bumps runtime_fence, appends context_clear divider, keeps history, stays AtRest.
        let fence_before = committed.runtime_fence;
        let BotRpcResponse::BotChatState(cleared) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::ClearBotChat {
                bot_id: bot.id.clone(),
                session_id: sid,
            },
        ) else {
            panic!("expected BotChatState");
        };
        assert_eq!(cleared.lifecycle, BotSessionLifecycle::AtRest);
        assert!(cleared.runtime_fence > fence_before);
        let after_clear = reg.chat_poll(sid, 0);
        assert!(
            after_clear
                .items
                .iter()
                .any(|i| i.tool_name == "krill:divider:context_clear"),
            "context_clear divider missing: {:?}",
            after_clear.items
        );
        assert!(
            after_clear
                .items
                .iter()
                .any(|i| i.text == "Design the migration plan"),
            "prior history must remain visible above context_clear divider"
        );

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn v0520_bidirectional_sync_update_bot_idle_eviction_and_boot_recovery() {
        let state = std::env::temp_dir().join(format!(
            "krilld-v0520-sync-evict-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        // Exercise binary override setter/clearer on all platforms.
        mgr.set_structured_binary_override_for_test("claude", Some(PathBuf::from("/nonexistent")));
        mgr.set_structured_binary_override_for_test("claude", None);

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Sync Bot".to_owned(),
                description: "sync test".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: Some("medium".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // Open Home + 1 sibling side chat, both AtRest.
        let BotRpcResponse::SessionStarted {
            session_id: home_sid,
            ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected Home SessionStarted");
        };
        let BotRpcResponse::SessionStarted {
            session_id: side_sid,
            ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into()],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected Side SessionStarted");
        };
        assert_ne!(home_sid, side_sid);

        // Attach live idle driver on home_sid while side_sid stays AtRest.
        let drv = MockStructuredDriver::new("claude", 9201, Some("claude-sync-1"));
        mgr.structured().attach_driver(
            home_sid,
            "claude",
            None,
            Arc::clone(&drv) as Arc<dyn structured::StructuredDriver>,
        );
        mgr.journal()
            .update_session_lifecycle(
                home_sid,
                Some(BotEngineMode::Structured),
                BotSessionLifecycle::Live,
                FieldPatch::Unchanged,
                now_ms(),
            )
            .unwrap();

        // 1. UpdateBot(model, effort, permission_mode) pushes live RPC to idle home_sid AND bulk-updates AtRest side_sid!
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Set("claude-opus-4-6".to_owned()),
                effort: FieldPatch::Set("high".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Manual),
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        assert_eq!(
            drv.set_models.lock().unwrap().as_slice(),
            &["claude-opus-4-6"]
        );
        assert_eq!(drv.set_efforts.lock().unwrap().as_slice(), &["high"]);
        assert_eq!(
            drv.set_perms.lock().unwrap().as_slice(),
            &[krill_proto::agent::Permission::Manual]
        );
        assert!(
            !drv.shutdown_called.load(Ordering::Relaxed),
            "model/effort/permission sync must NOT restart live structured driver"
        );
        let side_rec = mgr.journal().get_session(side_sid).unwrap().unwrap();
        assert_eq!(side_rec.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(side_rec.effort.as_deref(), Some("high"));
        assert_eq!(
            side_rec.permission_mode,
            Some(krill_proto::agent::Permission::Manual)
        );

        // 2. keep_session_picks_on_bot updates BotStore + sibling AtRest when provider matches,
        //    and does NOT clobber BotStore when provider differs.
        sync::keep_session_picks_on_bot(
            mgr,
            &bot.id,
            home_sid,
            "claude",
            &FieldPatch::Set("claude-haiku-4-5".to_owned()),
            &FieldPatch::Set("low".to_owned()),
            None,
            now_ms(),
        );
        let updated_bot = mgr.store().get_bot(&bot.id).unwrap().unwrap();
        assert_eq!(updated_bot.model.as_deref(), Some("claude-haiku-4-5"));
        assert_eq!(updated_bot.effort.as_deref(), Some("low"));
        assert_eq!(
            mgr.journal()
                .get_session(side_sid)
                .unwrap()
                .unwrap()
                .model
                .as_deref(),
            Some("claude-haiku-4-5")
        );
        sync::keep_session_picks_on_bot(
            mgr,
            &bot.id,
            side_sid,
            "codex",
            &FieldPatch::Set("gpt-5.4".to_owned()),
            &FieldPatch::Set("high".to_owned()),
            None,
            now_ms(),
        );
        assert_eq!(
            mgr.store()
                .get_bot(&bot.id)
                .unwrap()
                .unwrap()
                .model
                .as_deref(),
            Some("claude-haiku-4-5"),
            "different-provider session pick must NEVER clobber BotStore"
        );

        // 3. Idle eviction: Never skips; busy skips; idle (`Duration::ZERO`) evicts back to AtRest retaining journal!
        mgr.set_idle_stop_override_for_test(IdleStopTestOverride::Never);
        assert!(
            mgr.maybe_evict_idle_structured_sessions(now_ms())
                .is_empty()
        );
        drv.idle.store(false, Ordering::Relaxed);
        mgr.set_idle_stop_override_for_test(IdleStopTestOverride::After(Duration::ZERO));
        assert!(
            mgr.maybe_evict_idle_structured_sessions(now_ms())
                .is_empty()
        );
        drv.idle.store(true, Ordering::Relaxed);
        let evicted = mgr.maybe_evict_idle_structured_sessions(now_ms());
        assert_eq!(evicted, vec![home_sid]);
        assert!(drv.shutdown_called.load(Ordering::Relaxed));
        assert_eq!(
            mgr.journal()
                .get_session(home_sid)
                .unwrap()
                .unwrap()
                .lifecycle,
            BotSessionLifecycle::AtRest
        );

        // 4. UpdateBot(agent_id) on journal-backed sessions NEVER nukes history!
        mgr.journal()
            .append_item(
                home_sid,
                &journal::JournalItemInput {
                    item_key: "hist:1".to_owned(),
                    turn_id: "h1".to_owned(),
                    fence: 1,
                    kind: journal::JournalItemKind::User,
                    text: "keep this history".to_owned(),
                    title: String::new(),
                    tool_name: String::new(),
                    tool_id: String::new(),
                    file_path: String::new(),
                    is_error: false,
                    multi_select: false,
                    options: Vec::new(),
                    meta_json: "{}".to_owned(),
                },
                now_ms(),
            )
            .unwrap();
        let BotRpcResponse::Bot(switched_bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: Some("codex".to_owned()),
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        assert_eq!(switched_bot.agent_id, "codex");
        let after_agent_update = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(after_agent_update.provider, "codex");
        assert!(
            reg.chat_poll(home_sid, 0)
                .items
                .iter()
                .any(|i| i.text == "keep this history"),
            "UpdateBot(agent_id) must NEVER nuke journal chat history"
        );

        // 5. Boot recovery: mark ambiguous `dispatching` submissions failed on boot.
        mgr.journal()
            .create_submission(
                "boot-ambig-1",
                home_sid,
                after_agent_update.runtime_fence,
                "in-flight before crash",
                now_ms(),
            )
            .unwrap();
        mgr.journal()
            .mark_dispatching("boot-ambig-1", now_ms())
            .unwrap();
        assert!(mgr.journal().has_active_submissions(home_sid).unwrap());
        let recovered = mgr
            .journal()
            .fail_ambiguous_dispatching_on_boot("daemon restarted", now_ms())
            .unwrap();
        assert_eq!(recovered.len(), 1);
        assert!(!mgr.journal().has_active_submissions(home_sid).unwrap());

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn v0520_real_fake_claude_stdio_lazy_wake_and_holder_pty_takeover_same_session_id() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::net::UnixStream;

        let state = std::env::temp_dir().join(format!(
            "krilld-v0520-stdio-takeover-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        // Create a real executable fake `claude` binary speaking stream-json NDJSON over stdio
        // (named `claude` so `executable_id` matches `"claude"` for PTY takeover `--resume`).
        let fake_claude = state.join("claude");
        let script = r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv[1:]:
    sys.stdout.write("2.1.299 (Claude Code)\n")
    sys.stdout.flush()
    sys.exit(0)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mtype = msg.get("type")
    if mtype == "control_request":
        req_id = msg.get("request_id", "r1")
        subtype = msg.get("request", {}).get("subtype", "")
        if subtype == "initialize":
            resp = {
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": req_id,
                    "response": {
                        "session_id": "11111111-2222-4333-8444-555555555555",
                        "capabilities": ["set_model", "apply_flag_settings", "interrupt"],
                        "models": [{"value": "claude-sonnet-4-6", "displayName": "Claude Sonnet 4.6", "supportsEffort": True, "supportedEffortLevels": ["low", "medium", "high"]}]
                    }
                }
            }
        else:
            resp = {
                "type": "control_response",
                "response": {"subtype": "success", "request_id": req_id, "response": {"ok": True}}
            }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif mtype == "user":
        sys.stdout.write(json.dumps({
            "type": "assistant",
            "message": {"id": "msg-real-1", "content": [{"type": "text", "text": "Hello from real fake-claude stdio!"}]}
        }) + "\n")
        sys.stdout.write(json.dumps({
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "session_id": "11111111-2222-4333-8444-555555555555"
        }) + "\n")
        sys.stdout.flush()
"#;
        fs::write(&fake_claude, script).unwrap();
        let mut perms = fs::metadata(&fake_claude).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_claude, perms).unwrap();

        let escaped_claude = fake_claude
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        fs::write(
            state.join("agents.toml"),
            format!("[agent.claude]\nname = \"Claude Code\"\nlaunch = [\"{escaped_claude}\"]\n"),
        )
        .unwrap();

        let (daemon_sock, holder_sock) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_sock));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_sock)).unwrap();

        let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&state)));
        reg.bind_self_arc();
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || {
            reg_reader.run_holder(link_for_reader);
        });
        let mgr = reg.bots().unwrap();
        mgr.set_structured_binary_override_for_test("claude", Some(fake_claude.clone()));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Stdio Bot".to_owned(),
                description: "real fake claude".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // 1. Open AtRest (pid == 0), then lazily wake real fake-claude child via prompt.
        let BotRpcResponse::SessionStarted {
            session_id: sid,
            pid: start_pid,
            ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected SessionStarted");
        };
        assert_eq!(start_pid, 0);

        let BotRpcResponse::Ok = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: sid,
                prompt: "ping fake claude".to_owned(),
            },
        ) else {
            panic!("expected Ok from SendBotChatPrompt");
        };

        // Wait for real stdio reply to land in bot-chats.db and serve through ChatPoll.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_reply = false;
        while std::time::Instant::now() < deadline {
            let snap = reg.chat_poll(sid, 0);
            if snap
                .items
                .iter()
                .any(|i| i.text.contains("Hello from real fake-claude stdio!"))
                && !mgr.runtime().turn_running(sid)
            {
                saw_reply = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_reply,
            "expected real fake-claude stdio reply in bot-chats.db"
        );

        // Seed the Claude JSONL transcript in an isolated test `account_home` so
        // `probe_claude_transcript` confirms the native session exists on disk and selects
        // `--resume <uuid>` without writing into the real user `$HOME/.claude/projects/`.
        let fake_claude_home = state.join("claude-home");
        let claude_proj = fake_claude_home.join("projects").join("fake-bot-proj");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("11111111-2222-4333-8444-555555555555.jsonl"),
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Hello\"}]}}\n",
        )
        .unwrap();
        mgr.journal()
            .update_session_options(
                sid,
                FieldPatch::Unchanged,
                FieldPatch::Unchanged,
                None,
                FieldPatch::Set(fake_claude_home.to_string_lossy().into_owned()),
                now_ms(),
            )
            .unwrap();

        // 2. TakeoverBotTerminal reuses the EXACT SAME SessionId and passes `--resume <uuid>`.
        let spawned = Arc::new(Mutex::new(None::<(SessionId, Vec<String>)>));
        let spawned_srv = Arc::clone(&spawned);
        let holder_srv = std::thread::spawn(move || {
            let mut sessions: HashMap<SessionId, (UnixStream, UnixStream)> = HashMap::new();
            while let Some(pkt) = holder_link.recv().unwrap() {
                let msg = ToHolder::decode(pkt.frame()).unwrap();
                match msg {
                    ToHolder::Spawn { req, id, argv, .. } => {
                        let args: Vec<String> = argv
                            .into_iter()
                            .map(|a| String::from_utf8_lossy(&a).into_owned())
                            .collect();
                        *spawned_srv.lock().unwrap() = Some((id, args));
                        let (master, peer) = UnixStream::pair().unwrap();
                        holder_link
                            .send(
                                &FromHolder::Spawned { req, id, pid: 6123 }.encode().unwrap(),
                                &[master.as_fd()],
                            )
                            .unwrap();
                        sessions.insert(id, (master, peer));
                        break;
                    }
                    ToHolder::Terminate { req, id }
                    | ToHolder::Release { req, id }
                    | ToHolder::Kill { req, id, .. } => {
                        sessions.remove(&id);
                        holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .unwrap();
                    }
                    _ => {}
                }
            }
            sessions
        });

        let takeover_resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::TakeoverBotTerminal {
                bot_id: bot.id.clone(),
                session_id: sid,
                force: false,
            },
        );
        let BotRpcResponse::SessionStarted {
            session_id: takeover_sid,
            pid: takeover_pid,
            ..
        } = takeover_resp
        else {
            panic!("expected SessionStarted from TakeoverBotTerminal, got {takeover_resp:?}");
        };
        let _held_sessions = holder_srv.join().unwrap();

        assert_eq!(
            takeover_sid, sid,
            "TakeoverBotTerminal MUST reuse the exact same SessionId"
        );
        assert_eq!(takeover_pid, 6123);
        let (spawned_id, spawned_argv) = spawned.lock().unwrap().clone().expect("holder Spawn");
        assert_eq!(spawned_id, sid);
        let joined = spawned_argv.join(" ");
        assert!(
            joined.contains("--resume") && joined.contains("11111111-2222-4333-8444-555555555555"),
            "takeover PTY spawn must pass --resume <native_uuid>: {joined}"
        );
        let after_takeover = mgr.journal().get_session(sid).unwrap().unwrap();
        assert_eq!(after_takeover.lifecycle, BotSessionLifecycle::PtyTakeover);
        assert_eq!(after_takeover.engine_mode, BotEngineMode::Pty);
        assert!(!mgr.structured().has_live_session(sid));

        mgr.shutdown();
        drop(reg);
        reader_worker.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn web_push_triggers_for_bot_needs_reply_permission_and_access() {
        use crate::mobile::push::test_support::{
            decrypt_aes128gcm_for_test, generate_test_subscriber_keys, spawn_mock_push_server,
        };
        use crate::mobile::push::{PushCategory, PushNotification, WebPushService};

        let state = std::env::temp_dir().join(format!(
            "krilld-bot-web-push-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let push_svc = Arc::new(WebPushService::new_for_test(Some(&state), true));
        reg.init_web_push_for_test(Arc::clone(&push_svc));
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Deploy Bot".to_owned(),
                description: "push test bot".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Manual),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("CreateBot failed");
        };

        // Helper to subscribe a fresh single-shot subscriber keypair to a 1-request mock server
        // and verify full RFC 8291 decryption + Urgency header.
        let run_one_trigger = |dev: &str, trigger: &dyn Fn()| -> (PushNotification, String) {
            let (ua_priv, ua_pub, auth_secret, sub_keys) = generate_test_subscriber_keys();
            let (base_url, captured, server) = spawn_mock_push_server(vec![201]);
            push_svc
                .subscribe(dev, &format!("{base_url}/push/{dev}"), &sub_keys, None)
                .unwrap();
            trigger();
            server.join().unwrap();
            push_svc.unsubscribe(dev, None).unwrap();
            let reqs = captured.lock().unwrap().clone();
            assert_eq!(reqs.len(), 1, "expected 1 push for {dev}");
            let urgency = reqs[0].headers.get("urgency").cloned().unwrap_or_default();
            let plain = decrypt_aes128gcm_for_test(&reqs[0].body, ua_priv, &ua_pub, &auth_secret);
            let parsed: PushNotification = serde_json::from_slice(&plain).unwrap();
            (parsed, urgency)
        };

        // 1. Bot Item entering `NeedsYou` -> `bot_needs` (Urgency: high) with `#/bots/<bot>/item/<uid>`.
        let created_uid = Mutex::new(String::new());
        let (needs_push, needs_urgency) = run_one_trigger("dev-needs", &|| {
            let BotRpcResponse::Item(item) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "Production rollout".to_owned(),
                    description: Some("Approve v0.5.21 tag?".to_owned()),
                    done_means: None,
                    status: Some(BotItemStatus::NeedsYou),
                    links: Vec::new(),
                    waiting_reason: Some("Need sign-off before deploy".to_owned()),
                })),
            ) else {
                panic!("CreateItem failed");
            };
            *created_uid.lock().unwrap() = item.uid;
        });
        let item_uid = created_uid.lock().unwrap().clone();
        assert_eq!(needs_urgency, "high");
        assert_eq!(needs_push.category, PushCategory::BotNeeds);
        assert_eq!(needs_push.title, "Deploy Bot");
        assert!(needs_push.body.contains("Production rollout"));
        assert_eq!(
            needs_push.hash,
            format!("#/bots/{}/item/{item_uid}", bot.id.as_str())
        );
        assert_eq!(needs_push.bot_id.as_deref(), Some(bot.id.as_str()));
        assert_eq!(needs_push.item_uid.as_deref(), Some(item_uid.as_str()));

        // Start an AtRest structured bot chat session so we can drive PermissionRequested & TurnFinished.
        let BotRpcResponse::SessionStarted {
            session_id: sid, ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("StartBotSession failed");
        };
        let sink = mgr
            .structured()
            .session_event_sink(sid, "claude".to_owned(), None);

        // 2. Bot Structured PermissionRequested -> `bot_permission` (Urgency: high).
        let (perm_push, perm_urgency) = run_one_trigger("dev-perm", &|| {
            sink(structured::StructuredEvent::PermissionRequested {
                session_id: sid,
                req: structured::StructuredPendingPrompt {
                    request_id: "perm-push-1".to_owned(),
                    kind: "permission".to_owned(),
                    title: "Run deploy script".to_owned(),
                    text: "cargo release --execute".to_owned(),
                    tool_name: "Bash".to_owned(),
                    options: Vec::new(),
                    multi_select: false,
                },
            });
        });
        assert_eq!(perm_urgency, "high");
        assert_eq!(perm_push.category, PushCategory::BotPermission);
        assert_eq!(perm_push.title, "Deploy Bot");
        assert!(perm_push.body.contains("Run deploy script"));
        assert_eq!(
            perm_push.hash,
            format!("#/bots/{}/chat/{}", bot.id.as_str(), sid.0)
        );
        assert_eq!(perm_push.session_id, Some(sid.0));

        // 3. Quiet turn (`[[KRILL_QUIET]]`) and synthetic divider (`krill:divider:*`) must NOT push;
        //    real long UTF-8 assistant reply pushes `bot_reply` with 120-char UTF-8-safe preview!
        let (reply_push, reply_urgency) = run_one_trigger("dev-reply", &|| {
            // Divider + quiet reply turn -> must be skipped.
            sink(structured::StructuredEvent::ItemCommitted {
                session_id: sid,
                item_key: "div-1".to_owned(),
                turn_id: "t0".to_owned(),
                item: krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::Assistant,
                    text: "krill:divider:context_clear".to_owned(),
                    tool_name: "krill:divider:context_clear".to_owned(),
                    ..Default::default()
                },
            });
            sink(structured::StructuredEvent::ItemCommitted {
                session_id: sid,
                item_key: "quiet-1".to_owned(),
                turn_id: "t0".to_owned(),
                item: krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::Assistant,
                    text: "All quiet.\n[[KRILL_QUIET]]".to_owned(),
                    ..Default::default()
                },
            });
            sink(structured::StructuredEvent::TurnFinished {
                session_id: sid,
                turn_id: "t0".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            });

            // Real multi-byte UTF-8 reply (> 120 chars) -> triggers `bot_reply`.
            let long_korean = format!("배포 점검 완료: {}", "안전하게 통과했습니다 ".repeat(15));
            sink(structured::StructuredEvent::ItemCommitted {
                session_id: sid,
                item_key: "reply-1".to_owned(),
                turn_id: "t1".to_owned(),
                item: krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::Assistant,
                    text: long_korean,
                    ..Default::default()
                },
            });
            sink(structured::StructuredEvent::TurnFinished {
                session_id: sid,
                turn_id: "t1".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            });
        });
        assert_eq!(reply_urgency, "normal");
        assert_eq!(reply_push.category, PushCategory::BotReply);
        assert_eq!(reply_push.title, "Deploy Bot");
        assert!(reply_push.body.starts_with("배포 점검 완료:"));
        assert!(reply_push.body.ends_with('…'));
        assert!(reply_push.body.chars().count() <= 121);
        assert_eq!(
            reply_push.hash,
            format!("#/bots/{}/chat/{}", bot.id.as_str(), sid.0)
        );
        assert_eq!(reply_push.session_id, Some(sid.0));

        // 4. New pending Bot Access Request triggers `bot_access` with `#/bots/<bot_id>`.
        let bridge = DaemonConnectorBridge {
            registry: Arc::downgrade(&reg),
            manager: Arc::downgrade(mgr),
        };
        let (access_push, access_urgency) = run_one_trigger("dev-access", &|| {
            let decision = bridge
                .check_or_request_access_with_workspace(
                    &bot.id,
                    ExternalSource::Telegram,
                    None,
                    "tg-999",
                    "Alice",
                    "chat-42",
                )
                .unwrap();
            assert!(matches!(decision, AccessDecision::Pending(_)));
        });
        assert_eq!(access_urgency, "normal");
        assert_eq!(access_push.category, PushCategory::BotAccess);
        assert_eq!(access_push.title, "Deploy Bot");
        assert!(access_push.body.contains("Alice"));
        assert!(access_push.body.contains("Telegram"));
        assert_eq!(access_push.hash, format!("#/bots/{}", bot.id.as_str()));

        push_svc.shutdown();
        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn v0522_daemon_core_structured_lifecycle_routing_and_recovery_regressions() {
        let state = temp_state("v0522-daemon-core");
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Alpha Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Structured bot".to_owned(),
                emoji: None,
                avatar: None,
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Manual),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // 1. Create AtRest Home + secondary Chat sessions.
        let home_sid = mgr
            .create_at_rest_bot_session(
                &reg,
                &bot,
                None,
                BotSessionKind::Home,
                None,
                None,
                now_ms(),
            )
            .unwrap();
        let side_sid = mgr
            .create_at_rest_bot_session(
                &reg,
                &bot,
                None,
                BotSessionKind::Chat,
                None,
                None,
                now_ms(),
            )
            .unwrap();

        // 2. `#103-#11`: `SessionInitialized` emitted BEFORE `attach_driver` preserves isolated
        //    `account_home` so zero-loss switch-back succeeds!
        let acct_dir = state.join("claude-acct-iso");
        fs::create_dir_all(&acct_dir).unwrap();
        let acct_str = acct_dir.to_string_lossy().into_owned();
        mgr.journal()
            .update_session_options(
                home_sid,
                FieldPatch::Unchanged,
                FieldPatch::Unchanged,
                None,
                FieldPatch::Set(acct_str.clone()),
                now_ms(),
            )
            .unwrap();
        let pre_attach_sink = mgr.structured().session_event_sink(
            home_sid,
            "claude".to_owned(),
            Some(acct_dir.clone()),
        );
        pre_attach_sink(structured::StructuredEvent::SessionInitialized {
            session_id: home_sid,
            provider: "claude".to_owned(),
            native_id: "claude-iso-1".to_owned(),
            account_home: Some(acct_dir.clone()),
            models: Vec::new(),
            capabilities: Vec::new(),
        });
        let rec_iso = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(
            rec_iso
                .provider_handles
                .last()
                .and_then(|h| h.account_home.as_deref()),
            Some(acct_str.as_str()),
            "SessionInitialized before attach_driver must persist account_home"
        );

        // Attach mock drivers for Home and Side chat.
        let home_drv = MockStructuredDriver::new("claude", 9101, Some("claude-iso-1"));
        mgr.structured().attach_driver(
            home_sid,
            "claude",
            Some(acct_dir),
            Arc::clone(&home_drv) as _,
        );
        let side_drv = MockStructuredDriver::new("claude", 9102, Some("claude-side-1"));
        mgr.structured()
            .attach_driver(side_sid, "claude", None, Arc::clone(&side_drv) as _);

        // 3. `#103-#5`: `open_specific_bot_session_in` handles AtRest/Structured Home & secondary Chat.
        assert_eq!(
            mgr.open_specific_bot_session_in(&reg, &bot.id, home_sid, None)
                .unwrap(),
            (home_sid, 9101)
        );
        assert_eq!(
            mgr.open_specific_bot_session_in(&reg, &bot.id, side_sid, None)
                .unwrap(),
            (side_sid, 9102)
        );
        let (opened_side, opened_pid) = mgr
            .open_specific_bot_session_in(&reg, &bot.id, side_sid, Some("hello secondary"))
            .unwrap();
        assert_eq!((opened_side, opened_pid), (side_sid, 9102));
        assert_eq!(side_drv.sent_prompts.lock().unwrap().len(), 1);
        side_drv.idle.store(true, Ordering::Relaxed);
        mgr.structured()
            .session_event_sink(side_sid, "claude".to_owned(), None)(
            structured::StructuredEvent::TurnFinished {
                session_id: side_sid,
                turn_id: "t-side-1".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            },
        );

        // 4. `#103-#14`: `send_bot_mail_from_session` wakes structured Home (no duplicate PTY)
        //    and `wake_bot_for_item_answer` delivers directly into structured secondary Chat!
        mgr.send_bot_mail_from_session(
            &reg,
            None,
            "owner",
            bot.slug.as_str(),
            "Deploy check",
            "Please verify",
            None,
        )
        .unwrap();
        assert_eq!(home_drv.sent_prompts.lock().unwrap().len(), 1);
        assert!(
            home_drv.sent_prompts.lock().unwrap()[0]
                .1
                .contains("Deploy check")
        );
        home_drv.idle.store(true, Ordering::Relaxed);
        mgr.structured()
            .session_event_sink(home_sid, "claude".to_owned(), None)(
            structured::StructuredEvent::TurnFinished {
                session_id: home_sid,
                turn_id: "t-mail-1".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            },
        );

        let BotRpcResponse::Item(created_item) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: bot.id.clone(),
                title: "Approve release".to_owned(),
                description: Some("Ship v0.5.22?".to_owned()),
                done_means: None,
                status: Some(BotItemStatus::NeedsYou),
                links: Vec::new(),
                waiting_reason: None,
            })),
        ) else {
            panic!("expected Item");
        };
        let item_outcome = items::AnswerItemOutcome {
            item: *created_item,
            origin_session_id: Some(side_sid),
            answer_summary: "Ship it".to_owned(),
            should_wake_bot: true,
        };
        mgr.wake_bot_for_item_answer(&reg, &item_outcome, now_ms())
            .unwrap();
        assert_eq!(
            side_drv.sent_prompts.lock().unwrap().len(),
            2,
            "item answer must route directly to structured secondary Chat, not Home"
        );
        assert!(
            side_drv.sent_prompts.lock().unwrap()[1]
                .1
                .contains("Ship it")
        );
        side_drv.idle.store(true, Ordering::Relaxed);
        mgr.structured()
            .session_event_sink(side_sid, "claude".to_owned(), None)(
            structured::StructuredEvent::TurnFinished {
                session_id: side_sid,
                turn_id: "t-side-2".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            },
        );

        // 5. `#103-#4`: Structured rate-limit auto-continue wakes paused structured session and
        //    clears `has_pending_rate_limit_pauses()`.
        mgr.runtime()
            .set_rate_limit_pause(home_sid, Some(1_000), 900);
        assert!(mgr.runtime().has_pending_rate_limit_pauses());
        let empty_accounts = krill_proto::usage::AccountsSnapshot::default();
        let continued = mgr.poll_rate_limit_auto_continues_in(&reg, true, &empty_accounts, 1_500);
        assert_eq!(continued, vec![home_sid]);
        assert!(!mgr.runtime().has_pending_rate_limit_pauses());
        assert_eq!(home_drv.sent_prompts.lock().unwrap().len(), 2);
        home_drv.idle.store(true, Ordering::Relaxed);
        mgr.structured()
            .session_event_sink(home_sid, "claude".to_owned(), None)(
            structured::StructuredEvent::TurnFinished {
                session_id: home_sid,
                turn_id: "t-rl-1".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            },
        );

        // 6. `#103-#7` & `#103-#18`: failed `set_permission_mode` does NOT overwrite journal
        //    permission_mode; `FieldPatch::Clear` on model/effort clears journal and recycles idle driver!
        home_drv.fail_permission.store(true, Ordering::Relaxed);
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        let rec_perm = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(
            rec_perm.permission_mode,
            Some(krill_proto::agent::Permission::Manual),
            "failed set_permission_mode must NOT silently persist Yolo in journal"
        );
        home_drv.fail_permission.store(false, Ordering::Relaxed);

        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Clear,
                effort: FieldPatch::Clear,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        let rec_cleared = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(rec_cleared.model, None);
        assert_eq!(rec_cleared.effort, None);
        assert_eq!(rec_cleared.lifecycle, BotSessionLifecycle::AtRest);
        assert!(
            home_drv.shutdown_called.load(Ordering::Relaxed),
            "FieldPatch::Clear must recycle idle live driver so stale model/effort cannot linger"
        );

        // 7. `#103-#12`: `RestartBotSession` works for BOTH explicit `session_id` (live structured)
        //    and `session_id: None` (AtRest Home), parking `AtRest` and preserving `provider_handles`.
        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::RestartBotSession {
                bot_id: bot.id.clone(),
                session_id: Some(side_sid),
            },
        ) {
            BotRpcResponse::SessionStarted {
                session_id, pid, ..
            } => {
                assert_eq!(session_id, side_sid);
                assert_eq!(pid, 0);
            }
            other => panic!("expected SessionStarted for RestartBotSession(Some), got {other:?}"),
        }
        assert!(side_drv.shutdown_called.load(Ordering::Relaxed));
        assert_eq!(
            mgr.journal()
                .get_session(side_sid)
                .unwrap()
                .unwrap()
                .lifecycle,
            BotSessionLifecycle::AtRest
        );

        match mgr.handle_rpc(
            &reg,
            BotRpcRequest::RestartBotSession {
                bot_id: bot.id.clone(),
                session_id: None,
            },
        ) {
            BotRpcResponse::SessionStarted {
                session_id, pid, ..
            } => {
                assert_eq!(session_id, home_sid);
                assert_eq!(pid, 0);
            }
            other => panic!("expected SessionStarted for RestartBotSession(None), got {other:?}"),
        }
        assert!(
            !mgr.journal()
                .get_session(home_sid)
                .unwrap()
                .unwrap()
                .provider_handles
                .is_empty(),
            "RestartBotSession must preserve provider_handles"
        );

        // 8. `#103-#15`: Group structured turn runs `on_bound` BEFORE stdin write, binds exact
        //    queued `turn_seq` when busy, and runs `on_rollback` on write failure!
        let grp_sid = mgr
            .create_at_rest_bot_session(
                &reg,
                &bot,
                None,
                BotSessionKind::Group,
                None,
                Some(("grp-1".to_owned(), "thr-1".to_owned())),
                now_ms(),
            )
            .unwrap();
        let grp_drv = MockStructuredDriver::new("claude", 9103, Some("claude-grp-1"));
        let events_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let order_for_send = Arc::clone(&events_order);
        *grp_drv.on_send.lock().unwrap() = Some(Box::new(move || {
            order_for_send
                .lock()
                .unwrap()
                .push("send_prompt".to_owned());
        }));
        mgr.structured()
            .attach_driver(grp_sid, "claude", None, Arc::clone(&grp_drv) as _);
        let order_for_bound = Arc::clone(&events_order);
        let mut bound_cb = |s: SessionId, seq: u64| {
            order_for_bound
                .lock()
                .unwrap()
                .push(format!("on_bound:{}:{seq}", s.0));
        };
        let (sid1, seq1, _) = mgr
            .deliver_group_turn_in(
                &reg,
                &bot.id,
                "grp-1",
                "thr-1",
                "turn one",
                now_ms(),
                Some(&mut bound_cb),
                None,
            )
            .unwrap();
        assert_eq!(sid1, grp_sid);
        assert_eq!(
            events_order.lock().unwrap().as_slice(),
            &[
                format!("on_bound:{}:{seq1}", grp_sid.0),
                "send_prompt".to_owned()
            ],
            "on_bound must execute BEFORE send_prompt writes to stdin"
        );

        // Second group turn while turn 1 is still running: must enqueue and bind `seq2 > seq1`!
        let mut queued_bound = None;
        let mut bound_cb2 = |s: SessionId, seq: u64| {
            queued_bound = Some((s, seq));
        };
        let (sid2, seq2, _) = mgr
            .deliver_group_turn_in(
                &reg,
                &bot.id,
                "grp-1",
                "thr-1",
                "turn two queued",
                now_ms(),
                Some(&mut bound_cb2),
                None,
            )
            .unwrap();
        assert_eq!(sid2, grp_sid);
        assert!(
            seq2 > seq1,
            "queued seq ({seq2}) must be > active seq ({seq1})"
        );
        assert_eq!(queued_bound, Some((grp_sid, seq2)));

        // Rollback test: clear active turn, fail stdin write -> `on_rollback` must fire!
        mgr.runtime()
            .clear_session_turn_state_for_clear(grp_sid, false);
        grp_drv.fail_send.store(true, Ordering::Relaxed);
        let mut rolled_back = None;
        let mut bound_cb3 = |_s: SessionId, _seq: u64| {};
        let mut rollback_cb3 = |s: SessionId, seq: u64| {
            rolled_back = Some((s, seq));
        };
        let fail_res = mgr.deliver_group_turn_in(
            &reg,
            &bot.id,
            "grp-1",
            "thr-1",
            "turn three fail",
            now_ms(),
            Some(&mut bound_cb3),
            Some(&mut rollback_cb3),
        );
        assert!(fail_res.is_err());
        assert!(
            rolled_back.is_some(),
            "on_rollback must run when send_prompt fails after on_bound"
        );

        // 9. `#103-#17`: Orphaned `'queued'` submission reconciled cleanly on boot.
        mgr.journal()
            .create_submission("orphan-q-1", home_sid, 1, "orphan prompt", now_ms())
            .unwrap();
        assert!(mgr.journal().has_active_submissions(home_sid).unwrap());
        let reconciled = mgr
            .journal()
            .fail_orphaned_queued_on_boot("boot reconcile", now_ms())
            .unwrap();
        assert_eq!(reconciled.len(), 1);
        assert!(!mgr.journal().has_active_submissions(home_sid).unwrap());

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    #[cfg(unix)]
    fn v0523_update_bot_legacy_pty_promotes_in_place_without_reset_chat_or_losing_session() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::os::unix::net::UnixStream;

        let state = temp_state("v0523-legacy-pty-promote");
        fs::create_dir_all(&state).unwrap();

        let (daemon_sock, holder_sock) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_sock));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_sock)).unwrap();

        let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&state)));
        reg.bind_self_arc();
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || {
            reg_reader.run_holder(link_for_reader);
        });
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Legacy Switch Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "legacy PTY promotion".to_owned(),
                emoji: None,
                avatar: None,
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // 1. Seed a journal-backed structured chat AND a legacy pre-v0.5.20 non-journal live PTY binding.
        let structured_sid = mgr
            .create_at_rest_bot_session(
                &reg,
                &bot,
                None,
                BotSessionKind::Chat,
                None,
                None,
                now_ms(),
            )
            .unwrap();
        mgr.journal()
            .append_item(
                structured_sid,
                &journal::JournalItemInput {
                    item_key: "u-struct-1".to_owned(),
                    turn_id: "t-s1".to_owned(),
                    fence: 1,
                    kind: journal::JournalItemKind::User,
                    text: "Structured history survives".to_owned(),
                    title: String::new(),
                    tool_name: String::new(),
                    tool_id: String::new(),
                    file_path: String::new(),
                    is_error: false,
                    multi_select: false,
                    options: Vec::new(),
                    meta_json: "{}".to_owned(),
                },
                now_ms(),
            )
            .unwrap();

        let legacy_sid = SessionId(7741);
        let _legacy_peer = reg
            .insert_mock_live_session_for_test(legacy_sid, state.clone())
            .unwrap();
        lock(mgr.runtime.sessions_for_test()).insert(
            legacy_sid,
            runtime::BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 7741,
                label: "Legacy Home".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: now_ms(),
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        assert!(
            mgr.journal().get_session(legacy_sid).unwrap().is_none(),
            "precondition: legacy_sid has no bot-chats.db row before UpdateBot"
        );

        let holder_events = Arc::new(Mutex::new(Vec::<String>::new()));
        let holder_events_srv = Arc::clone(&holder_events);
        let holder_srv = std::thread::spawn(move || {
            let mut sessions: HashMap<SessionId, (UnixStream, UnixStream)> = HashMap::new();
            while let Some(pkt) = holder_link.recv().unwrap() {
                let msg = ToHolder::decode(pkt.frame()).unwrap();
                match msg {
                    ToHolder::Terminate { req, id } => {
                        sessions.remove(&id);
                        holder_events_srv
                            .lock()
                            .unwrap()
                            .push(format!("terminate:{}", id.0));
                        holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .unwrap();
                        holder_link
                            .send(&FromHolder::Exited { id, status: 0 }.encode().unwrap(), &[])
                            .unwrap();
                        break;
                    }
                    ToHolder::Spawn { req, id, .. } => {
                        holder_events_srv
                            .lock()
                            .unwrap()
                            .push(format!("spawn:{}", id.0));
                        let (master, peer) = UnixStream::pair().unwrap();
                        holder_link
                            .send(
                                &FromHolder::Spawned { req, id, pid: 9999 }.encode().unwrap(),
                                &[master.as_fd()],
                            )
                            .unwrap();
                        sessions.insert(id, (master, peer));
                    }
                    ToHolder::Kill { req, id, .. } | ToHolder::Release { req, id } => {
                        sessions.remove(&id);
                        holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .unwrap();
                    }
                    _ => {}
                }
            }
            sessions
        });

        // 2. Switch bot provider from `claude` -> `agy` via UpdateBot!
        let BotRpcResponse::Bot(updated_bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: Some("agy".to_owned()),
                model: FieldPatch::Clear,
                effort: FieldPatch::Clear,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot from UpdateBot");
        };
        assert_eq!(updated_bot.agent_id, "agy");
        let _held_sessions = holder_srv.join().unwrap();

        // 3. Assert ZERO `reset_chat`, legacy SessionId + binding 100% preserved, promoted into
        //    `bot-chats.db` as Structured `AtRest`, and ZERO PTY spawns!
        assert!(
            !mgr.runtime().was_recently_reset_home(legacy_sid, &bot.id),
            "UpdateBot(agent_id) must NEVER call reset_chat on legacy bindings"
        );
        assert!(
            mgr.runtime().session_belongs_to_bot(legacy_sid, &bot.id),
            "legacy SessionId binding must remain bound to bot"
        );
        assert!(
            !reg.is_session_closed(legacy_sid),
            "kill_bot_session_keep_id must NOT mark legacy SessionId closed"
        );
        let promoted = mgr
            .journal()
            .get_session(legacy_sid)
            .unwrap()
            .expect("legacy binding must be promoted into bot-chats.db");
        assert_eq!(promoted.provider, "agy");
        assert_eq!(promoted.engine_mode, BotEngineMode::Structured);
        assert_eq!(promoted.lifecycle, BotSessionLifecycle::AtRest);
        assert!(
            promoted.runtime_fence >= 2,
            "runtime_fence must advance after provider switch"
        );
        assert!(
            promoted
                .provider_handoff
                .as_ref()
                .is_some_and(|h| h.context_required
                    && h.from_provider == "claude"
                    && h.to_provider == "agy"),
            "promoted legacy session must record handoff claude -> agy: {:?}",
            promoted.provider_handoff
        );

        let struct_after = mgr.journal().get_session(structured_sid).unwrap().unwrap();
        assert_eq!(struct_after.provider, "agy");
        assert_eq!(struct_after.engine_mode, BotEngineMode::Structured);
        assert!(
            reg.chat_poll(structured_sid, 0)
                .items
                .iter()
                .any(|i| i.text == "Structured history survives"),
            "structured chat history must remain intact"
        );

        let evs = holder_events.lock().unwrap().clone();
        assert!(
            evs.iter().any(|e| e == "terminate:7741"),
            "expected backend legacy PTY to stop cleanly: {evs:?}"
        );
        assert!(
            !evs.iter().any(|e| e.starts_with("spawn:")),
            "UpdateBot provider switch must NEVER spawn a replacement PTY: {evs:?}"
        );

        mgr.shutdown();
        drop(reg);
        reader_worker.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn v0523_cross_provider_in_place_switching_across_claude_codex_agy_opencode_pi() {
        let state = temp_state("v0523-five-provider-switch");
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Polyglot Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "5-provider switch continuity".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let BotRpcResponse::SessionStarted {
            session_id: sid,
            pid,
            ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected SessionStarted");
        };
        assert_eq!(pid, 0);

        let chain: [(&'static str, &str, &str); 5] = [
            ("claude", "claude-handle-1", "Turn 1 on Claude"),
            ("codex", "codex-thread-2", "Turn 2 on Codex"),
            ("agy", "agy-acp-3", "Turn 3 on Antigravity"),
            ("opencode", "opencode-acp-4", "Turn 4 on OpenCode"),
            ("pi", "/tmp/pi-session-5.jsonl", "Turn 5 on Pi"),
        ];

        let mut last_fence = 0u64;
        for (idx, (provider, native_id, prompt_text)) in chain.iter().enumerate() {
            if idx > 0 {
                let BotRpcResponse::BotChatState(switched) = mgr.handle_rpc(
                    &reg,
                    BotRpcRequest::SwitchBotSessionAgent {
                        bot_id: bot.id.clone(),
                        session_id: sid,
                        target_agent_id: (*provider).to_owned(),
                        model: None,
                        effort: None,
                        permission_mode: None,
                    },
                ) else {
                    panic!("expected BotChatState switching to {provider}");
                };
                assert_eq!(switched.session_id, sid, "SessionId must NEVER change");
                assert_eq!(switched.active_agent_id, *provider);
                assert_eq!(switched.engine_mode, BotEngineMode::Structured);
                assert_eq!(switched.lifecycle, BotSessionLifecycle::AtRest);
                assert!(
                    switched.runtime_fence > last_fence,
                    "runtime_fence must advance on {provider}"
                );
                last_fence = switched.runtime_fence;
                let (prev_provider, prev_native_id, _) = chain[idx - 1];
                let after_switch = mgr.journal().get_session(sid).unwrap().unwrap();
                assert!(
                    after_switch.provider_handoff.as_ref().is_some_and(|h| {
                        h.context_required
                            && h.previous_handles.iter().any(|ph| {
                                ph.provider == prev_provider && ph.native_id == prev_native_id
                            })
                    }),
                    "switch {prev_provider} -> {provider} must preserve prior handle in handoff chain: {:?}",
                    after_switch.provider_handoff
                );
            } else {
                last_fence = mgr
                    .journal()
                    .get_session(sid)
                    .unwrap()
                    .unwrap()
                    .runtime_fence;
            }

            let drv = MockStructuredDriver::new(
                provider,
                9500 + u32::try_from(idx).unwrap(),
                Some(native_id),
            );
            mgr.structured().attach_driver(
                sid,
                provider,
                None,
                Arc::clone(&drv) as Arc<dyn structured::StructuredDriver>,
            );
            let sink = mgr
                .structured()
                .session_event_sink(sid, (*provider).to_owned(), None);
            sink(structured::StructuredEvent::SessionInitialized {
                session_id: sid,
                provider: (*provider).to_owned(),
                native_id: (*native_id).to_owned(),
                account_home: None,
                models: Vec::new(),
                capabilities: Vec::new(),
            });
            let after_init = mgr.journal().get_session(sid).unwrap().unwrap();
            assert!(
                after_init
                    .provider_handles
                    .iter()
                    .any(|h| h.provider == *provider && h.native_id == *native_id),
                "SessionInitialized must persist active provider handle for {provider}"
            );

            let BotRpcResponse::Ok = mgr.handle_rpc(
                &reg,
                BotRpcRequest::SendBotChatPrompt {
                    bot_id: bot.id.clone(),
                    session_id: sid,
                    prompt: (*prompt_text).to_owned(),
                },
            ) else {
                panic!("expected Ok sending prompt to {provider}");
            };

            let sent = drv.sent_prompts.lock().unwrap().clone();
            assert_eq!(sent.len(), 1);
            if idx > 0 {
                let prev_prompt = chain[idx - 1].2;
                assert!(
                    sent[0].1.contains(prev_prompt) && sent[0].1.contains(prompt_text),
                    "first turn on {provider} must carry 36K handoff including prior turn '{prev_prompt}': {}",
                    sent[0].1
                );
                let rec = mgr.journal().get_session(sid).unwrap().unwrap();
                assert!(
                    rec.provider_handoff
                        .as_ref()
                        .is_none_or(|h| !h.context_required),
                    "context_required must clear after first turn dispatch on {provider}"
                );
            }

            sink(structured::StructuredEvent::ItemCommitted {
                session_id: sid,
                item_key: format!("asst:{provider}:{idx}"),
                turn_id: format!("t-{idx}"),
                item: krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::Assistant,
                    text: format!("Reply from {provider}"),
                    ..Default::default()
                },
            });
            drv.idle.store(true, Ordering::Relaxed);
            sink(structured::StructuredEvent::TurnFinished {
                session_id: sid,
                turn_id: format!("t-{idx}"),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            });
        }

        // Verify active Pi handle is persisted AND zero-loss switch-back `pi -> agy -> pi`
        // (with 0 turns on agy) restores Pi's handle with `context_required == false`!
        let final_rec = mgr.journal().get_session(sid).unwrap().unwrap();
        assert!(
            final_rec
                .provider_handles
                .iter()
                .any(|h| h.provider == "pi" && h.native_id == "/tmp/pi-session-5.jsonl"),
            "missing active pi handle: {:?}",
            final_rec.provider_handles
        );
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SwitchBotSessionAgent {
                    bot_id: bot.id.clone(),
                    session_id: sid,
                    target_agent_id: "agy".to_owned(),
                    model: None,
                    effort: None,
                    permission_mode: None,
                },
            ),
            BotRpcResponse::BotChatState(_)
        ));
        assert!(matches!(
            mgr.handle_rpc(
                &reg,
                BotRpcRequest::SwitchBotSessionAgent {
                    bot_id: bot.id.clone(),
                    session_id: sid,
                    target_agent_id: "pi".to_owned(),
                    model: None,
                    effort: None,
                    permission_mode: None,
                },
            ),
            BotRpcResponse::BotChatState(_)
        ));
        let restored_pi = mgr.journal().get_session(sid).unwrap().unwrap();
        assert!(
            restored_pi
                .provider_handles
                .iter()
                .any(|h| h.provider == "pi" && h.native_id == "/tmp/pi-session-5.jsonl"),
            "zero-loss switch-back must restore pi handle: {:?}",
            restored_pi.provider_handles
        );
        assert!(
            restored_pi
                .provider_handoff
                .as_ref()
                .is_none_or(|h| !h.context_required),
            "zero-loss switch-back must not require redundant handoff"
        );

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn v0523_start_bot_session_at_rest_structured_for_all_six_new_providers() {
        let state = temp_state("v0523-at-rest-six-providers");
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        for provider in ["agy", "opencode", "pi", "cursor", "omp", "grok"] {
            let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                    name: format!("ZeroPty {provider}"),
                    agent_id: provider.to_owned(),
                    description: "Zero-PTY structured check".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: Some(krill_proto::agent::Permission::Yolo),
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                })),
            ) else {
                panic!("expected Bot for {provider}");
            };

            // StartBotSession with structured/reuse-home capabilities MUST start AtRest Structured with pid == 0!
            let BotRpcResponse::SessionStarted {
                session_id, pid, ..
            } = mgr.handle_rpc(
                &reg,
                BotRpcRequest::WithCapabilities {
                    capabilities: vec![
                        krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                        krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                    ],
                    request: Box::new(BotRpcRequest::StartBotSession {
                        bot_id: bot.id.clone(),
                        cwd: None,
                        prompt: None,
                    }),
                },
            )
            else {
                panic!("expected SessionStarted for {provider}");
            };
            assert_eq!(pid, 0, "{provider} must start AtRest with zero child spawn");
            let rec = mgr
                .journal()
                .get_session(session_id)
                .unwrap()
                .expect("journal session row");
            assert_eq!(rec.provider, provider);
            assert_eq!(rec.engine_mode, BotEngineMode::Structured);
            assert_eq!(rec.lifecycle, BotSessionLifecycle::AtRest);
        }

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    #[cfg(unix)]
    fn v0523_start_bot_session_with_prompt_for_acp_and_pi_uses_zero_holder_pty() {
        use crate::holder::{Holder, link::Link};
        use crate::os::OwnedFd;
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::net::UnixStream;

        let state = temp_state("v0523-zero-pty-prompt-acp-pi");
        fs::create_dir_all(&state).unwrap();

        let fake_agy = state.join("fake-agy");
        let agy_script = r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    m = msg.get("method", "")
    rid = msg.get("id")
    if m == "initialize":
        resp = {"jsonrpc":"2.0","id":rid,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":True,"_meta":{"antigravity":{"systemPrompt":{"append":True}}}}}}
        print(json.dumps(resp), flush=True)
    elif m == "session/new":
        resp = {"jsonrpc":"2.0","id":rid,"result":{"sessionId":"fake-agy-ses-1"}}
        print(json.dumps(resp), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-agy-ses-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hello from Zero-PTY ACP agy!"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":rid,"result":{"stopReason":"end_turn"}}), flush=True)
    elif rid is not None:
        print(json.dumps({"jsonrpc":"2.0","id":rid,"error":{"code":-32601,"message":"method not found"}}), flush=True)
"#;
        fs::write(&fake_agy, agy_script).unwrap();
        let mut p = fs::metadata(&fake_agy).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(&fake_agy, p).unwrap();

        let fake_pi = state.join("fake-pi");
        let pi_script = r#"#!/usr/bin/env python3
import json, sys
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    t = msg.get("type", "")
    rid = msg.get("id", "")
    if t == "get_state":
        print(json.dumps({"id":rid,"type":"response","command":"get_state","success":True,"data":{"sessionId":"fake-pi-ses-1","thinkingLevel":"medium","isStreaming":False}}), flush=True)
    elif t == "get_available_models":
        print(json.dumps({"id":rid,"type":"response","command":"get_available_models","success":True,"data":{"models":[]}}), flush=True)
    elif t == "prompt":
        print(json.dumps({"id":rid,"type":"response","command":"prompt","success":True,"data":{"disposition":"started"}}), flush=True)
        print(json.dumps({"type":"agent_start"}), flush=True)
        print(json.dumps({"type":"message_end","message":{"role":"assistant","responseId":"m1","stopReason":"stop","content":[{"type":"text","text":"Hello from Zero-PTY Pi RPC!"}]}}), flush=True)
        print(json.dumps({"type":"agent_settled","aborted":False}), flush=True)
"#;
        fs::write(&fake_pi, pi_script).unwrap();
        let mut p2 = fs::metadata(&fake_pi).unwrap().permissions();
        p2.set_mode(0o755);
        fs::set_permissions(&fake_pi, p2).unwrap();

        let (daemon_sock, holder_sock) = UnixStream::pair().unwrap();
        holder_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_sock));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_sock)).unwrap();

        let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&state)));
        reg.bind_self_arc();
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || {
            reg_reader.run_holder(link_for_reader);
        });
        let mgr = reg.bots().unwrap();
        mgr.set_structured_binary_override_for_test("agy", Some(fake_agy));
        mgr.set_structured_binary_override_for_test("pi", Some(fake_pi));

        let holder_spawn_count = Arc::new(AtomicU64::new(0));
        let spawn_cnt_srv = Arc::clone(&holder_spawn_count);
        let stop_holder = Arc::new(AtomicBool::new(false));
        let stop_holder_srv = Arc::clone(&stop_holder);
        let holder_srv = std::thread::spawn(move || {
            while !stop_holder_srv.load(Ordering::Relaxed) {
                match holder_link.recv() {
                    Ok(Some(pkt)) => {
                        if let Ok(msg) = ToHolder::decode(pkt.frame()) {
                            match msg {
                                ToHolder::Spawn { .. } => {
                                    spawn_cnt_srv.fetch_add(1, Ordering::Relaxed);
                                }
                                ToHolder::Terminate { req, .. }
                                | ToHolder::Release { req, .. }
                                | ToHolder::Kill { req, .. } => {
                                    holder_link
                                        .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                                        .ok();
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        });

        for (provider, expected_reply) in [
            ("agy", "Hello from Zero-PTY ACP agy!"),
            ("pi", "Hello from Zero-PTY Pi RPC!"),
        ] {
            let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
                &reg,
                BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                    name: format!("Live {provider}"),
                    agent_id: provider.to_owned(),
                    description: "Zero-PTY live prompt".to_owned(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: Some(krill_proto::agent::Permission::Yolo),
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                })),
            ) else {
                panic!("expected Bot for {provider}");
            };

            let BotRpcResponse::SessionStarted {
                session_id: sid,
                pid,
                ..
            } = mgr.handle_rpc(
                &reg,
                BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: Some("Say hello".to_owned()),
                },
            )
            else {
                panic!("expected SessionStarted with prompt for {provider}");
            };
            assert!(pid > 0, "{provider} structured stdio driver must spawn");

            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut saw = false;
            while std::time::Instant::now() < deadline {
                let snap = reg.chat_poll(sid, 0);
                if snap.items.iter().any(|i| i.text.contains(expected_reply))
                    && !mgr.runtime().turn_running(sid)
                {
                    saw = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            assert!(
                saw,
                "expected {provider} reply '{expected_reply}' in bot-chats.db"
            );
            let rec = mgr.journal().get_session(sid).unwrap().unwrap();
            assert_eq!(rec.engine_mode, BotEngineMode::Structured);
        }

        assert_eq!(
            holder_spawn_count.load(Ordering::Relaxed),
            0,
            "ZERO krill-holder PTY spawns must occur for ACP/Pi StartBotSession with prompt!"
        );

        stop_holder.store(true, Ordering::Relaxed);
        holder_srv.join().ok();
        mgr.shutdown();
        drop(reg);
        reader_worker.join().ok();
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn bot_rpc_variant_name_is_exhaustive_and_redacted_err_kind_preserves_safe_prefixes() {
        let bid = BotId::new("bot-diag").unwrap();
        // Variants that previously collapsed to wildcard "BotRpc" must emit exact names.
        assert_eq!(
            bot_rpc_variant_name(&BotRpcRequest::RegenerateBotChatTitle {
                bot_id: bid.clone(),
                session_id: SessionId(1),
            }),
            "RegenerateBotChatTitle"
        );
        assert_eq!(
            bot_rpc_variant_name(&BotRpcRequest::GetBotUpcoming {
                bot_id: bid.clone(),
            }),
            "GetBotUpcoming"
        );
        assert_eq!(
            bot_rpc_variant_name(&BotRpcRequest::ListComposioConnections { bot_id: bid }),
            "ListComposioConnections"
        );

        // Long or path-bearing error messages preserve safe prefixes instead of opaque "error".
        assert_eq!(
            redacted_err_kind("failed to open /Users/secret/path/file.json: permission denied"),
            "failed to open"
        );
        let long_msg = "this is a very descriptive error message exceeding sixty four bytes in total length: detail";
        let truncated = redacted_err_kind(long_msg);
        assert_ne!(truncated, "error");
        assert!(truncated.len() <= 64);
        assert!(long_msg.starts_with(truncated));
        assert_eq!(redacted_err_kind("/Users/only/path"), "error");

        // Expected client validation and missing-bot errors are downgraded to debug.
        assert!(is_expected_bot_rpc_error("bot not found: bot-deleted"));
        assert!(is_expected_bot_rpc_error(
            "send a message first to generate a title"
        ));
        assert!(!is_expected_bot_rpc_error(
            "failed to read Composio API key"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn home_auto_rollover_preserves_session_id_records_episode_divider_and_injects_three_tier_preamble()
     {
        use std::os::unix::fs::PermissionsExt as _;

        let state = std::env::temp_dir().join(format!(
            "krilld-auto-rollover-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let argv_dump = state.join("claude-argv.json");
        let fake_claude = state.join("claude");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv[1:]:
    sys.stdout.write("2.1.299 (Claude Code)\n")
    sys.stdout.flush()
    sys.exit(0)

with open({argv_dump:?}, "w", encoding="utf-8") as f:
    json.dump(sys.argv[1:], f)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mtype = msg.get("type")
    if mtype == "control_request":
        req_id = msg.get("request_id", "r1")
        subtype = msg.get("request", {{}}).get("subtype", "")
        if subtype == "initialize":
            resp = {{
                "type": "control_response",
                "response": {{
                    "subtype": "success",
                    "request_id": req_id,
                    "response": {{"models": []}},
                }},
            }}
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
            sys.stdout.write(json.dumps({{
                "type": "system",
                "subtype": "init",
                "session_id": "claude-rollover-new",
            }}) + "\n")
            sys.stdout.flush()
    elif mtype == "user":
        sys.stdout.write(json.dumps({{
            "type": "assistant",
            "message": {{
                "id": "msg-roll-1",
                "role": "assistant",
                "content": [{{"type": "text", "text": "Continued seamlessly in epoch 2."}}],
            }},
        }}) + "\n")
        sys.stdout.write(json.dumps({{
            "type": "result",
            "subtype": "success",
            "result": "Continued seamlessly in epoch 2.",
            "is_error": False,
        }}) + "\n")
        sys.stdout.flush()
"#,
            argv_dump = argv_dump.to_string_lossy()
        );
        fs::write(&fake_claude, script).unwrap();
        let mut perms = fs::metadata(&fake_claude).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_claude, perms).unwrap();

        // Slow summarizer CLI creates a marker file and sleeps 10s. The live send path must
        // NEVER invoke it (0ms deterministic summary only).
        let summarizer_marker = state.join("summarizer-invoked");
        let fail_summarizer = state.join("slow-summarizer.sh");
        fs::write(
            &fail_summarizer,
            format!(
                "#!/bin/sh\ntouch {}\nsleep 10\n",
                summarizer_marker.to_string_lossy()
            ),
        )
        .unwrap();
        let mut sperms = fs::metadata(&fail_summarizer).unwrap().permissions();
        sperms.set_mode(0o755);
        fs::set_permissions(&fail_summarizer, sperms).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();
        mgr.set_structured_binary_override_for_test("claude", Some(fake_claude));
        mgr.set_rollover_summary_cli_override_for_test(Some(fail_summarizer));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Rollover Bot".to_owned(),
                description: "auto rollover test".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: None,
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // Tier 1: MEMORY.md content (must appear exactly once in launched preamble).
        let memory_marker = "MEMORY_FACT_SINGLE_TIMELINE_2026";
        mgr.store()
            .append_memory_fact_line(&bot.id, memory_marker, Some("2026-12-29"), None)
            .unwrap();

        // Tier 2: Active BotItems (working, waiting, needs-you included; done excluded).
        let actor = BotItemActor::Owner { device: None };
        let _w = mgr
            .items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "ACTIVE_WORK_ITEM".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Working),
                    links: Vec::new(),
                    waiting_reason: None,
                },
                &actor,
                1_000,
            )
            .unwrap();
        let _wt = mgr
            .items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "WAITING_WORK_ITEM".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Waiting),
                    links: Vec::new(),
                    waiting_reason: Some("waiting for deploy".to_owned()),
                },
                &actor,
                1_010,
            )
            .unwrap();
        let _ny = mgr
            .items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "NEEDS_YOU_ITEM".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::NeedsYou),
                    links: Vec::new(),
                    waiting_reason: None,
                },
                &actor,
                1_020,
            )
            .unwrap();
        let _dn = mgr
            .items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "DONE_EXCLUDED_ITEM".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Done),
                    links: Vec::new(),
                    waiting_reason: None,
                },
                &actor,
                1_030,
            )
            .unwrap();

        // Open Home structured session (AtRest).
        let BotRpcResponse::SessionStarted {
            session_id: home_sid,
            ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected SessionStarted");
        };

        // Seed epoch 1 conversation, old provider handle, and 75% context usage.
        let ts = now_ms();
        mgr.journal()
            .upsert_provider_handle(
                home_sid,
                journal::ProviderHandle {
                    provider: "claude".to_owned(),
                    native_id: "claude-old-epoch-uuid".to_owned(),
                    leaf_uuid: None,
                    account_home: None,
                    updated_at_ms: ts,
                },
                ts,
            )
            .unwrap();
        for (idx, (kind, text)) in [
            (journal::JournalItemKind::User, "EPOCH1_DECISION_KEEP_HOME"),
            (
                journal::JournalItemKind::Assistant,
                "EPOCH1_ANSWER_PHASE2_READY",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let input = journal::JournalItemInput {
                item_key: format!("seed-{idx}"),
                turn_id: "seed-turn".to_owned(),
                fence: 1,
                kind,
                text: text.to_owned(),
                title: String::new(),
                tool_name: String::new(),
                tool_id: String::new(),
                file_path: String::new(),
                is_error: false,
                multi_select: false,
                options: Vec::new(),
                meta_json: "{}".to_owned(),
            };
            mgr.journal().append_item(home_sid, &input, ts).unwrap();
        }
        mgr.journal()
            .set_context_usage(
                home_sid,
                Some(&krill_proto::agent_history::ContextUsageSnapshot {
                    input_tokens: 55_000,
                    cache_creation_input_tokens: 10_000,
                    cache_read_input_tokens: 10_000,
                    output_tokens: 2_000,
                    context_window_tokens: 100_000,
                    model: "claude-sonnet-4-6".to_owned(),
                    captured_at_ms: ts,
                }),
                ts,
            )
            .unwrap();

        // Sending next turn triggers auto-rollover immediately with deterministic 0ms summary
        // (never invoking the configured CLI summarizer on the send path), persists the owner
        // message FIRST, and succeeds seamlessly under the EXACT SAME session_id.
        let started = std::time::Instant::now();
        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: home_sid,
                prompt: "Continue phase 2".to_owned(),
            },
        );
        let elapsed = started.elapsed();
        assert!(
            matches!(resp, BotRpcResponse::Ok),
            "rollover + send path must not block turn, got {resp:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "send path must not wait on external summarizer CLI (elapsed={elapsed:?})"
        );
        assert!(
            !summarizer_marker.exists(),
            "send path must never invoke external summarizer CLI"
        );

        let rolled = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(rolled.session_id, home_sid);
        assert_eq!(rolled.runtime_fence, 2);
        assert!(
            rolled
                .context_boundary_id
                .starts_with(journal::ROLLOVER_BOUNDARY_PREFIX)
        );
        assert!(rolled.last_owner_message_at_ms >= ts);
        assert!(
            rolled
                .provider_handles
                .iter()
                .all(|h| h.native_id != "claude-old-epoch-uuid"),
            "old epoch provider handle must be reset"
        );

        let episode = mgr.journal().latest_episode(home_sid).unwrap().unwrap();
        assert_eq!(episode.epoch_seq, 1);
        assert_eq!(
            episode.trigger_reason,
            journal::EpisodeTriggerReason::ContextLimit
        );
        assert_eq!(episode.context_usage_pct, Some(75));
        assert!(episode.summary_text.contains("EPOCH1_DECISION_KEEP_HOME"));
        assert!(
            !episode.summary_text.contains("Continue phase 2"),
            "incoming owner message must be excluded from closing episode summary"
        );

        let poll = reg.chat_poll(home_sid, 0);
        assert!(
            poll.items.iter().any(|i| i.text == "Continue phase 2"),
            "pre-persisted owner message must be present in bot_chat_items"
        );
        assert!(
            poll.items
                .iter()
                .any(|i| i.tool_name == journal::DIVIDER_CONTEXT_ROLLOVER),
            "expected DIVIDER_CONTEXT_ROLLOVER in poll items: {:?}",
            poll.items
        );

        // Verify the launched fake claude received all 3 tiers cleanly (with MEMORY.md once!).
        let argv_raw = fs::read_to_string(&argv_dump).expect("fake claude must record argv");
        let argv: Vec<String> = serde_json::from_str(&argv_raw).unwrap();
        let sys_idx = argv
            .iter()
            .position(|a| a == "--append-system-prompt")
            .expect("--append-system-prompt flag missing");
        let preamble = argv
            .get(sys_idx + 1)
            .expect("--append-system-prompt value missing");
        assert_eq!(
            preamble.matches(memory_marker).count(),
            1,
            "MEMORY.md must be injected exactly once: {preamble}"
        );
        assert!(preamble.contains("ACTIVE_WORK_ITEM"));
        assert!(preamble.contains("WAITING_WORK_ITEM"));
        assert!(preamble.contains("NEEDS_YOU_ITEM"));
        assert!(!preamble.contains("DONE_EXCLUDED_ITEM"));
        assert!(preamble.contains("EPOCH1_DECISION_KEEP_HOME"));
        assert!(preamble.contains("EPOCH1_ANSWER_PHASE2_READY"));
        assert!(preamble.contains("<<<\n"));
        assert!(preamble.contains("\n>>>"));
        assert!(!preamble.contains(journal::DIVIDER_CONTEXT_ROLLOVER));

        // Wait briefly for fake claude reply to land in bot-chats.db.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_reply = false;
        while std::time::Instant::now() < deadline {
            if reg
                .chat_poll(home_sid, 0)
                .items
                .iter()
                .any(|i| i.text.contains("Continued seamlessly in epoch 2."))
            {
                saw_reply = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(saw_reply, "expected epoch 2 reply in bot-chats.db");

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn home_rollover_ignores_worker_mail_and_reuses_idle_precomputed_summary() {
        use std::os::unix::fs::PermissionsExt as _;

        let state = std::env::temp_dir().join(format!(
            "krilld-rollover-owner-gap-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(&state).unwrap();

        let argv_dump = state.join("claude-argv.json");
        let fake_claude = state.join("claude");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys

if "--version" in sys.argv[1:]:
    sys.stdout.write("2.1.299 (Claude Code)\n")
    sys.stdout.flush()
    sys.exit(0)

with open({argv_dump:?}, "w", encoding="utf-8") as f:
    json.dump(sys.argv[1:], f)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mtype = msg.get("type")
    if mtype == "control_request":
        req_id = msg.get("request_id", "r1")
        subtype = msg.get("request", {{}}).get("subtype", "")
        if subtype == "initialize":
            sys.stdout.write(json.dumps({{
                "type": "control_response",
                "response": {{
                    "subtype": "success",
                    "request_id": req_id,
                    "response": {{"models": []}},
                }},
            }}) + "\n")
            sys.stdout.write(json.dumps({{
                "type": "system",
                "subtype": "init",
                "session_id": "claude-idle-rollover",
            }}) + "\n")
            sys.stdout.flush()
    elif mtype == "user":
        sys.stdout.write(json.dumps({{
            "type": "assistant",
            "message": {{
                "id": "msg-ok",
                "role": "assistant",
                "content": [{{"type": "text", "text": "ok"}}],
            }},
        }}) + "\n")
        sys.stdout.write(json.dumps({{
            "type": "result",
            "subtype": "success",
            "result": "ok",
            "is_error": False,
        }}) + "\n")
        sys.stdout.flush()
"#,
            argv_dump = argv_dump.to_string_lossy()
        );
        fs::write(&fake_claude, script).unwrap();
        let mut perms = fs::metadata(&fake_claude).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_claude, perms).unwrap();

        let idle_summarizer = state.join("idle-summarizer.sh");
        fs::write(
            &idle_summarizer,
            "#!/bin/sh\ncat >/dev/null\nprintf -- 'PRECOMPUTED_IDLE_SUMMARY_TOKEN'\n",
        )
        .unwrap();
        let mut sperms = fs::metadata(&idle_summarizer).unwrap().permissions();
        sperms.set_mode(0o755);
        fs::set_permissions(&idle_summarizer, sperms).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();
        mgr.set_structured_binary_override_for_test("claude", Some(fake_claude));
        mgr.set_rollover_summary_cli_override_for_test(Some(idle_summarizer));

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Owner Gap Bot".to_owned(),
                description: "owner gap test".to_owned(),
                emoji: None,
                avatar: None,
                agent_id: "claude".to_owned(),
                model: None,
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        // Attach a needs_you item linked to a dispatch with a real worktree cwd in OrchestrationStore.
        let actor = BotItemActor::Owner { device: None };
        let item = mgr
            .items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "Verify rollover dispatch".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Working),
                    links: vec![krill_proto::bots::BotItemLink::Dispatch(
                        "disp-roll-70".to_owned(),
                    )],
                    waiting_reason: None,
                },
                &actor,
                1_000,
            )
            .unwrap();
        mgr.items()
            .update_item(
                &UpdateBotItemParams {
                    item_id: item.uid.clone(),
                    title: None,
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::NeedsYou),
                    comment: Some("Need approval".to_owned()),
                    decisions: vec![krill_proto::bots::BotItemDecision {
                        question: "Ship rollover fix?".to_owned(),
                        options: vec!["Yes".to_owned(), "No".to_owned()],
                        recommended: Some(0),
                        multi: false,
                    }],
                    close_note: None,
                    snoozed_until_ms: FieldPatch::Unchanged,
                    waiting_reason: None,
                },
                &BotItemActor::Bot {
                    bot_id: bot.id.clone(),
                    session_id: None,
                },
                1_010,
            )
            .unwrap();
        OrchestrationStore::mutate(&mgr.state_dir, |s| {
            s.dispatches.push(krill_proto::orchestration::Dispatch {
                id: "disp-roll-70".to_owned(),
                run_id: "run-70".to_owned(),
                task_id: None,
                worker_name: "rollover-worker".to_owned(),
                agent: "claude".to_owned(),
                session_id: None,
                depth: 0,
                cwd: "/Users/macmini/Krill/worktrees/krill/bot-auto-rollover".to_owned(),
                prompt: "verify rollover".to_owned(),
                status: krill_proto::orchestration::DispatchStatus::Active,
                summary: None,
                archived_output: None,
                started_at_ms: 1_000,
                ended_at_ms: None,
                release_state: krill_proto::orchestration::DispatchReleaseState::Active,
                session_origin: krill_proto::orchestration::DispatchSessionOrigin::Created,
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            });
            Ok(())
        })
        .unwrap();

        let BotRpcResponse::SessionStarted {
            session_id: home_sid,
            ..
        } = mgr.handle_rpc(
            &reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        )
        else {
            panic!("expected SessionStarted");
        };

        let ts = now_ms();
        let five_hours_ago = ts.saturating_sub(rollover::DEFAULT_IDLE_GAP_ROLLOVER_MS + 60_000);
        mgr.journal()
            .append_item(
                home_sid,
                &journal::JournalItemInput {
                    item_key: "seed-owner-1".to_owned(),
                    turn_id: "seed-turn".to_owned(),
                    fence: 1,
                    kind: journal::JournalItemKind::User,
                    text: "Owner message 5h ago".to_owned(),
                    title: String::new(),
                    tool_name: String::new(),
                    tool_id: String::new(),
                    file_path: String::new(),
                    is_error: false,
                    multi_select: false,
                    options: Vec::new(),
                    meta_json: "{}".to_owned(),
                },
                five_hours_ago,
            )
            .unwrap();
        mgr.journal()
            .set_last_owner_message_at_ms(home_sid, five_hours_ago)
            .unwrap();

        // 1. Worker completion mail arrives AFTER 5h owner gap -> must NOT trigger rollover and
        //    must NOT reset `last_owner_message_at_ms`.
        mgr.deliver_or_wake_bot_in(&reg, &bot.id, "[worker done] task finished", ts)
            .unwrap();
        let after_mail = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(
            after_mail.runtime_fence, 1,
            "worker mail must not roll over"
        );
        assert_eq!(
            after_mail.last_owner_message_at_ms, five_hours_ago,
            "worker mail must not reset owner message timer"
        );
        // Wait for the worker-mail turn to go idle so owner message runs directly.
        let idle_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while mgr.runtime.turn_running(home_sid) && std::time::Instant::now() < idle_deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        // 2. Async idle_evict summary precomputation finishes in background.
        mgr.spawn_idle_rollover_summary_precompute(home_sid);
        let sum_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < sum_deadline {
            if lock(&mgr.precomputed_rollover_summaries).contains_key(&home_sid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            lock(&mgr.precomputed_rollover_summaries).contains_key(&home_sid),
            "expected idle_evict precomputed summary"
        );

        // 3. Owner message arrives -> MUST trigger IdleGap rollover from last_owner_message_at_ms
        //    and reuse the precomputed summary + enriched Tier 2 metadata.
        let resp = mgr.handle_rpc(
            &reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: bot.id.clone(),
                session_id: home_sid,
                prompt: "Hello again".to_owned(),
            },
        );
        assert!(matches!(resp, BotRpcResponse::Ok), "got {resp:?}");
        let rolled = mgr.journal().get_session(home_sid).unwrap().unwrap();
        assert_eq!(rolled.runtime_fence, 2);
        let ep = mgr.journal().latest_episode(home_sid).unwrap().unwrap();
        assert_eq!(ep.trigger_reason, journal::EpisodeTriggerReason::IdleGap);
        assert_eq!(ep.summary_text, "PRECOMPUTED_IDLE_SUMMARY_TOKEN");

        let argv_raw = fs::read_to_string(&argv_dump).expect("fake claude must record argv");
        let argv: Vec<String> = serde_json::from_str(&argv_raw).unwrap();
        let sys_idx = argv
            .iter()
            .position(|a| a == "--append-system-prompt")
            .unwrap();
        let preamble = argv.get(sys_idx + 1).unwrap();
        assert!(preamble.contains("PRECOMPUTED_IDLE_SUMMARY_TOKEN"));
        assert!(preamble.contains("[dispatch: disp-roll-70]"), "{preamble}");
        assert!(
            preamble.contains("[worktree: krill/bot-auto-rollover]"),
            "{preamble}"
        );
        assert!(
            preamble.contains("[question: Ship rollover fix?]"),
            "{preamble}"
        );

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn worker_wake_structured_bot_home_routes_mail_dedups_pauses_and_includes_unread_owner_notes() {
        use crate::scope::{Peer, Scope};
        use krill_proto::control::Reply;
        use krill_proto::orchestration::{
            MessageType, OrchAction, OrchResponse, OrchestrationStore, SendParams,
        };

        let state = temp_state("worker-wake-structured-home");
        fs::create_dir_all(&state).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = reg.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Coord Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Structured coordinator bot".to_owned(),
                emoji: None,
                avatar: None,
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some(krill_proto::agent::Permission::Manual),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };

        let home_sid = mgr
            .create_at_rest_bot_session(
                &reg,
                &bot,
                None,
                BotSessionKind::Home,
                None,
                None,
                now_ms(),
            )
            .unwrap();
        let home_drv = MockStructuredDriver::new("claude", 9101, Some("claude-wake-1"));
        mgr.structured().attach_driver(
            home_sid,
            "claude",
            None,
            Arc::clone(&home_drv) as Arc<dyn structured::StructuredDriver>,
        );
        mgr.structured()
            .session_event_sink(home_sid, "claude".to_owned(), None)(
            structured::StructuredEvent::SessionInitialized {
                session_id: home_sid,
                provider: "claude".to_owned(),
                native_id: "claude-wake-1".to_owned(),
                account_home: None,
                models: Vec::new(),
                capabilities: Vec::new(),
            },
        );

        let (run, disp) = OrchestrationStore::mutate(&state, |s| {
            let run = s.create_run("structured bot run", None)?;
            assert_eq!(run.coordinator_session_id, None);
            let disp = s.start_worker(
                &run.id,
                None,
                "worker-alpha",
                "codex",
                None,
                "/tmp",
                "implement feature",
            )?;
            Ok((run, disp))
        })
        .unwrap();

        let bot_actor = krill_proto::bots::BotItemActor::Bot {
            bot_id: bot.id.clone(),
            session_id: Some(home_sid),
        };
        let owner_actor = krill_proto::bots::BotItemActor::Owner {
            device: Some("desktop".to_owned()),
        };
        let item = mgr
            .items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "Fix worker wake".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Working),
                    links: vec![BotItemLink::Dispatch(disp.id.clone())],
                    waiting_reason: None,
                },
                &bot_actor,
                now_ms(),
            )
            .unwrap();

        // Owner posts a follow-up instruction while the worker is running.
        mgr.items()
            .add_comment(
                &item.uid,
                &owner_actor,
                "회귀 테스트와 Windows clippy도 확인해줘",
                &[],
                now_ms() + 10,
            )
            .unwrap();

        let peer = Peer {
            pid: None,
            scope: Scope::Full,
        };

        // Heartbeat must NOT wake the structured bot home.
        reg.orchestration_for_test(
            &peer,
            OrchAction::SendMessage(SendParams {
                from: "worker-alpha".into(),
                to: "coordinator".into(),
                msg_type: MessageType::Heartbeat,
                summary: "still working".into(),
                body: String::new(),
                run_id: Some(run.id.clone()),
                task_id: None,
                dispatch_id: Some(disp.id.clone()),
                outcome: None,
                reply_to: None,
            }),
        )
        .unwrap();
        assert!(
            home_drv.sent_prompts.lock().unwrap().is_empty(),
            "heartbeat must not wake structured bot home"
        );

        // Unread follow-up mail for the worker (should be surfaced in wake prompt).
        reg.orchestration_for_test(
            &peer,
            OrchAction::SendMessage(SendParams {
                from: "owner".into(),
                to: "worker-alpha".into(),
                msg_type: MessageType::Status,
                summary: "add edge case check".into(),
                body: String::new(),
                run_id: Some(run.id.clone()),
                task_id: None,
                dispatch_id: Some(disp.id.clone()),
                outcome: None,
                reply_to: None,
            }),
        )
        .unwrap();

        // (a) + (d): worker_done wakes structured bot home ONCE with summary, run_id, dispatch_id,
        // check command, and unread owner instructions.
        let reply = reg
            .orchestration_for_test(
                &peer,
                OrchAction::SendMessage(SendParams {
                    from: "worker-alpha".into(),
                    to: "coordinator".into(),
                    msg_type: MessageType::WorkerDone,
                    summary: "implemented wake fix".into(),
                    body: String::new(),
                    run_id: Some(run.id.clone()),
                    task_id: None,
                    dispatch_id: Some(disp.id.clone()),
                    outcome: Some("succeeded".into()),
                    reply_to: None,
                }),
            )
            .unwrap();
        let sent_msg_id = match reply {
            Reply::Orchestration(OrchResponse::Messages(msgs)) => msgs[0].id.clone(),
            other => panic!("expected Messages, got {other:?}"),
        };

        let prompts = home_drv.sent_prompts.lock().unwrap().clone();
        assert_eq!(prompts.len(), 1, "expected exactly 1 wake prompt");
        let wake_text = &prompts[0].1;
        assert!(wake_text.contains("implemented wake fix"), "{wake_text}");
        assert!(wake_text.contains(&run.id), "{wake_text}");
        assert!(wake_text.contains(&disp.id), "{wake_text}");
        assert!(
            wake_text.contains("krill orchestration check --to coordinator"),
            "{wake_text}"
        );
        assert!(
            wake_text.contains("회귀 테스트와 Windows clippy도 확인해줘"),
            "unread owner comment must be included: {wake_text}"
        );
        assert!(
            wake_text.contains("add edge case check"),
            "unread worker mail must be included: {wake_text}"
        );

        let notified = OrchestrationStore::load(&state).unwrap().idle_mail_notified;
        assert!(
            notified
                .get(&home_sid.0)
                .is_some_and(|ids| ids.contains(&sent_msg_id)),
            "sent msg_id must be persisted in idle_mail_notified"
        );

        // (b): Re-evaluating the same msg_id must NOT wake the bot home a second time.
        home_drv.idle.store(true, Ordering::Relaxed);
        mgr.structured()
            .session_event_sink(home_sid, "claude".to_owned(), None)(
            structured::StructuredEvent::TurnFinished {
                session_id: home_sid,
                turn_id: "t-wake-1".to_owned(),
                is_error: false,
                error_text: None,
                leaf_uuid: None,
            },
        );
        reg.notify_pending_bot_worker_mail();
        assert_eq!(
            home_drv.sent_prompts.lock().unwrap().len(),
            1,
            "duplicate evaluation must not wake bot home twice"
        );

        // (c): Paused bot holds wake (neither woken nor marked notified); unpausing delivers it.
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: Some(true),
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot on pause");
        };

        // Send a question WITHOUT explicit dispatch_id so run-dispatch fallback is also exercised.
        let q_reply = reg
            .orchestration_for_test(
                &peer,
                OrchAction::SendMessage(SendParams {
                    from: "worker-alpha".into(),
                    to: "coordinator".into(),
                    msg_type: MessageType::Question,
                    summary: "need schema decision".into(),
                    body: String::new(),
                    run_id: Some(run.id.clone()),
                    task_id: None,
                    dispatch_id: None,
                    outcome: None,
                    reply_to: None,
                }),
            )
            .unwrap();
        let q_msg_id = match q_reply {
            Reply::Orchestration(OrchResponse::Messages(msgs)) => msgs[0].id.clone(),
            other => panic!("expected Messages, got {other:?}"),
        };
        assert_eq!(
            home_drv.sent_prompts.lock().unwrap().len(),
            1,
            "paused bot must not be woken"
        );
        assert!(
            !OrchestrationStore::load(&state)
                .unwrap()
                .idle_mail_notified
                .values()
                .any(|ids| ids.contains(&q_msg_id)),
            "held mail for paused bot must not be marked notified"
        );

        // Unpause the bot; background unpause wake delivers the held question exactly once.
        let BotRpcResponse::Bot(_) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: Some(false),
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot on unpause");
        };

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while home_drv.sent_prompts.lock().unwrap().len() < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "unpaused bot did not wake for held question"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
        let prompts_after = home_drv.sent_prompts.lock().unwrap().clone();
        assert_eq!(prompts_after.len(), 2);
        assert!(prompts_after[1].1.contains("need schema decision"));
        assert!(prompts_after[1].1.contains(&disp.id));

        // Second check after unpause still does not duplicate.
        reg.notify_pending_bot_worker_mail();
        assert_eq!(home_drv.sent_prompts.lock().unwrap().len(), 2);

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    #[cfg(unix)]
    fn cancel_queued_bot_prompt_removes_only_one_matching_entry_and_validates_owner() {
        let state = temp_state("cancel-queued-rpc");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot_a = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "Bot A".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bot_b = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "Bot B".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let sid = SessionId(9201);
        mgr.runtime().register_live_session_for_test(
            sid,
            bot_a.id.clone(),
            BotSessionKind::Home,
            None,
        );

        // Enqueue two identical prompts and one distinct prompt.
        mgr.runtime()
            .enqueue_structured_turn(sid, "dup prompt".to_owned(), None, None, 0);
        mgr.runtime()
            .enqueue_structured_turn(sid, "other prompt".to_owned(), None, None, 0);
        mgr.runtime()
            .enqueue_structured_turn(sid, "dup prompt".to_owned(), None, None, 0);

        // Reject wrong bot owner.
        let wrong_owner = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CancelQueuedBotPrompt {
                bot_id: bot_b.id.clone(),
                session_id: sid,
                prompt: "dup prompt".to_owned(),
            },
        );
        assert!(matches!(wrong_owner, BotRpcResponse::Error(_)));

        // Cancel one duplicate using trimmed match; second duplicate and distinct prompt stay.
        let ok = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CancelQueuedBotPrompt {
                bot_id: bot_a.id.clone(),
                session_id: sid,
                prompt: "  dup prompt \n".to_owned(),
            },
        );
        assert!(matches!(ok, BotRpcResponse::Ok), "{ok:?}");
        assert_eq!(
            mgr.runtime().queued_prompts_for_test(sid),
            vec!["other prompt", "dup prompt"]
        );

        // Cancel remaining duplicate, then cancelling a third time returns an explicit error.
        let ok2 = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CancelQueuedBotPrompt {
                bot_id: bot_a.id.clone(),
                session_id: sid,
                prompt: "dup prompt".to_owned(),
            },
        );
        assert!(matches!(ok2, BotRpcResponse::Ok), "{ok2:?}");
        let missing = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CancelQueuedBotPrompt {
                bot_id: bot_a.id.clone(),
                session_id: sid,
                prompt: "dup prompt".to_owned(),
            },
        );
        assert!(
            matches!(missing, BotRpcResponse::Error(ref e) if e.contains("already running")),
            "{missing:?}"
        );

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }

    #[test]
    #[cfg(unix)]
    fn promote_queued_bot_prompt_opens_lane_handles_already_started_owner_and_rollback() {
        let state = temp_state("promote-queued-rpc");
        let reg = Arc::new(Registry::new(None, Some(&state)));
        let mgr = BotsManager::new(state.clone(), Arc::downgrade(&reg));
        let bot_a = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "Bot A".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let bot_b = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "Bot B".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let home_sid = mgr
            .create_at_rest_bot_session(&reg, &bot_a, None, BotSessionKind::Home, None, None, 1_000)
            .unwrap();

        // Owner-only RPC guard denies bot sessions.
        let req_sample = BotRpcRequest::PromoteQueuedBotPrompt {
            bot_id: bot_a.id.clone(),
            session_id: home_sid,
            prompt: "dup".to_owned(),
        };
        assert!(
            authorize_bot_session_rpc(mgr.store(), mgr.items(), &bot_a.id, false, &req_sample)
                .is_err(),
            "bot sessions must not call PromoteQueuedBotPrompt"
        );

        mgr.runtime()
            .enqueue_structured_turn(home_sid, "first".to_owned(), None, None, 0);
        mgr.runtime()
            .enqueue_structured_turn(home_sid, "promote me".to_owned(), None, None, 0);
        mgr.runtime()
            .enqueue_structured_turn(home_sid, "promote me".to_owned(), None, None, 0);

        // Wrong bot owner is rejected and leaves the queue untouched.
        let wrong_owner = mgr.handle_rpc(
            &reg,
            BotRpcRequest::PromoteQueuedBotPrompt {
                bot_id: bot_b.id.clone(),
                session_id: home_sid,
                prompt: "promote me".to_owned(),
            },
        );
        assert!(matches!(wrong_owner, BotRpcResponse::Error(_)));
        assert_eq!(
            mgr.runtime().queued_prompts_for_test(home_sid),
            vec!["first", "promote me", "promote me"]
        );

        // Successful promote removes exactly one matching entry, creates a parallel item & lane,
        // and records a `parallel` row on Home.
        let promoted = mgr.handle_rpc(
            &reg,
            BotRpcRequest::PromoteQueuedBotPrompt {
                bot_id: bot_a.id.clone(),
                session_id: home_sid,
                prompt: "  promote me \n".to_owned(),
            },
        );
        let BotRpcResponse::BotQueuedPromptPromoted(res) = promoted else {
            panic!("expected BotQueuedPromptPromoted, got {promoted:?}");
        };
        assert!(res.promoted);
        assert!(!res.already_started);
        let item_uid = res.item_id.expect("promoted item_id must be present");
        assert_eq!(
            mgr.runtime().queued_prompts_for_test(home_sid),
            vec!["first", "promote me"]
        );
        let item = mgr.items().get_item(&item_uid).unwrap().unwrap();
        assert!(mgr.lane_for_item(&item).is_some());
        let rows = mgr
            .journal()
            .latest_items_page(home_sid, None)
            .unwrap()
            .unwrap()
            .0
            .items;
        assert!(rows.iter().any(|r| {
            r.tool_name == format!("{}parallel", krill_proto::bots::CHAT_ITEM_ROW_PREFIX)
                && r.tool_id == item_uid
                && r.text == "promote me"
        }));

        // Promoting a prompt that is no longer queued returns already_started=true.
        let missing = mgr.handle_rpc(
            &reg,
            BotRpcRequest::PromoteQueuedBotPrompt {
                bot_id: bot_a.id.clone(),
                session_id: home_sid,
                prompt: "not in queue".to_owned(),
            },
        );
        let BotRpcResponse::BotQueuedPromptPromoted(missing_res) = missing else {
            panic!("expected BotQueuedPromptPromoted, got {missing:?}");
        };
        assert!(!missing_res.promoted);
        assert!(missing_res.already_started);
        assert!(missing_res.item_id.is_none());

        // When open_lane fails, the queued turn is restored verbatim at its original position.
        // Force init_bot_home failure by temporarily replacing the bot home dir with a file.
        let bot_home = mgr.store().root().join(bot_a.slug.as_str());
        let backup_home = state.join("bot-home-backup");
        fs::rename(&bot_home, &backup_home).unwrap();
        fs::write(&bot_home, "block-dir").unwrap();
        let failed = mgr.handle_rpc(
            &reg,
            BotRpcRequest::PromoteQueuedBotPrompt {
                bot_id: bot_a.id.clone(),
                session_id: home_sid,
                prompt: "first".to_owned(),
            },
        );
        assert!(matches!(failed, BotRpcResponse::Error(_)), "{failed:?}");
        assert_eq!(
            mgr.runtime().queued_prompts_for_test(home_sid),
            vec!["first", "promote me"],
            "open_lane failure must restore the queued turn at its original index"
        );
        fs::remove_file(&bot_home).unwrap();
        fs::rename(&backup_home, &bot_home).unwrap();

        mgr.shutdown();
        drop(reg);
        fs::remove_dir_all(&state).ok();
    }
}
