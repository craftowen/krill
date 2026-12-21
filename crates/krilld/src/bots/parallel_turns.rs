//! Inline parallel turns & warm standby worker pool for personal bot `Home` chats.
//!
//! When a user sends a new prompt to a personal bot's `Home` chat while the primary `Home`
//! session is busy working on an earlier request, Krill immediately dispatches the new request
//! onto an isolated worker PTY (preferring a pre-warmed standby slot when available) instead of
//! blocking the user behind a FIFO wait queue.
//!
//! Invariants:
//! - Concurrency is strictly bounded (`MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT = 3`).
//! - Internal parallel worker sessions and warm standby sessions are hidden from `ListBotSessions`,
//!   `ListBotRecentChats`, auto-title generation, desktop-to-connector mirroring, and generic idle
//!   hibernation sweeps.
//! - Warm standby holds at most 1 pre-warmed slot per bot (only for `takes_bot_instructions`
//!   agents, burning zero tokens while idle) and auto-reclaims after `WARM_STANDBY_IDLE_TTL_MS`
//!   (180 s) via `BotsManager::tick_periodic`.
//! - Finished parallel turns are bridged back into the `Home` session's context on the next `Home`
//!   prompt using fenced untrusted blocks (`fence_quoted_text`), marked `synced_to_home = true`
//!   only after delivery succeeds.
//! - `state` mutex is strictly a leaf lock: NEVER perform disk/store/registry I/O while holding it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use krill_proto::SessionId;
use krill_proto::bots::{BotId, BotParallelTurn, BotParallelTurnStatus, fence_quoted_text};
use serde::{Deserialize, Serialize};

use crate::bots::recent_chats::inline_untrusted;
use crate::session::lock;

/// Maximum simultaneous in-flight parallel turns allowed per bot.
pub const MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT: usize = 3;
/// Maximum persisted parallel turns retained per bot (oldest finished turns are pruned first).
pub const MAX_STORED_TURNS_PER_BOT: usize = 32;
/// Idle timeout before an unused warm standby worker is automatically terminated (3 minutes).
pub const WARM_STANDBY_IDLE_TTL_MS: u64 = 180_000;
/// Maximum display characters for the one-line `reply_to_preview` quote badge.
const REPLY_TO_PREVIEW_MAX_CHARS: usize = 72;
/// Maximum characters per prompt/reply when bridging completed parallel turns back to `Home`.
const HOME_SYNC_PROMPT_CHARS: usize = 120;
const HOME_SYNC_REPLY_CHARS: usize = 320;
const MAX_HOME_SYNC_TURNS: usize = 6;
/// Maximum characters retained in `reply_text` per persisted parallel turn.
const MAX_REPLY_TEXT_BYTES: usize = 16_384;
/// Persisted store filename under `<bots_root>/`.
const PARALLEL_TURNS_FILE: &str = "parallel-turns.json";

/// Returns whether an agent runtime supports zero-token system-instruction prewarming.
#[must_use]
pub(crate) fn can_prewarm_agent_id(agent_id: &str) -> bool {
    matches!(
        krill_proto::agent::canonical_id(agent_id),
        "claude" | "codex" | "pi" | "omp" | "agy" | "opencode" | "opencode2"
    )
}

/// Formats a single-line bounded quote preview for `reply_to_preview`.
#[must_use]
pub(crate) fn format_reply_to_preview(prompt: &str) -> String {
    let cleaned = inline_untrusted(prompt, REPLY_TO_PREVIEW_MAX_CHARS);
    if cleaned.is_empty() {
        "(request)".to_owned()
    } else {
        cleaned
    }
}

/// Truncates text cleanly on a UTF-8 char boundary.
fn cap_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s.get(..end).unwrap_or_default().to_owned();
    out.push('…');
    out
}

/// Builds the contextualized prompt sent to a parallel worker session so it understands what
/// `Home` is currently working on without taking over `Home`'s primary task.
#[must_use]
pub(crate) fn build_parallel_worker_prompt(
    user_prompt: &str,
    home_last_prompt: Option<&str>,
    home_last_reply: Option<&str>,
    prior_parallel_exchange: Option<(&str, Option<&str>)>,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    sections.push(
        "[Parallel request in Home chat]\n\
         The primary Home session is currently busy with an earlier task. Handle ONLY the user \
         request below directly, accurately, and concisely in the user's language. Do not repeat \
         the primary task or manage unrelated sessions."
            .to_owned(),
    );
    if let Some((prev_q, prev_a)) = prior_parallel_exchange {
        let q = inline_untrusted(prev_q, HOME_SYNC_PROMPT_CHARS);
        let mut ctx = format!("Previous request in this parallel thread: {q}");
        if let Some(a) = prev_a.map(str::trim).filter(|s| !s.is_empty()) {
            let capped = inline_untrusted(a, HOME_SYNC_REPLY_CHARS);
            ctx.push_str("\nPrevious reply: ");
            ctx.push_str(&capped);
        }
        sections.push(format!(
            "Prior parallel context:\n{}",
            fence_quoted_text(&ctx)
        ));
    } else {
        let mut parent_lines: Vec<String> = Vec::new();
        if let Some(hp) = home_last_prompt.map(str::trim).filter(|s| !s.is_empty()) {
            let capped = inline_untrusted(hp, HOME_SYNC_PROMPT_CHARS);
            if !capped.is_empty() {
                parent_lines.push(format!("Home active request: {capped}"));
            }
        }
        if let Some(hr) = home_last_reply.map(str::trim).filter(|s| !s.is_empty()) {
            let capped = inline_untrusted(hr, HOME_SYNC_REPLY_CHARS);
            if !capped.is_empty() {
                parent_lines.push(format!("Home recent reply: {capped}"));
            }
        }
        if !parent_lines.is_empty() {
            sections.push(format!(
                "Primary Home chat context (for awareness only):\n{}",
                fence_quoted_text(&parent_lines.join("\n"))
            ));
        }
    }
    sections.push(format!("User request:\n{}", user_prompt.trim()));
    sections.join("\n\n")
}

/// Pre-warmed standby worker slot for a single bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmStandbySlot {
    pub session_id: SessionId,
    pub agent_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub created_at_ms: u64,
    pub last_used_at_ms: u64,
}

/// Strategy resolved by [`BotParallelTurnsStore::plan_followup`] for continuing a parallel turn.
#[derive(Debug, Clone)]
pub enum FollowUpPlan {
    /// Reuse the turn's still-live idle worker session (instant, keeps full worker transcript).
    ReuseWorker {
        turn_id: String,
        worker_session_id: SessionId,
        home_session_id: SessionId,
    },
    /// Spawn (or claim warm standby for) a fresh parallel turn carrying the prior turn's context.
    SpawnWithContext {
        home_session_id: SessionId,
        prior_prompt: String,
        prior_reply: Option<String>,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedParallelTurns {
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    turns: Vec<BotParallelTurn>,
}

#[derive(Debug, Default)]
struct ParallelTurnsState {
    loaded: bool,
    next_seq: u64,
    turns: Vec<BotParallelTurn>,
    worker_to_turn: HashMap<SessionId, String>,
    standby_slots: HashMap<BotId, WarmStandbySlot>,
    prewarming: HashSet<BotId>,
    internal_sessions: HashSet<SessionId>,
}

/// Thread-safe, lazily-loaded store for inline parallel turns and the 1-slot warm standby pool.
#[derive(Debug)]
pub struct BotParallelTurnsStore {
    root: PathBuf,
    io_lock: Mutex<()>,
    state: Mutex<ParallelTurnsState>,
    has_internal: AtomicBool,
}

impl BotParallelTurnsStore {
    /// Creates a new strictly-lazy store rooted at `<bots_root>`. Performs zero disk I/O until used.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        let has_file = root.join(PARALLEL_TURNS_FILE).exists();
        Self {
            root,
            io_lock: Mutex::new(()),
            state: Mutex::new(ParallelTurnsState::default()),
            has_internal: AtomicBool::new(has_file),
        }
    }

    /// Fast-path check whether `session_id` is an internal parallel worker or warm standby session.
    #[must_use]
    pub fn is_internal_session(&self, session_id: SessionId) -> bool {
        if !self.has_internal.load(Ordering::Acquire) {
            return false;
        }
        self.ensure_loaded();
        lock(&self.state).internal_sessions.contains(&session_id)
    }

    /// Returns a snapshot of all internal parallel/standby session IDs without holding locks
    /// across caller operations. Fast-paths with zero allocations when none exist.
    #[must_use]
    pub fn internal_sessions_snapshot(&self) -> HashSet<SessionId> {
        if !self.has_internal.load(Ordering::Acquire) {
            return HashSet::new();
        }
        self.ensure_loaded();
        lock(&self.state).internal_sessions.clone()
    }

    /// Registers a session ID as an internal parallel/standby session BEFORE it becomes visible
    /// in `BotRuntime::sessions` so concurrent listings never flash it.
    pub fn register_internal_session(&self, session_id: SessionId) {
        self.ensure_loaded();
        lock(&self.state).internal_sessions.insert(session_id);
        self.has_internal.store(true, Ordering::Release);
    }

    /// Returns true if `session_id` is currently mapped to an active parallel turn.
    #[must_use]
    pub fn is_active_worker_session(&self, session_id: SessionId) -> bool {
        if !self.has_internal.load(Ordering::Acquire) {
            return false;
        }
        self.ensure_loaded();
        let st = lock(&self.state);
        st.worker_to_turn.get(&session_id).is_some_and(|tid| {
            st.turns
                .iter()
                .find(|t| t.turn_id == *tid)
                .is_some_and(|t| t.status.is_active())
        })
    }

    /// Lists parallel turns for `bot_id`, optionally filtered to a single `home_session_id`.
    #[must_use]
    pub fn list_turns(
        &self,
        bot_id: &BotId,
        home_session_id: Option<SessionId>,
        include_finished: bool,
    ) -> Vec<BotParallelTurn> {
        if !self.has_internal.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.ensure_loaded();
        let st = lock(&self.state);
        st.turns
            .iter()
            .filter(|t| {
                &t.bot_id == bot_id
                    && home_session_id.is_none_or(|hid| t.home_session_id == hid)
                    && (include_finished || t.status.is_active())
            })
            .cloned()
            .collect()
    }

    /// Reserves a new `Starting` parallel turn, enforcing `MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT`.
    pub fn reserve_turn(
        &self,
        bot_id: &BotId,
        home_session_id: SessionId,
        prompt: &str,
        model: Option<String>,
        now_ms: u64,
    ) -> Result<BotParallelTurn, String> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Err("parallel prompt must not be empty".to_owned());
        }
        self.ensure_loaded();
        let (turn, snapshot) = {
            let mut st = lock(&self.state);
            let active_count = st
                .turns
                .iter()
                .filter(|t| &t.bot_id == bot_id && t.status.is_active())
                .count();
            if active_count >= MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT {
                return Err(format!(
                    "parallel turn limit reached ({MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT} active turns for this bot); wait for one to finish or cancel an active turn"
                ));
            }
            st.next_seq = st.next_seq.saturating_add(1);
            let turn_id = format!("pt-{}", st.next_seq);
            let turn = BotParallelTurn {
                turn_id,
                bot_id: bot_id.clone(),
                home_session_id,
                worker_session_id: None,
                prompt: trimmed.to_owned(),
                reply_to_preview: format_reply_to_preview(trimmed),
                status: BotParallelTurnStatus::Starting,
                reply_text: None,
                error: None,
                model,
                warm_start: false,
                synced_to_home: false,
                started_at_ms: now_ms,
                updated_at_ms: now_ms,
                finished_at_ms: None,
            };
            st.turns.push(turn.clone());
            Self::prune_bot_turns_locked(&mut st, bot_id);
            let snap = Self::snapshot_locked(&st);
            (turn, snap)
        };
        self.has_internal.store(true, Ordering::Release);
        self.persist_snapshot(&snapshot);
        Ok(turn)
    }

    /// Removes an unstarted reservation when synchronous worker launch fails before execution.
    pub fn rollback_reservation(&self, turn_id: &str) {
        self.ensure_loaded();
        let snapshot = {
            let mut st = lock(&self.state);
            let before = st.turns.len();
            st.turns.retain(|t| t.turn_id != turn_id);
            if st.turns.len() == before {
                return;
            }
            Self::snapshot_locked(&st)
        };
        self.persist_snapshot(&snapshot);
    }

    /// Binds a live worker session to a reserved parallel turn and moves it to `Running`.
    pub fn bind_worker(
        &self,
        turn_id: &str,
        worker_session_id: SessionId,
        model: Option<String>,
        warm_start: bool,
        now_ms: u64,
    ) -> Option<BotParallelTurn> {
        self.ensure_loaded();
        let (updated, snapshot) = {
            let mut st = lock(&self.state);
            let turn = st.turns.iter_mut().find(|t| t.turn_id == turn_id)?;
            turn.worker_session_id = Some(worker_session_id);
            turn.status = BotParallelTurnStatus::Running;
            turn.warm_start = warm_start;
            if model.is_some() {
                turn.model = model;
            }
            turn.updated_at_ms = now_ms;
            let cloned = turn.clone();
            st.worker_to_turn
                .insert(worker_session_id, turn_id.to_owned());
            st.internal_sessions.insert(worker_session_id);
            let snap = Self::snapshot_locked(&st);
            (cloned, snap)
        };
        self.has_internal.store(true, Ordering::Release);
        self.persist_snapshot(&snapshot);
        Some(updated)
    }

    /// Updates a running turn's live streaming preview without altering its status.
    pub fn update_live_preview(&self, turn_id: &str, preview: &str, now_ms: u64) {
        let trimmed = preview.trim();
        if trimmed.is_empty() {
            return;
        }
        self.ensure_loaded();
        let mut st = lock(&self.state);
        if let Some(turn) = st.turns.iter_mut().find(|t| t.turn_id == turn_id)
            && turn.status.is_active()
        {
            let capped = cap_utf8_bytes(trimmed, MAX_REPLY_TEXT_BYTES);
            if turn.reply_text.as_deref() != Some(capped.as_str()) {
                turn.reply_text = Some(capped);
                turn.updated_at_ms = now_ms;
            }
        }
    }

    /// Completes an active parallel turn bound to `worker_session_id` cleanly.
    pub fn complete_worker_turn(
        &self,
        worker_session_id: SessionId,
        reply: Option<String>,
        now_ms: u64,
    ) -> Option<BotParallelTurn> {
        if !self.has_internal.load(Ordering::Acquire) {
            return None;
        }
        self.ensure_loaded();
        let (updated, snapshot) = {
            let mut st = lock(&self.state);
            let turn_id = st.worker_to_turn.get(&worker_session_id)?.clone();
            let turn = st.turns.iter_mut().find(|t| t.turn_id == turn_id)?;
            if !turn.status.is_active() {
                return None;
            }
            turn.status = BotParallelTurnStatus::Done;
            if let Some(text) = reply.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                turn.reply_text = Some(cap_utf8_bytes(&text, MAX_REPLY_TEXT_BYTES));
            }
            turn.error = None;
            turn.updated_at_ms = now_ms;
            turn.finished_at_ms = Some(now_ms);
            let cloned = turn.clone();
            let snap = Self::snapshot_locked(&st);
            (cloned, snap)
        };
        self.persist_snapshot(&snapshot);
        Some(updated)
    }

    /// Completes an active parallel turn bound to `worker_session_id` with a recovered reply.
    pub fn complete_worker_session(
        &self,
        worker_session_id: SessionId,
        reply: &str,
        now_ms: u64,
    ) -> Option<BotParallelTurn> {
        self.complete_worker_turn(worker_session_id, Some(reply.to_owned()), now_ms)
    }

    /// Fails an active parallel turn bound to `worker_session_id` (e.g. startup failure or exit).
    /// Also removes `worker_session_id` from warm standby if it was an idle standby slot.
    pub fn fail_worker_session(
        &self,
        worker_session_id: SessionId,
        error: &str,
        now_ms: u64,
    ) -> Option<BotParallelTurn> {
        if !self.has_internal.load(Ordering::Acquire) {
            return None;
        }
        self.ensure_loaded();
        let (updated, snapshot) = {
            let mut st = lock(&self.state);
            st.standby_slots
                .retain(|_, slot| slot.session_id != worker_session_id);
            let turn_id = st.worker_to_turn.get(&worker_session_id).cloned()?;
            let turn = st.turns.iter_mut().find(|t| t.turn_id == turn_id)?;
            if !turn.status.is_active() {
                return None;
            }
            turn.status = BotParallelTurnStatus::Failed;
            turn.error = Some(cap_utf8_bytes(error.trim(), 512));
            turn.updated_at_ms = now_ms;
            turn.finished_at_ms = Some(now_ms);
            let cloned = turn.clone();
            let snap = Self::snapshot_locked(&st);
            (cloned, snap)
        };
        self.persist_snapshot(&snapshot);
        Some(updated)
    }

    /// Cancels an active parallel turn owned by `bot_id`, returning the updated turn and its
    /// `worker_session_id` so the caller can terminate the PTY outside locks.
    pub fn cancel_turn(
        &self,
        bot_id: &BotId,
        turn_id: &str,
        now_ms: u64,
    ) -> Result<(BotParallelTurn, Option<SessionId>), String> {
        self.ensure_loaded();
        let (updated, worker_sid, snapshot) = {
            let mut st = lock(&self.state);
            let turn = st
                .turns
                .iter_mut()
                .find(|t| t.turn_id == turn_id && &t.bot_id == bot_id)
                .ok_or_else(|| format!("parallel turn not found: {turn_id}"))?;
            let worker_sid = turn.worker_session_id;
            if turn.status.is_active() {
                turn.status = BotParallelTurnStatus::Canceled;
                turn.updated_at_ms = now_ms;
                turn.finished_at_ms = Some(now_ms);
            }
            let cloned = turn.clone();
            if let Some(sid) = worker_sid {
                st.worker_to_turn.remove(&sid);
            }
            let snap = Self::snapshot_locked(&st);
            (cloned, worker_sid, snap)
        };
        self.persist_snapshot(&snapshot);
        Ok((updated, worker_sid))
    }

    /// Plans how to handle a follow-up message targeted at an existing parallel turn.
    pub fn plan_followup(
        &self,
        bot_id: &BotId,
        turn_id: &str,
        is_worker_live_and_idle: impl Fn(SessionId) -> bool,
    ) -> Result<FollowUpPlan, String> {
        self.ensure_loaded();
        let st = lock(&self.state);
        let turn = st
            .turns
            .iter()
            .find(|t| t.turn_id == turn_id && &t.bot_id == bot_id)
            .ok_or_else(|| format!("parallel turn not found: {turn_id}"))?;
        if turn.status == BotParallelTurnStatus::Done
            && let Some(worker_sid) = turn.worker_session_id
            && is_worker_live_and_idle(worker_sid)
        {
            return Ok(FollowUpPlan::ReuseWorker {
                turn_id: turn.turn_id.clone(),
                worker_session_id: worker_sid,
                home_session_id: turn.home_session_id,
            });
        }
        Ok(FollowUpPlan::SpawnWithContext {
            home_session_id: turn.home_session_id,
            prior_prompt: turn.prompt.clone(),
            prior_reply: turn.reply_text.clone(),
        })
    }

    /// Re-opens a completed turn for an in-place follow-up on its live idle worker session.
    pub fn reopen_for_followup(
        &self,
        bot_id: &BotId,
        turn_id: &str,
        followup_prompt: &str,
        now_ms: u64,
    ) -> Result<BotParallelTurn, String> {
        let trimmed = followup_prompt.trim();
        if trimmed.is_empty() {
            return Err("follow-up prompt must not be empty".to_owned());
        }
        self.ensure_loaded();
        let (updated, snapshot) = {
            let mut st = lock(&self.state);
            let active_count = st
                .turns
                .iter()
                .filter(|t| &t.bot_id == bot_id && t.status.is_active())
                .count();
            if active_count >= MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT {
                return Err(format!(
                    "parallel turn limit reached ({MAX_CONCURRENT_PARALLEL_TURNS_PER_BOT} active turns for this bot)"
                ));
            }
            let turn = st
                .turns
                .iter_mut()
                .find(|t| t.turn_id == turn_id && &t.bot_id == bot_id)
                .ok_or_else(|| format!("parallel turn not found: {turn_id}"))?;
            trimmed.clone_into(&mut turn.prompt);
            turn.reply_to_preview = format_reply_to_preview(trimmed);
            turn.status = BotParallelTurnStatus::Running;
            turn.reply_text = None;
            turn.error = None;
            turn.synced_to_home = false;
            turn.started_at_ms = now_ms;
            turn.updated_at_ms = now_ms;
            turn.finished_at_ms = None;
            let worker_sid = turn.worker_session_id;
            let cloned = turn.clone();
            if let Some(sid) = worker_sid {
                st.worker_to_turn.insert(sid, turn_id.to_owned());
            }
            let snap = Self::snapshot_locked(&st);
            (cloned, snap)
        };
        self.persist_snapshot(&snapshot);
        Ok(updated)
    }

    /// Formats finished parallel turns that have not yet been bridged into `Home`'s context.
    /// Returns `(turn_ids, formatted_prefix)` so the caller can mark them synced ONLY after
    /// `Home` delivery succeeds.
    #[must_use]
    pub fn format_unsynced_home_context(
        &self,
        bot_id: &BotId,
        home_session_id: SessionId,
    ) -> Option<(Vec<String>, String)> {
        if !self.has_internal.load(Ordering::Acquire) {
            return None;
        }
        self.ensure_loaded();
        let st = lock(&self.state);
        let unsynced: Vec<&BotParallelTurn> = st
            .turns
            .iter()
            .filter(|t| {
                &t.bot_id == bot_id
                    && t.home_session_id == home_session_id
                    && !t.status.is_active()
                    && !t.synced_to_home
            })
            .collect();
        if unsynced.is_empty() {
            return None;
        }
        let start = unsynced.len().saturating_sub(MAX_HOME_SYNC_TURNS);
        let selected = unsynced.get(start..).unwrap_or_default();
        let mut ids = Vec::with_capacity(unsynced.len());
        for t in &unsynced {
            ids.push(t.turn_id.clone());
        }
        let mut lines = Vec::with_capacity(selected.len());
        for t in selected {
            let q = inline_untrusted(&t.prompt, HOME_SYNC_PROMPT_CHARS);
            let outcome = match t.status {
                BotParallelTurnStatus::Done => t
                    .reply_text
                    .as_deref()
                    .map(|r| inline_untrusted(r, HOME_SYNC_REPLY_CHARS))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "(completed)".to_owned()),
                BotParallelTurnStatus::Failed => {
                    let err = t.error.as_deref().unwrap_or("failed");
                    format!("(failed: {})", inline_untrusted(err, 120))
                }
                BotParallelTurnStatus::Canceled => "(canceled by owner)".to_owned(),
                BotParallelTurnStatus::Starting | BotParallelTurnStatus::Running => continue,
            };
            lines.push(format!("- Request: {q}\n  Result: {outcome}"));
        }
        if lines.is_empty() {
            return None;
        }
        let block = format!(
            "[Parallel turns completed in this chat while you were busy — for context only]\n{}",
            fence_quoted_text(&lines.join("\n"))
        );
        Some((ids, block))
    }

    /// Marks the given parallel turn IDs as synced back into `Home`'s context.
    pub fn mark_synced_to_home(&self, turn_ids: &[String]) {
        if turn_ids.is_empty() {
            return;
        }
        self.ensure_loaded();
        let snapshot = {
            let mut st = lock(&self.state);
            let mut changed = false;
            for t in &mut st.turns {
                if turn_ids.iter().any(|id| id == &t.turn_id) && !t.synced_to_home {
                    t.synced_to_home = true;
                    changed = true;
                }
            }
            if !changed {
                return;
            }
            Self::snapshot_locked(&st)
        };
        self.persist_snapshot(&snapshot);
    }

    /// Claims a matching live warm standby worker for `(bot_id, agent_id, model, effort)`.
    /// Returns `(claimed_session_id, stale_session_ids_to_kill)`.
    pub fn claim_standby(
        &self,
        bot_id: &BotId,
        agent_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        is_ready_live: impl Fn(SessionId) -> bool,
    ) -> (Option<SessionId>, Vec<SessionId>) {
        self.ensure_loaded();
        let mut st = lock(&self.state);
        let Some(slot) = st.standby_slots.remove(bot_id) else {
            return (None, Vec::new());
        };
        let canon_slot = krill_proto::agent::canonical_id(&slot.agent_id);
        let canon_req = krill_proto::agent::canonical_id(agent_id);
        let matches_cfg = canon_slot == canon_req
            && slot.model.as_deref() == model
            && slot.effort.as_deref() == effort;
        if matches_cfg && is_ready_live(slot.session_id) {
            (Some(slot.session_id), Vec::new())
        } else {
            (None, vec![slot.session_id])
        }
    }

    /// Begins a warm standby prewarm for `bot_id` if no live slot exists and none is in flight.
    /// Returns `(should_prewarm, dead_slot_to_cleanup)`.
    pub fn begin_prewarm(
        &self,
        bot_id: &BotId,
        agent_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        is_live: impl Fn(SessionId) -> bool,
    ) -> (bool, Option<SessionId>) {
        self.ensure_loaded();
        let mut st = lock(&self.state);
        if st.prewarming.contains(bot_id) {
            return (false, None);
        }
        let mut dead_slot = None;
        if let Some(existing) = st.standby_slots.get(bot_id) {
            let matches_cfg = krill_proto::agent::canonical_id(&existing.agent_id)
                == krill_proto::agent::canonical_id(agent_id)
                && existing.model.as_deref() == model
                && existing.effort.as_deref() == effort;
            if matches_cfg && is_live(existing.session_id) {
                return (false, None);
            }
            if let Some(removed) = st.standby_slots.remove(bot_id) {
                dead_slot = Some(removed.session_id);
            }
        }
        st.prewarming.insert(bot_id.clone());
        (true, dead_slot)
    }

    /// Finishes a warm standby prewarm, storing the new slot (or returning a replaced session ID
    /// for the caller to kill if another slot raced in).
    pub fn finish_prewarm(
        &self,
        bot_id: &BotId,
        slot: Option<WarmStandbySlot>,
    ) -> Option<SessionId> {
        self.ensure_loaded();
        let mut st = lock(&self.state);
        st.prewarming.remove(bot_id);
        let slot = slot?;
        st.internal_sessions.insert(slot.session_id);
        self.has_internal.store(true, Ordering::Release);
        st.standby_slots
            .insert(bot_id.clone(), slot)
            .map(|old| old.session_id)
    }

    /// Reaps warm standby slots idle for at least `WARM_STANDBY_IDLE_TTL_MS` (180 s).
    #[must_use]
    pub fn take_expired_standby(&self, now_ms: u64) -> Vec<SessionId> {
        if !self.has_internal.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.ensure_loaded();
        let mut st = lock(&self.state);
        let expired_bots: Vec<BotId> = st
            .standby_slots
            .iter()
            .filter(|(_, slot)| {
                now_ms.saturating_sub(slot.last_used_at_ms) >= WARM_STANDBY_IDLE_TTL_MS
            })
            .map(|(bid, _)| bid.clone())
            .collect();
        let mut sids = Vec::with_capacity(expired_bots.len());
        for bid in expired_bots {
            if let Some(slot) = st.standby_slots.remove(&bid) {
                sids.push(slot.session_id);
            }
        }
        sids
    }

    /// Drains any warm standby slot for `bot_id` (e.g. after model/agent config change or delete).
    #[must_use]
    pub fn drain_standby_for_bot(&self, bot_id: &BotId) -> Option<SessionId> {
        if !self.has_internal.load(Ordering::Acquire) {
            return None;
        }
        self.ensure_loaded();
        lock(&self.state)
            .standby_slots
            .remove(bot_id)
            .map(|slot| slot.session_id)
    }

    /// Cleans up all turns & warm standby slots when a bot is deleted.
    /// Returns all worker/standby session IDs that should be terminated.
    #[must_use]
    pub fn delete_bot_turns(&self, bot_id: &BotId) -> Vec<SessionId> {
        if !self.has_internal.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.ensure_loaded();
        let (sids, snapshot) = {
            let mut st = lock(&self.state);
            let mut sids = Vec::new();
            if let Some(slot) = st.standby_slots.remove(bot_id) {
                sids.push(slot.session_id);
            }
            st.prewarming.remove(bot_id);
            let worker_sids: Vec<SessionId> = st
                .turns
                .iter()
                .filter(|t| &t.bot_id == bot_id)
                .filter_map(|t| t.worker_session_id)
                .collect();
            for sid in worker_sids {
                sids.push(sid);
                st.worker_to_turn.remove(&sid);
            }
            let before = st.turns.len();
            st.turns.retain(|t| &t.bot_id != bot_id);
            let snap = (st.turns.len() != before).then(|| Self::snapshot_locked(&st));
            (sids, snap)
        };
        if let Some(snap) = snapshot {
            self.persist_snapshot(&snap);
        }
        sids
    }

    /// Reconciles persisted active parallel turns after a daemon restart.
    pub fn reconcile_on_boot(&self, is_live: impl Fn(SessionId) -> bool, now_ms: u64) {
        if !self.has_internal.load(Ordering::Acquire) {
            return;
        }
        self.ensure_loaded();
        let snapshot = {
            let mut st = lock(&self.state);
            let mut changed = false;
            for t in &mut st.turns {
                if t.status.is_active() {
                    let alive = t.worker_session_id.is_some_and(&is_live);
                    if !alive {
                        t.status = BotParallelTurnStatus::Failed;
                        t.error = Some("daemon restarted before parallel turn finished".to_owned());
                        t.updated_at_ms = now_ms;
                        t.finished_at_ms = Some(now_ms);
                        changed = true;
                    }
                }
            }
            if !changed {
                return;
            }
            Self::snapshot_locked(&st)
        };
        self.persist_snapshot(&snapshot);
    }

    fn ensure_loaded(&self) {
        {
            let st = lock(&self.state);
            if st.loaded {
                return;
            }
        }
        let path = self.root.join(PARALLEL_TURNS_FILE);
        let persisted: PersistedParallelTurns = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => PersistedParallelTurns::default(),
        };
        let mut st = lock(&self.state);
        if st.loaded {
            return;
        }
        st.loaded = true;
        st.next_seq = st.next_seq.max(persisted.next_seq);
        if st.turns.is_empty() {
            for t in persisted.turns {
                if let Some(sid) = t.worker_session_id {
                    st.internal_sessions.insert(sid);
                    if t.status.is_active() {
                        st.worker_to_turn.insert(sid, t.turn_id.clone());
                    }
                }
                st.turns.push(t);
            }
        }
        if !st.internal_sessions.is_empty() || !st.turns.is_empty() {
            self.has_internal.store(true, Ordering::Release);
        }
    }

    fn prune_bot_turns_locked(st: &mut ParallelTurnsState, bot_id: &BotId) {
        let bot_count = st.turns.iter().filter(|t| &t.bot_id == bot_id).count();
        if bot_count <= MAX_STORED_TURNS_PER_BOT {
            return;
        }
        let mut to_remove = bot_count.saturating_sub(MAX_STORED_TURNS_PER_BOT);
        st.turns.retain(|t| {
            if to_remove > 0 && &t.bot_id == bot_id && !t.status.is_active() {
                to_remove -= 1;
                false
            } else {
                true
            }
        });
    }

    fn snapshot_locked(st: &ParallelTurnsState) -> PersistedParallelTurns {
        PersistedParallelTurns {
            next_seq: st.next_seq,
            turns: st.turns.clone(),
        }
    }

    fn persist_snapshot(&self, snapshot: &PersistedParallelTurns) {
        let _io = lock(&self.io_lock);
        if let Err(err) = self.write_atomic(snapshot) {
            tracing::warn!(kind = ?err.kind(), "failed to persist bot parallel-turns.json");
        }
    }

    fn write_atomic(&self, snapshot: &PersistedParallelTurns) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join(PARALLEL_TURNS_FILE);
        let tmp = self.root.join(format!("{PARALLEL_TURNS_FILE}.tmp"));
        let bytes = serde_json::to_vec_pretty(snapshot)
            .map_err(|err| io::Error::other(format!("serialize parallel turns: {err}")))?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "krill-parallel-turns-{name}-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn bot_id(s: &str) -> BotId {
        BotId::new(s).unwrap()
    }

    #[test]
    fn concurrency_cap_enforces_three_active_turns_and_allows_fourth_after_completion() {
        let root = temp_root("cap");
        let store = BotParallelTurnsStore::new(root.clone());
        let bid = bot_id("bot-cap");
        let home = SessionId(10);

        let t1 = store.reserve_turn(&bid, home, "first", None, 1000).unwrap();
        let t2 = store
            .reserve_turn(&bid, home, "second", None, 1001)
            .unwrap();
        let t3 = store.reserve_turn(&bid, home, "third", None, 1002).unwrap();
        let err = store
            .reserve_turn(&bid, home, "fourth", None, 1003)
            .unwrap_err();
        assert!(err.contains("limit reached"), "unexpected err: {err}");

        store.bind_worker(
            &t1.turn_id,
            SessionId(101),
            Some("claude-opus-4-6".to_owned()),
            true,
            1010,
        );
        store.bind_worker(&t2.turn_id, SessionId(102), None, false, 1011);
        store.bind_worker(&t3.turn_id, SessionId(103), None, false, 1012);
        assert!(store.is_internal_session(SessionId(101)));
        assert!(store.is_active_worker_session(SessionId(101)));

        let done = store
            .complete_worker_turn(SessionId(101), Some("Done first!".to_owned()), 2000)
            .unwrap();
        assert_eq!(done.status, BotParallelTurnStatus::Done);
        assert_eq!(done.reply_text.as_deref(), Some("Done first!"));
        assert!(done.warm_start);

        // Now a 4th parallel turn succeeds.
        let t4 = store
            .reserve_turn(&bid, home, "fourth", None, 2001)
            .unwrap();
        assert_eq!(t4.status, BotParallelTurnStatus::Starting);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn warm_standby_claim_mismatch_and_180s_idle_reap() {
        let root = temp_root("standby");
        let store = BotParallelTurnsStore::new(root.clone());
        let bid = bot_id("bot-warm");

        let (should, dead) =
            store.begin_prewarm(&bid, "claude", Some("opus"), Some("high"), |_| true);
        assert!(should);
        assert!(dead.is_none());
        // Duplicate prewarm while in-flight is rejected.
        let (should2, _) =
            store.begin_prewarm(&bid, "claude", Some("opus"), Some("high"), |_| true);
        assert!(!should2);

        let old = store.finish_prewarm(
            &bid,
            Some(WarmStandbySlot {
                session_id: SessionId(55),
                agent_id: "claude".to_owned(),
                model: Some("opus".to_owned()),
                effort: Some("high".to_owned()),
                created_at_ms: 1_000,
                last_used_at_ms: 1_000,
            }),
        );
        assert!(old.is_none());
        assert!(store.is_internal_session(SessionId(55)));

        // Not expired at 179s.
        assert!(
            store
                .take_expired_standby(1_000 + WARM_STANDBY_IDLE_TTL_MS - 1)
                .is_empty()
        );

        // Matching claim succeeds immediately.
        let (claimed, stale) =
            store.claim_standby(&bid, "claude", Some("opus"), Some("high"), |_| true);
        assert_eq!(claimed, Some(SessionId(55)));
        assert!(stale.is_empty());

        // Refill standby and test mismatching model returns stale slot to kill.
        assert!(
            store
                .begin_prewarm(&bid, "claude", Some("sonnet"), None, |_| true)
                .0
        );
        store.finish_prewarm(
            &bid,
            Some(WarmStandbySlot {
                session_id: SessionId(56),
                agent_id: "claude".to_owned(),
                model: Some("sonnet".to_owned()),
                effort: None,
                created_at_ms: 2_000,
                last_used_at_ms: 2_000,
            }),
        );
        let (claimed2, stale2) = store.claim_standby(&bid, "claude", Some("opus"), None, |_| true);
        assert!(claimed2.is_none());
        assert_eq!(stale2, vec![SessionId(56)]);

        // Refill standby and verify 180s reap.
        assert!(store.begin_prewarm(&bid, "claude", None, None, |_| true).0);
        store.finish_prewarm(
            &bid,
            Some(WarmStandbySlot {
                session_id: SessionId(57),
                agent_id: "claude".to_owned(),
                model: None,
                effort: None,
                created_at_ms: 5_000,
                last_used_at_ms: 5_000,
            }),
        );
        let expired = store.take_expired_standby(5_000 + WARM_STANDBY_IDLE_TTL_MS);
        assert_eq!(expired, vec![SessionId(57)]);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn home_context_bridge_syncs_finished_turns_once_and_persists_across_reload() {
        let root = temp_root("bridge");
        let bid = bot_id("bot-bridge");
        let home = SessionId(7);

        {
            let store = BotParallelTurnsStore::new(root.clone());
            let t1 = store
                .reserve_turn(&bid, home, "오늘 서울 날씨 알려줘", None, 100)
                .unwrap();
            store.bind_worker(&t1.turn_id, SessionId(701), None, false, 101);
            // Active turns are NOT bridged yet.
            assert!(store.format_unsynced_home_context(&bid, home).is_none());

            store.complete_worker_turn(
                SessionId(701),
                Some("서울은 맑고 18도입니다.".to_owned()),
                200,
            );
            let (ids, block) = store.format_unsynced_home_context(&bid, home).unwrap();
            assert_eq!(ids, vec![t1.turn_id.clone()]);
            assert!(block.contains("오늘 서울 날씨 알려줘"));
            assert!(block.contains("서울은 맑고 18도입니다."));

            store.mark_synced_to_home(&ids);
            assert!(store.format_unsynced_home_context(&bid, home).is_none());
        }

        // Reloading from disk preserves synced_to_home and internal_sessions.
        let reloaded = BotParallelTurnsStore::new(root.clone());
        assert!(reloaded.is_internal_session(SessionId(701)));
        assert!(reloaded.format_unsynced_home_context(&bid, home).is_none());
        let listed = reloaded.list_turns(&bid, Some(home), true);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].synced_to_home);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn cancel_and_followup_reuse_vs_respawn() {
        let root = temp_root("followup");
        let store = BotParallelTurnsStore::new(root.clone());
        let bid = bot_id("bot-fu");
        let home = SessionId(3);

        let t1 = store
            .reserve_turn(&bid, home, "음악 틀어줘", None, 10)
            .unwrap();
        store.bind_worker(&t1.turn_id, SessionId(301), None, false, 11);
        store.complete_worker_turn(SessionId(301), Some("재즈 재생 시작".to_owned()), 20);

        // Live & idle worker => ReuseWorker.
        let plan_reuse = store.plan_followup(&bid, &t1.turn_id, |_| true).unwrap();
        assert!(
            matches!(plan_reuse, FollowUpPlan::ReuseWorker { worker_session_id, .. } if worker_session_id == SessionId(301))
        );

        // Reopen in place.
        let reopened = store
            .reopen_for_followup(&bid, &t1.turn_id, "볼륨 줄여줘", 30)
            .unwrap();
        assert_eq!(reopened.status, BotParallelTurnStatus::Running);
        assert_eq!(reopened.reply_to_preview, "볼륨 줄여줘");

        // Cancel returns worker session to kill.
        let (canceled, sid) = store.cancel_turn(&bid, &t1.turn_id, 40).unwrap();
        assert_eq!(canceled.status, BotParallelTurnStatus::Canceled);
        assert_eq!(sid, Some(SessionId(301)));

        // Follow-up on canceled turn falls back to SpawnWithContext.
        let plan_spawn = store.plan_followup(&bid, &t1.turn_id, |_| true).unwrap();
        assert!(matches!(plan_spawn, FollowUpPlan::SpawnWithContext { .. }));
        fs::remove_dir_all(root).ok();
    }
}
