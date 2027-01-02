//! Bidirectional configuration sync and in-place cross-provider switching for Krill Bots.
//!
//! # Lock Ordering Invariant
//! `launch_sync_lock(bot_id)` -> `home_launch_lock(bot_id)` -> (release before I/O) ->
//! `BotRuntime` (`bindings_io_lock -> sessions -> turn_controls -> turn_meta`) ->
//! leaf `BotChatJournal::conn` / `StructuredEngine::sessions`.
//!
//! Never acquire `launch_sync_lock` while holding any `BotRuntime`, `Registry`, `BotChatJournal`,
//! or `StructuredEngine` lock.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::bots::{
    BotConfig, BotEngineMode, BotId, BotSessionKind, BotSessionLifecycle, FieldPatch,
    StagedBotSwitch, UpdateBotParams,
};

use crate::bots::BotsManager;
use crate::bots::journal::{CommitProviderSwitchParams, SwitchCommitOutcome};
use crate::bots::structured::{self, DEFAULT_SHUTDOWN_TIMEOUT, LiveOptionApply};
use crate::registry::Registry;
use crate::session::lock;

/// Default idle eviction window for live structured bot drivers (30 minutes).
pub const DEFAULT_STRUCTURED_IDLE_STOP_MINUTES: u64 = 30;
/// Upper bound on configurable idle stop minutes (7 days).
const MAX_STRUCTURED_IDLE_STOP_MINUTES: u64 = 7 * 24 * 60;
const BOT_SETTINGS_FILE: &str = "bot-settings.json";
const SETTINGS_TOML_FILE: &str = "settings.toml";

/// Per-bot synchronization locks and bidirectional ping-pong loop guards.
#[derive(Debug, Default)]
pub struct BotSyncLocks {
    launch_locks: Mutex<HashMap<BotId, Arc<Mutex<()>>>>,
    bot_sync_in_progress: Mutex<HashSet<BotId>>,
    session_sync_in_progress: Mutex<HashSet<SessionId>>,
}

impl BotSyncLocks {
    /// Returns the per-bot outermost mutex serializing launch option syncs and provider switches.
    #[must_use]
    pub fn launch_sync_lock(&self, bot_id: &BotId) -> Arc<Mutex<()>> {
        let mut map = lock(&self.launch_locks);
        Arc::clone(
            map.entry(bot_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Removes lock table state for a deleted bot.
    pub fn forget_bot(&self, bot_id: &BotId) {
        lock(&self.launch_locks).remove(bot_id);
        lock(&self.bot_sync_in_progress).remove(bot_id);
    }

    fn enter_bot_sync(&self, bot_id: &BotId) -> Option<BotSyncGuard<'_>> {
        if lock(&self.bot_sync_in_progress).insert(bot_id.clone()) {
            Some(BotSyncGuard {
                set: &self.bot_sync_in_progress,
                bot_id: bot_id.clone(),
            })
        } else {
            None
        }
    }

    fn enter_session_sync(&self, session_id: SessionId) -> Option<SessionSyncGuard<'_>> {
        if lock(&self.session_sync_in_progress).insert(session_id) {
            Some(SessionSyncGuard {
                set: &self.session_sync_in_progress,
                session_id,
            })
        } else {
            None
        }
    }

    #[must_use]
    pub fn is_bot_sync_active(&self, bot_id: &BotId) -> bool {
        lock(&self.bot_sync_in_progress).contains(bot_id)
    }
}

struct BotSyncGuard<'a> {
    set: &'a Mutex<HashSet<BotId>>,
    bot_id: BotId,
}

impl Drop for BotSyncGuard<'_> {
    fn drop(&mut self) {
        lock(self.set).remove(&self.bot_id);
    }
}

struct SessionSyncGuard<'a> {
    set: &'a Mutex<HashSet<SessionId>>,
    session_id: SessionId,
}

impl Drop for SessionSyncGuard<'_> {
    fn drop(&mut self) {
        lock(self.set).remove(&self.session_id);
    }
}

/// Returns the preferred [`BotEngineMode`] for `agent_id` (`Structured` for all 8 Zero-PTY
/// structured providers: `claude`, `codex`, `agy`, `opencode`, `cursor`, `pi`, `omp`, `grok`;
/// `Pty` only for custom/unknown fallback CLIs).
#[must_use]
pub fn engine_mode_for_provider(agent_id: &str) -> BotEngineMode {
    if structured::supports_structured_provider(agent_id) {
        BotEngineMode::Structured
    } else {
        BotEngineMode::Pty
    }
}

/// Human-friendly display label for a provider ID used on `harness_switch` hairline dividers.
#[must_use]
pub fn provider_display_label(agent_id: &str) -> String {
    match krill_proto::agent::canonical_id(agent_id) {
        "claude" => "Claude".to_owned(),
        "codex" => "Codex".to_owned(),
        "agy" => "Antigravity".to_owned(),
        "pi" => "Pi".to_owned(),
        "opencode" | "opencode2" => "OpenCode".to_owned(),
        "omp" => "OMP".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "cursor" => "Cursor".to_owned(),
        "grok" => "Grok".to_owned(),
        other => other.to_owned(),
    }
}

/// Enforces the permission approval guard before switching to a target provider.
///
/// Full-access-only providers (`pi`) cannot be selected while `permission_mode == Manual`.
pub fn validate_provider_switch_approval(
    target_agent_id: &str,
    permission: Permission,
) -> Result<(), String> {
    let canon = krill_proto::agent::canonical_id(target_agent_id);
    if canon == "pi" && permission == Permission::Manual {
        return Err(
            "Pi requires Full Access permission mode. Switch permission mode to Full Access before changing to Pi."
                .to_owned(),
        );
    }
    Ok(())
}

/// Reads the idle eviction duration for live structured bot drivers (`30` minutes by default,
/// `0` = Never / `None`).
///
/// Checks `<bots_root>/bot-settings.json` (`idle_stop_minutes` or `_global.idle_stop_minutes`)
/// first, then `<state_dir>/settings.toml` (`bot_idle_stop_minutes` /
/// `structured_bot_idle_stop_minutes`), and finally falls back to 30 minutes.
#[must_use]
pub fn read_structured_idle_stop_duration(state_dir: &Path, bots_root: &Path) -> Option<Duration> {
    if let Some(minutes) = read_idle_stop_from_bot_settings(&bots_root.join(BOT_SETTINGS_FILE)) {
        return minutes_to_duration(minutes);
    }
    if let Some(minutes) = read_idle_stop_from_settings_toml(&state_dir.join(SETTINGS_TOML_FILE)) {
        return minutes_to_duration(minutes);
    }
    minutes_to_duration(DEFAULT_STRUCTURED_IDLE_STOP_MINUTES)
}

fn minutes_to_duration(minutes: u64) -> Option<Duration> {
    if minutes == 0 {
        None
    } else {
        let clamped = minutes.min(MAX_STRUCTURED_IDLE_STOP_MINUTES);
        Some(Duration::from_secs(clamped.saturating_mul(60)))
    }
}

fn read_idle_stop_from_bot_settings(path: &Path) -> Option<u64> {
    let raw = fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    if let Some(m) = obj
        .get("idle_stop_minutes")
        .and_then(serde_json::Value::as_u64)
    {
        return Some(m);
    }
    obj.get("_global")
        .and_then(serde_json::Value::as_object)
        .and_then(|g| g.get("idle_stop_minutes"))
        .and_then(serde_json::Value::as_u64)
}

fn read_idle_stop_from_settings_toml(path: &Path) -> Option<u64> {
    let raw = fs::read_to_string(path).ok()?;
    let doc: toml::Value = raw.parse().ok()?;
    let table = doc.as_table()?;
    for key in ["structured_bot_idle_stop_minutes", "bot_idle_stop_minutes"] {
        if let Some(v) = table.get(key).and_then(toml::Value::as_integer) {
            return u64::try_from(v).ok();
        }
    }
    None
}

/// Inputs for [`commit_in_place_session_switch`].
#[derive(Debug, Clone)]
pub struct InPlaceSwitchRequest {
    pub bot_id: BotId,
    pub session_id: SessionId,
    pub target_agent_id: String,
    pub model: FieldPatch<String>,
    pub effort: FieldPatch<String>,
    pub permission_mode: Option<Permission>,
}

/// Commits an in-place provider/option switch on an idle session without destroying history or
/// changing `SessionId`.
///
/// Stops any live structured driver (or live PTY while keeping `session_id` alive), updates
/// `bot-chats.db` via [`crate::bots::journal::BotChatJournal::commit_provider_switch`] (handling
/// zero-loss switch-back handle restoration vs forward switch + `harness_switch` divider), updates
/// `BotRuntime` metadata, and wakes mobile chat subscribers.
pub fn commit_in_place_session_switch(
    mgr: &BotsManager,
    registry: &Registry,
    req: &InPlaceSwitchRequest,
    now_ms: u64,
) -> io::Result<SwitchCommitOutcome> {
    let bot = mgr.store().get_bot(&req.bot_id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("bot not found: {}", req.bot_id),
        )
    })?;
    let current = mgr.ensure_journal_session_for_binding(registry, &bot, req.session_id, now_ms)?;

    let target_canon = krill_proto::agent::canonical_id(req.target_agent_id.trim()).to_owned();
    let effective_perm = req
        .permission_mode
        .or(current.permission_mode)
        .unwrap_or(bot.permission_mode);
    validate_provider_switch_approval(&target_canon, effective_perm)
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;

    let target_account_home = registry
        .resolve_bot_account_home(&target_canon)
        .map(|p| p.to_string_lossy().into_owned());
    let target_engine = engine_mode_for_provider(&target_canon);

    let switching_provider =
        krill_proto::agent::canonical_id(&current.provider) != target_canon.as_str();
    let switching_account = current.account_home.as_deref().map(str::trim)
        != target_account_home.as_deref().map(str::trim);

    // Stop live runtime children OUTSIDE all runtime/journal locks when provider/account changes.
    if switching_provider || switching_account {
        if let Some(driver) = mgr.structured().driver(req.session_id)
            && let Some(native_id) = driver.native_session_id()
            && !native_id.trim().is_empty()
        {
            mgr.journal()
                .upsert_provider_handle(
                    req.session_id,
                    crate::bots::journal::ProviderHandle {
                        provider: current.provider.clone(),
                        native_id,
                        leaf_uuid: None,
                        account_home: current.account_home.clone(),
                        updated_at_ms: now_ms,
                    },
                    now_ms,
                )
                .ok();
        }
        mgr.structured()
            .stop_session(req.session_id, DEFAULT_SHUTDOWN_TIMEOUT);
        if registry.is_session_live(req.session_id) {
            registry.kill_bot_session_keep_id(req.session_id);
        }
        // Turns a PTY took after its journal row was created are only in its transcript.
        crate::bots::native_import::import(mgr, registry, req.session_id, now_ms);
    }

    let from_label = provider_display_label(&current.provider);
    let to_label = provider_display_label(&target_canon);
    let account_patch = match target_account_home {
        Some(path) if !path.trim().is_empty() => FieldPatch::Set(path),
        _ => FieldPatch::Clear,
    };

    let outcome = mgr.journal().commit_provider_switch(
        &CommitProviderSwitchParams {
            session_id: req.session_id,
            target_provider: target_canon.clone(),
            target_engine_mode: target_engine,
            model: req.model.clone(),
            effort: req.effort.clone(),
            permission_mode: Some(effective_perm),
            account_home: account_patch,
            from_label: Some(from_label),
            to_label: Some(to_label),
        },
        now_ms,
    )?;

    if switching_provider || switching_account {
        mgr.runtime().sync_binding_after_switch(
            req.session_id,
            &outcome.session.provider,
            outcome.session.engine_mode,
            outcome.session.lifecycle,
        );
    }

    if let Some(home) = krill_proto::os::home_dir() {
        crate::mobile::prewarm_provider_models(
            &home,
            &outcome.session.provider,
            outcome.session.account_home.as_deref().map(PathBuf::from),
        );
    }

    crate::mobile::pwa_rpc::notify_chat_session(req.session_id.0);
    Ok(outcome)
}

/// Applies a persisted `staged_switch` on `session_id` once the session becomes idle (called
/// immediately after `TurnFinished` and before waking an `AtRest` session).
pub fn apply_staged_switch_if_idle(
    mgr: &BotsManager,
    registry: &Registry,
    bot_id: &BotId,
    session_id: SessionId,
    now_ms: u64,
) -> io::Result<Option<SwitchCommitOutcome>> {
    let Some(session) = mgr.journal().get_session(session_id)? else {
        return Ok(None);
    };
    if session.staged_switch.is_none() {
        return Ok(None);
    }
    if mgr.is_session_busy_for_control(registry, session_id) {
        return Ok(None);
    }

    let sync_lock = mgr.sync_locks().launch_sync_lock(bot_id);
    let _guard = lock(&sync_lock);
    let Some(fresh) = mgr.journal().get_session(session_id)? else {
        return Ok(None);
    };
    let Some(staged) = fresh.staged_switch.clone() else {
        return Ok(None);
    };
    if mgr.is_session_busy_for_control(registry, session_id) {
        return Ok(None);
    }

    let target_canon = if staged.agent_id.trim().is_empty() {
        krill_proto::agent::canonical_id(&fresh.provider).to_owned()
    } else {
        krill_proto::agent::canonical_id(staged.agent_id.trim()).to_owned()
    };
    let same_provider = krill_proto::agent::canonical_id(&fresh.provider) == target_canon.as_str();

    if same_provider && mgr.structured().has_live_session(session_id) {
        // Same-provider live option update staged mid-turn: push live control RPCs with 0 restart.
        let mut applied_perm = staged.permission_mode;
        let mut needs_recycle = false;
        let model_cleared = staged.model.is_none() && fresh.model.is_some();
        let effort_cleared = staged.effort.is_none() && fresh.effort.is_some();
        if let Some(driver) = mgr.structured().driver(session_id) {
            if let Some(ref model) = staged.model
                && !model.trim().is_empty()
            {
                if let Err(err) = driver.set_model(model) {
                    tracing::warn!(
                        bot = %bot_id,
                        session = session_id.0,
                        kind = ?err.kind(),
                        "failed to apply staged model update on live structured driver"
                    );
                }
            } else if model_cleared
                && !matches!(driver.clear_model(), Ok(LiveOptionApply::Applied { .. }))
            {
                needs_recycle = true;
            }
            if let Some(ref effort) = staged.effort
                && !effort.trim().is_empty()
            {
                if let Err(err) = driver.set_effort(effort) {
                    tracing::warn!(
                        bot = %bot_id,
                        session = session_id.0,
                        kind = ?err.kind(),
                        "failed to apply staged effort update on live structured driver"
                    );
                }
            } else if effort_cleared
                && !matches!(driver.clear_effort(), Ok(LiveOptionApply::Applied { .. }))
            {
                needs_recycle = true;
            }
            if let Some(perm) = staged.permission_mode
                && let Err(err) = driver.set_permission_mode(perm)
            {
                tracing::warn!(
                    bot = %bot_id,
                    session = session_id.0,
                    kind = ?err.kind(),
                    "failed to apply staged permission_mode on live structured driver"
                );
                applied_perm = None;
            }
        }
        let model_patch = match staged.model.clone() {
            Some(m) if !m.trim().is_empty() => FieldPatch::Set(m),
            _ if model_cleared => FieldPatch::Clear,
            _ => FieldPatch::Unchanged,
        };
        let effort_patch = match staged.effort.clone() {
            Some(e) if !e.trim().is_empty() => FieldPatch::Set(e),
            _ if effort_cleared => FieldPatch::Clear,
            _ => FieldPatch::Unchanged,
        };
        mgr.journal().update_session_options(
            session_id,
            model_patch,
            effort_patch,
            applied_perm,
            FieldPatch::Unchanged,
            now_ms,
        )?;
        mgr.journal().set_staged_switch(session_id, None, now_ms)?;
        if needs_recycle {
            mgr.structured()
                .stop_session(session_id, DEFAULT_SHUTDOWN_TIMEOUT);
            mgr.journal()
                .update_session_lifecycle(
                    session_id,
                    None,
                    BotSessionLifecycle::AtRest,
                    FieldPatch::Unchanged,
                    now_ms,
                )
                .ok();
            mgr.runtime().set_binding_at_rest(session_id);
        }
        let updated = mgr
            .journal()
            .get_session(session_id)?
            .ok_or_else(|| io::Error::other("session vanished after applying staged options"))?;
        crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
        return Ok(Some(SwitchCommitOutcome {
            session: updated,
            divider_seq: None,
            restored_previous_handles: false,
            switched_provider: false,
        }));
    }

    let model_patch = match staged.model {
        Some(m) if !m.trim().is_empty() => FieldPatch::Set(m),
        _ if same_provider => FieldPatch::Unchanged,
        _ => FieldPatch::Clear,
    };
    let effort_patch = match staged.effort {
        Some(e) if !e.trim().is_empty() => FieldPatch::Set(e),
        _ if same_provider => FieldPatch::Unchanged,
        _ => FieldPatch::Clear,
    };
    let outcome = commit_in_place_session_switch(
        mgr,
        registry,
        &InPlaceSwitchRequest {
            bot_id: bot_id.clone(),
            session_id,
            target_agent_id: target_canon,
            model: model_patch,
            effort: effort_patch,
            permission_mode: staged.permission_mode,
        },
        now_ms,
    )?;
    if outcome.switched_provider && outcome.session.kind == BotSessionKind::Home {
        keep_home_agent_switch_on_bot_locked(
            mgr,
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
            now_ms,
        );
    }
    Ok(Some(outcome))
}

/// Propagates `UpdateBot` launch option changes (`agent_id`, `model`, `effort`, `permission_mode`,
/// `workspace`) to all existing sessions of `next_bot` without destroying chat history on
/// agent/model/effort/permission updates.
///
/// Only a `workspace` change recycles live child processes.
pub fn sync_bot_launch_options(
    mgr: &BotsManager,
    registry: &Registry,
    prev_bot: &BotConfig,
    next_bot: &BotConfig,
    now_ms: u64,
) {
    let sync_lock = mgr.sync_locks().launch_sync_lock(&next_bot.id);
    let _lock_guard = lock(&sync_lock);
    let Some(_reentry_guard) = mgr.sync_locks().enter_bot_sync(&next_bot.id) else {
        return;
    };

    let prev_agent = krill_proto::agent::canonical_id(&prev_bot.agent_id);
    let next_agent = krill_proto::agent::canonical_id(&next_bot.agent_id);
    let prev_ws = prev_bot
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let next_ws = next_bot
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let workspace_changed = prev_ws != next_ws;
    let agent_changed = prev_agent != next_agent;
    let model_changed = prev_bot.model != next_bot.model;
    let effort_changed = prev_bot.effort != next_bot.effort;
    let permission_changed = prev_bot.permission_mode != next_bot.permission_mode;

    if workspace_changed {
        // Workspace changed: recycle live child processes so next turn starts in the new cwd.
        let live_sids = collect_bot_session_ids(mgr, &next_bot.id);
        for sid in &live_sids {
            mgr.structured()
                .stop_session(*sid, DEFAULT_SHUTDOWN_TIMEOUT);
        }
        if let Ok(stopped) = mgr.runtime().reset_chat(
            registry,
            mgr.store(),
            mgr.tool_relay(),
            &next_bot.id,
            None,
            now_ms,
        ) {
            for sid in stopped {
                mgr.cleanup_removed_session(sid, now_ms);
            }
        }
        mgr.clear_active_cron_sessions_for_bot(&next_bot.id);
        mgr.store().unbind_bot_links(&next_bot.id, now_ms).ok();
        return;
    }

    if !agent_changed && !model_changed && !effort_changed && !permission_changed {
        return;
    }

    let model_patch = if model_changed || agent_changed {
        match next_bot.model.clone() {
            Some(m) => FieldPatch::Set(m),
            None => FieldPatch::Clear,
        }
    } else {
        FieldPatch::Unchanged
    };
    let effort_patch = if effort_changed || agent_changed {
        match next_bot.effort.clone() {
            Some(e) => FieldPatch::Set(e),
            None => FieldPatch::Clear,
        }
    } else {
        FieldPatch::Unchanged
    };
    let perm_opt = permission_changed.then_some(next_bot.permission_mode);

    if agent_changed {
        // Never destroy chat history or close open bot tabs on `agent_id` change: promote any
        // legacy non-journal PTY bindings into `bot-chats.db` first, then switch every idle
        // session in place (stopping ONLY any legacy backend PTY via `kill_bot_session_keep_id`
        // so `SessionId`, journal history, and runtime binding stay 100% alive) and stage busy
        // sessions so active turns finish cleanly first.
        let mut sessions = mgr
            .journal()
            .list_bot_sessions(Some(&next_bot.id), false)
            .unwrap_or_default();
        let mut seen_ids: HashSet<SessionId> = sessions.iter().map(|rec| rec.session_id).collect();
        let legacy_sids: Vec<SessionId> = mgr
            .runtime()
            .session_ids_for_bot(&next_bot.id)
            .into_iter()
            .filter(|sid| !seen_ids.contains(sid))
            .collect();
        for sid in legacy_sids {
            match mgr.ensure_journal_session_for_binding_seeded(
                registry,
                next_bot,
                Some(prev_bot),
                sid,
                now_ms,
            ) {
                Ok(rec) => {
                    seen_ids.insert(sid);
                    sessions.push(rec);
                }
                Err(err) => {
                    tracing::warn!(
                        bot = %next_bot.id,
                        session = sid.0,
                        kind = ?err.kind(),
                        "failed to promote legacy bot binding to journal during agent switch"
                    );
                }
            }
        }
        for rec in sessions {
            let sid = rec.session_id;
            if mgr.is_session_busy_for_control(registry, sid) {
                let staged = StagedBotSwitch {
                    agent_id: next_agent.to_owned(),
                    model: next_bot.model.clone(),
                    effort: next_bot.effort.clone(),
                    permission_mode: Some(next_bot.permission_mode),
                    model_label: None,
                };
                mgr.journal()
                    .set_staged_switch(sid, Some(&staged), now_ms)
                    .ok();
                crate::mobile::pwa_rpc::notify_chat_session(sid.0);
                continue;
            }
            let switch_req = InPlaceSwitchRequest {
                bot_id: next_bot.id.clone(),
                session_id: sid,
                target_agent_id: next_agent.to_owned(),
                model: model_patch.clone(),
                effort: effort_patch.clone(),
                permission_mode: Some(next_bot.permission_mode),
            };
            if let Err(err) = commit_in_place_session_switch(mgr, registry, &switch_req, now_ms) {
                tracing::warn!(
                    bot = %next_bot.id,
                    session = sid.0,
                    kind = ?err.kind(),
                    "failed to commit in-place agent switch during bot update"
                );
            }
        }
        // Clear cron sessions so scheduled runs launch under the newly selected provider.
        mgr.clear_active_cron_sessions_for_bot(&next_bot.id);
        return;
    }

    // Same provider (`model` / `effort` / `permission_mode` changed):
    // 1. Atomically update all `AtRest` sessions matching `next_agent` in one SQLite tx.
    mgr.journal()
        .bulk_update_at_rest_options(
            &next_bot.id,
            Some(next_agent),
            &model_patch,
            &effort_patch,
            perm_opt,
            now_ms,
        )
        .ok();

    // 2. Push live control RPCs to idle live `Structured` sessions; stage on busy ones.
    let Ok(sessions) = mgr.journal().list_bot_sessions(Some(&next_bot.id), false) else {
        return;
    };
    for rec in sessions {
        if rec.lifecycle != BotSessionLifecycle::Live
            || rec.engine_mode != BotEngineMode::Structured
            || krill_proto::agent::canonical_id(&rec.provider) != next_agent
        {
            continue;
        }
        let sid = rec.session_id;
        let Some(driver) = mgr.structured().driver(sid) else {
            continue;
        };
        if mgr.is_session_busy_for_control(registry, sid) {
            let staged = StagedBotSwitch {
                agent_id: rec.provider.clone(),
                model: next_bot.model.clone(),
                effort: next_bot.effort.clone(),
                permission_mode: perm_opt,
                model_label: None,
            };
            mgr.journal()
                .set_staged_switch(sid, Some(&staged), now_ms)
                .ok();
            continue;
        }

        let mut applied_model = model_patch.clone();
        let mut applied_effort = effort_patch.clone();
        let mut applied_perm = perm_opt;
        let mut deferred = false;
        let mut needs_recycle = false;
        if model_changed {
            if let Some(ref model) = next_bot.model {
                match driver.set_model(model) {
                    Ok(LiveOptionApply::Applied { .. }) => {}
                    Ok(LiveOptionApply::DeferredToNextTurn { .. }) => {
                        deferred = true;
                    }
                    Ok(LiveOptionApply::Unsupported { .. }) | Err(_) => {
                        applied_model = FieldPatch::Unchanged;
                    }
                }
            } else {
                // `FieldPatch::Clear`: reset driver model to provider default or recycle idle
                // driver to `AtRest` (preserving handles) so stale model never lingers.
                match driver.clear_model() {
                    Ok(LiveOptionApply::Applied { .. }) => {}
                    Ok(LiveOptionApply::DeferredToNextTurn { .. }) => {
                        deferred = true;
                    }
                    Ok(LiveOptionApply::Unsupported { .. }) | Err(_) => {
                        needs_recycle = true;
                    }
                }
            }
        }
        if effort_changed {
            if let Some(ref effort) = next_bot.effort {
                match driver.set_effort(effort) {
                    Ok(LiveOptionApply::Applied { .. }) => {}
                    Ok(LiveOptionApply::DeferredToNextTurn { .. }) => {
                        deferred = true;
                    }
                    Ok(LiveOptionApply::Unsupported { .. }) | Err(_) => {
                        applied_effort = FieldPatch::Unchanged;
                    }
                }
            } else {
                match driver.clear_effort() {
                    Ok(LiveOptionApply::Applied { .. }) => {}
                    Ok(LiveOptionApply::DeferredToNextTurn { .. }) => {
                        deferred = true;
                    }
                    Ok(LiveOptionApply::Unsupported { .. }) | Err(_) => {
                        needs_recycle = true;
                    }
                }
            }
        }
        if permission_changed && let Err(err) = driver.set_permission_mode(next_bot.permission_mode)
        {
            tracing::warn!(
                bot = %next_bot.id,
                session = sid.0,
                kind = ?err.kind(),
                "failed to apply live permission_mode update on structured driver; keeping previous permission in journal"
            );
            applied_perm = None;
            deferred = true;
        }
        if deferred && !needs_recycle {
            let staged = StagedBotSwitch {
                agent_id: rec.provider.clone(),
                model: next_bot.model.clone(),
                effort: next_bot.effort.clone(),
                permission_mode: perm_opt,
                model_label: None,
            };
            mgr.journal()
                .set_staged_switch(sid, Some(&staged), now_ms)
                .ok();
        }
        mgr.journal()
            .update_session_options(
                sid,
                applied_model,
                applied_effort,
                applied_perm,
                FieldPatch::Unchanged,
                now_ms,
            )
            .ok();
        if needs_recycle {
            mgr.structured().stop_session(sid, DEFAULT_SHUTDOWN_TIMEOUT);
            mgr.journal()
                .update_session_lifecycle(
                    sid,
                    None,
                    BotSessionLifecycle::AtRest,
                    FieldPatch::Unchanged,
                    now_ms,
                )
                .ok();
            mgr.runtime().set_binding_at_rest(sid);
        }
        crate::mobile::pwa_rpc::notify_chat_session(sid.0);
    }
}

/// Persists composer `model` / `effort` picks from a bot session back onto the bot's `BotStore`
/// config when `session_provider == bot.agent_id`, and updates sibling `AtRest` sessions.
///
/// Loop-guarded so `UpdateBot -> sync_bot_launch_options` never ping-pongs back into `BotStore`.
#[expect(
    clippy::too_many_arguments,
    reason = "bidirectional session-to-bot sync context"
)]
pub fn keep_session_picks_on_bot(
    mgr: &BotsManager,
    bot_id: &BotId,
    session_id: SessionId,
    session_provider: &str,
    model: &FieldPatch<String>,
    effort: &FieldPatch<String>,
    permission_mode: Option<Permission>,
    now_ms: u64,
) {
    if model.is_unchanged() && effort.is_unchanged() && permission_mode.is_none() {
        return;
    }
    if mgr.sync_locks().is_bot_sync_active(bot_id) {
        return;
    }
    let sync_lock = mgr.sync_locks().launch_sync_lock(bot_id);
    let _lock_guard = lock(&sync_lock);
    let Some(_session_guard) = mgr.sync_locks().enter_session_sync(session_id) else {
        return;
    };
    let Ok(Some(bot)) = mgr.store().get_bot(bot_id) else {
        return;
    };
    let canon_session = krill_proto::agent::canonical_id(session_provider);
    let canon_bot = krill_proto::agent::canonical_id(&bot.agent_id);
    if canon_session != canon_bot {
        return;
    }

    let model_changed = match model {
        FieldPatch::Set(m) => bot.model.as_deref() != Some(m.as_str()),
        FieldPatch::Clear => bot.model.is_some(),
        FieldPatch::Unchanged => false,
    };
    let effective_effort = if model_changed && effort.is_unchanged() {
        FieldPatch::Clear
    } else {
        effort.clone()
    };

    let params = UpdateBotParams {
        bot_id: bot_id.clone(),
        name: None,
        description: None,
        emoji: FieldPatch::Unchanged,
        avatar: FieldPatch::Unchanged,
        agent_id: None,
        model: model.clone(),
        effort: effective_effort.clone(),
        permission_mode,
        workspace: FieldPatch::Unchanged,
        paused: None,
        first_run_completed: None,
        notifications: None,
        schedules: None,
        look_around: None,
        memory_tidy: None,
        mcp_tools: None,
        can_orchestrate_bots: None,
    };
    if let Err(err) = mgr.store().update_bot(params, now_ms) {
        tracing::warn!(
            bot = %bot_id,
            session = session_id.0,
            kind = ?err.kind(),
            "failed to persist session model/effort pick back onto bot"
        );
        return;
    }

    mgr.journal()
        .bulk_update_at_rest_options(
            bot_id,
            Some(canon_bot),
            model,
            &effective_effort,
            permission_mode,
            now_ms,
        )
        .ok();
}

/// Updates `BotStore` (`agent_id`, `model`, `effort`, `permission_mode`) and re-links managed
/// bot home files (`AGENTS.md` / `CLAUDE.md` / `skills/`) when the bot's `Home` chat switches
/// provider in place.
pub fn keep_home_agent_switch_on_bot(
    mgr: &BotsManager,
    bot_id: &BotId,
    target_agent_id: &str,
    model: FieldPatch<String>,
    effort: FieldPatch<String>,
    permission_mode: Option<Permission>,
    now_ms: u64,
) {
    let sync_lock = mgr.sync_locks().launch_sync_lock(bot_id);
    let _lock_guard = lock(&sync_lock);
    keep_home_agent_switch_on_bot_locked(
        mgr,
        bot_id,
        target_agent_id,
        model,
        effort,
        permission_mode,
        now_ms,
    );
}

fn keep_home_agent_switch_on_bot_locked(
    mgr: &BotsManager,
    bot_id: &BotId,
    target_agent_id: &str,
    model: FieldPatch<String>,
    effort: FieldPatch<String>,
    permission_mode: Option<Permission>,
    now_ms: u64,
) {
    let Some(_guard) = mgr.sync_locks().enter_bot_sync(bot_id) else {
        return;
    };
    let target_canon = krill_proto::agent::canonical_id(target_agent_id).to_owned();
    let params = UpdateBotParams {
        bot_id: bot_id.clone(),
        name: None,
        description: None,
        emoji: FieldPatch::Unchanged,
        avatar: FieldPatch::Unchanged,
        agent_id: Some(target_canon),
        model,
        effort,
        permission_mode,
        workspace: FieldPatch::Unchanged,
        paused: None,
        first_run_completed: None,
        notifications: None,
        schedules: None,
        look_around: None,
        memory_tidy: None,
        mcp_tools: None,
        can_orchestrate_bots: None,
    };
    if let Err(err) = mgr.store().update_bot(params, now_ms) {
        tracing::warn!(
            bot = %bot_id,
            kind = ?err.kind(),
            "failed to sync Home chat agent switch onto bot config"
        );
    }
}

fn collect_bot_session_ids(mgr: &BotsManager, bot_id: &BotId) -> Vec<SessionId> {
    let mut ids = mgr.runtime().session_ids_for_bot(bot_id);
    if let Ok(rows) = mgr.journal().list_bot_sessions(Some(bot_id), false) {
        for rec in rows {
            if !ids.contains(&rec.session_id) {
                ids.push(rec.session_id);
            }
        }
    }
    ids
}
