//! Manual account switch work queue shared between IPC handlers and the session worker.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use krill_proto::SessionId;
use krill_proto::usage::ProviderKind;

#[derive(Default)]
pub(crate) struct SwitchWork {
    pub pending: Mutex<BTreeMap<SwitchScope, SwitchTarget>>,
    pub wake: Condvar,
    /// Monotonically incremented whenever a session's switch is explicitly cancelled so any
    /// in-flight worker aborts cleanly before committing or re-queuing.
    pub cancel_epochs: Mutex<BTreeMap<SessionId, u64>>,
}

impl SwitchWork {
    pub(crate) fn cancel_epoch(&self, session: SessionId) -> u64 {
        crate::session::lock(&self.cancel_epochs)
            .get(&session)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn bump_cancel_epoch(&self, session: SessionId) -> u64 {
        let mut epochs = crate::session::lock(&self.cancel_epochs);
        let entry = epochs.entry(session).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    pub(crate) fn forget_session(&self, session: SessionId) {
        crate::session::lock(&self.cancel_epochs).remove(&session);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SwitchScope {
    Provider(ProviderKind),
    Session(SessionId, ProviderKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusyStage {
    /// Live agent is mid-turn (`account_switch_busy` while `!interrupt_busy`).
    AgentBusy,
    /// Transcript/database preparation or verification hit transient `EBUSY`.
    PreparationBusy,
}

#[derive(Clone)]
pub(crate) struct SwitchTarget {
    pub account_id: String,
    pub prepared: bool,
    pub not_before: Option<Instant>,
    /// The user chose to restart this session even while its agent is working.
    pub interrupt_busy: bool,
    pub attempts: u32,
    pub first_queued_at: Instant,
    pub last_busy_stage: Option<BusyStage>,
}

impl SwitchTarget {
    pub(crate) fn new(account_id: String, prepared: bool, interrupt_busy: bool) -> Self {
        Self {
            account_id,
            prepared,
            not_before: None,
            interrupt_busy,
            attempts: 0,
            first_queued_at: Instant::now(),
            last_busy_stage: None,
        }
    }
}
