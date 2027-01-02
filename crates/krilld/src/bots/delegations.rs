//! Persistent ledger for bot-to-bot delegations (`<bots_root>/delegations.json`, `0o600`).
//!
//! Lazily loaded on first access, symlink-guarded, atomically written, bounded to 500 entries
//! (pruning oldest terminal delegations first), and reconciled against live sessions on boot.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use krill_proto::SessionId;
use krill_proto::bots::{BotDelegation, BotDelegationStatus, BotId};
use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::os::write_atomic_0600;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::bots::secrets::ensure_no_symlink_path;
use crate::session::lock;

const DELEGATIONS_FILE: &str = "delegations.json";
const MAX_PERSISTED_DELEGATIONS: usize = 500;
const MAX_DELEGATIONS_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_LIST_LIMIT: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedDelegation {
    #[serde(flatten)]
    delegation: BotDelegation,
    #[serde(default)]
    target_turn_seq: Option<u64>,
    #[serde(default)]
    completion_callback_sent: bool,
    #[serde(default)]
    needs_you_callback_sent: bool,
}

impl From<BotDelegation> for PersistedDelegation {
    fn from(delegation: BotDelegation) -> Self {
        Self {
            delegation,
            target_turn_seq: None,
            completion_callback_sent: false,
            needs_you_callback_sent: false,
        }
    }
}

/// Thread-safe, lazily loaded delegation store backed by `<bots_root>/delegations.json`.
pub(crate) struct DelegationStore {
    bots_root: PathBuf,
    state: Mutex<Option<Vec<PersistedDelegation>>>,
}

impl DelegationStore {
    #[must_use]
    pub fn new(bots_root: PathBuf) -> Self {
        Self {
            bots_root,
            state: Mutex::new(None),
        }
    }

    pub fn next_id() -> String {
        let mut buf = [0u8; 6];
        SystemRandom::new().fill(&mut buf).ok();
        let mut hex = String::with_capacity(16);
        hex.push_str("dlg-");
        for byte in buf {
            use std::fmt::Write as _;
            write!(hex, "{byte:02x}").ok();
        }
        hex
    }

    fn file_path(&self) -> PathBuf {
        self.bots_root.join(DELEGATIONS_FILE)
    }

    fn ensure_loaded<'a>(
        &self,
        guard: &'a mut Option<Vec<PersistedDelegation>>,
    ) -> io::Result<&'a mut Vec<PersistedDelegation>> {
        if guard.is_none() {
            let loaded = read_delegations_file(&self.bots_root, &self.file_path())?;
            *guard = Some(loaded);
        }
        Ok(guard.get_or_insert_with(Vec::new))
    }

    fn persist(&self, entries: &[PersistedDelegation]) -> io::Result<()> {
        ensure_no_symlink_path(&self.bots_root)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.bots_root)?;
        let path = self.file_path();
        ensure_no_symlink_path(&path)?;
        let mut bytes = serde_json::to_vec_pretty(entries)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        bytes.push(b'\n');
        write_atomic_0600(&path, &bytes)
    }

    pub fn insert(&self, delegation: BotDelegation) -> io::Result<BotDelegation> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        entries.push(PersistedDelegation::from(delegation.clone()));
        prune_delegations(entries, MAX_PERSISTED_DELEGATIONS);
        self.persist(entries)?;
        Ok(delegation)
    }

    pub fn get(&self, delegation_id: &str) -> io::Result<Option<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        Ok(entries
            .iter()
            .find(|e| e.delegation.delegation_id == delegation_id)
            .map(|e| e.delegation.clone()))
    }

    pub fn list(
        &self,
        bot_id: Option<&BotId>,
        active_only: bool,
        limit: Option<u32>,
    ) -> io::Result<Vec<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        let cap = limit
            .map_or(DEFAULT_LIST_LIMIT, |n| {
                usize::try_from(n).unwrap_or(MAX_PERSISTED_DELEGATIONS)
            })
            .clamp(1, MAX_PERSISTED_DELEGATIONS);
        let mut out: Vec<BotDelegation> = entries
            .iter()
            .filter(|e| {
                if active_only && e.delegation.status.is_terminal() {
                    return false;
                }
                if let Some(id) = bot_id {
                    e.delegation.from_bot_id.as_ref() == Some(id) || &e.delegation.to_bot_id == id
                } else {
                    true
                }
            })
            .map(|e| e.delegation.clone())
            .collect();
        out.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.delegation_id.cmp(&a.delegation_id))
        });
        out.truncate(cap);
        Ok(out)
    }

    /// Atomically binds or rebinds a non-terminal delegation to its target session, optional
    /// sequence number, and optional parallel lane item. Returns `Some((snapshot, target_changed))`
    /// where `target_changed` is `true` when the session or item moved.
    pub fn bind_target(
        &self,
        delegation_id: &str,
        session_id: SessionId,
        turn_seq: Option<u64>,
        item_uid: Option<String>,
        item_number: Option<u32>,
        now_ms: u64,
    ) -> io::Result<Option<(BotDelegation, bool)>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        let Some(entry) = entries
            .iter_mut()
            .find(|e| e.delegation.delegation_id == delegation_id)
        else {
            return Ok(None);
        };
        if entry.delegation.status.is_terminal() {
            return Ok(None);
        }
        let target_changed = entry.delegation.target_session_id != Some(session_id)
            || entry.delegation.target_item_uid != item_uid
            || entry.delegation.target_item_number != item_number;
        entry.delegation.target_session_id = Some(session_id);
        entry.target_turn_seq = turn_seq;
        entry.delegation.target_item_uid = item_uid;
        entry.delegation.target_item_number = item_number;
        entry.delegation.updated_at_ms = now_ms;
        let snapshot = entry.delegation.clone();
        self.persist(entries)?;
        Ok(Some((snapshot, target_changed)))
    }

    /// Finds the most recent non-terminal delegation targeting `(session_id, turn_seq)` (used for
    /// depth/cycle inheritance when a delegated bot delegates further downstream).
    pub fn latest_active_for_target_session_seq(
        &self,
        session_id: SessionId,
        turn_seq: Option<u64>,
    ) -> io::Result<Option<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        Ok(entries
            .iter()
            .rev()
            .find(|e| {
                !e.delegation.status.is_terminal()
                    && e.delegation.target_session_id == Some(session_id)
                    && turn_seq_matches(e.target_turn_seq, turn_seq)
            })
            .map(|e| e.delegation.clone()))
    }

    /// Returns all non-terminal delegations currently bound to `session_id` (oldest first).
    pub fn active_for_target_session(
        &self,
        session_id: SessionId,
    ) -> io::Result<Vec<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        Ok(entries
            .iter()
            .filter(|e| {
                !e.delegation.status.is_terminal()
                    && e.delegation.target_session_id == Some(session_id)
            })
            .map(|e| e.delegation.clone())
            .collect())
    }

    /// Returns all non-terminal, non-item delegations strictly correlated to
    /// `(session_id, turn_seq)`. Legacy records without `target_turn_seq` still match, while
    /// sequence-tagged delegations never match an untracked (`None`) or different-sequence turn.
    pub fn active_for_target_session_seq(
        &self,
        session_id: SessionId,
        turn_seq: Option<u64>,
    ) -> io::Result<Vec<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        Ok(entries
            .iter()
            .filter(|e| {
                !e.delegation.status.is_terminal()
                    && e.delegation.target_item_uid.is_none()
                    && e.delegation.target_session_id == Some(session_id)
                    && turn_seq_matches(e.target_turn_seq, turn_seq)
            })
            .map(|e| e.delegation.clone())
            .collect())
    }

    /// Returns all non-terminal delegations bound to `item_uid`.
    pub fn active_for_target_item(&self, item_uid: &str) -> io::Result<Vec<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        Ok(entries
            .iter()
            .filter(|e| {
                !e.delegation.status.is_terminal()
                    && e.delegation.target_item_uid.as_deref() == Some(item_uid)
            })
            .map(|e| e.delegation.clone())
            .collect())
    }

    /// Atomically transitions a delegation to `NeedsYou` and claims the `needs_you` callback slot
    /// so duplicate notifications are never sent. Returns `Some(delegation)` only if this call
    /// should emit the callback.
    pub fn claim_needs_you(
        &self,
        delegation_id: &str,
        reason: Option<String>,
        now_ms: u64,
    ) -> io::Result<Option<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        let Some(entry) = entries
            .iter_mut()
            .find(|e| e.delegation.delegation_id == delegation_id)
        else {
            return Ok(None);
        };
        if entry.delegation.status.is_terminal() || entry.needs_you_callback_sent {
            return Ok(None);
        }
        entry.delegation.status = BotDelegationStatus::NeedsYou;
        if let Some(err_reason) = reason {
            entry.delegation.error = Some(err_reason);
        }
        entry.delegation.updated_at_ms = now_ms;
        entry.needs_you_callback_sent = true;
        let snapshot = entry.delegation.clone();
        self.persist(entries)?;
        Ok(Some(snapshot))
    }

    /// Atomically transitions a non-terminal delegation to a terminal state (`Completed`, `Failed`,
    /// or `Canceled`) and claims the completion callback slot idempotently.
    /// Returns `Some(delegation)` only once per delegation.
    pub fn claim_terminal(
        &self,
        delegation_id: &str,
        status: BotDelegationStatus,
        result_summary: Option<String>,
        error: Option<String>,
        now_ms: u64,
    ) -> io::Result<Option<BotDelegation>> {
        debug_assert!(status.is_terminal());
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        let Some(entry) = entries
            .iter_mut()
            .find(|e| e.delegation.delegation_id == delegation_id)
        else {
            return Ok(None);
        };
        if entry.completion_callback_sent {
            return Ok(None);
        }
        entry.delegation.status = status;
        if result_summary.is_some() {
            entry.delegation.result_summary = result_summary;
        }
        if error.is_some() {
            entry.delegation.error = error;
        }
        entry.delegation.updated_at_ms = now_ms;
        entry.delegation.completed_at_ms = Some(now_ms);
        entry.completion_callback_sent = true;
        let snapshot = entry.delegation.clone();
        self.persist(entries)?;
        Ok(Some(snapshot))
    }

    /// On daemon boot, marks any `Running` delegation whose `target_session_id` is no longer live
    /// as `Failed`, returning the transitioned records so callers may notify senders.
    pub fn reconcile_live_sessions(
        &self,
        is_live: impl Fn(SessionId) -> bool,
        now_ms: u64,
    ) -> io::Result<Vec<BotDelegation>> {
        let mut guard = lock(&self.state);
        let entries = self.ensure_loaded(&mut guard)?;
        let mut failed = Vec::new();
        let mut changed = false;
        for entry in entries.iter_mut() {
            if entry.delegation.status != BotDelegationStatus::Running {
                continue;
            }
            let alive = entry.delegation.target_session_id.is_some_and(&is_live);
            if !alive {
                entry.delegation.status = BotDelegationStatus::Failed;
                entry.delegation.error =
                    Some("daemon restarted before delegated task finished".to_owned());
                entry.delegation.updated_at_ms = now_ms;
                entry.delegation.completed_at_ms = Some(now_ms);
                entry.completion_callback_sent = true;
                failed.push(entry.delegation.clone());
                changed = true;
            }
        }
        if changed {
            self.persist(entries)?;
        }
        Ok(failed)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        let mut guard = lock(&self.state);
        self.ensure_loaded(&mut guard).map_or(0, |v| v.len())
    }

    #[cfg(all(test, unix))]
    pub fn target_turn_seq(&self, delegation_id: &str) -> Option<u64> {
        let mut guard = lock(&self.state);
        self.ensure_loaded(&mut guard)
            .ok()?
            .iter()
            .find(|e| e.delegation.delegation_id == delegation_id)
            .and_then(|e| e.target_turn_seq)
    }
}

/// Strict sequence correlation matching `groups.rs::on_bot_turn_finished_seq`.
fn turn_seq_matches(expected: Option<u64>, actual: Option<u64>) -> bool {
    match (expected, actual) {
        (Some(exp), Some(act)) => exp == act,
        (None, _) => true,
        (Some(_), None) => false,
    }
}

fn read_delegations_file(bots_root: &Path, path: &Path) -> io::Result<Vec<PersistedDelegation>> {
    ensure_no_symlink_path(bots_root)?;
    if fs::symlink_metadata(path).is_err() {
        return Ok(Vec::new());
    }
    ensure_no_symlink_path(path)?;
    let bytes = fs::read(path)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_DELEGATIONS_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "delegations file exceeds size limit",
        ));
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn prune_delegations(entries: &mut Vec<PersistedDelegation>, max_len: usize) {
    if entries.len() <= max_len {
        return;
    }
    let mut excess = entries.len().saturating_sub(max_len);
    let mut keep = Vec::with_capacity(entries.len().saturating_sub(excess));
    for entry in entries.drain(..) {
        if excess > 0 && entry.delegation.status.is_terminal() {
            excess = excess.saturating_sub(1);
            continue;
        }
        keep.push(entry);
    }
    if keep.len() > max_len {
        let drop_count = keep.len().saturating_sub(max_len);
        keep.drain(..drop_count);
    }
    *entries = keep;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = DelegationStore::next_id();
            let path = std::env::temp_dir().join(format!("krill-delegations-{label}-{unique}"));
            fs::remove_dir_all(&path).ok();
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn sample_delegation(
        id: &str,
        to: &str,
        sid: u64,
        status: BotDelegationStatus,
    ) -> BotDelegation {
        BotDelegation {
            delegation_id: id.to_owned(),
            from_bot_id: Some(BotId::new("bot-orch").unwrap()),
            from_session_id: Some(SessionId(1)),
            to_bot_id: BotId::new(to).unwrap(),
            target_session_id: Some(SessionId(sid)),
            target_item_uid: None,
            target_item_number: None,
            title: Some("Check status".to_owned()),
            prompt: "Do work".to_owned(),
            depth: 1,
            chain: vec![BotId::new("bot-orch").unwrap()],
            status,
            result_summary: None,
            error: None,
            created_at_ms: 100,
            updated_at_ms: 100,
            completed_at_ms: None,
        }
    }

    #[test]
    fn cap_prunes_oldest_terminal_entries_first() {
        let dir = TempDir::new("case");
        let store = DelegationStore::new(dir.path().to_path_buf());
        for i in 0..(MAX_PERSISTED_DELEGATIONS + 5) {
            let status = if i < 10 {
                BotDelegationStatus::Completed
            } else {
                BotDelegationStatus::Running
            };
            let d = sample_delegation(&format!("dlg-{i:04}"), "bot-a", 10 + i as u64, status);
            store.insert(d).unwrap();
        }
        assert_eq!(store.len(), MAX_PERSISTED_DELEGATIONS);
        assert!(store.get("dlg-0000").unwrap().is_none());
        assert!(store.get("dlg-0004").unwrap().is_none());
        assert!(store.get("dlg-0005").unwrap().is_some());
        assert!(store.get("dlg-0010").unwrap().is_some());
    }

    #[test]
    fn claim_terminal_and_needs_you_are_idempotent_across_reload() {
        let dir = TempDir::new("case");
        let store = DelegationStore::new(dir.path().to_path_buf());
        store
            .insert(sample_delegation(
                "dlg-idem",
                "bot-a",
                42,
                BotDelegationStatus::Running,
            ))
            .unwrap();
        assert!(
            store
                .claim_needs_you("dlg-idem", Some("approval needed".to_owned()), 110)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .claim_needs_you("dlg-idem", Some("dup".to_owned()), 120)
                .unwrap()
                .is_none()
        );
        let reloaded = DelegationStore::new(dir.path().to_path_buf());
        assert!(
            reloaded
                .claim_needs_you("dlg-idem", Some("dup2".to_owned()), 130)
                .unwrap()
                .is_none()
        );
        assert!(
            reloaded
                .claim_terminal(
                    "dlg-idem",
                    BotDelegationStatus::Completed,
                    Some("all good".to_owned()),
                    None,
                    140
                )
                .unwrap()
                .is_some()
        );
        assert!(
            reloaded
                .claim_terminal(
                    "dlg-idem",
                    BotDelegationStatus::Failed,
                    None,
                    Some("late error".to_owned()),
                    150
                )
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reconcile_live_sessions_fails_dead_running_delegations_only() {
        let dir = TempDir::new("case");
        let store = DelegationStore::new(dir.path().to_path_buf());
        store
            .insert(sample_delegation(
                "dlg-dead",
                "bot-a",
                10,
                BotDelegationStatus::Running,
            ))
            .unwrap();
        store
            .insert(sample_delegation(
                "dlg-live",
                "bot-b",
                20,
                BotDelegationStatus::Running,
            ))
            .unwrap();
        store
            .insert(sample_delegation(
                "dlg-needs",
                "bot-c",
                30,
                BotDelegationStatus::NeedsYou,
            ))
            .unwrap();

        let failed = store
            .reconcile_live_sessions(|sid| sid == SessionId(20), 500)
            .unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].delegation_id, "dlg-dead");
        assert_eq!(
            store.get("dlg-dead").unwrap().unwrap().status,
            BotDelegationStatus::Failed
        );
        assert_eq!(
            store.get("dlg-live").unwrap().unwrap().status,
            BotDelegationStatus::Running
        );
        assert_eq!(
            store.get("dlg-needs").unwrap().unwrap().status,
            BotDelegationStatus::NeedsYou
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_delegations_file_is_rejected() {
        let dir = TempDir::new("case");
        let target = dir.path().join("outside.json");
        fs::write(&target, "[]").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(DELEGATIONS_FILE)).unwrap();
        let store = DelegationStore::new(dir.path().to_path_buf());
        assert!(store.get("dlg-1").is_err());
    }
}
