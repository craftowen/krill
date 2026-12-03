//! Host-scoped running-session account menus and stable replacement positions.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Task};
use krill_proto::usage::{AccountInfo, AccountStatus, AccountsSnapshot, ProviderKind};
use krill_proto::{SessionId, usage};

use super::{
    CancelSessionAccountSwitch, HostId, Row, Session, Sidebar, Snapshot, SwitchSessionAccount,
};

const SPINNER_GRACE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct State {
    hosts: BTreeMap<HostId, HostProfiles>,
    spinner_generation: u64,
}

#[derive(Default)]
struct HostProfiles {
    features: u64,
    pending: BTreeSet<SessionId>,
    pending_targets: BTreeMap<SessionId, String>,
    spinner_grace: BTreeMap<SessionId, SpinnerGrace>,
    accounts: Arc<AccountsSnapshot>,
    replacements: BTreeMap<SessionId, SessionId>,
    /// Keep the row through a pending switch and until status sees its replacement.
    fallback: BTreeMap<SessionId, Fallback>,
    /// Sessions listed while no retired original awaited its replacement's reveal.
    seen: Option<BTreeSet<SessionId>>,
    /// Rows that appeared while one did. The next account snapshot may name them replacements.
    held: BTreeSet<SessionId>,
    /// Failed handoffs `(account_id, error)` explicitly dismissed locally when an older daemon
    /// rejected `CancelAccountSwitch` and no input bytes were held (`ACCT-3`).
    dismissed_failed: BTreeMap<SessionId, (String, String)>,
}

struct SpinnerGrace {
    generation: u64,
    ready: bool,
    /// Dropping this record cancels the old deadline on completion or a fresh request.
    _timer: Task<()>,
}

struct Fallback {
    session: Session,
    missing_polls: u8,
}

impl HostProfiles {
    fn remember(&mut self, session: &Session) {
        if !session.is_exited() {
            self.fallback.entry(session.id).or_insert_with(|| Fallback {
                session: session.clone(),
                missing_polls: 0,
            });
        }
    }

    fn is_pending(&self, session: SessionId) -> bool {
        self.pending.contains(&session)
            || self.accounts.details.handoffs.iter().any(|handoff| {
                handoff.from == session && handoff.to.is_none() && handoff.error.is_none()
            })
    }

    fn is_failed_dismissed(&self, handoff: &usage::SessionHandoff) -> bool {
        handoff.to.is_none()
            && handoff.error.as_deref().is_some_and(|err| {
                self.dismissed_failed.get(&handoff.from).is_some_and(
                    |(account_id, dismissed_err)| {
                        account_id == &handoff.account_id && dismissed_err == err
                    },
                )
            })
    }

    fn destination(&self, mut id: SessionId) -> SessionId {
        for _ in 0..self.replacements.len() {
            let Some(next) = self
                .replacements
                .get(&id)
                .copied()
                .filter(|next| *next != id)
            else {
                break;
            };
            id = next;
        }
        id
    }

    fn order(&self, mut id: SessionId) -> SessionId {
        for _ in 0..self.replacements.len() {
            let Some((&previous, _)) = self.replacements.iter().find(|(_, next)| **next == id)
            else {
                break;
            };
            id = previous;
        }
        id
    }
}

impl State {
    pub(super) fn session_rank(
        &self,
        host: &HostId,
        mut session: SessionId,
        order: &BTreeMap<SessionId, usize>,
    ) -> Option<usize> {
        if let Some(rank) = order.get(&session) {
            return Some(*rank);
        }
        let state = self.hosts.get(host)?;
        for _ in 0..state.replacements.len() {
            let (&previous, _) = state
                .replacements
                .iter()
                .find(|(_, next)| **next == session)?;
            session = previous;
            if let Some(rank) = order.get(&session) {
                return Some(*rank);
            }
        }
        None
    }

    /// Only fresh status polls consume the one-poll grace, never unrelated redraws.
    pub(super) fn observe(&mut self, host: &HostId, snapshot: &Snapshot) -> bool {
        let Some(state) = self.hosts.get_mut(host) else {
            return false;
        };
        let before = state.fallback.len();
        let pending: BTreeSet<_> = state
            .fallback
            .keys()
            .copied()
            .filter(|id| state.is_pending(*id))
            .collect();
        state.fallback.retain(|id, fallback| {
            if pending.contains(id) {
                return true;
            }
            if snapshot.sessions.iter().any(|s| s.id == *id) {
                return false;
            }
            fallback.missing_polls = fallback.missing_polls.saturating_add(1);
            fallback.missing_polls <= 1
        });
        let listed = |id: &SessionId| {
            snapshot
                .sessions
                .iter()
                .any(|s| s.id == *id && !s.is_exited())
        };
        let awaiting = pending.iter().any(|id| !listed(id));
        let ids = snapshot.sessions.iter().map(|s| s.id);
        let held = match &state.seen {
            Some(seen) if awaiting => ids.filter(|id| !seen.contains(id)).collect(),
            _ => {
                state.seen = Some(ids.collect());
                BTreeSet::new()
            }
        };
        let held_changed = held != state.held;
        state.held = held;
        before != state.fallback.len() || held_changed
    }

    pub(super) fn fallback(&self, host: &HostId, session: SessionId) -> Option<&Session> {
        self.hosts
            .get(host)?
            .fallback
            .get(&session)
            .map(|row| &row.session)
    }

    pub(super) fn remove_fallback(&mut self, host: &HostId, session: SessionId) -> bool {
        if let Some(state) = self.hosts.get_mut(host)
            && !state.is_pending(session)
        {
            return state.fallback.remove(&session).is_some();
        }
        false
    }

    pub(super) fn snapshot<'a>(&self, host: &HostId, snapshot: &'a Snapshot) -> Cow<'a, Snapshot> {
        let Some(state) = self
            .hosts
            .get(host)
            .filter(|s| !s.replacements.is_empty() || !s.fallback.is_empty())
        else {
            return Cow::Borrowed(snapshot);
        };
        let mut normalized = snapshot.clone();
        normalized
            .sessions
            .retain(|s| state.destination(s.id) == s.id && !state.held.contains(&s.id));
        for (id, fallback) in &state.fallback {
            if state.is_pending(*id)
                && let Some(row) = normalized.sessions.iter_mut().find(|s| s.id == *id)
            {
                if row.is_exited() || row.agent_ended() {
                    *row = fallback.session.clone();
                }
                continue;
            }
            if state.destination(*id) == *id && !normalized.sessions.iter().any(|s| s.id == *id) {
                normalized.sessions.push(fallback.session.clone());
            }
        }
        normalized.sessions.sort_by_key(|s| state.order(s.id));
        Cow::Owned(normalized)
    }
}

/// Keep separate profiles identifiable even when their saved names or emails match.
pub(super) fn account_label(account: &AccountInfo, choices: &[AccountInfo]) -> String {
    fn display(account: &AccountInfo) -> String {
        let label = account.label.trim();
        let email = account
            .email
            .as_deref()
            .map(str::trim)
            .filter(|email| !email.is_empty());
        match (label.is_empty(), email) {
            (true, Some(email)) => email.to_owned(),
            (true, None) => account.id.clone(),
            (false, Some(email)) if !label.eq_ignore_ascii_case(email) => {
                format!("{label} · {email}")
            }
            (false, _) => label.to_owned(),
        }
    }
    let label = display(account);
    if choices
        .iter()
        .any(|other| other.id != account.id && display(other) == label)
    {
        format!("{label} · {}", account.id)
    } else {
        label
    }
}

impl Sidebar {
    pub fn supports_account_input_recovery(&self, host: &HostId) -> bool {
        self.profiles.hosts.get(host).is_some_and(|state| {
            state.features & krill_proto::usage::FEAT_ACCOUNT_INPUT_RECOVERY != 0
        })
    }

    /// Feature bits last negotiated on this host's account IPC connection (0 if never).
    pub fn session_account_features(&self, host: &HostId) -> u64 {
        self.profiles
            .hosts
            .get(host)
            .map_or(0, |state| state.features)
    }

    /// Capability comes from this host's account IPC connection, never the active pane.
    pub fn set_session_account_features(
        &mut self,
        host: HostId,
        features: u64,
        cx: &mut Context<Self>,
    ) {
        let state = self.profiles.hosts.entry(host).or_default();
        if state.features != features {
            state.features = features;
            cx.notify();
        }
    }

    pub fn sync_session_accounts(
        &mut self,
        host: &HostId,
        accounts: Arc<AccountsSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let snapshot = self.snapshot_for(host).clone();
        let state = self.profiles.hosts.entry(host.clone()).or_default();
        let mut changed = false;
        for handoff in &accounts.details.handoffs {
            if handoff.to.is_none()
                && handoff.error.is_none()
                && let Some(row) = snapshot.sessions.iter().find(|s| s.id == handoff.from)
            {
                state.remember(row);
            }
            let Some(to) = handoff.to.filter(|to| *to != handoff.from) else {
                continue;
            };
            if state.replacements.get(&handoff.from) == Some(&to) {
                continue;
            }
            let before = state
                .fallback
                .get(&handoff.from)
                .map(|fallback| &fallback.session)
                .or_else(|| snapshot.sessions.iter().find(|s| s.id == handoff.from))
                .cloned();
            state.replacements.insert(handoff.from, to);
            state.held.remove(&to);
            state.fallback.remove(&handoff.from);
            if let Some(mut row) = before {
                row.id = to;
                if let Some(account) = accounts
                    .accounts
                    .iter()
                    .find(|a| a.id == handoff.account_id)
                {
                    row.account = Some(krill_proto::control::SessionAccount {
                        session: to,
                        account_id: account.id.clone(),
                        label: account.label.clone(),
                    });
                }
                state.fallback.insert(
                    to,
                    Fallback {
                        session: row,
                        missing_polls: 0,
                    },
                );
            }
            self.card_list.rebind_session(host, handoff.from, to);
            for (index, row) in self.rows.iter_mut().enumerate() {
                if self.row_hosts.get(index) == Some(host)
                    && let Row::Session(session, _) = row
                    && session.id == handoff.from
                {
                    session.id = to;
                }
            }
            if &self.focused_host == host && self.focused == Some(handoff.from) {
                self.focused = Some(to);
            }
            if host.is_local() {
                for titles in [
                    &mut self.custom_titles,
                    &mut self.titles,
                    &mut self.auto_titles,
                ] {
                    if let Some(title) = titles.remove(&handoff.from) {
                        titles.insert(to, title);
                    }
                }
                if let Some(hist) = self.prompt_histories.remove(&handoff.from) {
                    self.prompt_histories.entry(to).or_insert(hist);
                }
            }
            changed = true;
        }
        if accounts.details.supported {
            state.dismissed_failed.retain(|sid, (account_id, err)| {
                accounts.details.handoffs.iter().any(|h| {
                    h.from == *sid
                        && h.to.is_none()
                        && h.account_id == *account_id
                        && h.error.as_deref() == Some(err.as_str())
                })
            });
        }
        let updated = state.accounts != accounts;
        state.accounts = accounts;
        self.reconcile_spinner_grace(host, cx);
        if changed {
            self.rebuild(cx);
        } else if updated {
            cx.notify();
        }
    }

    pub fn session_account_error(&self, host: &HostId, session: SessionId) -> Option<&str> {
        let state = self.profiles.hosts.get(host)?;
        state
            .accounts
            .details
            .handoffs
            .iter()
            .find(|handoff| {
                handoff.from == session
                    && handoff.to.is_none()
                    && !state.is_failed_dismissed(handoff)
            })?
            .error
            .as_deref()
    }

    /// Raw `(account_id, error)` for a non-dismissed failed handoff on `(host, session)`.
    pub fn session_account_failed_raw(
        &self,
        host: &HostId,
        session: SessionId,
    ) -> Option<(String, String)> {
        let state = self.profiles.hosts.get(host)?;
        let handoff = state.accounts.details.handoffs.iter().find(|handoff| {
            handoff.from == session
                && handoff.to.is_none()
                && handoff.error.is_some()
                && !state.is_failed_dismissed(handoff)
        })?;
        Some((handoff.account_id.clone(), handoff.error.clone()?))
    }

    /// Locally dismiss a specific failed handoff `(account_id, error)` when an older daemon
    /// rejects `CancelAccountSwitch` and no input bytes are held (`ACCT-3`).
    pub fn dismiss_failed_session_account_switch(
        &mut self,
        host: &HostId,
        session: SessionId,
        account_id: String,
        error: String,
        cx: &mut Context<Self>,
    ) {
        let state = self.profiles.hosts.entry(host.clone()).or_default();
        state.dismissed_failed.insert(session, (account_id, error));
        cx.notify();
    }

    pub fn is_failed_session_account_dismissed(
        &self,
        host: &HostId,
        handoff: &usage::SessionHandoff,
    ) -> bool {
        self.profiles
            .hosts
            .get(host)
            .is_some_and(|state| state.is_failed_dismissed(handoff))
    }

    /// Friendly target label and error text for a failed handoff on `(host, session)`.
    pub fn session_account_failed_target(
        &self,
        host: &HostId,
        session: SessionId,
    ) -> Option<(String, String)> {
        let state = self.profiles.hosts.get(host)?;
        let handoff = state.accounts.details.handoffs.iter().find(|handoff| {
            handoff.from == session
                && handoff.to.is_none()
                && handoff.error.is_some()
                && !state.is_failed_dismissed(handoff)
        })?;
        let error = handoff.error.as_deref()?.to_owned();
        let display = state
            .accounts
            .accounts
            .iter()
            .find(|a| a.id == handoff.account_id)
            .and_then(|a| {
                a.email
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .or_else(|| {
                        let label = a.label.trim();
                        (!label.is_empty()).then_some(label)
                    })
            })
            .unwrap_or(handoff.account_id.as_str())
            .to_owned();
        Some((display, error))
    }

    pub fn session_account_pending(&self, host: &HostId, session: SessionId) -> bool {
        self.profiles
            .hosts
            .get(host)
            .is_some_and(|state| state.is_pending(session))
    }

    /// Friendly label of the account `session` is currently switching to (either in-flight RPC
    /// or daemon-reported pending handoff).
    pub fn session_account_switching_target(
        &self,
        host: &HostId,
        session: SessionId,
    ) -> Option<String> {
        let state = self.profiles.hosts.get(host)?;
        let target_id = state
            .pending_targets
            .get(&session)
            .map(String::as_str)
            .or_else(|| {
                state
                    .accounts
                    .details
                    .handoffs
                    .iter()
                    .find(|handoff| {
                        handoff.from == session && handoff.to.is_none() && handoff.error.is_none()
                    })
                    .map(|handoff| handoff.account_id.as_str())
            })?;
        let display = state
            .accounts
            .accounts
            .iter()
            .find(|a| a.id == target_id)
            .and_then(|a| {
                a.email
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .or_else(|| {
                        let label = a.label.trim();
                        (!label.is_empty()).then_some(label)
                    })
            })
            .unwrap_or(target_id);
        Some(display.to_owned())
    }

    /// Live sessions on `host` that belong to `provider` and are currently running on an account
    /// other than `target_account_id`, so global `SwitchAccount` can pre-mark them pending before
    /// the RPC returns.
    pub fn live_sessions_for_account_switch(
        &self,
        host: &HostId,
        provider: ProviderKind,
        target_account_id: &str,
    ) -> Vec<SessionId> {
        let accounts = self
            .profiles
            .hosts
            .get(host)
            .map_or(&[][..], |state| state.accounts.accounts.as_slice());
        self.profiles
            .snapshot(host, self.snapshot_for(host))
            .sessions
            .iter()
            .filter(|s| {
                if s.is_exited() {
                    return false;
                }
                if s.account
                    .as_ref()
                    .is_some_and(|cur| cur.account_id == target_account_id)
                {
                    return false;
                }
                let session_provider = s
                    .account
                    .as_ref()
                    .and_then(|cur| accounts.iter().find(|a| a.id == cur.account_id))
                    .map(|a| a.provider)
                    .or_else(|| ProviderKind::parse(&s.status.agent));
                session_provider == Some(provider)
            })
            .map(|s| s.id)
            .collect()
    }

    /// Marks `session` pending an account switch before a bulk/modal RPC returns so the pane
    /// cannot be pruned if the old session exits before the handoff snapshot arrives.
    pub fn mark_session_account_pending(
        &mut self,
        host: HostId,
        session: SessionId,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        let row = self
            .profiles
            .snapshot(&host, self.snapshot_for(&host))
            .sessions
            .iter()
            .find(|s| s.id == session)
            .cloned();
        let state = self.profiles.hosts.entry(host.clone()).or_default();
        if let Some(row) = row {
            state.remember(&row);
        }
        state.pending.insert(session);
        state.pending_targets.insert(session, account_id);
        state.dismissed_failed.remove(&session);
        self.start_spinner_grace(host, session, cx);
        cx.notify();
    }

    pub(super) fn session_account_loading(&self, host: &HostId, session: SessionId) -> bool {
        self.profiles.hosts.get(host).is_some_and(|state| {
            state.is_pending(session)
                && state
                    .spinner_grace
                    .get(&session)
                    .is_some_and(|grace| grace.ready)
        })
    }

    pub(super) fn session_account_tooltip(
        &self,
        host: &HostId,
        session: SessionId,
        label: &str,
    ) -> String {
        if self.session_account_loading(host, session) {
            return crate::i18n::catalog::settings::ACCOUNT_SESSION_SWITCHING
                .get()
                .to_owned();
        }
        let identity = self
            .snapshot_for(host)
            .sessions
            .iter()
            .find(|row| row.id == session)
            .and_then(|row| row.account.as_ref())
            .and_then(|running| {
                let accounts = &self.profiles.hosts.get(host)?.accounts.accounts;
                let account = accounts.iter().find(|a| a.id == running.account_id)?;
                account
                    .email
                    .as_deref()
                    .filter(|email| !email.trim().is_empty())
                    .map(|_| account_label(account, accounts))
            });
        let account =
            super::text::SESSION_ACCOUNT.format(&[("label", identity.as_deref().unwrap_or(label))]);
        if !self.session_account_pending(host, session)
            && let Some(error) = self.session_account_error(host, session)
        {
            format!("{account} · {}", crate::i18n::sanitize_handoff_error(error))
        } else {
            account
        }
    }

    fn start_spinner_grace(&mut self, host: HostId, session: SessionId, cx: &mut Context<Self>) {
        // Start once for the API request or a newly observed global handoff. The
        // retained task is cancelled on completion/reset, including its pending callback.
        self.profiles.spinner_generation = self.profiles.spinner_generation.wrapping_add(1);
        let generation = self.profiles.spinner_generation;
        let deadline = cx.background_executor().timer(SPINNER_GRACE);
        let timer_host = host.clone();
        let timer = cx.spawn(async move |this, cx| {
            deadline.await;
            this.update(cx, |sidebar, cx| {
                if let Some(state) = sidebar.profiles.hosts.get_mut(&timer_host)
                    && state.is_pending(session)
                    && let Some(grace) = state.spinner_grace.get_mut(&session)
                    && grace.generation == generation
                {
                    grace.ready = true;
                    cx.notify();
                }
            })
            .ok();
        });
        self.profiles
            .hosts
            .entry(host)
            .or_default()
            .spinner_grace
            .insert(
                session,
                SpinnerGrace {
                    generation,
                    ready: false,
                    _timer: timer,
                },
            );
    }

    fn reconcile_spinner_grace(&mut self, host: &HostId, cx: &mut Context<Self>) {
        let Some(state) = self.profiles.hosts.get_mut(host) else {
            return;
        };
        let mut active = state.pending.clone();
        active.extend(
            state
                .accounts
                .details
                .handoffs
                .iter()
                .filter(|handoff| handoff.to.is_none() && handoff.error.is_none())
                .map(|handoff| handoff.from),
        );
        state
            .spinner_grace
            .retain(|session, _| active.contains(session));
        let new: Vec<_> = active
            .into_iter()
            .filter(|session| !state.spinner_grace.contains_key(session))
            .collect();
        for session in new {
            self.start_spinner_grace(host.clone(), session, cx);
        }
    }

    pub fn session_account_choices(&self, host: &HostId, session: &Session) -> Vec<AccountInfo> {
        let Some(state) = self.profiles.hosts.get(host) else {
            return Vec::new();
        };
        let connected = if host.is_local() {
            self.local_status == super::HostStatus::Connected
        } else {
            self.remote_hosts.iter().any(|r| {
                host.remote_id() == Some(r.id.as_str()) && r.status == super::HostStatus::Connected
            })
        };
        if !connected
            || session.is_exited()
            || state.pending.contains(&session.id)
            || state.features & (usage::FEAT_SESSION_ACCOUNT_SWITCH | usage::FEAT_PROVIDER_DETAILS)
                != (usage::FEAT_SESSION_ACCOUNT_SWITCH | usage::FEAT_PROVIDER_DETAILS)
            || state
                .accounts
                .details
                .handoffs
                .iter()
                .any(|h| h.from == session.id && h.to.is_none() && h.error.is_none())
        {
            return Vec::new();
        }
        let provider = session
            .account
            .as_ref()
            .and_then(|current| {
                state
                    .accounts
                    .accounts
                    .iter()
                    .find(|a| a.id == current.account_id)
            })
            .map(|a| a.provider)
            .or_else(|| ProviderKind::parse(&session.status.agent));
        let Some(provider) = provider else {
            return Vec::new();
        };
        let request = usage::UsageRequest::SwitchSessionAccount {
            session: session.id,
            provider,
            account_id: String::new(),
        };
        let required = request.required_features();
        if request.contains_removed_provider() || state.features & required != required {
            return Vec::new();
        }
        state
            .accounts
            .accounts
            .iter()
            .filter(|a| {
                a.provider == provider
                    && (a.host_default || !a.profile_dir.is_empty())
                    && !state.accounts.status_for(&a.id).is_some_and(|s| {
                        matches!(
                            s.status,
                            AccountStatus::NeedsLogin | AccountStatus::RateLimited
                        )
                    })
            })
            .cloned()
            .collect()
    }

    /// Accounts other than the current one that `session` can switch to, with menu labels.
    pub fn session_account_alternatives(
        &self,
        host: &HostId,
        session: SessionId,
    ) -> Vec<(AccountInfo, String)> {
        let Some(row) = self.session_on(host, session) else {
            return Vec::new();
        };
        let current = row.account.as_ref().map(|a| a.account_id.as_str());
        let choices = self.session_account_choices(host, row);
        choices
            .iter()
            .filter(|a| Some(a.id.as_str()) != current)
            .map(|a| (a.clone(), account_label(a, &choices)))
            .collect()
    }

    pub fn finish_session_account_switch(
        &mut self,
        host: &HostId,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.profiles.hosts.get_mut(host) {
            state.pending.remove(&session);
            state.pending_targets.remove(&session);
            let removed = !state.is_pending(session) && state.fallback.remove(&session).is_some();
            self.reconcile_spinner_grace(host, cx);
            if removed {
                self.rebuild(cx);
            }
            cx.notify();
        }
    }

    pub fn switch_session_account(&mut self, target: SwitchSessionAccount, cx: &mut Context<Self>) {
        let snapshot = self
            .profiles
            .snapshot(&target.host, self.snapshot_for(&target.host));
        let Some(session) = snapshot.sessions.iter().find(|s| s.id == target.session) else {
            return;
        };
        if session
            .account
            .as_ref()
            .is_some_and(|a| a.account_id == target.account_id)
            || !self
                .session_account_choices(&target.host, session)
                .iter()
                .any(|a| a.provider == target.provider && a.id == target.account_id)
        {
            return;
        }
        let row = session.clone();
        let state = self.profiles.hosts.entry(target.host.clone()).or_default();
        state.remember(&row);
        state.pending.insert(target.session);
        state
            .pending_targets
            .insert(target.session, target.account_id.clone());
        state.dismissed_failed.remove(&target.session);
        self.start_spinner_grace(target.host.clone(), target.session, cx);
        cx.emit(target);
        cx.notify();
    }

    pub fn cancel_session_account_switch(
        &mut self,
        host: HostId,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        if !self.session_account_pending(&host, session)
            && self.session_account_error(&host, session).is_none()
        {
            return;
        }
        cx.emit(CancelSessionAccountSwitch { host, session });
        cx.notify();
    }

    /// Clears optimistic local pending markers targeting `account_id` on `host`
    /// when a deferred `SwitchAccount` request is discarded (`ACCT-7`).
    pub fn clear_pending_account_switches_for_target(
        &mut self,
        host: &HostId,
        target_account_id: &str,
        cx: &mut Context<Self>,
    ) {
        let sessions: Vec<SessionId> = self
            .profiles
            .hosts
            .get(host)
            .map(|state| {
                state
                    .pending_targets
                    .iter()
                    .filter(|(_, account_id)| account_id.as_str() == target_account_id)
                    .map(|(&sid, _)| sid)
                    .collect()
            })
            .unwrap_or_default();
        for sid in sessions {
            self.finish_session_account_switch(host, sid, cx);
        }
    }

    /// Clears transient client-only switch state on `host` after disconnect/invalidation
    /// so reconnect starts cleanly from daemon truth (`ACCT-8b`).
    pub fn clear_transient_account_switches(
        &mut self,
        host: &HostId,
        reset_accounts: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.profiles.hosts.get_mut(host) else {
            return;
        };
        let had_rows = !state.fallback.is_empty() || !state.held.is_empty();
        let had_transient = !state.pending.is_empty()
            || !state.pending_targets.is_empty()
            || !state.spinner_grace.is_empty()
            || !state.dismissed_failed.is_empty()
            || had_rows
            || state.seen.is_some();
        state.pending.clear();
        state.pending_targets.clear();
        state.spinner_grace.clear();
        state.dismissed_failed.clear();
        state.fallback.clear();
        state.held.clear();
        state.seen = None;
        let reset = reset_accounts && !state.accounts.details.handoffs.is_empty();
        if reset_accounts {
            state.accounts = Arc::default();
        }
        if had_rows || reset {
            self.rebuild(cx);
        } else if had_transient || reset_accounts {
            cx.notify();
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
