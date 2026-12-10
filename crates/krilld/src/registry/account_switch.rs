//! Resume live agents under the selected account without discarding their conversation.
//! Reference: Orca src/main/codex/codex-legacy-session-resume.ts and
//! src/renderer/src/store/terminals/terminal-restart-state.ts,
//! Copyright (c) 2026 Lovecast Inc., MIT License.

mod auto_continue;
mod diagnose;
pub(super) mod identity;
mod input_recovery;
pub(crate) mod ledger;
#[cfg(all(test, unix))]
mod tests;
mod transcript;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::control::{AgentLaunch, Failure};
use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::usage::{
    AccountsSnapshot, ConnectionStatus, HandoffOutcome, ProviderKind, RetainedReason,
    SessionHandoff,
};

use super::{Peer, Registry, Scope, lock};
use crate::usage::accounts;
use accounts::switch_work::{BusyStage, SwitchScope, SwitchTarget};

const MAX_HANDOFF_WORKERS: usize = 4;
/// Cap transient preparation/database `EBUSY` retries so a wedged DB never loops forever.
const MAX_PREP_BUSY_ATTEMPTS: u32 = 10;
const MAX_PREP_BUSY_DURATION: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
enum HandoffError {
    Busy(BusyStage),
    Failure(Failure),
}

impl From<Failure> for HandoffError {
    fn from(failure: Failure) -> Self {
        Self::Failure(failure)
    }
}

fn busy_retry_backoff(stage: BusyStage, attempts: u32) -> Duration {
    match (stage, attempts) {
        (_, 0 | 1) => Duration::from_millis(500),
        (_, 2) => Duration::from_secs(1),
        (_, 3) => Duration::from_secs(2),
        (BusyStage::PreparationBusy, 4) => Duration::from_secs(4),
        _ => Duration::from_secs(5),
    }
}

fn prepare_handoff_error(
    original: SessionId,
    stage: &'static str,
    error: &std::io::Error,
) -> HandoffError {
    match prepare_failure(original, stage, error) {
        Failure::Os(libc::EBUSY) => HandoffError::Busy(BusyStage::PreparationBusy),
        other => HandoffError::Failure(other),
    }
}

const FILE: &str = "account-handoffs.json";
const PREPARED_FILE: &str = "account-replacement.json";
/// Codex shows this while another process holds the conversation's writer lock, then waits for `r`.
const CODEX_WRITER_LOCKED: &str = "This conversation is open in another app";
/// How long a retired original's Codex replacement may take to paint that prompt or open the
/// conversation. Either outcome ends the wait early.
const CODEX_LOCK_PROMPT_SETTLE: Duration = Duration::from_secs(2);

#[derive(serde::Serialize, serde::Deserialize)]
struct Prepared {
    from: SessionId,
    to: SessionId,
    account_id: String,
}

#[derive(Default)]
struct RecoveryFence {
    sessions: std::collections::BTreeSet<SessionId>,
    unidentified: bool,
}

impl RecoveryFence {
    fn blocks(&self, session: SessionId) -> bool {
        self.unidentified || self.sessions.contains(&session)
    }
}

fn prepared_paths(dir: &Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut paths = vec![dir.join(PREPARED_FILE)];
    let entries = match std::fs::read_dir(dir.join("account-replacements")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(paths),
        Err(error) => return Err(error),
    };
    for (index, entry) in entries.enumerate() {
        if index >= krill_proto::holder::MAX_SESSIONS {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn read_prepared(path: &Path) -> std::io::Result<Option<Prepared>> {
    use std::io::Read as _;
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Recovery holds the handoff lock; a replaced FIFO must never stall it.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut raw = Vec::new();
    file.take(4097).read_to_end(&mut raw)?;
    let prepared: Prepared = serde_json::from_slice(&raw)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
    if raw.len() > 4096 || prepared.from == prepared.to {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(Some(prepared))
}

/// Handoffs and replacement journals describe this registry's own sessions, so they live only in
/// its own state folder; a registry without a folder keeps no records.
pub(super) fn load(dir: Option<&Path>) -> ledger::HandoffLedger {
    if let Some(d) = dir {
        sweep_stale_handoff_temps(d);
    }
    ledger::HandoffLedger::load(dir)
}

fn sweep_stale_handoff_temps(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!(".{FILE}.tmp.");
    let current_pid_prefix = format!("{}.", std::process::id());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        if let Some(rest) = text.strip_prefix(&prefix)
            && !rest.starts_with(&current_pid_prefix)
        {
            std::fs::remove_file(entry.path()).ok();
        }
    }
}

pub(super) fn effective_foreground_pid(
    root_pid: u32,
    fg_pid: Option<u32>,
    exited: bool,
) -> Option<u32> {
    #[cfg(windows)]
    {
        fg_pid.or_else(|| {
            (!exited && root_pid > 0)
                .then(|| crate::sys::session_agent_process(root_pid))
                .flatten()
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (root_pid, exited);
        fg_pid
    }
}

fn foreground_vault_agent(
    root_pid: u32,
    fg_pid: Option<u32>,
) -> Option<(u32, krill_proto::agent_history::VaultAgent)> {
    let mut cur = fg_pid.filter(|&pid| pid > 0 && pid != root_pid)?;
    for _ in 0..16 {
        if let Ok(name) = crate::sys::process_name(cur)
            && let Some(parsed) = krill_proto::agent_history::VaultAgent::parse(name.trim())
        {
            return Some((cur, parsed));
        }
        let Ok(parent) = crate::sys::parent_pid(cur) else {
            break;
        };
        if parent <= 1 || parent == cur || parent == root_pid {
            break;
        }
        cur = parent;
    }
    None
}

impl Registry {
    fn switch_provider(
        &self,
        stored: &crate::agent::control::StoredLaunch,
    ) -> Option<ProviderKind> {
        let agents = self.agents.agents().ok()?;
        let (_, profile) = agents.resolve(&stored.profile)?;
        profile
            .program()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .and_then(ProviderKind::parse)
    }

    /// Performs live-process discovery and durable handoff I/O outside `self.account_work.pending`
    /// so `Registry::close` and input recovery are never stalled on `/bin/ps` or `fsync`.
    fn queue_session_account_switch_unlocked(
        &self,
        session: SessionId,
        provider: ProviderKind,
        account_id: &str,
        snapshot: &AccountsSnapshot,
        home: &Path,
        interrupt_busy: bool,
    ) -> Result<(), Failure> {
        // A sidebar click can still name the original while retirement is being observed.
        // Follow only durable aliases; an unconfirmed replacement is never a valid target.
        let mut session = session;
        // Retirement can be marked just before close sets state.closing. Persist a
        // follow-up against the live confirmed replacement during that window too.
        if self.agents.account_binding_retiring(session) {
            let next = lock(&self.account_handoffs)
                .get(&session)
                .and_then(|h| h.to);
            if let Some(next) = next.filter(|next| {
                let state = lock(&self.state);
                state.sessions.contains_key(next)
                    && !state.exited.contains_key(next)
                    && !state.closing.contains(next)
            }) {
                session = next;
            }
        }
        for _ in 0..krill_proto::holder::MAX_SESSIONS {
            let retired = {
                let state = lock(&self.state);
                !state.sessions.contains_key(&session)
                    || state.exited.contains_key(&session)
                    || state.closing.contains(&session)
            };
            if !retired {
                break;
            }
            let next = lock(&self.account_handoffs)
                .get(&session)
                .and_then(|h| h.to);
            let Some(next) = next.filter(|next| *next != session) else {
                return Err(Failure::NoSession);
            };
            session = next;
        }
        {
            let state = lock(&self.state);
            if !state.sessions.contains_key(&session)
                || state.exited.contains_key(&session)
                || state.closing.contains(&session)
            {
                return Err(Failure::NoSession);
            }
        }
        let committed_replacement = lock(&self.account_handoffs)
            .values()
            .any(|h| h.to == Some(session));
        if lock(&self.account_replacements).contains(&session) && !committed_replacement {
            return Err(Failure::BadRequest);
        }
        let stored = self
            .live_agent_for_switch_in(session, home)
            .ok_or(Failure::UnknownAgent)?;
        if self.switch_provider(&stored) != Some(provider) {
            return Err(Failure::BadRequest);
        }
        let target = snapshot
            .accounts
            .iter()
            .find(|a| a.provider == provider && a.id == account_id)
            .ok_or(Failure::BadRequest)?;
        if !target.host_default && !Path::new(&target.profile_dir).is_dir() {
            return Err(Failure::BadRequest);
        }
        if self.agents.account_binding_retiring(session) {
            // Retirement has committed its durable alias. Preserve it while a later
            // selection waits to be applied to the confirmed replacement.
            let mut pending = lock(&self.account_work.pending);
            pending.insert(
                SwitchScope::Session(session, provider),
                SwitchTarget::new(account_id.into(), true, interrupt_busy),
            );
            self.account_work.wake.notify_one();
            return Ok(());
        }
        {
            let mut handoffs = lock(&self.account_handoffs);
            let previous = handoffs.get(&session).cloned();
            if stored.account.as_ref().is_some_and(|a| a.id == account_id) {
                handoffs.remove(&session);
            } else {
                handoffs.insert(
                    session,
                    SessionHandoff {
                        from: session,
                        to: None,
                        account_id: account_id.into(),
                        error: None,
                    },
                );
            }
            if let Err(error) = self.write_account_handoffs(&handoffs) {
                if let Some(previous) = previous {
                    handoffs.insert(session, previous);
                } else {
                    handoffs.remove(&session);
                }
                return Err(super::os(&error));
            }
        }
        let mut pending = lock(&self.account_work.pending);
        pending.insert(
            SwitchScope::Session(session, provider),
            SwitchTarget::new(account_id.into(), true, interrupt_busy),
        );
        self.account_work.wake.notify_one();
        Ok(())
    }

    pub(super) fn queue_session_account_switch(
        &self,
        session: SessionId,
        provider: ProviderKind,
        account_id: &str,
        snapshot: &AccountsSnapshot,
    ) -> Result<(), Failure> {
        self.queue_session_account_switch_in(
            session,
            provider,
            account_id,
            snapshot,
            &accounts::default_home(),
        )
    }

    /// Queue only the chosen sessions; the provider default and every other session are unchanged.
    /// Every session is attempted; the first refusal is returned.
    pub(super) fn queue_selected_account_switches_in(
        &self,
        sessions: &[SessionId],
        provider: ProviderKind,
        account_id: &str,
        interrupt_busy: bool,
        snapshot: &AccountsSnapshot,
        home: &Path,
    ) -> Result<(), Failure> {
        let unique: std::collections::BTreeSet<_> = sessions.iter().copied().collect();
        let mut first_error = None;
        for session in unique {
            let queued = self.queue_session_account_switch_unlocked(
                session,
                provider,
                account_id,
                snapshot,
                home,
                interrupt_busy,
            );
            match queued {
                Ok(()) => self.acknowledge_retained_handoff(session),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(super) fn queue_session_account_switch_in(
        &self,
        session: SessionId,
        provider: ProviderKind,
        account_id: &str,
        snapshot: &AccountsSnapshot,
        home: &Path,
    ) -> Result<(), Failure> {
        self.queue_session_account_switch_unlocked(
            session, provider, account_id, snapshot, home, false,
        )?;
        self.acknowledge_retained_handoff(session);
        Ok(())
    }

    fn account_matches_provider(
        account: &crate::agent::control::LaunchAccount,
        provider: ProviderKind,
    ) -> bool {
        account.env_key == provider.env_var()
            || (provider == ProviderKind::Antigravity && account.env_key.is_empty())
    }

    fn provider_account_dirs(
        file: &accounts::AccountsFile,
        home: &Path,
        provider: ProviderKind,
    ) -> Vec<(String, std::path::PathBuf, std::path::PathBuf)> {
        file.accounts
            .iter()
            .filter_map(|a| {
                if ProviderKind::parse(&a.provider) != Some(provider) {
                    return None;
                }
                let cfg = a.config_dir();
                if cfg.as_os_str().is_empty() {
                    return None;
                }
                let resolved = if provider == ProviderKind::Codex {
                    accounts::resolve_codex_dir(home, &a.id, cfg)
                } else {
                    cfg.to_path_buf()
                };
                Some((a.id.clone(), cfg.to_path_buf(), resolved))
            })
            .collect()
    }

    pub(super) fn running_account_for_stored(
        &self,
        home: &Path,
        provider: ProviderKind,
        profile: Option<&krill_proto::agent::Profile>,
        stored: &crate::agent::control::StoredLaunch,
    ) -> crate::agent::control::LaunchAccount {
        let state_dir = self.state_dir();
        if provider != ProviderKind::Claude
            && let Some(profile) = profile
            && let Some(found) =
                crate::agent::account_for_stored_in(home, profile, state_dir.as_deref(), stored)
        {
            return found;
        }
        let file = accounts::load_file(home, state_dir.as_deref());
        let host_dir = accounts::host_default_dir(home, provider);
        let host_id = accounts::host_default_id(provider);
        let env_key = provider.env_var().to_owned();
        let entries = Self::provider_account_dirs(&file, home, provider);

        if let Some(account) = stored.account.as_ref().filter(|a| {
            Self::account_matches_provider(a, provider)
                && (a.dir.is_empty() || Path::new(&a.dir).is_dir())
        }) {
            let mut account = account.clone();
            if account.id.is_empty() {
                account.id = if account.dir.is_empty() {
                    host_id
                } else {
                    let dir_path = Path::new(&account.dir);
                    let stripped = transcript::strip_verbatim_prefix(dir_path);
                    if !host_dir.as_os_str().is_empty()
                        && (stripped == transcript::strip_verbatim_prefix(&host_dir)
                            || dir_path == host_dir)
                    {
                        host_id
                    } else {
                        entries
                            .iter()
                            .find(|(_, cfg, resolved)| {
                                stripped == transcript::strip_verbatim_prefix(resolved)
                                    || stripped == transcript::strip_verbatim_prefix(cfg)
                                    || dir_path == resolved.as_path()
                                    || dir_path == cfg.as_path()
                            })
                            .map_or(host_id, |(id, _, _)| id.clone())
                    }
                };
            }
            return account;
        }

        let sub = match provider {
            ProviderKind::Codex => Some("sessions"),
            ProviderKind::Claude => Some("projects"),
            _ => None,
        };
        if let Some(path) = stored.transcript_path.as_deref().filter(|p| !p.is_empty()) {
            let tp = Path::new(path);
            let stripped_tp = transcript::strip_verbatim_prefix(tp);
            // Match lexical profile prefix first so shared `projects/` junctions keep the
            // process's own `CLAUDE_CONFIG_DIR` instead of collapsing into another account.
            for (id, cfg, resolved) in &entries {
                if tp.starts_with(resolved)
                    || tp.starts_with(cfg)
                    || stripped_tp.starts_with(transcript::strip_verbatim_prefix(resolved))
                    || stripped_tp.starts_with(transcript::strip_verbatim_prefix(cfg))
                {
                    return crate::agent::control::LaunchAccount {
                        id: id.clone(),
                        env_key,
                        dir: resolved.to_string_lossy().into_owned(),
                    };
                }
            }
            if !host_dir.as_os_str().is_empty()
                && (tp.starts_with(&host_dir)
                    || stripped_tp.starts_with(transcript::strip_verbatim_prefix(&host_dir)))
            {
                return crate::agent::control::LaunchAccount {
                    id: host_id,
                    env_key,
                    dir: String::new(),
                };
            }
            let host_sub_canon = sub.and_then(|s| host_dir.join(s).canonicalize().ok());
            if let Ok(tc) = tp.canonicalize() {
                for (id, cfg, resolved) in &entries {
                    let sub_canon = sub.and_then(|s| resolved.join(s).canonicalize().ok());
                    if sub_canon.is_some() && sub_canon == host_sub_canon {
                        continue;
                    }
                    let matched = resolved.canonicalize().is_ok_and(|rc| tc.starts_with(&rc))
                        || cfg.canonicalize().is_ok_and(|cc| tc.starts_with(&cc))
                        || sub_canon.is_some_and(|sc| tc.starts_with(&sc));
                    if matched {
                        return crate::agent::control::LaunchAccount {
                            id: id.clone(),
                            env_key,
                            dir: resolved.to_string_lossy().into_owned(),
                        };
                    }
                }
            }
        } else if provider == ProviderKind::Claude
            && let Some(sid) = stored.session_id.as_deref().filter(|s| !s.is_empty())
        {
            // When bound only by session_id (no transcript_path yet), match an isolated
            // non-shared Claude profile uniquely before defaulting to host.
            let host_projects = host_dir.join("projects");
            let host_sub_canon = host_projects.canonicalize().ok();
            let mut matches = entries.iter().filter_map(|(id, _, resolved)| {
                let projects = resolved.join("projects");
                if same_file::is_same_file(&projects, &host_projects).unwrap_or(false)
                    || projects
                        .canonicalize()
                        .is_ok_and(|pc| host_sub_canon.as_ref() == Some(&pc))
                {
                    return None;
                }
                transcript::find_transcript(&projects, ProviderKind::Claude, sid)
                    .ok()
                    .flatten()
                    .map(|_| (id, resolved))
            });
            if let Some((id, resolved)) = matches.next()
                && matches.next().is_none()
            {
                return crate::agent::control::LaunchAccount {
                    id: id.clone(),
                    env_key,
                    dir: resolved.to_string_lossy().into_owned(),
                };
            }
        }

        crate::agent::control::LaunchAccount {
            id: host_id,
            env_key,
            dir: String::new(),
        }
    }

    pub(super) fn resolve_session_account_id(
        &self,
        home: &Path,
        provider: ProviderKind,
        stored: Option<&crate::agent::control::StoredLaunch>,
    ) -> String {
        if let Some(stored) = stored {
            if let Some(account) = stored
                .account
                .as_ref()
                .filter(|a| Self::account_matches_provider(a, provider))
                && !account.id.is_empty()
            {
                return account.id.clone();
            }
            let agents = self.agents.agents().ok();
            let profile = agents
                .as_ref()
                .and_then(|a| a.resolve(&stored.profile).map(|(_, p)| p));
            return self
                .running_account_for_stored(home, provider, profile, stored)
                .id;
        }
        accounts::host_default_id(provider)
    }

    pub(super) fn provider_for_profile(&self, profile_id: &str) -> Option<ProviderKind> {
        let agents = self.agents.agents().ok()?;
        let (_, profile) = agents.resolve(profile_id)?;
        profile
            .program()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .and_then(ProviderKind::parse)
    }

    pub(super) fn discover_live_identity(
        &self,
        provider: ProviderKind,
        home: &Path,
        stored: Option<&crate::agent::control::StoredLaunch>,
        root_pid: u32,
        fg_pid: Option<u32>,
    ) -> std::io::Result<Option<identity::Identity>> {
        self.discover_live_identity_with_mode(provider, home, stored, root_pid, fg_pid, false)
    }

    pub(super) fn discover_live_identity_with_mode(
        &self,
        provider: ProviderKind,
        home: &Path,
        stored: Option<&crate::agent::control::StoredLaunch>,
        root_pid: u32,
        fg_pid: Option<u32>,
        exact: bool,
    ) -> std::io::Result<Option<identity::Identity>> {
        self.discover_live_identity_excluding(
            provider,
            home,
            stored,
            (root_pid, fg_pid),
            exact,
            &[],
        )
    }

    pub(super) fn discover_live_identity_excluding(
        &self,
        provider: ProviderKind,
        home: &Path,
        stored: Option<&crate::agent::control::StoredLaunch>,
        (root_pid, fg_pid): (u32, Option<u32>),
        exact: bool,
        excluded_ids: &[String],
    ) -> std::io::Result<Option<identity::Identity>> {
        let expected = stored
            .and_then(|s| s.session_id.as_deref())
            .filter(|id| crate::agent::control::valid_session_id(id));
        let mut observed = match (expected, exact) {
            (Some(expected_id), true) => {
                identity::discover_resumed(provider, root_pid, fg_pid, expected_id)?
            }
            (Some(expected_id), false) => {
                identity::discover_preferring(provider, root_pid, fg_pid, expected_id)?
            }
            (None, _) => identity::discover_excluding(provider, root_pid, fg_pid, excluded_ids)?,
        };
        if observed.is_none() && provider == ProviderKind::Claude {
            let state_dir = self.state_dir();
            let file = accounts::load_file(home, state_dir.as_deref());
            let mut claude_homes: Vec<_> = file
                .accounts
                .iter()
                .filter(|a| ProviderKind::parse(&a.provider) == Some(ProviderKind::Claude))
                .map(|a| a.config_dir().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            claude_homes.push(accounts::host_default_dir(home, ProviderKind::Claude));
            if let Some(account) = stored
                .and_then(|s| s.account.as_ref())
                .filter(|a| !a.dir.is_empty())
            {
                claude_homes.push(std::path::PathBuf::from(&account.dir));
            }
            claude_homes.sort();
            claude_homes.dedup();
            let mode = match (expected, exact) {
                (Some(id), true) => identity::ExpectedId::Exact(id),
                (Some(id), false) => identity::ExpectedId::Prefer(id),
                (None, _) => identity::ExpectedId::Any,
            };
            observed = identity::discover_claude_with(&claude_homes, root_pid, fg_pid, mode)?;
        }
        if let Some(acc) = stored.and_then(|s| s.account.as_ref()) {
            let preferred = if acc.dir.is_empty() {
                accounts::host_default_dir(home, provider)
            } else {
                std::path::PathBuf::from(&acc.dir)
            };
            observed = observed.map(|found| found.reconcile_hardlink_home(provider, &preferred));
        }
        Ok(observed)
    }

    /// 셸에서 직접 띄운 에이전트는 Krill이 권한을 모르므로 Manual로 기록된다.
    /// 살아 있는 프로세스 argv에 프로필의 `yolo_args`가 모두 있으면 YOLO로 본다.
    pub(super) fn live_agent_has_yolo_args(&self, session: SessionId, profile_id: &str) -> bool {
        let Some(yolo) = self
            .agents
            .agents()
            .ok()
            .and_then(|a| a.resolve(profile_id).map(|(_, p)| p.yolo_args.clone()))
            .filter(|y| !y.is_empty())
        else {
            return false;
        };
        let Some((root_pid, raw_fg, exited)) = ({
            let state = lock(&self.state);
            state.sessions.get(&session).map(|e| {
                let exited = state.exited.contains_key(&session) || e.session.is_closed();
                (e.pid, e.session.tap().foreground(), exited)
            })
        }) else {
            return false;
        };
        let fg_pid = effective_foreground_pid(root_pid, raw_fg, exited);
        let pid = foreground_vault_agent(root_pid, fg_pid).map_or(root_pid, |(pid, _)| pid);
        crate::sys::process_args(pid).is_ok_and(|args| yolo.iter().all(|y| args.contains(y)))
    }

    pub(super) fn live_agent_for_switch_in(
        &self,
        session: SessionId,
        home: &Path,
    ) -> Option<crate::agent::control::StoredLaunch> {
        if let Some(mut stored) = self.agents.stored(session).ok().flatten() {
            let mut use_stored = true;
            if stored.account.is_none() && stored.hibernation_blocked {
                let proc_state = {
                    let state = lock(&self.state);
                    state.sessions.get(&session).map(|e| {
                        let exited = state.exited.contains_key(&session) || e.session.is_closed();
                        (e.pid, e.session.tap().foreground(), exited)
                    })
                };
                if let Some((root_pid, raw_fg, exited)) = proc_state
                    && let Some(fg) = effective_foreground_pid(root_pid, raw_fg, exited)
                {
                    let root_is_agent = crate::sys::process_name(root_pid)
                        .ok()
                        .and_then(|n| krill_proto::agent_history::VaultAgent::parse(n.trim()))
                        .is_some();
                    if !root_is_agent {
                        if fg == root_pid {
                            return None;
                        }
                        match foreground_vault_agent(root_pid, Some(fg)) {
                            Some((_, live_agent)) if live_agent.profile() != stored.profile => {
                                use_stored = false;
                            }
                            Some(_) => {
                                if let Some(provider) = self.provider_for_profile(&stored.profile)
                                    && let Ok(Some(found)) = self.discover_live_identity(
                                        provider,
                                        home,
                                        Some(&stored),
                                        root_pid,
                                        Some(fg),
                                    )
                                    && stored.session_id.as_deref() != Some(found.id.as_str())
                                {
                                    stored.session_id = Some(found.id);
                                    stored.transcript_path = found.path.to_str().map(str::to_owned);
                                }
                            }
                            None if crate::sys::process_name(fg).is_ok() => {
                                return None;
                            }
                            None => {}
                        }
                    }
                }
            }
            if use_stored {
                return Some(stored);
            }
        }
        let (root_pid, raw_fg, exited, entry_cwd) = {
            let state = lock(&self.state);
            let entry = state.sessions.get(&session)?;
            let exited = state.exited.contains_key(&session) || entry.session.is_closed();
            (
                entry.pid,
                entry.session.tap().foreground(),
                exited,
                entry.cwd.as_os_str().as_bytes().to_vec(),
            )
        };
        let fg_pid = effective_foreground_pid(root_pid, raw_fg, exited);
        let root_agent = crate::sys::process_name(root_pid)
            .ok()
            .and_then(|n| krill_proto::agent_history::VaultAgent::parse(n.trim()))
            .map(|a| (root_pid, a));
        if fg_pid == Some(root_pid) && root_agent.is_none() {
            return None;
        }
        let fg_agent = foreground_vault_agent(root_pid, fg_pid).or(root_agent);
        if let Some(fg) = fg_pid
            && fg_agent.is_none()
            && crate::sys::process_name(fg).is_ok()
        {
            return None;
        }
        let agent = fg_agent.map(|(_, a)| a).or_else(|| {
            let status_agent = self.status.get(session).agent;
            krill_proto::agent_history::VaultAgent::parse(&status_agent)
        })?;
        let provider = self.provider_for_profile(agent.profile())?;
        let found = self
            .discover_live_identity(provider, home, None, root_pid, fg_pid)
            .ok()??;
        let cwd = fg_agent
            .and_then(|(pid, _)| crate::sys::current_directory(pid).ok())
            .map(|p| p.into_os_string().as_encoded_bytes().to_vec())
            .filter(|c| !c.is_empty())
            .unwrap_or(entry_cwd);
        Some(crate::agent::control::StoredLaunch {
            profile: agent.profile().to_owned(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some(found.id),
            transcript_path: found.path.to_str().map(str::to_owned),
            cwd,
            hibernation_blocked: true,
            account: None,
            bot_instructions: None,
            launched_at: None,
        })
    }

    pub(super) fn queue_account_switch(&self, provider: ProviderKind, account_id: &str) {
        self.prepare_account_switch_in(provider, account_id, &accounts::default_home(), false);
        let mut pending = lock(&self.account_work.pending);
        pending.retain(
            |scope, _| !matches!(scope, SwitchScope::Session(_, selected) if *selected == provider),
        );
        pending.insert(
            SwitchScope::Provider(provider),
            SwitchTarget::new(account_id.into(), true, false),
        );
        self.account_work.wake.notify_one();
    }

    fn prepare_account_switch_in(
        &self,
        provider: ProviderKind,
        account_id: &str,
        home: &Path,
        automatic: bool,
    ) {
        self.prepare_account_switch_excluding(
            provider,
            account_id,
            home,
            automatic,
            &std::collections::BTreeSet::new(),
        );
    }

    fn prepare_account_switch_excluding(
        &self,
        provider: ProviderKind,
        account_id: &str,
        home: &Path,
        automatic: bool,
        excluded: &std::collections::BTreeSet<SessionId>,
    ) {
        let sessions: Vec<_> = {
            let state = lock(&self.state);
            state
                .sessions
                .iter()
                .filter(|(id, _)| !state.exited.contains_key(id) && !state.closing.contains(id))
                .map(|(id, entry)| (*id, entry.pid, entry.session.tap().foreground()))
                .collect()
        };
        let Ok(agents) = self.agents.agents() else {
            return;
        };
        let mut found = false;
        let mut cancelled = false;
        for (from, root_pid, raw_fg) in sessions {
            if excluded.contains(&from) {
                continue;
            }
            // A later click must not enqueue a replacement that is still being prepared.
            if lock(&self.account_replacements).contains(&from)
                || self.agents.account_binding_retiring(from)
            {
                continue;
            }
            let Some(stored) = self.live_agent_for_switch_in(from, home) else {
                continue;
            };
            let Some((_, profile)) = agents.resolve(&stored.profile) else {
                continue;
            };
            if profile
                .program()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|n| n.to_str())
                .and_then(ProviderKind::parse)
                != Some(provider)
            {
                let mut handoffs = lock(&self.account_handoffs);
                if handoffs
                    .get(&from)
                    .is_some_and(|handoff| handoff.to.is_none() && handoff.account_id == account_id)
                {
                    handoffs.remove(&from);
                    cancelled = true;
                }
                continue;
            }
            let current = self.running_account_for_stored(home, provider, Some(profile), &stored);
            if current.id == account_id {
                let mut handoffs = lock(&self.account_handoffs);
                if handoffs.get(&from).is_some_and(|h| h.to.is_none()) {
                    handoffs.remove(&from);
                    cancelled = true;
                }
                continue;
            }
            let opted_out = lock(&self.account_switch_opt_out).contains(&from);
            let has_bound_conversation =
                if provider == ProviderKind::Claude && (opted_out || automatic) {
                    transcript::has_claude_transcript(home, Some(&current), &stored)
                } else {
                    stored.session_id.is_some() || stored.transcript_path.is_some()
                };
            if has_bound_conversation {
                lock(&self.account_switch_opt_out).remove(&from);
            } else if opted_out || automatic {
                let fg_pid = effective_foreground_pid(root_pid, raw_fg, false);
                let has_live_identity = self
                    .discover_live_identity(provider, home, Some(&stored), root_pid, fg_pid)
                    .ok()
                    .flatten()
                    .is_some();
                if has_live_identity {
                    lock(&self.account_switch_opt_out).remove(&from);
                } else if opted_out {
                    continue;
                } else {
                    let recently_launched = self.agents.launched_at(from).is_some_and(|launched| {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .is_ok_and(|d| d.as_secs().saturating_sub(launched) < 5)
                    });
                    if !recently_launched {
                        continue;
                    }
                }
            }
            lock(&self.account_handoffs).insert(
                from,
                SessionHandoff {
                    from,
                    to: None,
                    account_id: account_id.into(),
                    error: None,
                },
            );
            found = true;
        }
        if found || cancelled {
            self.save_account_handoffs().ok();
        }
    }

    pub(crate) fn acknowledge_retained_handoff(&self, session: SessionId) {
        if !lock(&self.account_handoffs).has_retained_replacement(session) {
            return;
        }
        if lock(&self.account_replacements).contains(&session) || !lock(&self.ids).ensure_ready() {
            return;
        }
        let Some(from) = lock(&self.account_handoffs).retained_from(session) else {
            return;
        };
        if !self.account_original_ended(from)
            || self.ensure_no_unresolved_account_replacement(from).is_err()
            || self
                .ensure_no_unresolved_account_replacement(session)
                .is_err()
        {
            return;
        }
        let mut handoffs = lock(&self.account_handoffs);
        let Some((removed_from, previous)) =
            handoffs.acknowledge_replacement(session, |id| id == from)
        else {
            return;
        };
        if self.write_account_handoffs(&handoffs).is_err() {
            handoffs.insert(removed_from, previous);
        }
    }

    pub(super) fn forget_failed_account_handoff(&self, session: SessionId, ids_durable: bool) {
        lock(&self.account_switch_opt_out).remove(&session);
        self.account_work.forget_session(session);
        if !ids_durable {
            return;
        }
        let active_handoff = self.agents.account_binding_retiring(session)
            || lock(&self.account_active_handoffs).contains_key(&session);
        let session_closed = self.is_closed(session);
        let (inspect, completed_candidates) = {
            let handoffs = lock(&self.account_handoffs);
            let mut ids = std::collections::BTreeSet::new();
            if let Some(handoff) = handoffs.get(&session) {
                match handoff.outcome() {
                    HandoffOutcome::Pending => {
                        if !active_handoff {
                            ids.insert((session, false));
                        }
                    }
                    HandoffOutcome::RetryableFailure { .. } => {
                        ids.insert((session, false));
                    }
                    HandoffOutcome::RetainedReplacement {
                        replacement: Some(rep),
                        ..
                    } => {
                        ids.insert((session, false));
                        ids.insert((rep, true));
                    }
                    _ => {}
                }
            }
            if let Some(from) = handoffs.retained_from(session) {
                ids.insert((from, false));
                ids.insert((session, true));
            }
            let mut completed = Vec::new();
            if session_closed {
                for (&from, handoff) in handoffs.iter() {
                    if matches!(handoff.outcome(), HandoffOutcome::Completed { .. })
                        && let Some(target) = handoffs.resolve_completed_target(from)
                        && target == session
                    {
                        completed.push((from, target));
                    }
                }
            }
            (ids, completed)
        };
        if inspect.is_empty() && completed_candidates.is_empty() {
            return;
        }
        let mut ended = std::collections::BTreeSet::new();
        for (id, check_replacement_guard) in inspect {
            let guard_busy =
                check_replacement_guard && lock(&self.account_replacements).contains(&id);
            if !guard_busy && self.account_original_ended(id) {
                ended.insert(id);
            }
        }
        let mut closed_targets = std::collections::BTreeSet::new();
        for (from, target) in completed_candidates {
            if !self.agents.account_binding_retiring(from)
                && !lock(&self.account_active_handoffs).contains_key(&from)
                && self.account_original_ended(from)
            {
                ended.insert(from);
                closed_targets.insert(target);
            }
        }
        let mut removed =
            lock(&self.account_handoffs).on_session_removed(session, |id| ended.contains(&id));
        if !closed_targets.is_empty() {
            removed |= lock(&self.account_handoffs).prune_closed_completed(
                |id| ended.contains(&id),
                |id| closed_targets.contains(&id),
            );
        }
        if removed {
            lock(&self.account_work.pending)
                .retain(|scope, _| !matches!(scope, SwitchScope::Session(id, _) if *id == session));
            self.save_account_handoffs().ok();
        }
    }

    /// Prunes a queued `Pending` handoff when the original session exits naturally (without
    /// `Close`) and is not actively mid-replacement so ended sessions never keep spinning.
    pub(super) fn prune_ended_pending_account_handoff(&self, session: SessionId) {
        if self.agents.account_binding_retiring(session)
            || lock(&self.account_active_handoffs).contains_key(&session)
        {
            return;
        }
        let removed = {
            let mut handoffs = lock(&self.account_handoffs);
            if handoffs
                .get(&session)
                .is_some_and(|h| matches!(h.outcome(), HandoffOutcome::Pending))
            {
                handoffs.remove(&session);
                self.write_account_handoffs(&handoffs).ok();
                true
            } else {
                false
            }
        };
        if removed {
            self.account_work.bump_cancel_epoch(session);
            lock(&self.account_work.pending)
                .retain(|scope, _| !matches!(scope, SwitchScope::Session(id, _) if *id == session));
        }
    }

    pub(super) fn cancel_failed_account_switch(&self, session: SessionId) -> Result<(), Failure> {
        self.cancel_account_switch(session, None)
    }

    /// The user is ending this conversation's session, so nothing may resume it on their behalf.
    /// An attempt already in flight sees its selection disappear and stops its replacement.
    pub(super) fn cancel_queued_account_switch(&self, session: SessionId) {
        let cancelled = {
            let mut handoffs = lock(&self.account_handoffs);
            if handoffs
                .get(&session)
                .is_some_and(|h| h.to.is_none() && h.error.is_none())
            {
                self.account_work.bump_cancel_epoch(session);
                handoffs.remove(&session);
                self.write_account_handoffs(&handoffs).ok();
                true
            } else {
                false
            }
        };
        if cancelled {
            lock(&self.account_work.pending)
                .retain(|scope, _| !matches!(scope, SwitchScope::Session(id, _) if *id == session));
        }
    }

    pub(super) fn account_switch_snapshot(&self, snapshot: &mut AccountsSnapshot) {
        let closed_ledger = self.closed_ledger.snapshot();
        let handoffs = lock(&self.account_handoffs);
        let replacements = lock(&self.account_replacements);
        let active_handoffs = lock(&self.account_active_handoffs);
        let state = lock(&self.state);
        let has_holder = self.holder.is_some();
        let is_ended = |id: SessionId| {
            state.exited.contains_key(&id)
                || (!state.sessions.contains_key(&id) && !state.unregistered_kept.contains(&id))
        };
        let is_closed = |id: SessionId| {
            state.closed.contains(&id)
                || closed_ledger.contains(id)
                || self.store.as_ref().is_some_and(|s| s.is_closed(id))
        };
        snapshot.details.handoffs = handoffs
            .values()
            .filter(|handoff| {
                if !has_holder {
                    return true;
                }
                if matches!(handoff.outcome(), HandoffOutcome::Pending)
                    && (active_handoffs.contains_key(&handoff.from)
                        || self.agents.account_binding_retiring(handoff.from))
                {
                    return true;
                }
                if matches!(handoff.outcome(), HandoffOutcome::Completed { .. })
                    && is_ended(handoff.from)
                    && handoffs
                        .resolve_completed_target(handoff.from)
                        .is_some_and(is_closed)
                {
                    return false;
                }
                !ledger::is_prunable_when_ended(handoff, is_ended)
            })
            .cloned()
            .map(|mut handoff| {
                // The durable recovery alias precedes retirement. Keep clients on the original
                // until retirement succeeds; a failed close must not strand them on a closed replacement.
                if handoff.to.is_some_and(|to| replacements.contains(&to))
                    || handoff.to.is_some()
                        && state.sessions.contains_key(&handoff.from)
                        && !state.exited.contains_key(&handoff.from)
                {
                    handoff.to = None;
                }
                handoff
            })
            .collect();
    }

    fn save_account_handoffs(&self) -> std::io::Result<()> {
        self.write_account_handoffs(&lock(&self.account_handoffs))
    }

    fn write_account_handoffs(&self, handoffs: &ledger::HandoffLedger) -> std::io::Result<()> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok(());
        };
        let handoffs: Vec<_> = handoffs.values().collect();
        let result = serde_json::to_vec(&handoffs)
            .map_err(std::io::Error::other)
            .and_then(|raw| accounts::write_atomic_0600(&dir.join(FILE), &raw));
        if let Err(error) = &result {
            tracing::warn!(kind = ?error.kind(), "account handoff state save failed");
        }
        result
    }

    // Readers must not observe completion until its recovery record is durable.
    fn commit_account_handoff(
        &self,
        handoff: SessionHandoff,
        persist: impl FnOnce(&ledger::HandoffLedger) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut handoffs = lock(&self.account_handoffs);
        let from = handoff.from;
        let previous = handoffs.insert(from, handoff);
        if let Err(error) = persist(&handoffs) {
            if let Some(previous) = previous {
                handoffs.insert(from, previous);
            } else {
                handoffs.remove(&from);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Wait for a user switch, waking immediately instead of waiting for the quota tick.
    pub fn wait_account_work(&self, timeout: Duration) {
        if !self
            .account_recovered
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        let pending = lock(&self.account_work.pending);
        let wait = pending
            .values()
            .map(|target| {
                target.not_before.map_or(Duration::ZERO, |at| {
                    at.saturating_duration_since(Instant::now())
                })
            })
            .min()
            .unwrap_or(timeout)
            .min(timeout);
        if !wait.is_zero() {
            drop(
                self.account_work
                    .wake
                    .wait_timeout(pending, wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
    }

    /// Called by the account worker. No registry or account-file lock is held across CLI IO.
    pub fn process_account_work(self: &std::sync::Arc<Self>) {
        self.process_account_work_in(&accounts::default_home());
    }

    fn process_account_work_in(self: &std::sync::Arc<Self>, home: &Path) {
        use std::sync::atomic::Ordering;
        if *lock(&self.upgrading)
            || self
                .account_processing
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        let _processing = Processing(&self.account_processing);
        self.recover_account_work(home);
        let (pending, excluded) = {
            let mut pending = lock(&self.account_work.pending);
            let ready: Vec<_> = pending
                .iter()
                .filter(|(_, target)| target.not_before.is_none_or(|at| Instant::now() >= at))
                .map(|(scope, _)| *scope)
                .collect();
            let excluded: std::collections::BTreeSet<_> = pending
                .keys()
                .filter_map(|scope| match scope {
                    SwitchScope::Session(session, _) => Some(*session),
                    SwitchScope::Provider(_) => None,
                })
                .collect();
            let mut work = BTreeMap::new();
            for scope in ready {
                if let Some(target) = pending.remove(&scope) {
                    work.insert(scope, target);
                }
            }
            (work, excluded)
        };
        for (scope, target) in &pending {
            if !target.prepared
                && let SwitchScope::Provider(provider) = scope
            {
                self.prepare_account_switch_excluding(
                    *provider,
                    &target.account_id,
                    home,
                    true,
                    &excluded,
                );
            }
        }
        let handoffs: Vec<_> = lock(&self.account_handoffs)
            .values()
            .filter(|h| h.to.is_none() && h.error.is_none())
            .cloned()
            .collect();
        let mut orphaned_ended = Vec::new();
        let mut orphaned_unrecognized = Vec::new();
        let jobs: Vec<_> = handoffs
            .into_iter()
            .filter_map(|h| {
                let has_dequeued_session_scope = pending
                    .keys()
                    .any(|scope| matches!(scope, SwitchScope::Session(id, _) if *id == h.from));
                let has_dequeued_provider_scope = pending.iter().any(|(scope, target)| {
                    matches!(scope, SwitchScope::Provider(_)) && target.account_id == h.account_id
                });
                let Some(stored) = self.live_agent_for_switch_in(h.from, home) else {
                    let is_ended = {
                        let state = lock(&self.state);
                        !state.sessions.contains_key(&h.from)
                            || state.exited.contains_key(&h.from)
                            || state.closing.contains(&h.from)
                    };
                    if is_ended
                        && !self.agents.account_binding_retiring(h.from)
                        && !lock(&self.account_active_handoffs).contains_key(&h.from)
                    {
                        orphaned_ended.push((h.from, h.account_id));
                    } else if has_dequeued_session_scope
                        || (has_dequeued_provider_scope && !excluded.contains(&h.from))
                    {
                        orphaned_unrecognized.push((h.from, h.account_id));
                    }
                    return None;
                };
                let Some(provider) = self.switch_provider(&stored) else {
                    if has_dequeued_session_scope
                        || (has_dequeued_provider_scope && !excluded.contains(&h.from))
                    {
                        orphaned_unrecognized.push((h.from, h.account_id));
                    }
                    return None;
                };
                // Recovery and explicit requests are always scoped to the saved original.
                // A session with an unready `not_before` retry remains excluded from provider-wide sweeps.
                let matched = pending.keys().any(|scope| match scope {
                    SwitchScope::Provider(p) => {
                        *p == provider
                            && (!excluded.contains(&h.from)
                                || pending.contains_key(&SwitchScope::Session(h.from, provider)))
                    }
                    SwitchScope::Session(id, p) => *id == h.from && *p == provider,
                });
                let session_target = pending
                    .get(&SwitchScope::Session(h.from, provider))
                    .filter(|t| t.account_id == h.account_id);
                let interrupt_busy = session_target.is_some_and(|t| t.interrupt_busy);
                let attempts = session_target.map_or(0, |t| t.attempts);
                let first_queued_at =
                    session_target.map_or_else(Instant::now, |t| t.first_queued_at);
                let last_busy_stage = session_target.and_then(|t| t.last_busy_stage);
                let cancel_epoch = self.account_work.cancel_epoch(h.from);
                matched.then_some((
                    h.from,
                    provider,
                    h.account_id,
                    interrupt_busy,
                    attempts,
                    first_queued_at,
                    last_busy_stage,
                    cancel_epoch,
                ))
            })
            .collect();
        if !orphaned_ended.is_empty() || !orphaned_unrecognized.is_empty() {
            let mut changed = false;
            let current_pending = lock(&self.account_work.pending);
            let mut handoffs = lock(&self.account_handoffs);
            for (session, account_id) in orphaned_ended {
                let has_newer = current_pending.iter().any(|(scope, target)| {
                    matches!(scope, SwitchScope::Session(id, _) if *id == session)
                        || (matches!(scope, SwitchScope::Provider(_))
                            && target.account_id == account_id)
                });
                if !has_newer
                    && handoffs.get(&session).is_some_and(|h| {
                        h.to.is_none() && h.error.is_none() && h.account_id == account_id
                    })
                {
                    handoffs.remove(&session);
                    changed = true;
                }
            }
            for (session, account_id) in orphaned_unrecognized {
                let has_newer = current_pending.iter().any(|(scope, target)| {
                    matches!(scope, SwitchScope::Session(id, _) if *id == session)
                        || (matches!(scope, SwitchScope::Provider(_))
                            && target.account_id == account_id)
                });
                if !has_newer
                    && let Some(mut handoff) = handoffs.get(&session).cloned().filter(|h| {
                        h.to.is_none() && h.error.is_none() && h.account_id == account_id
                    })
                {
                    handoff.error = Some(format!(
                        "Session {}: could not identify a live agent to switch accounts; original session preserved",
                        session.0
                    ));
                    handoffs.insert(session, handoff);
                    changed = true;
                }
            }
            drop(handoffs);
            drop(current_pending);
            if changed {
                self.save_account_handoffs().ok();
            }
        }
        run_bounded(
            &jobs,
            |(
                old,
                provider,
                account_id,
                interrupt_busy,
                attempts,
                first_queued_at,
                last_busy_stage,
                cancel_epoch,
            )| {
                self.process_account_handoff_with_retry(
                    *old,
                    *provider,
                    account_id,
                    *interrupt_busy,
                    *attempts,
                    *first_queued_at,
                    *last_busy_stage,
                    *cancel_epoch,
                    home,
                );
            },
        );
    }

    #[cfg(all(test, unix))]
    fn process_account_handoff(
        self: &std::sync::Arc<Self>,
        old: SessionId,
        provider: ProviderKind,
        account_id: &str,
        interrupt_busy: bool,
        home: &Path,
    ) {
        let cancel_epoch = self.account_work.cancel_epoch(old);
        self.process_account_handoff_with_retry(
            old,
            provider,
            account_id,
            interrupt_busy,
            0,
            Instant::now(),
            None,
            cancel_epoch,
            home,
        );
    }

    #[expect(clippy::too_many_arguments, reason = "account handoff retry state")]
    fn process_account_handoff_with_retry(
        self: &std::sync::Arc<Self>,
        old: SessionId,
        provider: ProviderKind,
        account_id: &str,
        interrupt_busy: bool,
        attempts: u32,
        first_queued_at: Instant,
        last_busy_stage: Option<BusyStage>,
        cancel_epoch: u64,
        home: &Path,
    ) {
        let peer = Peer {
            pid: None,
            scope: Scope::Full,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.handoff_account_for_epoch(
                &peer,
                old,
                provider,
                account_id,
                interrupt_busy,
                cancel_epoch,
                home,
            )
        }))
        .unwrap_or(Err(HandoffError::Failure(Failure::BadRequest)));
        let result = match result {
            Ok(new) => Ok(new),
            Err(HandoffError::Busy(stage)) => {
                let mut pending = lock(&self.account_work.pending);
                if self.account_work.cancel_epoch(old) != cancel_epoch
                    || !self.account_selection_current_for_epoch(
                        old,
                        provider,
                        account_id,
                        cancel_epoch,
                        &pending,
                    )
                {
                    return;
                }
                let (next_attempts, stage_started) = if last_busy_stage == Some(stage) {
                    (attempts.saturating_add(1), first_queued_at)
                } else {
                    (1, Instant::now())
                };
                let prep_exhausted = stage == BusyStage::PreparationBusy
                    && (next_attempts >= MAX_PREP_BUSY_ATTEMPTS
                        || stage_started.elapsed() >= MAX_PREP_BUSY_DURATION);
                if !prep_exhausted {
                    let backoff = busy_retry_backoff(stage, next_attempts);
                    pending
                        .entry(SwitchScope::Session(old, provider))
                        .or_insert_with(|| SwitchTarget {
                            account_id: account_id.to_owned(),
                            prepared: true,
                            not_before: Some(Instant::now() + backoff),
                            interrupt_busy,
                            attempts: next_attempts,
                            first_queued_at: stage_started,
                            last_busy_stage: Some(stage),
                        });
                    return;
                }
                tracing::warn!(
                    original = old.0,
                    provider = provider.as_str(),
                    attempts = next_attempts,
                    elapsed_ms =
                        u64::try_from(stage_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "account handoff exceeded preparation EBUSY retry budget"
                );
                Err(Failure::Os(libc::EBUSY))
            }
            Err(HandoffError::Failure(error)) => Err(error),
        };
        if self.account_work.cancel_epoch(old) != cancel_epoch {
            return;
        }
        // A repeated selection made during CLI IO is a new retry. Do not let this
        // older attempt overwrite its durable pending record with a failure.
        let selection = lock(&self.account_work.pending);
        let latest_selection = selection
            .get(&SwitchScope::Session(old, provider))
            .or_else(|| selection.get(&SwitchScope::Provider(provider)));
        let retry_queued = latest_selection.is_some_and(|target| target.account_id == account_id);
        let superseded = latest_selection.is_some_and(|target| target.account_id != account_id);
        let mut handoffs = lock(&self.account_handoffs);
        if let Some(mut handoff) = handoffs.get(&old).cloned().filter(|h| {
            h.account_id == account_id
                && h.to.is_none()
                && !(result.is_err() && (retry_queued || superseded))
        }) {
            match result {
                Ok(new) => handoff.to = Some(new),
                Err(error) => {
                    let reason = match error {
                        Failure::Denied => {
                            "selected account login or credential scope could not be verified"
                                .into()
                        }
                        Failure::Os(libc::EBUSY) => {
                            "conversation database stayed busy after retries".into()
                        }
                        Failure::Os(libc::EAGAIN) => {
                            "conversation identity is not bound; wait for the original agent's session-start hook before retrying"
                                .into()
                        }
                        Failure::Os(libc::ENOENT) => {
                            "conversation transcript is missing; original conversation was not replaced"
                                .into()
                        }
                        Failure::Os(libc::EILSEQ) => {
                            "conversation transcript identity is mismatched or ambiguous".into()
                        }
                        Failure::Os(libc::EEXIST) => {
                            "selected profile contains a separate or conflicting conversation copy; reconcile its history before retrying"
                                .into()
                        }
                        Failure::Os(libc::ETIMEDOUT) => {
                            "conversation preparation or resume confirmation timed out; check that provider hooks are enabled before retrying"
                                .into()
                        }
                        _ => error.to_string(),
                    };
                    if handoff.error.is_none() {
                        handoff.error = Some(format!(
                            "Session {}: could not resume with selected account ({reason}); original session preserved",
                            old.0
                        ));
                    }
                }
            }
            handoffs.insert(old, handoff);
        }
        if let Ok(new) = result {
            // Keep durable aliases short across repeated A -> B -> C switches.
            handoffs.retarget_completed_aliases(old, new);
        }
        drop(handoffs);
        drop(selection);
        self.save_account_handoffs().ok();
    }

    #[cfg(all(test, unix))]
    fn account_selection_current(
        &self,
        old: SessionId,
        provider: ProviderKind,
        account_id: &str,
        pending: &BTreeMap<SwitchScope, SwitchTarget>,
    ) -> bool {
        let cancel_epoch = self.account_work.cancel_epoch(old);
        self.account_selection_current_for_epoch(old, provider, account_id, cancel_epoch, pending)
    }

    fn account_selection_current_for_epoch(
        &self,
        old: SessionId,
        provider: ProviderKind,
        account_id: &str,
        cancel_epoch: u64,
        pending: &BTreeMap<SwitchScope, SwitchTarget>,
    ) -> bool {
        if self.account_work.cancel_epoch(old) != cancel_epoch {
            return false;
        }
        let desired = pending
            .get(&SwitchScope::Session(old, provider))
            .or_else(|| pending.get(&SwitchScope::Provider(provider)));
        desired.is_none_or(|target| target.account_id == account_id)
            && lock(&self.account_handoffs)
                .get(&old)
                .is_some_and(|h| h.account_id == account_id && h.to.is_none() && h.error.is_none())
    }

    fn recover_account_work(&self, home: &Path) {
        if self
            .account_recovered
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        // A crash between Spawned and the durable handoff must not leave a second agent
        // consuming the selected account while a retry starts another replacement.
        let recovery = self.recover_prepared_account();
        let saved: Vec<_> = lock(&self.account_handoffs).values().cloned().collect();
        if saved.is_empty() {
            return;
        }
        let ids_durable = lock(&self.ids).ensure_ready();
        if self.holder.is_some() && ids_durable {
            let mut candidates = std::collections::BTreeSet::new();
            let mut completed_targets = std::collections::BTreeSet::new();
            for handoff in &saved {
                candidates.insert((handoff.from, false));
                match handoff.outcome() {
                    HandoffOutcome::RetainedReplacement {
                        replacement: Some(rep),
                        ..
                    } => {
                        candidates.insert((rep, true));
                    }
                    HandoffOutcome::Completed { replacement } => {
                        completed_targets.insert(replacement);
                    }
                    _ => {}
                }
            }
            let mut ended = std::collections::BTreeSet::new();
            for (id, is_rep) in candidates {
                let busy = is_rep && lock(&self.account_replacements).contains(&id);
                if !busy && !recovery.blocks(id) && self.account_original_ended(id) {
                    ended.insert(id);
                }
            }
            let closed_targets: std::collections::BTreeSet<_> = completed_targets
                .into_iter()
                .filter(|&id| !recovery.blocks(id) && self.is_closed(id))
                .collect();
            let mut handoffs = lock(&self.account_handoffs);
            handoffs.prune_dead(|id| ended.contains(&id));
            if !closed_targets.is_empty() {
                handoffs.prune_closed_completed(
                    |id| ended.contains(&id),
                    |id| closed_targets.contains(&id),
                );
            }
        }
        let state_dir = self.state_dir();
        let snapshot = accounts::refresh_accounts(home, state_dir.as_deref());
        let peer = Peer {
            pid: None,
            scope: Scope::Full,
        };
        for mut handoff in saved {
            if !lock(&self.account_handoffs).contains_key(&handoff.from) {
                continue;
            }
            let (old_live, new_live) = {
                let state = lock(&self.state);
                let live = |id: &SessionId| {
                    state.sessions.contains_key(id)
                        && !state.exited.contains_key(id)
                        && !state.closing.contains(id)
                };
                (live(&handoff.from), handoff.to.is_some_and(|id| live(&id)))
            };
            if !old_live {
                if matches!(
                    handoff.outcome(),
                    HandoffOutcome::Pending | HandoffOutcome::RetryableFailure { .. }
                ) && ids_durable
                    && !recovery.blocks(handoff.from)
                {
                    lock(&self.account_handoffs).remove(&handoff.from);
                } else if handoff.to.is_none() && handoff.error.is_none() {
                    handoff.error =
                        Some("Original session has ended; automatic resume cancelled".into());
                    lock(&self.account_handoffs).insert(handoff.from, handoff);
                }
                continue;
            }
            if handoff.error.is_some() {
                if matches!(handoff.outcome(), HandoffOutcome::RetryableFailure { .. })
                    && ids_durable
                    && self.live_agent_for_switch_in(handoff.from, home).is_none()
                {
                    lock(&self.account_handoffs).remove(&handoff.from);
                }
                continue;
            }
            if let Some(new) = handoff.to {
                let unlink_journal = if new_live {
                    lock(&self.account_replacements).insert(new);
                    let close_err = if self.account_original_ended(handoff.from) {
                        None
                    } else {
                        self.close(&peer, handoff.from).err()
                    };
                    let unlink = if let Some(error) = close_err {
                        let stopped = self.stop_account_replacement(new);
                        handoff.to = None;
                        handoff.error = Some(format!(
                            "Could not retire original session ({error}); original session preserved"
                        ));
                        stopped
                    } else {
                        let deadline = Instant::now() + Duration::from_secs(7);
                        while !self.account_original_ended(handoff.from)
                            && Instant::now() < deadline
                        {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        if !self.account_original_ended(handoff.from) {
                            handoff = SessionHandoff::retained(
                                handoff.from,
                                new,
                                handoff.account_id.clone(),
                                RetainedReason::OriginalExitUnconfirmed,
                            );
                        }
                        true
                    };
                    lock(&self.account_handoffs).insert(handoff.from, handoff.clone());
                    lock(&self.account_replacements).remove(&new);
                    unlink
                } else {
                    handoff.to = None;
                    handoff.error = Some(
                        "Replacement session is unavailable; original session preserved".into(),
                    );
                    let stopped = self.stop_account_replacement(new);
                    lock(&self.account_handoffs).insert(handoff.from, handoff.clone());
                    stopped
                };
                if unlink_journal
                    && self.save_account_handoffs().is_ok()
                    && let Some(dir) = self.dir.as_deref()
                {
                    std::fs::remove_file(replacement_journal(dir, new)).ok();
                }
            } else if recovery.blocks(handoff.from) {
                handoff.error =
                    Some("Unconfirmed replacement recovery is pending; retry withheld".into());
                lock(&self.account_handoffs).insert(handoff.from, handoff);
            } else if let Some(account) = snapshot
                .accounts
                .iter()
                .find(|a| a.id == handoff.account_id)
            {
                lock(&self.account_work.pending)
                    .entry(SwitchScope::Session(handoff.from, account.provider))
                    .or_insert_with(|| SwitchTarget::new(account.id.clone(), true, false));
            } else {
                handoff.error =
                    Some("Selected account is unavailable; original session preserved".into());
                lock(&self.account_handoffs).insert(handoff.from, handoff);
            }
        }
        self.save_account_handoffs().ok();
    }

    fn recover_prepared_account(&self) -> RecoveryFence {
        let mut fence = RecoveryFence::default();
        let Some(dir) = self.dir.as_deref() else {
            return fence;
        };
        let paths = match prepared_paths(dir) {
            Ok(paths) => paths,
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "replacement inventory is incomplete; retries withheld");
                fence.unidentified = true;
                return fence;
            }
        };
        for path in paths {
            match read_prepared(&path) {
                Ok(None) => {}
                Ok(Some(prepared)) => {
                    if !self.recover_prepared_record(&path, &prepared) {
                        fence.sessions.extend([prepared.from, prepared.to]);
                    }
                }
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), "replacement journal is unreadable; retries withheld");
                    fence.unidentified = true;
                }
            }
        }
        fence
    }

    fn ensure_no_unresolved_account_replacement(&self, session: SessionId) -> Result<(), Failure> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok(());
        };
        let paths = prepared_paths(dir).map_err(|_| Failure::BadRequest)?;
        for path in paths {
            if let Some(prepared) = read_prepared(&path).map_err(|_| Failure::BadRequest)?
                && (prepared.from == session || prepared.to == session)
            {
                return Err(Failure::BadRequest);
            }
        }
        Ok(())
    }

    fn recover_prepared_record(&self, path: &Path, prepared: &Prepared) -> bool {
        // Only a complete holder inventory makes absence authoritative on recovery.
        if self.holder.is_none() {
            return false;
        }
        let committed = lock(&self.account_handoffs)
            .get(&prepared.from)
            .is_some_and(|h| h.to == Some(prepared.to));
        let (Ok(source), Ok(target)) = (
            self.agents.stored(prepared.from),
            self.agents.stored(prepared.to),
        ) else {
            return false;
        };
        if self.account_original_ended(prepared.to) {
            return std::fs::remove_file(path).is_ok();
        }
        if committed {
            return self.account_original_ended(prepared.from)
                && std::fs::remove_file(path).is_ok();
        }
        let owned = target.is_some_and(|a| {
            a.account.is_some_and(|a| a.id == prepared.account_id)
                && source.as_ref().is_some_and(|s| {
                    s.profile == a.profile
                        && (s.session_id.is_none() || s.session_id == a.session_id)
                })
        });
        if !owned {
            return false;
        }
        if self.account_original_ended(prepared.from) {
            // Retain the only remaining PTY. Persist the decision before removing evidence.
            lock(&self.account_handoffs).insert(
                prepared.from,
                SessionHandoff::retained(
                    prepared.from,
                    prepared.to,
                    prepared.account_id.clone(),
                    RetainedReason::OriginalEndedDuringRecovery,
                ),
            );
            return self.save_account_handoffs().is_ok() && std::fs::remove_file(path).is_ok();
        }
        if lock(&self.state).closing.contains(&prepared.from) {
            return false;
        }
        // Done acknowledges Terminate; it does not prove that Exited was observed.
        self.stop_account_replacement(prepared.to) && std::fs::remove_file(path).is_ok()
    }

    fn stop_account_replacement(&self, session: SessionId) -> bool {
        let (in_sessions, closing) = {
            let state = lock(&self.state);
            (
                state.sessions.contains_key(&session),
                state.closing.contains(&session),
            )
        };
        if !in_sessions {
            return self.account_original_ended(session);
        }
        if !closing
            && self
                .close(
                    &Peer {
                        pid: None,
                        scope: Scope::Full,
                    },
                    session,
                )
                .is_err()
        {
            return self.account_original_ended(session);
        }
        let deadline = Instant::now() + Duration::from_secs(7);
        while !self.account_original_ended(session) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.account_original_ended(session)
    }

    fn account_original_ended(&self, session: SessionId) -> bool {
        let state = lock(&self.state);
        state.exited.contains_key(&session)
            || (!state.sessions.contains_key(&session)
                && !state.unregistered_kept.contains(&session))
    }

    fn transfer_account_selection(
        &self,
        old: SessionId,
        new: SessionId,
        provider: ProviderKind,
        current_account: &str,
        snapshot: impl FnOnce() -> AccountsSnapshot,
    ) -> Result<(), Failure> {
        let old_scope = SwitchScope::Session(old, provider);
        let new_scope = SwitchScope::Session(new, provider);
        let provider_scope = SwitchScope::Provider(provider);
        {
            let mut pending = lock(&self.account_work.pending);
            if pending.contains_key(&new_scope) {
                pending.remove(&old_scope);
                return Ok(());
            }
            if !pending.contains_key(&old_scope) && !pending.contains_key(&provider_scope) {
                return Ok(());
            }
        }
        // Account discovery may perform CLI IO. Refresh before the atomic recheck and
        // transfer; requests arriving during discovery take precedence below.
        let snapshot = snapshot();
        let (old_target, target) = {
            let mut pending = lock(&self.account_work.pending);
            let old_target = pending.remove(&old_scope);
            if pending.contains_key(&new_scope) {
                return Ok(());
            }
            let target = old_target
                .as_ref()
                .or_else(|| pending.get(&provider_scope))
                .map(|target| target.account_id.clone());
            (old_target, target)
        };
        if let Some(target) = target.filter(|target| target != current_account) {
            let result = self.queue_session_account_switch_unlocked(
                new,
                provider,
                &target,
                &snapshot,
                &accounts::default_home(),
                old_target.as_ref().is_some_and(|t| t.interrupt_busy),
            );
            if result.is_err()
                && let Some(old_target) = old_target
            {
                lock(&self.account_work.pending)
                    .entry(old_scope)
                    .or_insert(old_target);
            }
            return result;
        }
        Ok(())
    }

    #[cfg(all(test, unix))]
    fn handoff_account(
        self: &std::sync::Arc<Self>,
        peer: &Peer,
        old: SessionId,
        provider: ProviderKind,
        account_id: &str,
        interrupt_busy: bool,
        home: &Path,
    ) -> Result<SessionId, Failure> {
        let cancel_epoch = self.account_work.cancel_epoch(old);
        self.handoff_account_for_epoch(
            peer,
            old,
            provider,
            account_id,
            interrupt_busy,
            cancel_epoch,
            home,
        )
        .map_err(|err| match err {
            HandoffError::Busy(_) => Failure::Os(libc::EBUSY),
            HandoffError::Failure(failure) => failure,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "account handoff execution context"
    )]
    fn handoff_account_for_epoch(
        self: &std::sync::Arc<Self>,
        peer: &Peer,
        old: SessionId,
        provider: ProviderKind,
        account_id: &str,
        interrupt_busy: bool,
        cancel_epoch: u64,
        home: &Path,
    ) -> Result<SessionId, HandoffError> {
        let _claim = self.claim_resume(old).ok_or(Failure::BadRequest)?;
        self.ensure_no_unresolved_account_replacement(old)?;
        if !self.account_selection_current_for_epoch(
            old,
            provider,
            account_id,
            cancel_epoch,
            &lock(&self.account_work.pending),
        ) {
            return Err(Failure::BadRequest.into());
        }
        if !interrupt_busy && self.account_switch_busy(old) {
            return Err(HandoffError::Busy(BusyStage::AgentBusy));
        }
        let holder = self.holder.as_ref().ok_or(Failure::NoHolder)?;
        let mut stored = self
            .live_agent_for_switch_in(old, home)
            .ok_or(Failure::UnknownAgent)?;
        if self.switch_provider(&stored) != Some(provider) {
            tracing::warn!(
                session = old.0,
                stage = "provider_recheck",
                "account handoff rejected a changed provider"
            );
            return Err(Failure::BadRequest.into());
        }
        if stored.permission == krill_proto::agent::Permission::Manual
            && self.live_agent_has_yolo_args(old, &stored.profile)
        {
            stored.permission = krill_proto::agent::Permission::Yolo;
        }
        let state_dir = self.state_dir();
        let snapshot = accounts::refresh_accounts(home, state_dir.as_deref());
        let target = snapshot
            .accounts
            .iter()
            .find(|a| a.id == account_id && a.provider == provider)
            .ok_or(Failure::BadRequest)?;
        let mut connection = snapshot.connection_for(account_id);
        let login_deadline = Instant::now() + Duration::from_secs(6);
        while connection == ConnectionStatus::Checking && Instant::now() < login_deadline {
            std::thread::sleep(Duration::from_millis(50));
            connection =
                accounts::refresh_accounts(home, state_dir.as_deref()).connection_for(account_id);
        }
        if snapshot.connections.supported
            && matches!(
                connection,
                ConnectionStatus::NeedsLogin
                    | ConnectionStatus::CheckFailed
                    | ConnectionStatus::Checking
            )
        {
            return Err(Failure::Denied.into());
        }
        let agents = self.agents.agents().map_err(|_| Failure::UnknownAgent)?;
        let (canonical, profile) = agents
            .resolve(&stored.profile)
            .ok_or(Failure::UnknownAgent)?;
        if !target.host_default && !Path::new(&target.profile_dir).is_dir() {
            return Err(Failure::BadRequest.into());
        }
        let is_native_agy =
            provider == ProviderKind::Antigravity && transcript::is_host_agy_target(home, target);
        let account = Some(crate::agent::control::LaunchAccount {
            id: target.id.clone(),
            env_key: provider.env_var().into(),
            dir: if target.host_default || is_native_agy {
                String::new()
            } else {
                target.profile_dir.clone()
            },
        });
        let (cwd, size, old_pid, old_fg): (
            Vec<u8>,
            krill_proto::holder::WinSize,
            u32,
            Option<u32>,
        ) = {
            let state = lock(&self.state);
            if state.exited.contains_key(&old) {
                return Err(Failure::NoSession.into());
            }
            let entry = state.sessions.get(&old).ok_or(Failure::NoSession)?;
            let cwd = if stored.cwd.is_empty() {
                entry.cwd.as_os_str().as_bytes().to_vec()
            } else {
                stored.cwd.clone()
            };
            (
                cwd,
                entry.session.tap().size().unwrap_or(super::FALLBACK_SIZE),
                entry.pid,
                entry.session.tap().foreground(),
            )
        };
        // Initial hooks can arrive while login validation or a first prompt is running.
        // Recover from the exact file held by this pane when hook trust was missing.
        let mut claude_homes: Vec<_> = snapshot
            .accounts
            .iter()
            .filter(|a| a.provider == ProviderKind::Claude)
            .map(|a| std::path::PathBuf::from(&a.profile_dir))
            .collect();
        claude_homes.push(accounts::host_default_dir(home, ProviderKind::Claude));
        if let Some(account) = stored.account.as_ref().filter(|a| !a.dir.is_empty()) {
            claude_homes.push(std::path::PathBuf::from(&account.dir));
        }
        claude_homes.sort();
        claude_homes.dedup();
        let binding_deadline = Instant::now() + Duration::from_secs(2);
        let mut transcript_home = None;
        loop {
            if let Some(current) = self.agents.stored(old).map_err(|e| super::os(&e))? {
                let permission = stored.permission;
                stored = current;
                if permission == krill_proto::agent::Permission::Yolo {
                    stored.permission = permission;
                }
            }
            // DAEMON-4: CWD/recency fallback bindings are valid for chat display and normal
            // resumes, but must NEVER become authority to retire a live conversation on switch.
            if self
                .agents
                .is_fallback_binding(old, stored.session_id.as_deref())
            {
                stored.session_id = None;
                stored.transcript_path = None;
            }
            let (raw_fg, exited) = {
                let state = lock(&self.state);
                let exited = state.exited.contains_key(&old);
                let fg = state
                    .sessions
                    .get(&old)
                    .and_then(|e| e.session.tap().foreground());
                (fg, exited)
            };
            let foreground = effective_foreground_pid(old_pid, raw_fg.or(old_fg), exited);
            let expected = stored
                .session_id
                .as_deref()
                .filter(|id| crate::agent::control::valid_session_id(id));
            let mut observed = match expected {
                Some(expected_id) => {
                    identity::discover_preferring(provider, old_pid, foreground, expected_id)
                }
                None => identity::discover(provider, old_pid, foreground),
            }
            .map_err(|e| prepare_failure(old, "process_identity", &e))?;
            if observed.is_none() && provider == ProviderKind::Claude {
                observed = identity::discover_claude_with(
                    &claude_homes,
                    old_pid,
                    foreground,
                    expected.map_or(identity::ExpectedId::Any, identity::ExpectedId::Prefer),
                )
                .map_err(|e| prepare_failure(old, "process_identity", &e))?;
            }
            if observed.is_none()
                && provider == ProviderKind::Antigravity
                && let Some((home, id, path)) =
                    crate::agent_history::vault::discover_live_agy_identity(old_pid, foreground)
                        .or_else(|| crate::agent_history::vault::cached_live_agy_identity(old))
            {
                observed = Some(identity::Identity { id, path, home });
            }
            if observed.is_none()
                && stored.session_id.is_none()
                && provider == ProviderKind::Claude
                && let Some(sid) = state_dir
                    .as_deref()
                    .and_then(|d| crate::agent::claude::session_id(d, old))
            {
                stored.session_id = Some(sid);
            }
            if let Some(found) = observed {
                let found = if let Some(acc) = stored.account.as_ref() {
                    let preferred = if acc.dir.is_empty() {
                        accounts::host_default_dir(home, provider)
                    } else {
                        std::path::PathBuf::from(&acc.dir)
                    };
                    found.reconcile_hardlink_home(provider, &preferred)
                } else {
                    found
                };
                // Old versions could persist a display-only cwd guess. A live process
                // observation must agree even when a record already contains an ID.
                if (stored.session_id.is_some() || stored.transcript_path.is_some())
                    && transcript::session_id(provider, &stored)
                        .map_err(|e| prepare_failure(old, "process_identity", &e))?
                        != found.id
                {
                    return Err(Failure::Os(libc::EILSEQ).into());
                }
                stored.session_id = Some(found.id);
                stored.transcript_path = found.path.to_str().map(str::to_owned);
                transcript_home = Some(found.home);
                break;
            }
            if stored.session_id.is_some() || stored.transcript_path.is_some() {
                break;
            }
            if self.account_original_ended(old) {
                return Err(Failure::NoSession.into());
            }
            if Instant::now() >= binding_deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // A project path never identifies a conversation. Only launch/resume/hooks or
        // files held by this process can supply the identity used for retirement.
        let session_id = transcript::session_id(provider, &stored)
            .map_err(|error| prepare_failure(old, "transcript_preparation", &error))?;
        stored.session_id = Some(session_id.clone());
        let bound_path = stored.transcript_path.clone();
        stored = self
            .agents
            .bind_switch_identity(old, &stored)
            .map_err(|e| prepare_failure(old, "identity_binding", &e))?;
        let source = transcript_home.map_or_else(
            || self.running_account_for_stored(home, provider, Some(profile), &stored),
            |home| crate::agent::control::LaunchAccount {
                id: String::new(),
                env_key: provider.env_var().into(),
                dir: home.to_string_lossy().into_owned(),
            },
        );
        if !target.host_default && matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
            // Establish a new profile's shared history before bridging a file would
            // create a private history directory and force a later migration.
            crate::usage::provision::provision_if_enabled(
                home,
                state_dir.as_deref(),
                provider,
                &target.profile_dir,
            );
        }
        let prepared_transcript = transcript::prepare_bound(
            provider,
            home,
            state_dir.as_deref(),
            &source,
            target,
            &session_id,
            &cwd,
            bound_path.as_deref(),
        )
        .map_err(|error| prepare_handoff_error(old, "transcript_preparation", &error))?;
        // Native Antigravity shares one OS credential slot across the host. Serialize slot
        // selection + replacement spawn + startup confirmation so parallel workers never race.
        let agy_slot = is_native_agy.then(|| lock(&self.agy_handoff_lock));
        if !self.account_selection_current_for_epoch(
            old,
            provider,
            account_id,
            cancel_epoch,
            &lock(&self.account_work.pending),
        ) {
            return Err(Failure::BadRequest.into());
        }
        if is_native_agy
            && accounts::agy_native::vault_has_account(home, state_dir.as_deref(), &target.id)
        {
            accounts::agy_native::prepare_antigravity_account_for_handoff(
                home,
                state_dir.as_deref(),
                &target.id,
            )
            .map_err(|_| {
                tracing::warn!(
                    original = old.0,
                    provider = provider.as_str(),
                    "native Antigravity credential switch failed during handoff"
                );
                Failure::Denied
            })?;
        }
        let new = self
            .reserve_session_id(Some(old))
            .map_err(|error| super::os(&error))?;
        lock(&self.account_replacements).insert(new);
        *lock(&self.account_active_handoffs).entry(old).or_insert(0) += 1;
        let mut replacement = Replacement {
            registry: self,
            original: old,
            session: new,
            spawned: false,
            disposition: ReplacementDisposition::Unresolved,
            bot_grant_token: None,
        };
        self.agents.watch_account_resume(new);
        let cwd_path = Path::new(std::ffi::OsStr::from_bytes(&cwd));
        let bot_launch = if let Some(bots) = self.bots_if_configured() {
            bots.ensure_runtime_rehydrated(self);
            bots.prepare_account_switch_launch(old, new, cwd_path)
                .map_err(|err| {
                    prepare_failure(old, "bot_launch_preparation", &std::io::Error::other(err))
                })?
        } else {
            None
        };
        let mut effective_profile = profile.clone();
        if let Some(ref bl) = bot_launch {
            replacement.bot_grant_token.clone_from(&bl.grant_token);
            let mut overrides = krill_proto::agent::LaunchOverrides {
                model: bl.model.clone(),
                effort: bl.effort.clone(),
            };
            if canonical == "agy"
                && let Some(ref m) = overrides.model
                && let Some((family, eff)) =
                    crate::mobile::fold_agy_model_selection(None, m, overrides.effort.as_deref())
            {
                overrides.model = Some(family);
                overrides.effort = Some(eff);
            }
            if !overrides.is_empty() {
                krill_proto::agent::apply_launch_overrides(
                    canonical,
                    &mut effective_profile,
                    &overrides,
                )
                .map_err(|err| {
                    prepare_failure(old, "bot_launch_overrides", &std::io::Error::other(err))
                })?;
            }
        }
        let effective_instructions = bot_launch
            .as_ref()
            .map(|b| b.instructions.as_str())
            .or(stored.bot_instructions.as_deref());
        #[cfg(windows)]
        let codex_resume = (provider == ProviderKind::Codex)
            .then(|| {
                prepared_transcript
                    .path()
                    .and_then(|p| identity::CodexResume::new(p).ok())
            })
            .flatten();
        let effective_permission = bot_launch
            .as_ref()
            .map_or(stored.permission, |bl| bl.permission_mode);
        let (mut launch, sid, applied) = crate::agent::resume_in_with_bot_mcp(
            &effective_profile,
            effective_permission,
            new,
            state_dir.as_deref(),
            Some(&session_id),
            account.as_ref(),
            Some(cwd_path),
            bot_launch.as_ref().map(|b| &b.mcp_cfg),
            effective_instructions,
        )
        .map_err(|e| prepare_failure(old, "resume_launch", &e))?;
        if applied.as_ref().is_none_or(|a| a.id != account_id) {
            self.discard_settings(new);
            return Err(Failure::Denied.into());
        }
        if let Some(ref bl) = bot_launch {
            for (k, v) in &bl.extra_env {
                launch.env.retain(|(ek, _)| ek != k);
                launch.env.push((k.clone(), v.clone()));
            }
        }
        let is_bot_home = bot_launch
            .as_ref()
            .and_then(|bl| bl.mcp_cfg.bot_home.as_deref())
            .is_some_and(|h| crate::agent::same_workspace_dir(cwd_path, h));
        crate::agent::pre_trust_workspace_with_state(
            &effective_profile,
            &cwd,
            applied.as_ref(),
            state_dir.as_deref(),
            is_bot_home,
        );
        if let Some(bot_home) = bot_launch
            .as_ref()
            .and_then(|bl| bl.mcp_cfg.bot_home.as_deref())
            && !is_bot_home
        {
            use krill_proto::os::ffi::OsStrExt as _;
            crate::agent::pre_trust_workspace_with_state(
                &effective_profile,
                bot_home.as_os_str().as_bytes(),
                applied.as_ref(),
                state_dir.as_deref(),
                true,
            );
        }
        self.agents
            .remember_session(
                new,
                &AgentLaunch {
                    profile: canonical.into(),
                    permission: effective_permission,
                },
                sid,
                cwd.clone(),
                applied,
            )
            .and_then(|()| {
                if let Some(text) = effective_instructions.filter(|t| {
                    !t.trim().is_empty() && crate::agent::takes_bot_instructions(&effective_profile)
                }) {
                    self.agents.remember_bot_instructions(new, text)
                } else {
                    Ok(())
                }
            })
            .map_err(|e| prepare_failure(old, "replacement_identity", &e))?;
        if let Some(dir) = self.dir.as_deref() {
            let raw = serde_json::to_vec(&Prepared {
                from: old,
                to: new,
                account_id: account_id.into(),
            })
            .map_err(|_| Failure::BadRequest)?;
            accounts::write_atomic_0600(&replacement_journal(dir, new), &raw)
                .map_err(|e| prepare_failure(old, "replacement_journal", &e))?;
        }
        let (new, _) = match self.spawn_holder_outcome(
            holder,
            new,
            launch.argv,
            launch.env,
            cwd,
            size.cols,
            size.rows,
        ) {
            Ok(spawned) => {
                replacement.mark_spawned();
                spawned
            }
            Err((error, not_spawned)) => {
                if not_spawned {
                    replacement.mark_not_spawned();
                }
                return Err(error.into());
            }
        };
        let (tap, new_pid) = {
            let state = lock(&self.state);
            let entry = state.sessions.get(&new).ok_or(Failure::NoSession)?;
            (entry.session.tap(), entry.pid)
        };
        let target_home = if target.host_default {
            accounts::host_default_dir(home, provider)
        } else {
            std::path::PathBuf::from(&target.profile_dir)
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ready = false;
        let mut confirmed_at = None;
        let mut next_identity_probe = Instant::now();
        while Instant::now() < deadline {
            if !self.account_selection_current_for_epoch(
                old,
                provider,
                &target.id,
                cancel_epoch,
                &lock(&self.account_work.pending),
            ) {
                break;
            }
            if lock(&self.state).exited.contains_key(&new) || tap.pulse().closed {
                return Err(Failure::BadRequest.into());
            }
            if !self.agents.account_resume_observed(new, &session_id)
                && Instant::now() >= next_identity_probe
            {
                next_identity_probe = Instant::now() + Duration::from_millis(200);
                let new_fg = effective_foreground_pid(new_pid, tap.foreground(), false);
                let observed = resume_identity(|| {
                    let observed =
                        identity::discover_resumed(provider, new_pid, new_fg, &session_id)?;
                    #[cfg(windows)]
                    let observed = if observed.is_none() {
                        match &codex_resume {
                            Some(watch) => watch.observe(new_pid, new_fg)?,
                            None => observed,
                        }
                    } else {
                        observed
                    };
                    if observed.is_none() && provider == ProviderKind::Claude {
                        identity::discover_claude_with(
                            &claude_homes,
                            new_pid,
                            new_fg,
                            identity::ExpectedId::Exact(&session_id),
                        )
                    } else {
                        Ok(observed)
                    }
                })
                .map_err(|e| prepare_failure(old, "resume_identity", &e))?;
                let observed = observed
                    .filter(|found| {
                        if provider != ProviderKind::Antigravity {
                            return true;
                        }
                        let host_expected =
                            accounts::host_default_dir(home, ProviderKind::Antigravity);
                        let expected = if is_native_agy {
                            host_expected.clone()
                        } else {
                            Path::new(&target.profile_dir).join(".gemini/antigravity-cli")
                        };
                        let actual = found.home.canonicalize().ok();
                        actual
                            .as_ref()
                            .zip(expected.canonicalize().ok().as_ref())
                            .is_some_and(|(a, b)| a == b)
                            || actual
                                .as_ref()
                                .zip(host_expected.canonicalize().ok().as_ref())
                                .is_some_and(|(a, b)| a == b)
                    })
                    .map(|found| {
                        let found = found.reconcile_hardlink_home(provider, &target_home);
                        (found.id, Some(found.path))
                    });
                if let Some((sid, path)) = observed
                    && sid == session_id
                {
                    self.agents
                        .bind_discovered_session(new, &sid, path.as_deref());
                    self.agents.observe_account_resume(new, &session_id);
                }
            }
            // Like Orca, swap as soon as the resumed agent is up. Codex cannot open the rollout
            // while the original holds its writer lock and Claude may skip its hook, so identity
            // binds but never gates. The short preflight still catches immediate exits.
            if tap.pulse().end > 0 {
                if confirmed_at.get_or_insert_with(Instant::now).elapsed()
                    >= Duration::from_millis(150)
                {
                    ready = true;
                    break;
                }
            } else {
                confirmed_at = None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(agy_slot);
        if !ready {
            tracing::warn!(
                original = old.0,
                replacement = new.0,
                provider = provider.as_str(),
                identity_confirmed = self.agents.account_resume_observed(new, &session_id),
                output_observed = tap.pulse().end > 0,
                stage = "resume_confirmation",
                "account handoff timed out before the replacement started"
            );
            return Err(Failure::Os(libc::ETIMEDOUT).into());
        }
        // Serialize the final commit with a later user selection. A -> B -> C must never
        // strand this pane on B or erase the A -> B handoff.
        // Hooks take these locks in the same order. Freeze the verified identity
        // before releasing hook_commit, then let the holder's exit observer run.
        let hook_commit = lock(&self.hook_commit);
        let pending = lock(&self.account_work.pending);
        if !self.account_selection_current_for_epoch(
            old,
            provider,
            account_id,
            cancel_epoch,
            &pending,
        ) {
            return Err(Failure::BadRequest.into());
        }
        if !interrupt_busy && self.account_switch_busy(old) {
            return Err(HandoffError::Busy(BusyStage::AgentBusy));
        }
        prepared_transcript
            .verify()
            .map_err(|error| prepare_handoff_error(old, "transcript_preparation", &error))?;
        for session in [old, new] {
            let current = self
                .agents
                .stored(session)
                .map_err(|e| super::os(&e))?
                .ok_or(Failure::Os(libc::EILSEQ))?;
            if self.switch_provider(&current) != Some(provider) {
                tracing::warn!(
                    session = session.0,
                    stage = "provider_recheck",
                    "account handoff rejected a changed provider"
                );
                return Err(Failure::BadRequest.into());
            }
            if transcript::session_id(provider, &current)
                .map_err(|e| prepare_failure(old, "conversation_recheck", &e))?
                != session_id
            {
                return Err(Failure::Os(libc::EILSEQ).into());
            }
        }
        // Persist the recovery alias before retirement; snapshots hide it while the guard lives.
        if let Err(error) = self.commit_account_handoff(
            SessionHandoff {
                from: old,
                to: Some(new),
                account_id: account_id.into(),
                error: None,
            },
            |handoffs| self.write_account_handoffs(handoffs),
        ) {
            return Err(super::os(&error).into());
        }
        let (old_had_clients, old_showed_agy_interrupted) = {
            let state = lock(&self.state);
            state.sessions.get(&old).map_or((false, false), |entry| {
                let old_tap = entry.session.tap();
                let had_clients = old_tap.has_clients();
                let agy_interrupted = provider == ProviderKind::Antigravity
                    && old_tap
                        .screen_text_and_modes()
                        .0
                        .contains(auto_continue::AGY_INTERRUPTED_MARKER);
                (had_clients, agy_interrupted)
            })
        };
        let was_working = self.status.get(old).state == krill_proto::control::AgentState::Working;
        let _retiring_binding = self.agents.retire_account_binding(old);
        drop(pending);
        drop(hook_commit);
        // DAEMON-3: Carry over daemon-managed bot chat log across account-switch replacement.
        if let Some(dir) = self.state_dir() {
            crate::bots::chat_log::inherit_log(&dir, old, new).ok();
        }
        // Transfer bot ownership before retiring `old` so `registry.remove(old)` never drops
        // the bot's runtime binding, active group turn, or cron entry.
        let new_bot_token = replacement.bot_grant_token.take();
        let rebound_bot = self.bots_if_configured().and_then(|bots| {
            bots.ensure_runtime_rehydrated(self);
            bots.rebind_session(self, old, new, new_pid, new_bot_token.clone(), true)
        });
        if !self.account_original_ended(old)
            && let Err(error) = self.close(peer, old)
        {
            if let (Some(bots), Some(rebound)) = (self.bots_if_configured(), rebound_bot) {
                bots.rebind_session(self, new, old, old_pid, rebound.previous_token, false);
                bots.revoke_launch_token(new_bot_token.as_ref());
            }
            // Do not leave two live agents consuming different accounts after a failed termination.
            // `Replacement::drop` stops `new` (or retains it if `old` just exited) and unlinks
            // the journal once `new` is confirmed ended.
            lock(&self.account_handoffs).insert(
                old,
                SessionHandoff {
                    from: old,
                    to: None,
                    account_id: account_id.into(),
                    error: Some(error.to_string()),
                },
            );
            self.save_account_handoffs().ok();
            return Err(error.into());
        }
        // Holder Done acknowledges the teardown request, not process exit.
        let deadline = Instant::now() + Duration::from_secs(7);
        while !self.account_original_ended(old) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !self.account_original_ended(old) {
            if let (Some(bots), Some(rebound)) = (self.bots_if_configured(), rebound_bot) {
                bots.revoke_launch_token(rebound.previous_token.as_ref());
            }
            lock(&self.account_handoffs).insert(
                old,
                SessionHandoff::retained(
                    old,
                    new,
                    account_id,
                    RetainedReason::OriginalExitUnconfirmed,
                ),
            );
            let persisted = self.save_account_handoffs().is_ok();
            replacement.mark_retained(persisted);
            self.agents.finish_account_resume(new);
            return Err(Failure::Os(libc::ETIMEDOUT).into());
        }
        if let (Some(bots), Some(rebound)) = (self.bots_if_configured(), rebound_bot) {
            bots.revoke_launch_token(rebound.previous_token.as_ref());
        }
        replacement.mark_committed();
        let mut baseline_input_ns = 0_u64;
        if provider == ProviderKind::Codex {
            // Codex prints before it tries the writer lock, so this prompt can follow retirement
            // and no pre-retirement check can see it. Held input stays withheld until the guard
            // drops: it must not reach this prompt, where f forks and q exits.
            let mut retried = false;
            let mut deadline = Instant::now() + CODEX_LOCK_PROMPT_SETTLE;
            let took_over = loop {
                let new_fg =
                    effective_foreground_pid(new_pid, tap.foreground(), tap.pulse().closed);
                let observed = resume_identity(|| {
                    identity::discover_resumed(provider, new_pid, new_fg, &session_id)
                });
                #[cfg(windows)]
                let observed = match (observed, &codex_resume) {
                    (Ok(None), Some(watch)) => watch.observe(new_pid, new_fg),
                    (observed, _) => observed,
                };
                if let Ok(Some(found)) = observed
                    && found.id == session_id
                {
                    let found = found.reconcile_hardlink_home(provider, &target_home);
                    self.agents
                        .bind_discovered_session(new, &found.id, Some(&found.path));
                    self.agents.observe_account_resume(new, &session_id);
                    break true;
                }
                if !retried && tap.screen_text_and_modes().0.contains(CODEX_WRITER_LOCKED) {
                    match tap.write_input_if_untouched(b"r", 0) {
                        Ok(Some(stamp)) => baseline_input_ns = stamp,
                        Ok(None) => {
                            tap.write_input(b"r", None).ok();
                        }
                        Err(_) => {}
                    }
                    retried = true;
                    deadline = Instant::now() + Duration::from_secs(15);
                }
                if Instant::now() >= deadline || tap.pulse().closed {
                    break !retried;
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            if !took_over {
                tracing::warn!(
                    original = old.0,
                    replacement = new.0,
                    "codex replacement did not reopen the conversation after the original released it"
                );
            }
        }
        let was_rate_limited = self.agents.take_rate_limited(old);
        let continue_mode = if was_rate_limited || was_working {
            Some(auto_continue::ContinueMode::Always)
        } else if provider == ProviderKind::Antigravity
            && interrupt_busy
            && !old_showed_agy_interrupted
        {
            Some(auto_continue::ContinueMode::IfAgyInterrupted)
        } else {
            None
        };
        drop(replacement);
        if let Some(mode) = continue_mode {
            self.spawn_account_continuation(auto_continue::ContinuationPlan {
                old,
                new,
                provider,
                new_pid,
                tap,
                session_id,
                home: home.to_path_buf(),
                claude_homes,
                target: target.clone(),
                baseline_input_ns,
                old_had_clients,
                mode,
            });
        } else {
            self.agents.finish_account_resume(new);
        }
        // A later selection can arrive while retirement is in progress. The replacement
        // becomes eligible only after its guard is gone, so enqueue that latest selection again.
        self.transfer_account_selection(old, new, provider, account_id, || {
            accounts::refresh_accounts(home, state_dir.as_deref())
        })
        .ok();
        Ok(new)
    }

    fn account_switch_busy(&self, session: SessionId) -> bool {
        use krill_proto::control::AgentState;
        !self.agents.is_rate_limited(session)
            && matches!(
                self.status.get(session).state,
                AgentState::Working | AgentState::Waiting | AgentState::Blocked
            )
    }
}

fn replacement_journal(dir: &Path, session: SessionId) -> std::path::PathBuf {
    dir.join("account-replacements")
        .join(format!("{}.json", session.0))
}

struct Processing<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Processing<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

// Scoped workers borrow the registry and finish before the next batch; no registry lock
// survives CLI IO. A claim_resume guard independently excludes other resume APIs per session.
fn run_bounded<T: Sync>(jobs: &[T], work: impl Fn(&T) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..jobs.len().min(MAX_HANDOFF_WORKERS) {
            let work = &work;
            let next = &next;
            scope.spawn(move || {
                while let Some(job) =
                    jobs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    work(job);
                }
            });
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplacementDisposition {
    Unresolved,
    NotSpawned,
    Retained { persisted: bool },
    Committed,
}

struct Replacement<'a> {
    registry: &'a Registry,
    original: SessionId,
    session: SessionId,
    spawned: bool,
    disposition: ReplacementDisposition,
    bot_grant_token: Option<zeroize::Zeroizing<String>>,
}

impl Replacement<'_> {
    fn mark_spawned(&mut self) {
        self.spawned = true;
    }

    fn mark_not_spawned(&mut self) {
        self.disposition = ReplacementDisposition::NotSpawned;
    }

    fn mark_retained(&mut self, persisted: bool) {
        self.disposition = ReplacementDisposition::Retained { persisted };
    }

    fn mark_committed(&mut self) {
        self.disposition = ReplacementDisposition::Committed;
    }
}

impl Drop for Replacement<'_> {
    fn drop(&mut self) {
        // A committed replacement keeps its resume watch for the continuation gate.
        if self.disposition != ReplacementDisposition::Committed {
            self.registry.agents.finish_account_resume(self.session);
        }
        lock(&self.registry.account_replacements).remove(&self.session);
        let resolved = match self.disposition {
            ReplacementDisposition::NotSpawned => true,
            ReplacementDisposition::Retained { persisted } => persisted,
            ReplacementDisposition::Committed => {
                self.registry.account_original_ended(self.original)
            }
            ReplacementDisposition::Unresolved => {
                // Without a handoff record the switch was cancelled, so the replacement has no claim to stay.
                let only_remaining = self.spawned
                    && self.registry.account_original_ended(self.original)
                    && !self.registry.account_original_ended(self.session)
                    && lock(&self.registry.account_handoffs).contains_key(&self.original);
                if only_remaining {
                    if let Some(bots) = self.registry.bots_if_initialized() {
                        let new_token = self.bot_grant_token.take();
                        let pid = self.registry.session_pid(self.session).unwrap_or(0);
                        if let Some(rebound) = bots.rebind_session(
                            self.registry,
                            self.original,
                            self.session,
                            pid,
                            new_token,
                            true,
                        ) {
                            bots.revoke_launch_token(rebound.previous_token.as_ref());
                        }
                    }
                    let retained = {
                        let mut handoffs = lock(&self.registry.account_handoffs);
                        if let Some(account_id) =
                            handoffs.get(&self.original).map(|h| h.account_id.clone())
                        {
                            handoffs.insert(
                                self.original,
                                SessionHandoff::retained(
                                    self.original,
                                    self.session,
                                    account_id,
                                    RetainedReason::OriginalEnded,
                                ),
                            );
                            true
                        } else {
                            false
                        }
                    };
                    retained && self.registry.save_account_handoffs().is_ok()
                } else {
                    if let Some(token) = self.bot_grant_token.take()
                        && let Some(bots) = self.registry.bots_if_initialized()
                    {
                        bots.revoke_launch_token(Some(&token));
                    }
                    // An unspawned target may be an unknown Spawn outcome. Leave its journal.
                    self.spawned && self.registry.stop_account_replacement(self.session)
                }
            }
        };
        if let Some(token) = self.bot_grant_token.take()
            && let Some(bots) = self.registry.bots_if_initialized()
        {
            bots.revoke_launch_token(Some(&token));
        }
        if resolved && let Some(dir) = self.registry.dir.as_deref() {
            std::fs::remove_file(replacement_journal(dir, self.session)).ok();
        }
        let mut active = lock(&self.registry.account_active_handoffs);
        if let Some(count) = active.get_mut(&self.original) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                active.remove(&self.original);
            }
        }
    }
}

// Process/file discovery races with the resumed CLI creating or rotating its transcript.
// Keep polling within the existing deadline; ambiguous/invalid identities remain fatal.
fn resume_identity(
    discover: impl FnOnce() -> std::io::Result<Option<identity::Identity>>,
) -> std::io::Result<Option<identity::Identity>> {
    match discover() {
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::NotFound
            ) =>
        {
            Ok(None)
        }
        result => result,
    }
}

// Validation errors constructed without an OS errno must retain their meaning on the wire.
fn prepare_failure(original: SessionId, stage: &'static str, error: &std::io::Error) -> Failure {
    use std::io::ErrorKind;
    if stage == "transcript_preparation"
        && matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::NotFound)
    {
        tracing::debug!(
            original = original.0,
            stage,
            kind = ?error.kind(),
            errno = error.raw_os_error(),
            "account handoff preparation deferred until transcript is available"
        );
    } else {
        tracing::warn!(original = original.0, stage, kind = ?error.kind(), errno = error.raw_os_error(), "account handoff preparation failed");
    }
    let code = if error.kind() == ErrorKind::CrossesDevices {
        libc::EXDEV
    } else {
        error.raw_os_error().unwrap_or_else(|| match error.kind() {
            ErrorKind::TimedOut => libc::ETIMEDOUT,
            ErrorKind::NotFound => libc::ENOENT,
            ErrorKind::WouldBlock => libc::EAGAIN,
            ErrorKind::InvalidData | ErrorKind::Unsupported => libc::EILSEQ,
            ErrorKind::InvalidInput => libc::EINVAL,
            ErrorKind::AlreadyExists => libc::EEXIST,
            ErrorKind::FileTooLarge => libc::EFBIG,
            ErrorKind::PermissionDenied => libc::EACCES,
            _ => libc::EIO,
        })
    };
    Failure::Os(code)
}
