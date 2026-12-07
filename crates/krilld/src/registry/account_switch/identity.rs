//! Recover identity from files held by this pane's process, never from project recency.

use std::io;
use std::path::{Path, PathBuf};

use krill_proto::usage::ProviderKind;

use super::transcript;

mod claude;

#[derive(Clone, Copy)]
pub(super) enum ExpectedId<'a> {
    Any,
    Prefer(&'a str),
    Exact(&'a str),
}

impl<'a> ExpectedId<'a> {
    pub(super) fn expected(self) -> Option<&'a str> {
        match self {
            Self::Any => None,
            Self::Prefer(id) | Self::Exact(id) => Some(id),
        }
    }
}

pub(super) fn discover_claude_with(
    homes: &[PathBuf],
    root: u32,
    foreground: Option<u32>,
    expected_id: ExpectedId<'_>,
) -> io::Result<Option<Identity>> {
    claude::discover(homes, root, foreground, expected_id)
}

fn process_pids(root: u32, foreground: Option<u32>) -> Vec<u32> {
    let mut pids = Vec::new();
    let mut current = foreground.unwrap_or(root);
    for _ in 0..16 {
        if current <= 1 || pids.contains(&current) {
            break;
        }
        pids.push(current);
        if current == root {
            break;
        }
        let Ok(parent) = crate::sys::parent_pid(current) else {
            break;
        };
        current = parent;
    }
    if pids.last() != Some(&root) {
        pids.clear();
        pids.push(root);
    }
    pids
}

pub(super) fn descendant_pids(root: u32, foreground: Option<u32>) -> Vec<u32> {
    let seeds = process_pids(root, foreground);
    let Ok(all) = crate::sys::all_pids() else {
        return Vec::new();
    };
    let mut seen = seeds;
    let mut frontier = seen.clone();
    let mut out = Vec::new();
    for _ in 0..3 {
        let mut next = Vec::new();
        for &pid in &all {
            if pid <= 1 || seen.contains(&pid) {
                continue;
            }
            if crate::sys::parent_pid(pid).is_ok_and(|ppid| frontier.contains(&ppid)) {
                seen.push(pid);
                out.push(pid);
                next.push(pid);
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    out
}

pub(in crate::registry) struct Identity {
    pub id: String,
    pub path: PathBuf,
    pub home: PathBuf,
}

impl Identity {
    #[must_use]
    pub(in crate::registry) fn reconcile_hardlink_home(
        mut self,
        provider: ProviderKind,
        preferred_home: &Path,
    ) -> Self {
        if matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
            && !preferred_home.as_os_str().is_empty()
            && self.home != preferred_home
            && let Ok(rel) = self.path.strip_prefix(&self.home)
        {
            let candidate = preferred_home.join(rel);
            if same_file::is_same_file(&self.path, &candidate).unwrap_or(false) {
                self.path = candidate;
                self.home = preferred_home.to_path_buf();
            }
        }
        self
    }
}

/// Codex 0.165 queues `SessionStart` until the next turn. Its per-thread writer lock
/// proves an idle resume without injecting a prompt or trusting launch argv alone.
#[cfg(windows)]
pub(super) struct CodexResume {
    file: PathBuf,
    lock: PathBuf,
    users: crate::sys::FileUsers,
}

#[cfg(windows)]
impl CodexResume {
    pub(super) fn new(file: &Path) -> io::Result<Self> {
        let found = from_paths_mode(ProviderKind::Codex, [file.to_path_buf()], ExpectedId::Any)?
            .ok_or(io::ErrorKind::InvalidData)?;
        let lock = found
            .home
            .join("thread-writer-locks")
            .join(format!("{}.lock", found.id));
        Ok(Self {
            file: file.to_path_buf(),
            users: crate::sys::FileUsers::new(&lock)?,
            lock,
        })
    }

    pub(super) fn observe(
        &self,
        root: u32,
        foreground: Option<u32>,
    ) -> io::Result<Option<Identity>> {
        let Ok(start) = crate::sys::start_us(root) else {
            return Ok(None);
        };
        if !std::fs::symlink_metadata(&self.lock)
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        {
            return Ok(None);
        }
        let mut eligible = process_pids(root, foreground);
        eligible.extend(descendant_pids(root, foreground));
        let owners = self.users.processes()?;
        if owners.is_empty()
            || !owners.iter().all(|(pid, at)| {
                eligible.contains(pid) && crate::sys::start_us(*pid).ok() == Some(*at)
            })
        {
            return Ok(None);
        }
        // A stale file or an unheld open descriptor cannot confirm writer ownership.
        let probe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.lock)?;
        if !matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock)) {
            return Ok(None);
        }
        if crate::sys::start_us(root).ok() != Some(start) {
            return Ok(None);
        }
        from_paths_mode(ProviderKind::Codex, [self.file.clone()], ExpectedId::Any)
    }
}

/// Inspect only the foreground ancestry belonging to this PTY and its root process.
/// Files opened by background helpers or sibling panes cannot bind the conversation.
pub(in crate::registry) fn discover(
    provider: ProviderKind,
    root: u32,
    foreground: Option<u32>,
) -> io::Result<Option<Identity>> {
    discover_with(provider, root, foreground, ExpectedId::Any, &[])
}

/// Like [`discover`], skipping any conversation IDs explicitly retired by `/clear`.
pub(in crate::registry) fn discover_excluding(
    provider: ProviderKind,
    root: u32,
    foreground: Option<u32>,
    excluded_ids: &[String],
) -> io::Result<Option<Identity>> {
    discover_with(provider, root, foreground, ExpectedId::Any, excluded_ids)
}

/// Inspect foreground ancestry of a resumed process looking for `expected_id`.
/// Unlike `discover`, unrelated conversations open in the process (such as `agy`
/// holding multiple `conversations/*.db*` handles during startup) are ignored.
pub(in crate::registry) fn discover_resumed(
    provider: ProviderKind,
    root: u32,
    foreground: Option<u32>,
    expected_id: &str,
) -> io::Result<Option<Identity>> {
    discover_with(
        provider,
        root,
        foreground,
        ExpectedId::Exact(expected_id),
        &[],
    )
}

/// Inspect foreground ancestry preferring `expected_id`, falling back to an
/// unambiguous non-matching conversation so callers can detect stale identity bindings.
pub(in crate::registry) fn discover_preferring(
    provider: ProviderKind,
    root: u32,
    foreground: Option<u32>,
    expected_id: &str,
) -> io::Result<Option<Identity>> {
    discover_with(
        provider,
        root,
        foreground,
        ExpectedId::Prefer(expected_id),
        &[],
    )
}

fn discover_with(
    provider: ProviderKind,
    root: u32,
    foreground: Option<u32>,
    expected_id: ExpectedId<'_>,
    excluded_ids: &[String],
) -> io::Result<Option<Identity>> {
    if !matches!(
        provider,
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity
    ) || root <= 1
    {
        return Ok(None);
    }
    let Ok(root_start) = crate::sys::start_us(root) else {
        return Ok(None);
    };
    let mut paths = Vec::new();
    for pid in process_pids(root, foreground) {
        let Ok(start) = crate::sys::start_us(pid) else {
            continue;
        };
        let observed = crate::sys::open_vnode_paths(pid);
        if crate::sys::start_us(pid).ok() == Some(start) {
            paths.extend(observed);
        }
    }
    if crate::sys::start_us(root).ok() != Some(root_start) {
        return Ok(None);
    }
    let found = from_paths_mode_excluding(provider, paths, expected_id, excluded_ids)?;
    if found.is_some() {
        return Ok(found);
    }
    // Configured launchers and Node/shell wrappers often keep a shell or wrapper as group
    // leader while a descendant process in this PTY tree holds the conversation files.
    let mut paths = Vec::new();
    for pid in descendant_pids(root, foreground) {
        let Ok(start) = crate::sys::start_us(pid) else {
            continue;
        };
        let observed = crate::sys::open_vnode_paths(pid);
        if crate::sys::start_us(pid).ok() == Some(start) {
            paths.extend(observed);
        }
    }
    if crate::sys::start_us(root).ok() != Some(root_start) {
        return Ok(None);
    }
    from_paths_mode_excluding(provider, paths, expected_id, excluded_ids)
}

#[cfg(test)]
fn from_paths(
    provider: ProviderKind,
    paths: impl IntoIterator<Item = PathBuf>,
) -> io::Result<Option<Identity>> {
    from_paths_mode_excluding(provider, paths, ExpectedId::Any, &[])
}

#[cfg(test)]
fn from_paths_with(
    provider: ProviderKind,
    paths: impl IntoIterator<Item = PathBuf>,
    expected_id: Option<&str>,
) -> io::Result<Option<Identity>> {
    from_paths_mode_excluding(
        provider,
        paths,
        expected_id.map_or(ExpectedId::Any, ExpectedId::Exact),
        &[],
    )
}

#[cfg(any(test, windows))]
fn from_paths_mode(
    provider: ProviderKind,
    paths: impl IntoIterator<Item = PathBuf>,
    mode: ExpectedId<'_>,
) -> io::Result<Option<Identity>> {
    from_paths_mode_excluding(provider, paths, mode, &[])
}

fn from_paths_mode_excluding(
    provider: ProviderKind,
    paths: impl IntoIterator<Item = PathBuf>,
    mode: ExpectedId<'_>,
    excluded_ids: &[String],
) -> io::Result<Option<Identity>> {
    if provider == ProviderKind::Antigravity {
        return agy_from_paths(paths, mode, excluded_ids);
    }
    let mut preferred: Option<Identity> = None;
    let mut fallback: Option<Identity> = None;
    let mut fallback_ambiguous = false;
    for path in paths {
        if path.extension().is_none_or(|ext| ext != "jsonl") {
            continue;
        }
        let Some(home) = profile_home(provider, &path) else {
            continue;
        };
        let id = match transcript::file_session_id(&path, provider) {
            Ok(id) => id,
            Err(error) if error.kind() == io::ErrorKind::Unsupported => continue,
            Err(error)
                if error.kind() == io::ErrorKind::InvalidData
                    && mode.expected().is_some_and(|expected| {
                        path.file_stem().and_then(|s| s.to_str()) != Some(expected)
                    }) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if excluded_ids.iter().any(|excluded| excluded == &id) {
            continue;
        }
        if Some(id.as_str()) == mode.expected() {
            if let Some(previous) = &preferred {
                if previous.id != id || !same_file::is_same_file(&previous.path, &path)? {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "process holds multiple conversation transcripts",
                    ));
                }
            } else {
                preferred = Some(Identity { id, path, home });
            }
            continue;
        }
        if matches!(mode, ExpectedId::Exact(_)) {
            continue;
        }
        if let Some(previous) = &fallback {
            if previous.id != id || !same_file::is_same_file(&previous.path, &path)? {
                if matches!(mode, ExpectedId::Any) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "process holds multiple conversation transcripts",
                    ));
                }
                fallback_ambiguous = true;
            }
        } else {
            fallback = Some(Identity { id, path, home });
        }
    }
    if preferred.is_some() {
        return Ok(preferred);
    }
    if fallback_ambiguous {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "process holds multiple conversation transcripts",
        ));
    }
    Ok(fallback)
}

fn is_agy_conversation_db(path: &Path) -> bool {
    path.parent().is_some_and(|d| d.ends_with("conversations"))
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("db")
                        || ext.eq_ignore_ascii_case("db-wal")
                        || ext.eq_ignore_ascii_case("db-shm")
                })
                && !n.is_empty()
        })
}

fn agy_identity(home: PathBuf, id: String) -> Identity {
    let conv_dir = home.join("brain").join(&id);
    let logs = conv_dir.join(".system_generated/logs");
    let transcript = [
        logs.join("transcript_full.jsonl"),
        logs.join("transcript.jsonl"),
        conv_dir.join("transcript.jsonl"),
        home.join("sessions").join(format!("{id}.jsonl")),
    ]
    .into_iter()
    .find(|p| p.is_file());
    Identity {
        path: transcript.unwrap_or_else(|| home.join("conversations").join(format!("{id}.db"))),
        home,
        id,
    }
}

fn agy_from_paths(
    paths: impl IntoIterator<Item = PathBuf>,
    mode: ExpectedId<'_>,
    excluded_ids: &[String],
) -> io::Result<Option<Identity>> {
    let paths: Vec<_> = paths.into_iter().collect();
    if let Some(expected) = mode.expected() {
        let mut presence_match: Option<Identity> = None;
        let mut db_match: Option<Identity> = None;
        for path in &paths {
            let is_presence = crate::agent_history::vault::is_agy_presence_lock(path);
            if !is_presence && !is_agy_conversation_db(path) {
                continue;
            }
            let Some((home, id)) = crate::agent_history::vault::agy_root_and_id_from_path(path)
            else {
                continue;
            };
            if id != expected {
                continue;
            }
            let slot = if is_presence {
                &mut presence_match
            } else {
                &mut db_match
            };
            if let Some(previous) = slot {
                if previous.home != home {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            } else {
                *slot = Some(agy_identity(home, id));
            }
        }
        if let Some(matched) = presence_match.or(db_match) {
            return Ok(Some(matched));
        }
        if matches!(mode, ExpectedId::Exact(_)) {
            return Ok(None);
        }
    }
    // agy opens old brain directories and unrelated conversations/*.db* handles during startup
    // cache reconciliation. Non-expected discovery only trusts a held presence/<id>.lock.
    let mut found: Option<Identity> = None;
    for path in paths
        .iter()
        .filter(|p| crate::agent_history::vault::is_agy_presence_lock(p))
    {
        let Some((home, id)) = crate::agent_history::vault::agy_root_and_id_from_path(path) else {
            continue;
        };
        if excluded_ids.iter().any(|excluded| excluded == &id) {
            continue;
        }
        if let Some(previous) = &found {
            if previous.id != id || previous.home != home {
                return Err(io::ErrorKind::InvalidData.into());
            }
        } else {
            found = Some(agy_identity(home, id));
        }
    }
    Ok(found)
}

fn profile_home(provider: ProviderKind, path: &Path) -> Option<PathBuf> {
    match provider {
        ProviderKind::Claude => {
            let project = path.parent()?;
            let projects = project.parent()?;
            (projects.file_name()? == "projects")
                .then(|| projects.parent().map(Path::to_path_buf))?
        }
        ProviderKind::Codex => {
            // sessions/YYYY/MM/DD/rollout-*.jsonl; nested subagent files are rejected below.
            if !path.file_name()?.to_str()?.starts_with("rollout-") {
                return None;
            }
            let sessions = path.ancestors().nth(4)?;
            (sessions.file_name()? == "sessions")
                .then(|| sessions.parent().map(Path::to_path_buf))?
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod hardlink_reconcile_tests {
    use super::*;
    use std::fs;

    #[test]
    fn codex_hardlink_vnode_alias_reconciles_to_preferred_home_only_for_same_inode() {
        let root = std::env::temp_dir().join(format!("krill-hardlink-home-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let from = root.join("from");
        let to = root.join("to");
        let distinct = root.join("distinct");
        let rel = Path::new("sessions/2026/12/08/rollout-known.jsonl");
        let from_file = from.join(rel);
        let to_file = to.join(rel);
        let distinct_file = distinct.join(rel);
        fs::create_dir_all(from_file.parent().unwrap()).unwrap();
        fs::create_dir_all(to_file.parent().unwrap()).unwrap();
        fs::create_dir_all(distinct_file.parent().unwrap()).unwrap();
        fs::write(
            &from_file,
            r#"{"type":"session_meta","payload":{"id":"known"}}"#,
        )
        .unwrap();
        fs::hard_link(&from_file, &to_file).unwrap();
        fs::write(
            &distinct_file,
            r#"{"type":"session_meta","payload":{"id":"known"}}"#,
        )
        .unwrap();

        let resolved = from_paths(ProviderKind::Codex, [from_file.clone()])
            .unwrap()
            .unwrap()
            .reconcile_hardlink_home(ProviderKind::Codex, &to);
        assert_eq!(resolved.id, "known");
        assert_eq!(resolved.path, to_file);
        assert_eq!(resolved.home, to);

        let unchanged = from_paths(ProviderKind::Codex, [from_file.clone()])
            .unwrap()
            .unwrap()
            .reconcile_hardlink_home(ProviderKind::Codex, &distinct);
        assert_eq!(unchanged.path, from_file);
        assert_eq!(unchanged.home, from);

        fs::remove_dir_all(&root).ok();
    }
}
