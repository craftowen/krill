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
use krill_proto::orchestration::{OrchestrationStore, WorktreeStore};
use krill_proto::os::ffi::{OsStrExt, OsStringExt};
use krill_proto::workspace_cleanup::{
    CleanupAction, CleanupKeepWhen, CleanupOutcome, CleanupRuleReason, OrchestrationWorktreeUse,
    WORKSPACE_CLEANUP_REPORT_ROW_LIMIT, WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT,
    WorkspaceCleanupCounts, WorkspaceCleanupPolicy, WorkspaceCleanupReport, WorkspaceCleanupRow,
    WorkspaceCleanupVerdict, WorktreePolicyFacts, evaluate_worktree_policy,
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
    /// Extra worktrees known to hold released dispatches. Dispatches persisted under
    /// `state_dir` are always consulted too. Either way only Krill child worktrees (recorded
    /// lineage, never the main worktree) can match the `orchestration_workers` rule.
    pub released_orchestration_worktrees: BTreeSet<PathBuf>,
    /// Extra worktrees still used by non-released dispatches; never matched as released workers.
    pub active_orchestration_worktrees: BTreeSet<PathBuf>,
    /// Extra worktrees currently held by bots (merged with `<state_dir>/bots/bots.json`).
    pub bot_held_worktrees: BTreeSet<PathBuf>,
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
            active_orchestration_worktrees: BTreeSet::new(),
            bot_held_worktrees: BTreeSet::new(),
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
    let mut bot_held = ctx.bot_held_worktrees.clone();
    if let Some(dir) = ctx.state_dir.as_deref() {
        bot_held.extend(krill_proto::workspace_cleanup::bot_held_worktrees(dir));
    }
    let canonical_bot_held = canonicalize_set(&bot_held);
    let worker_use = orchestration_worktree_use(ctx);

    let policy = ctx.policy.normalize();
    let mut verdicts = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.iter().enumerate() {
        let is_main = idx == 0 || krill_proto::path::equivalent(&entry.path, &main_path);
        let has_nested = entries.iter().any(|other| {
            !krill_proto::path::equivalent(&other.path, &entry.path)
                && krill_proto::path::within(&other.path, &entry.path)
        });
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
            &canonical_bot_held,
            &worker_use,
            ctx,
        );
        verdicts.push(evaluate_worktree_policy(&facts, &policy, ctx.project_off));
    }

    Ok(verdicts)
}

/// Collects which worktrees orchestration dispatches use: persisted dispatches under
/// `ctx.state_dir` plus the caller-supplied released/active sets.
fn orchestration_worktree_use(ctx: &CleanupContext) -> OrchestrationWorktreeUse {
    let mut usage =
        ctx.state_dir
            .as_deref()
            .map_or_else(OrchestrationWorktreeUse::default, |dir| {
                OrchestrationWorktreeUse::from_dispatches(
                    &OrchestrationStore::load(dir).unwrap_or_default().dispatches,
                )
            });
    for path in &ctx.released_orchestration_worktrees {
        usage.add_released(path);
    }
    for path in &ctx.active_orchestration_worktrees {
        usage.add_in_use(path);
    }
    usage
}

/// Evaluates and optionally executes policy-driven cleanup for `repo`.
///
/// When `dry_run` is `true`, no worktree is removed or archived. When `dry_run` is `false`,
/// each destructive candidate is re-checked live immediately before removal/archiving:
/// `live_session_cwds` is queried again right before each action (`None` means the session
/// state cannot be determined, so the worktree is kept).
pub fn run_repo_cleanup(
    q: &GitQueue,
    repo: &Path,
    ctx: &CleanupContext,
    dry_run: bool,
    live_session_cwds: &mut dyn FnMut() -> Option<Vec<PathBuf>>,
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

    let main_repo = verdicts
        .first()
        .map_or(repo, |v| v.repo.as_path())
        .to_path_buf();
    let config = super::compat::read_config_with_state(&main_repo, ctx.state_dir.as_deref())?;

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
                    config.worktree.archive.as_deref(),
                    live_session_cwds,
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

                // Permit removing ignored-only worktrees under `CleanupKeepWhen::Uncommitted`
                // via `RemoveOptions::allow_ignored` while keeping `req.force = false` so archive
                // trust, archive hook errors, and dirty-file protection remain strictly enforced.
                let allow_ignored =
                    policy.keep_when == CleanupKeepWhen::Uncommitted && has_only_ignored;
                let pr_merged = verdict.reason == Some(CleanupRuleReason::Merged)
                    && ctx
                        .state_dir
                        .as_deref()
                        .and_then(|dir| WorktreeStore::load(dir).ok())
                        .and_then(|store| {
                            store
                                .pr_states
                                .get(&krill_proto::orchestration::worktree_key(&verdict.path))
                                .and_then(|s| CleanupPrState::parse(s))
                        })
                        == Some(CleanupPrState::Merged);
                let req = RemoveWorktree {
                    repo: verdict.repo.as_os_str().as_bytes().to_vec(),
                    path: verdict.path.as_os_str().as_bytes().to_vec(),
                    force: false,
                };
                let lineage_key = krill_proto::orchestration::worktree_key(&verdict.path);
                match super::remove::remove_with_state_options(
                    q,
                    &req,
                    ctx.state_dir.as_deref(),
                    super::remove::RemoveOptions {
                        allow_ignored,
                        pr_merged,
                    },
                ) {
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
                    config.worktree.archive.as_deref(),
                    live_session_cwds,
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
    canonical_bot_held: &BTreeSet<PathBuf>,
    worker_use: &OrchestrationWorktreeUse,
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
        has_bot_hold: has_bot_hold_in(canonical_bot_held, &entry.path),
        is_finished_automation_run: set_contains_path(canonical_automations, &entry.path),
        is_released_orchestration_worker: worker_use.is_released_child_worker(
            &entry.path,
            is_main,
            wt_store,
        ),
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

    let pr_state = wt_store
        .pr_states
        .get(&wt_key)
        .and_then(|s| CleanupPrState::parse(s));
    let pr_merged = pr_state == Some(CleanupPrState::Merged);
    facts.has_open_pr = matches!(pr_state, Some(CleanupPrState::Open | CleanupPrState::Draft));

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
    archive_script: Option<&str>,
    live_session_cwds: &mut dyn FnMut() -> Option<Vec<PathBuf>>,
    ctx: &CleanupContext,
    policy: &WorkspaceCleanupPolicy,
) -> (WorkspaceCleanupVerdict, bool) {
    // Fresh session snapshot for this worktree only; an unknown state keeps the worktree.
    let (has_live_session, session_state_unknown) = match live_session_cwds() {
        Some(cwds) => (
            has_live_session_in(&original.path, &canonicalize_paths(&cwds)),
            ctx.session_state_unknown,
        ),
        None => (false, true),
    };
    let is_main = krill_proto::path::equivalent(&original.path, &original.repo);
    let wt_store = ctx
        .state_dir
        .as_deref()
        .and_then(|dir| WorktreeStore::load(dir).ok())
        .unwrap_or_default();
    let wt_key = krill_proto::orchestration::worktree_key(&original.path);
    let has_open_pr = matches!(
        wt_store
            .pr_states
            .get(&wt_key)
            .and_then(|s| CleanupPrState::parse(s)),
        Some(CleanupPrState::Open | CleanupPrState::Draft)
    );
    let mut bot_held = ctx.bot_held_worktrees.clone();
    if let Some(dir) = ctx.state_dir.as_deref() {
        bot_held.extend(krill_proto::workspace_cleanup::bot_held_worktrees(dir));
    }
    let has_bot_hold = has_bot_hold_in(&canonicalize_set(&bot_held), &original.path);
    let canonical_pinned = canonicalize_set(&ctx.pinned_worktrees);
    let (git_locked, has_nested_worktrees, entries_unknown) = match list_entries(q, &original.repo)
    {
        Ok(entries) => {
            let locked = entries
                .iter()
                .find(|e| krill_proto::path::equivalent(&e.path, &original.path))
                .is_some_and(|e| e.locked);
            let nested = entries.iter().any(|other| {
                !krill_proto::path::equivalent(&other.path, &original.path)
                    && krill_proto::path::within(&other.path, &original.path)
            });
            (locked, nested, false)
        }
        Err(_) => (false, false, true),
    };
    let is_locked_or_pinned = git_locked || set_contains_path(&canonical_pinned, &original.path);
    // A worker's worktree may have been re-used by a new dispatch since evaluation.
    let still_released_worker = original.reason == Some(CleanupRuleReason::OrchestrationWorker)
        && orchestration_worktree_use(ctx).is_released_child_worker(
            &original.path,
            is_main,
            &wt_store,
        );
    let mut facts = WorktreePolicyFacts {
        repo: original.repo.clone(),
        repo_name: original.repo_name.clone(),
        path: original.path.clone(),
        name: original.name.clone(),
        branch: original.branch.clone(),
        is_main,
        is_locked_or_pinned,
        has_nested_worktrees,
        has_live_session,
        session_state_unknown,
        has_bot_hold,
        has_open_pr,
        has_active_git_operation: has_active_git_operation(q, &original.repo, &original.path),
        git_status_unknown: entries_unknown,
        // Preserve the matched rule trigger so evaluation only re-checks safety guards.
        is_merged: original.reason == Some(CleanupRuleReason::Merged),
        is_unchanged_from_base: original.reason == Some(CleanupRuleReason::Unchanged),
        is_finished_automation_run: original.reason == Some(CleanupRuleReason::AutomationRun),
        is_released_orchestration_worker: still_released_worker,
        idle_days: if matches!(
            original.reason,
            Some(CleanupRuleReason::Unchanged | CleanupRuleReason::Inactive)
        ) {
            krill_proto::workspace_cleanup::WORKSPACE_CLEANUP_POLICY_MAX_DAYS
        } else {
            0
        },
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

    if let Some(script) = archive_script {
        let trusted = super::is_setup_trusted(ctx.state_dir.as_deref(), &original.repo, script)
            .unwrap_or(false);
        facts.has_untrusted_archive_script = !trusted;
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
        krill_proto::os::shell_path(wt).into_os_string(),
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
        krill_proto::os::shell_path(wt).into_os_string(),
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
    let wt_arg = krill_proto::os::shell_path(wt).into_os_string();
    let wt_head = text(
        git(
            q,
            main_path,
            [
                OsString::from("-C"),
                wt_arg.clone(),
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
    let is_ancestor = match ancestor_out.status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err(text(ancestor_out, "merge-base check failed").unwrap_or_else(|e| e)),
    };

    // A fresh worktree (`wt_head == main_head`) or one that only fell behind main without ever
    // committing (its HEAD is still on main's first-parent line) has nothing merged: it is
    // "unchanged", never "merged". Only a HEAD integrated through a merge commit counts here;
    // fast-forward and squash merges are detected through the recorded PR state instead.
    let merged_into_main = wt_head != main_head
        && is_ancestor
        && !on_first_parent_line(q, main_path, &wt_head, &main_head)?;

    let unchanged_from_main = wt_head == main_head || is_ancestor;

    let has_unpushed_commits = if is_ancestor {
        false
    } else {
        // Not in main HEAD: check whether an upstream tracking branch has all commits.
        let upstream = git(
            q,
            main_path,
            [
                OsString::from("-C"),
                wt_arg.clone(),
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
                        wt_arg,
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

/// Whether `wt_head` (an ancestor of `main_head`) lies on `main_head`'s first-parent line,
/// i.e. the worktree never diverged from main. The oldest commit on the first-parent walk from
/// `main_head` that is not reachable from `wt_head` has `wt_head` as its first parent exactly
/// when `wt_head` is on that line; for a merged side branch it is the fork point (or a root
/// commit with no parent, for `--allow-unrelated-histories`) instead.
fn on_first_parent_line(
    q: &GitQueue,
    main_path: &Path,
    wt_head: &str,
    main_head: &str,
) -> Result<bool, String> {
    let exclude = format!("^{wt_head}");
    let walk = text(
        git(
            q,
            main_path,
            ["rev-list", "--first-parent", main_head, exclude.as_str()],
        )?,
        "cannot walk main first-parent history",
    )?;
    let Some(oldest) = walk.lines().map(str::trim).rfind(|l| !l.is_empty()) else {
        // Nothing on main beyond `wt_head`: it never diverged.
        return Ok(true);
    };
    let parents_line = text(
        git(q, main_path, ["rev-list", "--parents", "-n", "1", oldest])?,
        "cannot resolve commit parents",
    )?;
    let first_parent = parents_line.split_whitespace().nth(1);
    Ok(first_parent == Some(wt_head))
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
    live_cwds
        .iter()
        .any(|cwd| krill_proto::path::within(cwd, &wt_canon))
}

fn has_bot_hold_in(canonical_bot_held: &BTreeSet<PathBuf>, wt: &Path) -> bool {
    let wt_canon = krill_proto::os::canonicalize(wt).unwrap_or_else(|_| wt.to_path_buf());
    canonical_bot_held
        .iter()
        .any(|bot_dir| krill_proto::path::within(bot_dir, &wt_canon))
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

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if (meta.file_attributes() & 0x0400) != 0 {
            return true;
        }
    }
    false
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
            if is_symlink_or_reparse(&meta) {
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
    use krill_proto::workspace_cleanup::{CleanupInactiveAction, CleanupKeepCause, CleanupRule};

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

        // 1. Clean merged worktree (commit on branch + non-FF merge into main -> safe to delete)
        let wt_clean = f.root.join("wt-clean");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-clean",
            wt_clean.to_str().unwrap(),
        ]);
        let wt_clean = krill_proto::os::canonicalize(&wt_clean).unwrap();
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
        fs::write(wt_clean.join("merged.txt"), "done\n").unwrap();
        run_in(&wt_clean, &["add", "."]);
        run_in(&wt_clean, &["commit", "-m", "feat-clean work"]);
        f.git(&["merge", "--no-ff", "-m", "merge feat-clean", "feat-clean"]);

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
        let mut live_cb = || Some(ctx.live_session_cwds.clone());
        let preview = run_repo_cleanup(&f.queue, &f.repo, &ctx, true, &mut live_cb).unwrap();
        assert!(preview.dry_run);
        assert!(wt_clean.exists());
        assert_eq!(
            find_verdict(&preview, &wt_clean).action,
            CleanupAction::Delete
        );
        assert_eq!(
            find_verdict(&preview, &wt_clean).reason,
            Some(CleanupRuleReason::Merged)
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
        let applied = run_repo_cleanup(&f.queue, &f.repo, &ctx, false, &mut live_cb).unwrap();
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
        let mut live_cb2 = || Some(ctx_uncommitted.live_session_cwds.clone());
        let applied2 =
            run_repo_cleanup(&f.queue, &f.repo, &ctx_uncommitted, false, &mut live_cb2).unwrap();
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

        let mut no_live = || Some(Vec::new());
        let report = run_repo_cleanup(&f.queue, &f.repo, &ctx, false, &mut no_live).unwrap();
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

    #[test]
    fn fresh_and_behind_main_worktrees_are_not_counted_as_merged() {
        let f = fixture("cleanup-fresh-not-merged");
        fs::create_dir_all(&f.root).unwrap();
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

        // Untouched worktree created before main advances and another branch merges.
        let wt_behind = f.root.join("wt-behind");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-behind",
            wt_behind.to_str().unwrap(),
        ]);
        let wt_behind = krill_proto::os::canonicalize(&wt_behind).unwrap();

        // Advance main linearly, then merge a separate feature branch with --no-ff.
        fs::write(f.repo.join("main-advance.txt"), "m\n").unwrap();
        f.git(&["add", "."]);
        f.git(&["commit", "-m", "advance main"]);

        let wt_merged = f.root.join("wt-merged");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-merged",
            wt_merged.to_str().unwrap(),
        ]);
        let wt_merged = krill_proto::os::canonicalize(&wt_merged).unwrap();
        fs::write(wt_merged.join("feature.txt"), "f\n").unwrap();
        run_in(&wt_merged, &["add", "."]);
        run_in(&wt_merged, &["commit", "-m", "feature commit"]);
        f.git(&["merge", "--no-ff", "-m", "merge feat-merged", "feat-merged"]);

        // Fresh worktree at current main HEAD (wt_head == main_head).
        let wt_fresh = f.root.join("wt-fresh");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-fresh",
            wt_fresh.to_str().unwrap(),
        ]);
        let wt_fresh = krill_proto::os::canonicalize(&wt_fresh).unwrap();

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };
        let ctx = CleanupContext {
            policy,
            ..CleanupContext::default()
        };
        let mut no_live = || Some(Vec::new());
        let report = run_repo_cleanup(&f.queue, &f.repo, &ctx, true, &mut no_live).unwrap();
        assert_eq!(
            find_verdict(&report, &wt_fresh).action,
            CleanupAction::Keep,
            "fresh worktree (wt_head == main_head) must not be treated as merged"
        );
        assert_eq!(
            find_verdict(&report, &wt_behind).action,
            CleanupAction::Keep,
            "untouched behind-main worktree must not be treated as merged"
        );
        assert_eq!(
            find_verdict(&report, &wt_merged).action,
            CleanupAction::Delete
        );
        assert_eq!(
            find_verdict(&report, &wt_merged).reason,
            Some(CleanupRuleReason::Merged)
        );
    }

    #[test]
    fn orchestration_worker_rule_protects_main_ordinary_and_in_use_worktrees() {
        let f = fixture("cleanup-orch-worker-safety");
        fs::create_dir_all(&f.root).unwrap();
        let main_canon = krill_proto::os::canonicalize(&f.repo).unwrap();

        let wt_ordinary = f.root.join("wt-ordinary");
        let wt_child_busy = f.root.join("wt-child-busy");
        let wt_child_done = f.root.join("wt-child-done");
        for (wt, branch) in [
            (&wt_ordinary, "feat-ordinary"),
            (&wt_child_busy, "feat-child-busy"),
            (&wt_child_done, "feat-child-done"),
        ] {
            f.git(&["worktree", "add", "-b", branch, wt.to_str().unwrap()]);
        }
        let wt_ordinary = krill_proto::os::canonicalize(&wt_ordinary).unwrap();
        let wt_child_busy = krill_proto::os::canonicalize(&wt_child_busy).unwrap();
        let wt_child_done = krill_proto::os::canonicalize(&wt_child_done).unwrap();

        let state = f.dir.join("state");
        fs::create_dir_all(&state).unwrap();
        // Record Krill child lineage ONLY for the two child worktrees, not wt_ordinary.
        WorktreeStore::mutate(&state, |store| {
            store.set_parent(
                &wt_child_busy.to_string_lossy(),
                Some(&main_canon.to_string_lossy()),
            )?;
            store.set_parent(
                &wt_child_done.to_string_lossy(),
                Some(&main_canon.to_string_lossy()),
            )?;
            Ok(())
        })
        .unwrap();

        // Persist dispatches: released on main, ordinary, child_busy, child_done; active on child_busy.
        OrchestrationStore::mutate(&state, |store| {
            let run = store.create_run("cleanup-safety", None)?;
            let mut release_in = |name: &str, dir: &Path| -> io::Result<()> {
                let d = store.start_worker(
                    &run.id,
                    None,
                    name,
                    "claude",
                    None,
                    &dir.to_string_lossy(),
                    "work",
                )?;
                store.stop_or_release_worker(&d.id, false)?;
                store.stop_or_release_worker(&d.id, true)?;
                Ok(())
            };
            release_in("w-main", &main_canon)?;
            release_in("w-ordinary", &wt_ordinary)?;
            release_in("w-child-busy-old", &wt_child_busy)?;
            release_in("w-child-done", &wt_child_done)?;
            // Second dispatch still active in wt_child_busy.
            store.start_worker(
                &run.id,
                None,
                "w-child-busy-active",
                "claude",
                None,
                &wt_child_busy.to_string_lossy(),
                "still running",
            )?;
            Ok(())
        })
        .unwrap();

        let policy = WorkspaceCleanupPolicy {
            orchestration_workers: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };
        let ctx = CleanupContext {
            policy,
            state_dir: Some(state),
            ..CleanupContext::default()
        };
        let mut no_live = || Some(Vec::new());
        let report = run_repo_cleanup(&f.queue, &f.repo, &ctx, false, &mut no_live).unwrap();
        assert_eq!(report.counts.removed, 1);
        assert!(main_canon.exists(), "main worktree must never be deleted");
        assert!(
            wt_ordinary.exists(),
            "ordinary worktree without child lineage must never be deleted"
        );
        assert!(
            wt_child_busy.exists(),
            "child worktree referenced by an active dispatch must never be deleted"
        );
        assert!(
            !wt_child_done.exists(),
            "released child worktree with no active dispatch should be removed"
        );
    }

    #[test]
    fn recheck_before_action_requeries_live_sessions_and_fails_closed() {
        let f = fixture("cleanup-recheck-live");
        fs::create_dir_all(&f.root).unwrap();
        let wt_busy_later = f.root.join("wt-busy-later");
        let wt_unknown = f.root.join("wt-unknown");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-busy-later",
            wt_busy_later.to_str().unwrap(),
        ]);
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-unknown",
            wt_unknown.to_str().unwrap(),
        ]);
        let wt_busy_later = krill_proto::os::canonicalize(&wt_busy_later).unwrap();
        let wt_unknown = krill_proto::os::canonicalize(&wt_unknown).unwrap();

        let now = now_unix_secs();
        let state = f.dir.join("state");
        fs::create_dir_all(&state).unwrap();
        WorktreeStore::mutate(&state, |store| {
            let old = now.saturating_sub(10 * SECS_PER_DAY);
            store.updated_at.insert(
                krill_proto::orchestration::worktree_key(&wt_busy_later),
                old,
            );
            store
                .updated_at
                .insert(krill_proto::orchestration::worktree_key(&wt_unknown), old);
            Ok(())
        })
        .unwrap();

        let policy = WorkspaceCleanupPolicy {
            inactive: CleanupRule::inactive(true, 1, CleanupInactiveAction::Delete),
            ..WorkspaceCleanupPolicy::default()
        };
        let ctx = CleanupContext {
            policy,
            live_session_cwds: Vec::new(),
            now_unix_secs: now,
            state_dir: Some(state),
            ..CleanupContext::default()
        };

        // First recheck sees a newly opened session in both paths; second recheck sees unknown
        // daemon state (`None`). Neither worktree may be deleted.
        let mut calls = 0usize;
        let busy_snapshot = vec![wt_busy_later.clone(), wt_unknown.clone()];
        let mut live_cb = || {
            calls += 1;
            if calls == 1 {
                Some(busy_snapshot.clone())
            } else {
                None
            }
        };
        let report = run_repo_cleanup(&f.queue, &f.repo, &ctx, false, &mut live_cb).unwrap();
        assert_eq!(
            calls, 2,
            "live sessions must be re-queried before each removal"
        );
        assert_eq!(report.counts.removed, 0);
        assert!(wt_busy_later.exists());
        assert!(wt_unknown.exists());
        assert!(
            report
                .rows
                .iter()
                .filter(|r| r.verdict.path == wt_busy_later || r.verdict.path == wt_unknown)
                .all(|r| r.kept_on_recheck)
        );
    }

    #[test]
    fn has_live_session_in_uses_windows_safe_within_containment() {
        let wt = Path::new(r"\\?\C:\Users\Dev\Worktrees\wt-a");
        let child_mixed = vec![PathBuf::from("c:/users/dev/worktrees/wt-a/packages/app")];
        let sibling = vec![PathBuf::from(r"C:\Users\Dev\Worktrees\wt-a-2\src")];
        assert!(has_live_session_in(wt, &child_mixed));
        assert!(!has_live_session_in(wt, &sibling));
    }

    #[test]
    fn ignored_only_uncommitted_cleanup_does_not_bypass_failing_archive_hook() {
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
        let f = fixture("cleanup-allow-ignored-archive");
        fs::create_dir_all(&f.root).unwrap();
        let state = f.dir.join("state");
        fs::create_dir_all(&state).unwrap();

        fs::write(f.repo.join(".gitignore"), "*.log\n").unwrap();
        f.git(&["add", ".gitignore"]);
        f.git(&["commit", "-m", "add gitignore"]);

        let wt = f.root.join("wt-ignored");
        f.git(&["worktree", "add", "-b", "feat-ig", wt.to_str().unwrap()]);
        let wt = krill_proto::os::canonicalize(&wt).unwrap();
        fs::write(wt.join("f.txt"), "feature\n").unwrap();
        run_in(&wt, &["add", "."]);
        run_in(&wt, &["commit", "-m", "feat"]);
        f.git(&["merge", "--no-ff", "-m", "merge feat-ig", "feat-ig"]);

        // Add ignored-only artifact in wt.
        fs::write(wt.join("build.log"), "ignored\n").unwrap();

        // Configure a trusted but failing archive hook.
        fs::write(
            f.repo.join("krill.toml"),
            "[worktree]\narchive = \"exit 1\"\n",
        )
        .unwrap();
        let repo_canon = krill_proto::os::canonicalize(&f.repo).unwrap();
        super::super::remember(
            &state.join(super::super::TRUST_FILE),
            &super::super::digest(&repo_canon, "exit 1"),
        )
        .unwrap();

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            keep_when: CleanupKeepWhen::Uncommitted,
            ..WorkspaceCleanupPolicy::default()
        };
        let ctx = CleanupContext {
            policy,
            state_dir: Some(state),
            ..CleanupContext::default()
        };
        let mut no_live = || Some(Vec::new());
        let report = run_repo_cleanup(&f.queue, &f.repo, &ctx, false, &mut no_live).unwrap();
        assert_eq!(report.counts.removed, 0);
        assert_eq!(report.counts.failed, 1);
        assert!(
            wt.exists(),
            "failing archive hook must block removal even when worktree only has ignored files"
        );
    }

    #[test]
    fn bot_subdir_hold_and_late_lock_or_nested_worktree_protect_on_recheck() {
        let f = fixture("cleanup-bot-subdir-and-recheck");
        fs::create_dir_all(&f.root).unwrap();

        let wt_bot_sub = f.root.join("wt-bot-sub");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-bot-sub",
            wt_bot_sub.to_str().unwrap(),
        ]);
        let wt_bot_sub = krill_proto::os::canonicalize(&wt_bot_sub).unwrap();
        let bot_subdir = wt_bot_sub.join("packages/agent");
        fs::create_dir_all(&bot_subdir).unwrap();

        let wt_late_lock = f.root.join("wt-late-lock");
        f.git(&[
            "worktree",
            "add",
            "-b",
            "feat-late-lock",
            wt_late_lock.to_str().unwrap(),
        ]);
        let wt_late_lock = krill_proto::os::canonicalize(&wt_late_lock).unwrap();

        let now = 1_700_000_000_u64;
        let state = f.dir.join("state");
        fs::create_dir_all(&state).unwrap();
        WorktreeStore::mutate(&state, |store| {
            let old = now.saturating_sub(10 * SECS_PER_DAY);
            store
                .updated_at
                .insert(krill_proto::orchestration::worktree_key(&wt_bot_sub), old);
            store
                .updated_at
                .insert(krill_proto::orchestration::worktree_key(&wt_late_lock), old);
            Ok(())
        })
        .unwrap();

        let mut bot_held = BTreeSet::new();
        bot_held.insert(bot_subdir);
        let ctx = CleanupContext {
            policy: WorkspaceCleanupPolicy {
                inactive: CleanupRule::inactive(true, 1, CleanupInactiveAction::Delete),
                ..WorkspaceCleanupPolicy::default()
            },
            bot_held_worktrees: bot_held,
            now_unix_secs: now,
            state_dir: Some(state),
            ..CleanupContext::default()
        };

        // Lock `wt_late_lock` inside the live_session_cwds recheck callback to simulate a race
        // between initial evaluation and pre-deletion recheck.
        let repo_for_cb = f.repo.clone();
        let wt_to_lock = wt_late_lock.clone();
        let mut locked_once = false;
        let mut live_cb = || {
            if !locked_once {
                locked_once = true;
                assert!(
                    std::process::Command::new("git")
                        .current_dir(&repo_for_cb)
                        .args(["worktree", "lock", wt_to_lock.to_str().unwrap()])
                        .status()
                        .unwrap()
                        .success()
                );
            }
            Some(Vec::new())
        };
        let report = run_repo_cleanup(&f.queue, &wt_late_lock, &ctx, false, &mut live_cb).unwrap();
        assert_eq!(report.counts.removed, 0);
        assert!(
            wt_bot_sub.exists(),
            "bot workspace pointing to a subdirectory inside worktree must protect the worktree"
        );
        assert!(
            wt_late_lock.exists(),
            "git worktree lock acquired before action must be caught by recheck_before_action"
        );
        assert_eq!(
            find_verdict(&report, &wt_bot_sub).keep_cause,
            Some(CleanupKeepCause::BotHold)
        );
        assert_eq!(
            find_verdict(&report, &wt_late_lock).keep_cause,
            Some(CleanupKeepCause::Pinned)
        );
    }
}
