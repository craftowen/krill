//! Read-only MK-046 metadata. No session lock is held during git or process queries.

use crate::session::lock;
use krill_proto::os::ffi::{OsStrExt as _, OsStringExt as _};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use krill_proto::SessionId;
use krill_proto::control::{Failure, RepositoryTrees, SessionDirectory, SidebarData};

#[derive(Default)]
pub(super) struct Cache {
    directories: BTreeMap<SessionId, PathBuf>,
    trees: BTreeMap<PathBuf, (Instant, Option<Vec<u8>>)>,
    repositories: BTreeMap<Vec<u8>, (Instant, RepositoryTrees)>,
    /// 저장소별 `<common_dir>/worktrees` 디렉터리 지문. 외부 CLI로 워크트리가 추가·삭제되면
    /// TTL(30초)을 기다리지 않고 다음 사이드바 폴링에서 즉시 재조회한다.
    worktree_stamps: BTreeMap<Vec<u8>, (PathBuf, u64)>,
    /// 저장소별 워크트리 브랜치 캐시(조회 워커가 잠금 밖에서 채워 느린 저장소 폴백에 재사용한다).
    branches: BTreeMap<Vec<u8>, Vec<(Vec<u8>, String)>>,
    inflight: BTreeMap<PathBuf, Arc<Discovery>>,
    /// cwd별 백그라운드 조회. 요청 스레드는 파일·git IO를 직접 하지 않고 시한까지만 기다린다.
    lookups: BTreeMap<PathBuf, Arc<Discovery>>,
    /// 조회가 시한을 넘길 때 돌려줄 cwd별 마지막 결과.
    last: BTreeMap<PathBuf, Option<RepositoryTrees>>,
    revision: u64,
    /// 세션별 마지막으로 확인한 (cwd, 저장소). 세션이 살아 있는 동안 워크트리가 지워지면
    /// 같은 cwd를 그 저장소 아래에 남겨 별도 폴더 프로젝트로 떨어지지 않게 한다.
    homes: BTreeMap<SessionId, (PathBuf, Vec<u8>)>,
}

impl Cache {
    pub(super) fn directory(&self, session: SessionId) -> Option<PathBuf> {
        self.directories.get(&session).cloned()
    }

    pub(super) fn record_directory(&mut self, session: SessionId, path: PathBuf) {
        if self.directories.len() < krill_proto::holder::MAX_SESSIONS
            || self.directories.contains_key(&session)
        {
            self.directories.insert(session, path);
        }
    }

    pub(super) fn invalidate(&mut self) {
        if !self.trees.is_empty() || !self.repositories.is_empty() || !self.last.is_empty() {
            self.revision = self.revision.wrapping_add(1);
        }
        self.trees.clear();
        self.repositories.clear();
        self.worktree_stamps.clear();
        self.branches.clear();
        self.inflight.clear();
        self.lookups.clear();
        self.last.clear();
        clear_sidebar_io_caches();
    }

    /// 단일 저장소(`common_dir`)에 속한 캐시 항목만 무효화한다.
    /// 다른 정상 저장소의 캐시·`last` 폴백을 지우지 않아 cold-start 연쇄 지연을 막는다.
    pub(super) fn invalidate_repo(&mut self, common_dir: &Path) {
        let mut affected_repos: BTreeSet<Vec<u8>> = self
            .worktree_stamps
            .iter()
            .filter(|(_, (cd, _))| cd == common_dir)
            .map(|(repo, _)| repo.clone())
            .collect();
        let repo_root_hint = if common_dir.file_name().is_some_and(|n| n == ".git") {
            common_dir.parent().map(Path::to_path_buf)
        } else {
            None
        };
        if let Some(root) = &repo_root_hint {
            let root_bytes = root.as_os_str().as_bytes().to_vec();
            if self.repositories.contains_key(&root_bytes) {
                affected_repos.insert(root_bytes);
            }
        }
        let mut affected_paths: BTreeSet<PathBuf> = BTreeSet::new();
        if let Some(root) = repo_root_hint {
            affected_paths.insert(root);
        }
        for (cwd, (_, repo)) in &self.trees {
            if repo.as_ref().is_some_and(|r| affected_repos.contains(r)) {
                affected_paths.insert(cwd.clone());
            }
        }
        for repo in &affected_repos {
            if let Some((_, trees)) = self.repositories.get(repo) {
                for wt in &trees.worktrees {
                    affected_paths.insert(PathBuf::from(std::ffi::OsString::from_vec(wt.clone())));
                }
            }
        }
        for (cwd, last) in &self.last {
            if last
                .as_ref()
                .is_some_and(|trees| affected_repos.contains(&trees.repo))
            {
                affected_paths.insert(cwd.clone());
            }
        }
        let mut removed = self.inflight.remove(common_dir).is_some();
        let before_trees = self.trees.len();
        self.trees.retain(|cwd, (_, repo)| {
            !affected_paths.contains(cwd)
                && !repo.as_ref().is_some_and(|r| affected_repos.contains(r))
        });
        removed |= self.trees.len() != before_trees;
        let before_repos = self.repositories.len();
        self.repositories.retain(|r, _| !affected_repos.contains(r));
        removed |= self.repositories.len() != before_repos;
        let before_stamps = self.worktree_stamps.len();
        self.worktree_stamps
            .retain(|r, (cd, _)| !affected_repos.contains(r) && cd != common_dir);
        removed |= self.worktree_stamps.len() != before_stamps;
        self.branches.retain(|r, _| !affected_repos.contains(r));
        let before_lookups = self.lookups.len();
        self.lookups.retain(|cwd, _| !affected_paths.contains(cwd));
        removed |= self.lookups.len() != before_lookups;
        let before_last = self.last.len();
        self.last.retain(|cwd, last| {
            !affected_paths.contains(cwd)
                && !last
                    .as_ref()
                    .is_some_and(|trees| affected_repos.contains(&trees.repo))
        });
        removed |= self.last.len() != before_last;
        if removed {
            self.revision = self.revision.wrapping_add(1);
        }
        invalidate_sidebar_io_for_repo(common_dir, &affected_paths);
    }

    /// 잠금을 쥔 채 파일 시스템 호출을 하지 않고 TTL 기준 캐시 상태만 판별한다.
    fn probe_fresh(&self, path: &Path) -> FreshProbe {
        let Some((at, repo)) = self.trees.get(path) else {
            return FreshProbe::Miss;
        };
        if at.elapsed() >= DISCOVERY_TTL {
            return FreshProbe::Miss;
        }
        let Some(repo) = repo else {
            return FreshProbe::NonRepo;
        };
        let Some((at, trees)) = self.repositories.get(repo) else {
            return FreshProbe::Miss;
        };
        if at.elapsed() >= DISCOVERY_TTL {
            return FreshProbe::Miss;
        }
        let stamp = self.worktree_stamps.get(repo).cloned();
        FreshProbe::Repo {
            trees: trees.clone(),
            stamp,
        }
    }
}

enum FreshProbe {
    Miss,
    NonRepo,
    Repo {
        trees: RepositoryTrees,
        stamp: Option<(PathBuf, u64)>,
    },
}

/// 한 사이드바 요청이 저장소 조회를 기다리는 최대 시간. 앱 읽기 시한(5초)보다 충분히 짧아야 한다.
/// 파일 열기가 멈춰도(예: macOS 개인정보 보호 확인 지연) 응답은 이 안에 나간다.
const LOOKUP_BUDGET: Duration = Duration::from_millis(1500);
/// 단일 느린 저장소가 전체 예산을 소진해 형제 저장소를 굶기지 않도록 주는 저장소별 대기 상한(데스크톱).
const PER_REPO_LOOKUP_BUDGET: Duration = Duration::from_millis(250);
const MOBILE_LOOKUP_BUDGET: Duration = Duration::from_millis(150);
/// 단일 느린 저장소의 모바일 대기 상한.
const MOBILE_PER_REPO_LOOKUP_BUDGET: Duration = Duration::from_millis(50);
/// `sidebar::discover`의 `git worktree list` 실행 상한(기본 30초 대신 3초로 제한).
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(3);
/// `git worktree list` 캐시 유효 시간. 워크트리 생성·삭제는 `invalidate()` 또는
/// `<common_dir>/worktrees` 지문 변화로 즉시 갱신되므로 정상 유휴 상태에서 3초마다 git을 띄우지 않는다.
const DISCOVERY_TTL: Duration = Duration::from_secs(30);
const CACHE_RETAIN: Duration = Duration::from_secs(60);

pub(super) fn revision(cache: &Arc<Mutex<Cache>>) -> u64 {
    lock(cache).revision
}

#[derive(Default)]
enum DiscoveryResult {
    #[default]
    Pending,
    Ready(Option<RepositoryTrees>),
}

#[derive(Default)]
struct Discovery {
    paths: Mutex<BTreeSet<PathBuf>>,
    result: Mutex<DiscoveryResult>,
    ready: Condvar,
}

#[cfg(test)]
pub(super) fn snapshot(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
) -> Result<SidebarData, Failure> {
    snapshot_with_projects(cache, entries, None)
}

#[cfg(test)]
const TEST_LOOKUP_BUDGET: Duration = Duration::from_secs(10);

#[cfg(test)]
fn snapshot_with_budget(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    budget: Duration,
) -> Result<SidebarData, Failure> {
    snapshot_with_projects_and_budget(cache, entries, None, budget, budget)
}

pub(super) fn snapshot_with_projects(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    state_dir: Option<&Path>,
) -> Result<SidebarData, Failure> {
    snapshot_with_projects_and_budget(
        cache,
        entries,
        state_dir,
        LOOKUP_BUDGET,
        PER_REPO_LOOKUP_BUDGET,
    )
}

fn snapshot_with_projects_and_budget(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    state_dir: Option<&Path>,
    budget: Duration,
    per_repo_budget: Duration,
) -> Result<SidebarData, Failure> {
    let (sessions, mut repositories, stale_repos) =
        collect_repositories(cache, entries, budget, per_repo_budget)?;
    if let Some(dir) = state_dir {
        include_project_roots(&mut repositories, dir);
    }
    let mut data = SidebarData {
        sessions,
        repositories,
        branches: Vec::new(),
        prompt_histories: Vec::new(),
        closed_sessions: krill_proto::control::ClosedSessionRanges::default(),
    };
    populate_branches_with_cache(cache, &mut data, &stale_repos);
    Ok(data)
}

pub(super) fn mobile_repositories(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    state_dir: Option<&Path>,
) -> Result<(Vec<SessionDirectory>, Vec<RepositoryTrees>), Failure> {
    let (sessions, mut repositories, _) = collect_repositories(
        cache,
        entries,
        MOBILE_LOOKUP_BUDGET,
        MOBILE_PER_REPO_LOOKUP_BUDGET,
    )?;
    if let Some(dir) = state_dir {
        include_project_roots(&mut repositories, dir);
    }
    Ok((sessions, repositories))
}

#[derive(Default)]
struct RequestMemo {
    /// 한 요청 안에서 저장소 `common_dir`별 `worktrees_stamp` 결과를 재사용한다.
    stamps: HashMap<PathBuf, u64>,
    /// 한 요청 안에서 같은 `cwd`의 저장소 조회 결과를 재사용한다.
    lookups: HashMap<PathBuf, Option<RepositoryTrees>>,
}

type CollectedRepositories = (
    Vec<SessionDirectory>,
    Vec<RepositoryTrees>,
    BTreeSet<Vec<u8>>,
);
type WorktreeBranches = Vec<(Vec<u8>, String)>;
type RepoDiscovery = (RepositoryTrees, WorktreeBranches);

fn collect_repositories(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    budget: Duration,
    per_repo_budget: Duration,
) -> Result<CollectedRepositories, Failure> {
    let overall_deadline = Instant::now() + budget;
    let mut sessions = Vec::with_capacity(entries.len());
    let mut session_paths: Vec<(SessionId, Option<PathBuf>)> = Vec::with_capacity(entries.len());
    let mut unique_paths: Vec<PathBuf> = Vec::new();
    let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();
    {
        let mut state = lock(cache);
        for (session, observed) in entries {
            if let Some(path) = observed {
                state.directories.insert(*session, path.clone());
            }
            let path = state.directories.get(session).cloned();
            sessions.push(SessionDirectory {
                session: *session,
                cwd: path
                    .as_ref()
                    .map_or_else(Vec::new, |p| p.as_os_str().as_bytes().to_vec()),
            });
            if let Some(p) = &path
                && seen_paths.insert(p.clone())
            {
                unique_paths.push(p.clone());
            }
            session_paths.push((*session, path));
        }
    }

    let mut memo = RequestMemo::default();
    let mut stale_repos: BTreeSet<Vec<u8>> = BTreeSet::new();

    // 1단계: 잠금 안에서 메모리 캐시만 빠르게 확인하고 FS 호출은 잠금 밖으로 뺀다.
    let mut stamp_checks: Vec<(PathBuf, RepositoryTrees, PathBuf, u64)> = Vec::new();
    let mut need_lookup: Vec<PathBuf> = Vec::new();
    {
        let state = lock(cache);
        for path in unique_paths {
            match state.probe_fresh(&path) {
                FreshProbe::NonRepo => {
                    memo.lookups.insert(path, None);
                }
                FreshProbe::Repo { trees, stamp: None } => {
                    memo.lookups.insert(path, Some(trees));
                }
                FreshProbe::Repo {
                    trees,
                    stamp: Some((common_dir, prev_stamp)),
                } => {
                    stamp_checks.push((path, trees, common_dir, prev_stamp));
                }
                FreshProbe::Miss => {
                    need_lookup.push(path);
                }
            }
        }
    }

    // 2단계: `worktrees_stamp`는 잠금 밖에서 저장소당 1회만 확인한다.
    for (path, trees, common_dir, prev_stamp) in stamp_checks {
        let current = *memo
            .stamps
            .entry(common_dir.clone())
            .or_insert_with(|| worktrees_stamp(&common_dir));
        if current == prev_stamp {
            memo.lookups.insert(path, Some(trees));
        } else {
            need_lookup.push(path);
        }
    }

    // 3단계: 미스·만료된 모든 경로의 백그라운드 조회를 병렬로 먼저 띄우고,
    // `last` 폴백이 있으면 SWR로 즉시 돌려준다.
    let mut cold_waits: Vec<(PathBuf, Arc<Discovery>)> = Vec::new();
    if !need_lookup.is_empty() {
        let mut state = lock(cache);
        for path in need_lookup {
            let Some(flight) = ensure_lookup_flight(cache, &mut state, &path) else {
                let fallback = state.last.get(&path).cloned().flatten();
                if let Some(trees) = &fallback {
                    stale_repos.insert(trees.repo.clone());
                }
                memo.lookups.insert(path, fallback);
                continue;
            };
            if let Some(cached) = state.last.get(&path).cloned() {
                if let Some(trees) = &cached {
                    stale_repos.insert(trees.repo.clone());
                }
                memo.lookups.insert(path, cached);
            } else {
                cold_waits.push((path, flight));
            }
        }
    }

    // 4단계: 각 cold 저장소를 독립된 저장소별 예산(`min(remaining, per_repo_budget)`)으로만 기다린다.
    // 병렬로 이미 완료된 정상 형제 저장소는 전체 예산이 소진됐더라도 즉시 회수한다.
    for (path, flight) in cold_waits {
        let found = wait_flight_isolated(cache, &path, &flight, overall_deadline, per_repo_budget);
        if found.is_none()
            && let Some(Some(trees)) = lock(cache).last.get(&path).cloned()
        {
            stale_repos.insert(trees.repo);
        }
        memo.lookups.insert(path, found);
    }

    let mut repositories: BTreeMap<Vec<u8>, RepositoryTrees> = BTreeMap::new();
    let mut bytes = 0usize;
    let mut orphans: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    {
        let mut state = lock(cache);
        for (session, path) in session_paths {
            let Some(path) = path else { continue };
            let trees = memo.lookups.get(&path).cloned().flatten();
            let Some(trees) = trees else {
                if let Some((cwd, repo)) = state.homes.get(&session).cloned()
                    && cwd == path
                {
                    orphans.push((repo, cwd.as_os_str().as_bytes().to_vec()));
                }
                continue;
            };
            state
                .homes
                .insert(session, (path.clone(), trees.repo.clone()));
            if let Some(previous) = repositories.get(&trees.repo) {
                if previous == &trees || previous.worktrees.len() > trees.worktrees.len() {
                    continue;
                }
                bytes -=
                    previous.repo.len() + previous.worktrees.iter().map(Vec::len).sum::<usize>();
            }
            bytes += trees.repo.len() + trees.worktrees.iter().map(Vec::len).sum::<usize>();
            if bytes > 512 * 1024 {
                return Err(Failure::BadRequest);
            }
            repositories.insert(trees.repo.clone(), trees);
        }
    }
    for (repo, cwd) in orphans {
        if !repositories.contains_key(&repo) {
            let root = PathBuf::from(std::ffi::OsString::from_vec(repo.clone()));
            let found = if let Some(cached) = memo.lookups.get(&root) {
                cached.clone()
            } else {
                let repo_deadline = Instant::now()
                    + overall_deadline
                        .saturating_duration_since(Instant::now())
                        .min(per_repo_budget);
                let res = lookup_with_memo(cache, &root, repo_deadline, &mut memo.stamps);
                memo.lookups.insert(root, res.clone());
                res
            };
            let Some(trees) = found.filter(|t| t.repo == repo) else {
                continue;
            };
            repositories.insert(repo.clone(), trees);
        }
        if let Some(trees) = repositories.get_mut(&repo)
            && !trees.worktrees.contains(&cwd)
            && trees.worktrees.len() < 512
        {
            trees.worktrees.push(cwd);
        }
    }
    let mut cache = lock(cache);
    if cache.directories.len() > krill_proto::holder::MAX_SESSIONS {
        cache
            .directories
            .retain(|id, _| entries.iter().any(|(s, _)| s == id));
    }
    // 범위 제한 요청(빈 `entries`)이 다른 세션의 기억을 지우지 않게 상한을 넘을 때만 정리한다.
    if cache.homes.len() > krill_proto::holder::MAX_SESSIONS {
        cache
            .homes
            .retain(|id, _| entries.iter().any(|(s, _)| s == id));
    }
    cache.trees.retain(|_, (at, _)| at.elapsed() < CACHE_RETAIN);
    let reachable: Vec<_> = cache
        .trees
        .values()
        .filter_map(|(_, key)| key.as_ref())
        .cloned()
        .collect();
    cache
        .repositories
        .retain(|repo, _| reachable.contains(repo));
    cache
        .worktree_stamps
        .retain(|repo, _| reachable.contains(repo));
    cache.branches.retain(|repo, _| reachable.contains(repo));
    let Cache {
        directories, last, ..
    } = &mut *cache;
    last.retain(|path, _| directories.values().any(|p| p == path));
    drop(cache);
    Ok((sessions, repositories.into_values().collect(), stale_repos))
}

fn ensure_lookup_flight(
    cache: &Arc<Mutex<Cache>>,
    state: &mut Cache,
    path: &Path,
) -> Option<Arc<Discovery>> {
    if let Some(flight) = state.lookups.get(path) {
        return Some(Arc::clone(flight));
    }
    let flight = Arc::new(Discovery::default());
    let (shared, owned, done) = (Arc::clone(cache), path.to_owned(), Arc::clone(&flight));
    let spawned = std::thread::Builder::new()
        .name("krilld-sidebar-lookup".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                discover_cached(&shared, &owned)
            }))
            .ok()
            .flatten();
            complete_lookup(&shared, owned, &done, result);
            crate::alloc::purge();
        });
    if spawned.is_err() {
        return None;
    }
    state.lookups.insert(path.to_owned(), Arc::clone(&flight));
    Some(flight)
}

fn wait_flight_isolated(
    cache: &Mutex<Cache>,
    path: &Path,
    flight: &Discovery,
    overall_deadline: Instant,
    per_repo_budget: Duration,
) -> Option<RepositoryTrees> {
    let mut result = lock(&flight.result);
    if matches!(*result, DiscoveryResult::Pending) {
        let now = Instant::now();
        let slice = overall_deadline
            .saturating_duration_since(now)
            .min(per_repo_budget);
        if !slice.is_zero() {
            let repo_deadline = now + slice;
            while matches!(*result, DiscoveryResult::Pending) {
                let Some(left) = repo_deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                result = flight
                    .ready
                    .wait_timeout(result, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }
    match &*result {
        DiscoveryResult::Ready(trees) => trees.clone(),
        DiscoveryResult::Pending => {
            drop(result);
            lock(cache).last.get(path).cloned().flatten()
        }
    }
}

/// [`DISCOVERY_TTL`] 안의 캐시가 있고 `<common_dir>/worktrees`가 바뀌지 않았으면 IO 없이 돌려준다.
/// 바깥 `None`은 캐시 없음, 안쪽 `None`은 저장소가 아님이다.
#[cfg(test)]
#[expect(
    clippy::option_option,
    reason = "캐시 없음과 '저장소 아님' 캐시를 구분한다"
)]
fn fresh(cache: &Cache, path: &Path) -> Option<Option<RepositoryTrees>> {
    match cache.probe_fresh(path) {
        FreshProbe::Miss => None,
        FreshProbe::NonRepo => Some(None),
        FreshProbe::Repo { trees, stamp: None } => Some(Some(trees)),
        FreshProbe::Repo {
            trees,
            stamp: Some((common_dir, prev_stamp)),
        } => (worktrees_stamp(&common_dir) == prev_stamp).then_some(Some(trees)),
    }
}

/// 요청 스레드용 조회. 파일·git IO는 cwd당 하나의 백그라운드 스레드가 맡고, 여기서는 `deadline`까지만
/// 기다린다. 이전 결과가 있으면 갱신을 예약하고 즉시 돌려준다.
#[cfg(test)]
fn lookup(cache: &Arc<Mutex<Cache>>, path: &Path, deadline: Instant) -> Option<RepositoryTrees> {
    lookup_with_memo(cache, path, deadline, &mut HashMap::new())
}

fn lookup_with_memo(
    cache: &Arc<Mutex<Cache>>,
    path: &Path,
    deadline: Instant,
    stamps: &mut HashMap<PathBuf, u64>,
) -> Option<RepositoryTrees> {
    let probe = lock(cache).probe_fresh(path);
    match probe {
        FreshProbe::NonRepo => return None,
        FreshProbe::Repo { trees, stamp: None } => return Some(trees),
        FreshProbe::Repo {
            trees,
            stamp: Some((common_dir, prev_stamp)),
        } => {
            let current = *stamps
                .entry(common_dir.clone())
                .or_insert_with(|| worktrees_stamp(&common_dir));
            if current == prev_stamp {
                return Some(trees);
            }
        }
        FreshProbe::Miss => {}
    }
    let flight = {
        let mut state = lock(cache);
        let Some(flight) = ensure_lookup_flight(cache, &mut state, path) else {
            return state.last.get(path).cloned().flatten();
        };
        if let Some(cached) = state.last.get(path).cloned() {
            return cached;
        }
        flight
    };
    let budget = deadline.saturating_duration_since(Instant::now());
    wait_flight_isolated(cache, path, &flight, deadline, budget)
}

fn complete_lookup(
    cache: &Mutex<Cache>,
    owned: PathBuf,
    done: &Arc<Discovery>,
    result: Option<RepositoryTrees>,
) {
    {
        let mut state = lock(cache);
        if state
            .lookups
            .get(&owned)
            .is_some_and(|current| Arc::ptr_eq(current, done))
        {
            state.lookups.remove(&owned);
            if state.last.get(&owned) != Some(&result) {
                state.revision = state.revision.wrapping_add(1);
            }
            state.last.insert(owned, result.clone());
        }
    }
    *lock(&done.result) = DiscoveryResult::Ready(result);
    done.ready.notify_all();
}

/// 차단 조회(백그라운드 스레드 전용). 같은 저장소의 여러 cwd는 한 번의 git 호출을 공유한다.
fn discover_cached(cache: &Mutex<Cache>, path: &Path) -> Option<RepositoryTrees> {
    match lock(cache).probe_fresh(path) {
        FreshProbe::NonRepo => return None,
        FreshProbe::Repo { trees, stamp: None } => return Some(trees),
        FreshProbe::Repo {
            trees,
            stamp: Some((common_dir, prev_stamp)),
        } => {
            if worktrees_stamp(&common_dir) == prev_stamp {
                return Some(trees);
            }
        }
        FreshProbe::Miss => {}
    }
    let key = repository_key(path);
    let (flight, owner) = {
        let mut cache = lock(cache);
        if let Some(flight) = cache.inflight.get(&key) {
            lock(&flight.paths).insert(path.to_owned());
            (Arc::clone(flight), false)
        } else {
            let flight = Arc::new(Discovery::default());
            lock(&flight.paths).insert(path.to_owned());
            cache.inflight.insert(key.clone(), Arc::clone(&flight));
            (flight, true)
        }
    };
    if owner {
        let discovered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            discover_with_branches(path)
        }))
        .ok()
        .flatten();
        let (result, branches) = match discovered {
            Some((trees, branches)) => (Some(trees), branches),
            None => (None, Vec::new()),
        };
        // FS 지문 계산은 잠금 밖(조회 워커)에서 끝내고 잠금 안에서는 메모리 맵만 갱신한다.
        let stamp = result.as_ref().map(|_| worktrees_stamp(&key));
        publish_discovery(cache, &key, &flight, result.clone(), branches, stamp);
        result
    } else {
        let mut result = lock(&flight.result);
        while matches!(*result, DiscoveryResult::Pending) {
            result = flight
                .ready
                .wait(result)
                .unwrap_or_else(PoisonError::into_inner);
        }
        match &*result {
            DiscoveryResult::Ready(trees) => trees.clone(),
            DiscoveryResult::Pending => None,
        }
    }
}

fn publish_discovery(
    cache: &Mutex<Cache>,
    key: &Path,
    flight: &Arc<Discovery>,
    result: Option<RepositoryTrees>,
    branches: Vec<(Vec<u8>, String)>,
    stamp: Option<u64>,
) {
    {
        let mut cache = lock(cache);
        if cache
            .inflight
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, flight))
        {
            let completed = Instant::now();
            for path in lock(&flight.paths).iter() {
                cache.trees.insert(
                    path.clone(),
                    (completed, result.as_ref().map(|trees| trees.repo.clone())),
                );
            }
            if let Some(trees) = &result {
                for wt in &trees.worktrees {
                    let wt_path = PathBuf::from(std::ffi::OsString::from_vec(wt.clone()));
                    cache
                        .trees
                        .insert(wt_path, (completed, Some(trees.repo.clone())));
                }
                cache
                    .repositories
                    .insert(trees.repo.clone(), (completed, trees.clone()));
                if let Some(stamp) = stamp {
                    cache
                        .worktree_stamps
                        .insert(trees.repo.clone(), (key.to_path_buf(), stamp));
                }
                cache.branches.insert(trees.repo.clone(), branches);
            }
            cache.inflight.remove(key);
        }
    }
    // Waiters return this flight's result without changing the authoritative
    // cache or refreshing its TTL after a newer discovery has completed.
    *lock(&flight.result) = DiscoveryResult::Ready(result);
    flight.ready.notify_all();
}

#[cfg(test)]
thread_local! {
    static WORKTREES_STAMP_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WORKTREES_STAMP_DISK_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static POPULATE_BRANCHES_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PROJECTS_TOML_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HEAD_BRANCH_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_test_counters() {
    WORKTREES_STAMP_CALLS.with(|c| c.set(0));
    WORKTREES_STAMP_DISK_SCANS.with(|c| c.set(0));
    POPULATE_BRANCHES_CALLS.with(|c| c.set(0));
    PROJECTS_TOML_PARSES.with(|c| c.set(0));
    HEAD_BRANCH_READS.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn worktrees_stamp_calls() -> usize {
    WORKTREES_STAMP_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn populate_branches_calls() -> usize {
    POPULATE_BRANCHES_CALLS.with(std::cell::Cell::get)
}

const SIDEBAR_META_TTL: Duration = Duration::from_secs(3);
const PROJECTS_CACHE_CAP: usize = 16;
const HEAD_BRANCH_CACHE_CAP: usize = 512;
const WORKTREES_STAMP_CACHE_CAP: usize = 256;

struct CachedProjects {
    stamp: (Option<SystemTime>, u64),
    paths: Vec<Vec<u8>>,
}

struct CachedWorktreesStamp {
    checked_at: Instant,
    dir_mtime: Option<SystemTime>,
    stamp: u64,
}

#[derive(Default)]
struct SidebarIoCaches {
    projects: HashMap<PathBuf, CachedProjects>,
    head_branches: HashMap<PathBuf, (Instant, Option<String>)>,
    worktrees_stamps: HashMap<PathBuf, CachedWorktreesStamp>,
}

static SIDEBAR_IO_CACHES: OnceLock<Mutex<SidebarIoCaches>> = OnceLock::new();

fn sidebar_io_caches() -> &'static Mutex<SidebarIoCaches> {
    SIDEBAR_IO_CACHES.get_or_init(|| Mutex::new(SidebarIoCaches::default()))
}

fn clear_sidebar_io_caches() {
    let mut caches = lock(sidebar_io_caches());
    caches.head_branches.clear();
    caches.worktrees_stamps.clear();
}

fn invalidate_sidebar_io_for_repo(common_dir: &Path, affected_paths: &BTreeSet<PathBuf>) {
    let mut caches = lock(sidebar_io_caches());
    caches.worktrees_stamps.remove(common_dir);
    caches
        .head_branches
        .retain(|path, _| !affected_paths.contains(path));
}

/// `<common_dir>/worktrees` 디렉터리와 직속 항목(최대 512개)의 이름·mtime 지문.
/// 외부 `git worktree add/remove`가 일어나면 30초 TTL을 기다리지 않고 즉시 재조회한다.
/// 디렉터리 mtime이 같고 3초 TTL 안이면 `read_dir`과 하위 `metadata` 스캔을 생략한다.
fn worktrees_stamp(common_dir: &Path) -> u64 {
    #[cfg(test)]
    WORKTREES_STAMP_CALLS.with(|c| c.set(c.get().saturating_add(1)));
    let dir = common_dir.join("worktrees");
    let Ok(dir_meta) = std::fs::symlink_metadata(&dir) else {
        lock(sidebar_io_caches())
            .worktrees_stamps
            .remove(common_dir);
        return 0;
    };
    let dir_modified = dir_meta.modified().ok();
    let now = Instant::now();
    {
        let caches = lock(sidebar_io_caches());
        if let Some(cached) = caches.worktrees_stamps.get(common_dir)
            && cached.dir_mtime == dir_modified
            && now.saturating_duration_since(cached.checked_at) < SIDEBAR_META_TTL
        {
            return cached.stamp;
        }
    }
    #[cfg(test)]
    WORKTREES_STAMP_DISK_SCANS.with(|c| c.set(c.get().saturating_add(1)));
    let mut entries_info = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten().take(512) {
            let name = entry.file_name();
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .unwrap_or_default();
            entries_info.push((
                name.as_bytes().to_vec(),
                mtime.as_secs(),
                mtime.subsec_nanos(),
            ));
        }
    }
    entries_info.sort();
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let dir_mtime = dir_modified
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    mix(&dir_mtime.as_secs().to_le_bytes());
    mix(&dir_mtime.subsec_nanos().to_le_bytes());
    for (name, secs, nanos) in entries_info {
        mix(&name);
        mix(&[0]);
        mix(&secs.to_le_bytes());
        mix(&nanos.to_le_bytes());
    }
    let stamp = h.max(1);
    let mut caches = lock(sidebar_io_caches());
    if !caches.worktrees_stamps.contains_key(common_dir)
        && caches.worktrees_stamps.len() >= WORKTREES_STAMP_CACHE_CAP
    {
        caches
            .worktrees_stamps
            .retain(|_, v| now.saturating_duration_since(v.checked_at) < SIDEBAR_META_TTL);
        if caches.worktrees_stamps.len() >= WORKTREES_STAMP_CACHE_CAP
            && let Some(oldest) = caches
                .worktrees_stamps
                .iter()
                .min_by_key(|(_, v)| v.checked_at)
                .map(|(k, _)| k.clone())
        {
            caches.worktrees_stamps.remove(&oldest);
        }
    }
    caches.worktrees_stamps.insert(
        common_dir.to_path_buf(),
        CachedWorktreesStamp {
            checked_at: now,
            dir_mtime: dir_modified,
            stamp,
        },
    );
    stamp
}

pub(super) fn repository_key(cwd: &Path) -> PathBuf {
    for root in cwd.ancestors() {
        let dot = root.join(".git");
        let dir = if dot.is_dir() {
            Some(dot)
        } else {
            std::fs::read_to_string(&dot).ok().and_then(|text| {
                text.strip_prefix("gitdir:")
                    .map(|dir| root.join(dir.trim()))
            })
        };
        if let Some(dir) = dir {
            let common = std::fs::read_to_string(dir.join("commondir"))
                .ok()
                .map_or(dir.clone(), |text| dir.join(text.trim()));
            return krill_proto::os::canonicalize(&common).unwrap_or(common);
        }
    }
    cwd.to_owned()
}

/// 앱에 등록된 프로젝트(`<state>/projects.toml`)를 루트 경로만 덧붙인다. 원격 앱이 세션 없는
/// 프로젝트까지 볼 수 있게 하려는 것이다(로컬 앱은 같은 파일을 이미 합치므로 결과가 같다). git 호출 없음.
#[cfg(test)]
pub(super) fn include_projects(data: &mut SidebarData, state_dir: &Path) {
    include_project_roots(&mut data.repositories, state_dir);
    populate_branches(data);
}

fn load_cached_project_paths(state_dir: &Path) -> Option<Vec<Vec<u8>>> {
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct File {
        projects: Vec<Project>,
    }
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Project {
        path: String,
        archived: bool,
        host_id: Option<String>,
    }
    let toml_path = state_dir.join("projects.toml");
    let Ok(meta) = std::fs::metadata(&toml_path) else {
        lock(sidebar_io_caches()).projects.remove(&toml_path);
        return None;
    };
    let stamp = (meta.modified().ok(), meta.len());
    {
        let caches = lock(sidebar_io_caches());
        if let Some(cached) = caches.projects.get(&toml_path)
            && cached.stamp == stamp
        {
            return Some(cached.paths.clone());
        }
    }
    let raw = std::fs::read_to_string(&toml_path).ok()?;
    #[cfg(test)]
    PROJECTS_TOML_PARSES.with(|c| c.set(c.get().saturating_add(1)));
    let file = toml::from_str::<File>(&raw).ok()?;
    let mut paths = Vec::with_capacity(file.projects.len());
    for p in file.projects {
        let cleaned = krill_proto::orchestration::clean_workspace_path_str(&p.path);
        let path = cleaned.as_bytes();
        if p.archived || p.host_id.is_some() || path.is_empty() || path.len() > 4096 {
            continue;
        }
        paths.push(path.to_vec());
    }
    let mut caches = lock(sidebar_io_caches());
    if !caches.projects.contains_key(&toml_path)
        && caches.projects.len() >= PROJECTS_CACHE_CAP
        && let Some(evict) = caches.projects.keys().next().cloned()
    {
        caches.projects.remove(&evict);
    }
    caches.projects.insert(
        toml_path,
        CachedProjects {
            stamp,
            paths: paths.clone(),
        },
    );
    Some(paths)
}

fn include_project_roots(repositories: &mut Vec<RepositoryTrees>, state_dir: &Path) {
    let Some(paths) = load_cached_project_paths(state_dir) else {
        return;
    };
    for path in paths {
        // 예전 앱이 연결 워크트리를 프로젝트로 등록했으면 이미 본 저장소 아래에 있다 — 따로 세우지 않는다.
        if repositories.iter().any(|r| r.worktrees.contains(&path)) {
            continue;
        }
        if let Some(repo) = repositories.iter_mut().find(|r| r.repo == path) {
            if !repo.worktrees.contains(&path) && repo.worktrees.len() < 512 {
                repo.worktrees.push(path);
            }
        } else if repositories.len() < krill_proto::holder::MAX_SESSIONS {
            repositories.push(RepositoryTrees {
                repo: path.clone(),
                worktrees: vec![path],
            });
        }
    }
}

fn small_file(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn head_branch_uncached(tree: &Path) -> Option<String> {
    #[cfg(test)]
    HEAD_BRANCH_READS.with(|c| c.set(c.get().saturating_add(1)));
    let git = tree.join(".git");
    let dir = if git.is_dir() {
        git
    } else {
        let link = small_file(&git)?;
        let dir = PathBuf::from(link.strip_prefix("gitdir:")?.trim());
        tree.join(dir)
    };
    let head = small_file(&dir.join("HEAD"))?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .filter(|b| !b.is_empty() && b.len() <= krill_proto::control::MAX_TITLE_TEXT)
        .map(str::to_owned)
}

fn head_branch(tree: &Path) -> Option<String> {
    let now = Instant::now();
    {
        let caches = lock(sidebar_io_caches());
        if let Some((at, branch)) = caches.head_branches.get(tree)
            && now.saturating_duration_since(*at) < SIDEBAR_META_TTL
        {
            return branch.clone();
        }
    }
    let branch = head_branch_uncached(tree);
    let mut caches = lock(sidebar_io_caches());
    if !caches.head_branches.contains_key(tree)
        && caches.head_branches.len() >= HEAD_BRANCH_CACHE_CAP
    {
        caches
            .head_branches
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < SIDEBAR_META_TTL);
        if caches.head_branches.len() >= HEAD_BRANCH_CACHE_CAP
            && let Some(oldest) = caches
                .head_branches
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            caches.head_branches.remove(&oldest);
        }
    }
    caches
        .head_branches
        .insert(tree.to_path_buf(), (now, branch.clone()));
    branch
}

#[cfg(test)]
fn populate_branches(data: &mut SidebarData) {
    #[cfg(test)]
    POPULATE_BRANCHES_CALLS.with(|c| c.set(c.get().saturating_add(1)));
    let mut branches = Vec::new();
    for repo in &data.repositories {
        for wt in &repo.worktrees {
            if branches.len() >= 512 {
                break;
            }
            if wt.is_empty() || wt.len() > 4096 {
                continue;
            }
            let path = PathBuf::from(std::ffi::OsString::from_vec(wt.clone()));
            if let Some(branch) = head_branch(&path) {
                branches.push((wt.clone(), branch));
            }
        }
    }
    data.branches = branches;
}

/// 느린/진행 중 폴백 저장소(`stale_repos`)는 조회 워커가 채운 캐시 브랜치를 그대로 쓰고,
/// 정상 저장소만 잠금 밖에서 브랜치를 갱신한다.
fn populate_branches_with_cache(
    cache: &Mutex<Cache>,
    data: &mut SidebarData,
    stale_repos: &BTreeSet<Vec<u8>>,
) {
    #[cfg(test)]
    POPULATE_BRANCHES_CALLS.with(|c| c.set(c.get().saturating_add(1)));
    let cached_stale: HashMap<Vec<u8>, Vec<(Vec<u8>, String)>> = if stale_repos.is_empty() {
        HashMap::new()
    } else {
        let state = lock(cache);
        stale_repos
            .iter()
            .filter_map(|r| state.branches.get(r).map(|b| (r.clone(), b.clone())))
            .collect()
    };
    let mut branches = Vec::new();
    let mut refreshed: Vec<(Vec<u8>, WorktreeBranches)> = Vec::new();
    for repo in &data.repositories {
        if branches.len() >= 512 {
            break;
        }
        if stale_repos.contains(&repo.repo) {
            if let Some(cached) = cached_stale.get(&repo.repo) {
                for entry in cached {
                    if branches.len() >= 512 {
                        break;
                    }
                    branches.push(entry.clone());
                }
            }
            continue;
        }
        let mut repo_branches = Vec::new();
        for wt in &repo.worktrees {
            if branches.len() >= 512 {
                break;
            }
            if wt.is_empty() || wt.len() > 4096 {
                continue;
            }
            let path = PathBuf::from(std::ffi::OsString::from_vec(wt.clone()));
            if let Some(branch) = head_branch(&path) {
                repo_branches.push((wt.clone(), branch.clone()));
                branches.push((wt.clone(), branch));
            }
        }
        refreshed.push((repo.repo.clone(), repo_branches));
    }
    if !refreshed.is_empty() {
        let mut state = lock(cache);
        for (repo, list) in refreshed {
            if state.repositories.contains_key(&repo) {
                state.branches.insert(repo, list);
            }
        }
    }
    data.branches = branches;
}

fn discover_with_branches(cwd: &Path) -> Option<RepoDiscovery> {
    // All reads share the existing repository queue with a bounded 3s read timeout.
    let queue = crate::git::queue().ok()?;
    let output = queue
        .submit_with_timeout(
            cwd,
            ["worktree", "list", "--porcelain", "-z"],
            DISCOVER_TIMEOUT,
        )
        .recv()
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let trees = parse(&output.stdout)?;
    let branches = trees
        .worktrees
        .iter()
        .take(512)
        .filter(|wt| !wt.is_empty() && wt.len() <= 4096)
        .filter_map(|wt| {
            let path = PathBuf::from(std::ffi::OsString::from_vec(wt.clone()));
            head_branch(&path).map(|branch| (wt.clone(), branch))
        })
        .collect();
    Some((trees, branches))
}

fn parse(bytes: &[u8]) -> Option<RepositoryTrees> {
    let mut worktrees: Vec<Vec<u8>> = bytes
        .split(|&b| b == 0)
        .filter_map(|record| record.strip_prefix(b"worktree "))
        .filter(|p| !p.is_empty() && p.len() <= 4096)
        .filter(|p| {
            !p.split(|b| *b == b'/')
                .any(|part| part == b".krill-preparing")
        })
        .take(512)
        .map(<[u8]>::to_vec)
        .collect();
    let repo = worktrees.first()?.clone();
    // Canonical paths make subdirectories and APFS /var -> /private/var agree with cwd.
    for tree in &mut worktrees {
        if let Ok(path) = krill_proto::os::canonicalize(&PathBuf::from(
            std::ffi::OsString::from_vec(tree.clone()),
        )) {
            *tree = path.as_os_str().as_bytes().to_vec();
        }
    }
    let repo = krill_proto::os::canonicalize(&PathBuf::from(std::ffi::OsString::from_vec(repo)))
        .ok()
        .map_or_else(
            || worktrees.first().cloned().unwrap_or_default(),
            |p| p.as_os_str().as_bytes().to_vec(),
        );
    Some(RepositoryTrees { repo, worktrees })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_keeps_larger_worktree_discovery_from_later_sessions() {
        let cache = Arc::new(Mutex::new(Cache::default()));
        let repo = b"/krill-sidebar-cache-race".to_vec();
        let first = PathBuf::from("/krill-sidebar-cache-race/first");
        let second = PathBuf::from("/krill-sidebar-cache-race/second");
        {
            let mut state = lock(&cache);
            for (id, path, count) in [(1, &first, 1), (2, &second, 2)] {
                state.directories.insert(SessionId(id), path.clone());
                state
                    .lookups
                    .insert(path.clone(), Arc::new(Discovery::default()));
                state.last.insert(
                    path.clone(),
                    Some(RepositoryTrees {
                        repo: repo.clone(),
                        worktrees: vec![repo.clone(); count],
                    }),
                );
            }
        }
        let data = snapshot(&cache, &[(SessionId(1), None), (SessionId(2), None)]).unwrap();
        assert_eq!(data.repositories.len(), 1);
        assert_eq!(data.repositories[0].worktrees.len(), 2);
        let reversed = snapshot(&cache, &[(SessionId(2), None), (SessionId(1), None)]).unwrap();
        assert_eq!(reversed.repositories[0].worktrees.len(), 2);
    }

    #[test]
    fn removed_worktree_stays_under_its_repository() {
        let base = std::env::temp_dir().join(format!("krilld-sidebar-gone-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        // Windows에서 git이 받는 경로가 되도록 `\\?\` 접두사 없는 형태로 맞춘다(parse와 같은 함수).
        let base = krill_proto::os::canonicalize(&base).unwrap();
        let repo = base.join("repo");
        let wt = base.join("wt");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        let (r, w) = (repo.to_str().unwrap(), wt.to_str().unwrap());
        git(&["init", "-q", r]);
        git(&["-C", r, "commit", "-q", "--allow-empty", "-m", "init"]);
        git(&["-C", r, "worktree", "add", "-q", "-b", "gone", w]);
        let cache = Arc::new(Mutex::new(Cache::default()));
        let entries = [
            (SessionId(1), Some(wt.clone())),
            (SessionId(2), Some(wt.clone())),
        ];
        let before = snapshot_with_budget(&cache, &entries, TEST_LOOKUP_BUDGET).unwrap();
        assert!(
            before.repositories[0]
                .worktrees
                .contains(&w.as_bytes().to_vec())
        );

        // 범위 제한 연결은 세션 없이 요청한다. 이 요청이 기억을 지우면 안 된다.
        snapshot_with_budget(&cache, &[], TEST_LOOKUP_BUDGET).unwrap();
        git(&["-C", r, "worktree", "remove", "--force", w]);
        lock(&cache).invalidate();
        // 세션 2는 지워진 폴더가 아닌 다른 곳으로 옮겼다. 기억한 cwd와 달라 저장소에 붙지 않는다.
        let moved = base.join("elsewhere");
        let after = snapshot_with_budget(
            &cache,
            &[(SessionId(1), None), (SessionId(2), Some(moved.clone()))],
            TEST_LOOKUP_BUDGET,
        );
        std::fs::remove_dir_all(&base).ok();
        let after = after.unwrap();
        assert_eq!(after.repositories.len(), 1);
        assert_eq!(after.repositories[0].repo, r.as_bytes());
        assert!(
            after.repositories[0]
                .worktrees
                .contains(&w.as_bytes().to_vec())
        );
        assert!(
            !after.repositories[0]
                .worktrees
                .contains(&moved.as_os_str().as_bytes().to_vec())
        );
    }

    #[test]
    fn registered_projects_join_without_duplicates() {
        let dir =
            std::env::temp_dir().join(format!("krilld-sidebar-projects-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let git_repo = dir.join("git-repo");
        std::fs::create_dir_all(git_repo.join(".git")).unwrap();
        std::fs::write(git_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            dir.join("projects.toml"),
            format!(
                "[[projects]]\npath = \"/repo\"\n\n[[projects]]\npath = \"/folder\"\n\n\
                 [[projects]]\npath = \"/repo-wt\"\n\n\
                 [[projects]]\npath = \"{}\"\n\n\
                 [[projects]]\npath = \"/old\"\narchived = true\n\n\
                 [[projects]]\npath = \"/remote\"\nhost_id = \"ssh-x\"\n",
                git_repo.to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        let mut data = SidebarData {
            sessions: Vec::new(),
            repositories: vec![RepositoryTrees {
                repo: b"/repo".to_vec(),
                worktrees: vec![b"/repo".to_vec(), b"/repo-wt".to_vec()],
            }],
            branches: Vec::new(),
            prompt_histories: Vec::new(),
            closed_sessions: krill_proto::control::ClosedSessionRanges::default(),
        };
        include_projects(&mut data, &dir);
        let git_repo_bytes = git_repo.as_os_str().as_bytes().to_vec();
        std::fs::remove_dir_all(&dir).ok();
        let repos: Vec<_> = data
            .repositories
            .iter()
            .map(|r| r.repo.as_slice())
            .collect();
        assert_eq!(
            repos,
            [&b"/repo"[..], &b"/folder"[..], git_repo_bytes.as_slice()]
        );
        assert_eq!(data.repositories[0].worktrees.len(), 2);
        assert_eq!(data.branches, vec![(git_repo_bytes, "main".to_owned())]);
    }

    #[test]
    fn nul_paths_preserve_newlines_and_non_utf8() {
        let data = parse(b"worktree /repo\0HEAD abc\0branch refs/heads/main\0\0worktree /tmp/a\n\xff\0HEAD abc\0detached\0\0").unwrap();
        assert_eq!(data.repo, b"/repo");
        assert_eq!(
            data.worktrees,
            [b"/repo".to_vec(), b"/tmp/a\n\xff".to_vec()]
        );
        assert!(parse(b"HEAD abc\0").is_none());
    }

    #[test]
    fn internal_preparations_are_hidden() {
        let data = parse(b"worktree /repo\0\0worktree /wt/.krill-preparing/tree\0detached\0\0worktree /wt/agent\0\0").unwrap();
        assert_eq!(data.worktrees, [b"/repo".to_vec(), b"/wt/agent".to_vec()]);
    }

    #[test]
    fn scoped_metadata_cannot_leak_cached_sessions() {
        let cache = Arc::new(Mutex::new(Cache::default()));
        lock(&cache)
            .directories
            .insert(SessionId(1), PathBuf::from("/does-not-exist/one"));
        lock(&cache)
            .directories
            .insert(SessionId(2), PathBuf::from("/does-not-exist/two"));
        let snapshot = snapshot(&cache, &[(SessionId(1), None)]).unwrap();
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].session, SessionId(1));
        assert!(snapshot.repositories.is_empty());
    }

    #[test]
    fn live_process_cwd_query() {
        assert_eq!(
            crate::sys::current_directory(std::process::id())
                .unwrap()
                .canonicalize()
                .unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
    }

    #[test]
    fn mobile_repositories_merges_projects_and_tracks_cache_revision() {
        let dir = std::env::temp_dir().join(format!("krilld-mobile-repos-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let plain_cwd = dir.join("plain-cwd");
        std::fs::create_dir_all(&plain_cwd).unwrap();
        let git_repo = dir.join("git-repo");
        std::fs::create_dir_all(git_repo.join(".git")).unwrap();
        std::fs::write(git_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            dir.join("projects.toml"),
            format!(
                "[[projects]]\npath = \"/repo\"\n\n[[projects]]\npath = \"/folder\"\n\n\
                 [[projects]]\npath = \"/repo-wt\"\n\n\
                 [[projects]]\npath = \"{}\"\n\n\
                 [[projects]]\npath = \"/old\"\narchived = true\n\n\
                 [[projects]]\npath = \"/remote\"\nhost_id = \"ssh-x\"\n",
                git_repo.to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let cache = Arc::new(Mutex::new(Cache::default()));
        assert_eq!(revision(&cache), 0);
        lock(&cache).invalidate();
        assert_eq!(revision(&cache), 0);

        let repo_cwd = PathBuf::from("/repo");
        {
            let mut state = lock(&cache);
            state
                .lookups
                .insert(repo_cwd.clone(), Arc::new(Discovery::default()));
            state.last.insert(
                repo_cwd.clone(),
                Some(RepositoryTrees {
                    repo: b"/repo".to_vec(),
                    worktrees: vec![b"/repo".to_vec(), b"/repo-wt".to_vec()],
                }),
            );
        }

        let (sessions, repositories) = mobile_repositories(
            &cache,
            &[
                (SessionId(1), Some(plain_cwd.clone())),
                (SessionId(2), Some(repo_cwd)),
            ],
            Some(&dir),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while lock(&cache).lookups.contains_key(&plain_cwd) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let discovered_rev = revision(&cache);
        assert_eq!(discovered_rev, 1);
        assert_eq!(sessions.len(), 2);

        let git_repo_bytes = git_repo.as_os_str().as_bytes().to_vec();
        let repos: Vec<_> = repositories.iter().map(|r| r.repo.as_slice()).collect();
        assert_eq!(
            repos,
            [&b"/repo"[..], &b"/folder"[..], git_repo_bytes.as_slice()]
        );
        assert_eq!(repositories[0].worktrees.len(), 2);

        lock(&cache).invalidate();
        assert_eq!(revision(&cache), discovered_rev + 1);
        lock(&cache).invalidate();
        assert_eq!(revision(&cache), discovered_rev + 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn discovery_cache_reuses_within_ttl_and_refreshes_on_external_worktree_change() {
        let base =
            std::env::temp_dir().join(format!("krilld-sidebar-stamp-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let base = krill_proto::os::canonicalize(&base).unwrap();
        let repo = base.join("repo");
        let wt = base.join("wt-ext");
        let git = |args: &[&str]| {
            let ok = krill_proto::os::background_command("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        let (r, w) = (repo.to_str().unwrap(), wt.to_str().unwrap());
        git(&["init", "-q", r]);
        git(&["-C", r, "commit", "-q", "--allow-empty", "-m", "init"]);

        let cache = Arc::new(Mutex::new(Cache::default()));
        let first = snapshot_with_budget(
            &cache,
            &[(SessionId(1), Some(repo.clone()))],
            TEST_LOOKUP_BUDGET,
        )
        .unwrap();
        assert_eq!(first.repositories.len(), 1);
        assert_eq!(first.repositories[0].worktrees.len(), 1);

        // 캐시 타임스탬프를 옛 TTL(3초)보다 오래된 10초 전으로 되돌려도 새 DISCOVERY_TTL(30초) 안이면 재사용한다.
        let ten_secs_ago = Instant::now()
            .checked_sub(Duration::from_secs(10))
            .unwrap_or_else(Instant::now);
        {
            let mut state = lock(&cache);
            for (at, _) in state.trees.values_mut() {
                *at = ten_secs_ago;
            }
            for (at, _) in state.repositories.values_mut() {
                *at = ten_secs_ago;
            }
            assert!(
                fresh(&state, &repo).is_some(),
                "cache must remain fresh past old 3s TTL while worktrees dir is unchanged"
            );
        }

        // 외부 CLI로 워크트리를 추가하면 `<common_dir>/worktrees` 지문이 바뀌어 30초 TTL을 기다리지 않고 즉시 무효화된다.
        git(&["-C", r, "worktree", "add", "-q", "-b", "ext", w]);
        {
            let state = lock(&cache);
            assert!(
                fresh(&state, &repo).is_none(),
                "external git worktree add must immediately invalidate sidebar cache"
            );
        }

        let _ = snapshot(&cache, &[(SessionId(1), Some(repo.clone()))]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut discovered = false;
        while Instant::now() < deadline {
            let snap = snapshot(&cache, &[(SessionId(1), Some(repo.clone()))]).unwrap();
            if snap
                .repositories
                .first()
                .is_some_and(|r| r.worktrees.len() == 2)
            {
                discovered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(&base).ok();
        assert!(
            discovered,
            "sidebar snapshot must discover externally added worktree immediately"
        );
    }

    #[test]
    fn worktrees_stamp_runs_once_per_repo_within_single_snapshot() {
        let base =
            std::env::temp_dir().join(format!("krilld-sidebar-stamp-once-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let base = krill_proto::os::canonicalize(&base).unwrap();

        let git = |args: &[&str]| {
            let ok = krill_proto::os::background_command("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };

        let repo_a = base.join("repo-a");
        let wt_a1 = base.join("wt-a1");
        let wt_a2 = base.join("wt-a2");
        let repo_b = base.join("repo-b");
        let wt_b1 = base.join("wt-b1");
        for (repo, wts) in [
            (&repo_a, vec![(&wt_a1, "a1"), (&wt_a2, "a2")]),
            (&repo_b, vec![(&wt_b1, "b1")]),
        ] {
            let r = repo.to_str().unwrap();
            git(&["init", "-q", "-b", "main", r]);
            git(&["-C", r, "commit", "-q", "--allow-empty", "-m", "init"]);
            for (wt, branch) in wts {
                git(&[
                    "-C",
                    r,
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    wt.to_str().unwrap(),
                ]);
            }
        }

        let cache = Arc::new(Mutex::new(Cache::default()));
        // Repo A has 5 sessions across 3 worktrees (including duplicate cwds);
        // Repo B has 3 sessions across 2 worktrees.
        let single_repo_entries = vec![
            (SessionId(1), Some(repo_a.clone())),
            (SessionId(2), Some(repo_a.clone())),
            (SessionId(3), Some(wt_a1.clone())),
            (SessionId(4), Some(wt_a1.clone())),
            (SessionId(5), Some(wt_a2.clone())),
        ];
        let two_repo_entries = vec![
            (SessionId(1), Some(repo_a.clone())),
            (SessionId(2), Some(repo_a.clone())),
            (SessionId(3), Some(wt_a1.clone())),
            (SessionId(4), Some(wt_a1.clone())),
            (SessionId(5), Some(wt_a2.clone())),
            (SessionId(6), Some(repo_b.clone())),
            (SessionId(7), Some(wt_b1.clone())),
            (SessionId(8), Some(wt_b1.clone())),
        ];

        // Warm cache first.
        let warm = snapshot_with_budget(&cache, &two_repo_entries, TEST_LOOKUP_BUDGET).unwrap();
        assert_eq!(warm.repositories.len(), 2);

        // Steady-state single repo (K=5 sessions -> 1 worktrees_stamp call).
        reset_test_counters();
        let snap_one = snapshot(&cache, &single_repo_entries).unwrap();
        let calls_one_repo = worktrees_stamp_calls();
        assert_eq!(snap_one.sessions.len(), 5);
        assert_eq!(snap_one.repositories.len(), 1);
        assert_eq!(
            calls_one_repo, 1,
            "expected 1 worktrees_stamp call for 5 sessions in 1 repo, got {calls_one_repo}"
        );

        // Steady-state two repos (K=8 sessions across 2 repos -> 2 worktrees_stamp calls).
        reset_test_counters();
        let snap_two = snapshot(&cache, &two_repo_entries).unwrap();
        let calls_two_repos = worktrees_stamp_calls();
        assert_eq!(snap_two.sessions.len(), 8);
        assert_eq!(snap_two.repositories.len(), 2);
        assert_eq!(snap_two, warm);
        assert_eq!(
            calls_two_repos, 2,
            "expected 2 worktrees_stamp calls for 8 sessions across 2 repos, got {calls_two_repos}"
        );

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn snapshot_with_projects_matches_legacy_two_step_and_populates_branches_once() {
        let base = std::env::temp_dir().join(format!(
            "krilld-sidebar-projects-once-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let base = krill_proto::os::canonicalize(&base).unwrap();

        let git = |args: &[&str]| {
            let ok = krill_proto::os::background_command("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };

        let repo = base.join("repo");
        let wt = base.join("wt-feature");
        let extra = base.join("extra-project");
        git(&["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        git(&[
            "-C",
            repo.to_str().unwrap(),
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);
        git(&[
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "add",
            "-q",
            "-b",
            "feat-branch",
            wt.to_str().unwrap(),
        ]);
        git(&["init", "-q", "-b", "develop", extra.to_str().unwrap()]);
        std::fs::write(
            base.join("projects.toml"),
            format!(
                "[[projects]]\npath = \"{}\"\n",
                extra.to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let entries = [
            (SessionId(1), Some(repo.clone())),
            (SessionId(2), Some(wt.clone())),
        ];
        let cache_legacy = Arc::new(Mutex::new(Cache::default()));
        reset_test_counters();
        let mut legacy = snapshot_with_budget(&cache_legacy, &entries, TEST_LOOKUP_BUDGET).unwrap();
        include_projects(&mut legacy, &base);
        assert_eq!(populate_branches_calls(), 2);

        let cache_single = Arc::new(Mutex::new(Cache::default()));
        reset_test_counters();
        let single = snapshot_with_projects_and_budget(
            &cache_single,
            &entries,
            Some(&base),
            TEST_LOOKUP_BUDGET,
            TEST_LOOKUP_BUDGET,
        )
        .unwrap();
        assert_eq!(populate_branches_calls(), 1);
        assert_eq!(single, legacy);

        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn projects_toml_head_branch_and_worktrees_stamp_caches_skip_redundant_io() {
        let base =
            std::env::temp_dir().join(format!("krilld-sidebar-io-cache-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let base = krill_proto::os::canonicalize(&base).unwrap();

        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git/worktrees/wt1")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let toml_path = base.join("projects.toml");
        std::fs::write(
            &toml_path,
            format!(
                "[[projects]]\npath = \"{}\"\n",
                repo.to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        clear_sidebar_io_caches();
        lock(sidebar_io_caches()).projects.clear();
        reset_test_counters();

        // Repeated projects.toml reads with unchanged (mtime, len) parse TOML only once.
        for _ in 0..10 {
            let mut repos = Vec::new();
            include_project_roots(&mut repos, &base);
            assert_eq!(repos.len(), 1);
        }
        assert_eq!(
            PROJECTS_TOML_PARSES.with(std::cell::Cell::get),
            1,
            "unchanged projects.toml must only be parsed once"
        );

        // Modifying projects.toml (different len/mtime) immediately invalidates cache and re-parses.
        let repo2 = base.join("repo-two");
        std::fs::write(
            &toml_path,
            format!(
                "[[projects]]\npath = \"{}\"\n[[projects]]\npath = \"{}\"\n",
                repo.to_string_lossy().replace('\\', "\\\\"),
                repo2.to_string_lossy().replace('\\', "\\\\"),
            ),
        )
        .unwrap();
        let mut repos_after = Vec::new();
        include_project_roots(&mut repos_after, &base);
        assert_eq!(repos_after.len(), 2);
        assert_eq!(
            PROJECTS_TOML_PARSES.with(std::cell::Cell::get),
            2,
            "modified projects.toml must re-parse immediately"
        );

        // Repeated head_branch calls within 3s TTL hit memory cache after 1 disk read.
        for _ in 0..10 {
            assert_eq!(head_branch(&repo).as_deref(), Some("main"));
        }
        assert_eq!(
            HEAD_BRANCH_READS.with(std::cell::Cell::get),
            1,
            "head_branch must serve repeated lookups within 3s TTL from cache"
        );

        // Repeated worktrees_stamp calls within 3s TTL with unchanged dir mtime skip read_dir.
        let common = repo.join(".git");
        let first_stamp = worktrees_stamp(&common);
        assert_ne!(first_stamp, 0);
        for _ in 0..10 {
            assert_eq!(worktrees_stamp(&common), first_stamp);
        }
        assert_eq!(
            WORKTREES_STAMP_DISK_SCANS.with(std::cell::Cell::get),
            1,
            "worktrees_stamp must skip redundant read_dir scans within 3s TTL"
        );

        std::fs::remove_dir_all(&base).ok();
    }
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;
    #[test]
    fn a_stuck_lookup_returns_the_last_result_without_waiting() {
        let path = PathBuf::from("/krill-sidebar-stuck-lookup-not-a-repository");
        let cache = Arc::new(Mutex::new(Cache::default()));
        let stuck = Arc::new(Discovery::default());
        let last = RepositoryTrees {
            repo: b"/repo".to_vec(),
            worktrees: vec![b"/repo".to_vec()],
        };
        {
            let mut state = lock(&cache);
            state.lookups.insert(path.clone(), Arc::clone(&stuck));
            state.last.insert(path.clone(), Some(last.clone()));
        }
        let started = Instant::now();
        let got = lookup(&cache, &path, started + LOOKUP_BUDGET);
        assert_eq!(got, Some(last));
        assert!(started.elapsed() < Duration::from_millis(500));
        // 같은 cwd의 다음 요청도 새 조회 스레드를 만들지 않고 기존 조회를 공유한다.
        assert!(Arc::ptr_eq(
            lock(&cache).lookups.get(&path).unwrap(),
            &stuck
        ));
    }

    #[test]
    fn a_stuck_lookup_returns_cached_negative_result_without_waiting() {
        let path = PathBuf::from("/krill-sidebar-stuck-negative-not-a-repository");
        let cache = Arc::new(Mutex::new(Cache::default()));
        let stuck = Arc::new(Discovery::default());
        {
            let mut state = lock(&cache);
            state.lookups.insert(path.clone(), Arc::clone(&stuck));
            state.last.insert(path.clone(), None);
        }
        let started = Instant::now();
        let got = lookup(&cache, &path, started + LOOKUP_BUDGET);
        assert_eq!(got, None);
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(Arc::ptr_eq(
            lock(&cache).lookups.get(&path).unwrap(),
            &stuck
        ));
    }
    #[test]
    fn an_old_discovery_waiter_cannot_replace_a_newer_cache_or_refresh_its_ttl() {
        let path = PathBuf::from("/krill-sidebar-old-waiter-not-a-repository");
        let cache = Arc::new(Mutex::new(Cache::default()));
        let flight = Arc::new(Discovery::default());
        lock(&cache)
            .inflight
            .insert(repository_key(&path), Arc::clone(&flight));
        let pending = Arc::clone(&cache);
        let requested = path.clone();
        let waiter = std::thread::spawn(move || discover_cached(&pending, &requested));
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&flight) < 3 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let old = RepositoryTrees {
            repo: b"/repo".to_vec(),
            worktrees: vec![b"/old".to_vec()],
        };
        let new = RepositoryTrees {
            repo: b"/repo".to_vec(),
            worktrees: vec![b"/new".to_vec()],
        };
        let completed = Instant::now();
        {
            let mut state = lock(&cache);
            state.inflight.clear();
            state
                .trees
                .insert(path.clone(), (completed, Some(new.repo.clone())));
            state
                .repositories
                .insert(new.repo.clone(), (completed, new.clone()));
        }
        *lock(&flight.result) = DiscoveryResult::Ready(Some(old.clone()));
        flight.ready.notify_all();
        assert_eq!(waiter.join().unwrap(), Some(old));
        let state = lock(&cache);
        assert_eq!(state.repositories.get(&new.repo), Some(&(completed, new)));
        assert_eq!(state.trees.get(&path).unwrap().0, completed);
    }
    #[test]
    fn repository_discovery_wait_releases_global_cache_lock() {
        let path = PathBuf::from("/krill-sidebar-inflight-fixture-not-a-repository");
        let cache = Arc::new(Mutex::new(Cache::default()));
        let flight = Arc::new(Discovery::default());
        lock(&cache)
            .inflight
            .insert(repository_key(&path), Arc::clone(&flight));
        let pending = Arc::clone(&cache);
        let thread = std::thread::spawn(move || discover_cached(&pending, &path));
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&flight) < 3 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let unlocked = cache.try_lock().is_ok();
        *lock(&flight.result) = DiscoveryResult::Ready(None);
        flight.ready.notify_all();
        assert!(thread.join().unwrap().is_none());
        assert!(
            unlocked,
            "an inflight discovery must not retain the global cache lock"
        );
    }

    #[test]
    fn stale_lookup_after_invalidation_cannot_overwrite_newer_flight_or_last() {
        let path = PathBuf::from("/krill-sidebar-stale-lookup-after-invalidation");
        let cache = Arc::new(Mutex::new(Cache::default()));
        let old_flight = Arc::new(Discovery::default());
        let new_flight = Arc::new(Discovery::default());
        let stale = RepositoryTrees {
            repo: b"/repo".to_vec(),
            worktrees: vec![b"/repo".to_vec(), b"/repo-deleted".to_vec()],
        };
        let fresh_trees = RepositoryTrees {
            repo: b"/repo".to_vec(),
            worktrees: vec![b"/repo".to_vec(), b"/repo-created".to_vec()],
        };
        {
            let mut state = lock(&cache);
            state.lookups.insert(path.clone(), Arc::clone(&old_flight));
            state.invalidate();
            state.lookups.insert(path.clone(), Arc::clone(&new_flight));
            state.last.insert(path.clone(), Some(fresh_trees.clone()));
        }
        let rev_before = revision(&cache);
        complete_lookup(&cache, path.clone(), &old_flight, Some(stale.clone()));
        // Waiters on old_flight still receive its result without hanging.
        assert!(matches!(
            &*lock(&old_flight.result),
            DiscoveryResult::Ready(Some(got)) if got == &stale
        ));
        // Authoritative cache and newer in-flight slot remain untouched.
        let state = lock(&cache);
        assert!(Arc::ptr_eq(state.lookups.get(&path).unwrap(), &new_flight));
        assert_eq!(state.last.get(&path), Some(&Some(fresh_trees)));
        assert_eq!(state.revision, rev_before);
    }

    #[test]
    fn slow_repo_does_not_starve_healthy_sibling_and_per_repo_invalidate_preserves_siblings() {
        let base =
            std::env::temp_dir().join(format!("krilld-sidebar-isolation-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let base = krill_proto::os::canonicalize(&base).unwrap();

        let git = |args: &[&str]| {
            let ok = krill_proto::os::background_command("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };

        let healthy = base.join("healthy");
        let sibling_a = base.join("sibling-a");
        for repo in [&healthy, &sibling_a] {
            let r = repo.to_str().unwrap();
            git(&["init", "-q", "-b", "main", r]);
            git(&["-C", r, "commit", "-q", "--allow-empty", "-m", "init"]);
        }

        // 1. Cold stuck repo #1 (never completes) MUST NOT starve cold healthy sibling #2,
        // and total wait must stay bounded by PER_REPO_LOOKUP_BUDGET (far below LOOKUP_BUDGET).
        let cache = Arc::new(Mutex::new(Cache::default()));
        let stuck_path = base.join("wedged-repo");
        let stuck_flight = Arc::new(Discovery::default());
        lock(&cache)
            .lookups
            .insert(stuck_path.clone(), Arc::clone(&stuck_flight));

        let started = Instant::now();
        let data = snapshot(
            &cache,
            &[
                (SessionId(1), Some(stuck_path.clone())),
                (SessionId(2), Some(healthy.clone())),
            ],
        )
        .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(900),
            "slow repo should be capped to per-repo slice (~250ms), took {elapsed:?}"
        );
        let healthy_bytes = healthy.as_os_str().as_bytes().to_vec();
        assert_eq!(data.repositories.len(), 1);
        assert_eq!(data.repositories[0].repo, healthy_bytes);

        // Mobile budget also isolates slow repo #1 (<= 50ms slice) and returns healthy sibling #2.
        let m_cache = Arc::new(Mutex::new(Cache::default()));
        lock(&m_cache)
            .lookups
            .insert(stuck_path.clone(), Arc::new(Discovery::default()));
        let m_started = Instant::now();
        let (_, m_repos) = mobile_repositories(
            &m_cache,
            &[
                (SessionId(1), Some(stuck_path)),
                (SessionId(2), Some(healthy.clone())),
            ],
            None,
        )
        .unwrap();
        assert!(
            m_started.elapsed() < Duration::from_millis(400),
            "mobile slow repo should be capped to ~50ms slice"
        );
        assert_eq!(m_repos.len(), 1);
        assert_eq!(m_repos[0].repo, healthy_bytes);

        // 2. Per-repo invalidation on sibling_a must NOT purge healthy's cached entries or `last` fallback.
        let both_cache = Arc::new(Mutex::new(Cache::default()));
        let warm = snapshot(
            &both_cache,
            &[
                (SessionId(1), Some(sibling_a.clone())),
                (SessionId(2), Some(healthy.clone())),
            ],
        )
        .unwrap();
        assert_eq!(warm.repositories.len(), 2);

        let common_a = repository_key(&sibling_a);
        lock(&both_cache).invalidate_repo(&common_a);

        let state = lock(&both_cache);
        let sibling_a_bytes = sibling_a.as_os_str().as_bytes().to_vec();
        assert!(!state.repositories.contains_key(&sibling_a_bytes));
        assert!(!state.last.contains_key(&sibling_a));
        assert!(
            state.repositories.contains_key(&healthy_bytes),
            "invalidating repo A must preserve repo B's cached repository entry"
        );
        assert!(
            state.last.contains_key(&healthy),
            "invalidating repo A must preserve repo B's stale-while-revalidate fallback"
        );
        drop(state);

        std::fs::remove_dir_all(&base).ok();
    }
}
