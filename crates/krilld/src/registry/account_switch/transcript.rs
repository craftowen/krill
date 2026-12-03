//! Only conversation data is bridged. Credentials stay in the selected account's home.
//! Reference: Orca src/main/codex/codex-legacy-session-resume.ts,
//! Copyright (c) 2026 Lovecast Inc., MIT License.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::os::fs::OpenOptionsExt as _;
use krill_proto::usage::{AccountInfo, ProviderKind};

use crate::agent::control::{LaunchAccount, StoredLaunch, valid_session_id, valid_transcript_path};
use crate::usage::accounts;

mod agy;

/// A bound ID (launch/resume/hook) is authoritative. A hook-bound file can also
/// supply the ID, but cwd/mtime searches cannot prove which process owns a conversation.
pub(super) fn session_id(provider: ProviderKind, stored: &StoredLaunch) -> io::Result<String> {
    if let Some(id) = stored.session_id.as_deref() {
        return if valid_session_id(id) {
            Ok(id.to_owned())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid bound conversation identity",
            ))
        };
    }
    if let Some(path) = stored.transcript_path.as_deref() {
        if !valid_transcript_path(path) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if provider == ProviderKind::Antigravity
            && let Some((_, id)) =
                crate::agent_history::vault::agy_root_and_id_from_path(Path::new(path))
        {
            return Ok(id);
        }
        return file_session_id(Path::new(path), provider);
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "conversation identity is not bound",
    ))
}

/// Claude fires `SessionStart` with a planned `session_id` and `transcript_path` before the first
/// prompt creates the `.jsonl` file on disk. Auto-switches and opted-out panes check whether a
/// non-empty transcript file actually exists before queueing a handoff.
pub(super) fn has_claude_transcript(
    home: &Path,
    source: Option<&LaunchAccount>,
    stored: &StoredLaunch,
) -> bool {
    if let Some(path) = stored.transcript_path.as_deref().map(Path::new) {
        if let Ok(found_id) = file_session_id(path, ProviderKind::Claude) {
            return stored
                .session_id
                .as_deref()
                .is_none_or(|expected| expected == found_id);
        }
        if path.exists() {
            return false;
        }
    }
    let Some(id) = stored
        .session_id
        .as_deref()
        .filter(|id| valid_session_id(id))
    else {
        return false;
    };
    let from = match source.filter(|s| !s.dir.is_empty()) {
        Some(account) => PathBuf::from(&account.dir),
        None => accounts::host_default_dir(home, ProviderKind::Claude),
    };
    find_transcript(&from.join("projects"), ProviderKind::Claude, id)
        .ok()
        .flatten()
        .is_some()
}

/// The conversation as the selected profile will see it, re-checked before the original retires.
pub(super) struct PreparedTranscript {
    path: Option<PathBuf>,
    provider: ProviderKind,
    id: String,
    /// Antigravity's SQLite conversation, published as an independent copy (see `agy`).
    agy: Option<agy::Bridge>,
}

impl PreparedTranscript {
    #[cfg(windows)]
    pub(super) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        if self.provider == ProviderKind::Antigravity {
            // Only the conversation database makes an Antigravity conversation resumable.
            return self
                .agy
                .as_ref()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?
                .verify();
        }
        if let Some(path) = &self.path {
            if matches!(self.provider, ProviderKind::Claude | ProviderKind::Codex) {
                if file_session_id(path, self.provider)? != self.id {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            } else if !path.exists() {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn prepare(
    provider: ProviderKind,
    home: &Path,
    source: &LaunchAccount,
    target: &AccountInfo,
    id: &str,
    cwd: &[u8],
) -> io::Result<PreparedTranscript> {
    prepare_bound(provider, home, None, source, target, id, cwd, None)
}

pub(super) fn same_path(a: &Path, b: &Path) -> bool {
    strip_verbatim_prefix(a) == strip_verbatim_prefix(b)
        || same_file::is_same_file(a, b).unwrap_or(false)
        || a.canonicalize()
            .ok()
            .zip(b.canonicalize().ok())
            .is_some_and(|(ca, cb)| ca == cb)
}

/// Native Antigravity vault accounts share the host's `~/.gemini/antigravity-cli` directory even
/// though `AccountInfo.host_default` is `false`. Treating `profile_dir` as a separate HOME would
/// nest `.gemini/antigravity-cli/.gemini/antigravity-cli` and self-collide on SQLite WAL writes.
pub(super) fn is_host_agy_target(home: &Path, target: &AccountInfo) -> bool {
    if target.host_default {
        return true;
    }
    let host_agy = accounts::host_default_dir(home, ProviderKind::Antigravity);
    !target.profile_dir.is_empty() && same_path(Path::new(&target.profile_dir), &host_agy)
}

/// Earlier broken switches could leave a stray `~/.gemini/antigravity-cli/.gemini/...` folder.
/// Never read or write it as a conversation profile.
fn is_stray_nested_agy_dir(host_agy: &Path, candidate: &Path) -> bool {
    let nested_gemini = host_agy.join(".gemini");
    let stripped_nested = strip_verbatim_prefix(&nested_gemini);
    let stripped_cand = strip_verbatim_prefix(candidate);
    if stripped_cand.starts_with(stripped_nested) {
        return true;
    }
    nested_gemini
        .canonicalize()
        .ok()
        .zip(candidate.canonicalize().ok())
        .is_some_and(|(n, c)| c.starts_with(&n))
}

#[expect(
    clippy::too_many_arguments,
    reason = "account switch transcript bridge requires provider, home, state_dir, accounts, and bound identity"
)]
pub(super) fn prepare_bound(
    provider: ProviderKind,
    home: &Path,
    state_dir: Option<&Path>,
    source: &LaunchAccount,
    target: &AccountInfo,
    id: &str,
    cwd: &[u8],
    bound_path: Option<&str>,
) -> io::Result<PreparedTranscript> {
    let from = if source.dir.is_empty() {
        accounts::host_default_dir(home, provider)
    } else {
        PathBuf::from(&source.dir)
    };
    let to = Path::new(&target.profile_dir);
    // The same profile still has to hold the conversation; it only skips linking.
    let same_profile = from == to
        || same_file::is_same_file(&from, to).unwrap_or(false)
        || from
            .canonicalize()
            .ok()
            .zip(to.canonicalize().ok())
            .is_some_and(|(a, b)| a == b);
    let mut agy_bridge = None;
    let path = match provider {
        ProviderKind::Claude | ProviderKind::Codex => {
            let base = if provider == ProviderKind::Claude {
                "projects"
            } else {
                "sessions"
            };
            let root = from.join(base);
            let bound = bound_path.map(Path::new).filter(|path| path.exists());
            let (path, rel_sub) = if let Some(path) = bound {
                let rel_sub = relative_under_root(path, &root)?;
                if file_session_id(path, provider)? != id {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                (path.to_path_buf(), rel_sub)
            } else {
                let path = find_transcript(&root, provider, id)?.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "conversation transcript is not available yet",
                    )
                })?;
                let rel_sub = relative_under_root(&path, &root)?;
                (path, rel_sub)
            };
            let relative = Path::new(base).join(rel_sub);
            let destination = to.join(&relative);
            if !same_profile {
                link_file(&path, &destination)?;
                if provider == ProviderKind::Claude {
                    let children = path.with_file_name(id);
                    if children.is_dir() {
                        link_tree(&children, &destination.with_file_name(id), &mut 4096)?;
                    }
                }
            }
            Some(destination)
        }
        ProviderKind::Antigravity => {
            let host_agy = accounts::host_default_dir(home, ProviderKind::Antigravity);
            let target_is_host_agy = is_host_agy_target(home, target);
            let target_root = if target_is_host_agy {
                host_agy.clone()
            } else {
                to.join(".gemini/antigravity-cli")
            };
            // A process-attributed transcript path names the home that actually holds the
            // conversation. It must name this conversation; a different ID is a mismatch.
            let bound_root = match bound_path
                .and_then(|p| crate::agent_history::vault::agy_root_and_id_from_path(Path::new(p)))
            {
                Some((_, bound_id)) if bound_id != id => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bound transcript names a different conversation",
                    ));
                }
                Some((root, _)) if is_stray_nested_agy_dir(&host_agy, &root) => None,
                Some((root, _)) => Some(root),
                None => None,
            };
            let mut roots = crate::agent_history::vault::agy_candidate_dirs(&from, true);
            roots.retain(|r| !is_stray_nested_agy_dir(&host_agy, r));
            if !roots.iter().any(|r| same_path(r, &host_agy)) {
                roots.push(host_agy.clone());
            }
            let bridged = agy::prepare(bound_root.as_deref(), &roots, &target_root, id)?;
            if !target_is_host_agy {
                accounts::agy_native::sync_account_dir(home, state_dir, to);
                if !same_path(&target_root, &host_agy) {
                    agy::prepare(
                        Some(&target_root),
                        std::slice::from_ref(&target_root),
                        &host_agy,
                        id,
                    )
                    .ok();
                }
            }
            let path = bridged.target_db().to_path_buf();
            agy_bridge = Some(bridged);
            Some(path)
        }
        ProviderKind::OpenCode => {
            // Importing into the database it was exported from could duplicate the session.
            if !same_profile {
                opencode(source, target, id, cwd)?;
            }
            None
        }
        ProviderKind::Gemini => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let prepared = PreparedTranscript {
        path,
        provider,
        id: id.to_owned(),
        agy: agy_bridge,
    };
    prepared.verify()?;
    Ok(prepared)
}

/// Read only provider identity metadata, never infer an ID from an arbitrary rollout filename.
pub(super) fn file_session_id(path: &Path, provider: ProviderKind) -> io::Result<String> {
    const MAX_BYTES: usize = 16 * 1024 * 1024;
    const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut total_read = 0_usize;
    let mut saw_any_bytes = false;
    let mut last_incomplete = false;
    let mut identity: Option<String> = None;
    // A forked Codex rollout replays the parent's `session_meta` after its own.
    let mut parent: Option<String> = None;
    while total_read < MAX_BYTES {
        let cap = MAX_BYTES
            .saturating_sub(total_read)
            .min(MAX_LINE_BYTES)
            .saturating_add(1);
        line.clear();
        let n = reader
            .by_ref()
            .take(u64::try_from(cap).unwrap_or(u64::MAX))
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        saw_any_bytes = true;
        total_read = total_read.saturating_add(n);
        let ended_with_newline = line.last() == Some(&b'\n');
        let truncated_at_cap = n == cap && !ended_with_newline;
        last_incomplete = !ended_with_newline
            && !truncated_at_cap
            && serde_json::from_slice::<serde_json::Value>(&line).is_err_and(|e| e.is_eof());
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
            if truncated_at_cap {
                break;
            }
            continue;
        };
        let id = match provider {
            ProviderKind::Codex
                if record.get("type").and_then(serde_json::Value::as_str)
                    == Some("session_meta") =>
            {
                // A subagent rollout is a valid file, just never a parent conversation.
                // `Unsupported` lets callers skip it without ignoring corrupt metadata.
                if record.pointer("/payload/source/subagent").is_some() {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                record.pointer("/payload/id")
            }
            ProviderKind::Claude => {
                if record
                    .get("isSidechain")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                record.get("sessionId")
            }
            _ => None,
        }
        .and_then(serde_json::Value::as_str);
        if let Some(id) = id {
            if provider == ProviderKind::Codex
                && identity.is_some()
                && parent.as_deref() == Some(id)
            {
                continue;
            }
            if !valid_session_id(id) || identity.as_deref().is_some_and(|previous| previous != id) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if identity.is_none() {
                parent = record
                    .pointer("/payload/forked_from_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
            }
            identity = Some(id.to_owned());
        }
        if truncated_at_cap {
            break;
        }
    }
    identity.ok_or_else(|| {
        io::Error::new(
            if !saw_any_bytes || last_incomplete {
                io::ErrorKind::WouldBlock
            } else {
                io::ErrorKind::InvalidData
            },
            "conversation transcript has no verified identity",
        )
    })
}

pub(super) fn find_transcript(
    root: &Path,
    provider: ProviderKind,
    id: &str,
) -> io::Result<Option<PathBuf>> {
    let deadline = Instant::now() + Duration::from_secs(3);
    // Only search provider-owned transcript levels. Claude subagent/workflow trees
    // can exceed the whole search budget and cannot contain the parent conversation.
    let max_depth = if provider == ProviderKind::Claude {
        1
    } else {
        3
    };
    let mut pending = vec![(root.to_path_buf(), 0_u8)];
    let mut nodes = 0_u32;
    let mut found = None;
    while let Some((dir, depth)) = pending.pop() {
        if nodes >= 20_000 || Instant::now() > deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            nodes = nodes.saturating_add(1);
            if nodes > 20_000 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                if depth < max_depth {
                    pending.push((path, depth.saturating_add(1)));
                }
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let matches = if provider == ProviderKind::Claude {
                name == format!("{id}.jsonl")
            } else {
                name.starts_with("rollout-") && name.ends_with(&format!("-{id}.jsonl"))
            };
            if !matches || !entry.file_type()?.is_file() {
                continue;
            }
            if file_session_id(&path, provider)? != id || found.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "conversation transcript identity is mismatched or ambiguous",
                ));
            }
            found = Some(path);
        }
    }
    Ok(found)
}

fn link_tree(from: &Path, to: &Path, budget: &mut usize) -> io::Result<()> {
    if *budget == 0 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    if fs::symlink_metadata(from)?.file_type().is_symlink() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if to.exists() {
        if same_file::is_same_file(from, to).unwrap_or(false) {
            return Ok(());
        }
        if fs::symlink_metadata(to)?.file_type().is_symlink() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        *budget = budget.checked_sub(1).ok_or(io::ErrorKind::FileTooLarge)?;
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            link_tree(&entry.path(), &dest, budget)?;
        } else {
            link_file(&entry.path(), &dest)?;
        }
    }
    Ok(())
}

pub(super) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn has_no_parent_dir(path: &Path) -> bool {
    !path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
}

fn relative_under_root(path: &Path, root: &Path) -> io::Result<PathBuf> {
    let provider_root = match root.canonicalize() {
        Ok(canonical) => canonical,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::new(io::ErrorKind::InvalidData, e));
        }
        Err(e) => return Err(e),
    };
    let canonical = path.canonicalize()?;
    if let Ok(rel) = canonical.strip_prefix(&provider_root) {
        return Ok(rel.to_path_buf());
    }
    // Windows directory junctions (or nested symlinks inside `projects/`) resolve past
    // `provider_root` during canonicalization even when the transcript resides inside `root`.
    if !has_no_parent_dir(path)
        || !has_no_parent_dir(root)
        || fs::symlink_metadata(path)?.file_type().is_symlink()
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let stripped_path = strip_verbatim_prefix(path);
    for ancestor in stripped_path.ancestors().skip(1) {
        if same_file::is_same_file(ancestor, root).unwrap_or(false)
            && let Ok(rel) = stripped_path.strip_prefix(ancestor)
        {
            return Ok(rel.to_path_buf());
        }
    }
    Err(io::ErrorKind::InvalidData.into())
}

fn copy_new_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut input = File::open(from)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    if let Err(err) = io::copy(&mut input, &mut output).and_then(|_| output.sync_all()) {
        drop(output);
        fs::remove_file(to).ok();
        return Err(err);
    }
    Ok(())
}

fn link_file(from: &Path, to: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(from)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parent = to.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    match fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(to)?.is_file() {
                return Err(e);
            }
            // Equal bytes in separate files do not share the original's subsequent writes.
            if same_file::is_same_file(from, to)? {
                Ok(())
            } else {
                Err(e)
            }
        }
        // Profiles on separate Windows drives (`C:` vs `D:`) cannot share a hard link.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => copy_new_file(from, to),
        Err(e) => Err(e),
    }
}

fn opencode(source: &LaunchAccount, target: &AccountInfo, id: &str, cwd: &[u8]) -> io::Result<()> {
    let path = std::ffi::OsStr::from_bytes(crate::shell::login_path());
    let exe = krill_proto::agent::which("opencode", path).ok_or(io::ErrorKind::NotFound)?;
    opencode_with_exe(&exe, path, source, target, id, cwd)
}

fn opencode_with_exe(
    exe: &Path,
    path: &std::ffi::OsStr,
    source: &LaunchAccount,
    target: &AccountInfo,
    id: &str,
    cwd: &[u8],
) -> io::Result<()> {
    let command = |dir: Option<&Path>| {
        let mut command = krill_proto::os::background_command(exe);
        command
            .env("PATH", path)
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("OPENCODE_AUTH_CONTENT")
            .env_remove("OPENCODE_DB");
        if let Some(dir) = dir {
            command
                .env("XDG_DATA_HOME", dir.join("data"))
                .env("XDG_STATE_HOME", dir.join("state"))
                .env("OPENCODE_DB", "opencode.db");
        }
        if !cwd.is_empty() {
            command.current_dir(Path::new(std::ffi::OsStr::from_bytes(cwd)));
        }
        command
    };
    let mut export = command((!source.dir.is_empty()).then(|| Path::new(&source.dir)));
    export.args(["export", id]);
    let raw = capture(export)?;
    let json: serde_json::Value = serde_json::from_slice(&raw).map_err(io::Error::other)?;
    if json.pointer("/info/id").and_then(serde_json::Value::as_str) != Some(id) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp =
        std::env::temp_dir().join(format!("krill-session-{}-{nonce}.json", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&raw)?;
        drop(file);
        let mut import = command((!target.host_default).then(|| Path::new(&target.profile_dir)));
        import.arg("import").arg(&temp);
        capture(import)?;
        Ok(())
    })();
    fs::remove_file(temp).ok();
    result
}

fn capture(mut command: Command) -> io::Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let pipe = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        let result = pipe
            .take(32 * 1024 * 1024 + 1)
            .read_to_end(&mut raw)
            .map(|_| raw);
        tx.send(result).ok();
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            None => {
                child.kill().ok();
                child.wait().ok();
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
    };
    if !status.success() {
        return Err(io::Error::other("OpenCode conversation transfer failed"));
    }
    let raw = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(io::Error::other)??;
    if raw.len() > 32 * 1024 * 1024 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn opencode_export_import_uses_each_accounts_data_home_and_orcas_database_name() {
        use std::os::unix::fs::PermissionsExt as _;
        let root =
            std::env::temp_dir().join(format!("krill-opencode-handoff-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let from = root.join("source account");
        let to = root.join("target account");
        for dir in [&from, &to] {
            fs::create_dir_all(dir.join("data/opencode")).unwrap();
        }
        fs::write(from.join("data/opencode/auth.json"), "source credentials").unwrap();
        fs::write(to.join("data/opencode/auth.json"), "selected credentials").unwrap();
        let exe = root.join("opencode");
        fs::write(
            &exe,
            r#"#!/bin/sh
[ "$OPENCODE_DB" = opencode.db ] || exit 3
case "$1" in
export)
  [ "$(cat "$XDG_DATA_HOME/opencode/auth.json")" = 'source credentials' ] || exit 4
  printf '{"info":{"id":"ses_fixture"},"messages":[]}'
  ;;
import)
  [ "$(cat "$XDG_DATA_HOME/opencode/auth.json")" = 'selected credentials' ] || exit 5
  cp "$2" "$XDG_DATA_HOME/imported.json"
  ;;
*) exit 6;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        let source = LaunchAccount {
            id: "opencode-source".into(),
            env_key: "OPENCODE_CONFIG_DIR".into(),
            dir: from.display().to_string(),
        };
        let target = AccountInfo {
            id: "opencode-target".into(),
            provider: ProviderKind::OpenCode,
            label: "Target".into(),
            email: None,
            profile_dir: to.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        opencode_with_exe(
            &exe,
            std::ffi::OsStr::new("/usr/bin:/bin"),
            &source,
            &target,
            "ses_fixture",
            b"",
        )
        .unwrap();
        let imported: serde_json::Value =
            serde_json::from_slice(&fs::read(to.join("data/imported.json")).unwrap()).unwrap();
        assert_eq!(
            imported
                .pointer("/info/id")
                .and_then(serde_json::Value::as_str),
            Some("ses_fixture")
        );
        assert_eq!(
            fs::read_to_string(to.join("data/opencode/auth.json")).unwrap(),
            "selected credentials"
        );
        assert!(
            opencode_with_exe(
                &exe,
                std::ffi::OsStr::new("/usr/bin:/bin"),
                &source,
                &target,
                "different_session",
                b""
            )
            .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_bridge_verifies_identity_preserves_auth_and_rejects_conflicts() {
        let root = std::env::temp_dir().join(format!("krill-handoff-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let from = root.join("from");
        let to = root.join("to");
        fs::create_dir_all(from.join("sessions/2026/10/20")).unwrap();
        fs::create_dir_all(&to).unwrap();
        let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let name = format!("sessions/2026/10/20/rollout-date-{id}.jsonl");
        fs::write(
            from.join(&name),
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
        )
        .unwrap();
        fs::write(from.join("auth.json"), "old credentials").unwrap();
        fs::write(to.join("auth.json"), "selected credentials").unwrap();
        let source = LaunchAccount {
            id: "codex-old".into(),
            env_key: "CODEX_HOME".into(),
            dir: from.display().to_string(),
        };
        let target = AccountInfo {
            id: "codex-new".into(),
            provider: ProviderKind::Codex,
            label: "New".into(),
            email: None,
            profile_dir: to.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        prepare(ProviderKind::Codex, &root, &source, &target, id, b"").unwrap();
        assert_eq!(
            fs::read(to.join(&name)).unwrap(),
            fs::read(from.join(&name)).unwrap()
        );
        assert_eq!(
            fs::read_to_string(to.join("auth.json")).unwrap(),
            "selected credentials"
        );
        prepare(ProviderKind::Codex, &root, &source, &target, id, b"").unwrap();
        fs::remove_file(to.join(&name)).unwrap();
        fs::copy(from.join(&name), to.join(&name)).unwrap();
        assert!(
            matches!(prepare(ProviderKind::Codex, &root, &source, &target, id, b""), Err(error) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        fs::remove_file(to.join(&name)).unwrap();
        fs::write(to.join(&name), "conflicting conversation").unwrap();
        assert!(prepare(ProviderKind::Codex, &root, &source, &target, id, b"").is_err());
        assert!(fs::read_to_string(from.join(&name)).unwrap().contains(id));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn claude_transcript_search_skips_nested_subagent_workflow_dirs() {
        // Claude Code workflow subagents leave `<project>/<sid>/subagents/workflows/wf_*`, one level
        // below the search depth. Siblings on both sides keep the test order-independent.
        let root =
            std::env::temp_dir().join(format!("krill-deep-transcript-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let projects = root.join("projects");
        for project in ["a-deep", "z-deep"] {
            let deep = projects.join(project).join("sid/subagents/workflows/wf_1");
            fs::create_dir_all(&deep).unwrap();
            fs::write(deep.join("agent.jsonl"), "{}").unwrap();
        }
        let id = "3b71560c-6c71-4dce-86d0-5ce025eac068";
        let wanted = projects.join("m-target").join(format!("{id}.jsonl"));
        fs::create_dir_all(wanted.parent().unwrap()).unwrap();
        fs::write(&wanted, format!("{{\"sessionId\":\"{id}\"}}\n")).unwrap();
        assert_eq!(
            find_transcript(&projects, ProviderKind::Claude, id).unwrap(),
            Some(wanted)
        );
        assert_eq!(
            find_transcript(&projects, ProviderKind::Claude, "missing").unwrap(),
            None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn claude_transcript_search_does_not_open_unrelated_subagent_dirs() {
        use std::os::unix::fs::PermissionsExt as _;

        let root =
            std::env::temp_dir().join(format!("krill-unreadable-subagent-{}", std::process::id()));
        let subagents = root.join("project/sid/subagents");
        fs::create_dir_all(&subagents).unwrap();
        fs::set_permissions(&subagents, fs::Permissions::from_mode(0o000)).unwrap();
        let result = find_transcript(&root, ProviderKind::Claude, "missing");
        // Restore permissions even when the search regresses, so fixture cleanup succeeds.
        fs::set_permissions(&subagents, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(result.unwrap(), None);
    }

    #[test]
    fn same_cwd_sessions_keep_distinct_bound_ids_and_bound_rollout_path_uses_metadata() {
        use krill_proto::agent::Permission;
        let root = std::env::temp_dir().join(format!("kas-identity-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let from = root.join("from");
        let to = root.join("to");
        fs::create_dir_all(from.join("sessions/2026/10/20")).unwrap();
        fs::create_dir_all(&to).unwrap();
        let source = LaunchAccount {
            id: "codex-source".into(),
            env_key: "CODEX_HOME".into(),
            dir: from.display().to_string(),
        };
        let target = AccountInfo {
            id: "codex-target".into(),
            provider: ProviderKind::Codex,
            label: "Target".into(),
            email: None,
            profile_dir: to.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        let mut sessions = Vec::new();
        for id in ["conversation-one", "conversation-two"] {
            let path = from.join(format!("sessions/2026/10/20/rollout-date-{id}.jsonl"));
            fs::write(&path, format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"/same/project\"}}}}\n")).unwrap();
            sessions.push(StoredLaunch {
                profile: "codex".into(),
                permission: Permission::Manual,
                session_id: Some(id.into()),
                transcript_path: Some(path.display().to_string()),
                cwd: b"/same/project".to_vec(),
                hibernation_blocked: false,
                account: Some(source.clone()),
                bot_instructions: None,
                launched_at: None,
            });
        }
        for stored in &sessions {
            let id = session_id(ProviderKind::Codex, stored).unwrap();
            assert_eq!(Some(&id), stored.session_id.as_ref());
            let prepared = prepare(
                ProviderKind::Codex,
                &root,
                &source,
                &target,
                &id,
                &stored.cwd,
            )
            .unwrap();
            prepared.verify().unwrap();
            let path = prepared.path.as_ref().unwrap();
            assert_eq!(file_session_id(path, ProviderKind::Codex).unwrap(), id);
            fs::remove_file(path).unwrap();
            assert_eq!(
                prepared.verify().unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        let mut path_only = sessions[0].clone();
        path_only.session_id = None;
        assert_eq!(
            session_id(ProviderKind::Codex, &path_only).unwrap(),
            "conversation-one"
        );
        path_only.transcript_path = None;
        assert_eq!(
            session_id(ProviderKind::Codex, &path_only)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bound_transcript_rejects_conflicting_metadata_and_same_profile_requires_file() {
        use krill_proto::agent::Permission;
        let root = std::env::temp_dir().join(format!("kas-bound-file-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("bound.jsonl");
        let stored = StoredLaunch {
            profile: "codex".into(),
            permission: Permission::Manual,
            session_id: None,
            transcript_path: Some(path.display().to_string()),
            cwd: b"/same/project".to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        assert_eq!(
            session_id(ProviderKind::Codex, &stored).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs::write(&path, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"one\"}}\n{\"type\":\"session_meta\",\"payload\":{\"id\":\"two\"}}\n").unwrap();
        assert_eq!(
            session_id(ProviderKind::Codex, &stored).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::write(&path, "{\"type\":\"session_meta\",\"payload\":{\"id\":\"one\",\"forked_from_id\":\"two\"}}\n{\"type\":\"session_meta\",\"payload\":{\"id\":\"two\"}}\n").unwrap();
        assert_eq!(session_id(ProviderKind::Codex, &stored).unwrap(), "one");
        fs::write(&path, "{\"sessionId\":\"claude-one\"}\n").unwrap();
        assert_eq!(
            session_id(ProviderKind::Claude, &stored).unwrap(),
            "claude-one"
        );
        let source = LaunchAccount {
            id: "codex-source".into(),
            env_key: "CODEX_HOME".into(),
            dir: root.display().to_string(),
        };
        let target = AccountInfo {
            id: "codex-target".into(),
            provider: ProviderKind::Codex,
            label: "Target".into(),
            email: None,
            profile_dir: root.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        assert!(
            prepare(
                ProviderKind::Codex,
                &root,
                &source,
                &target,
                "missing",
                b"/same/project"
            )
            .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod bound_path_tests {
    use super::*;

    #[test]
    fn bound_path_preserves_relative_layout_and_rejects_other_profiles() {
        let root = std::env::temp_dir().join(format!("kas-bound-path-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let from = root.join("from");
        let to = root.join("to");
        let path = from.join("sessions/2026/10/23/rollout-known.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::create_dir_all(&to).unwrap();
        fs::write(&path, r#"{"type":"session_meta","payload":{"id":"known"}}"#).unwrap();
        // The bound path works without a filename-derived ID and avoids scanning unrelated trees.
        let source = LaunchAccount {
            id: "source".into(),
            env_key: "CODEX_HOME".into(),
            dir: from.display().to_string(),
        };
        let target = AccountInfo {
            id: "target".into(),
            provider: ProviderKind::Codex,
            label: "Target".into(),
            email: None,
            profile_dir: to.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        prepare_bound(
            ProviderKind::Codex,
            &root,
            None,
            &source,
            &target,
            "known",
            b"",
            path.to_str(),
        )
        .unwrap()
        .verify()
        .unwrap();
        let relative = path.strip_prefix(&from).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            fs::read(to.join(relative)).unwrap()
        );
        #[cfg(unix)]
        {
            let alias = root.join("source-alias");
            std::os::unix::fs::symlink(&from, &alias).unwrap();
            let alias_source = LaunchAccount {
                dir: alias.display().to_string(),
                ..source.clone()
            };
            prepare_bound(
                ProviderKind::Codex,
                &root,
                None,
                &alias_source,
                &target,
                "known",
                b"",
                path.to_str(),
            )
            .unwrap()
            .verify()
            .unwrap();
        }
        let foreign = root.join("foreign.jsonl");
        fs::write(&foreign, fs::read(&path).unwrap()).unwrap();
        assert!(
            matches!(prepare_bound(ProviderKind::Codex, &root, None, &source, &target, "known", b"", foreign.to_str()), Err(e) if e.kind() == io::ErrorKind::InvalidData)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bound_path_inside_project_junction_or_link_prepares_relative_layout() {
        let root = std::env::temp_dir().join(format!("kas-proj-link-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let from = root.join("from");
        let to = root.join("to");
        let external = root.join("external-proj");
        fs::create_dir_all(from.join("projects")).unwrap();
        fs::create_dir_all(&to).unwrap();
        fs::create_dir_all(&external).unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&external, from.join("projects/proj-a")).unwrap();
        #[cfg(not(unix))]
        fs::create_dir_all(from.join("projects/proj-a")).unwrap();

        let id = "11111111-2222-4333-8444-555555555555";
        let path = from.join("projects/proj-a").join(format!("{id}.jsonl"));
        fs::write(&path, format!("{{\"sessionId\":\"{id}\"}}\n")).unwrap();

        let source = LaunchAccount {
            id: "source".into(),
            env_key: "CLAUDE_CONFIG_DIR".into(),
            dir: from.display().to_string(),
        };
        let target = AccountInfo {
            id: "target".into(),
            provider: ProviderKind::Claude,
            label: "Target".into(),
            email: None,
            profile_dir: to.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        prepare_bound(
            ProviderKind::Claude,
            &root,
            None,
            &source,
            &target,
            id,
            b"",
            path.to_str(),
        )
        .unwrap()
        .verify()
        .unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            fs::read(to.join("projects/proj-a").join(format!("{id}.jsonl"))).unwrap()
        );
        // A file symlink claiming to sit under `projects/` must still be rejected.
        #[cfg(unix)]
        {
            let outside = root.join("outside.jsonl");
            fs::write(&outside, format!("{{\"sessionId\":\"{id}\"}}\n")).unwrap();
            let symlinked = from.join("projects/proj-a/linked.jsonl");
            std::os::unix::fs::symlink(&outside, &symlinked).unwrap();
            assert!(matches!(
                prepare_bound(
                    ProviderKind::Claude,
                    &root,
                    None,
                    &source,
                    &target,
                    id,
                    b"",
                    symlinked.to_str(),
                ),
                Err(e) if e.kind() == io::ErrorKind::InvalidData
            ));
        }
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\alice\.claude\projects")),
            Path::new(r"C:\Users\alice\.claude\projects")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\.claude")),
            Path::new(r"\\server\share\.claude")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn subagent_transcripts_are_unsupported_but_corrupt_metadata_stays_invalid() {
        let root = std::env::temp_dir().join(format!("kas-subagent-kind-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("t.jsonl");
        for (provider, body, kind) in [
            (
                ProviderKind::Codex,
                r#"{"type":"session_meta","payload":{"id":"child","source":{"subagent":{}}}}"#,
                io::ErrorKind::Unsupported,
            ),
            (
                ProviderKind::Claude,
                r#"{"sessionId":"child","isSidechain":true}"#,
                io::ErrorKind::Unsupported,
            ),
            (
                ProviderKind::Claude,
                "{\"sessionId\":\"one\"}\n{\"sessionId\":\"two\"}",
                io::ErrorKind::InvalidData,
            ),
        ] {
            fs::write(&path, body).unwrap();
            assert_eq!(
                file_session_id(&path, provider).unwrap_err().kind(),
                kind,
                "{body}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn claude_transcript_check_and_stale_handoff_temp_sweep_work() {
        let root =
            std::env::temp_dir().join(format!("kas-claude-has-transcript-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let profile = root.join("claude-profile");
        let projects = profile.join("projects/work");
        fs::create_dir_all(&projects).unwrap();
        let transcript = projects.join("11111111-2222-4333-8444-555555555555.jsonl");
        let source = LaunchAccount {
            id: "claude-a".into(),
            env_key: "CLAUDE_CONFIG_DIR".into(),
            dir: profile.to_string_lossy().into_owned(),
        };
        let mut stored = StoredLaunch {
            profile: "claude".into(),
            permission: krill_proto::agent::Permission::Yolo,
            session_id: Some("11111111-2222-4333-8444-555555555555".into()),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            cwd: Vec::new(),
            account: Some(source.clone()),
            hibernation_blocked: false,
            bot_instructions: None,
            launched_at: None,
        };
        assert!(!has_claude_transcript(&root, Some(&source), &stored));
        fs::write(&transcript, b"").unwrap();
        assert!(!has_claude_transcript(&root, Some(&source), &stored));
        fs::write(
            &transcript,
            r#"{"sessionId":"99999999-2222-4333-8444-555555555555"}"#,
        )
        .unwrap();
        assert!(!has_claude_transcript(&root, Some(&source), &stored));
        fs::write(
            &transcript,
            r#"{"sessionId":"11111111-2222-4333-8444-555555555555"}"#,
        )
        .unwrap();
        assert!(has_claude_transcript(&root, Some(&source), &stored));
        stored.transcript_path = None;
        assert!(has_claude_transcript(&root, Some(&source), &stored));

        let stale_tmp = root.join(".account-handoffs.json.tmp.999999.0");
        let live_tmp = root.join(format!(
            ".account-handoffs.json.tmp.{}.0",
            std::process::id()
        ));
        fs::write(&stale_tmp, b"{}").unwrap();
        fs::write(&live_tmp, b"{}").unwrap();
        assert_eq!(super::super::load(Some(&root)).len(), 0);
        assert!(!stale_tmp.exists());
        assert!(live_tmp.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_session_id_scans_past_128k_lines_and_preserves_would_block_on_incomplete_line() {
        let root = std::env::temp_dir().join(format!("kas-file-sid-128k-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let claude_path = root.join("claude.jsonl");
        let filler = "{\"type\":\"summary\",\"summary\":\"x\"}\n";
        let repeat_count = (140 * 1024) / filler.len() + 1;
        let mut content = filler.repeat(repeat_count);
        content.push_str(r#"{"sessionId":"after-128k"}"#);
        content.push('\n');
        fs::write(&claude_path, content).unwrap();
        assert_eq!(
            file_session_id(&claude_path, ProviderKind::Claude).unwrap(),
            "after-128k"
        );

        let partial = root.join("partial.jsonl");
        let pad = "{\"type\":\"summary\"}\n".repeat(7_500);
        assert!(pad.len() > 130 * 1024);
        fs::write(&partial, format!("{pad}{{\"type\":\"turn_context\"")).unwrap();
        assert_eq!(
            file_session_id(&partial, ProviderKind::Claude)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn agy_prepare_bound_passes_custom_state_dir_to_preserve_refreshed_host_token() {
        let root =
            std::env::temp_dir().join(format!("kas-agy-custom-state-dir-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("custom-state");
        let prof1 = root.join("prof1");
        let prof2 = root.join("prof2");
        for dir in [&home, &prof1, &prof2] {
            fs::create_dir_all(dir.join(".gemini/antigravity-cli/conversations")).unwrap();
        }
        fs::create_dir_all(&state).unwrap();

        let id = "11111111-2222-4333-8444-555555555555";
        let db = prof1.join(format!(".gemini/antigravity-cli/conversations/{id}.db"));
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE messages (id INTEGER PRIMARY KEY, body TEXT); INSERT INTO messages (body) VALUES ('hello');").unwrap();
        drop(conn);

        let tok1_old = br#"{"auth_method":"consumer","id_token_email":"one@example.test","token":{"access_token":"tok1-old"}}"#;
        let tok1_refreshed = br#"{"auth_method":"consumer","id_token_email":"one@example.test","token":{"access_token":"tok1-refreshed"}}"#;
        let tok2 = br#"{"auth_method":"consumer","id_token_email":"two@example.test","token":{"access_token":"tok2"}}"#;
        fs::write(
            prof1.join(".gemini/antigravity-cli/antigravity-oauth-token"),
            tok1_old,
        )
        .unwrap();
        fs::write(
            prof2.join(".gemini/antigravity-cli/antigravity-oauth-token"),
            tok2,
        )
        .unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
            tok1_refreshed,
        )
        .unwrap();

        let file = accounts::AccountsFile {
            accounts: vec![
                accounts::StoredAccount {
                    id: "agy-1".into(),
                    provider: "agy".into(),
                    label: "One".into(),
                    email: Some("one@example.test".into()),
                    profile_dir: prof1.display().to_string(),
                },
                accounts::StoredAccount {
                    id: "agy-2".into(),
                    provider: "agy".into(),
                    label: "Two".into(),
                    email: Some("two@example.test".into()),
                    profile_dir: prof2.display().to_string(),
                },
            ],
            ..accounts::AccountsFile::default()
        };
        accounts::save_file(&home, Some(&state), &file).unwrap();

        let source = LaunchAccount {
            id: "agy-1".into(),
            env_key: "ANTIGRAVITY_CLI_HOME".into(),
            dir: prof1.display().to_string(),
        };
        let target = AccountInfo {
            id: "agy-2".into(),
            provider: ProviderKind::Antigravity,
            label: "Two".into(),
            email: Some("two@example.test".into()),
            profile_dir: prof2.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };

        let prepared = prepare_bound(
            ProviderKind::Antigravity,
            &home,
            Some(&state),
            &source,
            &target,
            id,
            b"",
            None,
        )
        .unwrap();
        prepared.verify().unwrap();
        assert_eq!(
            fs::read(prof1.join(".gemini/antigravity-cli/antigravity-oauth-token")).unwrap(),
            tok1_refreshed,
            "refreshed host token must be backed up using custom state_dir accounts.toml"
        );
        assert_eq!(
            fs::read(home.join(".gemini/antigravity-cli/antigravity-oauth-token")).unwrap(),
            tok2
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_agy_vault_target_uses_host_agy_one_path_and_ignores_stray_nested_dir() {
        let root =
            std::env::temp_dir().join(format!("kas-agy-native-host-path-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let host_agy = home.join(".gemini/antigravity-cli");
        let stray_nested = host_agy.join(".gemini/antigravity-cli");
        fs::create_dir_all(host_agy.join("conversations")).unwrap();

        let id = "22222222-3333-4444-8555-666666666666";
        let host_db = host_agy.join("conversations").join(format!("{id}.db"));
        let host_wal = host_agy.join("conversations").join(format!("{id}.db-wal"));
        fs::write(&host_db, b"SQLite format 3\0host-conversation-v1").unwrap();
        fs::write(&host_wal, b"initial-wal").unwrap();

        // Case 1: Clean host_agy, target mimics native Antigravity vault AccountInfo
        // (`host_default: false`, `profile_dir == ~/.gemini/antigravity-cli`).
        let source = LaunchAccount {
            id: "vault-a".into(),
            env_key: "ANTIGRAVITY_CLI_HOME".into(),
            dir: String::new(),
        };
        let target = AccountInfo {
            id: "vault-b".into(),
            provider: ProviderKind::Antigravity,
            label: "b@example.test".into(),
            email: Some("b@example.test".into()),
            profile_dir: host_agy.display().to_string(),
            active: true,
            host_default: false,
            stale: false,
            usage: krill_proto::usage::Snapshot::default(),
        };
        let prepared = prepare_bound(
            ProviderKind::Antigravity,
            &home,
            None,
            &source,
            &target,
            id,
            b"",
            None,
        )
        .unwrap();
        assert_eq!(prepared.path.as_deref(), Some(host_db.as_path()));
        assert!(
            !host_agy.join(".gemini").exists(),
            "native vault switch must never create nested .gemini/antigravity-cli"
        );
        // Simulate replacement `agy` opening host_db and updating its WAL frames.
        fs::write(&host_wal, b"replacement-agy-wal-frames-updated").unwrap();
        prepared
            .verify()
            .expect("one-path host_agy bridge must not self-collide on replacement WAL writes");

        // Case 2: Even when an earlier broken attempt left a conflicting stray nested copy
        // (and even if bound_path pointed inside it), prepare_bound ignores the stray dir.
        fs::create_dir_all(stray_nested.join("conversations")).unwrap();
        let stray_db = stray_nested.join("conversations").join(format!("{id}.db"));
        fs::write(&stray_db, b"SQLite format 3\0stale-divergent-copy").unwrap();
        let prepared2 = prepare_bound(
            ProviderKind::Antigravity,
            &home,
            None,
            &source,
            &target,
            id,
            b"",
            Some(stray_db.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(prepared2.path.as_deref(), Some(host_db.as_path()));
        fs::write(&host_wal, b"replacement-agy-wal-frames-v2").unwrap();
        prepared2.verify().unwrap();

        fs::remove_dir_all(root).unwrap();
    }
}
