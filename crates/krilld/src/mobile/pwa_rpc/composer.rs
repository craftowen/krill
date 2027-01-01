//! Session-scoped discovery. Configuration is evidence of available choices, never of a live model.
use super::{Backend, SessionId, Value, invalid, json};
use crate::agent::control::{LaunchAccount, StoredLaunch};
use crate::registry::Registry;
use crate::session::{Tap, lock};
use krill_proto::agent::{Agents, Profile};
use krill_proto::agent_history::ChatPollSnapshot;
use krill_proto::bots::{BotAgentModel, BotAgentModels};
use krill_proto::screen::Screen;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

mod agy;
mod claude;
mod native;
mod opencode;
mod pi;

#[derive(Clone)]
pub(super) struct PendingModelChange {
    generation: u64,
    context: Context,
    model: Option<String>,
    label: Option<String>,
    effort: Option<String>,
    clear_effort: bool,
}

#[derive(Clone, Debug)]
struct ResolvedSelection {
    model: Option<String>,
    label: Option<String>,
    effort: Option<String>,
    clear_effort: bool,
}

/// One provider's composer control. Everything that differs by provider lives behind this.
trait Adapter: Sync {
    /// Read-only choices. Configuration is reference data, never proof of the live model.
    fn catalog(&self, context: &Context) -> Value;
    /// Upgrades `catalog` to live control, or records why this session cannot have it.
    fn control(&self, context: &Context, live: &Live<'_>, catalog: &mut Value);
    /// True only when the live terminal screen proves this provider's native TUI is running
    /// (prevents a mock shell with a forged hook name from authorizing model/effort writes).
    fn has_native_authority(&self, context: &Context, live: &Live<'_>) -> bool;
    /// Validates and canonicalizes a model (+ optional effort) selection against this provider's catalog.
    fn resolve_model_selection(
        &self,
        context: &Context,
        live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<ResolvedSelection>;
    /// Validates and canonicalizes an effort-only selection, falling back to `fallback_model`
    /// when the live footer is temporarily obscured.
    fn resolve_effort_selection(
        &self,
        context: &Context,
        live: &Live<'_>,
        fallback_model: Option<&str>,
        effort: &str,
    ) -> io::Result<ResolvedSelection>;
    fn set_model(
        &self,
        context: &Context,
        live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<Value>;
    fn set_effort(&self, context: &Context, live: &Live<'_>, effort: &str) -> io::Result<Value>;
    /// Adds live model, effort and context to the polled `status`.
    fn observe(
        &self,
        context: &Context,
        live: &Live<'_>,
        catalog: &Value,
        snapshot: &ChatPollSnapshot,
        status: &mut Value,
    );
    /// Runs before an explicit catalog read, never on the polled status path.
    fn settle(&self, _context: &Context) {}
}

fn adapter(agent: &str) -> Option<&'static dyn Adapter> {
    match agent {
        "codex" => Some(&native::Codex),
        "claude" => Some(&claude::Claude),
        "agy" => Some(&agy::Agy),
        "pi" => Some(&pi::Pi),
        "opencode" | "opencode2" => Some(&opencode::OpenCode),
        _ => None,
    }
}

pub(super) struct Live<'a> {
    registry: &'a Weak<Registry>,
    dir: Option<&'a Path>,
    session: SessionId,
    screen_cache: std::sync::OnceLock<Option<Screen>>,
}

impl Live<'_> {
    /// Live PTY tap for an active session; composer checks guard actual writes.
    fn tap(&self) -> io::Result<Tap> {
        self.registry
            .upgrade()
            .ok_or_else(invalid)?
            .mobile_composer_tap(self.session)
    }

    fn working(&self) -> bool {
        self.registry
            .upgrade()
            .is_some_and(|registry| registry.agent_working(self.session))
    }

    /// Read-only, so it also works while the agent is busy. Cached per Live instance.
    fn screen(&self) -> Option<Screen> {
        self.screen_cache
            .get_or_init(|| self.registry.upgrade()?.session_capture(self.session))
            .clone()
    }
}

/// Native CLIs accept these commands mid-turn, while their output keeps the terminal moving.
fn command(
    tap: &Tap,
    working: bool,
    revision: u64,
    bytes: &[u8],
    accepts: impl Fn(&Screen, bool) -> bool,
) -> io::Result<()> {
    if working {
        tap.streaming_command(bytes, accepts)
    } else {
        tap.guarded_command(revision, bytes, accepts)
    }
}

const QUIET_WAIT: Duration = Duration::from_millis(800);

fn is_transient_idle_wait(err: &io::Error) -> bool {
    let msg = err.to_string();
    msg == "Wait for an idle terminal with an empty native composer"
        || msg == "Terminal input is busy"
}

/// Retries briefly (50ms steps up to 800ms) when an idle empty composer is only blocked by the
/// 250ms `last_input_ns` or 100ms `last_output` quiet guard (e.g. sequential `set_model` ->
/// `set_effort`). Returns `(revision, seq)` captured right before the successful write.
fn command_waiting(
    tap: &Tap,
    working: bool,
    initial_revision: u64,
    initial_seq: u64,
    bytes: &[u8],
    ready: impl Fn(&Screen) -> bool,
    accepts: impl Fn(&Screen, bool) -> bool,
) -> io::Result<(u64, u64)> {
    match command(tap, working, initial_revision, bytes, &accepts) {
        Ok(()) => return Ok((initial_revision, initial_seq)),
        Err(err) if !is_transient_idle_wait(&err) => return Err(err),
        Err(_) => {}
    }
    let deadline = Instant::now() + QUIET_WAIT;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let (screen, revision, seq) = tap.capture();
        if !ready(&screen) {
            if Instant::now() >= deadline {
                return Err(io::Error::other(
                    "Wait for an idle terminal with an empty native composer",
                ));
            }
            continue;
        }
        match command(tap, working, revision.0, bytes, &accepts) {
            Ok(()) => return Ok((revision.0, seq.0)),
            Err(err) if is_transient_idle_wait(&err) && Instant::now() < deadline => {}
            Err(err) => return Err(err),
        }
    }
}

const PENDING_POLL_INTERVAL: Duration = Duration::from_millis(150);
const PENDING_MAX_WAIT: Duration = Duration::from_mins(10);

fn is_queueable_wait_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::NotFound | io::ErrorKind::Unsupported
    ) {
        return false;
    }
    let msg = err.to_string();
    let trimmed = msg.trim();
    trimmed.starts_with("Wait for ")
        || trimmed == "Terminal input is busy"
        || trimmed == "Antigravity models are still loading. Try again in a moment."
        || trimmed == "Pi models are still loading. Try again in a moment."
}

fn queued_reply(resolved: &ResolvedSelection) -> Value {
    let mut reply = json!({"applied":true,"queued":true,"supported":true});
    if let Some(ref model) = resolved.model {
        set(&mut reply, "model", model.as_str().into());
    }
    if let Some(ref label) = resolved.label {
        set(&mut reply, "label", label.as_str().into());
    }
    if resolved.clear_effort {
        set(&mut reply, "effort", Value::Null);
    } else if let Some(ref effort) = resolved.effort {
        set(&mut reply, "effort", effort.as_str().into());
    }
    reply
}

#[derive(Clone)]
pub(super) struct Context {
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub agent: String,
    pub config: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

const WINDOWS_UNAVAILABLE: &str =
    "Verified model changes are unavailable on Windows. Keep chatting with the current model.";

fn ensure_model_change_platform(is_windows: bool) -> io::Result<()> {
    if is_windows {
        Err(io::Error::other(WINDOWS_UNAVAILABLE))
    } else {
        Ok(())
    }
}

impl Backend {
    fn journal_bot_session(
        &self,
        session: u64,
    ) -> Option<(
        Arc<Registry>,
        Arc<crate::bots::BotsManager>,
        krill_proto::bots::BotId,
        crate::bots::journal::JournalSessionRecord,
    )> {
        let registry = self.registry.upgrade()?;
        let mgr = Arc::clone(registry.bots_if_configured()?);
        let rec = mgr
            .journal()
            .get_session(SessionId(session))
            .ok()
            .flatten()?;
        if rec.lifecycle == krill_proto::bots::BotSessionLifecycle::Closed {
            return None;
        }
        Some((registry, mgr, rec.bot_id.clone(), rec))
    }

    fn structured_bot_session(
        &self,
        session: u64,
    ) -> Option<(
        Arc<Registry>,
        Arc<crate::bots::BotsManager>,
        krill_proto::bots::BotId,
        crate::bots::journal::JournalSessionRecord,
    )> {
        let (registry, mgr, bot_id, rec) = self.journal_bot_session(session)?;
        if rec.engine_mode != krill_proto::bots::BotEngineMode::Structured {
            return None;
        }
        Some((registry, mgr, bot_id, rec))
    }

    /// Returns journal-backed bot sessions whose model/effort picks should be updated directly
    /// through the journal + bot config (and live structured driver when awake): all `Structured`
    /// sessions AND all `AtRest` PTY-fallback sessions (`agy`, `pi`, `opencode`, `cursor`) that
    /// have no live PTY (`pid == 0`).
    fn journal_model_control_session(
        &self,
        session: u64,
    ) -> Option<(
        Arc<Registry>,
        Arc<crate::bots::BotsManager>,
        krill_proto::bots::BotId,
        crate::bots::journal::JournalSessionRecord,
    )> {
        let (registry, mgr, bot_id, rec) = self.journal_bot_session(session)?;
        if rec.engine_mode != krill_proto::bots::BotEngineMode::Structured
            && rec.lifecycle != krill_proto::bots::BotSessionLifecycle::AtRest
        {
            return None;
        }
        Some((registry, mgr, bot_id, rec))
    }

    pub(super) fn composer_models(&self, session: u64) -> io::Result<Value> {
        let context = self.composer_context(session)?;
        if let Some(adapter) = adapter(&context.agent) {
            adapter.settle(&context);
        }
        Ok(self.composer_catalog(&context, session))
    }

    fn composer_catalog(&self, context: &Context, session: u64) -> Value {
        let live = self.live(session);
        self.composer_catalog_with_live(context, session, &live)
    }

    pub(super) fn composer_catalog_with_live(
        &self,
        context: &Context,
        session: u64,
        live: &Live<'_>,
    ) -> Value {
        let mut models = context.models();
        if let Some((_, mgr, _, rec)) = self.structured_bot_session(session) {
            let account_home = rec.account_home.as_deref().map(Path::new);
            let cached_live = mgr
                .structured()
                .cached_models(&rec.provider, account_home)
                .or_else(|| {
                    account_home
                        .is_some()
                        .then(|| mgr.structured().cached_models(&rec.provider, None))
                        .flatten()
                        .filter(|_| {
                            is_host_default_provider_home(
                                &rec.provider,
                                &context.home,
                                account_home,
                            )
                        })
                });
            if let Some(cached) = cached_live
                && !cached.is_empty()
            {
                let mut seen: HashSet<String> = models
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_owned))
                    .collect();
                if let Some(items) = models.get_mut("items").and_then(Value::as_array_mut) {
                    for opt in cached {
                        if opt.disabled || !valid_id(&opt.id) || !seen.insert(opt.id.clone()) {
                            continue;
                        }
                        let label = if opt.display_name.trim().is_empty() {
                            opt.id.clone()
                        } else {
                            opt.display_name
                        };
                        let efforts: Vec<String> = opt
                            .supported_effort_levels
                            .into_iter()
                            .filter(|e| valid_effort(e))
                            .take(16)
                            .collect();
                        let default_effort = efforts.first().cloned();
                        items.push(json!({
                            "id": opt.id,
                            "label": label,
                            "efforts": efforts,
                            "default_effort": default_effort,
                        }));
                    }
                }
            }
            let has_items = models
                .get("items")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty());
            set(&mut models, "supported", true.into());
            if has_items {
                remove(&mut models, "reason");
                remove(&mut models, "loading");
            } else {
                let is_loading = models
                    .get("loading")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| {
                        models
                            .get("reason")
                            .and_then(Value::as_str)
                            .is_some_and(|r| r.to_ascii_lowercase().contains("still loading"))
                    });
                if is_loading {
                    set(&mut models, "loading", true.into());
                }
            }
            let active_model = rec
                .staged_switch
                .as_ref()
                .and_then(|s| s.model.as_deref())
                .or(rec.model.as_deref());
            if let Some(current) = active_model {
                set(&mut models, "current", current.into());
            }
            set(&mut models, "engine_mode", rec.engine_mode.as_str().into());
            set(&mut models, "lifecycle", rec.lifecycle.as_str().into());
            if rec.staged_switch.is_some() {
                set(&mut models, "model_queued", true.into());
            }
            return models;
        }
        if cfg!(windows) {
            set(&mut models, "reason", WINDOWS_UNAVAILABLE.into());
        } else if let Some(adapter) = adapter(&context.agent) {
            adapter.control(context, live, &mut models);
        }
        if let Some(pending) = self.pending_model_for(SessionId(session), &context.agent) {
            if let Some(model) = pending.model {
                set(&mut models, "current", model.into());
            }
            set(&mut models, "model_queued", true.into());
        }
        models
    }

    fn pending_model_for(&self, id: SessionId, agent: &str) -> Option<PendingModelChange> {
        lock(&self.pending_models)
            .get(&id)
            .filter(|entry| entry.context.agent == agent)
            .cloned()
    }

    pub(super) fn clear_pending_model(&self, id: SessionId) {
        lock(&self.pending_models).remove(&id);
    }

    /// Waits briefly (bounded up to ~3.5s) for an active queued model/effort change on `session`
    /// to finish (or applies it directly if idle and no worker holds the slot) before a prompt
    /// enters the PTY, preventing stale-model execution or PTY races with `run_pending_model_worker`.
    pub(super) fn flush_pending_model_before_prompt(&self, session: u64) {
        const FLUSH_TIMEOUT: Duration = Duration::from_millis(3_500);
        const POLL_STEP: Duration = Duration::from_millis(40);

        let id = SessionId(session);
        if !lock(&self.pending_models).contains_key(&id) {
            return;
        }
        let Some(reg) = self.registry.upgrade() else {
            return;
        };
        if reg.agent_working(id) || reg.mobile_composer_tap(id).is_err() {
            return;
        }
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        loop {
            let (pending_opt, worker_active) = {
                // Strictly preserve lock order: `pending_models` -> `pending_model_workers`.
                let map = lock(&self.pending_models);
                let entry = map.get(&id).cloned();
                let active = lock(&self.pending_model_workers).contains(&id);
                (entry, active)
            };
            let Some(pending) = pending_opt else {
                return;
            };
            if reg.agent_working(id) || reg.mobile_composer_tap(id).is_err() {
                return;
            }
            if worker_active {
                if Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(POLL_STEP);
                continue;
            }
            let claimed = {
                let map = lock(&self.pending_models);
                if map
                    .get(&id)
                    .is_none_or(|cur| cur.generation != pending.generation)
                {
                    continue;
                }
                lock(&self.pending_model_workers).insert(id)
            };
            if !claimed {
                if Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(POLL_STEP);
                continue;
            }
            let mut slot =
                PendingWorkerSlot::new(id, &self.pending_models, &self.pending_model_workers);
            loop {
                let Some(current) = slot.next_pending() else {
                    return;
                };
                if reg.agent_working(id) || reg.mobile_composer_tap(id).is_err() {
                    let needs_worker = slot.release_slot_keeping_pending();
                    if needs_worker {
                        let should_spawn = {
                            let map = lock(&self.pending_models);
                            map.contains_key(&id) && lock(&self.pending_model_workers).insert(id)
                        };
                        if should_spawn {
                            self.spawn_pending_model_worker(id);
                        }
                    }
                    return;
                }
                let outcome = apply_pending_model_once(
                    &self.registry,
                    self.dir.as_deref(),
                    &self.pending_models,
                    id,
                    &current,
                );
                match outcome {
                    Err(err) if is_queueable_wait_error(&err) => {
                        if Instant::now() >= deadline {
                            let needs_worker = slot.release_slot_keeping_pending();
                            if needs_worker {
                                let should_spawn = {
                                    let map = lock(&self.pending_models);
                                    map.contains_key(&id)
                                        && lock(&self.pending_model_workers).insert(id)
                                };
                                if should_spawn {
                                    self.spawn_pending_model_worker(id);
                                }
                            }
                            return;
                        }
                        std::thread::sleep(POLL_STEP);
                    }
                    Ok(_) | Err(_) => {
                        super::composer_status::invalidate_all();
                        if slot.release_if_empty(Some(current.generation), false) {
                            return;
                        }
                        if Instant::now() >= deadline {
                            let needs_worker = slot.release_slot_keeping_pending();
                            if needs_worker {
                                let should_spawn = {
                                    let map = lock(&self.pending_models);
                                    map.contains_key(&id)
                                        && lock(&self.pending_model_workers).insert(id)
                                };
                                if should_spawn {
                                    self.spawn_pending_model_worker(id);
                                }
                            }
                            return;
                        }
                    }
                }
            }
        }
    }

    fn session_accepts_queued_model(
        &self,
        id: SessionId,
        adapter: &dyn Adapter,
        context: &Context,
        live: &Live<'_>,
    ) -> bool {
        self.registry
            .upgrade()
            .is_some_and(|reg| reg.mobile_composer_tap(id).is_ok())
            && adapter.has_native_authority(context, live)
    }

    fn enqueue_pending_model(
        &self,
        id: SessionId,
        context: Context,
        resolved: &ResolvedSelection,
        merge_into_existing: bool,
    ) -> ResolvedSelection {
        let generation = self
            .pending_model_seq
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (merged, should_spawn) = {
            let mut map = lock(&self.pending_models);
            let next = if merge_into_existing
                && let Some(prev) = map.get(&id)
                && prev.context.agent == context.agent
            {
                PendingModelChange {
                    generation,
                    context,
                    model: resolved.model.clone().or_else(|| prev.model.clone()),
                    label: resolved.label.clone().or_else(|| prev.label.clone()),
                    effort: if resolved.clear_effort {
                        None
                    } else {
                        resolved.effort.clone().or_else(|| prev.effort.clone())
                    },
                    clear_effort: resolved.clear_effort,
                }
            } else {
                PendingModelChange {
                    generation,
                    context,
                    model: resolved.model.clone(),
                    label: resolved.label.clone(),
                    effort: resolved.effort.clone(),
                    clear_effort: resolved.clear_effort,
                }
            };
            let out = ResolvedSelection {
                model: next.model.clone(),
                label: next.label.clone(),
                effort: next.effort.clone(),
                clear_effort: next.clear_effort,
            };
            map.insert(id, next);
            // Lock order is strictly `pending_models` -> `pending_model_workers` everywhere.
            let should_spawn = lock(&self.pending_model_workers).insert(id);
            (out, should_spawn)
        };
        if should_spawn {
            self.spawn_pending_model_worker(id);
        }
        merged
    }

    fn spawn_pending_model_worker(&self, id: SessionId) {
        let registry = self.registry.clone();
        let dir = self.dir.clone();
        let pending_models = Arc::clone(&self.pending_models);
        let pending_workers = Arc::clone(&self.pending_model_workers);
        if std::thread::Builder::new()
            .name(format!("model-apply-{}", id.0))
            .spawn(move || {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_pending_model_worker(
                        &registry,
                        dir.as_deref(),
                        &pending_models,
                        &pending_workers,
                        id,
                    );
                }))
                .is_err()
                {
                    tracing::error!(session = id.0, "mobile model-apply worker panicked");
                }
            })
            .is_err()
        {
            let _models = lock(&self.pending_models);
            lock(&self.pending_model_workers).remove(&id);
        }
    }

    fn transcript_observed_model(&self, session: u64, context: &Context) -> Option<String> {
        let registry = self.registry.upgrade()?;
        let snapshot = registry.resolve_chat_transcript(SessionId(session));
        let status = super::composer_status::read(&snapshot, context).ok()?;
        status
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    pub(super) fn set_composer_model(
        &self,
        session: u64,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<Value> {
        if let Some((registry, mgr, bot_id, rec)) = self.journal_model_control_session(session) {
            return self
                .set_structured_bot_model(&registry, &mgr, &bot_id, &rec, session, model, effort);
        }
        ensure_model_change_platform(cfg!(windows))?;
        let context = self.composer_context(session)?;
        let Some(adapter) = adapter(&context.agent) else {
            return validate_model(&context.models(), model);
        };
        let id = SessionId(session);
        let live = self.live(session);
        let resolved = adapter.resolve_model_selection(&context, &live, model, effort)?;
        match adapter.set_model(&context, &live, model, effort) {
            Ok(value) => {
                if value.get("applied").and_then(Value::as_bool) == Some(true) {
                    self.clear_pending_model(id);
                }
                Ok(value)
            }
            Err(err)
                if is_queueable_wait_error(&err)
                    && self.session_accepts_queued_model(id, adapter, &context, &live) =>
            {
                let queued = self.enqueue_pending_model(id, context, &resolved, false);
                Ok(queued_reply(&queued))
            }
            Err(err) => Err(err),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured composer model update"
    )]
    fn set_structured_bot_model(
        &self,
        registry: &Registry,
        mgr: &crate::bots::BotsManager,
        bot_id: &krill_proto::bots::BotId,
        rec: &crate::bots::journal::JournalSessionRecord,
        session: u64,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<Value> {
        let model_trimmed = model.trim();
        if !valid_id(model_trimmed) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid model identifier",
            ));
        }
        let effort_clean = match effort.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let lower = raw.to_ascii_lowercase();
                if !valid_effort(&lower) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Invalid reasoning effort level",
                    ));
                }
                Some(lower)
            }
            None => None,
        };
        let label =
            self.composer_context(session)
                .ok()
                .and_then(|ctx| {
                    let catalog = self.composer_catalog(&ctx, session);
                    catalog
                        .get("items")
                        .and_then(Value::as_array)
                        .and_then(|items| {
                            items.iter().find_map(|item| {
                                (item.get("id").and_then(Value::as_str) == Some(model_trimmed))
                                    .then(|| {
                                        item.get("label")
                                            .and_then(Value::as_str)
                                            .unwrap_or(model_trimmed)
                                            .to_owned()
                                    })
                            })
                        })
                })
                .unwrap_or_else(|| model_trimmed.to_owned());

        let sid = SessionId(session);
        let ts = super::unix_ms();
        let live_driver = mgr.structured().driver(sid);
        let busy =
            mgr.runtime().turn_running(sid) || live_driver.as_ref().is_some_and(|d| !d.is_idle());
        let model_changed = rec.model.as_deref() != Some(model_trimmed);
        if busy {
            let base = rec.staged_switch.clone();
            let same_provider_base = base.as_ref().filter(|s| {
                krill_proto::agent::canonical_id(&s.agent_id)
                    == krill_proto::agent::canonical_id(&rec.provider)
            });
            let staged_effort = effort_clean.clone().or_else(|| {
                if model_changed {
                    None
                } else {
                    same_provider_base
                        .and_then(|s| s.effort.clone())
                        .or_else(|| rec.effort.clone())
                }
            });
            let staged = krill_proto::bots::StagedBotSwitch {
                agent_id: rec.provider.clone(),
                model: Some(model_trimmed.to_owned()),
                effort: staged_effort,
                permission_mode: base
                    .as_ref()
                    .and_then(|s| s.permission_mode)
                    .or(rec.permission_mode),
                model_label: Some(label.clone()),
            };
            mgr.journal()
                .set_staged_switch(sid, Some(&staged), ts)
                .map_err(io::Error::other)?;
            let effort_patch = match effort_clean.as_ref() {
                Some(eff) => krill_proto::bots::FieldPatch::Set(eff.clone()),
                None if model_changed => krill_proto::bots::FieldPatch::Clear,
                None => krill_proto::bots::FieldPatch::Unchanged,
            };
            crate::bots::sync::keep_session_picks_on_bot(
                mgr,
                bot_id,
                sid,
                &rec.provider,
                &krill_proto::bots::FieldPatch::Set(model_trimmed.to_owned()),
                &effort_patch,
                None,
                ts,
            );
            let _ = registry;
            self.clear_pending_model(sid);
            super::composer_status::invalidate_all();
            super::feed::notify_chat_session(session);
            return Ok(json!({
                "applied": true,
                "staged": true,
                "supported": true,
                "model": model_trimmed,
                "label": label,
                "effort": staged.effort,
                "staged_switch": staged,
            }));
        }

        let mut deferred = false;
        if let Some(driver) = live_driver {
            match driver.set_model(model_trimmed).map_err(io::Error::other)? {
                crate::bots::structured::LiveOptionApply::Applied { .. } => {}
                crate::bots::structured::LiveOptionApply::DeferredToNextTurn { .. } => {
                    deferred = true;
                }
                crate::bots::structured::LiveOptionApply::Unsupported { reason } => {
                    return Err(io::Error::other(reason));
                }
            }
            if let Some(ref eff) = effort_clean {
                match driver.set_effort(eff).map_err(io::Error::other)? {
                    crate::bots::structured::LiveOptionApply::Applied { .. } => {}
                    crate::bots::structured::LiveOptionApply::DeferredToNextTurn { .. } => {
                        deferred = true;
                    }
                    crate::bots::structured::LiveOptionApply::Unsupported { reason } => {
                        return Err(io::Error::other(reason));
                    }
                }
            } else if model_changed && rec.effort.is_some() {
                driver.clear_effort().ok();
            }
        }
        let effort_patch = match effort_clean.as_ref() {
            Some(eff) => krill_proto::bots::FieldPatch::Set(eff.clone()),
            None if model_changed => krill_proto::bots::FieldPatch::Clear,
            None => krill_proto::bots::FieldPatch::Unchanged,
        };
        let effective_effort = match effort_patch {
            krill_proto::bots::FieldPatch::Set(ref eff) => Some(eff.clone()),
            krill_proto::bots::FieldPatch::Clear => None,
            krill_proto::bots::FieldPatch::Unchanged => rec.effort.clone(),
        };
        mgr.journal()
            .update_session_options(
                sid,
                krill_proto::bots::FieldPatch::Set(model_trimmed.to_owned()),
                effort_patch.clone(),
                None,
                krill_proto::bots::FieldPatch::Unchanged,
                ts,
            )
            .map_err(io::Error::other)?;
        if rec.staged_switch.as_ref().is_some_and(|s| {
            krill_proto::agent::canonical_id(&s.agent_id)
                == krill_proto::agent::canonical_id(&rec.provider)
        }) {
            mgr.journal().set_staged_switch(sid, None, ts).ok();
        }
        crate::bots::sync::keep_session_picks_on_bot(
            mgr,
            bot_id,
            sid,
            &rec.provider,
            &krill_proto::bots::FieldPatch::Set(model_trimmed.to_owned()),
            &effort_patch,
            None,
            ts,
        );
        let _ = registry;
        self.clear_pending_model(sid);
        super::composer_status::invalidate_all();
        super::feed::notify_chat_session(session);
        Ok(json!({
            "applied": true,
            "staged": false,
            "deferred": deferred,
            "supported": true,
            "model": model_trimmed,
            "label": label,
            "effort": effective_effort,
        }))
    }

    pub(super) fn composer_status(&self, session: u64) -> io::Result<Value> {
        let context = self.composer_context(session)?;
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let snapshot = registry.resolve_chat_transcript(SessionId(session));
        let mut value = super::composer_status::read(&snapshot, &context)?;
        let live = self.live(session);
        let catalog = self.composer_catalog_with_live(&context, session, &live);
        set(
            &mut value,
            "models",
            catalog.get("items").cloned().unwrap_or_else(|| json!([])),
        );
        let supported = catalog
            .get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        set(&mut value, "supported", supported.into());
        if !supported
            && let Some(reason) = catalog
                .get("reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            set(&mut value, "reason", reason.into());
        }
        set(&mut value, "effort_supported", false.into());
        if let Some((_, mgr, _, rec)) = self.journal_bot_session(session) {
            let sid = SessionId(session);
            let live_driver = mgr.structured().driver(sid);
            let working = mgr.runtime().turn_running(sid)
                || live_driver.as_ref().is_some_and(|d| !d.is_idle())
                || registry.agent_working(sid);
            let active_model = rec
                .staged_switch
                .as_ref()
                .and_then(|s| s.model.as_deref())
                .or(rec.model.as_deref());
            if let Some(model_id) = active_model {
                set(&mut value, "model", model_id.into());
                let label = catalog
                    .get("items")
                    .and_then(Value::as_array)
                    .and_then(|items| {
                        items.iter().find_map(|item| {
                            (item.get("id").and_then(Value::as_str) == Some(model_id))
                                .then(|| item.get("label").and_then(Value::as_str))
                                .flatten()
                        })
                    })
                    .unwrap_or(model_id);
                set(&mut value, "model_label", label.into());
            }
            let active_effort = rec
                .staged_switch
                .as_ref()
                .and_then(|s| s.effort.as_deref())
                .or(rec.effort.as_deref());
            if let Some(effort_id) = active_effort {
                set(&mut value, "effort", effort_id.into());
            }
            if rec.engine_mode == krill_proto::bots::BotEngineMode::Structured
                || rec.lifecycle == krill_proto::bots::BotSessionLifecycle::AtRest
            {
                set(&mut value, "supported", true.into());
                let effort_ok = rec.engine_mode == krill_proto::bots::BotEngineMode::Structured
                    || catalog
                        .get("items")
                        .and_then(Value::as_array)
                        .is_some_and(|items| {
                            items.iter().any(|item| {
                                item.get("efforts")
                                    .and_then(Value::as_array)
                                    .is_some_and(|arr| !arr.is_empty())
                            })
                        })
                    || matches!(
                        krill_proto::agent::canonical_id(&rec.provider),
                        "agy" | "pi" | "codex" | "claude" | "opencode" | "omp" | "cursor" | "grok"
                    );
                set(&mut value, "effort_supported", effort_ok.into());
                remove(&mut value, "reason");
            }
            set(&mut value, "engine_mode", rec.engine_mode.as_str().into());
            set(&mut value, "lifecycle", rec.lifecycle.as_str().into());
            set(&mut value, "working", working.into());
            if let Some(ref staged) = rec.staged_switch
                && let Ok(staged_val) = serde_json::to_value(staged)
            {
                set(&mut value, "staged_switch", staged_val);
                set(&mut value, "model_queued", true.into());
            }
            let usage = mgr
                .structured()
                .last_context_usage(sid)
                .map(|u| u.to_proto())
                .or(rec.context_usage);
            if let Some(usage) = usage {
                let used = usage
                    .input_tokens
                    .saturating_add(usage.cache_creation_input_tokens)
                    .saturating_add(usage.cache_read_input_tokens);
                let limit = usage.context_window_tokens;
                if limit > 0
                    && let (Ok(num), Ok(den)) = (u32::try_from(used), u32::try_from(limit))
                {
                    set(
                        &mut value,
                        "context",
                        json!({
                            "used": used,
                            "limit": limit,
                            "percent": (f64::from(num) / f64::from(den) * 100.0).clamp(0.0, 100.0),
                        }),
                    );
                }
            }
        } else if let Some(adapter) = adapter(&context.agent) {
            adapter.observe(&context, &live, &catalog, &snapshot, &mut value);
        }
        if let Some(pending) = self.pending_model_for(SessionId(session), &context.agent) {
            if let Some(ref model) = pending.model {
                set(&mut value, "model", model.as_str().into());
            }
            if let Some(ref label) = pending.label {
                set(&mut value, "model_label", label.as_str().into());
            }
            if pending.clear_effort {
                set(&mut value, "effort", Value::Null);
            } else if let Some(ref effort) = pending.effort {
                set(&mut value, "effort", effort.as_str().into());
            }
            set(&mut value, "model_queued", true.into());
        }
        let identity = crate::agent_history::chat::generation(&snapshot);
        let generation =
            super::hex(ring::digest::digest(&ring::digest::SHA256, identity.as_bytes()).as_ref());
        set(&mut value, "generation", generation.into());
        Ok(value)
    }

    pub(super) fn set_composer_effort(
        &self,
        session: u64,
        effort: &str,
        model_hint: Option<&str>,
    ) -> io::Result<Value> {
        if let Some((registry, mgr, bot_id, rec)) = self.journal_model_control_session(session) {
            return self.set_structured_bot_effort(
                &registry, &mgr, &bot_id, &rec, session, effort, model_hint,
            );
        }
        ensure_model_change_platform(cfg!(windows))?;
        let context = self.composer_context(session)?;
        let Some(adapter) = adapter(&context.agent) else {
            return Err(no_current_model());
        };
        let id = SessionId(session);
        let live = self.live(session);
        let existing_pending = self.pending_model_for(id, &context.agent);
        let fallback_model = existing_pending
            .as_ref()
            .and_then(|p| p.model.clone())
            .or_else(|| {
                model_hint
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| self.transcript_observed_model(session, &context));
        let resolved = match adapter.resolve_effort_selection(
            &context,
            &live,
            fallback_model.as_deref(),
            effort,
        ) {
            Ok(resolved) => resolved,
            Err(err)
                if is_queueable_wait_error(&err)
                    && self.session_accepts_queued_model(id, adapter, &context, &live) =>
            {
                let catalog = adapter.catalog(&context);
                if catalog_contains_effort(&catalog, effort) {
                    let queued_sel = ResolvedSelection {
                        model: None,
                        label: None,
                        effort: Some(effort.trim().to_ascii_lowercase()),
                        clear_effort: false,
                    };
                    let queued = self.enqueue_pending_model(id, context, &queued_sel, true);
                    return Ok(queued_reply(&queued));
                }
                let has_items = catalog
                    .get("items")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty());
                if has_items {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Effort is not in this session model's discovered catalog",
                    ));
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        if existing_pending.is_some()
            && self.session_accepts_queued_model(id, adapter, &context, &live)
        {
            let merged = self.enqueue_pending_model(id, context, &resolved, true);
            return Ok(queued_reply(&merged));
        }
        let immediate = if matches!(context.agent.as_str(), "claude" | "pi") {
            adapter.set_effort(&context, &live, effort)
        } else if let Some(ref model) = resolved.model {
            adapter.set_model(&context, &live, model, Some(effort))
        } else {
            adapter.set_effort(&context, &live, effort)
        };
        match immediate {
            Ok(value) => {
                if value.get("applied").and_then(Value::as_bool) == Some(true) {
                    self.clear_pending_model(id);
                }
                Ok(value)
            }
            Err(err)
                if is_queueable_wait_error(&err)
                    && self.session_accepts_queued_model(id, adapter, &context, &live) =>
            {
                let queued = self.enqueue_pending_model(id, context, &resolved, true);
                Ok(queued_reply(&queued))
            }
            Err(err) => Err(err),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured composer effort update"
    )]
    fn set_structured_bot_effort(
        &self,
        registry: &Registry,
        mgr: &crate::bots::BotsManager,
        bot_id: &krill_proto::bots::BotId,
        rec: &crate::bots::journal::JournalSessionRecord,
        session: u64,
        effort: &str,
        model_hint: Option<&str>,
    ) -> io::Result<Value> {
        let effort_clean = effort.trim().to_ascii_lowercase();
        if !valid_effort(&effort_clean) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid reasoning effort level",
            ));
        }
        let effective_model = model_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(rec.model.as_deref());
        let sid = SessionId(session);
        let ts = super::unix_ms();
        let live_driver = mgr.structured().driver(sid);
        let busy =
            mgr.runtime().turn_running(sid) || live_driver.as_ref().is_some_and(|d| !d.is_idle());
        if busy {
            let base = rec.staged_switch.clone();
            let same_provider_base = base.as_ref().filter(|s| {
                krill_proto::agent::canonical_id(&s.agent_id)
                    == krill_proto::agent::canonical_id(&rec.provider)
            });
            let staged = krill_proto::bots::StagedBotSwitch {
                agent_id: rec.provider.clone(),
                model: same_provider_base
                    .and_then(|s| s.model.clone())
                    .or_else(|| effective_model.map(str::to_owned)),
                effort: Some(effort_clean.clone()),
                permission_mode: base
                    .as_ref()
                    .and_then(|s| s.permission_mode)
                    .or(rec.permission_mode),
                model_label: same_provider_base.and_then(|s| s.model_label.clone()),
            };
            mgr.journal()
                .set_staged_switch(sid, Some(&staged), ts)
                .map_err(io::Error::other)?;
            crate::bots::sync::keep_session_picks_on_bot(
                mgr,
                bot_id,
                sid,
                &rec.provider,
                &krill_proto::bots::FieldPatch::Unchanged,
                &krill_proto::bots::FieldPatch::Set(effort_clean.clone()),
                None,
                ts,
            );
            let _ = registry;
            self.clear_pending_model(sid);
            super::composer_status::invalidate_all();
            super::feed::notify_chat_session(session);
            return Ok(json!({
                "applied": true,
                "staged": true,
                "supported": true,
                "model": effective_model,
                "effort": effort_clean,
                "staged_switch": staged,
            }));
        }

        let mut deferred = false;
        if let Some(driver) = live_driver {
            match driver.set_effort(&effort_clean).map_err(io::Error::other)? {
                crate::bots::structured::LiveOptionApply::Applied { .. } => {}
                crate::bots::structured::LiveOptionApply::DeferredToNextTurn { .. } => {
                    deferred = true;
                }
                crate::bots::structured::LiveOptionApply::Unsupported { reason } => {
                    return Err(io::Error::other(reason));
                }
            }
        }
        mgr.journal()
            .update_session_options(
                sid,
                krill_proto::bots::FieldPatch::Unchanged,
                krill_proto::bots::FieldPatch::Set(effort_clean.clone()),
                None,
                krill_proto::bots::FieldPatch::Unchanged,
                ts,
            )
            .map_err(io::Error::other)?;
        crate::bots::sync::keep_session_picks_on_bot(
            mgr,
            bot_id,
            sid,
            &rec.provider,
            &krill_proto::bots::FieldPatch::Unchanged,
            &krill_proto::bots::FieldPatch::Set(effort_clean.clone()),
            None,
            ts,
        );
        let _ = registry;
        self.clear_pending_model(sid);
        super::composer_status::invalidate_all();
        super::feed::notify_chat_session(session);
        Ok(json!({
            "applied": true,
            "staged": false,
            "deferred": deferred,
            "supported": true,
            "model": effective_model,
            "effort": effort_clean,
        }))
    }

    pub(super) fn live(&self, session: u64) -> Live<'_> {
        Live {
            registry: &self.registry,
            dir: self.dir.as_deref(),
            session: SessionId(session),
            screen_cache: std::sync::OnceLock::new(),
        }
    }

    pub(super) fn prewarm_composer(&self, session: u64) {
        if let Ok(context) = self.composer_context(session) {
            match context.agent.as_str() {
                "agy" => agy::prewarm(&context),
                "codex" => native::prewarm_codex(&context),
                "pi" | "omp" => pi::prewarm(&context),
                "opencode" | "opencode2" => opencode::prewarm(&context),
                _ => {}
            }
        }
    }

    pub(super) fn composer_context(&self, session: u64) -> io::Result<Context> {
        // Resolve a live session before touching any account/project metadata. Client paths are never accepted.
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let cwd = registry.mobile_session_cwd(SessionId(session))?;
        let control = registry.agent_control();
        let stored = control.stored(SessionId(session))?;
        let status = registry.mobile_session_status_nonblocking(SessionId(session));
        let journal_rec = registry
            .bots_if_configured()
            .and_then(|mgr| mgr.journal().get_session(SessionId(session)).ok().flatten())
            .filter(|rec| rec.lifecycle != krill_proto::bots::BotSessionLifecycle::Closed);
        let agent = status
            .as_ref()
            .map(|s| s.agent.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| status.as_ref().and_then(|s| s.foreground.as_deref()))
            .or_else(|| {
                journal_rec
                    .as_ref()
                    .map(|r| r.provider.as_str())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let home = krill_proto::os::home_dir().ok_or_else(invalid)?;
        let effective_stored = stored.as_ref().filter(|_| {
            journal_rec
                .as_ref()
                .is_none_or(|r| r.engine_mode != krill_proto::bots::BotEngineMode::Structured)
        });
        let mut ctx = resolve(
            &home,
            &cwd,
            agent,
            effective_stored,
            &control.agents()?,
            |key| std::env::var(key).ok(),
        );
        if effective_stored.is_none()
            && let Some(ref rec) = journal_rec
            && let Some(ref account_home) = rec.account_home
            && !account_home.trim().is_empty()
        {
            ctx.config = Some(PathBuf::from(account_home));
        }
        Ok(ctx)
    }
}

fn no_current_model() -> io::Error {
    io::Error::other("Wait for an idle chat with an observed current model")
}

fn catalog_contains_effort(catalog: &Value, effort: &str) -> bool {
    let trimmed = effort.trim();
    if trimmed.is_empty()
        || trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return false;
    }
    catalog
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("efforts")
                    .and_then(Value::as_array)
                    .is_some_and(|efforts| {
                        efforts.iter().any(|e| {
                            e.as_str()
                                .is_some_and(|val| val.eq_ignore_ascii_case(trimmed))
                        })
                    })
            })
        })
}

/// Owns a session's active slot in `pending_model_workers`.
/// Disarms atomically under `pending_models -> pending_model_workers` once released so
/// dropping an exiting worker can never erase a newly spawned successor worker's slot.
struct PendingWorkerSlot<'a> {
    id: SessionId,
    models: &'a Mutex<HashMap<SessionId, PendingModelChange>>,
    workers: &'a Mutex<HashSet<SessionId>>,
    active: bool,
}

impl<'a> PendingWorkerSlot<'a> {
    fn new(
        id: SessionId,
        models: &'a Mutex<HashMap<SessionId, PendingModelChange>>,
        workers: &'a Mutex<HashSet<SessionId>>,
    ) -> Self {
        Self {
            id,
            models,
            workers,
            active: true,
        }
    }

    fn next_pending(&mut self) -> Option<PendingModelChange> {
        let map = lock(self.models);
        if let Some(entry) = map.get(&self.id) {
            Some(entry.clone())
        } else {
            lock(self.workers).remove(&self.id);
            self.active = false;
            None
        }
    }

    fn release_if_empty(&mut self, clear_generation: Option<u64>, force_clear: bool) -> bool {
        let mut map = lock(self.models);
        if force_clear {
            map.remove(&self.id);
        } else if let Some(expected_gen) = clear_generation
            && map
                .get(&self.id)
                .is_some_and(|cur| cur.generation == expected_gen)
        {
            map.remove(&self.id);
        }
        if map.contains_key(&self.id) {
            return false;
        }
        lock(self.workers).remove(&self.id);
        self.active = false;
        true
    }

    fn release_slot_keeping_pending(&mut self) -> bool {
        let map = lock(self.models);
        let still_pending = map.contains_key(&self.id);
        lock(self.workers).remove(&self.id);
        self.active = false;
        still_pending
    }
}

fn apply_pending_model_once(
    registry: &Weak<Registry>,
    dir: Option<&Path>,
    pending_models: &Mutex<HashMap<SessionId, PendingModelChange>>,
    id: SessionId,
    pending: &PendingModelChange,
) -> io::Result<Value> {
    let Some(adapter) = adapter(&pending.context.agent) else {
        return Ok(json!({"applied":false}));
    };
    let live = Live {
        registry,
        dir,
        session: id,
        screen_cache: std::sync::OnceLock::new(),
    };
    if matches!(pending.context.agent.as_str(), "claude" | "pi") {
        if let Some(ref model) = pending.model {
            match adapter.set_model(&pending.context, &live, model, None) {
                Ok(_) => {
                    if let Some(ref effort) = pending.effort {
                        // Model applied; narrow pending entry to effort-only so a retry never re-sends `/model`.
                        {
                            let mut map = lock(pending_models);
                            if let Some(cur) = map.get_mut(&id)
                                && cur.generation == pending.generation
                            {
                                cur.model = None;
                            }
                        }
                        adapter.set_effort(&pending.context, &live, effort)
                    } else {
                        Ok(json!({"applied":true}))
                    }
                }
                Err(err) => Err(err),
            }
        } else if let Some(ref effort) = pending.effort {
            adapter.set_effort(&pending.context, &live, effort)
        } else {
            Ok(json!({"applied":true}))
        }
    } else if let Some(ref model) = pending.model {
        adapter.set_model(&pending.context, &live, model, pending.effort.as_deref())
    } else if let Some(ref effort) = pending.effort {
        adapter.set_effort(&pending.context, &live, effort)
    } else {
        Ok(json!({"applied":true}))
    }
}

impl Drop for PendingWorkerSlot<'_> {
    fn drop(&mut self) {
        if self.active {
            // Preserve strict lock order `pending_models` -> `pending_model_workers`.
            let mut map = lock(self.models);
            map.remove(&self.id);
            lock(self.workers).remove(&self.id);
            self.active = false;
        }
    }
}

fn run_pending_model_worker(
    registry: &Weak<Registry>,
    dir: Option<&Path>,
    pending_models: &Mutex<HashMap<SessionId, PendingModelChange>>,
    pending_workers: &Mutex<HashSet<SessionId>>,
    id: SessionId,
) {
    let mut slot = PendingWorkerSlot::new(id, pending_models, pending_workers);
    let mut active_generation: Option<u64> = None;
    let mut deadline = Instant::now() + PENDING_MAX_WAIT;
    loop {
        let Some(pending) = slot.next_pending() else {
            return;
        };
        if active_generation != Some(pending.generation) {
            active_generation = Some(pending.generation);
            deadline = Instant::now() + PENDING_MAX_WAIT;
        }
        if Instant::now() >= deadline {
            let _ = slot.release_if_empty(None, true);
            return;
        }
        let Some(reg) = registry.upgrade() else {
            let _ = slot.release_if_empty(None, true);
            return;
        };
        if reg.mobile_composer_tap(id).is_err() {
            let _ = slot.release_if_empty(None, true);
            return;
        }
        if adapter(&pending.context.agent).is_none() {
            if slot.release_if_empty(Some(pending.generation), false) {
                return;
            }
            continue;
        }
        let outcome = apply_pending_model_once(registry, dir, pending_models, id, &pending);
        match outcome {
            Err(err) if is_queueable_wait_error(&err) => {
                std::thread::sleep(PENDING_POLL_INTERVAL);
            }
            Ok(_) | Err(_) => {
                super::composer_status::invalidate_all();
                if slot.release_if_empty(Some(pending.generation), false) {
                    return;
                }
            }
        }
    }
}

pub(crate) fn prewarm_agy_launch(home: &Path, config: Option<PathBuf>) {
    agy::prewarm_path(home, config);
}

fn is_host_default_provider_home(provider: &str, home: &Path, account_home: Option<&Path>) -> bool {
    let Some(path) = account_home.filter(|p| !p.as_os_str().is_empty()) else {
        return true;
    };
    match krill_proto::agent::canonical_id(provider) {
        "claude" => path == home.join(".claude"),
        "codex" => path == home.join(".codex"),
        "agy" => {
            path == home
                || path == home.join(".gemini")
                || path == home.join(".gemini/antigravity-cli")
        }
        "opencode" | "opencode2" => path == home.join(".config/opencode"),
        "pi" | "omp" => path == home.join(".pi/agent"),
        _ => false,
    }
}

pub(crate) fn prewarm_provider_models(home: &Path, provider: &str, account_home: Option<PathBuf>) {
    let canon = krill_proto::agent::canonical_id(provider);
    let config = account_home.filter(|p| {
        !p.as_os_str().is_empty() && !is_host_default_provider_home(canon, home, Some(p.as_path()))
    });
    let ctx = Context {
        home: home.to_path_buf(),
        cwd: home.to_path_buf(),
        agent: canon.to_owned(),
        config,
        env: BTreeMap::new(),
    };
    match canon {
        "agy" => agy::prewarm(&ctx),
        "codex" => native::prewarm_codex(&ctx),
        "pi" | "omp" => pi::prewarm(&ctx),
        "opencode" | "opencode2" => opencode::prewarm(&ctx),
        _ => {}
    }
}

pub(crate) fn evict_agy_cache() {
    agy::evict_cache();
}

pub(crate) fn fold_agy_model_selection(
    config: Option<&Path>,
    model: &str,
    effort: Option<&str>,
) -> Option<(String, String)> {
    agy::fold_listed_family(config, model, effort)
}

pub(crate) fn agy_version_problem(exe: &Path, ssh: bool) -> Option<(String, String)> {
    agy::installed_version_problem(exe, ssh)
}

pub(crate) fn agy_composer_ready(screen: &krill_proto::screen::Screen) -> bool {
    agy::composer_ready(screen)
}

/// Models a new bot can launch `agent` with, read from the same catalog the chat composer shows.
/// Waits like an explicit composer read does, so a cold Antigravity list is fetched, not skipped.
pub(crate) fn launch_models(home: &Path, agents: &Agents, agent: &str) -> BotAgentModels {
    let context = resolve(home, home, agent, None, agents, |key| {
        std::env::var(key).ok()
    });
    if context.agent == "claude" {
        return claude::launch_models(&context);
    }
    if context.agent == "agy" {
        agy::Agy.settle(&context);
        return agy::launch_models(&context);
    }
    if context.agent == "pi" {
        pi::Pi.settle(&context);
        return pi::launch_models(&context);
    }
    if matches!(context.agent.as_str(), "opencode" | "opencode2") {
        opencode::OpenCode.settle(&context);
        return opencode::launch_models(&context);
    }
    let catalog = context.models();
    let models = catalog
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id").and_then(Value::as_str)?;
            let label = item.get("label").and_then(Value::as_str).unwrap_or(id);
            Some(BotAgentModel {
                id: id.to_owned(),
                label: label.to_owned(),
            })
        })
        .collect();
    BotAgentModels {
        models,
        reason: None,
    }
}

pub(super) fn command_context(
    stored: Option<&StoredLaunch>,
    agents: &Agents,
    observed: &str,
) -> String {
    let profile = stored.map_or(observed, |s| s.profile.as_str());
    let configured = agents
        .resolve_by_id_or_name(profile)
        .map(|(_, profile)| profile);
    let bytes = serde_json::to_vec(&(profile, stored.and_then(|s| s.account.as_ref()), configured))
        .unwrap_or_default();
    super::hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref())
}

fn set(value: &mut Value, key: &str, item: Value) {
    if let Some(fields) = value.as_object_mut() {
        fields.insert(key.into(), item);
    }
}

fn remove(value: &mut Value, key: &str) {
    if let Some(fields) = value.as_object_mut() {
        fields.remove(key);
    }
}

fn observe_live_model(value: &mut Value, model: &str) {
    if value.get("model").and_then(Value::as_str) != Some(model) {
        set(value, "context", Value::Null);
        set(value, "effort", Value::Null);
    }
    set(value, "model", model.into());
}

fn valid_effort(effort: &str) -> bool {
    matches!(
        effort,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    )
}

fn validate_effort(catalog: &Value, model: &str, effort: Option<&str>) -> io::Result<()> {
    let Some(effort) = effort else {
        return Ok(());
    };
    let supported = valid_effort(effort)
        && catalog
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|item| item.get("id").and_then(Value::as_str) == Some(model))
            .is_some_and(|item| {
                item.get("efforts")
                    .and_then(Value::as_array)
                    .is_some_and(|levels| levels.iter().any(|value| value.as_str() == Some(effort)))
                    || item.get("default_effort").and_then(Value::as_str) == Some(effort)
            });
    if !supported {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Effort is not in this session model's discovered catalog",
        ));
    }
    Ok(())
}

fn is_known_provider(agent: &str) -> bool {
    matches!(
        agent,
        "codex" | "claude" | "agy" | "cursor" | "opencode" | "pi" | "omp" | "grok"
    )
}

fn provider(agent: &str, profile: Option<&Profile>) -> String {
    if let Some(found) = krill_proto::agent::resolve_provider(agent, profile) {
        return found.to_owned();
    }
    let program = profile.and_then(Profile::program).unwrap_or(agent);
    let resolved = krill_proto::agent::executable_id(program);
    if resolved == "opencode2" {
        "opencode".to_owned()
    } else {
        resolved.to_owned()
    }
}

fn resolve(
    home: &Path,
    cwd: &Path,
    observed: &str,
    stored: Option<&StoredLaunch>,
    agents: &Agents,
    inherited: impl Fn(&str) -> Option<String>,
) -> Context {
    let stored_profile = stored
        .and_then(|s| agents.resolve_by_id_or_name(&s.profile))
        .map(|(_, p)| p);
    let observed_profile = agents.resolve_by_id_or_name(observed).map(|(_, p)| p);
    let observed_provider = provider(observed, observed_profile);
    let stored_provider = stored.map(|s| provider(&s.profile, stored_profile));
    // Hooks report canonical provider names; retain the actual custom launch profile's env.
    // Also keep the stored launch profile when `observed` is a generic wrapper/shell (e.g. `bash`/`node`).
    let use_stored = stored.is_some()
        && (observed.is_empty()
            || stored_provider.as_deref() == Some(observed_provider.as_str())
            || (!is_known_provider(&observed_provider)
                && stored_provider.as_deref().is_some_and(is_known_provider)));
    let profile = if use_stored {
        stored_profile
    } else {
        observed_profile
    };
    let agent = if use_stored {
        stored_provider.unwrap_or(observed_provider)
    } else {
        provider(observed, profile)
    };
    let key = match agent.as_str() {
        "claude" => "CLAUDE_CONFIG_DIR",
        "codex" => "CODEX_HOME",
        "agy" => "ANTIGRAVITY_CLI_HOME",
        "opencode" => "OPENCODE_CONFIG_DIR",
        "pi" | "omp" => "PI_CODING_AGENT_DIR",
        _ => "",
    };
    let account = stored
        .and_then(|s| s.account.as_ref())
        .filter(|a| a.env_key == key);
    let configured = if let Some(LaunchAccount { dir, .. }) = account {
        // An explicitly recorded host account must not inherit a different profile selected later.
        (!dir.is_empty()).then(|| dir.clone())
    } else {
        profile
            .and_then(|p| p.env.get(key).cloned())
            .or_else(|| inherited(key))
    };
    Context {
        home: home.to_owned(),
        cwd: cwd.to_owned(),
        agent,
        config: configured.filter(|p| !p.is_empty()).map(|p| {
            let path = PathBuf::from(p);
            if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            }
        }),
        env: profile.map(|p| p.env.clone()).unwrap_or_default(),
    }
}

fn read(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() || file.metadata().ok()?.len() > 2 * 1024 * 1024 {
        return None;
    }
    let mut bytes = String::new();
    file.take(2 * 1024 * 1024 + 1)
        .read_to_string(&mut bytes)
        .ok()?;
    (bytes.len() <= 2 * 1024 * 1024).then_some(bytes)
}

fn valid_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !id.split('/').any(|part| part == "..")
        && id.len() <= 160
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
}

/// Read-only discovery results, deduplicated and bounded.
#[derive(Default)]
struct Discovered(BTreeMap<String, Value>);

impl Discovered {
    fn add(&mut self, id: &str, label: &str, metadata: Option<&Value>) {
        if valid_id(id) && self.0.len() < 128 {
            self.0.entry(id.to_owned()).or_insert_with(|| json!({"id":id,"label":label.chars().filter(|c| !c.is_control()).take(160).collect::<String>(),"efforts":metadata.and_then(|m|m.get("supported_reasoning_levels")).and_then(Value::as_array).into_iter().flatten().filter_map(|e|e.get("effort").and_then(Value::as_str)).filter(|e|valid_effort(e)).take(16).collect::<Vec<_>>(),"default_effort":metadata.and_then(|m|m.get("default_reasoning_level")).and_then(Value::as_str).filter(|e|valid_effort(e))}));
        }
    }

    fn into_catalog(self, agent: &str, reason: &str) -> Value {
        let truncated = self.0.len() == 128;
        json!({"agent":agent,"supported":false,"current":null,"items":self.0.into_values().collect::<Vec<_>>(),"truncated":truncated,"reason":reason})
    }
}

impl Context {
    pub(super) fn models(&self) -> Value {
        adapter(&self.agent).map_or_else(
            || Discovered::default().into_catalog(&self.agent, "This provider does not expose verified model control for the running chat session. No model was changed."),
            |adapter| adapter.catalog(self),
        )
    }

    #[cfg(test)]
    pub(super) fn test_context(home: PathBuf, cwd: PathBuf, agent: &str) -> Self {
        Self {
            home,
            cwd,
            agent: agent.to_owned(),
            config: None,
            env: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn set_model(&self, id: &str) -> io::Result<Value> {
        validate_model(&self.models(), id)
    }
}

fn validate_model(catalog: &Value, id: &str) -> io::Result<Value> {
    if !valid_id(id)
        || !catalog
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("id").and_then(Value::as_str) == Some(id))
            })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Model is not in this session's discovered catalog",
        ));
    }
    // Never send a blind TUI /model command, resume a replacement, or mutate account config.
    Ok(json!({"applied":false,"supported":false,"reason":catalog.get("reason")}))
}

#[cfg(test)]
mod tests;
