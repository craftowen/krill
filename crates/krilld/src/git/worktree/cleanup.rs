//! Safe policy-driven Git worktree cleanup evaluator and executor (Orca parity).
//!
//! Evaluates non-main Git worktrees against [`WorkspaceCleanupPolicy`] with fail-closed
//! safety guards: live Krill sessions, active Git operations, uncommitted/untracked files,
//! unpushed commits, and (under `AnyLocalFiles`) Git-ignored local files are never deleted
//! or archived.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::control::RemoveWorktree;
use krill_proto::orchestration::WorktreeStore;
use krill_proto::os::ffi::{OsStrExt, OsStringExt};
use krill_proto::workspace_cleanup::{
    CleanupAction, CleanupKeepWhen, CleanupOutcome, WORKSPACE_CLEANUP_REPORT_ROW_LIMIT,
    WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT, WorkspaceCleanupCounts, WorkspaceCleanupPolicy,
    WorkspaceCleanupReport, WorkspaceCleanupRow, WorkspaceCleanupVerdict, WorktreePolicyFacts,
    evaluate_worktree_policy,
};
use krill_proto::worktree_space::{CleanupPrState, SECS_PER_DAY};

use super::{GitQueue, git, output_path, text};

const ACTIVE_GIT_OP_MARKERS: [&str; 8] = [
    "MERGE_HEAD",
    "REBASE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "index.lock",
];

/// Runtime inputs for evaluating and executing workspace cleanup on a repository.
#[derive(Debug, Clone)]
pub struct CleanupContext {
    pub policy: WorkspaceCleanupPolicy,
    pub live_session_cwds: Vec<PathBuf>,
    pub session_state_unknown: bool,
    pub pinned_worktrees: BTreeSet<PathBuf>,
    pub finished_automation_worktrees: BTreeSet<PathBuf>,
    pub released_orchestration_worktrees: BTreeSet<PathBuf>,
    pub now_unix_secs: u64,
    pub project_off: bool,
    pub state_dir: Option<PathBuf>,
}

impl Default for CleanupContext {
    fn default() -> Self {
        Self {
            policy: WorkspaceCleanupPolicy::default(),
            live_session_cwds: Vec::new(),
            session_state_unknown: false,
            pinned_worktrees: BTreeSet::new(),
            finished_automation_worktrees: BTreeSet::new(),
            released_orchestration_worktrees: BTreeSet::new(),
            now_unix_secs: now_unix_secs(),
            project_off: false,
            state_dir: None,
        }
    }
}

#[must_use]
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone)]
struct RegisteredEntry {
    path: PathBuf,
    branch: Option<String>,
    locked: bool,
}

/// Evaluates all registered Git worktrees of `repo` against `ctx.policy` without modifying disk.
pub fn evaluate_repo(
    q: &GitQueue,
    repo: &Path,
    ctx: &CleanupContext,
) -> Result<Vec<WorkspaceCleanupVerdict>, String> {
    let top = output_path(
        git(q, repo, ["rev-parse", "--show-toplevel"])?,
        "not a git repository",
    )?;
    let entries = list_entries(q, &top)?;
    let main = entries.first().ok_or("repository has no worktrees")?;
    let main_path = main.path.clone();
    let repo_name = main_path.file_name().map_or_else(
        || main_path.display().to_string(),
        |s| s.to_string_lossy().into_owned(),
    );
    let config = super::compat::read_config_with_state(&main_path, ctx.state_dir.as_deref())?;
    let wt_store = ctx
        .state_dir
        .as_deref()
        .and_then(|dir| WorktreeStore::load(dir).ok())
        .unwrap_or_default();

    let canonical_live_cwds = canonicalize_paths(&ctx.live_session_cwds);
    let canonical_pinned = canonicalize_set(&ctx.pinned_worktrees);
    let canonical_automations = canonicalize_set(&ctx.finished_automation_worktrees);
    let canonical_workers = canonicalize_set(&ctx.released_orchestration_worktrees);

    let policy = ctx.policy.normalize();
    let mut verdicts = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.iter().enumerate() {
        let is_main = idx == 0 || entry.path == main_path;
        let has_nested = entries
            .iter()
            .any(|other| other.path != entry.path && other.path.starts_with(&entry.path));
        let facts = collect_facts(
            q,
            &main_path,
            &repo_name,
            entry,
            is_main,
            has_nested,
            &config.worktree.symlinks,
            config.worktree.archive.as_deref(),
            &wt_store,
            &canonical_live_cwds,
            &canonical_pinned,
            &canonical_automations,
            &canonical_workers,
            ctx,
        );
        verdicts.push(evaluate_worktree_policy(&facts, &policy, ctx.project_off));
    }

    Ok(verdicts)
}

/// Evaluates and optionally executes policy-driven cleanup for `repo`.
///
/// When `dry_run` is `true`, no worktree is removed or archived. When `dry_run` is `false`,
/// each destructive candidate is re-checked live immediately before removal/archiving.
pub fn run_repo_cleanup(
    q: &GitQueue,
    repo: &Path,
    ctx: &CleanupContext,
    dry_run: bool,
) -> Result<WorkspaceCleanupReport, String> {
    let policy = ctx.policy.normalize();
    let verdicts = evaluate_repo(q, repo, ctx)?;

    let mut report = WorkspaceCleanupReport {
        dry_run,
        policy: policy.clone(),
        counts: WorkspaceCleanupCounts::default(),
        freed_bytes: 0,
        rows: Vec::new(),
    };

    if dry_run {
        for verdict in verdicts
            .into_iter()
            .take(WORKSPACE_CLEANUP_REPORT_ROW_LIMIT)
        {
            if verdict.action == CleanupAction::Keep {
                report.counts.kept = report.counts.kept.saturating_add(1);
            }
            report.rows.push(WorkspaceCleanupRow {
                verdict,
                outcome: CleanupOutcome::Kept,
                branch_deleted: false,
                freed_bytes: 0,
                kept_on_recheck: false,
                warnings: Vec::new(),
                error: None,
            });
        }
        return Ok(report);
    }

    let config = super::compat::read_config_with_state(repo, ctx.state_dir.as_deref())?;
    let canonical_live_cwds = canonicalize_paths(&ctx.live_session_cwds);

    for verdict in verdicts
        .into_iter()
        .take(WORKSPACE_CLEANUP_REPORT_ROW_LIMIT)
    {
        match verdict.action {
            CleanupAction::Keep => {
                report.counts.kept = report.counts.kept.saturating_add(1);
                report.rows.push(WorkspaceCleanupRow {
                    verdict,
                    outcome: CleanupOutcome::Kept,
                    branch_deleted: false,
                    freed_bytes: 0,
                    kept_on_recheck: false,
                    warnings: Vec::new(),
                    error: None,
                });
            }
            CleanupAction::Delete => {
                // Re-check live safety guards immediately before deletion.
                let (recheck_verdict, has_only_ignored) = recheck_before_action(
                    q,
                    &verdict,
                    &config.worktree.symlinks,
                    &canonical_live_cwds,
                    ctx,
                    &policy,
                );
                if recheck_verdict.action == CleanupAction::Keep {
                    report.counts.kept = report.counts.kept.saturating_add(1);
                    report.rows.push(WorkspaceCleanupRow {
                        verdict: recheck_verdict,
                        outcome: CleanupOutcome::Kept,
                        branch_deleted: false,
                        freed_bytes: 0,
                        kept_on_recheck: true,
                        warnings: Vec::new(),
                        error: None,
                    });
                    continue;
                }

                // `remove_with_state(force: false)` treats ignored files as dirty. Only pass
                // `force: true` when policy explicitly allows discarding ignored files
                // (`CleanupKeepWhen::Uncommitted`) AND re-check verified zero uncommitted,
                // untracked, active-git-op, or unpushed work.
                let allow_ignored_force =
                    policy.keep_when == CleanupKeepWhen::Uncommitted && has_only_ignored;
                let req = RemoveWorktree {
                    repo: verdict.repo.as_os_str().as_bytes().to_vec(),
                    path: verdict.path.as_os_str().as_bytes().to_vec(),
                    force: allow_ignored_force,
                };
                let lineage_key = krill_proto::orchestration::worktree_key(&verdict.path);
                match super::remove_with_state(q, &req, ctx.state_dir.as_deref()) {
                    Ok(removed) => {
                        if let Some(dir) = ctx.state_dir.as_deref() {
                            WorktreeStore::mutate(dir, |store| {
                                store.remove_worktree_lineage(&lineage_key);
                                Ok(())
                            })
                            .ok();
                        }
                        let freed = verdict.disk_bytes;
                        report.counts.removed = report.counts.removed.saturating_add(1);
                        report.freed_bytes = report.freed_bytes.saturating_add(freed);
                        report.rows.push(WorkspaceCleanupRow {
                            verdict,
                            outcome: CleanupOutcome::Removed,
                            branch_deleted: removed.branch_deleted,
                            freed_bytes: freed,
                            kept_on_recheck: false,
                            warnings: removed.warnings,
                            error: None,
                        });
                    }
                    Err(err) => {
                        report.counts.failed = report.counts.failed.saturating_add(1);
                        report.rows.push(WorkspaceCleanupRow {
                            verdict,
                            outcome: CleanupOutcome::Failed,
                            branch_deleted: false,
                            freed_bytes: 0,
                            kept_on_recheck: false,
                            warnings: Vec::new(),
                            error: Some(err),
                        });
                    }
                }
            }
            CleanupAction::Archive => {
                let (recheck_verdict, _) = recheck_before_action(
                    q,
                    &verdict,
                    &config.worktree.symlinks,
                    &canonical_live_cwds,
                    ctx,
                    &policy,
                );
                if recheck_verdict.action == CleanupAction::Keep {
                    report.counts.kept = report.counts.kept.saturating_add(1);
                    report.rows.push(WorkspaceCleanupRow {
                        verdict: recheck_verdict,
                        outcome: CleanupOutcome::Kept,
                        branch_deleted: false,
                        freed_bytes: 0,
                        kept_on_recheck: true,
                        warnings: Vec::new(),
                        error: None,
                    });
                    continue;
                }
                let archive_res = if let Some(dir) = ctx.state_dir.as_deref() {
                    let key = krill_proto::orchestration::worktree_key(&verdict.path);
                    WorktreeStore::mutate(dir, |store| {
                        store.statuses.insert(key, "archived".to_owned());
                        Ok(())
                    })
                    .map_err(|e| format!("failed to mark worktree archived: {e}"))
                } else {
                    Ok(())
                };
                match archive_res {
                    Ok(()) => {
                        report.counts.archived = report.counts.archived.saturating_add(1);
                        report.rows.push(WorkspaceCleanupRow {
                            verdict,
                            outcome: CleanupOutcome::Archived,
                            branch_deleted: false,
                            freed_bytes: 0,
                            kept_on_recheck: false,
                            warnings: Vec::new(),
                            error: None,
                        });
                    }
                    Err(err) => {
                        report.counts.failed = report.counts.failed.saturating_add(1);
                        report.rows.push(WorkspaceCleanupRow {
                            verdict,
                            outcome: CleanupOutcome::Failed,
                            branch_deleted: false,
                            freed_bytes: 0,
                            kept_on_recheck: false,
                            warnings: Vec::new(),
                            error: Some(err),
                        });
                    }
                }
            }
        }
    }

    Ok(report)
}

#[expect(
    clippy::too_many_arguments,
    reason = "gathers independent git, session, and metadata facts for policy evaluation"
)]
fn collect_facts(
    q: &GitQueue,
    main_path: &Path,
    repo_name: &str,
    entry: &RegisteredEntry,
    is_main: bool,
    has_nested_worktrees: bool,
    symlinks: &[String],
    archive_script: Option<&str>,
    wt_store: &WorktreeStore,
    canonical_live_cwds: &[PathBuf],
    canonical_pinned: &BTreeSet<PathBuf>,
    canonical_automations: &BTreeSet<PathBuf>,
    canonical_workers: &BTreeSet<PathBuf>,
    ctx: &CleanupContext,
) -> WorktreePolicyFacts {
    let name = entry.path.file_name().map_or_else(
        || entry.path.display().to_string(),
        |s| s.to_string_lossy().into_owned(),
    );
    let mut facts = WorktreePolicyFacts {
        repo: main_path.to_path_buf(),
        repo_name: repo_name.to_owned(),
        path: entry.path.clone(),
        name,
        branch: entry.branch.clone(),
        is_main,
        is_locked_or_pinned: entry.locked || set_contains_path(canonical_pinned, &entry.path),
        has_nested_worktrees,
        has_live_session: has_live_session_in(&entry.path, canonical_live_cwds),
        session_state_unknown: ctx.session_state_unknown,
        is_finished_automation_run: set_contains_path(canonical_automations, &entry.path),
        is_released_orchestration_worker: set_contains_path(canonical_workers, &entry.path),
        ..WorktreePolicyFacts::default()
    };

    if is_main || has_nested_worktrees {
        return facts;
    }

    let wt_key = krill_proto::orchestration::worktree_key(&entry.path);
    if wt_store
        .statuses
        .get(&wt_key)
        .is_some_and(|st| st.eq_ignore_ascii_case("archived"))
    {
        facts.is_already_archived = true;
    }

    let pr_merged = wt_store
        .pr_states
        .get(&wt_key)
        .and_then(|s| CleanupPrState::parse(s))
        == Some(CleanupPrState::Merged);

    let last_active_secs = wt_store
        .updated_at
        .get(&wt_key)
        .copied()
        .unwrap_or_else(|| path_mtime_secs(&entry.path, ctx.now_unix_secs));
    let elapsed_secs = ctx.now_unix_secs.saturating_sub(last_active_secs);
    facts.idle_days = u32::try_from(elapsed_secs / SECS_PER_DAY).unwrap_or(u32::MAX);
    facts.disk_bytes = approx_dir_bytes(&entry.path);

    facts.has_active_git_operation = has_active_git_operation(q, main_path, &entry.path);

    match inspect_status(q, main_path, &entry.path, symlinks) {
        Ok(status) => {
            facts.has_uncommitted_changes = status.has_uncommitted;
            facts.ignored_files = status.ignored_files;
        }
        Err(_) => {
            facts.git_status_unknown = true;
        }
    }

    match inspect_commit_relation(q, main_path, &entry.path) {
        Ok(rel) => {
            facts.is_merged = pr_merged || rel.merged_into_main;
            facts.is_unchanged_from_base = rel.unchanged_from_main;
            facts.has_unpushed_commits = rel.has_unpushed_commits;
        }
        Err(_) => {
            facts.git_status_unknown = true;
        }
    }

    if let Some(script) = archive_script {
        let trusted =
            super::is_setup_trusted(ctx.state_dir.as_deref(), main_path, script).unwrap_or(false);
        facts.has_untrusted_archive_script = !trusted;
    }

    facts
}

fn recheck_before_action(
    q: &GitQueue,
    original: &WorkspaceCleanupVerdict,
    symlinks: &[String],
    canonical_live_cwds: &[PathBuf],
    ctx: &CleanupContext,
    policy: &WorkspaceCleanupPolicy,
) -> (WorkspaceCleanupVerdict, bool) {
    let mut facts = WorktreePolicyFacts {
        repo: original.repo.clone(),
        repo_name: original.repo_name.clone(),
        path: original.path.clone(),
        name: original.name.clone(),
        branch: original.branch.clone(),
        has_live_session: has_live_session_in(&original.path, canonical_live_cwds),
        session_state_unknown: ctx.session_state_unknown,
        has_active_git_operation: has_active_git_operation(q, &original.repo, &original.path),
        // Preserve the matched rule trigger so evaluation only re-checks safety guards.
        is_merged: original.reason
            == Some(krill_proto::workspace_cleanup::CleanupRuleReason::Merged),
        is_unchanged_from_base: original.reason
            == Some(krill_proto::workspace_cleanup::CleanupRuleReason::Unchanged),
        is_finished_automation_run: original.reason
            == Some(krill_proto::workspace_cleanup::CleanupRuleReason::AutomationRun),
        is_released_orchestration_worker: original.reason
            == Some(krill_proto::workspace_cleanup::CleanupRuleReason::OrchestrationWorker),
        idle_days: krill_proto::workspace_cleanup::WORKSPACE_CLEANUP_POLICY_MAX_DAYS,
        disk_bytes: original.disk_bytes,
        ..WorktreePolicyFacts::default()
    };

    match inspect_status(q, &original.repo, &original.path, symlinks) {
        Ok(status) => {
            facts.has_uncommitted_changes = status.has_uncommitted;
            facts.ignored_files = status.ignored_files;
        }
        Err(_) => {
            facts.git_status_unknown = true;
        }
    }

    match inspect_commit_relation(q, &original.repo, &original.path) {
        Ok(rel) => {
            facts.has_unpushed_commits = rel.has_unpushed_commits;
        }
        Err(_) => {
            facts.git_status_unknown = true;
        }
    }

    let has_only_ignored = !facts.has_uncommitted_changes
        && !facts.has_active_git_operation
        && !facts.git_status_unknown
        && !facts.has_unpushed_commits
        && !facts.ignored_files.is_empty();
    let verdict = evaluate_worktree_policy(&facts, policy, ctx.project_off);
    (verdict, has_only_ignored)
}

#[derive(Debug, Default)]
struct WorktreeGitStatus {
    has_uncommitted: bool,
    ignored_files: Vec<String>,
}

fn inspect_status(
    q: &GitQueue,
    repo: &Path,
    wt: &Path,
    symlinks: &[String],
) -> Result<WorktreeGitStatus, String> {
    let mut args: Vec<OsString> = vec![
        OsString::from("-C"),
        wt.as_os_str().to_owned(),
        OsString::from("status"),
        OsString::from("--porcelain"),
        OsString::from("-z"),
        OsString::from("--untracked-files=all"),
        OsString::from("--ignored=matching"),
        OsString::from("--ignore-submodules=none"),
    ];
    let out = git(q, repo, args.drain(..))?;
    if !out.status.success() {
        return Err(text(out, "git status failed").unwrap_or_else(|e| e));
    }

    let active_symlinks: Vec<&str> = symlinks
        .iter()
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty() && is_symlink_path(wt, s))
        .collect();

    let mut result = WorktreeGitStatus::default();
    let mut iter = out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = iter.next() {
        // Rename/copy porcelain v1 -z entries emit a second NUL-delimited path (the source).
        if entry.len() >= 3
            && (matches!(entry.first(), Some(b'R' | b'C'))
                || matches!(entry.get(1), Some(b'R' | b'C')))
        {
            let _ = iter.next();
            result.has_uncommitted = true;
            continue;
        }
        if let Some(rel_bytes) = entry.strip_prefix(b"!! ") {
            let rel_str = String::from_utf8_lossy(rel_bytes);
            let trimmed = rel_str.trim_end_matches('/');
            if active_symlinks.contains(&trimmed) {
                continue;
            }
            if result.ignored_files.len() < WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT {
                result.ignored_files.push(rel_str.into_owned());
            }
        } else if let Some(rel_bytes) = entry.strip_prefix(b"?? ") {
            let rel_str = String::from_utf8_lossy(rel_bytes);
            let trimmed = rel_str.trim_end_matches('/');
            if active_symlinks.contains(&trimmed) {
                continue;
            }
            result.has_uncommitted = true;
        } else {
            result.has_uncommitted = true;
        }
    }

    Ok(result)
}

fn is_symlink_path(wt: &Path, rel: &str) -> bool {
    let p = Path::new(rel);
    if !p
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return false;
    }
    fs::symlink_metadata(wt.join(p)).is_ok_and(|m| m.file_type().is_symlink())
}

fn has_active_git_operation(q: &GitQueue, repo: &Path, wt: &Path) -> bool {
    let args: Vec<OsString> = vec![
        OsString::from("-C"),
        wt.as_os_str().to_owned(),
        OsString::from("rev-parse"),
        OsString::from("--path-format=absolute"),
        OsString::from("--git-dir"),
    ];
    let Ok(out) = git(q, repo, args) else {
        return true;
    };
    let Ok(git_dir) = output_path(out, "cannot resolve git-dir") else {
        return true;
    };
    ACTIVE_GIT_OP_MARKERS
        .iter()
        .any(|marker| git_dir.join(marker).exists())
}

#[derive(Debug, Default)]
struct CommitRelation {
    merged_into_main: bool,
    unchanged_from_main: bool,
    has_unpushed_commits: bool,
}

fn inspect_commit_relation(
    q: &GitQueue,
    main_path: &Path,
    wt: &Path,
) -> Result<CommitRelation, String> {
    let wt_head = text(
        git(
            q,
            main_path,
            [
                OsString::from("-C"),
                wt.as_os_str().to_owned(),
                OsString::from("rev-parse"),
                OsString::from("HEAD"),
            ],
        )?,
        "cannot resolve worktree HEAD",
    )?;
    let wt_head = wt_head.trim().to_owned();
    let main_head = text(
        git(q, main_path, ["rev-parse", "HEAD"])?,
        "cannot resolve main HEAD",
    )?;
    let main_head = main_head.trim().to_owned();

    let ancestor_out = git(
        q,
        main_path,
        ["merge-base", "--is-ancestor", "--", &wt_head, &main_head],
    )?;
    let merged_into_main = match ancestor_out.status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err(text(ancestor_out, "merge-base check failed").unwrap_or_else(|e| e)),
    };

    let unchanged_from_main = wt_head == main_head || merged_into_main;

    let has_unpushed_commits = if merged_into_main {
        false
    } else {
        // Not in main HEAD: check whether an upstream tracking branch has all commits.
        let upstream = git(
            q,
            main_path,
            [
                OsString::from("-C"),
                wt.as_os_str().to_owned(),
                OsString::from("rev-parse"),
                OsString::from("--abbrev-ref"),
                OsString::from("--symbolic-full-name"),
                OsString::from("@{u}"),
            ],
        )?;
        if upstream.status.success() {
            let count_out = text(
                git(
                    q,
                    main_path,
                    [
                        OsString::from("-C"),
                        wt.as_os_str().to_owned(),
                        OsString::from("rev-list"),
                        OsString::from("--count"),
                        OsString::from("@{u}..HEAD"),
                    ],
                )?,
                "cannot count unpushed commits",
            )?;
            let count = count_out
                .trim()
                .parse::<u64>()
                .map_err(|_| "invalid rev-list count".to_owned())?;
            count > 0
        } else {
            // Local commits exist ahead of main and have no upstream tracking branch.
            true
        }
    };

    Ok(CommitRelation {
        merged_into_main,
        unchanged_from_main,
        has_unpushed_commits,
    })
}

fn list_entries(q: &GitQueue, repo: &Path) -> Result<Vec<RegisteredEntry>, String> {
    let out = git(q, repo, ["worktree", "list", "--porcelain", "-z"])?;
    if !out.status.success() {
        return text(out, "git worktree list failed").map(|_| Vec::new());
    }
    let mut entries = Vec::new();
    let mut skip_current = false;
    for field in out.stdout.split(|b| *b == 0) {
        if let Some(raw_path) = field.strip_prefix(b"worktree ") {
            skip_current = raw_path
                .split(|b| *b == b'/' || *b == b'\\')
                .any(|part| part == b".krill-preparing");
            if skip_current {
                continue;
            }
            let raw = PathBuf::from(OsString::from_vec(raw_path.to_vec()));
            let path = match krill_proto::os::canonicalize(&raw) {
                Ok(real) => real,
                Err(e) if e.kind() == io::ErrorKind::NotFound => raw,
                Err(e) => return Err(format!("cannot resolve registered worktree: {e}")),
            };
            entries.push(RegisteredEntry {
                path,
                branch: None,
                locked: false,
            });
        } else if !skip_current && let Some(entry) = entries.last_mut() {
            if let Some(branch) = field.strip_prefix(b"branch refs/heads/") {
                entry.branch = Some(
                    String::from_utf8(branch.to_vec())
                        .map_err(|e| format!("branch is not UTF-8: {e}"))?,
                );
            } else if field == b"locked" || field.starts_with(b"locked ") {
                entry.locked = true;
            }
        }
    }
    Ok(entries)
}

fn canonicalize_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect()
}

fn canonicalize_set(paths: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    paths
        .iter()
        .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect()
}

fn has_live_session_in(wt: &Path, live_cwds: &[PathBuf]) -> bool {
    let wt_canon = krill_proto::os::canonicalize(wt).unwrap_or_else(|_| wt.to_path_buf());
    live_cwds.iter().any(|cwd| {
        cwd == &wt_canon
            || cwd.starts_with(&wt_canon)
            || krill_proto::path::equivalent(cwd, &wt_canon)
    })
}

fn set_contains_path(set: &BTreeSet<PathBuf>, path: &Path) -> bool {
    let canon = krill_proto::os::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    set.iter()
        .any(|item| item == &canon || krill_proto::path::equivalent(item, &canon))
}

fn path_mtime_secs(path: &Path, fallback: u64) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(fallback, |d| d.as_secs())
}

fn approx_dir_bytes(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    let mut visited: usize = 0;
    while let Some(dir) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            visited = visited.saturating_add(1);
            if visited > 20_000 {
                return total;
            }
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() && entry.file_name() != OsStr::new(".git") {
                stack.push(p);
            }
        }
    }
    total
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use krill_proto::workspace_cleanup::{
        CleanupInactiveAction, CleanupKeepCause, CleanupRule, CleanupRuleReason,
    };

    fn fixture(tag: &str) -> super::super::tests::Fixture {
        super::super::tests::Fixture::new(tag, "")
    }

    fn find_verdict<'a>(
        report: &'a WorkspaceCleanupReport,
        path: &Path,
    ) -> &'a WorkspaceCleanupVerdict {
        report
            .rows
            .iter()
            .find(|r| r.verdict.path == path)
            .map(|r| &r.verdict)
            .unwrap()
    }

    #[test]
    fn cleanup_guards_live_session_dirty_unpushed_git_op_and_ignored_files() {
        let f = fixture("cleanup-guards");
        fs::create_dir_all(&f.root).unwrap();

        // 1. Clean merged worktree (safe to delete)
        let wt_clean = f.root.join("wt-clean");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-clean",
            wt_clean.to_str().unwrap(),
        ]);
        let wt_clean = krill_proto::os::canonicalize(&wt_clean).unwrap();

        // 2. Live session worktree (must be kept)
        let wt_live = f.root.join("wt-live");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-live",
            wt_live.to_str().unwrap(),
        ]);
        let wt_live = krill_proto::os::canonicalize(&wt_live).unwrap();
        let live_subdir = wt_live.join("sub");
        fs::create_dir_all(&live_subdir).unwrap();

        // 3. Dirty worktree with uncommitted file (must be kept)
        let wt_dirty = f.root.join("wt-dirty");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-dirty",
            wt_dirty.to_str().unwrap(),
        ]);
        let wt_dirty = krill_proto::os::canonicalize(&wt_dirty).unwrap();
        fs::write(wt_dirty.join("wip.txt"), "dirty").unwrap();

        // 4. Unpushed commit worktree (must be kept)
        let wt_unpushed = f.root.join("wt-unpushed");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-unpushed",
            wt_unpushed.to_str().unwrap(),
        ]);
        let wt_unpushed = krill_proto::os::canonicalize(&wt_unpushed).unwrap();
        fs::write(wt_unpushed.join("local.txt"), "commit me").unwrap();
        let run_in = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        };
        run_in(&wt_unpushed, &["add", "."]);
        run_in(&wt_unpushed, &["commit", "-m", "unpushed local commit"]);

        // 5. Ignored local file (.env) worktree (protected under AnyLocalFiles, deletable under Uncommitted)
        fs::write(f.repo.join(".gitignore"), ".env\n").unwrap();
        f.git(&["add", ".gitignore"]);
        f.git(&["commit", "-m", "ignore env"]);
        let wt_ignored = f.root.join("wt-ignored");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-ignored",
            wt_ignored.to_str().unwrap(),
        ]);
        let wt_ignored = krill_proto::os::canonicalize(&wt_ignored).unwrap();
        fs::write(wt_ignored.join(".env"), "SECRET=1\n").unwrap();

        // 6. Active git operation (MERGE_HEAD marker)
        let wt_gitop = f.root.join("wt-gitop");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-gitop",
            wt_gitop.to_str().unwrap(),
        ]);
        let wt_gitop = krill_proto::os::canonicalize(&wt_gitop).unwrap();
        let git_dir_raw = fs::read_to_string(wt_gitop.join(".git")).unwrap();
        let git_dir = PathBuf::from(git_dir_raw.trim().strip_prefix("gitdir: ").unwrap());
        fs::write(
            git_dir.join("MERGE_HEAD"),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            inactive: CleanupRule::inactive(true, 1, CleanupInactiveAction::Delete),
            ..WorkspaceCleanupPolicy::default()
        };

        let now = now_unix_secs();
        let state = f.dir.join("state");
        fs::create_dir_all(&state).unwrap();
        // Seed old activity timestamps so inactive also matches wt_unpushed.
        WorktreeStore::mutate(&state, |store| {
            let old = now.saturating_sub(10 * SECS_PER_DAY);
            for p in [
                &wt_clean,
                &wt_live,
                &wt_dirty,
                &wt_unpushed,
                &wt_ignored,
                &wt_gitop,
            ] {
                store
                    .updated_at
                    .insert(krill_proto::orchestration::worktree_key(p), old);
            }
            Ok(())
        })
        .unwrap();

        let ctx = CleanupContext {
            policy,
            live_session_cwds: vec![live_subdir],
            now_unix_secs: now,
            state_dir: Some(state.clone()),
            ..CleanupContext::default()
        };

        // Dry-run preview must not delete anything!
        let preview = run_repo_cleanup(&f.queue, &f.repo, &ctx, true).unwrap();
        assert!(preview.dry_run);
        assert!(wt_clean.exists());
        assert_eq!(
            find_verdict(&preview, &wt_clean).action,
            CleanupAction::Delete
        );
        assert_eq!(
            find_verdict(&preview, &wt_live).keep_cause,
            Some(CleanupKeepCause::TerminalRunning)
        );
        assert_eq!(
            find_verdict(&preview, &wt_dirty).keep_cause,
            Some(CleanupKeepCause::UncommittedChanges)
        );
        assert_eq!(
            find_verdict(&preview, &wt_unpushed).keep_cause,
            Some(CleanupKeepCause::UnpushedCommits)
        );
        assert_eq!(
            find_verdict(&preview, &wt_ignored).keep_cause,
            Some(CleanupKeepCause::IgnoredFiles)
        );
        assert_eq!(
            find_verdict(&preview, &wt_ignored).ignored_files,
            vec![".env".to_owned()]
        );
        assert_eq!(
            find_verdict(&preview, &wt_gitop).keep_cause,
            Some(CleanupKeepCause::UncommittedChanges)
        );

        // Execute mode under AnyLocalFiles: deletes ONLY wt_clean.
        let applied = run_repo_cleanup(&f.queue, &f.repo, &ctx, false).unwrap();
        assert_eq!(applied.counts.removed, 1);
        assert!(!wt_clean.exists());
        assert!(wt_live.exists());
        assert!(wt_dirty.exists());
        assert!(wt_unpushed.exists());
        assert!(wt_ignored.exists());
        assert!(wt_gitop.exists());

        // Under CleanupKeepWhen::Uncommitted, ignored .env worktree is removed safely.
        let mut ctx_uncommitted = ctx;
        ctx_uncommitted.policy.keep_when = CleanupKeepWhen::Uncommitted;
        let applied2 = run_repo_cleanup(&f.queue, &f.repo, &ctx_uncommitted, false).unwrap();
        assert_eq!(applied2.counts.removed, 1);
        assert!(!wt_ignored.exists());
        assert!(wt_dirty.exists());
        assert!(wt_unpushed.exists());
        assert!(wt_live.exists());
        assert!(wt_gitop.exists());
    }

    #[test]
    fn inactive_archive_action_marks_worktree_archived_without_deleting() {
        let f = fixture("cleanup-archive");
        fs::create_dir_all(&f.root).unwrap();
        let wt = f.root.join("wt-old");
        f.git(&["worktree", "add", "-b", "feat-old", wt.to_str().unwrap()]);
        let wt = krill_proto::os::canonicalize(&wt).unwrap();

        let now = now_unix_secs();
        let state = f.dir.join("state");
        fs::create_dir_all(&state).unwrap();
        let key = krill_proto::orchestration::worktree_key(&wt);
        WorktreeStore::mutate(&state, |store| {
            store
                .updated_at
                .insert(key.clone(), now.saturating_sub(45 * SECS_PER_DAY));
            Ok(())
        })
        .unwrap();

        let policy = WorkspaceCleanupPolicy {
            inactive: CleanupRule::inactive(true, 30, CleanupInactiveAction::Archive),
            ..WorkspaceCleanupPolicy::default()
        };
        let ctx = CleanupContext {
            policy,
            now_unix_secs: now,
            state_dir: Some(state.clone()),
            ..CleanupContext::default()
        };

        let report = run_repo_cleanup(&f.queue, &f.repo, &ctx, false).unwrap();
        assert_eq!(report.counts.archived, 1);
        assert_eq!(report.counts.removed, 0);
        assert!(
            wt.exists(),
            "archiving must preserve the worktree directory"
        );
        let row = report.rows.iter().find(|r| r.verdict.path == wt).unwrap();
        assert_eq!(row.outcome, CleanupOutcome::Archived);
        assert_eq!(row.verdict.reason, Some(CleanupRuleReason::Inactive));
        let store = WorktreeStore::load(&state).unwrap();
        assert_eq!(
            store.statuses.get(&key).map(String::as_str),
            Some("archived")
        );
    }
}
