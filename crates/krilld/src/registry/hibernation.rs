//! MK-081 재개 경로 및 봇 채팅 유휴 자동 중지(`native-chat-idle-stop`, opt-in).
//!
//! - 예전 opt-in 자동 종료나 유휴 자동 중지가 남긴 `hibernated/<세션 ID>` 표식이 있는 pane을
//!   열면 [`Registry::wake_hibernated`]가 같은 대화로 한 번만 재개한다.
//! - 유휴 자동 중지 스윕([`Registry::sweep_idle_chats`])은 **사용자가 켰을 때만**
//!   (`native_chat_idle_stop_minutes`, 기본 `0 = Never`) 설정된 유휴 창을 넘긴 **봇 채팅 세션**
//!   (`BotsManager`에 바인딩된 세션)만 안전하게 동면한다(재개 핸들을 보존해 다음 프롬프트에서
//!   바로 이어진다). 일반 터미널 pane의 에이전트 세션은 절대 종료하지 않는다(세션 불멸 계약).
//! - 안전 불변식: `Working`·`Waiting`·`owner_turn_pending`·`pending_turns`·실행 중인 자식
//!   오케스트레이션 워커·전경 연결(클라이언트/뷰어) 세션은 절대 중지하지 않는다. 봇 턴 상태는
//!   세션 잠금(`clients -> live`)을 잡은 뒤에도 다시 확인한다.
//! - 잠금 규칙: 설정 파일·오케스트레이션 저장소 I/O는 `hibernation` 잠금 밖에서 읽는다.
//!   동면 표식은 세션 잠금 전에 쓰고(거부되면 지운다), 세션 잠금은 메모리 재확인과 `sleeping`
//!   표시에만 쥐며, holder `Terminate` 전송 전에 놓는다.
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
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
    /// Idle auto-stop is disabled (`0 = Never`, the default).
    Disabled,
    /// Session is not bound to a bot runtime. Ordinary terminal-pane agent sessions are never
    /// auto-stopped.
    NotBotSession,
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
type WakeOutcome = Result<Option<SessionId>, krill_proto::control::Failure>;
type WakeSlot = Arc<(Mutex<Option<WakeOutcome>>, Condvar)>;

#[derive(Default)]
pub(super) struct Clock {
    woken: HashMap<SessionId, SessionId>,
    /// Per-session in-flight wake deduplication so waking session A never blocks session B.
    waking: HashMap<SessionId, WakeSlot>,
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
/// bot chat session.
#[must_use]
pub(crate) fn evaluate_idle_stop(
    threshold: Option<Duration>,
    probe: IdleStopProbe,
) -> IdleStopDecision {
    if threshold.is_none() {
        return IdleStopDecision::Disabled;
    }
    if !probe.is_bot_session {
        return IdleStopDecision::NotBotSession;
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

    /// Returns the effective `native_chat_idle_stop_minutes` setting (`0` = Never, the default).
    pub fn native_chat_idle_stop_minutes(&self) -> u32 {
        self.resolve_idle_stop_minutes()
    }

    /// Resolves the idle window without holding `self.hibernation` across settings file I/O:
    /// copies the override/cache under a brief lock, stats/reads `settings.toml` unlocked, then
    /// briefly re-locks only to refresh the cache.
    fn resolve_idle_stop_minutes(&self) -> u32 {
        let (minutes_override, cached) = {
            let clock = lock(&self.hibernation);
            (clock.minutes_override, clock.cached_settings)
        };
        if let Some(minutes) = minutes_override {
            return minutes;
        }
        let Some(dir) = self.dir.as_deref() else {
            return DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES;
        };
        let stamp = file_stamp(&dir.join("settings.toml"));
        if let Some((cached_stamp, minutes)) = cached
            && cached_stamp == stamp
        {
            return minutes;
        }
        let minutes = read_native_chat_idle_stop_minutes(dir);
        let mut clock = lock(&self.hibernation);
        if clock.minutes_override.is_none() {
            clock.cached_settings = Some((stamp, minutes));
        }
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
        struct WakeGuard<'a> {
            registry: &'a Registry,
            old: SessionId,
            slot: WakeSlot,
            finished: bool,
        }
        impl Drop for WakeGuard<'_> {
            fn drop(&mut self) {
                if !self.finished {
                    lock(&self.registry.hibernation).waking.remove(&self.old);
                    let (mu, cvar) = &*self.slot;
                    *lock(mu) = Some(Err(Failure::BadRequest));
                    cvar.notify_all();
                }
            }
        }
        if !peer.authorize("hibernation", old, &self.audit) {
            return Err(Failure::Denied);
        }
        // Per-session in-flight claim: concurrent callers for the SAME `old` wait only on that
        // session's slot while callers for other sessions never block on `self.resume(...)`.
        let slot: WakeSlot = {
            let mut clock = lock(&self.hibernation);
            if let Some(&session) = clock.woken.get(&old) {
                return Ok(Reply::Hibernation {
                    session: Some(session),
                });
            }
            if let Some(existing) = clock.waking.get(&old).cloned() {
                drop(clock);
                let (mu, cvar) = &*existing;
                let mut done = lock(mu);
                while done.is_none() {
                    done = cvar
                        .wait(done)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                return match done.as_ref().copied() {
                    Some(Ok(session)) => Ok(Reply::Hibernation { session }),
                    Some(Err(failure)) => Err(failure),
                    None => Err(Failure::BadRequest),
                };
            }
            if !self.sleeping(old) {
                return Ok(Reply::Hibernation { session: None });
            }
            let slot: WakeSlot = Arc::new((Mutex::new(None), Condvar::new()));
            clock.waking.insert(old, Arc::clone(&slot));
            slot
        };

        let mut guard = WakeGuard {
            registry: self,
            old,
            slot: Arc::clone(&slot),
            finished: false,
        };

        let outcome: WakeOutcome = match self.resume(peer, old, create) {
            Ok(Reply::Resumed { session, .. }) => Ok(Some(session)),
            Ok(_) => Err(Failure::BadRequest),
            Err(failure) => Err(failure),
        };

        {
            let mut clock = lock(&self.hibernation);
            clock.waking.remove(&old);
            if let Ok(Some(session)) = outcome {
                clock.woken.insert(old, session);
            }
        }
        guard.finished = true;
        {
            let (mu, cvar) = &*slot;
            *lock(mu) = Some(outcome);
            cvar.notify_all();
        }
        outcome.map(|session| Reply::Hibernation { session })
    }

    /// Runs one periodic idle auto-stop sweep for idle bot chat sessions.
    ///
    /// Rate-limited by [`SWEEP_POLL`]; skips during daemon upgrades or when configured to Never
    /// (`0`, the default).
    pub fn sweep_idle_chats(&self) -> Vec<SessionId> {
        let now = Instant::now();
        {
            let mut clock = lock(&self.hibernation);
            if clock
                .last_sweep
                .is_some_and(|last| now.saturating_duration_since(last) < SWEEP_POLL)
            {
                return Vec::new();
            }
            clock.last_sweep = Some(now);
        }
        if *lock(&self.upgrading) {
            return Vec::new();
        }
        let minutes = self.resolve_idle_stop_minutes();
        let Some(threshold) = native_chat_idle_stop_duration(Some(minutes)) else {
            lock(&self.hibernation).idle_since.clear();
            return Vec::new();
        };
        self.sweep_idle_chats_at(now, threshold)
    }

    /// Runs an immediate idle auto-stop sweep at an explicit `(now, threshold)` for deterministic testing.
    #[cfg(all(test, unix))]
    pub(crate) fn sweep_idle_chats_for_test(
        &self,
        now: Instant,
        threshold: Option<Duration>,
    ) -> Vec<SessionId> {
        let Some(threshold) = threshold else {
            lock(&self.hibernation).idle_since.clear();
            return Vec::new();
        };
        self.sweep_idle_chats_at(now, threshold)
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

        let is_resumable = is_bot_session && self.bot_resumable(id);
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

    fn sweep_idle_chats_at(&self, now: Instant, threshold: Duration) -> Vec<SessionId> {
        let Some(holder) = self
            .holder
            .as_ref()
            .filter(|h| h.version() >= super::TERMINATE_SINCE)
        else {
            return Vec::new();
        };

        // Copy live candidate handles under brief `state` lock; never hold `state` across I/O.
        let mut candidates: Vec<(SessionId, crate::session::Tap)> = {
            let st = lock(&self.state);
            st.sessions
                .iter()
                .filter(|(id, _)| !st.exited.contains_key(id) && !st.closing.contains(id))
                .map(|(&id, entry)| (id, entry.session.tap()))
                .collect()
        };

        // Only user-visible bot chat sessions are ever eligible: ordinary terminal-pane agents and
        // internal parallel/warm-standby workers (managed by `BotParallelTurnsStore`) are excluded.
        match self.bots_if_configured() {
            Some(bots) => candidates.retain(|(id, _)| {
                bots.is_bot_session(*id) && !bots.is_internal_parallel_session(*id)
            }),
            None => candidates.clear(),
        }
        {
            let tracked: HashSet<SessionId> = candidates.iter().map(|(id, _)| *id).collect();
            lock(&self.hibernation)
                .idle_since
                .retain(|id, _| tracked.contains(id));
        }
        if candidates.is_empty() {
            return Vec::new();
        }

        // Orchestration store I/O happens with no registry lock held.
        let protected_orch = active_orchestration_protected_sessions(self.dir.as_deref());
        let mut hibernated = Vec::new();

        for (id, tap) in candidates {
            let status = self.status.get(id);
            if status.state != AgentState::Done {
                lock(&self.hibernation).reset_idle(id);
                continue;
            }
            let idle_elapsed_ok =
                lock(&self.hibernation).observe_idle(id, status.since_unix_ns, now, threshold);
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
                    lock(&self.hibernation).reset_idle(id);
                }
                continue;
            }

            if !self.commit_idle_hibernation(holder, id, &tap, status.since_unix_ns, threshold) {
                lock(&self.hibernation).reset_idle(id);
                continue;
            }
            lock(&self.hibernation).reset_idle(id);
            hibernated.push(id);
            tracing::info!(
                session = id.0,
                threshold_ms = u64::try_from(threshold.as_millis()).unwrap_or(u64::MAX),
                "hibernated idle bot chat session"
            );
        }

        hibernated
    }

    /// Commits one idle hibernation transition with minimal lock scope.
    ///
    /// 1. Writes the durable sleep marker first (file I/O, no lock held).
    /// 2. Takes the `clients -> live` [`crate::session::HibernationGuard`] only for the fast
    ///    in-memory re-checks (session still live, bot turn not started/queued in the meantime)
    ///    and marks the session sleeping so no new client can attach.
    /// 3. Drops the guard BEFORE `holder.notify(Terminate)`; on veto or notify failure it
    ///    reverts the sleeping flag (if set) and removes the marker.
    fn commit_idle_hibernation(
        &self,
        holder: &crate::holder::Holder,
        id: SessionId,
        tap: &crate::session::Tap,
        done_ns: u64,
        threshold: Duration,
    ) -> bool {
        if self.write_sleep_marker(id).is_err() {
            self.clear_sleeping(id);
            return false;
        }
        let committed = match tap.try_hibernation_guard(done_ns, threshold) {
            Some(mut guard) => {
                // Re-check AFTER taking the guard: a bot turn may have been dispatched or queued
                // between the policy evaluation and now.
                let ok = self.hibernation_session_live(id) && self.bot_session_quiescent(id);
                if ok {
                    guard.mark_sleeping();
                }
                ok
            }
            None => false,
        };
        if !committed {
            self.clear_sleeping(id);
            return false;
        }
        // Use `holder.notify(ToHolder::Terminate)` so the holder cleanly terminates the process
        // while preserving segment history and resumable launch metadata (Rule 1).
        if holder
            .notify(|req| ToHolder::Terminate { req, id })
            .is_err()
        {
            lock(tap.clients()).sleeping = false;
            self.clear_sleeping(id);
            return false;
        }
        true
    }

    /// `true` when `id` is still a bound bot session with no in-flight or queued turn.
    ///
    /// Called while holding the session `clients -> live` guard: uses non-blocking `try_lock`
    /// probes on the bot runtime so lock contention defers safely to the next sweep tick instead
    /// of forming an AB-BC-CA deadlock cycle, and never lazily initializes the bots manager.
    fn bot_session_quiescent(&self, id: SessionId) -> bool {
        self.bots
            .get()
            .is_some_and(|bots| bots.try_session_quiescent(id) == Some(true))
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

    /// Returns whether bot session `id` can be resumed after hibernation.
    ///
    /// Requires persisted launch metadata with a valid conversation handle (or a bot chat log)
    /// and no hibernation veto (`hibernation_blocked`).
    fn bot_resumable(&self, id: SessionId) -> bool {
        let Ok(Some(stored)) = self.agents.stored(id) else {
            return false;
        };
        let has_valid_session_id = stored
            .session_id
            .as_deref()
            .is_some_and(crate::agent::control::valid_session_id);
        let not_blocked = !self.agents.hibernation_blocked(id) && !stored.hibernation_blocked;
        let has_bot_chat_log = self
            .dir
            .as_deref()
            .is_some_and(|d| crate::bots::chat_log::log_path(d, id).is_file());
        not_blocked && (has_valid_session_id || has_bot_chat_log)
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
