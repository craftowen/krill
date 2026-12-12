//! Tier 1 Pillar 1: Draft Wait, durable prompt receipts, idempotent launch replay,
//! `agent_blocked` / 5-second `agent_prompt_stalled` activity gate, and parent-child
//! session lifecycle (`--outlive-parent`, `krill wait --children`).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::control::{
    self, AgentState, ChildSessionStatus, ChildrenStatusReply, CreateManagedRequest,
    DEFAULT_NOTES_QUIET_MS, Failure, MAX_DRAFT_WAIT_MS, ManagedCreatedReply, PromptReceipt,
    PromptStage, Reply, SendPromptRequest, WaitChildrenMode, WaitChildrenRequest,
};
use krill_proto::holder::{FromHolder, ToHolder};
use serde::{Deserialize, Serialize};

use super::{Registry, SIGHUP, TERMINATE_SINCE, lock, os};
use crate::scope::{Peer, Scope};
use crate::status;

const MAX_PROMPT_LEDGER: usize = 1_024;
const MAX_LAUNCH_LEDGER: usize = 512;
const MAX_WAIT_SUBMIT_MS: u32 = 120_000;
const LINEAGE_FILE: &str = "session-lineage.json";

#[derive(Default)]
struct PromptLedgerInner {
    completed: HashMap<(SessionId, String), PromptReceipt>,
    order: VecDeque<(SessionId, String)>,
    in_flight: std::collections::HashSet<(SessionId, String)>,
    seq: u64,
}

/// Bounded durable in-memory receipt cache + in-flight deduplicator for `Request::SendPrompt`.
#[derive(Default)]
pub(super) struct PromptLedger {
    inner: Mutex<PromptLedgerInner>,
    done: Condvar,
}

enum LedgerSlot {
    Replay(PromptReceipt),
    Acquired,
}

impl PromptLedger {
    fn next_id(&self) -> String {
        let mut guard = lock(&self.inner);
        guard.seq = guard.seq.saturating_add(1);
        format!("req-{}-{}", status::now_ns(), guard.seq)
    }

    /// Acquires exclusive ownership of `(session, request_id)` or returns a completed receipt.
    fn acquire_or_replay(&self, session: SessionId, request_id: &str) -> LedgerSlot {
        let key = (session, request_id.to_owned());
        let mut guard = lock(&self.inner);
        loop {
            if let Some(existing) = guard.completed.get(&key) {
                let mut replayed = existing.clone();
                replayed.replayed = true;
                return LedgerSlot::Replay(replayed);
            }
            if !guard.in_flight.contains(&key) {
                guard.in_flight.insert(key);
                return LedgerSlot::Acquired;
            }
            guard = self
                .done
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn finish(&self, session: SessionId, request_id: &str, receipt: Option<PromptReceipt>) {
        let key = (session, request_id.to_owned());
        let mut guard = lock(&self.inner);
        guard.in_flight.remove(&key);
        if let Some(receipt) = receipt {
            if !guard.completed.contains_key(&key) {
                guard.order.push_back(key.clone());
            }
            guard.completed.insert(key, receipt);
            while guard.order.len() > MAX_PROMPT_LEDGER {
                if let Some(evicted) = guard.order.pop_front() {
                    guard.completed.remove(&evicted);
                }
            }
        }
        drop(guard);
        self.done.notify_all();
    }

    pub(super) fn forget_session(&self, session: SessionId) {
        let mut guard = lock(&self.inner);
        guard.completed.retain(|(sid, _), _| *sid != session);
        guard.order.retain(|(sid, _)| *sid != session);
    }
}

/// Ensures `in_flight` is always cleared even on early return or panic.
struct InFlightGuard<'a> {
    ledger: &'a PromptLedger,
    session: SessionId,
    request_id: String,
    settled: bool,
}

impl InFlightGuard<'_> {
    fn commit(mut self, receipt: PromptReceipt) -> PromptReceipt {
        self.settled = true;
        self.ledger
            .finish(self.session, &self.request_id, Some(receipt.clone()));
        receipt
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.ledger.finish(self.session, &self.request_id, None);
        }
    }
}

#[derive(Default)]
struct LaunchLedgerInner {
    completed: HashMap<String, ManagedCreatedReply>,
    order: VecDeque<String>,
}

/// Bounded idempotent cache for `Request::CreateManaged` (`--retry-launch <operation_id>`).
#[derive(Default)]
pub(super) struct LaunchLedger {
    inner: Mutex<LaunchLedgerInner>,
}

impl LaunchLedger {
    fn lookup(&self, op_id: &str) -> Option<ManagedCreatedReply> {
        let guard = lock(&self.inner);
        guard.completed.get(op_id).cloned().map(|mut reply| {
            reply.replayed = true;
            reply
        })
    }

    fn record(&self, op_id: String, reply: ManagedCreatedReply) {
        let mut guard = lock(&self.inner);
        if !guard.completed.contains_key(&op_id) {
            guard.order.push_back(op_id.clone());
        }
        guard.completed.insert(op_id, reply);
        while guard.order.len() > MAX_LAUNCH_LEDGER {
            if let Some(evicted) = guard.order.pop_front() {
                guard.completed.remove(&evicted);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedLink {
    child: u64,
    parent: u64,
    outlive_parent: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedLineage {
    links: Vec<PersistedLink>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParentBinding {
    parent: SessionId,
    outlive_parent: bool,
}

/// Tracks parent-child session ownership across `krill new` / `CreateManaged` and persists
/// best-effort to `<state_dir>/session-lineage.json` so relationships survive daemon restarts.
#[derive(Default)]
pub(super) struct SessionLineage {
    path: Option<PathBuf>,
    parent_of: HashMap<SessionId, ParentBinding>,
    children_of: HashMap<SessionId, BTreeSet<SessionId>>,
}

impl SessionLineage {
    pub(super) fn open(state_dir: Option<&Path>) -> Self {
        let path = state_dir.map(|d| d.join(LINEAGE_FILE));
        let mut lineage = Self {
            path: path.clone(),
            parent_of: HashMap::new(),
            children_of: HashMap::new(),
        };
        if let Some(p) = path
            && let Ok(raw) = std::fs::read(&p)
            && let Ok(parsed) = serde_json::from_slice::<PersistedLineage>(&raw)
        {
            for link in parsed.links {
                if link.child > 0 && link.parent > 0 && link.child != link.parent {
                    lineage.insert_in_memory(
                        SessionId(link.parent),
                        SessionId(link.child),
                        link.outlive_parent,
                    );
                }
            }
        }
        lineage
    }

    fn insert_in_memory(&mut self, parent: SessionId, child: SessionId, outlive_parent: bool) {
        if parent == child {
            return;
        }
        if let Some(prev) = self.parent_of.insert(
            child,
            ParentBinding {
                parent,
                outlive_parent,
            },
        ) && let Some(set) = self.children_of.get_mut(&prev.parent)
        {
            set.remove(&child);
        }
        self.children_of.entry(parent).or_default().insert(child);
    }

    fn register(&mut self, parent: SessionId, child: SessionId, outlive_parent: bool) {
        self.insert_in_memory(parent, child, outlive_parent);
        self.persist_best_effort();
    }

    fn children_of(&self, parent: SessionId) -> Vec<(SessionId, bool)> {
        let Some(children) = self.children_of.get(&parent) else {
            return Vec::new();
        };
        children
            .iter()
            .filter_map(|&child| {
                self.parent_of
                    .get(&child)
                    .map(|binding| (child, binding.outlive_parent))
            })
            .collect()
    }

    fn parent_of(&self, child: SessionId) -> Option<(SessionId, bool)> {
        self.parent_of
            .get(&child)
            .map(|b| (b.parent, b.outlive_parent))
    }

    fn children_to_terminate_on_parent_end(&self, parent: SessionId) -> Vec<SessionId> {
        self.children_of(parent)
            .into_iter()
            .filter_map(|(child, outlive)| (!outlive).then_some(child))
            .collect()
    }

    pub(super) fn forget_session(&mut self, session: SessionId) {
        let mut changed = false;
        if let Some(prev) = self.parent_of.remove(&session) {
            changed = true;
            if let Some(set) = self.children_of.get_mut(&prev.parent) {
                set.remove(&session);
                if set.is_empty() {
                    self.children_of.remove(&prev.parent);
                }
            }
        }
        if let Some(children) = self.children_of.remove(&session) {
            changed = true;
            for child in children {
                self.parent_of.remove(&child);
            }
        }
        if changed {
            self.persist_best_effort();
        }
    }

    fn persist_best_effort(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let mut links: Vec<PersistedLink> = self
            .parent_of
            .iter()
            .map(|(&child, &binding)| PersistedLink {
                child: child.0,
                parent: binding.parent.0,
                outlive_parent: binding.outlive_parent,
            })
            .collect();
        links.sort_by_key(|l| l.child);
        if let Ok(bytes) = serde_json::to_vec(&PersistedLineage { links }) {
            // Best-effort persistence: ENOSPC or read-only storage must never fail session control.
            krill_proto::os::write_atomic_0600(path, &bytes).ok();
        }
    }
}

fn is_child_settled(child: &ChildSessionStatus) -> bool {
    child.exited
        || matches!(
            child.state,
            AgentState::Done | AgentState::Waiting | AgentState::Blocked | AgentState::Exited
        )
        || (child.state == AgentState::Unknown
            && child.quiet_ms >= u64::from(DEFAULT_NOTES_QUIET_MS))
}

fn children_settled(children: &[ChildSessionStatus], mode: WaitChildrenMode) -> bool {
    if children.is_empty() {
        return true;
    }
    match mode {
        WaitChildrenMode::All => children.iter().all(is_child_settled),
        WaitChildrenMode::Any => children.iter().any(is_child_settled),
    }
}

impl Registry {
    /// Durable prompt submission with Draft Wait, `agent_blocked` pre-rejection, idempotent
    /// `--retry-request`, observe-only `--wait-submit`, and 5-second Activity Gate.
    pub(super) fn send_prompt(
        &self,
        peer: &Peer,
        req: &SendPromptRequest,
    ) -> Result<Reply, Failure> {
        let total = req.bytes.len().saturating_add(usize::from(req.submit));
        if total == 0 || req.bytes.len() > krill_proto::input::MAX_INPUT {
            return Err(Failure::BadRequest);
        }
        let tap = self.tap(peer, req.session).ok_or(Failure::NoSession)?;
        let request_id = req
            .request_id
            .clone()
            .unwrap_or_else(|| self.prompt_ledger.next_id());
        let wait_submit_ms = req.wait_submit_ms.min(MAX_WAIT_SUBMIT_MS);
        let draft_wait_ms = req.draft_wait_ms.min(MAX_DRAFT_WAIT_MS);
        let notes_quiet_ms = req.notes_quiet_ms.min(MAX_DRAFT_WAIT_MS);
        let activity_gate_ms = req.activity_gate_ms.min(MAX_WAIT_SUBMIT_MS);

        match self
            .prompt_ledger
            .acquire_or_replay(req.session, &request_id)
        {
            LedgerSlot::Replay(mut receipt) => {
                // Observe-only upgrade if caller passed `--wait-submit` on a previously
                // `InputAccepted` receipt without re-writing any bytes to the PTY.
                if receipt.stage == PromptStage::InputAccepted && wait_submit_ms > 0 {
                    let observed = self.observe_prompt_turn(
                        &tap,
                        req.session,
                        tap.pulse().end,
                        false,
                        wait_submit_ms,
                        activity_gate_ms,
                    );
                    if observed.0 == PromptStage::TurnStarted {
                        receipt.stage = PromptStage::TurnStarted;
                        receipt.warnings = observed.1;
                    }
                }
                return Ok(Reply::PromptReceipt(receipt));
            }
            LedgerSlot::Acquired => {}
        }

        let guard = InFlightGuard {
            ledger: &self.prompt_ledger,
            session: req.session,
            request_id: request_id.clone(),
            settled: false,
        };

        // 1. Pre-reject if agent is already waiting on an approval/question dialog (0 bytes written).
        //    In Krill's status model, both `Blocked` and `Waiting` (PermissionRequest/AskUserQuestion)
        //    represent interactive approval/question prompts that must not receive normal prompts.
        if req.reject_if_blocked
            && matches!(
                self.status.get(req.session).state,
                AgentState::Blocked | AgentState::Waiting
            )
        {
            let receipt = PromptReceipt {
                request_id,
                stage: PromptStage::Blocked,
                replayed: false,
                waited_draft_ms: 0,
                warnings: vec![
                    "agent_blocked: target agent is waiting on approval or input; zero bytes written"
                        .to_owned(),
                ],
            };
            return Ok(Reply::PromptReceipt(guard.commit(receipt)));
        }

        // 2. Draft Wait: hold programmatic delivery while a human is actively typing or an
        //    unsent composer draft is visible on screen.
        let draft_started = Instant::now();
        let draft_deadline = draft_started + Duration::from_millis(u64::from(draft_wait_ms));
        let quiet_target = u64::from(notes_quiet_ms);
        let mut waited_draft_ms: u32 = 0;

        loop {
            if tap.pulse().closed {
                return Err(Failure::NoSession);
            }
            let current_status = self.status.get(req.session);
            if req.reject_if_blocked
                && matches!(
                    current_status.state,
                    AgentState::Blocked | AgentState::Waiting
                )
            {
                let receipt = PromptReceipt {
                    request_id,
                    stage: PromptStage::Blocked,
                    replayed: false,
                    waited_draft_ms,
                    warnings: vec![
                        "agent_blocked: target agent became blocked during draft wait; zero bytes written"
                            .to_owned(),
                    ],
                };
                return Ok(Reply::PromptReceipt(guard.commit(receipt)));
            }

            let human_busy = quiet_target > 0 && tap.human_quiet_ms() < quiet_target;
            let has_draft = draft_wait_ms > 0
                && !current_status.agent.is_empty()
                && tap.has_composer_draft(&current_status.agent);

            if !human_busy && !has_draft {
                // Capture expected input stamp and deliver atomically when Draft Wait is active.
                let expected_input_ns = tap.last_input_ns();
                let before_end = tap.pulse().end;
                let was_working = current_status.state == AgentState::Working;

                let delivered = self.deliver_prompt_bytes(
                    req.session,
                    &tap,
                    &req.bytes,
                    req.submit,
                    &current_status,
                    (draft_wait_ms > 0).then_some(expected_input_ns),
                )?;

                if !delivered {
                    // Human input raced between quiet check and write; re-enter Draft Wait loop.
                    waited_draft_ms =
                        u32::try_from(draft_started.elapsed().as_millis()).unwrap_or(u32::MAX);
                    if Instant::now() >= draft_deadline {
                        let receipt = PromptReceipt {
                            request_id,
                            stage: PromptStage::DraftBusy,
                            replayed: false,
                            waited_draft_ms,
                            warnings: vec![
                                "draft_busy: human input arrived before submission; zero bytes written"
                                    .to_owned(),
                            ],
                        };
                        return Ok(Reply::PromptReceipt(guard.commit(receipt)));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }

                // 3. Post-submit observation and 5-second Activity Gate.
                let (stage, mut warnings) = if req.submit && wait_submit_ms > 0 {
                    self.observe_prompt_turn(
                        &tap,
                        req.session,
                        before_end,
                        was_working,
                        wait_submit_ms,
                        activity_gate_ms,
                    )
                } else {
                    let mut w = Vec::new();
                    if req.submit {
                        w.push(
                            "input accepted; pass --wait-submit <seconds> to verify turn start"
                                .to_owned(),
                        );
                    }
                    (PromptStage::InputAccepted, w)
                };
                if waited_draft_ms > 0 {
                    warnings.push(format!(
                        "deferred {waited_draft_ms}ms for active human draft"
                    ));
                }
                let receipt = PromptReceipt {
                    request_id,
                    stage,
                    replayed: false,
                    waited_draft_ms,
                    warnings,
                };
                return Ok(Reply::PromptReceipt(guard.commit(receipt)));
            }

            waited_draft_ms =
                u32::try_from(draft_started.elapsed().as_millis()).unwrap_or(u32::MAX);
            if draft_wait_ms == 0 || Instant::now() >= draft_deadline {
                let reason = if has_draft {
                    "unsent composer draft remained present"
                } else {
                    "human typing remained active"
                };
                let receipt = PromptReceipt {
                    request_id,
                    stage: PromptStage::DraftBusy,
                    replayed: false,
                    waited_draft_ms,
                    warnings: vec![format!(
                        "draft_busy: {reason} past draft_wait ({draft_wait_ms}ms); zero bytes written"
                    )],
                };
                return Ok(Reply::PromptReceipt(guard.commit(receipt)));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn deliver_prompt_bytes(
        &self,
        session: SessionId,
        tap: &crate::attach::Tap,
        bytes: &[u8],
        submit: bool,
        status: &control::AgentStatus,
        expected_input_ns: Option<u64>,
    ) -> Result<bool, Failure> {
        let mut delivered_via_bot_runtime = false;
        if submit
            && let Ok(text) = std::str::from_utf8(bytes)
            && !text.trim().is_empty()
            && let Some(bots) = self.bots_if_configured()
            && let Some(bot_id) = bots.bot_id_for_session_in(self, session)
        {
            bots.deliver_owner_prompt_in(self, &bot_id, session, text)
                .map_err(|err| match err {
                    crate::bots::runtime::BotStartError::Refused(_) => Failure::Denied,
                    crate::bots::runtime::BotStartError::Other(_) => Failure::Os(libc::EIO),
                })?;
            delivered_via_bot_runtime = true;
        } else if let Some(expected) = expected_input_ns {
            if !Self::deliver_input_to_tap_if_untouched(tap, bytes, submit, expected)
                .map_err(|e| os(&e))?
            {
                return Ok(false);
            }
        } else {
            Self::deliver_input_to_tap(tap, bytes, submit).map_err(|e| os(&e))?;
        }
        self.acknowledge_retained_handoff(session);
        if submit && let Ok(text) = std::str::from_utf8(bytes) {
            self.voice().observe_prompt(
                krill_proto::voice::VoiceTargetKind::Session,
                &session.0.to_string(),
                text,
                self.session_cwd(session),
            );
            if !delivered_via_bot_runtime && let Some(bots) = self.bots_if_configured() {
                bots.on_owner_prompt_submitted_in(self, session, text);
            }
            if !status.agent.is_empty()
                && status.state != AgentState::Exited
                && let Some(dir) = self.state_dir()
            {
                // Best-effort prompt history write (ENOSPC must not fail prompt delivery).
                krill_proto::git::record_session_prompt(&dir, session, text, status::now_ns()).ok();
            }
        }
        Ok(true)
    }

    fn observe_prompt_turn(
        &self,
        tap: &crate::attach::Tap,
        session: SessionId,
        before_end: u64,
        was_working: bool,
        wait_submit_ms: u32,
        activity_gate_ms: u32,
    ) -> (PromptStage, Vec<String>) {
        let now = Instant::now();
        let observe_deadline = now + Duration::from_millis(u64::from(wait_submit_ms));
        let gate_enabled = activity_gate_ms > 0;
        let gate_deadline = if gate_enabled {
            observe_deadline.min(now + Duration::from_millis(u64::from(activity_gate_ms)))
        } else {
            observe_deadline
        };
        let initial_status = self.status.get(session);
        let is_agent =
            !initial_status.agent.is_empty() || initial_status.state != AgentState::Unknown;

        while Instant::now() < observe_deadline {
            let p = tap.pulse();
            if p.closed {
                return (
                    PromptStage::InputAccepted,
                    vec!["session closed while observing turn start".to_owned()],
                );
            }
            let st = self.status.get(session).state;
            if is_agent {
                if !was_working && st == AgentState::Working {
                    return (PromptStage::TurnStarted, Vec::new());
                }
                if !was_working && matches!(st, AgentState::Blocked | AgentState::Waiting) {
                    return (
                        PromptStage::TurnStarted,
                        vec!["agent immediately requested approval/input (blocked)".to_owned()],
                    );
                }
                if (was_working || !gate_enabled) && p.end > before_end {
                    return (PromptStage::TurnStarted, Vec::new());
                }
                if gate_enabled && !was_working && Instant::now() >= gate_deadline {
                    return (
                        PromptStage::Stalled,
                        vec![format!(
                            "agent_prompt_stalled: no working or blocked transition observed within {activity_gate_ms}ms; inspect `krill read {}` before retrying",
                            session.0
                        )],
                    );
                }
            } else if p.end > before_end {
                return (PromptStage::TurnStarted, Vec::new());
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        if is_agent && gate_enabled && !was_working {
            (
                PromptStage::Stalled,
                vec![format!(
                    "agent_prompt_stalled: no working or blocked transition observed within {wait_submit_ms}ms; inspect `krill read {}` before retrying",
                    session.0
                )],
            )
        } else {
            (
                PromptStage::InputAccepted,
                vec!["turn start not confirmed within wait-submit timeout".to_owned()],
            )
        }
    }

    /// Managed session creation supporting `--retry-launch <operation_id>` and parent-child
    /// lifecycle tracking (`--parent`, `--no-parent`, `--outlive-parent`).
    pub(super) fn create_managed(
        &self,
        peer: &Peer,
        req: CreateManagedRequest,
    ) -> Result<Reply, Failure> {
        if !peer.authorize("create", SessionId(0), &self.audit) {
            return Err(Failure::Denied);
        }
        if let Some(op_id) = req.operation_id.as_deref()
            && let Some(replayed) = self.launch_ledger.lookup(op_id)
        {
            return Ok(Reply::ManagedCreated(replayed));
        }

        let parent = if req.no_parent {
            None
        } else if let Some(explicit) = req.parent_session {
            Some(explicit)
        } else if let Scope::Session(caller) = peer.scope {
            if req.outlive_parent {
                lock(&self.state)
                    .sessions
                    .contains_key(&caller)
                    .then_some(caller)
            } else {
                Some(caller)
            }
        } else {
            None
        };
        if let Some(parent_id) = parent {
            let st = lock(&self.state);
            let valid = if req.outlive_parent {
                st.sessions.contains_key(&parent_id)
            } else {
                st.sessions.contains_key(&parent_id)
                    && !st.exited.contains_key(&parent_id)
                    && !st.closing.contains(&parent_id)
            };
            if !valid {
                return Err(Failure::NoSession);
            }
        }

        let created = self.create(peer, req.create)?;
        let Reply::Created { session, pid } = created else {
            return Ok(created);
        };

        if let Some(parent_id) = parent {
            lock(&self.lineage).register(parent_id, session, req.outlive_parent);
            if !req.outlive_parent {
                let parent_ended = {
                    let st = lock(&self.state);
                    !st.sessions.contains_key(&parent_id)
                        || st.exited.contains_key(&parent_id)
                        || st.closing.contains(&parent_id)
                };
                if parent_ended {
                    self.cascade_parent_end(parent_id);
                }
            }
        }

        let reply = ManagedCreatedReply {
            session,
            pid,
            operation_id: req.operation_id.clone(),
            replayed: false,
            parent_session: parent,
            outlive_parent: req.outlive_parent,
        };
        if let Some(op_id) = req.operation_id {
            self.launch_ledger.record(op_id, reply.clone());
        }
        Ok(Reply::ManagedCreated(reply))
    }

    /// Returns live status of all child sessions bound to `req.parent` (or caller's session).
    pub(super) fn wait_children(
        &self,
        peer: &Peer,
        req: WaitChildrenRequest,
    ) -> Result<Reply, Failure> {
        let ((Some(parent), _) | (None, Scope::Session(parent))) = (req.parent, peer.scope) else {
            return Err(Failure::BadRequest);
        };
        if !peer.authorize("wait-children", parent, &self.audit) {
            return Err(Failure::Denied);
        }
        let tracked = lock(&self.lineage).children_of(parent);
        let st = lock(&self.state);
        let mut children = Vec::with_capacity(tracked.len());
        for (child_id, outlive_parent) in tracked {
            let exited = st.exited.contains_key(&child_id) || !st.sessions.contains_key(&child_id);
            let quiet_ms = st
                .sessions
                .get(&child_id)
                .map_or(u64::MAX, |e| e.session.tap().quiet_ms());
            let state = if exited {
                AgentState::Exited
            } else {
                self.status.get(child_id).state
            };
            children.push(ChildSessionStatus {
                session: child_id,
                state,
                exited,
                outlive_parent,
                quiet_ms,
            });
        }
        drop(st);
        let settled = children_settled(&children, req.mode);
        Ok(Reply::ChildrenStatus(ChildrenStatusReply {
            parent,
            children,
            settled,
        }))
    }

    /// Terminates all non-outliving child sessions when `parent_id` closes or exits.
    pub(super) fn cascade_parent_end(&self, parent_id: SessionId) {
        let to_terminate = lock(&self.lineage).children_to_terminate_on_parent_end(parent_id);
        if to_terminate.is_empty() {
            return;
        }
        let Some(holder) = &self.holder else {
            return;
        };
        for child_id in to_terminate {
            let should_signal = {
                let mut st = lock(&self.state);
                if st.sessions.contains_key(&child_id) && !st.exited.contains_key(&child_id) {
                    st.closing.insert(child_id);
                    true
                } else {
                    false
                }
            };
            if should_signal {
                self.cancel_queued_account_switch(child_id);
                let end = |req| {
                    if holder.version() >= TERMINATE_SINCE {
                        ToHolder::Terminate { req, id: child_id }
                    } else {
                        ToHolder::Kill {
                            req,
                            id: child_id,
                            signal: SIGHUP,
                        }
                    }
                };
                match holder.request(end) {
                    Ok((FromHolder::Done { .. }, _)) => self.mark_closed(child_id),
                    Ok((FromHolder::Failed { errno, .. }, _)) if errno == libc::ESRCH => {
                        self.mark_closed(child_id);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Delivers a non-intrusive parent note when a child exits naturally and the parent is an
    /// idle coding agent with no active human typing or unsent draft.
    pub(super) fn notify_parent_of_child_exit(&self, child_id: SessionId, exit_status: i32) {
        let Some((parent_id, _)) = lock(&self.lineage).parent_of(child_id) else {
            return;
        };
        let parent_tap = {
            let st = lock(&self.state);
            if st.closing.contains(&parent_id) || st.exited.contains_key(&parent_id) {
                return;
            }
            st.sessions.get(&parent_id).map(|e| e.session.tap())
        };
        let Some(tap) = parent_tap else {
            return;
        };
        let parent_status = self.status.get(parent_id);
        // Only wake an idle coding agent parent — never inject notes into raw shells or
        // while the user is actively typing / composing a draft.
        if parent_status.agent.is_empty()
            || parent_status.state != AgentState::Done
            || tap.human_quiet_ms() < u64::from(DEFAULT_NOTES_QUIET_MS)
            || tap.has_composer_draft(&parent_status.agent)
        {
            return;
        }
        let expected = tap.last_input_ns();
        let note = format!(
            "[Krill child notice] Child session {} exited (status {}). Inspect with: krill read {}",
            child_id.0, exit_status, child_id.0
        );
        Self::deliver_input_to_tap_if_untouched(&tap, note.as_bytes(), true, expected).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::input_tests_is_report;

    #[test]
    fn non_typing_terminal_reports_do_not_count_as_human_typing() {
        assert!(input_tests_is_report(b""));
        assert!(input_tests_is_report(b"\x1b[I"));
        assert!(input_tests_is_report(b"\x1b[O"));
        assert!(input_tests_is_report(b"\x1b[<0;12;34M"));
        assert!(input_tests_is_report(b"\x1b[<35;12;34m"));
        assert!(input_tests_is_report(b"\x1b[M !!"));
        assert!(input_tests_is_report(b"\x1b[12;34R"));
        assert!(input_tests_is_report(b"\x1b[?62;22c"));
        assert!(input_tests_is_report(b"\x1b]10;rgb:ffff/ffff/ffff\x07"));
        assert!(input_tests_is_report(b"\x1b[I\x1b[<0;1;1m"));

        assert!(!input_tests_is_report(b"a"));
        assert!(!input_tests_is_report(b"\r"));
        assert!(!input_tests_is_report(b"\x1b[A"));
        assert!(!input_tests_is_report(b"\x1b[Ihello"));
    }

    #[test]
    fn prompt_ledger_replays_and_evicts_bounded() {
        let ledger = PromptLedger::default();
        assert!(matches!(
            ledger.acquire_or_replay(SessionId(1), "req-1"),
            LedgerSlot::Acquired
        ));
        ledger.finish(
            SessionId(1),
            "req-1",
            Some(PromptReceipt {
                request_id: "req-1".into(),
                stage: PromptStage::TurnStarted,
                replayed: false,
                waited_draft_ms: 0,
                warnings: Vec::new(),
            }),
        );
        match ledger.acquire_or_replay(SessionId(1), "req-1") {
            LedgerSlot::Replay(r) => {
                assert!(r.replayed);
                assert_eq!(r.stage, PromptStage::TurnStarted);
            }
            LedgerSlot::Acquired => panic!("expected replay"),
        }
    }

    #[test]
    fn lineage_tracks_outlive_and_persists_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "krill-lineage-test-{}-{}",
            std::process::id(),
            status::now_ns()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut lineage = SessionLineage::open(Some(&dir));
        lineage.register(SessionId(1), SessionId(2), false);
        lineage.register(SessionId(1), SessionId(3), true);
        assert_eq!(
            lineage.children_to_terminate_on_parent_end(SessionId(1)),
            vec![SessionId(2)]
        );
        let reloaded = SessionLineage::open(Some(&dir));
        assert_eq!(
            reloaded.children_to_terminate_on_parent_end(SessionId(1)),
            vec![SessionId(2)]
        );
        assert_eq!(reloaded.children_of(SessionId(1)).len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wait_children_all_and_any_settlement() {
        let working = ChildSessionStatus {
            session: SessionId(2),
            state: AgentState::Working,
            exited: false,
            outlive_parent: false,
            quiet_ms: 0,
        };
        let done = ChildSessionStatus {
            session: SessionId(3),
            state: AgentState::Done,
            exited: false,
            outlive_parent: false,
            quiet_ms: 100,
        };
        assert!(!children_settled(&[working, done], WaitChildrenMode::All));
        assert!(children_settled(&[working, done], WaitChildrenMode::Any));
        assert!(children_settled(&[done], WaitChildrenMode::All));
        assert!(children_settled(&[], WaitChildrenMode::All));
    }

    #[test]
    fn create_managed_enforces_auth_before_ledger_replay_and_rejects_ended_parent() {
        use krill_proto::control::{Create, Program};

        let reg = Registry::new(None, None);
        reg.launch_ledger.record(
            "op-secret-1".into(),
            ManagedCreatedReply {
                session: SessionId(7),
                pid: 1234,
                operation_id: Some("op-secret-1".into()),
                replayed: false,
                parent_session: None,
                outlive_parent: false,
            },
        );
        let make_req = |op_id: Option<&str>, parent_session: Option<SessionId>, outlive_parent| {
            CreateManagedRequest {
                create: Create {
                    program: Program::Login,
                    cwd: Vec::new(),
                    cols: 80,
                    rows: 24,
                    account: None,
                },
                operation_id: op_id.map(str::to_owned),
                parent_session,
                no_parent: false,
                outlive_parent,
            }
        };

        // 1. Unauthorized (Restricted) peer must be denied even when `operation_id` exists in ledger.
        let denied = Peer {
            pid: None,
            scope: Scope::Restricted,
        };
        assert_eq!(
            reg.create_managed(&denied, make_req(Some("op-secret-1"), None, false)),
            Err(Failure::Denied)
        );

        // 2. Authorized peer replays ledger entry.
        let full = Peer {
            pid: None,
            scope: Scope::Full,
        };
        assert!(matches!(
            reg.create_managed(&full, make_req(Some("op-secret-1"), None, false)),
            Ok(Reply::ManagedCreated(r)) if r.replayed && r.session == SessionId(7)
        ));

        // 3. Missing, exited, or closing parent is rejected with `NoSession` when `!outlive_parent`.
        assert_eq!(
            reg.create_managed(&full, make_req(None, Some(SessionId(99)), false)),
            Err(Failure::NoSession)
        );
        let exited_caller = Peer {
            pid: None,
            scope: Scope::Session(SessionId(99)),
        };
        assert_eq!(
            reg.create_managed(&exited_caller, make_req(None, None, false)),
            Err(Failure::NoSession)
        );
    }
}
