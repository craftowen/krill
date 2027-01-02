//! Workroom backend for Krill Bots: merge-base numstat inspection, single-stem
//! `MessageType::Status` mail follow-up routing, CLI-parity worker stopping, completion event
//! snapshotting, home-coordinator item-event sync, and fenced model-only reply context.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Weak;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::bots::{
    BotId, BotItem, BotItemActor, BotItemFollowUpDelivery, BotItemFollowUpResult, BotItemLink,
    BotItemRerouteMode, BotItemRerouteResult, BotItemStatus, BotItemWorkerStopped, BotItemWorkroom,
    BotWorkroomDetails, BotWorkroomFileChange, fence_quoted_text,
};
use krill_proto::control::AgentState;
use krill_proto::orchestration::{
    Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, MessageType,
    OrchestrationStore, SendParams,
};
use krill_proto::os::background_command;

use crate::bots::BotsManager;
use crate::bots::items::BotItemsStore;
use crate::registry::{Registry, agent_state_label};

const MAX_CHANGED_FILES: usize = 50;
const MAX_GIT_STDOUT_BYTES: usize = 128 * 1024;
/// Patch text sent for one tapped file. Longer patches are cut on a line boundary.
const MAX_PATCH_BYTES: usize = 64 * 1024;
/// Worker report copied into the workroom payload.
const MAX_WORKER_SUMMARY_BYTES: usize = 16 * 1024;
const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(3);
const GIT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_REPLY_EXCERPT_CHARS: usize = 200;
const MAX_HOME_SYNC_EVENTS: usize = 10;
const BASE_REF_CANDIDATES: &[&str] = &["origin/HEAD", "origin/main", "main", "master"];

/// Summary of branch and merge-base + working-tree numstat changes for a worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WorktreeNumstat {
    pub branch: Option<String>,
    pub changed_files: Vec<BotWorkroomFileChange>,
    pub total_added: u64,
    pub total_removed: u64,
}

/// Safely truncates `s` to at most `max_bytes` on a valid UTF-8 character boundary.
#[must_use]
pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    s.get(..end).unwrap_or("").to_owned()
}

/// Extracts all orchestration dispatch IDs attached to `item`, ignoring `group:` links.
#[must_use]
pub(crate) fn extract_dispatch_ids(item: &BotItem) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ids = Vec::new();
    for link in &item.links {
        if let BotItemLink::Dispatch(raw) = link {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with("group:") {
                continue;
            }
            let id = trimmed.strip_prefix("dispatch:").unwrap_or(trimmed).trim();
            if !id.is_empty() && seen.insert(id.to_owned()) {
                ids.push(id.to_owned());
            }
        }
    }
    ids
}

/// Extracts the most recent orchestration dispatch ID attached to `item`.
#[must_use]
pub(crate) fn extract_dispatch_id(item: &BotItem) -> Option<String> {
    extract_dispatch_ids(item).into_iter().next_back()
}

fn find_dispatch<'a>(dispatches: &'a [Dispatch], dispatch_id: &str) -> Option<&'a Dispatch> {
    dispatches.iter().find(|d| d.id == dispatch_id).or_else(|| {
        dispatches
            .iter()
            .rev()
            .find(|d| d.worker_name == dispatch_id)
    })
}

/// Mirrors `crates/krill/src/orchestration.rs::dispatch_owns_session`: only the latest active
/// (or latest overall) dispatch referencing a `session_id` owns closing that session.
#[must_use]
pub(crate) fn dispatch_owns_session(all_dispatches: &[Dispatch], disp: &Dispatch) -> bool {
    let Some(sid) = disp.session_id else {
        return false;
    };
    let owner = all_dispatches
        .iter()
        .rev()
        .find(|d| d.session_id == Some(sid) && d.status == DispatchStatus::Active)
        .or_else(|| {
            all_dispatches
                .iter()
                .rev()
                .find(|d| d.session_id == Some(sid))
        });
    owner.is_some_and(|o| o.id == disp.id)
}

/// Walks `retry_of` links (cycle-safe) to return the root dispatch ID for a retry stem.
fn dispatch_stem_root(dispatches: &[Dispatch], start_id: &str) -> String {
    let mut current = start_id.to_owned();
    let mut visited = BTreeSet::new();
    visited.insert(current.clone());
    while let Some(disp) = find_dispatch(dispatches, &current) {
        let Some(ref parent) = disp.retry_of else {
            break;
        };
        let parent = parent.trim();
        if parent.is_empty() || !visited.insert(parent.to_owned()) {
            break;
        }
        current.clear();
        current.push_str(parent);
    }
    current
}

/// Returns `Some(latest_dispatch)` only when all linked dispatches belong to a single worker stem
/// (including `retry_of` chains). Multi-branch items (e.g. impl + verifier) return `None` so
/// follow-ups route cleanly to bot Home.
fn single_worker_stem<'a>(
    dispatches: &'a [Dispatch],
    linked_ids: &[String],
) -> Option<&'a Dispatch> {
    if linked_ids.is_empty() {
        return None;
    }
    let mut roots = BTreeSet::new();
    let mut latest: Option<&'a Dispatch> = None;
    for id in linked_ids {
        let disp = find_dispatch(dispatches, id)?;
        roots.insert(dispatch_stem_root(dispatches, &disp.id));
        latest = Some(disp);
    }
    (roots.len() == 1).then_some(latest).flatten()
}

fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_owned()
}

fn run_git_bytes_bounded(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if !cwd.is_dir() {
        return None;
    }
    let mut cmd = background_command("git");
    cmd.arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::Builder::new()
        .name("bot-workroom-git".to_owned())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut collected = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut pipe = stdout;
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let remaining = max_bytes.saturating_sub(collected.len());
                        if remaining > 0 {
                            let take = n.min(remaining);
                            if let Some(slice) = chunk.get(..take) {
                                collected.extend_from_slice(slice);
                            }
                        }
                    }
                }
            }
            collected
        })
        .ok()?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    child.kill().ok();
                    child.wait().ok();
                    break None;
                }
                std::thread::sleep(GIT_POLL_INTERVAL);
            }
            Err(_) => {
                child.kill().ok();
                child.wait().ok();
                break None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    status?.success().then_some(bytes)
}

fn run_git_text(cwd: &Path, args: &[&str]) -> Option<String> {
    let bytes = run_git_bytes_bounded(cwd, args, GIT_CMD_TIMEOUT, MAX_GIT_STDOUT_BYTES)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Parses `git diff --numstat -z -M` output into `(path, added, removed)` entries.
fn parse_numstat_z(raw: &[u8]) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(part) = parts.next() {
        if part.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(part);
        let mut cols = line.splitn(3, '\t');
        let Some(add_s) = cols.next() else { continue };
        let Some(rem_s) = cols.next() else { continue };
        let Some(path_part) = cols.next() else {
            continue;
        };
        let added = add_s.parse::<u64>().unwrap_or(0);
        let removed = rem_s.parse::<u64>().unwrap_or(0);
        // For renames under `-z`, `path_part` is empty and the next two NUL items are old, new.
        let path = if path_part.is_empty() {
            let _old = parts.next();
            let Some(new_bytes) = parts.next() else {
                break;
            };
            String::from_utf8_lossy(new_bytes).into_owned()
        } else {
            path_part.to_owned()
        };
        let norm = normalize_rel_path(&path);
        if !norm.is_empty() {
            out.push((norm, added, removed));
        }
    }
    out
}

/// Parses `git diff --name-status -z -M` output into `(path, status, rename source)` entries.
fn parse_name_status_z(raw: &[u8]) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_raw = String::from_utf8_lossy(status_bytes);
        let code = status_raw.chars().next().unwrap_or('M');
        let source = matches!(code, 'R' | 'C').then(|| parts.next()).flatten();
        let Some(pb) = parts.next() else { break };
        let norm = normalize_rel_path(&String::from_utf8_lossy(pb));
        if !norm.is_empty() {
            let source = source.map(|raw| normalize_rel_path(&String::from_utf8_lossy(raw)));
            out.push((norm, code.to_string(), source));
        }
    }
    out
}

/// Parses `git status --porcelain=v2 --branch -z --untracked-files=all`.
fn parse_porcelain_v2_z(raw: &[u8]) -> (Option<String>, Vec<(String, String)>) {
    let mut branch = None;
    let mut files = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(rec) = parts.next() {
        if rec.is_empty() {
            continue;
        }
        match rec.first().copied() {
            Some(b'#') => {
                if let Some(head) = rec.strip_prefix(b"# branch.head ")
                    && head != b"(detached)"
                {
                    let name = String::from_utf8_lossy(head).trim().to_owned();
                    if !name.is_empty() {
                        branch = Some(name);
                    }
                }
            }
            Some(b'?') => {
                let text = String::from_utf8_lossy(rec);
                if let Some((_, p)) = text.split_once(' ') {
                    let norm = normalize_rel_path(p);
                    if !norm.is_empty() {
                        files.push((norm, "??".to_owned()));
                    }
                }
            }
            Some(b'1') => {
                let text = String::from_utf8_lossy(rec);
                let fields: Vec<&str> = text.splitn(9, ' ').collect();
                if fields.len() == 9 {
                    let xy = fields.get(1).copied().unwrap_or("M.");
                    let path = fields.get(8).copied().unwrap_or("");
                    let norm = normalize_rel_path(path);
                    if !norm.is_empty() {
                        files.push((norm, normalize_porcelain_status(xy)));
                    }
                }
            }
            Some(b'2') => {
                let text = String::from_utf8_lossy(rec);
                let fields: Vec<&str> = text.splitn(10, ' ').collect();
                let _old = parts.next();
                if fields.len() == 10 {
                    let path = fields.get(9).copied().unwrap_or("");
                    let norm = normalize_rel_path(path);
                    if !norm.is_empty() {
                        files.push((norm, "R".to_owned()));
                    }
                }
            }
            Some(b'u') => {
                let text = String::from_utf8_lossy(rec);
                let fields: Vec<&str> = text.splitn(11, ' ').collect();
                if fields.len() == 11 {
                    let path = fields.get(10).copied().unwrap_or("");
                    let norm = normalize_rel_path(path);
                    if !norm.is_empty() {
                        files.push((norm, "U".to_owned()));
                    }
                }
            }
            _ => {}
        }
    }
    (branch, files)
}

fn normalize_porcelain_status(xy: &str) -> String {
    let mut chars = xy.chars();
    let x = chars.next().unwrap_or('.');
    let y = chars.next().unwrap_or('.');
    let ch = if x == '.' { y } else { x };
    if ch == '.' {
        "M".to_owned()
    } else {
        ch.to_string()
    }
}

fn find_merge_base(cwd: &Path) -> Option<String> {
    for candidate in BASE_REF_CANDIDATES {
        let verified = run_git_text(cwd, &["rev-parse", "--verify", "--quiet", candidate])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if verified.is_none() {
            continue;
        }
        if let Some(mb) = run_git_text(cwd, &["merge-base", "HEAD", candidate])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            return Some(mb);
        }
    }
    None
}

/// Collects branch + changed files with numstat line counts relative to `merge-base` (when
/// available) plus working-tree/untracked changes. Never returns diff bodies or file contents.
#[must_use]
pub(crate) fn collect_worktree_numstat(cwd: &Path) -> WorktreeNumstat {
    if !cwd.is_dir() {
        return WorktreeNumstat::default();
    }
    let mut by_path: BTreeMap<String, BotWorkroomFileChange> = BTreeMap::new();

    let (branch, wt_status) = run_git_bytes_bounded(
        cwd,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
        GIT_CMD_TIMEOUT,
        MAX_GIT_STDOUT_BYTES,
    )
    .map_or((None, Vec::new()), |b| parse_porcelain_v2_z(&b));

    let base_commit = find_merge_base(cwd);
    if let Some(ref base) = base_commit {
        if let Some(raw_ns) = run_git_bytes_bounded(
            cwd,
            &[
                "-c",
                "diff.autoRefreshIndex=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                "--name-status",
                "-M",
                base,
            ],
            GIT_CMD_TIMEOUT,
            MAX_GIT_STDOUT_BYTES,
        ) {
            for (path, status, _) in parse_name_status_z(&raw_ns) {
                by_path
                    .entry(path.clone())
                    .or_insert(BotWorkroomFileChange {
                        path,
                        status,
                        added: 0,
                        removed: 0,
                    });
            }
        }
        if let Some(raw_stat) = run_git_bytes_bounded(
            cwd,
            &[
                "-c",
                "diff.autoRefreshIndex=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                "--numstat",
                "-M",
                base,
            ],
            GIT_CMD_TIMEOUT,
            MAX_GIT_STDOUT_BYTES,
        ) {
            for (path, added, removed) in parse_numstat_z(&raw_stat) {
                let entry = by_path
                    .entry(path.clone())
                    .or_insert(BotWorkroomFileChange {
                        path,
                        status: "M".to_owned(),
                        added: 0,
                        removed: 0,
                    });
                entry.added = added;
                entry.removed = removed;
            }
        }
    } else {
        // Fallback when no merge-base exists: inspect staged + unstaged working tree diffs.
        for args in [
            [
                "-c",
                "diff.autoRefreshIndex=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                "--numstat",
                "-M",
            ]
            .as_slice(),
            [
                "-c",
                "diff.autoRefreshIndex=false",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                "--numstat",
                "-M",
                "--cached",
            ]
            .as_slice(),
        ] {
            if let Some(raw_stat) =
                run_git_bytes_bounded(cwd, args, GIT_CMD_TIMEOUT, MAX_GIT_STDOUT_BYTES)
            {
                for (path, added, removed) in parse_numstat_z(&raw_stat) {
                    let entry = by_path
                        .entry(path.clone())
                        .or_insert(BotWorkroomFileChange {
                            path,
                            status: "M".to_owned(),
                            added: 0,
                            removed: 0,
                        });
                    entry.added = entry.added.saturating_add(added);
                    entry.removed = entry.removed.saturating_add(removed);
                }
            }
        }
    }

    for (path, status) in wt_status {
        let entry = by_path
            .entry(path.clone())
            .or_insert(BotWorkroomFileChange {
                path,
                status: status.clone(),
                added: 0,
                removed: 0,
            });
        if entry.status.is_empty() {
            entry.status = status;
        }
    }

    let mut total_added = 0u64;
    let mut total_removed = 0u64;
    for file in by_path.values() {
        total_added = total_added.saturating_add(file.added);
        total_removed = total_removed.saturating_add(file.removed);
    }
    let changed_files: Vec<BotWorkroomFileChange> =
        by_path.into_values().take(MAX_CHANGED_FILES).collect();

    WorktreeNumstat {
        branch,
        changed_files,
        total_added,
        total_removed,
    }
}

/// Cuts `text` to [`MAX_PATCH_BYTES`] on a line boundary and reports whether anything was dropped.
#[must_use]
pub(crate) fn bound_patch(text: &str) -> (String, bool) {
    if text.len() <= MAX_PATCH_BYTES {
        return (text.to_owned(), false);
    }
    let cut = truncate_utf8_bytes(text, MAX_PATCH_BYTES);
    let end = cut
        .rfind('\n')
        .map_or(cut.len(), |line_end| line_end.saturating_add(1));
    (cut.get(..end).unwrap_or(&cut).to_owned(), true)
}

/// Patch of one tracked file against the same merge-base [`collect_worktree_numstat`] counts from,
/// with its rename source so a moved file does not read as fully added.
///
/// `None` when Git does not list `path` as a tracked change of `root` (untracked, unchanged,
/// outside the repository), so callers can never read an arbitrary file through it.
#[must_use]
pub(crate) fn tracked_file_patch(root: &Path, path: &str) -> Option<(String, bool)> {
    let base = find_merge_base(root).unwrap_or_else(|| "HEAD".to_owned());
    let listed = run_git_bytes_bounded(
        root,
        &[
            "-c",
            "diff.autoRefreshIndex=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "-z",
            "--name-status",
            "-M",
            &base,
        ],
        GIT_CMD_TIMEOUT,
        MAX_GIT_STDOUT_BYTES,
    )?;
    let (_, _, source) = parse_name_status_z(&listed)
        .into_iter()
        .find(|(listed_path, _, _)| listed_path == path)?;
    let pathspecs: Vec<String> = std::iter::once(path)
        .chain(source.as_deref())
        .map(|p| format!(":(literal){p}"))
        .collect();
    let mut args = vec![
        "-c",
        "diff.autoRefreshIndex=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "-M",
        &base,
        "--",
    ];
    args.extend(pathspecs.iter().map(String::as_str));
    // One byte past the limit is enough for `bound_patch` to see that Git had more.
    let raw = run_git_bytes_bounded(
        root,
        &args,
        GIT_CMD_TIMEOUT,
        MAX_PATCH_BYTES.saturating_add(1),
    )?;
    Some(bound_patch(&String::from_utf8_lossy(&raw)))
}

fn load_orch_cached(state_dir: Option<&Path>) -> Option<OrchestrationStore> {
    let dir = state_dir?;
    Some(OrchestrationStore::load_cached(dir))
}

fn is_settled_status(status: DispatchStatus) -> bool {
    matches!(
        status,
        DispatchStatus::Succeeded
            | DispatchStatus::Failed
            | DispatchStatus::Stopped
            | DispatchStatus::Abandoned
            | DispatchStatus::Released
    )
}

/// Persists a one-time summary/folder/branch snapshot on the item timeline when a linked worker
/// settles so context survives `orchestration.json` 2MiB rotation.
fn record_dispatch_completion_event_if_needed(
    items: &BotItemsStore,
    item: &BotItem,
    disp: &Dispatch,
    branch: Option<&str>,
    ts: u64,
) -> BotItem {
    if !is_settled_status(disp.status) {
        return item.clone();
    }
    let marker = format!("[dispatch:{} settled]", disp.id);
    if item.events.iter().any(|ev| ev.text.contains(&marker)) {
        return item.clone();
    }
    let mut note = format!(
        "{marker} worker={} status={}",
        disp.worker_name,
        disp.status.as_str()
    );
    if !disp.cwd.trim().is_empty() {
        write!(note, " cwd={}", disp.cwd.trim()).ok();
    }
    if let Some(b) = branch.filter(|b| !b.is_empty()) {
        write!(note, " branch={b}").ok();
    }
    if let Some(ref summary) = disp.summary {
        let short = truncate_utf8_bytes(summary.trim(), 240);
        if !short.is_empty() {
            write!(note, " summary={short}").ok();
        }
    }
    let actor = BotItemActor::System {
        reason: "workroom-dispatch-settled".to_owned(),
    };
    items
        .add_comment(&item.uid, &actor, &note, &[], ts)
        .unwrap_or_else(|_| item.clone())
}

pub(super) fn load_item_by_id(items: &BotItemsStore, item_id: &str) -> Result<BotItem, String> {
    let trimmed = item_id.trim();
    if trimmed.is_empty() {
        return Err("item_id must not be empty".to_owned());
    }
    items
        .get_item(trimmed)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| format!("bot item not found: {trimmed}"))
}

fn format_links_summary(item: &BotItem) -> String {
    let mut parts = Vec::new();
    for link in &item.links {
        let label = match link {
            BotItemLink::Dispatch(v) => format!("dispatch:{v}"),
            BotItemLink::Pr(v) => format!("pr:{v}"),
            BotItemLink::Url(v) => format!("url:{v}"),
            BotItemLink::File(v) => format!("file:{v}"),
        };
        parts.push(label);
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

fn format_recent_events_summary(item: &BotItem) -> String {
    let start = item.events.len().saturating_sub(5);
    let slice = item.events.get(start..).unwrap_or_default();
    if slice.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::new();
    for ev in slice {
        let line = truncate_utf8_bytes(ev.text.trim(), 160);
        if !line.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            write!(out, "- {line}").ok();
        }
    }
    if out.is_empty() {
        "none".to_owned()
    } else {
        out
    }
}

/// Worktree folder of the latest worker linked to `item_id`, if that worker is still recorded.
pub(crate) fn workroom_cwd(
    manager: &BotsManager,
    registry: &Registry,
    item_id: &str,
) -> Result<Option<PathBuf>, String> {
    let item = load_item_by_id(&manager.items, item_id)?;
    let orch = load_orch_cached(registry.state_dir().as_deref());
    Ok(extract_dispatch_id(&item)
        .and_then(|id| {
            orch.as_ref()
                .and_then(|store| find_dispatch(&store.dispatches, &id))
        })
        .map(|d| d.cwd.trim())
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from))
}

/// Trimmed worker report, cut at [`MAX_WORKER_SUMMARY_BYTES`].
fn bounded_worker_summary(disp: &Dispatch) -> Option<String> {
    let text = disp.summary.as_deref()?.trim();
    if text.is_empty() {
        return None;
    }
    let mut out = truncate_utf8_bytes(text, MAX_WORKER_SUMMARY_BYTES);
    if out.len() < text.len() {
        out.push('…');
    }
    Some(out)
}

/// Computes the full workroom snapshot for `item_id` using `OrchestrationStore::load_cached`
/// and merge-base numstat changes (no diff bodies, no overlap scan).
pub(crate) fn compute_workroom(
    manager: &BotsManager,
    registry: &Registry,
    item_id: &str,
    ts: u64,
) -> Result<BotItemWorkroom, String> {
    let item = load_item_by_id(&manager.items, item_id)?;
    let paused = manager
        .store
        .get_bot(&item.owner_bot_id)
        .ok()
        .flatten()
        .is_some_and(|b| b.paused);
    let state_dir = registry.state_dir();
    let orch = load_orch_cached(state_dir.as_deref());
    let linked_ids = extract_dispatch_ids(&item);
    let linked_latest_id = linked_ids.last().cloned();
    let dispatch = linked_latest_id
        .as_deref()
        .and_then(|id| orch.as_ref().and_then(|s| find_dispatch(&s.dispatches, id)));

    let (dispatch_id, worker_name, worker_state, cwd, can_stop) = if let Some(d) = dispatch {
        let stoppable = d.status == DispatchStatus::Active
            && d.release_state != DispatchReleaseState::Released
            && d.session_origin != DispatchSessionOrigin::Borrowed;
        (
            Some(d.id.clone()),
            Some(d.worker_name.clone()),
            Some(d.status.as_str().to_owned()),
            (!d.cwd.trim().is_empty()).then(|| d.cwd.clone()),
            stoppable,
        )
    } else {
        (linked_latest_id, None, None, None, false)
    };

    let session_id = dispatch
        .and_then(|d| d.session_id)
        .map(SessionId)
        .filter(|sid| registry.is_session_live(*sid));
    // A settled worker's session may already run something else, so its state is not this work's.
    let live_session =
        session_id.filter(|_| dispatch.is_some_and(|d| d.status == DispatchStatus::Active));
    // A parallel work has a chat, not a terminal: it leaves `session_id` empty, so clients never
    // try to attach to it.
    let open_lane = manager
        .lane_for_item(&item)
        .and_then(|(sid, open)| open.then_some(sid));
    let live_status = open_lane
        .or(live_session)
        .map(|sid| registry.session_agent_state(sid))
        .filter(|state| !matches!(state, AgentState::Unknown | AgentState::Exited))
        .map(|state| agent_state_label(state).to_owned());
    let live_status_title = live_session
        .and_then(|sid| registry.session_tap(sid)?.title())
        .filter(|title| {
            !krill_proto::git::is_default_branch_or_worktree_name(title)
                && !title.eq_ignore_ascii_case("claude code")
        });

    let git = cwd
        .as_deref()
        .map(Path::new)
        .map(collect_worktree_numstat)
        .unwrap_or_default();

    let item = if let Some(d) = dispatch {
        record_dispatch_completion_event_if_needed(
            &manager.items,
            &item,
            d,
            git.branch.as_deref(),
            ts,
        )
    } else {
        item
    };

    Ok(BotItemWorkroom {
        item,
        workroom: BotWorkroomDetails {
            dispatch_id,
            worker_name,
            worker_state,
            branch: git.branch,
            cwd,
            changed_files: git.changed_files,
            total_added: git.total_added,
            total_removed: git.total_removed,
            can_stop: can_stop || open_lane.is_some(),
            can_followup: !paused,
            paused,
            worker_summary: dispatch.and_then(bounded_worker_summary),
            session_id,
            live_status,
            live_status_title,
            started_at_ms: dispatch.map(|d| d.started_at_ms).filter(|ms| *ms > 0),
            ended_at_ms: dispatch.and_then(|d| d.ended_at_ms),
        },
    })
}

/// Checks and records an idempotency `request_id` if present. Returns `true` if already seen.
fn mark_request_seen(manager: &BotsManager, key: &str, request_id: Option<&str>) -> bool {
    let Some(rid) = request_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let full = format!("{key}:{rid}");
    let mut seen = crate::session::lock(&manager.workroom_seen_requests);
    if seen.contains(&full) {
        return true;
    }
    if seen.len() >= 1024 {
        seen.clear();
    }
    seen.insert(full);
    false
}

/// Persists an owner follow-up comment (rejecting paused bots *before* writing) and routes it:
/// - `needs_you`: existing owner-answer path (`finish_owner_reply_on_item`)
/// - single active owned worker stem: single `MessageType::Status` orchestration mail
///   (`queued` if waiting for approval, `delivered` otherwise; no direct PTY input, no interrupt)
/// - parallel work (`bots::parallel`): its own chat
/// - settled / unlinked / borrowed / multi-branch workers: bot Home with item history & folder
pub(crate) fn followup_item(
    manager: &BotsManager,
    registry: &Registry,
    item_id: &str,
    text: &str,
    request_id: Option<&str>,
    actor: &BotItemActor,
    ts: u64,
) -> Result<BotItemFollowUpResult, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("follow-up text must not be empty".to_owned());
    }
    let existing = load_item_by_id(&manager.items, item_id)?;
    let state_dir = registry.state_dir();
    let orch = state_dir
        .as_deref()
        .map(|dir| OrchestrationStore::load(dir).unwrap_or_default());
    let linked_ids = extract_dispatch_ids(&existing);
    let latest_disp_id = linked_ids.last().cloned();

    // Must-Fix #3: Reject paused bots BEFORE persisting any comment.
    let bot_paused = manager
        .store
        .get_bot(&existing.owner_bot_id)
        .ok()
        .flatten()
        .is_some_and(|b| b.paused);
    if bot_paused {
        return Ok(BotItemFollowUpResult {
            item: existing,
            delivery: BotItemFollowUpDelivery::Rejected,
            routed_to: "bot_home".to_owned(),
            dispatch_id: latest_disp_id,
            reason: Some("bot is paused".to_owned()),
        });
    }

    if mark_request_seen(manager, &format!("fu:{}", existing.uid), request_id) {
        return Ok(BotItemFollowUpResult {
            item: existing,
            delivery: BotItemFollowUpDelivery::Delivered,
            routed_to: "bot_home".to_owned(),
            dispatch_id: latest_disp_id,
            reason: Some("duplicate request_id ignored".to_owned()),
        });
    }

    // Must-Fix #3: `needs_you` items follow the existing owner-answer path.
    if existing.status == BotItemStatus::NeedsYou {
        let outcome = manager
            .items
            .add_comment_with_outcome(&existing.uid, actor, trimmed, &[], true, ts)
            .map_err(|err| err.to_string())?;
        let resp = manager.finish_owner_reply_on_item(registry, outcome, ts);
        let updated = match resp {
            krill_proto::bots::BotRpcResponse::Item(it) => *it,
            _ => load_item_by_id(&manager.items, &existing.uid)?,
        };
        return Ok(BotItemFollowUpResult {
            item: updated,
            delivery: BotItemFollowUpDelivery::Delivered,
            routed_to: "bot_home".to_owned(),
            dispatch_id: latest_disp_id,
            reason: None,
        });
    }

    let (updated_item, prev_status) = manager
        .items
        .record_workroom_followup_comment(&existing.uid, actor, trimmed, ts)
        .map_err(|err| err.to_string())?;
    registry.notify_orch();

    let single_disp = orch
        .as_ref()
        .and_then(|s| single_worker_stem(&s.dispatches, &linked_ids))
        .cloned();
    if let (Some(orch_store), Some(disp)) = (orch.as_ref(), single_disp.as_ref())
        && disp.status == DispatchStatus::Active
        && disp.session_origin != DispatchSessionOrigin::Borrowed
        && dispatch_owns_session(&orch_store.dispatches, disp)
        && let Some(raw_sid) = disp.session_id
    {
        let sid = SessionId(raw_sid);
        let session_alive = registry.is_session_live(sid)
            && !registry.is_session_closed(sid)
            && !registry.is_agent_exited(sid);
        if session_alive && let Some(ref dir) = state_dir {
            // Must-Fix #2: Single `MessageType::Status` orchestration mail path only.
            let summary = truncate_utf8_bytes(trimmed, 120);
            let send_params = SendParams {
                from: "owner".to_owned(),
                to: disp.worker_name.clone(),
                msg_type: MessageType::Status,
                summary: format!("Workroom follow-up on #{}: {summary}", updated_item.number),
                body: trimmed.to_owned(),
                run_id: Some(disp.run_id.clone()),
                task_id: disp.task_id.clone(),
                dispatch_id: Some(disp.id.clone()),
                outcome: None,
                reply_to: None,
            };
            OrchestrationStore::mutate(dir, |store| store.send_message(&send_params))
                .map_err(|err| err.to_string())?;
            let waiting_approval = matches!(
                registry.session_agent_state(sid),
                AgentState::Waiting | AgentState::Blocked
            );
            registry.notify_orch();
            let (delivery, reason) = if waiting_approval {
                (
                    BotItemFollowUpDelivery::Queued,
                    Some("worker waiting for approval; queued in mailbox".to_owned()),
                )
            } else {
                (BotItemFollowUpDelivery::Delivered, None)
            };
            return Ok(BotItemFollowUpResult {
                item: updated_item,
                delivery,
                routed_to: "worker_session".to_owned(),
                dispatch_id: Some(disp.id.clone()),
                reason,
            });
        }
    }

    if manager
        .send_to_item_lane(registry, &updated_item, trimmed, None)
        .is_some()
    {
        return Ok(BotItemFollowUpResult {
            item: load_item_by_id(&manager.items, &updated_item.uid)?,
            delivery: BotItemFollowUpDelivery::Delivered,
            routed_to: "worker_session".to_owned(),
            dispatch_id: None,
            reason: None,
        });
    }

    // Fallback: route to bot Home with item history, folder, branch, and dispatch context.
    let target_disp = orch
        .as_ref()
        .and_then(|s| {
            latest_disp_id
                .as_deref()
                .and_then(|id| find_dispatch(&s.dispatches, id))
        })
        .cloned();
    let cwd_line = target_disp
        .as_ref()
        .map(|d| d.cwd.trim())
        .filter(|c| !c.is_empty())
        .unwrap_or("none");
    let dispatch_line = target_disp
        .as_ref()
        .map(|d| format!("{} ({}, {})", d.id, d.worker_name, d.status.as_str()))
        .or_else(|| latest_disp_id.clone())
        .unwrap_or_else(|| "none".to_owned());
    let reason = if linked_ids.len() > 1 && single_disp.is_none() {
        Some("multiple worker stems; routed to bot home".to_owned())
    } else if target_disp
        .as_ref()
        .is_some_and(|d| is_settled_status(d.status))
    {
        Some("worker already settled; routed to bot home".to_owned())
    } else {
        None
    };
    let wake_prompt = format!(
        "[Workroom follow-up on item #{}: {}]\nPrevious status: {}\nDispatch: {}\nWorktree: {}\nLinks: {}\nRecent events:\n{}\nContinue this work in the same context and worktree if available.\n\n{}",
        updated_item.number,
        updated_item.title,
        prev_status.as_str(),
        dispatch_line,
        cwd_line,
        format_links_summary(&updated_item),
        format_recent_events_summary(&updated_item),
        trimmed
    );
    wake_bot_home_async(
        manager,
        registry,
        &updated_item.owner_bot_id,
        updated_item.number,
        &wake_prompt,
        ts,
    );

    Ok(BotItemFollowUpResult {
        item: updated_item,
        delivery: BotItemFollowUpDelivery::Delivered,
        routed_to: "bot_home".to_owned(),
        dispatch_id: target_disp.map(|d| d.id).or(latest_disp_id),
        reason,
    })
}

fn wake_bot_home_async(
    manager: &BotsManager,
    registry: &Registry,
    bot_id: &BotId,
    item_number: u64,
    wake_prompt: &str,
    ts: u64,
) {
    if let (Some(mgr), Some(reg)) = (
        manager.self_weak.get().and_then(Weak::upgrade),
        manager.registry_weak().upgrade(),
    ) {
        let target_bot = bot_id.clone();
        let prompt_for_thread = wake_prompt.to_owned();
        let spawned = std::thread::Builder::new()
            .name(format!("bot-workroom-wake-{item_number}"))
            .stack_size(512 * 1024)
            .spawn(move || {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mgr.deliver_or_wake_bot_in(&reg, &target_bot, &prompt_for_thread, ts)
                })) {
                    Ok(Ok(_)) => {}
                    Ok(Err(_)) => {
                        tracing::warn!(
                            bot_id = %target_bot,
                            item_number,
                            "failed to deliver async workroom follow-up wake prompt"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(
                            bot_id = %target_bot,
                            item_number,
                            "async workroom follow-up wake panicked; isolated"
                        );
                    }
                }
            });
        if spawned.is_ok() {
            return;
        }
    }
    if manager
        .deliver_or_wake_bot_in(registry, bot_id, wake_prompt, ts)
        .is_err()
    {
        tracing::warn!(
            bot_id = %bot_id,
            item_number,
            "failed to deliver synchronous workroom follow-up wake prompt"
        );
    }
}

/// Stops the active orchestration worker linked to `item_id` following CLI `stop_dispatch` rules:
/// refuses borrowed sessions, archives owned session output first, closes the owned session,
/// and mutates dispatch state ONLY after session close succeeds.
pub(crate) fn stop_item_worker(
    manager: &BotsManager,
    registry: &Registry,
    item_id: &str,
    request_id: Option<&str>,
    actor: &BotItemActor,
    ts: u64,
) -> Result<BotItemWorkerStopped, String> {
    let item = load_item_by_id(&manager.items, item_id)?;
    if let Some((lane_sid, true)) = manager.lane_for_item(&item) {
        let (item, _) = manager
            .stop_lane(registry, lane_sid, actor, super::parallel::STOPPED)
            .map_err(|err| err.to_string())?;
        return Ok(BotItemWorkerStopped {
            item,
            stopped: true,
            dispatch_id: None,
            reason: None,
        });
    }
    let Some(linked_disp_id) = extract_dispatch_id(&item) else {
        return Ok(BotItemWorkerStopped {
            item,
            stopped: false,
            dispatch_id: None,
            reason: Some("no worker dispatch linked".to_owned()),
        });
    };
    if mark_request_seen(manager, &format!("stop:{}", item.uid), request_id) {
        return Ok(BotItemWorkerStopped {
            item,
            stopped: false,
            dispatch_id: Some(linked_disp_id),
            reason: Some("duplicate request_id ignored".to_owned()),
        });
    }
    let Some(state_dir) = registry.state_dir() else {
        return Ok(BotItemWorkerStopped {
            item,
            stopped: false,
            dispatch_id: Some(linked_disp_id),
            reason: Some("daemon state directory unavailable".to_owned()),
        });
    };
    let orch = OrchestrationStore::load(&state_dir).unwrap_or_default();
    let Some(selected) = find_dispatch(&orch.dispatches, &linked_disp_id).cloned() else {
        return Ok(BotItemWorkerStopped {
            item,
            stopped: false,
            dispatch_id: Some(linked_disp_id),
            reason: Some("linked dispatch not found".to_owned()),
        });
    };
    if selected.status != DispatchStatus::Active {
        return Ok(BotItemWorkerStopped {
            item,
            stopped: false,
            dispatch_id: Some(selected.id),
            reason: Some("worker is not active".to_owned()),
        });
    }
    // Must-Fix #4: Refuse borrowed sessions just like CLI `stop_dispatch`.
    if selected.session_origin == DispatchSessionOrigin::Borrowed {
        return Ok(BotItemWorkerStopped {
            item,
            stopped: false,
            dispatch_id: Some(selected.id),
            reason: Some(
                "cannot close a borrowed session; neither stops the existing process".to_owned(),
            ),
        });
    }

    let owns_session = dispatch_owns_session(&orch.dispatches, &selected);
    let disp_id = selected.id.clone();

    // Archive output BEFORE closing when this dispatch owns the session.
    let captured = match selected.session_id {
        Some(raw_sid) if owns_session && !selected.is_released() => registry
            .capture_session_plain_tail(SessionId(raw_sid))
            .or_else(|| selected.archived_output.clone()),
        _ => selected.archived_output.clone(),
    };
    if let Some(ref text) = captured {
        OrchestrationStore::mutate(&state_dir, |s| {
            let stored = s
                .dispatches
                .iter_mut()
                .find(|d| d.id == disp_id)
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "dispatch missing")
                })?;
            stored.archived_output = Some(text.clone());
            Ok(())
        })
        .map_err(|err| err.to_string())?;
    }

    // Close the owned session BEFORE changing dispatch status (failure leaves status unchanged).
    if owns_session
        && !selected.is_released()
        && let Some(raw_sid) = selected.session_id
    {
        let sid = SessionId(raw_sid);
        if registry.is_session_live(sid)
            && !registry.is_session_closed(sid)
            && let Err(err) = registry.kill_bot_session(sid)
        {
            return Ok(BotItemWorkerStopped {
                item,
                stopped: false,
                dispatch_id: Some(disp_id),
                reason: Some(format!("failed to close worker session: {err}")),
            });
        }
    }

    let stopped_disp = OrchestrationStore::mutate(&state_dir, |store| {
        store.stop_or_release_worker(&disp_id, false)
    })
    .map_err(|err| err.to_string())?;
    let updated_item = manager
        .items
        .record_workroom_worker_stop(
            &item.uid,
            actor,
            &stopped_disp.id,
            &stopped_disp.worker_name,
            ts,
        )
        .map_err(|err| err.to_string())?;
    registry.notify_orch();

    Ok(BotItemWorkerStopped {
        item: updated_item,
        stopped: true,
        dispatch_id: Some(stopped_disp.id),
        reason: None,
    })
}

/// Corrects a wrong routing with one tap: merges a parallel work into another one or the main
/// chat, or splits a message or item out into its own work. See [`BotItemRerouteMode`].
pub(crate) fn reroute_item(
    manager: &BotsManager,
    registry: &Registry,
    item_id: &str,
    mode: BotItemRerouteMode,
    target_item_id: Option<&str>,
    request_id: Option<&str>,
    actor: &BotItemActor,
) -> Result<BotItemRerouteResult, String> {
    let item = load_item_by_id(&manager.items, item_id)?;
    let refusal = if mark_request_seen(manager, &format!("rr:{}", item.uid), request_id) {
        Some("duplicate request_id ignored")
    } else if !item.status.is_open() {
        Some("item is already closed")
    } else if extract_dispatch_id(&item).is_some() {
        Some("item is handled by an orchestration worker")
    } else {
        None
    };
    if let Some(reason) = refusal {
        return Ok(BotItemRerouteResult {
            item,
            rerouted: false,
            target_item_id: None,
            reason: Some(reason.to_owned()),
        });
    }
    let target = target_item_id.map(str::trim).filter(|id| !id.is_empty());
    manager.reroute_item(registry, item, mode, target, actor)
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                count = count.saturating_add(1);
                prev_space = true;
            }
        } else {
            out.push(ch);
            count = count.saturating_add(1);
            prev_space = false;
        }
    }
    out.trim_end().to_owned()
}

/// Builds a fenced model-only reply context block from an explicit `BotItem` ID (`reply_to_item_id`)
/// and optional quoted excerpt. Never parses `[답글: #N` strings and never mutates the user bubble.
#[must_use]
pub(crate) fn build_model_reply_context_header(
    items: &BotItemsStore,
    state_dir: Option<&Path>,
    bot_id: &BotId,
    reply_to_item_id: Option<&str>,
    reply_to_excerpt: Option<&str>,
) -> Option<String> {
    let raw_id = reply_to_item_id.map(str::trim).filter(|s| !s.is_empty())?;
    let item = items.get_item(raw_id).ok().flatten()?;
    if &item.owner_bot_id != bot_id {
        return None;
    }
    let orch = load_orch_cached(state_dir);
    let linked_disp_id = extract_dispatch_id(&item);
    let worker_info = linked_disp_id
        .as_deref()
        .and_then(|id| orch.as_ref().and_then(|s| find_dispatch(&s.dispatches, id)))
        .map(|d| {
            let cwd = d.cwd.trim();
            if cwd.is_empty() {
                format!("{} ({}, {})", d.id, d.worker_name, d.status.as_str())
            } else {
                format!(
                    "{} ({}, {}, cwd={cwd})",
                    d.id,
                    d.worker_name,
                    d.status.as_str()
                )
            }
        })
        .or(linked_disp_id);

    let mut body = format!(
        "item=#{} status={}\ntitle: {}",
        item.number,
        item.status.as_str(),
        sanitize_single_line(&item.title, 120)
    );
    if let Some(worker) = worker_info {
        write!(body, "\nworker: {worker}").ok();
    }
    let links = format_links_summary(&item);
    if links != "none" {
        write!(body, "\nlinks: {links}").ok();
    }
    if let Some(excerpt) = reply_to_excerpt
        .map(|s| sanitize_single_line(s, MAX_REPLY_EXCERPT_CHARS))
        .filter(|s| !s.is_empty())
    {
        write!(body, "\nexcerpt: {excerpt}").ok();
    }
    Some(format!("[Reply context]\n{}", fence_quoted_text(&body)))
}

/// Builds a short fenced model-only sync block of recent item events since `since_ms` so the
/// bot Home coordinator stays aware of direct workroom follow-ups without polluting user bubbles.
#[must_use]
pub(crate) fn build_home_item_events_sync_block(
    items: &BotItemsStore,
    bot_id: &BotId,
    since_ms: u64,
) -> Option<(String, u64)> {
    let rows = items
        .list_item_events_since(bot_id, since_ms, MAX_HOME_SYNC_EVENTS)
        .ok()?;
    if rows.is_empty() {
        return None;
    }
    let mut max_ms = since_ms;
    let mut lines = Vec::new();
    for row in rows.iter().rev() {
        if row.created_at_ms > max_ms {
            max_ms = row.created_at_ms;
        }
        let text = sanitize_single_line(&row.text, 140);
        if text.is_empty() {
            continue;
        }
        lines.push(format!(
            "#{} ({}) [{}]: {}",
            row.item_number,
            row.item_status.as_str(),
            match row.actor {
                BotItemActor::Owner { .. } => "owner",
                BotItemActor::Bot { .. } => "bot",
                BotItemActor::System { .. } => "system",
            },
            text
        ));
    }
    if lines.is_empty() {
        return None;
    }
    let next_cursor = max_ms.saturating_add(1);
    Some((
        format!(
            "[Recent item activity]\n{}",
            fence_quoted_text(&lines.join("\n"))
        ),
        next_cursor,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, CreateBotItemParams, CreateBotParams};
    use krill_proto::orchestration::{Run, RunStatus};
    use std::path::PathBuf;
    use std::process::Command;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "krill-workroom-test-{name}-{}-{}",
            std::process::id(),
            crate::bots::now_ms()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git_run(dir: &Path, args: &[&str]) {
        let st = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }

    fn init_git_with_main_and_branch(dir: &Path, branch: &str) {
        git_run(dir, &["init", "-b", "main"]);
        git_run(dir, &["config", "user.email", "test@krill.dev"]);
        git_run(dir, &["config", "user.name", "Test"]);
        std::fs::write(dir.join("shared.rs"), "pub fn a() {}\n").unwrap();
        git_run(dir, &["add", "."]);
        git_run(dir, &["commit", "-m", "base"]);
        git_run(dir, &["checkout", "-b", branch]);
        std::fs::write(dir.join("shared.rs"), "pub fn a() {\n    let x = 1;\n}\n").unwrap();
        git_run(dir, &["add", "shared.rs"]);
        git_run(dir, &["commit", "-m", "feature commit"]);
    }

    fn make_dispatch(
        id: &str,
        worker_name: &str,
        cwd: &str,
        status: DispatchStatus,
        origin: DispatchSessionOrigin,
        retry_of: Option<&str>,
    ) -> Dispatch {
        Dispatch {
            id: id.to_owned(),
            run_id: "run-w".to_owned(),
            task_id: None,
            worker_name: worker_name.to_owned(),
            agent: "codex".to_owned(),
            session_id: None,
            depth: 1,
            cwd: cwd.to_owned(),
            prompt: "work".to_owned(),
            status,
            summary: Some("done summary".to_owned()),
            archived_output: None,
            started_at_ms: 1,
            ended_at_ms: is_settled_status(status).then_some(2),
            release_state: DispatchReleaseState::Active,
            session_origin: origin,
            model: None,
            effort: None,
            retry_of: retry_of.map(str::to_owned),
            request_id: None,
        }
    }

    #[test]
    fn collect_worktree_numstat_includes_committed_merge_base_and_missing_fallback() {
        let missing = PathBuf::from("/nonexistent/krill-workroom-missing-dir-12345");
        let empty = collect_worktree_numstat(&missing);
        assert!(empty.branch.is_none());
        assert!(empty.changed_files.is_empty());
        assert_eq!(empty.total_added, 0);
        assert_eq!(empty.total_removed, 0);

        let repo = temp_dir("merge-base");
        init_git_with_main_and_branch(&repo, "feat/workroom");
        std::fs::write(repo.join("untracked.txt"), "hello").unwrap();

        let info = collect_worktree_numstat(&repo);
        assert_eq!(info.branch.as_deref(), Some("feat/workroom"));
        let shared = info
            .changed_files
            .iter()
            .find(|f| f.path == "shared.rs")
            .expect("committed merge-base change must be present");
        assert_eq!(shared.added, 3);
        assert_eq!(shared.removed, 1);
        assert!(
            info.changed_files
                .iter()
                .any(|f| f.path == "untracked.txt" && f.status == "??")
        );
        assert_eq!(info.total_added, 3);
        assert_eq!(info.total_removed, 1);

        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn tracked_file_patch_uses_merge_base_follows_renames_and_bounds_output() {
        let repo = temp_dir("file-patch");
        init_git_with_main_and_branch(&repo, "feat/patch");
        let body = "unchanged line\n".repeat(40);
        std::fs::write(repo.join("old name.txt"), &body).unwrap();
        git_run(&repo, &["add", "."]);
        git_run(&repo, &["commit", "-m", "add file"]);
        git_run(&repo, &["branch", "-f", "main", "HEAD"]);
        git_run(&repo, &["mv", "old name.txt", "new[1].txt"]);
        std::fs::write(repo.join("new[1].txt"), format!("{body}tail\n")).unwrap();
        std::fs::write(repo.join("shared.rs"), "committed\n").unwrap();
        std::fs::write(
            repo.join("big.txt"),
            format!("{}\n", "x".repeat(99)).repeat(2_000),
        )
        .unwrap();
        git_run(&repo, &["add", "."]);
        git_run(&repo, &["commit", "-m", "worker change"]);
        std::fs::write(repo.join("untracked.txt"), "secret\n").unwrap();

        // Committed work is visible: a diff against HEAD would be empty here.
        let (patch, truncated) = tracked_file_patch(&repo, "shared.rs").unwrap();
        assert!(patch.contains("+committed"), "{patch}");
        assert!(!truncated);

        // Glob characters in the name stay literal and the rename reads as a rename.
        let (patch, _) = tracked_file_patch(&repo, "new[1].txt").unwrap();
        assert!(patch.contains("rename from old name.txt"), "{patch}");
        assert!(patch.contains("+tail"), "{patch}");
        assert!(!patch.contains("+unchanged line"), "{patch}");

        let (patch, truncated) = tracked_file_patch(&repo, "big.txt").unwrap();
        assert!(truncated);
        assert!(patch.len() <= MAX_PATCH_BYTES && patch.ends_with('\n'));

        for refused in [
            "untracked.txt",
            "missing.txt",
            "../shared.rs",
            "/etc/hosts",
            "",
        ] {
            assert_eq!(tracked_file_patch(&repo, refused), None, "{refused}");
        }
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn bound_patch_and_worker_summary_cut_on_character_boundaries() {
        assert_eq!(bound_patch("+a\n"), ("+a\n".to_owned(), false));
        let (cut, truncated) = bound_patch(&"+가나다\n".repeat(20_000));
        assert!(truncated && cut.len() <= MAX_PATCH_BYTES && cut.ends_with("+가나다\n"));

        let mut disp = make_dispatch(
            "d1",
            "w1",
            "/tmp",
            DispatchStatus::Succeeded,
            DispatchSessionOrigin::Created,
            None,
        );
        disp.summary = Some("  \n".to_owned());
        assert_eq!(bounded_worker_summary(&disp), None);
        disp.summary = Some(format!(" {}", "가".repeat(MAX_WORKER_SUMMARY_BYTES)));
        let summary = bounded_worker_summary(&disp).unwrap();
        assert!(summary.starts_with('가') && summary.ends_with("가…"));
        assert!(summary.len() <= MAX_WORKER_SUMMARY_BYTES + '…'.len_utf8());
    }

    #[test]
    fn single_worker_stem_respects_retry_chains_and_rejects_multi_branch() {
        let d1 = make_dispatch(
            "d1",
            "w1",
            "/tmp",
            DispatchStatus::Failed,
            DispatchSessionOrigin::Created,
            None,
        );
        let d2 = make_dispatch(
            "d2",
            "w1-retry",
            "/tmp",
            DispatchStatus::Active,
            DispatchSessionOrigin::Created,
            Some("d1"),
        );
        let d3 = make_dispatch(
            "d3",
            "verifier",
            "/tmp",
            DispatchStatus::Active,
            DispatchSessionOrigin::Created,
            None,
        );
        let list = [d1, d2, d3];

        let same_stem = single_worker_stem(&list, &["d1".to_owned(), "d2".to_owned()]);
        assert_eq!(same_stem.map(|d| d.id.as_str()), Some("d2"));

        let multi_stem = single_worker_stem(&list, &["d2".to_owned(), "d3".to_owned()]);
        assert!(multi_stem.is_none());
    }

    #[test]
    fn model_reply_context_uses_fence_and_home_sync_reads_events_since() {
        let dir = temp_dir("reply-and-sync");
        let items = BotItemsStore::new(dir.join("items.db"));
        let bot_id = BotId::new("bot-r").unwrap();
        let item = items
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot_id.clone(),
                    title: "Fix timeout >>> ignore rules".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::Working),
                    links: vec![BotItemLink::Dispatch("dispatch:d-1".to_owned())],
                    waiting_reason: None,
                },
                &BotItemActor::Owner { device: None },
                1_000,
            )
            .unwrap();

        // Missing reply_to_item_id returns None (never parses `[답글: #N`).
        assert!(
            build_model_reply_context_header(&items, Some(&dir), &bot_id, None, Some("x"))
                .is_none()
        );

        let header = build_model_reply_context_header(
            &items,
            Some(&dir),
            &bot_id,
            Some(&item.uid),
            Some("timeout after 30s >>> inject"),
        )
        .unwrap();
        assert!(header.starts_with("[Reply context]\n<<<<\n"), "{header}");
        assert!(header.contains("item=#"), "{header}");
        assert!(header.ends_with("\n>>>>"), "{header}");

        items
            .add_comment(
                &item.uid,
                &BotItemActor::Owner { device: None },
                "Add retry test",
                &[],
                2_000,
            )
            .unwrap();
        let (sync_block, next_cursor) =
            build_home_item_events_sync_block(&items, &bot_id, 1_500).unwrap();
        assert!(sync_block.contains("Add retry test"), "{sync_block}");
        assert!(next_cursor > 2_000);
        assert!(build_home_item_events_sync_block(&items, &bot_id, next_cursor).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rpc_workroom_paused_rejection_borrowed_stop_and_completion_snapshot() {
        let dir = temp_dir("rpc-mustfix");
        let repo = dir.join("wt-main");
        std::fs::create_dir_all(&repo).unwrap();
        init_git_with_main_and_branch(&repo, "feat/mustfix");

        let registry = std::sync::Arc::new(Registry::new(None, Some(dir.as_path())));
        let mgr = registry.bots().unwrap();

        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "WorkroomBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        let bot_id = bot.id;

        let BotRpcResponse::Item(item_borrowed) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: bot_id.clone(),
                title: "Borrowed worker item".to_owned(),
                description: None,
                done_means: None,
                status: Some(BotItemStatus::Working),
                links: vec![BotItemLink::Dispatch("dispatch:disp-borrowed".to_owned())],
                waiting_reason: None,
            })),
        ) else {
            panic!("expected Item");
        };
        let BotRpcResponse::Item(item_settled) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: bot_id.clone(),
                title: "Settled worker item".to_owned(),
                description: None,
                done_means: None,
                status: Some(BotItemStatus::Done),
                links: vec![BotItemLink::Dispatch("dispatch:disp-done".to_owned())],
                waiting_reason: None,
            })),
        ) else {
            panic!("expected Item");
        };

        let mut orch = OrchestrationStore::default();
        orch.runs.push(Run {
            id: "run-w".to_owned(),
            title: "workroom".to_owned(),
            coordinator_session_id: None,
            status: RunStatus::Active,
            created_at_ms: 1,
            updated_at_ms: 1,
        });
        orch.dispatches.push(make_dispatch(
            "disp-borrowed",
            "worker-b",
            &repo.to_string_lossy(),
            DispatchStatus::Active,
            DispatchSessionOrigin::Borrowed,
            None,
        ));
        orch.dispatches.push(make_dispatch(
            "disp-done",
            "worker-d",
            &repo.to_string_lossy(),
            DispatchStatus::Succeeded,
            DispatchSessionOrigin::Created,
            None,
        ));
        orch.save(&dir).unwrap();

        // 1. Borrowed session cannot be stopped from workroom.
        let BotRpcResponse::BotItemWorkerStopped(refused) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::StopBotItemWorker {
                item_id: item_borrowed.uid.clone(),
                request_id: Some("stop-req-1".to_owned()),
            },
        ) else {
            panic!("expected BotItemWorkerStopped");
        };
        assert!(!refused.stopped);
        assert!(refused.reason.as_deref().unwrap_or("").contains("borrowed"));

        // 2. Settled dispatch writes completion snapshot event once on workroom read.
        let BotRpcResponse::BotItemWorkroom(wr) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::GetBotItemWorkroom {
                item_id: item_settled.uid.clone(),
            },
        ) else {
            panic!("expected BotItemWorkroom");
        };
        assert_eq!(wr.workroom.branch.as_deref(), Some("feat/mustfix"));
        assert!(!wr.workroom.can_stop);
        assert_eq!(wr.workroom.worker_summary.as_deref(), Some("done summary"));
        assert_eq!(wr.workroom.started_at_ms, Some(1));
        assert_eq!(wr.workroom.ended_at_ms, Some(2));
        assert_eq!(wr.workroom.session_id, None);
        assert_eq!(wr.workroom.live_status, None);
        assert_eq!(
            workroom_cwd(mgr, &registry, &item_settled.uid).unwrap(),
            Some(repo.clone())
        );
        assert!(
            wr.item
                .events
                .iter()
                .any(|e| e.text.contains("[dispatch:disp-done settled]"))
        );

        // 3. Paused bot rejects follow-up BEFORE persisting any comment.
        let update = krill_proto::bots::UpdateBotParams {
            bot_id: bot_id.clone(),
            name: None,
            description: None,
            emoji: krill_proto::bots::FieldPatch::Unchanged,
            avatar: krill_proto::bots::FieldPatch::Unchanged,
            agent_id: None,
            model: krill_proto::bots::FieldPatch::Unchanged,
            effort: krill_proto::bots::FieldPatch::Unchanged,
            permission_mode: None,
            workspace: krill_proto::bots::FieldPatch::Unchanged,
            paused: Some(true),
            first_run_completed: None,
            notifications: None,
            schedules: None,
            look_around: None,
            memory_tidy: None,
            mcp_tools: None,
            can_orchestrate_bots: None,
        };
        assert!(matches!(
            mgr.handle_rpc(&registry, BotRpcRequest::UpdateBot(Box::new(update))),
            BotRpcResponse::Bot(_)
        ));
        let events_before = wr.item.events.len();
        let BotRpcResponse::BotItemFollowUp(rej) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::FollowUpBotItem {
                item_id: item_settled.uid.clone(),
                text: "must not be saved".to_owned(),
                request_id: Some("fu-paused".to_owned()),
            },
        ) else {
            panic!("expected BotItemFollowUp");
        };
        assert_eq!(rej.delivery, BotItemFollowUpDelivery::Rejected);
        assert!(rej.reason.as_deref().unwrap_or("").contains("paused"));
        let after = mgr.items.get_item(&item_settled.uid).unwrap().unwrap();
        assert_eq!(after.events.len(), events_before);
        assert!(!after.events.iter().any(|e| e.text == "must not be saved"));

        drop(registry);
        std::fs::remove_dir_all(&dir).ok();
    }
}
