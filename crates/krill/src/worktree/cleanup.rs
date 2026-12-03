//! `krill worktree cleanup` & `krill worktree space`(MK-175, OWE-729).
//!
//! - `krill worktree space [--repo <path>] [--json]`:
//!   워크트리별 전체 디스크 사용량 및 주요 빌드 아티팩트(`target`, `node_modules`, `.next` 등) 용량 집계.
//! - `krill worktree cleanup [--repo <path>] [--pr merged|closed|merged-or-closed|any] [--merged] [--closed] [--idle-days <N>] [--exclude-dirty|--include-dirty|--force] [--worktree <path>]... [--dry-run] [--yes] [--json] (--yes 없이는 미리보기만)`:
//!   조건별(PR Merged/Closed, 경과 일수 7/14/30일 이상, dirty 안전 제외) 워크트리 일괄 삭제 및 병합된 로컬 브랜치 정리.
//!   `--worktree <path>`(반복 가능)를 주면 필터 일치 후보 중 그 경로만 대상으로 한다(앱 클린업 모달의 선택 실행).
//!
//! `--json` 출력 스키마는 `krill_proto::worktree_space`에 고정돼 있다: `space` → `SpaceReport`,
//! `cleanup` → `CleanupReport`. `krill-app`(`settings/space.rs`)이 이 출력을 그대로 파싱하므로 필드를 바꾸면 앱도 함께 바꾼다.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::UNIX_EPOCH;

use krill_proto::control::RemoveWorktree;
use krill_proto::daemon::{self, Paths};
use krill_proto::orchestration::{OrchestrationStore, WorktreeStore};
use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::workspace_cleanup::{
    CleanupAction, CleanupInactiveAction, CleanupKeepWhen, CleanupOutcome, CleanupRule,
    WORKSPACE_CLEANUP_REPORT_ROW_LIMIT, WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT,
    WorkspaceCleanupCounts, WorkspaceCleanupPolicy, WorkspaceCleanupReport, WorkspaceCleanupRow,
    WorktreePolicyFacts, evaluate_worktree_policy, load_workspace_cleanup_policy,
};
use krill_proto::worktree_space::{
    CleanupFilter, CleanupItemOutcome, CleanupPrFilter, CleanupPrState, CleanupReport,
    CleanupSummary, SECS_PER_DAY, SpaceReport, WorktreeCleanupCandidate, filter_cleanup_candidates,
    format_bytes,
};

use super::space::{
    discover_cleanup_candidates, discover_repositories, effective_worktree_symlinks,
    execute_cleanup as run_cleanup_engine, list_repo_worktrees, normalize_repo_roots,
    now_unix_secs, remove_worktree_live_or_git, run_git, scan_workspace_space, scan_worktree_space,
};

const CLEANUP_USAGE: &str = "usage: krill worktree cleanup [--repo <path>] [--policy] [--keep-when uncommitted|any-local-files] [--inactive-action delete|archive] [--pr merged|closed|merged-or-closed|any] [--merged] [--closed] [--idle-days <7|14|30|N>] [--exclude-dirty|--include-dirty|--force] [--worktree <path>]... [--dry-run] [--apply|--yes] [--json]";
const SPACE_USAGE: &str = "usage: krill worktree space [--repo <path>] [--json]";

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

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent CLI rule toggle overrides"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PolicyOverrides {
    enabled: bool,
    keep_when: Option<CleanupKeepWhen>,
    inactive_action: Option<CleanupInactiveAction>,
    rule_merged: bool,
    rule_unchanged_days: Option<u32>,
    rule_inactive_days: Option<u32>,
    rule_automation_runs: bool,
    rule_orchestration_workers: bool,
}

impl PolicyOverrides {
    fn apply_to(&self, mut base: WorkspaceCleanupPolicy) -> WorkspaceCleanupPolicy {
        if let Some(keep_when) = self.keep_when {
            base.keep_when = keep_when;
        }
        if self.rule_merged {
            base.merged = CleanupRule::toggle(true);
        }
        if let Some(days) = self.rule_unchanged_days {
            base.unchanged = CleanupRule::after_days(true, days);
        }
        if let Some(days) = self.rule_inactive_days {
            let action = self
                .inactive_action
                .unwrap_or_else(|| base.inactive.effective_inactive_action());
            base.inactive = CleanupRule::inactive(true, days, action);
        } else if let Some(action) = self.inactive_action {
            base.inactive.action = Some(action);
        }
        if self.rule_automation_runs {
            base.automation_runs = CleanupRule::toggle(true);
        }
        if self.rule_orchestration_workers {
            base.orchestration_workers = CleanupRule::toggle(true);
        }
        base.normalize()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CleanupArgs {
    repos: Vec<PathBuf>,
    filter: CleanupFilter,
    /// 비어 있지 않으면 필터 일치 후보 중 이 경로들만 남긴다.
    worktrees: Vec<PathBuf>,
    policy: PolicyOverrides,
    dry_run: bool,
    yes: bool,
    json: bool,
}

impl CleanupArgs {
    /// `--yes` 없이는 아무것도 지우지 않는다(USAGE의 확인 단계를 미리보기로 대신한다).
    fn preview(&self) -> bool {
        self.dry_run || !self.yes
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct SpaceArgs {
    repos: Vec<PathBuf>,
    json: bool,
}

pub fn run_cleanup(args: &[OsString]) -> ExitCode {
    let parsed = match parse_cleanup_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("{e}\n{CLEANUP_USAGE}");
            return ExitCode::from(2);
        }
    };
    let state_dir = daemon::state_dir();
    let repos = match resolve_repos(&parsed.repos, state_dir.as_deref()) {
        Ok(repos) => repos,
        Err(e) => {
            eprintln!("worktree cleanup: {e}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.policy.enabled {
        return run_policy_cleanup_cli(&parsed, &repos, state_dir.as_deref());
    }

    let all_candidates = discover_cleanup_candidates(&repos, state_dir.as_deref(), now_unix_secs());
    let matched = select_candidates(&all_candidates, &parsed);

    let (idle, skipped) = match split_active_sessions(&matched) {
        Ok(split) => split,
        Err(e) => {
            eprintln!(
                "worktree cleanup: cannot check for running sessions ({e}); nothing was removed"
            );
            return ExitCode::FAILURE;
        }
    };
    let preview = parsed.preview();
    let mut summary = if preview || idle.is_empty() {
        CleanupSummary::default()
    } else {
        let paths = Paths::dev().ok();
        run_cleanup_engine(
            &idle,
            !parsed.filter.exclude_dirty,
            paths.as_ref(),
            state_dir.as_deref(),
        )
    };
    if !preview {
        summary.failed_count = summary.failed_count.saturating_add(skipped.len());
    }
    summary.items.extend(skipped);

    if parsed.json {
        let out = CleanupReport {
            filter: parsed.filter,
            dry_run: preview,
            candidates: matched,
            summary,
        };
        match serde_json::to_string_pretty(&out) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("worktree cleanup: {e}");
                return ExitCode::FAILURE;
            }
        }
        return if out.summary.failed_count == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    if matched.is_empty() {
        println!("no matching worktrees to clean up");
        return ExitCode::SUCCESS;
    }

    if preview {
        println!("dry-run: {} worktree(s) matched", matched.len());
        for c in &matched {
            let skipped = summary
                .items
                .iter()
                .find(|item| item.path == c.path)
                .and_then(|item| item.error.as_deref());
            println!(
                "  {} (branch: {}, pr: {}, idle: {}d, size: {}){}",
                c.path.display(),
                c.branch.as_deref().unwrap_or("detached"),
                c.pr_state.as_str(),
                c.idle_days,
                format_bytes(c.disk_bytes),
                skipped
                    .map(|e| format!(" skipped: {e}"))
                    .unwrap_or_default(),
            );
        }
        if !parsed.dry_run {
            println!("nothing was removed; re-run with --yes to delete these worktrees");
        }
        return ExitCode::SUCCESS;
    }

    for item in &summary.items {
        if item.removed {
            println!(
                "removed {} ({})",
                item.path.display(),
                format_bytes(item.freed_bytes)
            );
            if let Some(branch) = &item.branch {
                println!(
                    "branch {branch} {}",
                    if item.branch_deleted {
                        "deleted"
                    } else {
                        "preserved"
                    }
                );
            }
            for warning in &item.warnings {
                eprintln!("warning: {warning}");
            }
        } else if let Some(err) = &item.error {
            eprintln!("failed {}: {err}", item.path.display());
        }
    }
    println!(
        "cleanup complete: {} removed, {} failed, freed {}",
        summary.removed_count,
        summary.failed_count,
        format_bytes(summary.freed_bytes)
    );
    if summary.failed_count == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

pub fn run_space(args: &[OsString]) -> ExitCode {
    let parsed = match parse_space_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("{e}\n{SPACE_USAGE}");
            return ExitCode::from(2);
        }
    };
    let state_dir = daemon::state_dir();
    let repos = match resolve_repos(&parsed.repos, state_dir.as_deref()) {
        Ok(repos) => repos,
        Err(e) => {
            eprintln!("worktree space: {e}");
            return ExitCode::FAILURE;
        }
    };
    let report: SpaceReport = scan_workspace_space(&repos);
    if parsed.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("worktree space: {e}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }

    println!(
        "total: {} across {} worktree(s) (build artifacts: {})",
        format_bytes(report.total_bytes),
        report.worktrees.len(),
        format_bytes(report.total_artifact_bytes)
    );
    for wt in &report.worktrees {
        let artifacts = if wt.artifacts.is_empty() {
            "none".to_owned()
        } else {
            wt.artifacts
                .iter()
                .map(|a| format!("{} {}", a.name, format_bytes(a.bytes)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "  {:<12} {:<24} {} [artifacts: {}]",
            format_bytes(wt.total_bytes),
            wt.branch.as_deref().unwrap_or(&wt.name),
            wt.path.display(),
            artifacts
        );
    }
    ExitCode::SUCCESS
}

/// 필터를 적용하고, `--worktree`가 있으면 그 경로(정규화 비교)만 남긴다.
fn select_candidates(
    all: &[WorktreeCleanupCandidate],
    parsed: &CleanupArgs,
) -> Vec<WorktreeCleanupCandidate> {
    let mut matched = filter_cleanup_candidates(all, &parsed.filter);
    if !parsed.worktrees.is_empty() {
        let wanted: Vec<PathBuf> = parsed
            .worktrees
            .iter()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        matched.retain(|c| wanted.contains(&c.path) || parsed.worktrees.contains(&c.path));
    }
    matched
}

/// 실행 중인 세션의 cwd가 안에 있는 워크트리를 건너뛸 항목(사유 포함)으로 가른다. 미리보기와 실행이 같이 쓴다.
/// 데몬이 있는데 세션을 답하지 못하면 오류다(빈 목록으로 보면 가드가 꺼진다).
fn split_active_sessions(
    matched: &[WorktreeCleanupCandidate],
) -> Result<(Vec<WorktreeCleanupCandidate>, Vec<CleanupItemOutcome>), String> {
    if matched.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let cwds = crate::session::running_session_cwds()?;
    let (idle, busy) = split_active_session_cwds(matched, &cwds);
    let skipped = busy
        .into_iter()
        .map(|item| CleanupItemOutcome {
            path: item.path,
            branch: item.branch,
            removed: false,
            branch_deleted: false,
            freed_bytes: 0,
            warnings: Vec::new(),
            error: Some("worktree has a running session; close it first".to_owned()),
        })
        .collect();
    Ok((idle, skipped))
}

fn split_active_session_cwds(
    matched: &[WorktreeCleanupCandidate],
    cwds: &[PathBuf],
) -> (Vec<WorktreeCleanupCandidate>, Vec<WorktreeCleanupCandidate>) {
    matched.iter().cloned().partition(|c| {
        let wt = std::fs::canonicalize(&c.path).unwrap_or_else(|_| c.path.clone());
        !cwds.iter().any(|cwd| {
            let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.clone());
            cwd.starts_with(&wt)
        })
    })
}

fn resolve_repos(
    explicit: &[PathBuf],
    state_dir: Option<&std::path::Path>,
) -> Result<Vec<PathBuf>, String> {
    if !explicit.is_empty() {
        let mut resolved = Vec::new();
        for p in explicit {
            let canon =
                std::fs::canonicalize(p).map_err(|e| format!("cannot resolve repository: {e}"))?;
            resolved.push(canon);
        }
        return Ok(normalize_repo_roots(&resolved));
    }
    if let Ok(cwd) = std::env::current_dir() {
        let normalized = normalize_repo_roots(&[cwd]);
        if !normalized.is_empty() {
            return Ok(normalized);
        }
    }
    Ok(discover_repositories(state_dir))
}

fn parse_cleanup_args(args: &[OsString]) -> Result<CleanupArgs, String> {
    let mut it = args.iter();
    let mut out = CleanupArgs {
        repos: Vec::new(),
        filter: CleanupFilter::default(),
        worktrees: Vec::new(),
        policy: PolicyOverrides::default(),
        dry_run: false,
        yes: false,
        json: false,
    };

    while let Some(raw) = it.next() {
        let arg = utf8(raw)?;
        if let Some(val) = arg.strip_prefix("--repo=") {
            out.repos.push(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--worktree=") {
            out.worktrees.push(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--pr=") {
            out.filter.pr_filter = CleanupPrFilter::parse(val)?;
        } else if let Some(val) = arg.strip_prefix("--keep-when=") {
            out.policy.enabled = true;
            out.policy.keep_when = Some(CleanupKeepWhen::parse(val)?);
        } else if let Some(val) = arg.strip_prefix("--inactive-action=") {
            out.policy.enabled = true;
            out.policy.inactive_action = Some(CleanupInactiveAction::parse(val)?);
        } else if let Some(val) = arg.strip_prefix("--unchanged-days=") {
            out.policy.enabled = true;
            out.policy.rule_unchanged_days = Some(parse_u32_days(val)?);
        } else if let Some(val) = arg.strip_prefix("--inactive-days=") {
            out.policy.enabled = true;
            out.policy.rule_inactive_days = Some(parse_u32_days(val)?);
        } else if let Some(val) = arg
            .strip_prefix("--idle-days=")
            .or_else(|| arg.strip_prefix("--days="))
            .or_else(|| arg.strip_prefix("--older-than="))
        {
            out.filter.min_idle_days = parse_days(val)?;
        } else {
            match arg {
                "--repo" => {
                    let val = utf8(it.next().ok_or("missing --repo value")?)?;
                    out.repos.push(PathBuf::from(val));
                }
                "--worktree" => {
                    let val = utf8(it.next().ok_or("missing --worktree value")?)?;
                    out.worktrees.push(PathBuf::from(val));
                }
                "--policy" => out.policy.enabled = true,
                "--keep-when" => {
                    let val = utf8(it.next().ok_or("missing --keep-when value")?)?;
                    out.policy.enabled = true;
                    out.policy.keep_when = Some(CleanupKeepWhen::parse(val)?);
                }
                "--inactive-action" => {
                    let val = utf8(it.next().ok_or("missing --inactive-action value")?)?;
                    out.policy.enabled = true;
                    out.policy.inactive_action = Some(CleanupInactiveAction::parse(val)?);
                }
                "--rule-merged" => {
                    out.policy.enabled = true;
                    out.policy.rule_merged = true;
                }
                "--unchanged-days" => {
                    let val = utf8(it.next().ok_or("missing --unchanged-days value")?)?;
                    out.policy.enabled = true;
                    out.policy.rule_unchanged_days = Some(parse_u32_days(val)?);
                }
                "--inactive-days" => {
                    let val = utf8(it.next().ok_or("missing --inactive-days value")?)?;
                    out.policy.enabled = true;
                    out.policy.rule_inactive_days = Some(parse_u32_days(val)?);
                }
                "--rule-automation-runs" => {
                    out.policy.enabled = true;
                    out.policy.rule_automation_runs = true;
                }
                "--rule-orchestration-workers" => {
                    out.policy.enabled = true;
                    out.policy.rule_orchestration_workers = true;
                }
                "--pr" => {
                    let val = utf8(it.next().ok_or("missing --pr value")?)?;
                    out.filter.pr_filter = CleanupPrFilter::parse(val)?;
                }
                "--merged" => out.filter.pr_filter = CleanupPrFilter::Merged,
                "--closed" => out.filter.pr_filter = CleanupPrFilter::Closed,
                "--idle-days" | "--days" | "--older-than" => {
                    let val = utf8(it.next().ok_or("missing --idle-days value")?)?;
                    out.filter.min_idle_days = parse_days(val)?;
                }
                "--exclude-dirty" => out.filter.exclude_dirty = true,
                "--include-dirty" | "--force" => out.filter.exclude_dirty = false,
                "--dry-run" | "-n" => out.dry_run = true,
                "--yes" | "-y" | "--apply" => out.yes = true,
                "--json" => out.json = true,
                _ => return Err(format!("unexpected argument {arg:?}")),
            }
        }
    }
    Ok(out)
}

fn parse_space_args(args: &[OsString]) -> Result<SpaceArgs, String> {
    let mut it = args.iter();
    let mut out = SpaceArgs::default();
    while let Some(raw) = it.next() {
        let arg = utf8(raw)?;
        if let Some(val) = arg.strip_prefix("--repo=") {
            out.repos.push(PathBuf::from(val));
        } else {
            match arg {
                "--repo" => {
                    let val = utf8(it.next().ok_or("missing --repo value")?)?;
                    out.repos.push(PathBuf::from(val));
                }
                "--json" => out.json = true,
                _ => return Err(format!("unexpected argument {arg:?}")),
            }
        }
    }
    Ok(out)
}

fn parse_days(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim().trim_end_matches('d').trim_end_matches('D');
    trimmed
        .parse::<u64>()
        .map_err(|_| format!("invalid idle days {raw:?}; expected a non-negative integer"))
}

fn parse_u32_days(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim().trim_end_matches('d').trim_end_matches('D');
    trimmed
        .parse::<u32>()
        .map_err(|_| format!("invalid days {raw:?}; expected a positive integer"))
}

fn run_policy_cleanup_cli(
    parsed: &CleanupArgs,
    repos: &[PathBuf],
    state_dir: Option<&Path>,
) -> ExitCode {
    let base_policy = state_dir
        .map(load_workspace_cleanup_policy)
        .unwrap_or_default();
    let policy = parsed.policy.apply_to(base_policy);
    let (live_cwds, session_unknown) = match crate::session::running_session_cwds() {
        Ok(cwds) => (cwds, false),
        Err(e) => {
            eprintln!(
                "worktree cleanup: warning: cannot check running sessions ({e}); keeping all worktrees"
            );
            (Vec::new(), true)
        }
    };
    let preview = parsed.preview();
    let paths = (!preview).then(|| Paths::dev().ok()).flatten();
    let report = run_policy_cleanup_with_inputs(
        repos,
        &policy,
        &live_cwds,
        session_unknown,
        now_unix_secs(),
        preview,
        paths.as_ref(),
        state_dir,
    );

    if parsed.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("worktree cleanup: {e}");
                return ExitCode::FAILURE;
            }
        }
        return if report.counts.failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    if preview {
        let planned_remove = report
            .rows
            .iter()
            .filter(|r| r.verdict.action == CleanupAction::Delete)
            .count();
        let planned_archive = report
            .rows
            .iter()
            .filter(|r| r.verdict.action == CleanupAction::Archive)
            .count();
        println!(
            "dry-run: would remove {planned_remove}, archive {planned_archive}, keep {}.",
            report.counts.kept
        );
        for row in &report.rows {
            println!(
                "  {}\t{}\t{}\t{}",
                row.verdict.name,
                row.verdict.repo_name,
                row.verdict.action.as_str(),
                row.verdict.why
            );
        }
        if !parsed.dry_run {
            println!("nothing was removed; re-run with --apply to execute");
        }
        return ExitCode::SUCCESS;
    }

    println!(
        "Removed {}, archived {}, kept {}, failed {}. Freed {}.",
        report.counts.removed,
        report.counts.archived,
        report.counts.kept,
        report.counts.failed,
        format_bytes(report.freed_bytes)
    );
    for row in &report.rows {
        let detail = row.error.as_deref().unwrap_or(&row.verdict.why);
        println!(
            "  {}\t{}\t{}\t{}",
            row.verdict.name,
            row.verdict.repo_name,
            row.outcome.as_str(),
            detail
        );
    }
    if report.counts.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "policy evaluation engine takes repos, policy, live sessions, time, mode, and state"
)]
fn run_policy_cleanup_with_inputs(
    repos: &[PathBuf],
    policy: &WorkspaceCleanupPolicy,
    live_session_cwds: &[PathBuf],
    session_state_unknown: bool,
    now_secs: u64,
    dry_run: bool,
    paths: Option<&Paths>,
    state_dir: Option<&Path>,
) -> WorkspaceCleanupReport {
    let policy = policy.normalize();
    let wt_store = state_dir
        .and_then(|dir| WorktreeStore::load(dir).ok())
        .unwrap_or_default();
    let released_worker_cwds: BTreeSet<PathBuf> = state_dir
        .map(OrchestrationStore::load_cached)
        .map(|store| {
            store
                .dispatches
                .iter()
                .filter(|d| d.is_released() && !d.cwd.is_empty())
                .map(|d| {
                    let p = PathBuf::from(&d.cwd);
                    krill_proto::os::canonicalize(&p).unwrap_or(p)
                })
                .collect()
        })
        .unwrap_or_default();
    let canonical_live_cwds: Vec<PathBuf> = live_session_cwds
        .iter()
        .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();

    let mut report = WorkspaceCleanupReport {
        dry_run,
        policy: policy.clone(),
        counts: WorkspaceCleanupCounts::default(),
        freed_bytes: 0,
        rows: Vec::new(),
    };

    let mut seen = BTreeSet::new();
    for repo in repos {
        let entries = list_repo_worktrees(repo);
        let Some(main) = entries.first() else {
            continue;
        };
        let main_path = main.path.clone();
        let repo_name = main_path.file_name().map_or_else(
            || main_path.display().to_string(),
            |s| s.to_string_lossy().into_owned(),
        );
        let symlinks = effective_worktree_symlinks(&main_path, state_dir);
        let archive_script_configured =
            krill_proto::orchestration::offline_archive_configured(&main_path, state_dir)
                .unwrap_or(true);

        for (idx, entry) in entries.iter().enumerate() {
            if report.rows.len() >= WORKSPACE_CLEANUP_REPORT_ROW_LIMIT {
                break;
            }
            if !seen.insert(entry.path.clone()) {
                continue;
            }
            let is_main = idx == 0 || entry.path == main_path;
            let has_nested = entries
                .iter()
                .any(|o| o.path != entry.path && o.path.starts_with(&entry.path));
            let name = entry.path.file_name().map_or_else(
                || entry.path.display().to_string(),
                |s| s.to_string_lossy().into_owned(),
            );
            let wt_canon =
                krill_proto::os::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
            let has_live_session = canonical_live_cwds.iter().any(|cwd| {
                cwd == &wt_canon
                    || cwd.starts_with(&wt_canon)
                    || krill_proto::path::equivalent(cwd, &wt_canon)
            });

            let mut facts = WorktreePolicyFacts {
                repo: main_path.clone(),
                repo_name: repo_name.clone(),
                path: entry.path.clone(),
                name,
                branch: entry.branch.clone(),
                is_main,
                is_locked_or_pinned: entry.locked,
                has_nested_worktrees: has_nested,
                has_live_session,
                session_state_unknown,
                is_released_orchestration_worker: released_worker_cwds.contains(&wt_canon),
                ..WorktreePolicyFacts::default()
            };

            if !is_main && !has_nested {
                let wt_key = krill_proto::orchestration::worktree_key(&entry.path);
                facts.is_already_archived = wt_store
                    .statuses
                    .get(&wt_key)
                    .is_some_and(|st| st.eq_ignore_ascii_case("archived"));
                let pr_merged = wt_store
                    .pr_states
                    .get(&wt_key)
                    .and_then(|s| CleanupPrState::parse(s))
                    == Some(CleanupPrState::Merged);
                let last_active = wt_store
                    .updated_at
                    .get(&wt_key)
                    .copied()
                    .unwrap_or_else(|| {
                        fs::metadata(&entry.path)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map_or(now_secs, |d| d.as_secs())
                    });
                facts.idle_days =
                    u32::try_from(now_secs.saturating_sub(last_active) / SECS_PER_DAY)
                        .unwrap_or(u32::MAX);
                facts.disk_bytes =
                    scan_worktree_space(&main_path, &entry.path, entry.branch.clone(), false)
                        .total_bytes;
                facts.has_active_git_operation =
                    cli_has_active_git_operation(&main_path, &entry.path);

                match cli_inspect_status(&main_path, &entry.path, &symlinks) {
                    Ok((has_uncommitted, ignored_files)) => {
                        facts.has_uncommitted_changes = has_uncommitted;
                        facts.ignored_files = ignored_files;
                    }
                    Err(_) => facts.git_status_unknown = true,
                }
                match cli_inspect_commit_relation(&main_path, &entry.path) {
                    Ok((merged_into_main, unchanged_from_main, has_unpushed)) => {
                        facts.is_merged = pr_merged || merged_into_main;
                        facts.is_unchanged_from_base = unchanged_from_main;
                        facts.has_unpushed_commits = has_unpushed;
                    }
                    Err(_) => facts.git_status_unknown = true,
                }
                facts.has_untrusted_archive_script = archive_script_configured && paths.is_none();
            }

            let has_only_ignored = !facts.has_uncommitted_changes
                && !facts.has_active_git_operation
                && !facts.git_status_unknown
                && !facts.has_unpushed_commits
                && !facts.ignored_files.is_empty();
            let verdict = evaluate_worktree_policy(&facts, &policy, false);

            if dry_run {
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
                continue;
            }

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
                    let allow_ignored_force =
                        policy.keep_when == CleanupKeepWhen::Uncommitted && has_only_ignored;
                    let req = RemoveWorktree {
                        repo: verdict.repo.as_os_str().as_bytes().to_vec(),
                        path: verdict.path.as_os_str().as_bytes().to_vec(),
                        force: allow_ignored_force,
                    };
                    let lineage_key = krill_proto::orchestration::worktree_key(&verdict.path);
                    match remove_worktree_live_or_git(paths, &req, state_dir) {
                        Ok(removed) => {
                            if let Some(dir) = state_dir {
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
                    let archived = if let Some(dir) = state_dir {
                        let key = krill_proto::orchestration::worktree_key(&verdict.path);
                        WorktreeStore::mutate(dir, |store| {
                            store.statuses.insert(key, "archived".to_owned());
                            Ok(())
                        })
                        .map_err(|e| format!("failed to mark worktree archived: {e}"))
                    } else {
                        Ok(())
                    };
                    match archived {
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
    }

    report
}

fn cli_has_active_git_operation(repo: &Path, wt: &Path) -> bool {
    let Ok(out) = run_git(
        repo,
        [
            OsString::from("-C"),
            wt.as_os_str().to_owned(),
            OsString::from("rev-parse"),
            OsString::from("--path-format=absolute"),
            OsString::from("--git-dir"),
        ],
    ) else {
        return true;
    };
    if !out.status.success() {
        return true;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let git_dir = PathBuf::from(raw.trim());
    ACTIVE_GIT_OP_MARKERS
        .iter()
        .any(|marker| git_dir.join(marker).exists())
}

fn cli_inspect_status(
    repo: &Path,
    wt: &Path,
    symlinks: &[String],
) -> Result<(bool, Vec<String>), String> {
    let out = run_git(
        repo,
        [
            OsString::from("-C"),
            wt.as_os_str().to_owned(),
            OsString::from("status"),
            OsString::from("--porcelain"),
            OsString::from("-z"),
            OsString::from("--untracked-files=all"),
            OsString::from("--ignored=matching"),
            OsString::from("--ignore-submodules=none"),
        ],
    )?;
    if !out.status.success() {
        return Err("git status failed".to_owned());
    }
    let active_symlinks: Vec<&str> = symlinks
        .iter()
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| {
            !s.is_empty()
                && fs::symlink_metadata(wt.join(s)).is_ok_and(|m| m.file_type().is_symlink())
        })
        .collect();
    let mut has_uncommitted = false;
    let mut ignored_files = Vec::new();
    let mut iter = out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = iter.next() {
        if entry.len() >= 3
            && (matches!(entry.first(), Some(b'R' | b'C'))
                || matches!(entry.get(1), Some(b'R' | b'C')))
        {
            let _ = iter.next();
            has_uncommitted = true;
            continue;
        }
        if let Some(rel_bytes) = entry.strip_prefix(b"!! ") {
            let rel_str = String::from_utf8_lossy(rel_bytes);
            if active_symlinks.contains(&rel_str.trim_end_matches('/')) {
                continue;
            }
            if ignored_files.len() < WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT {
                ignored_files.push(rel_str.into_owned());
            }
        } else if let Some(rel_bytes) = entry.strip_prefix(b"?? ") {
            let rel_str = String::from_utf8_lossy(rel_bytes);
            if active_symlinks.contains(&rel_str.trim_end_matches('/')) {
                continue;
            }
            has_uncommitted = true;
        } else {
            has_uncommitted = true;
        }
    }
    Ok((has_uncommitted, ignored_files))
}

fn cli_inspect_commit_relation(repo: &Path, wt: &Path) -> Result<(bool, bool, bool), String> {
    let wt_out = run_git(
        repo,
        [
            OsString::from("-C"),
            wt.as_os_str().to_owned(),
            OsString::from("rev-parse"),
            OsString::from("HEAD"),
        ],
    )?;
    if !wt_out.status.success() {
        return Err("cannot resolve worktree HEAD".to_owned());
    }
    let wt_head = String::from_utf8_lossy(&wt_out.stdout).trim().to_owned();
    let main_out = run_git(repo, ["rev-parse", "HEAD"])?;
    if !main_out.status.success() {
        return Err("cannot resolve main HEAD".to_owned());
    }
    let main_head = String::from_utf8_lossy(&main_out.stdout).trim().to_owned();

    let anc = run_git(
        repo,
        ["merge-base", "--is-ancestor", "--", &wt_head, &main_head],
    )?;
    let merged = match anc.status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err("merge-base failed".to_owned()),
    };
    let unchanged = wt_head == main_head || merged;
    let unpushed = if merged {
        false
    } else {
        let up = run_git(
            repo,
            [
                OsString::from("-C"),
                wt.as_os_str().to_owned(),
                OsString::from("rev-parse"),
                OsString::from("--abbrev-ref"),
                OsString::from("--symbolic-full-name"),
                OsString::from("@{u}"),
            ],
        )?;
        if up.status.success() {
            let cnt = run_git(
                repo,
                [
                    OsString::from("-C"),
                    wt.as_os_str().to_owned(),
                    OsString::from("rev-list"),
                    OsString::from("--count"),
                    OsString::from("@{u}..HEAD"),
                ],
            )?;
            if !cnt.status.success() {
                return Err("rev-list failed".to_owned());
            }
            let n = String::from_utf8_lossy(&cnt.stdout)
                .trim()
                .parse::<u64>()
                .map_err(|_| "invalid rev-list count".to_owned())?;
            n > 0
        } else {
            true
        }
    };
    Ok((merged, unchanged, unpushed))
}

fn utf8(s: &OsStr) -> Result<&str, String> {
    s.to_str()
        .ok_or_else(|| "arguments must be UTF-8".to_owned())
}

#[cfg(test)]
fn execute_cleanup_with_state(
    args: &[OsString],
    state_dir: Option<&std::path::Path>,
    use_daemon: bool,
) -> Result<(CleanupArgs, CleanupReport), String> {
    let parsed = parse_cleanup_args(args)?;
    let repos = resolve_repos(&parsed.repos, state_dir)?;
    let all_candidates = discover_cleanup_candidates(&repos, state_dir, now_unix_secs());
    let matched = select_candidates(&all_candidates, &parsed);
    let summary = if parsed.preview() || matched.is_empty() {
        CleanupSummary::default()
    } else {
        let paths = use_daemon.then(|| Paths::dev().ok()).flatten();
        run_cleanup_engine(
            &matched,
            !parsed.filter.exclude_dirty,
            paths.as_ref(),
            state_dir,
        )
    };
    let out = CleanupReport {
        filter: parsed.filter.clone(),
        dry_run: parsed.preview(),
        candidates: matched,
        summary,
    };
    Ok((parsed, out))
}

#[cfg(test)]
fn execute_space_with_state(
    args: &[OsString],
    state_dir: Option<&std::path::Path>,
) -> Result<(SpaceArgs, SpaceReport), String> {
    let parsed = parse_space_args(args)?;
    let repos = resolve_repos(&parsed.repos, state_dir)?;
    let report = scan_workspace_space(&repos);
    Ok((parsed, report))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use krill_proto::worktree_space::{CleanupPrState, SECS_PER_DAY};

    #[test]
    fn worktrees_holding_a_running_session_are_split_off() {
        let root = std::env::temp_dir().join(format!("mk-cleanup-busy-{}", std::process::id()));
        let (busy, idle) = (root.join("busy"), root.join("idle"));
        fs::create_dir_all(busy.join("sub")).unwrap();
        fs::create_dir_all(&idle).unwrap();
        let candidate = |path: &Path| super::WorktreeCleanupCandidate {
            repo: root.clone(),
            repo_name: String::new(),
            path: path.to_path_buf(),
            name: String::new(),
            branch: None,
            is_main: false,
            locked: false,
            dirty: false,
            dirty_count: 0,
            merged_into_main: true,
            pr_state: CleanupPrState::Merged,
            pr_number: None,
            last_active_secs: 0,
            idle_days: 0,
            disk_bytes: 0,
            artifact_bytes: 0,
        };
        let (keep, skip) = super::split_active_session_cwds(
            &[candidate(&busy), candidate(&idle)],
            &[busy.join("sub"), root.join("elsewhere")],
        );
        assert_eq!(
            keep.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
            [idle]
        );
        assert_eq!(
            skip.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
            [busy]
        );
        fs::remove_dir_all(&root).ok();
    }

    use super::super::space::record_worktree_metadata;

    use super::*;

    #[test]
    fn cleanup_arg_parser_handles_filters_and_days_suffix() {
        let args = [
            "--repo",
            "/tmp/repo",
            "--pr",
            "merged",
            "--idle-days",
            "14d",
            "--dry-run",
            "--json",
        ]
        .map(OsString::from);
        let parsed = parse_cleanup_args(&args).unwrap();
        assert_eq!(parsed.repos, vec![PathBuf::from("/tmp/repo")]);
        assert_eq!(parsed.filter.pr_filter, CleanupPrFilter::Merged);
        assert_eq!(parsed.filter.min_idle_days, 14);
        assert!(parsed.filter.exclude_dirty);
        assert!(parsed.dry_run);
        assert!(parsed.json);

        let args2 = ["--closed", "--older-than=30", "--include-dirty"].map(OsString::from);
        let parsed2 = parse_cleanup_args(&args2).unwrap();
        assert_eq!(parsed2.filter.pr_filter, CleanupPrFilter::Closed);
        assert_eq!(parsed2.filter.min_idle_days, 30);
        assert!(!parsed2.filter.exclude_dirty);
    }

    #[test]
    fn cleanup_without_yes_only_previews() {
        let git = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git")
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
        let root =
            std::env::temp_dir().join(format!("mk-cli-cleanup-noyes-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "r").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        let wt = root.join("wt-merged");
        git(
            &repo,
            &["worktree", "add", "-b", "feat", wt.to_str().unwrap()],
        );

        let args = ["--repo", repo.to_str().unwrap(), "--json"].map(OsString::from);
        let (_, out) = execute_cleanup_with_state(&args, Some(&state), false).unwrap();
        assert_eq!(out.candidates.len(), 1);
        assert!(out.dry_run, "without --yes the run must be a preview");
        assert!(wt.exists(), "cleanup without --yes must not delete");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cli_worktree_space_and_cleanup_end_to_end() {
        let git = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git")
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        let root =
            std::env::temp_dir().join(format!("mk-cli-space-cleanup-unit-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), vec![b'r'; 1_000]).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        let wt_merged = root.join("wt-merged");
        let wt_closed = root.join("wt-closed");
        let wt_dirty = root.join("wt-dirty");
        for (wt, branch) in [
            (&wt_merged, "feat-merged"),
            (&wt_closed, "feat-closed"),
            (&wt_dirty, "feat-dirty"),
        ] {
            git(
                &repo,
                &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
            );
        }

        // wt_closed에 미머지 커밋을 추가해 삭제 시 브랜치가 보존되는지 검증한다.
        fs::write(wt_closed.join("wip.txt"), "unmerged\n").unwrap();
        git(&wt_closed, &["add", "."]);
        git(&wt_closed, &["commit", "-m", "wip"]);

        // 빌드 아티팩트(target, node_modules, .next)를 생성한다.
        fs::create_dir_all(wt_merged.join("target/debug")).unwrap();
        fs::write(wt_merged.join("target/debug/app"), vec![b'a'; 12_000]).unwrap();
        fs::create_dir_all(wt_closed.join("node_modules/pkg")).unwrap();
        fs::write(
            wt_closed.join("node_modules/pkg/index.js"),
            vec![b'b'; 6_000],
        )
        .unwrap();
        fs::create_dir_all(wt_dirty.join(".next/cache")).unwrap();
        fs::write(wt_dirty.join(".next/cache/chunk"), vec![b'c'; 4_000]).unwrap();
        fs::write(wt_dirty.join("dirty.txt"), "uncommitted\n").unwrap();

        let now = now_unix_secs();
        record_worktree_metadata(
            &state,
            &wt_merged,
            Some(CleanupPrState::Merged),
            Some(11),
            Some(now.saturating_sub(10 * SECS_PER_DAY)),
        )
        .unwrap();
        record_worktree_metadata(
            &state,
            &wt_closed,
            Some(CleanupPrState::Closed),
            Some(12),
            Some(now.saturating_sub(32 * SECS_PER_DAY)),
        )
        .unwrap();
        record_worktree_metadata(
            &state,
            &wt_dirty,
            Some(CleanupPrState::Merged),
            Some(13),
            Some(now.saturating_sub(40 * SECS_PER_DAY)),
        )
        .unwrap();

        // 1. `krill worktree space --repo <repo> --json` 검증
        let space_args = ["--repo", repo.to_str().unwrap(), "--json"].map(OsString::from);
        let (_, space_report) = execute_space_with_state(&space_args, Some(&state)).unwrap();
        assert_eq!(space_report.worktrees.len(), 4);
        assert_eq!(space_report.worktrees[0].name, "wt-merged");
        assert_eq!(space_report.worktrees[0].artifact_bytes, 12_000);
        assert_eq!(space_report.total_artifact_bytes, 22_000);

        // `super::run` 진입점도 성공 종료 코드를 반환하는지 검증
        let top_space_args =
            ["space", "--repo", repo.to_str().unwrap(), "--json"].map(OsString::from);
        assert_eq!(super::super::run(&top_space_args), ExitCode::SUCCESS);

        // 앱 전체 후보 조회(`--pr any --idle-days 0 --include-dirty --dry-run`)와 `--worktree` 선택(OWE-744).
        let all_args = [
            "--repo",
            repo.to_str().unwrap(),
            "--pr",
            "any",
            "--idle-days",
            "0",
            "--include-dirty",
            "--dry-run",
            "--json",
        ]
        .map(OsString::from);
        let (_, all_out) = execute_cleanup_with_state(&all_args, Some(&state), false).unwrap();
        assert_eq!(all_out.candidates.len(), 3);
        let mut picked_args = all_args.to_vec();
        picked_args.extend(["--worktree", wt_merged.to_str().unwrap()].map(OsString::from));
        let (_, picked_out) =
            execute_cleanup_with_state(&picked_args, Some(&state), false).unwrap();
        assert_eq!(picked_out.candidates.len(), 1);
        assert_eq!(picked_out.candidates[0].name, "wt-merged");
        assert!(wt_merged.exists(), "dry-run must not remove");

        // OWE-758: 미추적(`??`) 파일이 남아 있는 동안은 안전 필터(`exclude_dirty: true`)가 삭제를 막아야 한다.
        let closed_args = [
            "--repo",
            repo.to_str().unwrap(),
            "--pr",
            "closed",
            "--idle-days",
            "30",
            "--yes",
            "--json",
        ]
        .map(OsString::from);
        let (_, guarded_out) =
            execute_cleanup_with_state(&closed_args, Some(&state), false).unwrap();
        assert_eq!(guarded_out.summary.removed_count, 0);
        assert!(
            wt_closed.exists(),
            "untracked files must be protected by safety filter"
        );

        // 미추적 아티팩트 디렉터리를 정리한 뒤에는 안전 필터(`exclude_dirty: true`, `force: false`)에서 정상 삭제된다.
        fs::remove_dir_all(wt_closed.join("node_modules")).unwrap();
        fs::remove_dir_all(wt_merged.join("target")).unwrap();

        // 2. `krill worktree cleanup --repo <repo> --pr closed --idle-days 30` 실행:
        //    wt-closed만 삭제되고 미머지 브랜치 feat-closed는 보존된다.
        let (_, closed_out) =
            execute_cleanup_with_state(&closed_args, Some(&state), false).unwrap();
        assert!(!wt_closed.exists());
        assert!(wt_merged.exists());
        assert!(wt_dirty.exists());
        assert_eq!(closed_out.summary.removed_count, 1);
        assert_eq!(closed_out.summary.branches_preserved, 1);

        // 3. `krill worktree cleanup --repo <repo> --pr merged --idle-days 7` 실행:
        //    wt-dirty는 dirty 안전 필터로 제외되고, wt-merged만 삭제되며 feat-merged 브랜치도 삭제된다.
        let merged_args = [
            "--repo",
            repo.to_str().unwrap(),
            "--pr",
            "merged",
            "--idle-days",
            "7",
            "--yes",
            "--json",
        ]
        .map(OsString::from);
        let (_, merged_out) =
            execute_cleanup_with_state(&merged_args, Some(&state), false).unwrap();
        assert!(!wt_merged.exists());
        assert!(
            wt_dirty.exists(),
            "dirty worktree must be excluded by default"
        );
        assert_eq!(merged_out.summary.removed_count, 1);
        assert_eq!(merged_out.summary.branches_deleted, 1);

        let branches_out = Command::new("git")
            .current_dir(&repo)
            .args(["branch", "--format=%(refname:short)"])
            .output()
            .unwrap();
        let branches: Vec<String> = String::from_utf8_lossy(&branches_out.stdout)
            .lines()
            .map(|s| s.trim().to_owned())
            .collect();
        assert!(!branches.iter().any(|b| b == "feat-merged"));
        assert!(branches.iter().any(|b| b == "feat-closed"));
        assert!(branches.iter().any(|b| b == "feat-dirty"));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn policy_cleanup_args_and_dry_run_vs_apply_work_safely() {
        let args = [
            "--repo",
            "/tmp/repo",
            "--policy",
            "--rule-merged",
            "--keep-when",
            "any-local-files",
            "--dry-run",
            "--apply",
            "--json",
        ]
        .map(OsString::from);
        let parsed = parse_cleanup_args(&args).unwrap();
        assert!(parsed.policy.enabled);
        assert!(parsed.policy.rule_merged);
        assert_eq!(
            parsed.policy.keep_when,
            Some(CleanupKeepWhen::AnyLocalFiles)
        );
        assert!(parsed.yes);
        assert!(parsed.preview(), "--dry-run must override --apply");

        let git = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git")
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
        let root =
            std::env::temp_dir().join(format!("mk-cli-policy-cleanup-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join(".gitignore"), ".env\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        let wt_clean = root.join("wt-clean");
        let wt_ignored = root.join("wt-ignored");
        let wt_live = root.join("wt-live");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "b-clean",
                wt_clean.to_str().unwrap(),
            ],
        );
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "b-ignored",
                wt_ignored.to_str().unwrap(),
            ],
        );
        git(
            &repo,
            &["worktree", "add", "-b", "b-live", wt_live.to_str().unwrap()],
        );
        fs::write(wt_ignored.join(".env"), "KEY=1\n").unwrap();

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };

        let preview = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &policy,
            std::slice::from_ref(&wt_live),
            false,
            now_unix_secs(),
            true,
            None,
            Some(&state),
        );
        assert!(preview.dry_run);
        assert!(wt_clean.exists());
        assert_eq!(preview.counts.removed, 0);

        let applied = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &policy,
            std::slice::from_ref(&wt_live),
            false,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(applied.counts.removed, 1);
        assert!(!wt_clean.exists());
        assert!(wt_ignored.exists(), "AnyLocalFiles must keep .env worktree");
        assert!(wt_live.exists(), "live session worktree must be kept");

        fs::remove_dir_all(&root).ok();
    }
}
