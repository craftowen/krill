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
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, UNIX_EPOCH};

use krill_proto::control::{FEAT_CONTROL, FEAT_SIDEBAR, RemoveWorktree, Reply, Request};
use krill_proto::daemon::{self, Paths};
use krill_proto::ipc::{self, ClientRole};
use krill_proto::orchestration::{OrchestrationStore, WorktreeStore};
use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::screen::Msg as _;
use krill_proto::workspace_cleanup::{
    CleanupAction, CleanupInactiveAction, CleanupKeepWhen, CleanupOutcome, CleanupRule,
    CleanupRuleReason, OrchestrationWorktreeUse, WORKSPACE_CLEANUP_POLICY_MAX_DAYS,
    WORKSPACE_CLEANUP_REPORT_ROW_LIMIT, WORKSPACE_CLEANUP_ROW_IGNORED_FILE_LIMIT,
    WorkspaceCleanupCounts, WorkspaceCleanupPolicy, WorkspaceCleanupReport, WorkspaceCleanupRow,
    WorkspaceCleanupVerdict, WorktreePolicyFacts, evaluate_worktree_policy,
    load_workspace_cleanup_policy,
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
const POLICY_DAEMON_IO_TIMEOUT: Duration = Duration::from_secs(5);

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
            .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        matched.retain(|c| {
            wanted
                .iter()
                .any(|w| krill_proto::path::equivalent(w, &c.path))
                || parsed
                    .worktrees
                    .iter()
                    .any(|w| krill_proto::path::equivalent(w, &c.path))
        });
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
        let wt = krill_proto::os::canonicalize(&c.path).unwrap_or_else(|_| c.path.clone());
        !cwds.iter().any(|cwd| {
            let cwd = krill_proto::os::canonicalize(cwd).unwrap_or_else(|_| cwd.clone());
            krill_proto::path::within(&cwd, &wt)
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
            let canon = krill_proto::os::canonicalize(p)
                .map_err(|e| format!("cannot resolve repository: {e}"))?;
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

    let mut legacy_flag: Option<&'static str> = None;

    while let Some(raw) = it.next() {
        let arg = utf8(raw)?;
        if let Some(val) = arg.strip_prefix("--repo=") {
            out.repos.push(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--worktree=") {
            out.worktrees.push(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--pr=") {
            legacy_flag.get_or_insert("--pr");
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
            legacy_flag.get_or_insert("--idle-days");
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
                    legacy_flag.get_or_insert("--pr");
                    out.filter.pr_filter = CleanupPrFilter::parse(val)?;
                }
                "--merged" => {
                    legacy_flag.get_or_insert("--merged");
                    out.filter.pr_filter = CleanupPrFilter::Merged;
                }
                "--closed" => {
                    legacy_flag.get_or_insert("--closed");
                    out.filter.pr_filter = CleanupPrFilter::Closed;
                }
                "--idle-days" | "--days" | "--older-than" => {
                    let val = utf8(it.next().ok_or("missing --idle-days value")?)?;
                    legacy_flag.get_or_insert("--idle-days");
                    out.filter.min_idle_days = parse_days(val)?;
                }
                "--exclude-dirty" => {
                    legacy_flag.get_or_insert("--exclude-dirty");
                    out.filter.exclude_dirty = true;
                }
                "--include-dirty" => {
                    legacy_flag.get_or_insert("--include-dirty");
                    out.filter.exclude_dirty = false;
                }
                "--force" => {
                    legacy_flag.get_or_insert("--force");
                    out.filter.exclude_dirty = false;
                }
                "--dry-run" | "-n" => out.dry_run = true,
                "--yes" | "-y" | "--apply" => out.yes = true,
                "--json" => out.json = true,
                _ => return Err(format!("unexpected argument {arg:?}")),
            }
        }
    }
    if out.policy.enabled
        && let Some(flag) = legacy_flag
    {
        return Err(format!(
            "{flag} cannot be combined with --policy; use policy flags (--rule-merged, --unchanged-days, --inactive-days, --keep-when) instead"
        ));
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

fn policy_daemon_request(
    stream: &mut krill_proto::os::net::UnixStream,
    req: &Request,
) -> Result<Reply, String> {
    let encoded = req.encode().map_err(|e| e.to_string())?;
    stream.write_all(&encoded).map_err(|e| e.to_string())?;
    let (kind, body) = ipc::read_frame(stream)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "krilld disconnected".to_owned())?;
    let reply = Reply::decode(kind, &body).map_err(|e| e.to_string())?;
    if let Reply::Failed(err) = reply {
        return Err(err.to_string());
    }
    Ok(reply)
}

/// Queries live session `cwd`s directly from `krilld` at `socket`.
///
/// Unlike `crate::session::running_session_cwds`, an unreachable/absent daemon returns `Err`
/// instead of `Ok(vec![])` so policy cleanup fails closed (`session_state_unknown = true`).
fn query_policy_live_session_cwds_at(socket: &Path) -> Result<Vec<PathBuf>, String> {
    let mut c = daemon::handshake(
        socket,
        &daemon::client_hello(ClientRole::Cli, "krill"),
        POLICY_DAEMON_IO_TIMEOUT,
    )
    .map_err(|e| format!("cannot reach krilld: {e}"))?;
    if c.negotiated.features & (FEAT_CONTROL | FEAT_SIDEBAR) != FEAT_CONTROL | FEAT_SIDEBAR {
        return Err("krilld cannot list session directories; update the daemon".to_owned());
    }
    c.stream
        .set_read_timeout(Some(POLICY_DAEMON_IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    c.stream
        .set_write_timeout(Some(POLICY_DAEMON_IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let Reply::Sessions(sessions) = policy_daemon_request(&mut c.stream, &Request::List)? else {
        return Err("unexpected session list reply".to_owned());
    };
    let Reply::Sidebar(sb) = policy_daemon_request(&mut c.stream, &Request::Sidebar)? else {
        return Err("unexpected sidebar reply".to_owned());
    };
    Ok(sb
        .sessions
        .iter()
        .filter(|e| {
            sessions
                .iter()
                .any(|s| s.session == e.session && s.status.is_none())
        })
        .map(|e| PathBuf::from(String::from_utf8_lossy(&e.cwd).into_owned()))
        .collect())
}

fn query_policy_live_session_cwds(paths: Option<&Paths>) -> Result<Vec<PathBuf>, String> {
    let Some(paths) = paths else {
        return Err("cannot resolve krilld socket path".to_owned());
    };
    query_policy_live_session_cwds_at(&paths.socket)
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
    let preview = parsed.preview();
    // Resolve daemon paths identically in dry-run and `--apply` so archive-script trust parity
    // holds and preview never under-reports deletions.
    let paths = Paths::dev().ok();
    let initial_live_cwds = match query_policy_live_session_cwds(paths.as_ref()) {
        Ok(cwds) => Some(cwds),
        Err(e) => {
            eprintln!(
                "worktree cleanup: warning: cannot check running sessions ({e}); keeping all worktrees"
            );
            None
        }
    };
    let mut requery_live_cwds = || query_policy_live_session_cwds(paths.as_ref()).ok();
    let report = run_policy_cleanup_with_inputs(
        repos,
        &parsed.worktrees,
        &policy,
        initial_live_cwds.as_deref(),
        &mut requery_live_cwds,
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
    reason = "policy evaluation engine takes repos, scope filter, policy, live sessions, time, mode, and state"
)]
fn run_policy_cleanup_with_inputs(
    repos: &[PathBuf],
    only_worktrees: &[PathBuf],
    policy: &WorkspaceCleanupPolicy,
    initial_live_cwds: Option<&[PathBuf]>,
    live_session_cwds: &mut dyn FnMut() -> Option<Vec<PathBuf>>,
    now_secs: u64,
    dry_run: bool,
    paths: Option<&Paths>,
    state_dir: Option<&Path>,
) -> WorkspaceCleanupReport {
    let policy = policy.normalize();
    let wt_store = state_dir
        .and_then(|dir| WorktreeStore::load(dir).ok())
        .unwrap_or_default();
    let worker_use = state_dir.map_or_else(OrchestrationWorktreeUse::default, |dir| {
        OrchestrationWorktreeUse::from_dispatches(
            &OrchestrationStore::load(dir).unwrap_or_default().dispatches,
        )
    });
    let (canonical_live_cwds, session_state_unknown) = match initial_live_cwds {
        Some(cwds) => (
            cwds.iter()
                .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
                .collect::<Vec<_>>(),
            false,
        ),
        None => (Vec::new(), true),
    };
    let wanted_worktrees: Vec<PathBuf> = only_worktrees
        .iter()
        .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let daemon_socket_ready = paths.is_some_and(|p| p.socket.exists());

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
        let archive_trust =
            krill_proto::orchestration::inspect_archive_script_trust(&main_path, state_dir)
                .unwrap_or(krill_proto::orchestration::ArchiveScriptTrust::Untrusted);

        for (idx, entry) in entries.iter().enumerate() {
            if report.rows.len() >= WORKSPACE_CLEANUP_REPORT_ROW_LIMIT {
                break;
            }
            if !seen.insert(entry.path.clone()) {
                continue;
            }
            let wt_canon =
                krill_proto::os::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
            if !wanted_worktrees.is_empty()
                && !wanted_worktrees
                    .iter()
                    .any(|w| w == &wt_canon || krill_proto::path::equivalent(w, &wt_canon))
                && !only_worktrees.contains(&entry.path)
            {
                continue;
            }
            let is_main = idx == 0 || krill_proto::path::equivalent(&entry.path, &main_path);
            let has_nested = entries.iter().any(|o| {
                !krill_proto::path::equivalent(&o.path, &entry.path)
                    && krill_proto::path::within(&o.path, &entry.path)
            });
            let name = entry.path.file_name().map_or_else(
                || entry.path.display().to_string(),
                |s| s.to_string_lossy().into_owned(),
            );
            let has_live_session = cli_has_live_session_in(&wt_canon, &canonical_live_cwds);

            let wt_key = krill_proto::orchestration::worktree_key(&entry.path);
            let bot_held = state_dir
                .map(krill_proto::workspace_cleanup::bot_held_worktrees)
                .unwrap_or_default();
            let has_bot_hold = cli_has_bot_hold_in(&bot_held, &wt_canon);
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
                has_bot_hold,
                is_released_orchestration_worker: worker_use.is_released_child_worker(
                    &entry.path,
                    is_main,
                    &wt_store,
                ),
                ..WorktreePolicyFacts::default()
            };

            if !is_main && !has_nested {
                facts.is_already_archived = wt_store
                    .statuses
                    .get(&wt_key)
                    .is_some_and(|st| st.eq_ignore_ascii_case("archived"));
                let pr_state = wt_store
                    .pr_states
                    .get(&wt_key)
                    .and_then(|s| CleanupPrState::parse(s));
                let pr_merged = pr_state == Some(CleanupPrState::Merged);
                facts.has_open_pr =
                    matches!(pr_state, Some(CleanupPrState::Open | CleanupPrState::Draft));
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
                facts.has_untrusted_archive_script = match archive_trust {
                    krill_proto::orchestration::ArchiveScriptTrust::None => false,
                    krill_proto::orchestration::ArchiveScriptTrust::Trusted => !daemon_socket_ready,
                    krill_proto::orchestration::ArchiveScriptTrust::Untrusted => true,
                };
            }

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
                    let (recheck_verdict, has_only_ignored, recheck_archive_trust) =
                        cli_recheck_before_action(
                            &verdict,
                            &symlinks,
                            live_session_cwds,
                            &policy,
                            daemon_socket_ready,
                            state_dir,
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
                    // Never send `RemoveWorktree { force: true }` to `krilld` for ignored-only
                    // worktrees, because `force: true` discards any tracked/untracked files that
                    // appeared after recheck. Use local `remove_worktree_git_with_options` with
                    // `allow_ignored: true` so tracked/untracked changes are re-verified under the
                    // repository transaction lock immediately before removal.
                    let allow_ignored = policy.keep_when == CleanupKeepWhen::Uncommitted
                        && has_only_ignored
                        && recheck_archive_trust
                            == krill_proto::orchestration::ArchiveScriptTrust::None;
                    let req = RemoveWorktree {
                        repo: verdict.repo.as_os_str().as_bytes().to_vec(),
                        path: verdict.path.as_os_str().as_bytes().to_vec(),
                        force: false,
                    };
                    let lineage_key = krill_proto::orchestration::worktree_key(&verdict.path);
                    let removal = if allow_ignored {
                        super::space::remove_worktree_git_with_options(&req, state_dir, true)
                    } else {
                        remove_worktree_live_or_git(paths, &req, state_dir)
                    };
                    match removal {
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
                    let (recheck_verdict, _, _) = cli_recheck_before_action(
                        &verdict,
                        &symlinks,
                        live_session_cwds,
                        &policy,
                        daemon_socket_ready,
                        state_dir,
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

fn cli_has_live_session_in(wt_canon: &Path, canonical_live_cwds: &[PathBuf]) -> bool {
    canonical_live_cwds
        .iter()
        .any(|cwd| krill_proto::path::within(cwd, wt_canon))
}

fn cli_has_bot_hold_in(bot_held: &BTreeSet<PathBuf>, wt_canon: &Path) -> bool {
    bot_held.iter().any(|p| {
        let bot_canon = krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone());
        krill_proto::path::within(&bot_canon, wt_canon)
    })
}

fn cli_recheck_before_action(
    original: &WorkspaceCleanupVerdict,
    symlinks: &[String],
    live_session_cwds: &mut dyn FnMut() -> Option<Vec<PathBuf>>,
    policy: &WorkspaceCleanupPolicy,
    daemon_socket_ready: bool,
    state_dir: Option<&Path>,
) -> (
    WorkspaceCleanupVerdict,
    bool,
    krill_proto::orchestration::ArchiveScriptTrust,
) {
    let wt_canon =
        krill_proto::os::canonicalize(&original.path).unwrap_or_else(|_| original.path.clone());
    let (has_live_session, session_state_unknown) = match live_session_cwds() {
        Some(cwds) => {
            let canonical: Vec<PathBuf> = cwds
                .iter()
                .map(|p| krill_proto::os::canonicalize(p).unwrap_or_else(|_| p.clone()))
                .collect();
            (cli_has_live_session_in(&wt_canon, &canonical), false)
        }
        None => (false, true),
    };
    let is_main = krill_proto::path::equivalent(&original.path, &original.repo);
    let wt_store = state_dir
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
    let has_bot_hold = state_dir
        .map(krill_proto::workspace_cleanup::bot_held_worktrees)
        .is_some_and(|set| cli_has_bot_hold_in(&set, &wt_canon));
    let entries = list_repo_worktrees(&original.repo);
    let entries_unknown = entries.is_empty();
    let is_locked_or_pinned = entries
        .iter()
        .find(|e| krill_proto::path::equivalent(&e.path, &original.path))
        .is_some_and(|e| e.locked);
    let has_nested_worktrees = entries.iter().any(|o| {
        !krill_proto::path::equivalent(&o.path, &original.path)
            && krill_proto::path::within(&o.path, &original.path)
    });
    let still_released_worker = original.reason == Some(CleanupRuleReason::OrchestrationWorker)
        && {
            let worker_use = state_dir.map_or_else(OrchestrationWorktreeUse::default, |dir| {
                OrchestrationWorktreeUse::from_dispatches(
                    &OrchestrationStore::load(dir).unwrap_or_default().dispatches,
                )
            });
            worker_use.is_released_child_worker(&original.path, is_main, &wt_store)
        };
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
        has_active_git_operation: cli_has_active_git_operation(&original.repo, &original.path),
        git_status_unknown: entries_unknown,
        is_merged: original.reason == Some(CleanupRuleReason::Merged),
        is_unchanged_from_base: original.reason == Some(CleanupRuleReason::Unchanged),
        is_finished_automation_run: original.reason == Some(CleanupRuleReason::AutomationRun),
        is_released_orchestration_worker: still_released_worker,
        idle_days: if matches!(
            original.reason,
            Some(CleanupRuleReason::Unchanged | CleanupRuleReason::Inactive)
        ) {
            WORKSPACE_CLEANUP_POLICY_MAX_DAYS
        } else {
            0
        },
        disk_bytes: original.disk_bytes,
        ..WorktreePolicyFacts::default()
    };

    match cli_inspect_status(&original.repo, &original.path, symlinks) {
        Ok((has_uncommitted, ignored_files)) => {
            facts.has_uncommitted_changes = has_uncommitted;
            facts.ignored_files = ignored_files;
        }
        Err(_) => facts.git_status_unknown = true,
    }
    match cli_inspect_commit_relation(&original.repo, &original.path) {
        Ok((_, _, has_unpushed)) => facts.has_unpushed_commits = has_unpushed,
        Err(_) => facts.git_status_unknown = true,
    }
    let archive_trust =
        krill_proto::orchestration::inspect_archive_script_trust(&original.repo, state_dir)
            .unwrap_or(krill_proto::orchestration::ArchiveScriptTrust::Untrusted);
    facts.has_untrusted_archive_script = match archive_trust {
        krill_proto::orchestration::ArchiveScriptTrust::None => false,
        krill_proto::orchestration::ArchiveScriptTrust::Trusted => !daemon_socket_ready,
        krill_proto::orchestration::ArchiveScriptTrust::Untrusted => true,
    };

    let has_only_ignored = !facts.has_uncommitted_changes
        && !facts.has_active_git_operation
        && !facts.git_status_unknown
        && !facts.has_unpushed_commits
        && !facts.ignored_files.is_empty();
    let verdict = evaluate_worktree_policy(&facts, policy, false);
    (verdict, has_only_ignored, archive_trust)
}

fn cli_has_active_git_operation(repo: &Path, wt: &Path) -> bool {
    let Ok(out) = run_git(
        repo,
        [
            OsString::from("-C"),
            krill_proto::os::shell_path(wt).into_os_string(),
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
            krill_proto::os::shell_path(wt).into_os_string(),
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
    let wt_arg = krill_proto::os::shell_path(wt).into_os_string();
    let wt_out = run_git(
        repo,
        [
            OsString::from("-C"),
            wt_arg.clone(),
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
    let is_ancestor = match anc.status.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err("merge-base failed".to_owned()),
    };
    let merged = wt_head != main_head
        && is_ancestor
        && !cli_on_first_parent_line(repo, &wt_head, &main_head)?;
    let unchanged = wt_head == main_head || is_ancestor;
    let unpushed = if is_ancestor {
        false
    } else {
        let up = run_git(
            repo,
            [
                OsString::from("-C"),
                wt_arg.clone(),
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
                    wt_arg,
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

fn cli_on_first_parent_line(repo: &Path, wt_head: &str, main_head: &str) -> Result<bool, String> {
    let exclude = format!("^{wt_head}");
    let walk = run_git(
        repo,
        ["rev-list", "--first-parent", main_head, exclude.as_str()],
    )?;
    if !walk.status.success() {
        return Err("rev-list --first-parent failed".to_owned());
    }
    let walk_text = String::from_utf8_lossy(&walk.stdout);
    let Some(oldest) = walk_text.lines().map(str::trim).rfind(|l| !l.is_empty()) else {
        return Ok(true);
    };
    let parents = run_git(repo, ["rev-list", "--parents", "-n", "1", oldest])?;
    if !parents.status.success() {
        return Err("rev-list --parents failed".to_owned());
    }
    let parents_text = String::from_utf8_lossy(&parents.stdout);
    Ok(parents_text.split_whitespace().nth(1) == Some(wt_head))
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
        for (wt, branch, file) in [
            (&wt_clean, "b-clean", "clean.txt"),
            (&wt_ignored, "b-ignored", "ignored.txt"),
            (&wt_live, "b-live", "live.txt"),
        ] {
            git(
                &repo,
                &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
            );
            fs::write(wt.join(file), "merged\n").unwrap();
            git(wt, &["add", "."]);
            git(wt, &["commit", "-m", branch]);
            git(&repo, &["merge", "--no-ff", "-m", branch, branch]);
        }
        fs::write(wt_ignored.join(".env"), "KEY=1\n").unwrap();

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };

        let mut live_cb = || Some(vec![wt_live.clone()]);
        let preview = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(std::slice::from_ref(&wt_live)),
            &mut live_cb,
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
            &[],
            &policy,
            Some(std::slice::from_ref(&wt_live)),
            &mut live_cb,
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

    #[test]
    fn policy_cleanup_rejects_legacy_flags_and_filters_by_worktree_scope() {
        for bad in [
            vec!["--policy", "--pr", "merged"],
            vec!["--pr=closed", "--policy"],
            vec!["--policy", "--merged"],
            vec!["--policy", "--closed"],
            vec!["--policy", "--idle-days", "7"],
            vec!["--idle-days=14", "--rule-merged"],
            vec!["--policy", "--exclude-dirty"],
            vec!["--policy", "--include-dirty"],
            vec!["--policy", "--force"],
        ] {
            let os_args: Vec<OsString> = bad.iter().map(OsString::from).collect();
            let err = parse_cleanup_args(&os_args).unwrap_err();
            assert!(
                err.contains("--policy"),
                "expected clear --policy conflict error for {bad:?}, got {err}"
            );
        }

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
        let root = std::env::temp_dir().join(format!("mk-cli-policy-scope-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "r\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        let wt_a = root.join("wt-a");
        let wt_b = root.join("wt-b");
        for (wt, branch, file) in [(&wt_a, "feat-a", "a.txt"), (&wt_b, "feat-b", "b.txt")] {
            git(
                &repo,
                &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
            );
            fs::write(wt.join(file), "x\n").unwrap();
            git(wt, &["add", "."]);
            git(wt, &["commit", "-m", branch]);
            git(&repo, &["merge", "--no-ff", "-m", branch, branch]);
        }

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };
        let mut no_live = || Some(Vec::new());
        let applied = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            std::slice::from_ref(&wt_a),
            &policy,
            Some(&[]),
            &mut no_live,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(applied.rows.len(), 1);
        assert_eq!(applied.counts.removed, 1);
        assert!(!wt_a.exists(), "selected worktree should be removed");
        assert!(wt_b.exists(), "unselected worktree must not be touched");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn policy_cleanup_does_not_treat_fresh_or_behind_worktree_as_merged() {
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
        let root = std::env::temp_dir().join(format!("mk-cli-policy-fresh-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "r\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        // Untouched branch that falls behind main and behind another branch's merge commit.
        let wt_behind = root.join("wt-behind");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-behind",
                wt_behind.to_str().unwrap(),
            ],
        );

        fs::write(repo.join("main.txt"), "m\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "advance main"]);

        let wt_merged = root.join("wt-merged");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-merged",
                wt_merged.to_str().unwrap(),
            ],
        );
        fs::write(wt_merged.join("merged.txt"), "ok\n").unwrap();
        git(&wt_merged, &["add", "."]);
        git(&wt_merged, &["commit", "-m", "feat-merged"]);
        git(
            &repo,
            &["merge", "--no-ff", "-m", "merge feat-merged", "feat-merged"],
        );

        // Fresh worktree at current main HEAD (wt_head == main_head).
        let wt_fresh = root.join("wt-fresh");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-fresh",
                wt_fresh.to_str().unwrap(),
            ],
        );

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };
        let mut no_live = || Some(Vec::new());
        let applied = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut no_live,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(applied.counts.removed, 1);
        assert!(
            !wt_merged.exists(),
            "merged branch worktree should be removed"
        );
        assert!(
            wt_fresh.exists(),
            "fresh worktree (wt_head == main_head) must not be treated as merged"
        );
        assert!(
            wt_behind.exists(),
            "untouched behind-main worktree must not be treated as merged"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn policy_cleanup_orchestration_worker_protects_main_ordinary_and_active_dispatch() {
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
        let root = std::env::temp_dir().join(format!("mk-cli-policy-orch-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "r\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        let wt_ordinary = root.join("wt-ordinary");
        let wt_child_active = root.join("wt-child-active");
        let wt_child_released = root.join("wt-child-released");
        for (wt, branch) in [
            (&wt_ordinary, "b-ordinary"),
            (&wt_child_active, "b-child-active"),
            (&wt_child_released, "b-child-released"),
        ] {
            git(
                &repo,
                &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
            );
        }

        // Only child worktrees have recorded Krill parent lineage.
        WorktreeStore::mutate(&state, |store| {
            store.set_parent(
                &wt_child_active.to_string_lossy(),
                Some(&repo.to_string_lossy()),
            )?;
            store.set_parent(
                &wt_child_released.to_string_lossy(),
                Some(&repo.to_string_lossy()),
            )?;
            Ok(())
        })
        .unwrap();

        OrchestrationStore::mutate(&state, |store| {
            let run = store.create_run("cli-orch-cleanup", None)?;
            let mut release_in = |name: &str, dir: &Path| -> std::io::Result<()> {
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
            release_in("w-main", &repo)?;
            release_in("w-ordinary", &wt_ordinary)?;
            release_in("w-child-active-old", &wt_child_active)?;
            release_in("w-child-released", &wt_child_released)?;
            store.start_worker(
                &run.id,
                None,
                "w-child-active-now",
                "claude",
                None,
                &wt_child_active.to_string_lossy(),
                "active",
            )?;
            Ok(())
        })
        .unwrap();

        let policy = WorkspaceCleanupPolicy {
            orchestration_workers: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };
        let mut no_live = || Some(Vec::new());
        let applied = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut no_live,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(applied.counts.removed, 1);
        assert!(repo.exists(), "main worktree must never be deleted");
        assert!(
            wt_ordinary.exists(),
            "ordinary worktree without child lineage must never be deleted"
        );
        assert!(
            wt_child_active.exists(),
            "child worktree with an active dispatch must never be deleted"
        );
        assert!(
            !wt_child_released.exists(),
            "released child worktree with no active dispatch should be deleted"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn policy_cleanup_dry_run_archive_parity_missing_daemon_and_live_recheck() {
        use krill_proto::workspace_cleanup::CleanupKeepCause;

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
            std::env::temp_dir().join(format!("mk-cli-policy-parity-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "r\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        let wt = root.join("wt-merged");
        git(
            &repo,
            &["worktree", "add", "-b", "feat-m", wt.to_str().unwrap()],
        );
        fs::write(wt.join("m.txt"), "m\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-m", "feat-m"]);
        git(&repo, &["merge", "--no-ff", "-m", "merge feat-m", "feat-m"]);

        // 1. Missing daemon socket returns Err (never Ok(vec![])), keeping all worktrees.
        let missing_sock = root.join("no-such-krilld.sock");
        assert!(
            query_policy_live_session_cwds_at(&missing_sock).is_err(),
            "unreachable daemon must return Err so policy cleanup fails closed"
        );
        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            ..WorkspaceCleanupPolicy::default()
        };
        let mut unreachable = || None;
        let unknown_report = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            None,
            &mut unreachable,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(unknown_report.counts.removed, 0);
        assert!(wt.exists());
        let wt_key = krill_proto::orchestration::worktree_key(&wt);
        let row = unknown_report
            .rows
            .iter()
            .find(|r| krill_proto::orchestration::worktree_key(&r.verdict.path) == wt_key)
            .unwrap();
        assert_eq!(
            row.verdict.keep_cause,
            Some(CleanupKeepCause::TerminalUnknown)
        );

        // 2. Dry-run and apply evaluate archive-script trust identically when `paths` is shared.
        WorktreeStore::mutate(&state, |store| {
            store.archive_scripts.insert(
                krill_proto::orchestration::worktree_key(&repo),
                "echo bye".to_owned(),
            );
            Ok(())
        })
        .unwrap();
        let fake_sock = root.join("fake-krilld.sock");
        fs::write(&fake_sock, b"").unwrap();
        let fake_paths = Paths {
            socket: fake_sock,
            holder: root.join("holder"),
            krilld: root.join("krilld"),
        };
        let mut no_live = || Some(Vec::new());
        let preview_with_paths = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut no_live,
            now_unix_secs(),
            true,
            Some(&fake_paths),
            Some(&state),
        );
        let preview_without_paths = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut no_live,
            now_unix_secs(),
            true,
            None,
            Some(&state),
        );
        let p_with = preview_with_paths
            .rows
            .iter()
            .find(|r| krill_proto::orchestration::worktree_key(&r.verdict.path) == wt_key)
            .unwrap();
        let p_without = preview_without_paths
            .rows
            .iter()
            .find(|r| krill_proto::orchestration::worktree_key(&r.verdict.path) == wt_key)
            .unwrap();
        assert_eq!(
            p_with.verdict.action,
            CleanupAction::Delete,
            "dry-run with daemon paths must match apply and plan Delete"
        );
        assert_eq!(
            p_without.verdict.keep_cause,
            Some(CleanupKeepCause::ArchiveScript),
            "without daemon paths, archive hook blocks deletion"
        );
        let apply_without_paths = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut no_live,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(apply_without_paths.counts.removed, 0);
        assert!(wt.exists());
        let a_without = apply_without_paths
            .rows
            .iter()
            .find(|r| krill_proto::orchestration::worktree_key(&r.verdict.path) == wt_key)
            .unwrap();
        assert_eq!(a_without.verdict, p_without.verdict);

        // Clear archive script so we can test live-session re-query right before removal.
        WorktreeStore::mutate(&state, |store| {
            store.archive_scripts.clear();
            Ok(())
        })
        .unwrap();
        // 3. Initial evaluation sees 0 live sessions, but re-query right before removal sees a
        //    live session in `wt` -> kept on recheck!
        let mut recheck_calls = 0usize;
        let mut newly_live = || {
            recheck_calls += 1;
            Some(vec![wt.clone()])
        };
        let rechecked = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut newly_live,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(recheck_calls, 1);
        assert_eq!(rechecked.counts.removed, 0);
        assert!(
            wt.exists(),
            "worktree with newly started session must be kept"
        );
        let recheck_row = rechecked
            .rows
            .iter()
            .find(|r| krill_proto::orchestration::worktree_key(&r.verdict.path) == wt_key)
            .unwrap();
        assert!(recheck_row.kept_on_recheck);
        assert_eq!(
            recheck_row.verdict.keep_cause,
            Some(CleanupKeepCause::TerminalRunning)
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cli_live_session_containment_handles_windows_verbatim_and_case() {
        let wt = Path::new(r"\\?\C:\Users\Dev\Worktrees\wt-main");
        let cwds = vec![PathBuf::from("c:/users/dev/worktrees/wt-main/sub/dir")];
        let sibling = vec![PathBuf::from(r"C:\Users\Dev\Worktrees\wt-main-2\sub")];
        assert!(cli_has_live_session_in(wt, &cwds));
        assert!(!cli_has_live_session_in(wt, &sibling));

        let candidate = WorktreeCleanupCandidate {
            repo: PathBuf::from(r"C:\Users\Dev\Repo"),
            repo_name: "Repo".into(),
            path: wt.to_path_buf(),
            name: "wt-main".into(),
            branch: Some("feat".into()),
            is_main: false,
            locked: false,
            dirty: false,
            dirty_count: 0,
            merged_into_main: true,
            pr_state: CleanupPrState::Merged,
            pr_number: None,
            last_active_secs: 0,
            idle_days: 10,
            disk_bytes: 0,
            artifact_bytes: 0,
        };
        let (idle, busy) = split_active_session_cwds(&[candidate], &cwds);
        assert!(idle.is_empty());
        assert_eq!(busy.len(), 1);
    }

    #[test]
    fn policy_cleanup_keeps_untrusted_repo_archive_script_even_with_daemon_and_ignored_files() {
        use krill_proto::workspace_cleanup::CleanupKeepCause;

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
        let root = std::env::temp_dir().join(format!(
            "mk-cli-policy-untrusted-archive-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);

        let wt = root.join("wt-merged");
        git(
            &repo,
            &["worktree", "add", "-b", "feat-u", wt.to_str().unwrap()],
        );
        fs::write(wt.join("u.txt"), "u\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-m", "feat-u"]);
        git(&repo, &["merge", "--no-ff", "-m", "merge feat-u", "feat-u"]);
        fs::write(wt.join("ignored.log"), "ignored\n").unwrap();

        // Untrusted repo-defined archive script (not in setup-trust and not in WorktreeStore).
        fs::write(
            repo.join("krill.toml"),
            "[worktree]\narchive = \"echo untrusted\"\n",
        )
        .unwrap();

        let fake_sock = root.join("fake-krilld.sock");
        fs::write(&fake_sock, b"").unwrap();
        let fake_paths = Paths {
            socket: fake_sock,
            holder: root.join("holder"),
            krilld: root.join("krilld"),
        };
        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            keep_when: CleanupKeepWhen::Uncommitted,
            ..WorkspaceCleanupPolicy::default()
        };
        let mut no_live = || Some(Vec::new());
        let wt_key = krill_proto::orchestration::worktree_key(&wt);

        for dry_run in [true, false] {
            let report = run_policy_cleanup_with_inputs(
                std::slice::from_ref(&repo),
                &[],
                &policy,
                Some(&[]),
                &mut no_live,
                now_unix_secs(),
                dry_run,
                Some(&fake_paths),
                Some(&state),
            );
            assert_eq!(report.counts.removed, 0);
            let row = report
                .rows
                .iter()
                .find(|r| krill_proto::orchestration::worktree_key(&r.verdict.path) == wt_key)
                .unwrap();
            assert_eq!(row.verdict.action, CleanupAction::Keep);
            assert_eq!(
                row.verdict.keep_cause,
                Some(CleanupKeepCause::ArchiveScript),
                "untrusted archive script must be kept in both dry-run and apply modes"
            );
            assert!(wt.exists());
        }

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cli_policy_cleanup_allow_ignored_removes_ignored_only_and_refuses_late_untracked_or_locked()
    {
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
            std::env::temp_dir().join(format!("mk-cli-policy-ignored-safe-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);

        let wt_ignored = root.join("wt-ignored");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-ig",
                wt_ignored.to_str().unwrap(),
            ],
        );
        fs::write(wt_ignored.join("ig.txt"), "ig\n").unwrap();
        git(&wt_ignored, &["add", "."]);
        git(&wt_ignored, &["commit", "-m", "feat-ig"]);
        git(
            &repo,
            &["merge", "--no-ff", "-m", "merge feat-ig", "feat-ig"],
        );
        fs::write(wt_ignored.join("cache.log"), "ignored\n").unwrap();

        let wt_late_lock = root.join("wt-late-lock");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-lock",
                wt_late_lock.to_str().unwrap(),
            ],
        );
        fs::write(wt_late_lock.join("lk.txt"), "lk\n").unwrap();
        git(&wt_late_lock, &["add", "."]);
        git(&wt_late_lock, &["commit", "-m", "feat-lock"]);
        git(
            &repo,
            &["merge", "--no-ff", "-m", "merge feat-lock", "feat-lock"],
        );

        let policy = WorkspaceCleanupPolicy {
            merged: CleanupRule::toggle(true),
            keep_when: CleanupKeepWhen::Uncommitted,
            ..WorkspaceCleanupPolicy::default()
        };
        let repo_for_cb = repo.clone();
        let wt_to_lock = wt_late_lock.clone();
        let mut locked = false;
        let mut live_cb = || {
            if !locked {
                locked = true;
                assert!(
                    Command::new("git")
                        .current_dir(&repo_for_cb)
                        .args(["worktree", "lock", wt_to_lock.to_str().unwrap()])
                        .status()
                        .unwrap()
                        .success()
                );
            }
            Some(Vec::new())
        };
        let report = run_policy_cleanup_with_inputs(
            std::slice::from_ref(&repo),
            &[],
            &policy,
            Some(&[]),
            &mut live_cb,
            now_unix_secs(),
            false,
            None,
            Some(&state),
        );
        assert_eq!(report.counts.removed, 1);
        assert!(
            !wt_ignored.exists(),
            "ignored-only merged worktree must be safely removed without daemon force"
        );
        assert!(
            wt_late_lock.exists(),
            "worktree locked before action must be preserved by cli_recheck_before_action"
        );

        // Also verify `remove_worktree_git_with_options(..., allow_ignored: true)` refuses
        // deletion if an untracked file exists alongside ignored files.
        let wt_dirty_race = root.join("wt-dirty-race");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-race",
                wt_dirty_race.to_str().unwrap(),
            ],
        );
        fs::write(wt_dirty_race.join("build.log"), "ignored\n").unwrap();
        fs::write(wt_dirty_race.join("precious.txt"), "do not lose\n").unwrap();
        let req_race = RemoveWorktree {
            repo: repo.as_os_str().as_bytes().to_vec(),
            path: wt_dirty_race.as_os_str().as_bytes().to_vec(),
            force: false,
        };
        let err =
            crate::worktree::space::remove_worktree_git_with_options(&req_race, Some(&state), true)
                .unwrap_err();
        assert!(err.contains("dirty"), "{err}");
        assert!(wt_dirty_race.join("precious.txt").is_file());

        fs::remove_dir_all(&root).ok();
    }
}
