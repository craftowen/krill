//! MK-081 재개 경로 및 네이티브 채팅·봇 유휴 자동 중지(`native-chat-idle-stop`, Orca 패리티).
//!
//! - 예전 opt-in 자동 종료나 유휴 자동 중지가 남긴 `hibernated/<세션 ID>` 표식이 있는 pane을
//!   열면 [`Registry::wake_hibernated`]가 같은 대화로 한 번만 재개한다.
//! - 유휴 자동 중지 스윕([`Registry::sweep_idle_chats`])은 설정된 유휴 창
//!   (`native_chat_idle_stop_minutes`, 기본 30분, `0 = Never`)을 넘긴 **유휴 봇 채팅·구조화/네이티브 채팅**
//!   세션만 안전하게 동면한다(재개 핸들을 보존해 다음 프롬프트에서 바로 이어진다).
//! - 안전 불변식: `Working`·`Waiting`·`owner_turn_pending`·`pending_turns`·실행 중인 자식
//!   오케스트레이션 워커·전경 연결(클라이언트/뷰어) 세션은 절대 중지하지 않는다.
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use krill_proto::SessionId;
use krill_proto::agent::{
    DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES, native_chat_idle_stop_duration,
    native_chat_idle_stop_minutes,
};
use krill_proto::control::{AgentState, AgentStatus};
use krill_proto::holder::ToHolder;
use krill_proto::orchestration::{DispatchStatus, OrchestrationStore};
use krill_proto::os::fs::OpenOptionsExt as _;

use super::{Registry, lock};

/// Minimum interval between automatic idle-stop sweeps on the daemon background tick.
const SWEEP_POLL: Duration = Duration::from_secs(10);

/// Reason a session was accepted or skipped by the native chat & bot idle auto-stop sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleStopDecision {
    /// Safe and idle beyond the configured threshold; ready to hibernate.
    Eligible,
    /// Idle auto-stop is disabled (`0 = Never`).
    Disabled,
    /// Session is neither a tracked bot chat nor a structured/native chat session with a resumable handle.
    NotChatOrBot,
    /// Agent state is not `Done` (e.g. `Working`, `Waiting`, `Unknown`, `Exited`).
    StateNotIdle(AgentState),
    /// Bot runtime reports an active in-flight turn (`owner_turn_pending == true`).
    BotTurnPending,
    /// Bot runtime has queued follow-up turns (`pending_turns` non-empty).
    BotTurnsQueued,
    /// Session has active child orchestration workers (or is itself an active worker).
    ActiveChildWorkers,
    /// Session is currently attached or viewed in the foreground.
    AttachedInForeground,
    /// Session does not have a valid resumable agent launch handle or has hibernation vetoed.
    NotResumable,
    /// Session has not been idle for the full configured threshold yet.
    NotIdleLongEnough,
    /// Session received recent user input or PTY output within the idle window.
    RecentInputOrOutput,
}

type SettingsStamp = Option<(SystemTime, u64)>;

#[derive(Default)]
pub(super) struct Clock {
    woken: HashMap<SessionId, SessionId>,
    /// Tracks when each session first entered its current idle epoch (`(since_unix_ns, observed_at)`).
    idle_since: HashMap<SessionId, (u64, Instant)>,
    last_sweep: Option<Instant>,
    /// Cached `native_chat_idle_stop_minutes` from `<state_dir>/settings.toml`.
    cached_settings: Option<(SettingsStamp, u32)>,
    /// Optional explicit override (primarily for tests or runtime wiring).
    minutes_override: Option<u32>,
}

impl Clock {
    fn reset_idle(&mut self, id: SessionId) {
        self.idle_since.remove(&id);
    }

    fn observe_idle(
        &mut self,
        id: SessionId,
        since_unix_ns: u64,
        now: Instant,
        threshold: Duration,
    ) -> bool {
        let entry = self.idle_since.entry(id).or_insert((since_unix_ns, now));
        if entry.0 != since_unix_ns {
            *entry = (since_unix_ns, now);
        }
        now.saturating_duration_since(entry.1) >= threshold
    }
}

/// Reads `native_chat_idle_stop_minutes` from `<state_dir>/settings.toml`, defaulting to
/// [`DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES`] when absent or unreadable.
pub(crate) fn read_native_chat_idle_stop_minutes(state_dir: &Path) -> u32 {
    let path = state_dir.join("settings.toml");
    let Ok(text) = fs::read_to_string(&path) else {
        return DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES;
    };
    parse_native_chat_idle_stop_minutes_toml(&text)
}

fn parse_native_chat_idle_stop_minutes_toml(text: &str) -> u32 {
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES;
    };
    let raw = value
        .get("native_chat_idle_stop_minutes")
        .and_then(toml::Value::as_integer);
    native_chat_idle_stop_minutes(raw)
}

fn file_stamp(path: &Path) -> SettingsStamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Collects session IDs that currently have active child orchestration workers (coordinator sessions
/// with any `Active` dispatch) OR are themselves active orchestration worker sessions.
fn active_orchestration_protected_sessions(state_dir: Option<&Path>) -> HashSet<SessionId> {
    let mut protected = HashSet::new();
    let Some(dir) = state_dir else {
        return protected;
    };
    let Ok(store) = OrchestrationStore::load(dir) else {
        return protected;
    };
    let mut active_runs = HashSet::new();
    for dispatch in &store.dispatches {
        if dispatch.status == DispatchStatus::Active {
            active_runs.insert(dispatch.run_id.as_str());
            if let Some(sid) = dispatch.session_id {
                protected.insert(SessionId(sid));
            }
        }
    }
    for run in &store.runs {
        if active_runs.contains(run.id.as_str())
            && let Some(coord_sid) = run.coordinator_session_id
        {
            protected.insert(SessionId(coord_sid));
        }
    }
    protected
}

/// Snapshot of safety signals used to evaluate whether a session is eligible for idle auto-stop.
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent safety-exclusion predicates evaluated by pure policy function"
)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct IdleStopProbe {
    pub is_bot_session: bool,
    pub is_native_chat_session: bool,
    pub is_resumable: bool,
    pub state: AgentState,
    pub bot_turn_pending: bool,
    pub bot_turns_queued: bool,
    pub has_active_child_workers: bool,
    pub is_attached_in_foreground: bool,
    pub idle_elapsed_ok: bool,
    pub quiet_ok: bool,
}

/// Pure eligibility decision function enforcing every safety exclusion before hibernating an idle
/// native chat or bot session.
#[must_use]
pub(crate) fn evaluate_idle_stop(
    threshold: Option<Duration>,
    probe: IdleStopProbe,
) -> IdleStopDecision {
    if threshold.is_none() {
        return IdleStopDecision::Disabled;
    }
    if !probe.is_bot_session && !probe.is_native_chat_session {
        return IdleStopDecision::NotChatOrBot;
    }
    if probe.state != AgentState::Done {
        return IdleStopDecision::StateNotIdle(probe.state);
    }
    if probe.bot_turn_pending {
        return IdleStopDecision::BotTurnPending;
    }
    if probe.bot_turns_queued {
        return IdleStopDecision::BotTurnsQueued;
    }
    if probe.has_active_child_workers {
        return IdleStopDecision::ActiveChildWorkers;
    }
    if probe.is_attached_in_foreground {
        return IdleStopDecision::AttachedInForeground;
    }
    if !probe.is_resumable {
        return IdleStopDecision::NotResumable;
    }
    if !probe.idle_elapsed_ok {
        return IdleStopDecision::NotIdleLongEnough;
    }
    if !probe.quiet_ok {
        return IdleStopDecision::RecentInputOrOutput;
    }
    IdleStopDecision::Eligible
}

impl Registry {
    fn sleep_path(&self, id: SessionId) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join("hibernated").join(id.0.to_string()))
    }

    pub(super) fn sleeping(&self, id: SessionId) -> bool {
        self.sleep_path(id).is_some_and(|p| p.is_file())
    }

    pub(super) fn clear_sleeping(&self, id: SessionId) {
        if let Some(path) = self.sleep_path(id) {
            fs::remove_file(path).ok();
        }
    }

    /// Returns the effective `native_chat_idle_stop_minutes` setting (`0` = Never, default `30`).
    pub fn native_chat_idle_stop_minutes(&self) -> u32 {
        let mut clock = lock(&self.hibernation);
        self.resolve_idle_stop_minutes_locked(&mut clock)
    }

    fn resolve_idle_stop_minutes_locked(&self, clock: &mut Clock) -> u32 {
        if let Some(minutes) = clock.minutes_override {
            return minutes;
        }
        let Some(dir) = self.dir.as_deref() else {
            return DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES;
        };
        let path = dir.join("settings.toml");
        let stamp = file_stamp(&path);
        if let Some((cached_stamp, minutes)) = &clock.cached_settings
            && *cached_stamp == stamp
        {
            return *minutes;
        }
        let minutes = read_native_chat_idle_stop_minutes(dir);
        clock.cached_settings = Some((stamp, minutes));
        minutes
    }

    /// Overrides the idle auto-stop minutes on this registry instance (e.g. for deterministic tests).
    #[cfg(all(test, unix))]
    pub(crate) fn set_native_chat_idle_stop_minutes_for_test(&self, minutes: Option<u32>) {
        let mut clock = lock(&self.hibernation);
        clock.minutes_override = minutes;
        clock.last_sweep = None;
    }

    pub(super) fn wake_hibernated(
        &self,
        peer: &crate::scope::Peer,
        old: SessionId,
        create: krill_proto::control::Create,
    ) -> Result<krill_proto::control::Reply, krill_proto::control::Failure> {
        use krill_proto::control::{Failure, Reply};
        // 동시에 두 창이 열려도 한 번만 재개한다.
        let mut clock = lock(&self.hibernation);
        if !peer.authorize("hibernation", old, &self.audit) {
            return Err(Failure::Denied);
        }
        if let Some(&session) = clock.woken.get(&old) {
            return Ok(Reply::Hibernation {
                session: Some(session),
            });
        }
        if !self.sleeping(old) {
            return Ok(Reply::Hibernation { session: None });
        }
        match self.resume(peer, old, create)? {
            Reply::Resumed { session, .. } => {
                clock.woken.insert(old, session);
                Ok(Reply::Hibernation {
                    session: Some(session),
                })
            }
            _ => Err(Failure::BadRequest),
        }
    }

    /// Runs one periodic idle auto-stop sweep for idle bot chats and structured/native chats.
    ///
    /// Rate-limited by [`SWEEP_POLL`]; skips during daemon upgrades or when configured to Never (`0`).
    pub fn sweep_idle_chats(&self) -> Vec<SessionId> {
        let now = Instant::now();
        let mut clock = lock(&self.hibernation);
        if clock
            .last_sweep
            .is_some_and(|last| now.saturating_duration_since(last) < SWEEP_POLL)
        {
            return Vec::new();
        }
        clock.last_sweep = Some(now);
        if *lock(&self.upgrading) {
            return Vec::new();
        }
        let minutes = self.resolve_idle_stop_minutes_locked(&mut clock);
        let Some(threshold) = native_chat_idle_stop_duration(Some(minutes)) else {
            clock.idle_since.clear();
            return Vec::new();
        };
        self.sweep_idle_chats_at(&mut clock, now, threshold)
    }

    /// Runs an immediate idle auto-stop sweep at an explicit `(now, threshold)` for deterministic testing.
    #[cfg(all(test, unix))]
    pub(crate) fn sweep_idle_chats_for_test(
        &self,
        now: Instant,
        threshold: Option<Duration>,
    ) -> Vec<SessionId> {
        let mut clock = lock(&self.hibernation);
        let Some(threshold) = threshold else {
            clock.idle_since.clear();
            return Vec::new();
        };
        self.sweep_idle_chats_at(&mut clock, now, threshold)
    }

    /// Inspects a single session's current idle auto-stop decision without mutating or terminating it.
    pub(crate) fn evaluate_session_idle_stop(
        &self,
        id: SessionId,
        tap: &crate::session::Tap,
        status: &AgentStatus,
        protected_orch: &HashSet<SessionId>,
        threshold: Option<Duration>,
        idle_elapsed_ok: bool,
    ) -> IdleStopDecision {
        let (is_bot_session, bot_turn_pending, bot_turns_queued) = self
            .bots_if_configured()
            .map_or((false, false, false), |bots| {
                let is_bot = bots.is_bot_session(id);
                let pending = is_bot && bots.has_pending_turn(id);
                let queued = is_bot && bots.has_queued_turns(id);
                (is_bot, pending, queued)
            });

        let (is_native_chat_session, is_resumable) = self.chat_resumability(id, is_bot_session);
        let is_attached_in_foreground = tap.is_attached_or_viewed();
        let has_active_child_workers = protected_orch.contains(&id);
        let quiet_ok = threshold.is_some_and(|dur| {
            let quiet_ms = tap.quiet_ms();
            let threshold_ms = u64::try_from(dur.as_millis()).unwrap_or(u64::MAX);
            quiet_ms >= threshold_ms
        });

        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                is_bot_session,
                is_native_chat_session,
                is_resumable,
                state: status.state,
                bot_turn_pending,
                bot_turns_queued,
                has_active_child_workers,
                is_attached_in_foreground,
                idle_elapsed_ok,
                quiet_ok,
            },
        )
    }

    fn sweep_idle_chats_at(
        &self,
        clock: &mut Clock,
        now: Instant,
        threshold: Duration,
    ) -> Vec<SessionId> {
        let Some(holder) = self
            .holder
            .as_ref()
            .filter(|h| h.version() >= super::TERMINATE_SINCE)
        else {
            return Vec::new();
        };

        // Copy live candidate handles under brief `state` lock; never hold `state` across I/O.
        let candidates: Vec<(SessionId, crate::session::Tap)> = {
            let st = lock(&self.state);
            clock.idle_since.retain(|id, _| {
                st.sessions.contains_key(id)
                    && !st.exited.contains_key(id)
                    && !st.closing.contains(id)
            });
            st.sessions
                .iter()
                .filter(|(id, _)| !st.exited.contains_key(id) && !st.closing.contains(id))
                .map(|(&id, entry)| (id, entry.session.tap()))
                .collect()
        };

        if candidates.is_empty() {
            return Vec::new();
        }

        let protected_orch = active_orchestration_protected_sessions(self.dir.as_deref());
        let mut hibernated = Vec::new();

        for (id, tap) in candidates {
            let status = self.status.get(id);
            if status.state != AgentState::Done {
                clock.reset_idle(id);
                continue;
            }
            let idle_elapsed_ok = clock.observe_idle(id, status.since_unix_ns, now, threshold);
            let decision = self.evaluate_session_idle_stop(
                id,
                &tap,
                &status,
                &protected_orch,
                Some(threshold),
                idle_elapsed_ok,
            );
            if decision != IdleStopDecision::Eligible {
                if matches!(
                    decision,
                    IdleStopDecision::AttachedInForeground
                        | IdleStopDecision::BotTurnPending
                        | IdleStopDecision::BotTurnsQueued
                        | IdleStopDecision::RecentInputOrOutput
                ) {
                    clock.reset_idle(id);
                }
                continue;
            }

            // Re-validate atomically under `clients -> live` guard before touching disk or holder.
            let Some(mut guard) = tap.try_hibernation_guard(status.since_unix_ns, threshold) else {
                clock.reset_idle(id);
                continue;
            };
            if !self.hibernation_session_live(id) {
                continue;
            }
            if self.write_sleep_marker(id).is_err() {
                self.clear_sleeping(id);
                continue;
            }
            // Use `holder.notify(ToHolder::Terminate)` so the holder cleanly terminates the
            // process while preserving segment history and resumable launch metadata (Rule 1).
            if holder
                .notify(|req| ToHolder::Terminate { req, id })
                .is_err()
            {
                self.clear_sleeping(id);
                continue;
            }
            guard.mark_sleeping();
            clock.reset_idle(id);
            hibernated.push(id);
            tracing::info!(
                session = id.0,
                threshold_ms = u64::try_from(threshold.as_millis()).unwrap_or(u64::MAX),
                "hibernated idle native chat or bot session"
            );
        }

        hibernated
    }

    fn write_sleep_marker(&self, id: SessionId) -> io::Result<PathBuf> {
        let path = self.sleep_path(id).ok_or(io::ErrorKind::NotFound)?;
        let parent = path.parent().ok_or(io::ErrorKind::NotFound)?;
        fs::create_dir_all(parent)?;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?
            .sync_all()?;
        Ok(path)
    }

    fn hibernation_session_live(&self, id: SessionId) -> bool {
        // Holding `clients -> live`; use `try_lock` on `state` to avoid lock-order inversion
        // with hooks (`state -> live`). If contended, defer safely to the next sweep tick.
        let st = match self.state.try_lock() {
            Ok(st) => st,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        st.sessions.contains_key(&id) && !st.exited.contains_key(&id) && !st.closing.contains(&id)
    }

    /// Returns `(is_native_chat_session, is_resumable)` for `id`.
    ///
    /// A session counts as a structured/native chat session when it has persisted launch metadata
    /// for a supported chat agent with a bound transcript or resumable conversation handle.
    /// Both bot sessions and native chat sessions must have a valid resumable handle and must not
    /// have hibernation vetoed (`hibernation_blocked`).
    fn chat_resumability(&self, id: SessionId, is_bot_session: bool) -> (bool, bool) {
        let Ok(Some(stored)) = self.agents.stored(id) else {
            return (false, false);
        };
        let has_valid_session_id = stored
            .session_id
            .as_deref()
            .is_some_and(crate::agent::control::valid_session_id);
        let has_transcript = stored
            .transcript_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        let is_chat_agent = matches!(
            krill_proto::agent::canonical_id(&stored.profile),
            "claude" | "codex" | "agy" | "opencode" | "opencode2" | "pi"
        );
        let is_native_chat = is_chat_agent && (has_valid_session_id || has_transcript);
        let not_blocked = !self.agents.hibernation_blocked(id) && !stored.hibernation_blocked;
        let has_bot_chat_log = is_bot_session
            && self
                .dir
                .as_deref()
                .is_some_and(|d| crate::bots::chat_log::log_path(d, id).is_file());
        let resumable = not_blocked && (has_valid_session_id || has_bot_chat_log);
        (is_native_chat, resumable)
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
