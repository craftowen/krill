//! MK-090: process-wide gh pacing shared by every window, refresh and create action.
//! No remote writes happen on refresh; creation opens gh's browser form only on user action.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, Focusable as _, Task, Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use serde::Deserialize;

use crate::i18n::catalog::pull_request as text;
pub use crate::i18n::catalog::pull_request::{CREATE, FAILED, MISSING, PACED};

pub mod checks;
pub use checks::*;

const WINDOW: Duration = Duration::from_secs(300);
const GAP: Duration = Duration::from_secs(10);
const REFRESH: Duration = Duration::from_secs(60);
pub const MAX_CONCURRENT: usize = 4;
pub(super) const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Missing,
    Failed(Failure),
    NoPr,
    Open,
    Draft,
    Merged,
    Closed,
}

impl Status {
    pub fn badge(&self) -> Option<&'static str> {
        match self {
            Self::Open => Some(text::OPEN.get()),
            Self::Draft => Some(text::DRAFT.get()),
            Self::Merged => Some(text::MERGED.get()),
            Self::Closed => Some(text::CLOSED.get()),
            _ => None,
        }
    }

    pub fn guidance(&self) -> Option<&'static str> {
        match self {
            Self::Missing => Some(MISSING.get()),
            Self::Failed(failure) => Some(failure.guidance()),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Budget(VecDeque<Instant>);
impl Budget {
    fn reserve(&mut self, now: Instant) -> bool {
        while self
            .0
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= WINDOW)
        {
            self.0.pop_front();
        }
        if self.0.len() >= 20
            || self
                .0
                .back()
                .is_some_and(|t| now.saturating_duration_since(*t) < GAP)
        {
            return false;
        }
        self.0.push_back(now);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Refresh,
    Create,
}

/// OWE-924(MK-229): PR 병합 방식(`gh pr merge --squash | --rebase | --merge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrMergeMethod {
    Squash,
    Rebase,
    Merge,
}

impl PrMergeMethod {
    #[must_use]
    pub const fn flag(self) -> &'static str {
        match self {
            Self::Squash => "--squash",
            Self::Rebase => "--rebase",
            Self::Merge => "--merge",
        }
    }
}

/// OWE-738(MK-184): AI 생성 또는 사용자 입력 PR 초안(제목 + 마크다운 본문).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub title: String,
    pub body: String,
}

pub trait Runner: Send + Sync {
    fn run(&self, folder: &Path, branch: &str, action: Action) -> io::Result<Status>;

    fn create_pr(
        &self,
        folder: &Path,
        branch: &str,
        title: &str,
        body: &str,
    ) -> io::Result<Status> {
        let _ = (title, body);
        self.run(folder, branch, Action::Create)
    }

    fn generate_draft(&self, folder: &Path, branch: &str) -> io::Result<Draft> {
        generate_pr_draft(folder, branch)
    }

    fn inspect_pr(&self, folder: &Path, branch: &str) -> io::Result<PrInspection> {
        let _ = (folder, branch);
        Ok(PrInspection::default())
    }

    fn merge_pr(&self, folder: &Path, branch: &str, method: PrMergeMethod) -> io::Result<()> {
        let _ = (folder, branch, method);
        Ok(())
    }

    fn merge_context_branch(&self, _folder: &Path) -> io::Result<Option<String>> {
        Ok(None)
    }

    /// 기존 runner에는 명시 PR URL을 전달하고, gh runner는 head 일치도 강제한다.
    fn merge_pr_snapshot(
        &self,
        folder: &Path,
        target: &PrInspection,
        method: PrMergeMethod,
    ) -> io::Result<()> {
        self.merge_pr(folder, &target.url, method)
    }

    fn set_pr_draft(&self, folder: &Path, branch: &str, to_draft: bool) -> io::Result<()> {
        let _ = (folder, branch, to_draft);
        Ok(())
    }
}

struct Entry {
    branch: String,
    at: Instant,
    status: Status,
}
#[derive(Default)]
struct State {
    budget: Budget,
    in_flight: usize,
    cache: BTreeMap<PathBuf, Entry>,
}
impl State {
    fn reserve_refresh(&mut self, now: Instant) -> bool {
        if self.in_flight >= MAX_CONCURRENT || !self.budget.reserve(now) {
            return false;
        }
        self.in_flight += 1;
        true
    }

    fn reserve_interactive(&mut self) -> bool {
        if self.in_flight >= MAX_CONCURRENT {
            return false;
        }
        self.in_flight += 1;
        true
    }
}

struct SlotGuard<'a>(&'a Mutex<State>);
impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.in_flight = state.in_flight.saturating_sub(1);
        }
    }
}

pub struct Service {
    state: Mutex<State>,
    runner: Arc<dyn Runner>,
}
impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service").finish_non_exhaustive()
    }
}

impl Service {
    pub fn new(runner: Arc<dyn Runner>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            runner,
        }
    }

    fn reserve_slot(&self, _now: Instant) -> Result<SlotGuard<'_>, &'static str> {
        let mut state = self.state.lock().map_err(|_| text::GH_FAILED.get())?;
        if !state.reserve_interactive() {
            return Err(PACED.get());
        }
        drop(state);
        Ok(SlotGuard(&self.state))
    }

    /// Refresh at most one due branch; oldest entries win so large sidebars do not starve.
    pub fn refresh(
        &self,
        branches: &BTreeMap<PathBuf, String>,
        now: Instant,
    ) -> BTreeMap<PathBuf, Status> {
        let candidate = {
            let Ok(mut state) = self.state.lock() else {
                return BTreeMap::new();
            };
            state.cache.retain(|path, entry| {
                branches.get(path).map_or_else(
                    || now.saturating_duration_since(entry.at) < WINDOW * 3,
                    |branch| branch == &entry.branch,
                )
            });
            let candidate = branches
                .iter()
                .filter(|(path, _)| {
                    state
                        .cache
                        .get(*path)
                        .is_none_or(|entry| now.saturating_duration_since(entry.at) >= REFRESH)
                })
                .min_by_key(|(path, _)| state.cache.get(*path).map(|entry| entry.at))
                .map(|(path, branch)| (path.clone(), branch.clone()));
            candidate
                .filter(|_| state.reserve_refresh(now))
                .map(|(path, branch)| {
                    state
                        .cache
                        .entry(path.clone())
                        .and_modify(|e| e.at = now)
                        .or_insert(Entry {
                            branch: branch.clone(),
                            at: now,
                            status: Status::NoPr,
                        });
                    (path, branch, SlotGuard(&self.state))
                })
        };
        if let Some((path, branch, _slot)) = candidate {
            let status = self
                .runner
                .run(&path, &branch, Action::Refresh)
                .unwrap_or_else(|e| status_error(&e));
            if let Ok(mut state) = self.state.lock()
                && let Some(entry) = state.cache.get_mut(&path)
                && entry.branch == branch
            {
                entry.status = status;
            }
        }
        self.state
            .lock()
            .map(|state| {
                state
                    .cache
                    .iter()
                    .filter(|(p, _)| branches.contains_key(*p))
                    .map(|(p, e)| (p.clone(), e.status.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A pull request's state and title by its URL (a bot item's PR chip), under the same pacing
    /// as every other gh call.
    pub fn view_url(&self, url: &str, now: Instant) -> Result<(Status, String), &'static str> {
        let _slot = self.reserve_slot(now)?;
        let executable = find_executable("gh", &["/opt/homebrew/bin/gh", "/usr/local/bin/gh"]);
        let mut cmd = crate::platform::background_command(executable);
        cmd.env_remove("GH_REPO")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["pr", "view", url, "--json", "state,isDraft,title"]);
        let bytes = execute(&mut cmd, TIMEOUT).map_err(|_| text::GH_FAILED.get())?;
        parse_view(&bytes).ok_or(text::GH_FAILED.get())
    }

    pub fn create(&self, folder: &Path, branch: &str, now: Instant) -> Result<(), &'static str> {
        let _slot = self.reserve_slot(now)?;
        self.runner
            .run(folder, branch, Action::Create)
            .map(|_| ())
            .map_err(|e| failure_text(&e))
    }

    pub fn create_with_draft(
        &self,
        folder: &Path,
        branch: &str,
        title: &str,
        body: &str,
        now: Instant,
    ) -> Result<(), &'static str> {
        let _slot = self.reserve_slot(now)?;
        self.runner
            .create_pr(folder, branch, title, body)
            .map(|_| ())
            .map_err(|e| failure_text(&e))
    }

    pub fn generate_draft(&self, folder: &Path, branch: &str) -> Result<Draft, String> {
        self.runner
            .generate_draft(folder, branch)
            .map_err(|e| e.to_string())
    }

    pub fn inspect(&self, folder: &Path, branch: &str) -> Result<PrInspection, &'static str> {
        self.inspect_at(folder, branch, Instant::now())
    }

    pub fn inspect_at(
        &self,
        folder: &Path,
        branch: &str,
        now: Instant,
    ) -> Result<PrInspection, &'static str> {
        let _slot = self.reserve_slot(now)?;
        self.runner
            .inspect_pr(folder, branch)
            .map_err(|e| failure_text(&e))
    }

    pub fn merge(
        &self,
        folder: &Path,
        branch: &str,
        method: PrMergeMethod,
    ) -> Result<(), &'static str> {
        let _slot = self.reserve_slot(Instant::now())?;
        self.runner
            .merge_pr(folder, branch, method)
            .map_err(|e| failure_text(&e))
    }

    /// 확인한 PR과 현재 스냅샷이 같을 때만 명시 PR 대상을 병합한다.
    pub fn merge_confirmed(
        &self,
        folder: &Path,
        branch: &str,
        target: &PrInspection,
        method: PrMergeMethod,
    ) -> Result<(), String> {
        if !target.mergeable_snapshot() {
            return Err(text::MERGE_TARGET_MISSING.get().to_owned());
        }
        let _slot = self.reserve_slot(Instant::now()).map_err(str::to_owned)?;
        if self
            .runner
            .merge_context_branch(folder)
            .map_err(|error| error.to_string())?
            .is_some_and(|current| current != branch)
        {
            return Err(text::MERGE_TARGET_CHANGED.get().to_owned());
        }
        let current = self
            .runner
            .inspect_pr(folder, branch)
            .map_err(|error| error.to_string())?;
        if !current.same_merge_target(target)
            || self
                .runner
                .merge_context_branch(folder)
                .map_err(|error| error.to_string())?
                .is_some_and(|current| current != branch)
        {
            return Err(text::MERGE_TARGET_CHANGED.get().to_owned());
        }
        self.runner
            .merge_pr_snapshot(folder, target, method)
            .map_err(|error| error.to_string())
    }

    pub fn set_draft(
        &self,
        folder: &Path,
        branch: &str,
        to_draft: bool,
    ) -> Result<(), &'static str> {
        let _slot = self.reserve_slot(Instant::now())?;
        self.runner
            .set_pr_draft(folder, branch, to_draft)
            .map_err(|e| failure_text(&e))
    }
}

/// 조회·생성 실패 원인. stderr는 읽지 않는다(비밀 노출·로케일 의존 없음).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// gh 종료 코드 4(gh 문서: 인증 필요).
    Auth,
    TimedOut,
    Other,
}

impl Failure {
    fn of(error: &io::Error) -> Self {
        if error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync + 'static>::is::<GhAuthRequired>)
        {
            Self::Auth
        } else if error.kind() == io::ErrorKind::TimedOut {
            Self::TimedOut
        } else {
            Self::Other
        }
    }

    pub fn guidance(self) -> &'static str {
        match self {
            Self::Auth => FAILED.get(),
            Self::TimedOut => text::TIMED_OUT.get(),
            Self::Other => text::GH_FAILED.get(),
        }
    }
}

/// `execute`가 gh 종료 코드 4에 붙이는 표지.
#[derive(Debug)]
struct GhAuthRequired;
impl std::fmt::Display for GhAuthRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("gh authentication required")
    }
}
impl std::error::Error for GhAuthRequired {}

fn status_error(error: &io::Error) -> Status {
    if error.kind() == io::ErrorKind::NotFound {
        Status::Missing
    } else {
        Status::Failed(Failure::of(error))
    }
}

fn failure_text(error: &io::Error) -> &'static str {
    match status_error(error) {
        Status::Failed(failure) => failure.guidance(),
        _ => MISSING.get(),
    }
}

pub fn has_github_remote(folder: &Path) -> bool {
    let mut cmd = crate::platform::background_command("git");
    cmd.current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["config", "--get-regexp", r"^remote\..*\.(url|gh-resolved)$"]);
    let Ok(out) = execute(&mut cmd, TIMEOUT) else {
        return false;
    };
    has_github_remote_config(&String::from_utf8_lossy(&out))
}

pub(crate) fn has_github_remote_config(config_output: &str) -> bool {
    let custom_host = std::env::var("GH_HOST")
        .ok()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty());
    config_output.lines().any(|line| {
        let line = line.trim();
        if line.is_empty() {
            return false;
        }
        let Some((key, value)) = line.split_once(char::is_whitespace) else {
            return false;
        };
        let value = value.trim().to_ascii_lowercase();
        if key.ends_with(".gh-resolved") {
            return !value.is_empty() && value != "false";
        }
        value.contains("github")
            || custom_host
                .as_deref()
                .is_some_and(|host| value.contains(host))
    })
}

pub fn shared() -> Arc<Service> {
    static SERVICE: OnceLock<Arc<Service>> = OnceLock::new();
    SERVICE
        .get_or_init(|| Arc::new(Service::new(Arc::new(Gh))))
        .clone()
}

struct Gh;
impl Runner for Gh {
    fn run(&self, folder: &Path, branch: &str, action: Action) -> io::Result<Status> {
        let branch = branch.trim();
        if branch.is_empty() || branch == "HEAD" {
            return Ok(Status::NoPr);
        }
        if action == Action::Refresh {
            if !has_github_remote(folder) || is_default_branch(folder, branch) {
                return Ok(Status::NoPr);
            }
            let status = refresh_branch_status(folder, branch)?;
            if status != Status::NoPr {
                return Ok(status);
            }
            if let Some(upstream) = tracked_upstream_branch(folder, branch) {
                return refresh_branch_status(folder, &upstream);
            }
            return Ok(Status::NoPr);
        }
        execute(&mut command(folder, branch, action), TIMEOUT)?;
        Ok(Status::NoPr)
    }

    fn create_pr(
        &self,
        folder: &Path,
        branch: &str,
        title: &str,
        body: &str,
    ) -> io::Result<Status> {
        let mut cmd = create_command(folder, branch, title, body);
        execute(&mut cmd, TIMEOUT)?;
        Ok(Status::NoPr)
    }

    fn inspect_pr(&self, folder: &Path, branch: &str) -> io::Result<PrInspection> {
        checks::inspect_with_gh(folder, branch)
    }

    fn merge_pr(&self, folder: &Path, branch: &str, method: PrMergeMethod) -> io::Result<()> {
        let mut cmd = merge_command(folder, branch, method);
        execute(&mut cmd, TIMEOUT)?;
        Ok(())
    }

    fn merge_context_branch(&self, folder: &Path) -> io::Result<Option<String>> {
        git_output(folder, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|branch| Some(branch.trim().to_owned()))
    }

    fn merge_pr_snapshot(
        &self,
        folder: &Path,
        target: &PrInspection,
        method: PrMergeMethod,
    ) -> io::Result<()> {
        let mut cmd = confirmed_merge_command(folder, target, method)?;
        execute(&mut cmd, TIMEOUT)?;
        Ok(())
    }

    fn set_pr_draft(&self, folder: &Path, branch: &str, to_draft: bool) -> io::Result<()> {
        let mut cmd = ready_command(folder, branch, to_draft);
        execute(&mut cmd, TIMEOUT)?;
        Ok(())
    }
}

const WINDOWS_EXE_EXTENSIONS: [&str; 3] = ["exe", "cmd", "bat"];

fn has_windows_executable_extension(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| {
            WINDOWS_EXE_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

fn executable_candidates_for(dir: &Path, name: &str, windows: bool) -> Vec<PathBuf> {
    if windows {
        if has_windows_executable_extension(Path::new(name)) {
            return vec![dir.join(name)];
        }
        WINDOWS_EXE_EXTENSIONS
            .iter()
            .map(|ext| dir.join(format!("{name}.{ext}")))
            .collect()
    } else {
        vec![dir.join(name)]
    }
}

fn fallback_candidates_for(fallback: &str, windows: bool) -> Vec<PathBuf> {
    let path = PathBuf::from(fallback);
    if !windows || has_windows_executable_extension(&path) {
        return vec![path];
    }
    WINDOWS_EXE_EXTENSIONS
        .iter()
        .map(|ext| PathBuf::from(format!("{fallback}.{ext}")))
        .collect()
}

pub(super) fn find_executable(name: &str, fallbacks: &[&str]) -> PathBuf {
    find_executable_in_for(
        name,
        std::env::var_os("PATH").as_deref(),
        fallbacks,
        cfg!(windows),
    )
}

fn find_executable_in_for(
    name: &str,
    path_env: Option<&std::ffi::OsStr>,
    fallbacks: &[&str],
    windows: bool,
) -> PathBuf {
    let exe = path_env
        .and_then(|path| {
            std::env::split_paths(path)
                .flat_map(|dir| executable_candidates_for(&dir, name, windows))
                .find(|candidate| executable_for(candidate, windows))
        })
        .or_else(|| {
            fallbacks
                .iter()
                .flat_map(|fallback| fallback_candidates_for(fallback, windows))
                .find(|candidate| executable_for(candidate, windows))
        })
        .unwrap_or_else(|| name.into());
    std::fs::canonicalize(&exe).unwrap_or(exe)
}

fn command(folder: &Path, branch: &str, action: Action) -> Command {
    // Finder's PATH may omit Homebrew. Still prefer the user's PATH installation.
    let executable = find_executable("gh", &["/opt/homebrew/bin/gh", "/usr/local/bin/gh"]);
    let mut cmd = crate::platform::background_command(executable);
    cmd.current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GH_REPO")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    if action == Action::Create {
        cmd.args(["pr", "create", "--web", "--head", branch]);
    } else {
        cmd.args([
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "all",
            "--limit",
            "1",
            "--json",
            "state,isDraft,headRefOid",
        ]);
    }
    cmd
}

fn refresh_branch_status(folder: &Path, branch: &str) -> io::Result<Status> {
    let bytes = execute(&mut command(folder, branch, Action::Refresh), TIMEOUT)?;
    let (status, head_ref_oid) = parse_with_head_oid(&bytes)?;
    if status == Status::Merged
        && head_ref_oid
            .as_deref()
            .is_some_and(|oid| is_stale_merged_pr(folder, oid))
    {
        return Ok(Status::NoPr);
    }
    Ok(status)
}

fn create_command(folder: &Path, branch: &str, title: &str, body: &str) -> Command {
    let mut cmd = command(folder, branch, Action::Create);
    let title = title.trim();
    if !title.is_empty() {
        cmd.args(["--title", title]);
    }
    let body = body.trim();
    if !body.is_empty() {
        cmd.args(["--body", body]);
    }
    cmd
}

pub fn merge_command(folder: &Path, branch: &str, method: PrMergeMethod) -> Command {
    let executable = find_executable("gh", &["/opt/homebrew/bin/gh", "/usr/local/bin/gh"]);
    let mut cmd = crate::platform::background_command(executable);
    cmd.current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GH_REPO")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["pr", "merge", branch, method.flag()]);
    cmd
}

/// PR URL과 head OID를 고정해 조회 이후 새 커밋이 올라와도 잘못 병합하지 않는다.
pub fn confirmed_merge_command(
    folder: &Path,
    target: &PrInspection,
    method: PrMergeMethod,
) -> io::Result<Command> {
    let Some(metadata) = target
        .metadata
        .as_ref()
        .filter(|_| target.mergeable_snapshot())
    else {
        return Err(io::Error::other(text::MERGE_TARGET_MISSING.get()));
    };
    let mut cmd = merge_command(folder, &target.url, method);
    cmd.args(["--match-head-commit", metadata.head_ref_oid.as_str()]);
    Ok(cmd)
}

pub fn ready_command(folder: &Path, branch: &str, to_draft: bool) -> Command {
    let executable = find_executable("gh", &["/opt/homebrew/bin/gh", "/usr/local/bin/gh"]);
    let mut cmd = crate::platform::background_command(executable);
    cmd.current_dir(folder)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GH_REPO")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["pr", "ready", branch]);
    if to_draft {
        cmd.arg("--undo");
    }
    cmd
}

fn executable(path: &Path) -> bool {
    executable_for(path, cfg!(windows))
}

fn executable_for(path: &Path, windows: bool) -> bool {
    if windows {
        has_windows_executable_extension(path) && path.metadata().is_ok_and(|m| m.is_file())
    } else {
        path.metadata()
            .is_ok_and(|m| m.is_file() && crate::platform::has_exec_bits(&m))
    }
}

struct Reap {
    child: Child,
    exited: bool,
}
impl Drop for Reap {
    fn drop(&mut self) {
        if !self.exited {
            krill_proto::os::kill_tree(&mut self.child);
        }
    }
}
pub(super) fn execute(cmd: &mut Command, timeout: Duration) -> io::Result<Vec<u8>> {
    execute_with_stdin(cmd, None, timeout)
}

fn execute_with_stdin(
    cmd: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let mut child = Reap {
        child: cmd
            .stdin(if stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
        exited: false,
    };
    let deadline = Instant::now() + timeout;
    let writer = if let Some(input) = stdin_bytes {
        let stdin = child
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing child stdin"))?;
        Some(crate::process_io::write(stdin, input.to_vec(), deadline)?)
    } else {
        None
    };
    let stdout = child
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing gh stdout"))?;
    let reader = crate::process_io::read(stdout, MAX_OUTPUT + 1, deadline)?;
    let mut output = None;
    let status = loop {
        if output.is_none()
            && let Some(captured) = reader.try_finish()
        {
            let captured = captured?;
            if captured.bytes.len() as u64 > MAX_OUTPUT {
                return Err(io::Error::other("gh output too large"));
            }
            if captured.timed_out {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "gh pipe timed out"));
            }
            output = Some(captured.bytes);
        }
        if let Some(status) = child.child.try_wait()? {
            child.exited = true;
            break status;
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "gh timed out"));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    drop(writer);
    let bytes = if let Some(output) = output {
        output
    } else {
        let captured = reader.finish(deadline + Duration::from_millis(50))?;
        if captured.timed_out {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "gh pipe timed out"));
        }
        if captured.bytes.len() as u64 > MAX_OUTPUT {
            return Err(io::Error::other("gh output too large"));
        }
        captured.bytes
    };
    if status.code() == Some(4) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            GhAuthRequired,
        ));
    }
    if !status.success() {
        return Err(io::Error::other("gh failed"));
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct PullRequest {
    state: String,
    #[serde(rename = "isDraft")]
    draft: bool,
    #[serde(rename = "headRefOid", default)]
    head_ref_oid: String,
}

/// `gh pr view --json state,isDraft,title`.
fn parse_view(bytes: &[u8]) -> Option<(Status, String)> {
    #[derive(Deserialize)]
    struct View {
        state: String,
        #[serde(rename = "isDraft", default)]
        draft: bool,
        #[serde(default)]
        title: String,
    }
    let pr: View = serde_json::from_slice(bytes).ok()?;
    let status = match pr.state.as_str() {
        "OPEN" if pr.draft => Status::Draft,
        "OPEN" => Status::Open,
        "MERGED" => Status::Merged,
        "CLOSED" => Status::Closed,
        _ => return None,
    };
    Some((status, pr.title))
}

#[cfg(test)]
fn parse(bytes: &[u8]) -> io::Result<Status> {
    parse_with_head_oid(bytes).map(|(status, _)| status)
}

fn parse_with_head_oid(bytes: &[u8]) -> io::Result<(Status, Option<String>)> {
    let prs: Vec<PullRequest> = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    match prs.first() {
        None => Ok((Status::NoPr, None)),
        Some(pr) => {
            let status = match pr.state.as_str() {
                "OPEN" if pr.draft => Status::Draft,
                "OPEN" => Status::Open,
                "MERGED" => Status::Merged,
                "CLOSED" => Status::Closed,
                _ => return Err(io::Error::other("unknown PR state")),
            };
            let oid =
                (!pr.head_ref_oid.trim().is_empty()).then(|| pr.head_ref_oid.trim().to_owned());
            Ok((status, oid))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOperation {
    Rebase,
    Merge,
    CherryPick,
}

impl GitOperation {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => text::GIT_OP_REBASE.get(),
            Self::Merge => text::GIT_OP_MERGE.get(),
            Self::CherryPick => text::GIT_OP_CHERRY_PICK.get(),
        }
    }
}

#[must_use]
pub fn detect_git_operation(folder: &Path) -> Option<GitOperation> {
    for (marker, op) in [
        ("rebase-merge", GitOperation::Rebase),
        ("rebase-apply", GitOperation::Rebase),
        ("MERGE_HEAD", GitOperation::Merge),
        ("CHERRY_PICK_HEAD", GitOperation::CherryPick),
    ] {
        if let Ok(rel) = git_output(folder, &["rev-parse", "--git-path", marker]) {
            let trimmed = rel.trim();
            if !trimmed.is_empty() {
                let path = Path::new(trimmed);
                let full = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    folder.join(path)
                };
                if full.exists() {
                    return Some(op);
                }
            }
        }
    }
    None
}

#[must_use]
pub fn is_default_branch_name(branch: &str) -> bool {
    matches!(branch.trim(), "main" | "master" | "dev")
}

#[must_use]
pub fn is_default_branch(folder: &Path, branch: &str) -> bool {
    let branch = branch.trim();
    if branch.is_empty() {
        return false;
    }
    if is_default_branch_name(branch) {
        return true;
    }
    if let Ok(symref) = git_output(
        folder,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    ) {
        let symref = symref.trim();
        let origin_default = symref
            .strip_prefix("refs/remotes/origin/")
            .unwrap_or(symref);
        if !origin_default.is_empty() && origin_default == branch {
            return true;
        }
    }
    false
}

#[must_use]
pub fn tracked_upstream_branch(folder: &Path, branch: &str) -> Option<String> {
    let branch = branch.trim();
    if branch.is_empty() || branch == "HEAD" {
        return None;
    }
    let upstream_arg = format!("{branch}@{{upstream}}");
    let raw = git_output(
        folder,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            &upstream_arg,
        ],
    )
    .or_else(|_| {
        git_output(
            folder,
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
    })
    .ok()?;
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("refs/remotes/").unwrap_or(trimmed);
    let (_, remote_branch) = stripped.split_once('/')?;
    let remote_branch = remote_branch.trim();
    if remote_branch.is_empty()
        || remote_branch == "HEAD"
        || remote_branch == branch
        || is_default_branch(folder, remote_branch)
    {
        return None;
    }
    Some(remote_branch.to_owned())
}

#[must_use]
pub fn is_stale_merged_pr(folder: &Path, head_ref_oid: &str) -> bool {
    let pr_oid = head_ref_oid.trim();
    if pr_oid.is_empty() {
        return false;
    }
    let Ok(local_head) = git_output(folder, &["rev-parse", "--verify", "HEAD"]) else {
        return false;
    };
    let local_oid = local_head.trim();
    if local_oid.is_empty() || local_oid.eq_ignore_ascii_case(pr_oid) {
        return false;
    }
    if git_output(folder, &["merge-base", "--is-ancestor", local_oid, pr_oid]).is_ok() {
        return false;
    }
    true
}

const AI_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_DIFF_CHARS: usize = 8_000;

pub(crate) fn git_output(folder: &Path, args: &[&str]) -> io::Result<String> {
    let exe = find_executable(
        "git",
        &[
            "/opt/homebrew/bin/git",
            "/usr/local/bin/git",
            "/usr/bin/git",
        ],
    );
    let mut cmd = crate::platform::background_command(exe);
    cmd.current_dir(folder)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    let bytes = execute(&mut cmd, TIMEOUT)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("\n...[truncated]");
            break;
        }
        out.push(ch);
    }
    out
}

fn is_windows_batch_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn build_local_agent_command(name: &str, exe: &Path, folder: &Path) -> Command {
    let mut cmd = crate::platform::background_command(exe);
    cmd.current_dir(folder)
        .env("CI", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    // Pass prompts via stdin rather than argv: Rust on Windows rejects `\r`/`\n`
    // arguments to `.cmd`/`.bat` npm shims (CVE-2024-24576), and large diffs can
    // exceed command-line length limits.
    match name {
        "claude" => {
            cmd.args(["-p", "--output-format", "text"]);
        }
        "codex" => {
            cmd.args(["exec", "--skip-git-repo-check", "-"]);
        }
        _ => {
            cmd.args(["-p", ""]);
        }
    }
    cmd
}

/// Runs a non-interactive text generation prompt against a local AI CLI (`claude`, `codex`, `gemini`)
/// or an explicit override in `KRILL_AI_CLI` (used by deterministic subprocess tests).
pub(crate) fn run_local_agent_prompt(folder: &Path, prompt: &str) -> io::Result<String> {
    if let Some(custom) = std::env::var_os("KRILL_AI_CLI")
        && !custom.is_empty()
    {
        let custom_path = PathBuf::from(&custom);
        let mut cmd = crate::platform::background_command(&custom);
        cmd.current_dir(folder);
        let bytes = if is_windows_batch_path(&custom_path) {
            execute_with_stdin(&mut cmd, Some(prompt.as_bytes()), AI_TIMEOUT)?
        } else {
            cmd.arg(prompt);
            execute(&mut cmd, AI_TIMEOUT)?
        };
        let out = String::from_utf8_lossy(&bytes).trim().to_owned();
        if !out.is_empty() {
            return Ok(out);
        }
        return Err(io::Error::other("empty AI CLI output"));
    }
    if std::env::var_os("KRILL_TEST_OFFLINE").is_some() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "offline mode enabled",
        ));
    }
    let candidates: [(&str, &[&str]); 3] = [
        (
            "claude",
            &["/opt/homebrew/bin/claude", "/usr/local/bin/claude"],
        ),
        (
            "codex",
            &["/opt/homebrew/bin/codex", "/usr/local/bin/codex"],
        ),
        (
            "gemini",
            &["/opt/homebrew/bin/gemini", "/usr/local/bin/gemini"],
        ),
    ];
    for (name, fallbacks) in candidates {
        let exe = find_executable(name, fallbacks);
        if !executable(&exe) {
            continue;
        }
        let mut cmd = build_local_agent_command(name, &exe, folder);
        if let Ok(bytes) = execute_with_stdin(&mut cmd, Some(prompt.as_bytes()), AI_TIMEOUT) {
            let text = String::from_utf8_lossy(&bytes).trim().to_owned();
            if !text.is_empty() {
                return Ok(text);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no local agent CLI available",
    ))
}

pub fn build_pr_prompt(branch: &str, commits: &str, diff_summary: &str) -> String {
    format!(
        "Write a concise Pull Request title and Markdown body for branch `{branch}`.\n\
         Respond in the exact format:\n\
         TITLE: <one-line title>\n\
         BODY:\n\
         <markdown summary bullet points>\n\n\
         Commits:\n{}\n\n\
         Diff:\n{}",
        truncate_chars(commits.trim(), 2_000),
        truncate_chars(diff_summary.trim(), MAX_DIFF_CHARS),
    )
}

pub fn parse_pr_draft(raw: &str, fallback_branch: &str) -> Draft {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("TITLE:") {
        let (title_line, remainder) = rest.split_once('\n').unwrap_or((rest, ""));
        let body = remainder
            .trim()
            .strip_prefix("BODY:")
            .unwrap_or(remainder)
            .trim()
            .to_owned();
        let title = title_line.trim().trim_start_matches('#').trim().to_owned();
        if !title.is_empty() {
            return Draft { title, body };
        }
    }
    let mut lines = trimmed.lines();
    let first = lines
        .next()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .unwrap_or(fallback_branch)
        .to_owned();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
    Draft { title: first, body }
}

pub fn synthesize_pr_draft(branch: &str, commits: &str, diff_stat: &str) -> Draft {
    let subjects: Vec<&str> = commits
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let title = subjects
        .first()
        .copied()
        .unwrap_or(if branch.is_empty() { "Update" } else { branch })
        .to_owned();
    let mut body = String::from("## Summary\n");
    if subjects.is_empty() {
        body.push_str("- Update branch changes\n");
    } else {
        for subject in subjects.iter().take(10) {
            body.push_str("- ");
            body.push_str(subject);
            body.push('\n');
        }
    }
    let stat = diff_stat.trim();
    if !stat.is_empty() {
        body.push_str("\n## Changes\n```\n");
        body.push_str(&truncate_chars(stat, 1_500));
        body.push_str("\n```");
    }
    Draft {
        title,
        body: body.trim().to_owned(),
    }
}

fn non_empty_git_output(folder: &Path, args: &[&str]) -> Option<String> {
    git_output(folder, args)
        .ok()
        .filter(|out| !out.trim().is_empty())
}

fn resolve_pr_base_ref(folder: &Path) -> Option<String> {
    let head_oid = non_empty_git_output(folder, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|out| out.trim().to_owned());
    for candidate in [
        "origin/HEAD",
        "origin/main",
        "origin/master",
        "origin/dev",
        "main",
        "master",
        "dev",
    ] {
        if let Some(oid) =
            non_empty_git_output(folder, &["rev-parse", "--verify", "--quiet", candidate])
            && head_oid.as_deref() != Some(oid.trim())
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn collect_pr_draft_context(folder: &Path) -> io::Result<(String, String, String)> {
    let base_ref = resolve_pr_base_ref(folder);
    let base_log_range = base_ref.as_deref().map(|base| format!("{base}..HEAD"));
    let base_diff_range = base_ref.as_deref().map(|base| format!("{base}...HEAD"));

    let commits = base_log_range
        .as_deref()
        .and_then(|range| {
            non_empty_git_output(
                folder,
                &["log", "--no-color", "-n", "15", "--pretty=format:%s", range],
            )
        })
        .or_else(|| {
            non_empty_git_output(
                folder,
                &[
                    "log",
                    "--no-color",
                    "-n",
                    "15",
                    "--pretty=format:%s",
                    "@{u}..HEAD",
                ],
            )
        })
        .or_else(|| {
            non_empty_git_output(
                folder,
                &["log", "--no-color", "-n", "5", "--pretty=format:%s", "HEAD"],
            )
        })
        .unwrap_or_default();
    let diff_stat = base_diff_range
        .as_deref()
        .and_then(|range| {
            non_empty_git_output(
                folder,
                &["diff", "--no-color", "--no-ext-diff", "--stat", range],
            )
        })
        .or_else(|| {
            non_empty_git_output(
                folder,
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--stat",
                    "@{u}...HEAD",
                ],
            )
        })
        .or_else(|| {
            non_empty_git_output(
                folder,
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--stat",
                    "HEAD~1..HEAD",
                ],
            )
        })
        .or_else(|| non_empty_git_output(folder, &["status", "--short"]))
        .unwrap_or_default();
    let diff_patch = base_diff_range
        .as_deref()
        .and_then(|range| {
            non_empty_git_output(folder, &["diff", "--no-color", "--no-ext-diff", range])
        })
        .or_else(|| {
            non_empty_git_output(
                folder,
                &["diff", "--no-color", "--no-ext-diff", "@{u}...HEAD"],
            )
        })
        .or_else(|| {
            non_empty_git_output(
                folder,
                &["diff", "--no-color", "--no-ext-diff", "HEAD~1..HEAD"],
            )
        })
        .or_else(|| non_empty_git_output(folder, &["diff", "--no-color", "--no-ext-diff", "HEAD"]))
        .unwrap_or_default();
    if commits.trim().is_empty() && diff_stat.trim().is_empty() && diff_patch.trim().is_empty() {
        return Err(io::Error::other(text::AI_EMPTY_DIFF.get()));
    }
    Ok((commits, diff_stat, diff_patch))
}

pub fn generate_pr_draft(folder: &Path, branch: &str) -> io::Result<Draft> {
    let (commits, diff_stat, diff_patch) = collect_pr_draft_context(folder)?;
    let combined_diff = if diff_patch.trim().is_empty() {
        diff_stat.clone()
    } else {
        format!("{}\n\n{}", diff_stat.trim(), diff_patch.trim())
    };
    let prompt = build_pr_prompt(branch, &commits, &combined_diff);
    if let Ok(raw) = run_local_agent_prompt(folder, &prompt) {
        let draft = parse_pr_draft(&raw, branch);
        if !draft.title.trim().is_empty() {
            return Ok(draft);
        }
    }
    Ok(synthesize_pr_draft(branch, &commits, &diff_stat))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Created,
    Close,
}

/// OWE-738(MK-184): PR 생성 모달 대화상자(제목·본문 입력 및 반짝이 AI 자동 작성).
pub struct Dialog {
    language: crate::i18n::Language,
    folder: PathBuf,
    branch: String,
    pub(crate) title: Entity<InputState>,
    pub(crate) body: Entity<TextareaState>,
    pub(crate) focus: FocusHandle,
    service: Arc<Service>,
    pub(crate) generating: bool,
    pub(crate) submitting: bool,
    pub(crate) error: Option<String>,
    task: Option<Task<()>>,
    generate_task: Option<Task<()>>,
}

impl EventEmitter<Event> for Dialog {}

impl std::fmt::Debug for Dialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dialog")
            .field("folder", &self.folder)
            .field("branch", &self.branch)
            .field("generating", &self.generating)
            .field("submitting", &self.submitting)
            .finish_non_exhaustive()
    }
}

impl Dialog {
    pub fn new(
        folder: PathBuf,
        branch: String,
        service: Arc<Service>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title =
            cx.new(|cx| InputState::new(window, cx).placeholder(text::TITLE_PLACEHOLDER.get()));
        let body =
            cx.new(|cx| TextareaState::new(window, cx).placeholder(text::BODY_PLACEHOLDER.get()));
        let focus = cx.focus_handle();
        title.update(cx, |input, cx| input.focus(window, cx));
        Self {
            language: crate::i18n::language(),
            folder,
            branch,
            title,
            body,
            focus,
            service,
            generating: false,
            submitting: false,
            error: None,
            task: None,
            generate_task: None,
        }
    }

    pub fn generate_with_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.generating || self.submitting {
            return;
        }
        self.generating = true;
        self.error = None;
        cx.notify();
        let service = Arc::clone(&self.service);
        let folder = self.folder.clone();
        let branch = self.branch.clone();
        self.generate_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.generate_draft(&folder, &branch) })
                .await;
            this.update_in(cx, |d, window, cx| {
                d.generating = false;
                match result {
                    Ok(draft) => {
                        d.title
                            .update(cx, |input, cx| input.set_value(draft.title, window, cx));
                        d.body
                            .update(cx, |input, cx| input.set_value(draft.body, window, cx));
                    }
                    Err(e) => {
                        d.error = Some(e);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.submitting || self.generating {
            return;
        }
        let title = self.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            self.error = Some(text::EMPTY_TITLE.get().to_owned());
            cx.notify();
            return;
        }
        let body = self.body.read(cx).value().trim().to_owned();
        self.submitting = true;
        self.error = None;
        cx.notify();
        let service = Arc::clone(&self.service);
        let folder = self.folder.clone();
        let branch = self.branch.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    service.create_with_draft(&folder, &branch, &title, &body, Instant::now())
                })
                .await;
            this.update(cx, |d, cx| {
                d.submitting = false;
                match result {
                    Ok(()) => {
                        cx.emit(Event::Created);
                        cx.emit(Event::Close);
                    }
                    Err(e) => {
                        d.error = Some(e.to_owned());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn input_is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let title_composing = self.title.update(cx, |input, cx| {
            input.focus_handle(cx).is_focused(window)
                && gpui::EntityInputHandler::marked_text_range(input, window, cx).is_some()
        });
        title_composing
            || self.body.update(cx, |input, cx| {
                input.focus_handle(cx).is_focused(window)
                    && gpui::EntityInputHandler::marked_text_range(input, window, cx).is_some()
            })
    }

    pub(crate) fn render_card(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if self.language != crate::i18n::language() {
            self.language = crate::i18n::language();
            self.title.update(cx, |input, cx| {
                input.set_placeholder(text::TITLE_PLACEHOLDER.get(), window, cx);
            });
            self.body.update(cx, |input, cx| {
                input.set_placeholder(text::BODY_PLACEHOLDER.get(), window, cx);
            });
        }
        let p = crate::ui::palette(cx);
        let busy = self.generating || self.submitting;
        let card = div()
            .id("pr-dialog")
            .debug_selector(|| "pr-dialog".into())
            .role(gpui::Role::Dialog)
            .aria_label(text::MODAL_TITLE.get())
            .occlude()
            .w(crate::ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - crate::ui::SPACE_4 * 2.).max(px(0.)))
            .max_h((window.viewport_size().height - crate::ui::SPACE_4 * 2.).max(px(0.)))
            .overflow_hidden()
            .p_6()
            .rounded(crate::ui::RADIUS_LG)
            .bg(p.popover)
            .font_family(crate::ui::FONT_UI)
            .text_size(crate::ui::TEXT_MD)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_4()
            .capture_action(
                cx.listener(|d, _: &gpui_component::input::Escape, window, cx| {
                    if d.input_is_composing(window, cx) {
                        window.prevent_default();
                    }
                }),
            )
            .capture_key_down(cx.listener(|d, e: &gpui::KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                    if window.default_prevented() || d.input_is_composing(window, cx) {
                        return;
                    }
                    cx.stop_propagation();
                    if !d.submitting {
                        cx.emit(Event::Close);
                    }
                }
            }))
            .on_mouse_down_out(cx.listener(|d, _, _, cx| {
                if !d.submitting {
                    cx.emit(Event::Close);
                }
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .flex_basis(crate::ui::DIALOG_WIDTH / 2.)
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(crate::ui::TEXT_LG)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(text::MODAL_TITLE.get()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(crate::ui::FONT_MONO)
                                    .text_size(crate::ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(self.branch.clone()),
                            ),
                    )
                    .child(
                        crate::ui::button_with_reserved_label(
                            "pr-ai-generate",
                            text::AI_GENERATE.get(),
                            text::AI_GENERATING.get(),
                            self.generating,
                        )
                        .debug_selector(|| "pr-ai-generate".into())
                        .small()
                        .outline()
                        .icon(Icon::default().data(crate::ui::icons::SPARKLES_SVG))
                        .disabled(busy)
                        .on_click(cx.listener(|d, _, window, cx| d.generate_with_ai(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("pr-dialog-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(crate::ui::field_label(text::TITLE_LABEL.get(), None, p))
                            .child(Input::new(&self.title).disabled(busy)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(crate::ui::field_label(text::BODY_LABEL.get(), None, p))
                            .child(Textarea::new(&self.body).h(px(120.)).disabled(busy)),
                    )
                    .children(
                        self.error
                            .as_ref()
                            .map(|e| crate::ui::error_banner(p, crate::i18n::cached_notice(e))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("pr-dialog-close")
                            .debug_selector(|| "pr-dialog-close".into())
                            .ghost()
                            .label(text::CLOSE.get())
                            .disabled(self.submitting)
                            .on_click(cx.listener(|d, _, _, cx| {
                                if !d.submitting {
                                    cx.emit(Event::Close);
                                }
                            })),
                    )
                    .child(
                        crate::ui::button_with_reserved_label(
                            "pr-dialog-submit",
                            text::SUBMIT.get(),
                            text::SUBMITTING.get(),
                            self.submitting,
                        )
                        .debug_selector(|| "pr-dialog-submit".into())
                        .primary()
                        .disabled(busy)
                        .on_click(cx.listener(|d, _, _, cx| d.submit(cx))),
                    ),
            );
        crate::ui::modal_focus_scope(card, &self.focus)
    }
}

impl Render for Dialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::modal_backdrop(window.viewport_size(), self.render_card(window, cx))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod local_agent_stdin_tests {
    use super::*;

    #[test]
    fn local_agent_commands_avoid_multiline_argv_and_stdin_pipes_prompt() {
        let dir = std::env::temp_dir();
        for name in ["claude", "codex", "gemini"] {
            let exe = dir.join(format!("{name}.cmd"));
            let cmd = build_local_agent_command(name, &exe, &dir);
            for arg in cmd.get_args() {
                let text = arg.to_string_lossy();
                assert!(
                    !text.contains('\n') && !text.contains('\r'),
                    "{name} argv must not contain CR/LF: {text:?}"
                );
            }
        }
        assert!(is_windows_batch_path(Path::new("C:\\npm\\claude.CMD")));
        assert!(is_windows_batch_path(Path::new("gemini.bat")));
        assert!(!is_windows_batch_path(Path::new("claude.exe")));

        #[cfg(unix)]
        {
            let mut cmd = Command::new("/bin/cat");
            let out = execute_with_stdin(&mut cmd, Some(b"line1\nline2\n"), Duration::from_secs(5))
                .expect("stdin pipe should round-trip multiline prompt");
            assert_eq!(out, b"line1\nline2\n");
        }
    }
}

#[cfg(test)]
mod windows_executable_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn windows_executable_discovery_probes_extensions_and_rejects_extensionless_files() {
        let dir = std::env::temp_dir().join(format!(
            "krill-pr-win-exe-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let canon_dir = std::fs::canonicalize(&dir).unwrap();

        // npm on Windows installs both an extensionless POSIX shim (`claude`) and `claude.cmd`.
        let bare = dir.join("claude");
        let cmd = dir.join("claude.cmd");
        let bat = dir.join("gemini.bat");
        let exe = dir.join("gh.exe");
        std::fs::write(&bare, b"#!/bin/sh\n").unwrap();
        std::fs::write(&cmd, b"@echo off\r\n").unwrap();
        std::fs::write(&bat, b"@echo off\r\n").unwrap();
        std::fs::write(&exe, b"MZ").unwrap();

        assert!(!executable_for(&bare, true));
        assert!(executable_for(&cmd, true));
        assert!(executable_for(&bat, true));
        assert!(executable_for(&exe, true));

        let path_env = std::env::join_paths([&dir]).unwrap();
        assert_eq!(
            find_executable_in_for("claude", Some(&path_env), &[], true),
            canon_dir.join("claude.cmd")
        );
        assert_eq!(
            find_executable_in_for("gemini", Some(&path_env), &[], true),
            canon_dir.join("gemini.bat")
        );
        assert_eq!(
            find_executable_in_for("gh", Some(&path_env), &[], true),
            canon_dir.join("gh.exe")
        );
        // If only an extensionless file exists, Windows discovery must not return it as executable.
        let bare_only = dir.join("codex");
        std::fs::write(&bare_only, b"#!/bin/sh\n").unwrap();
        let found = find_executable_in_for("codex", Some(&path_env), &[], true);
        assert_eq!(found, PathBuf::from("codex"));
        assert!(!executable_for(&found, true));

        std::fs::remove_dir_all(&dir).ok();
    }
}
