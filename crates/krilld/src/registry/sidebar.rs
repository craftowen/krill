//! Read-only MK-046 metadata. No session lock is held during git or process queries.

use crate::session::lock;
use krill_proto::os::ffi::{OsStrExt as _, OsStringExt as _};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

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
        self.inflight.clear();
        self.lookups.clear();
        self.last.clear();
    }
}

/// 한 사이드바 요청이 저장소 조회를 기다리는 최대 시간. 앱 읽기 시한(5초)보다 충분히 짧아야 한다.
/// 파일 열기가 멈춰도(예: macOS 개인정보 보호 확인 지연) 응답은 이 안에 나간다.
const LOOKUP_BUDGET: Duration = Duration::from_millis(1500);
const MOBILE_LOOKUP_BUDGET: Duration = Duration::from_millis(150);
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

pub(super) fn snapshot_with_projects(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    state_dir: Option<&Path>,
) -> Result<SidebarData, Failure> {
    let (sessions, mut repositories) = collect_repositories(cache, entries, LOOKUP_BUDGET)?;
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
    populate_branches(&mut data);
    Ok(data)
}

pub(super) fn mobile_repositories(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    state_dir: Option<&Path>,
) -> Result<(Vec<SessionDirectory>, Vec<RepositoryTrees>), Failure> {
    let (sessions, mut repositories) = collect_repositories(cache, entries, MOBILE_LOOKUP_BUDGET)?;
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

fn collect_repositories(
    cache: &Arc<Mutex<Cache>>,
    entries: &[(SessionId, Option<PathBuf>)],
    budget: Duration,
) -> Result<(Vec<SessionDirectory>, Vec<RepositoryTrees>), Failure> {
    let deadline = Instant::now() + budget;
    let mut sessions = Vec::new();
    let mut repositories: BTreeMap<Vec<u8>, RepositoryTrees> = BTreeMap::new();
    let mut bytes = 0usize;
    let mut orphans: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut memo = RequestMemo::default();
    for (session, observed) in entries {
        let path = {
            let mut cache = lock(cache);
            if let Some(path) = observed {
                cache.directories.insert(*session, path.clone());
            }
            cache.directories.get(session).cloned()
        };
        sessions.push(SessionDirectory {
            session: *session,
            cwd: path
                .as_ref()
                .map_or_else(Vec::new, |p| p.as_os_str().as_bytes().to_vec()),
        });
        let Some(path) = path else { continue };
        let trees = if let Some(cached) = memo.lookups.get(&path) {
            cached.clone()
        } else {
            let found = lookup_with_memo(cache, &path, deadline, &mut memo.stamps);
            memo.lookups.insert(path.clone(), found.clone());
            found
        };
        let Some(trees) = trees else {
            let home = lock(cache).homes.get(session).cloned();
            if let Some((cwd, repo)) = home
                && cwd == path
            {
                orphans.push((repo, cwd.as_os_str().as_bytes().to_vec()));
            }
            continue;
        };
        lock(cache)
            .homes
            .insert(*session, (path.clone(), trees.repo.clone()));
        if let Some(previous) = repositories.get(&trees.repo) {
            if previous == &trees || previous.worktrees.len() > trees.worktrees.len() {
                continue;
            }
            bytes -= previous.repo.len() + previous.worktrees.iter().map(Vec::len).sum::<usize>();
        }
        bytes += trees.repo.len() + trees.worktrees.iter().map(Vec::len).sum::<usize>();
        if bytes > 512 * 1024 {
            return Err(Failure::BadRequest);
        }
        repositories.insert(trees.repo.clone(), trees);
    }
    for (repo, cwd) in orphans {
        if !repositories.contains_key(&repo) {
            let root = PathBuf::from(std::ffi::OsString::from_vec(repo.clone()));
            let found = if let Some(cached) = memo.lookups.get(&root) {
                cached.clone()
            } else {
                let res = lookup_with_memo(cache, &root, deadline, &mut memo.stamps);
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
    let Cache {
        directories, last, ..
    } = &mut *cache;
    last.retain(|path, _| directories.values().any(|p| p == path));
    drop(cache);
    Ok((sessions, repositories.into_values().collect()))
}

/// [`DISCOVERY_TTL`] 안의 캐시가 있고 `<common_dir>/worktrees`가 바뀌지 않았으면 IO 없이 돌려준다.
/// 바깥 `None`은 캐시 없음, 안쪽 `None`은 저장소가 아님이다.
#[expect(
    clippy::option_option,
    reason = "캐시 없음과 '저장소 아님' 캐시를 구분한다"
)]
fn fresh(cache: &Cache, path: &Path) -> Option<Option<RepositoryTrees>> {
    fresh_with_memo(cache, path, &mut HashMap::new())
}

#[expect(
    clippy::option_option,
    reason = "캐시 없음과 '저장소 아님' 캐시를 구분한다"
)]
fn fresh_with_memo(
    cache: &Cache,
    path: &Path,
    stamps: &mut HashMap<PathBuf, u64>,
) -> Option<Option<RepositoryTrees>> {
    let (at, repo) = cache.trees.get(path)?;
    if at.elapsed() >= DISCOVERY_TTL {
        return None;
    }
    let Some(repo) = repo else {
        return Some(None);
    };
    let (at, trees) = cache.repositories.get(repo)?;
    if at.elapsed() >= DISCOVERY_TTL {
        return None;
    }
    if let Some((common_dir, prev_stamp)) = cache.worktree_stamps.get(repo) {
        let current = *stamps
            .entry(common_dir.clone())
            .or_insert_with(|| worktrees_stamp(common_dir));
        if current != *prev_stamp {
            return None;
        }
    }
    Some(Some(trees.clone()))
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
    let flight = {
        let mut state = lock(cache);
        if let Some(hit) = fresh_with_memo(&state, path, stamps) {
            return hit;
        }
        let flight = if let Some(flight) = state.lookups.get(path) {
            Arc::clone(flight)
        } else {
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
                return state.last.get(path).cloned().flatten();
            }
            state.lookups.insert(path.to_owned(), Arc::clone(&flight));
            flight
        };
        if let Some(cached) = state.last.get(path).cloned() {
            return cached;
        }
        flight
    };
    let mut result = lock(&flight.result);
    while matches!(*result, DiscoveryResult::Pending) {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            drop(result);
            return lock(cache).last.get(path).cloned().flatten();
        };
        result = flight
            .ready
            .wait_timeout(result, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    match &*result {
        DiscoveryResult::Ready(trees) => trees.clone(),
        DiscoveryResult::Pending => None,
    }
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
    if let Some(hit) = fresh(&lock(cache), path) {
        return hit;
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
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| discover(path)))
            .ok()
            .flatten();
        publish_discovery(cache, &key, &flight, result.clone());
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
                cache.worktree_stamps.insert(
                    trees.repo.clone(),
                    (key.to_path_buf(), worktrees_stamp(key)),
                );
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
    static POPULATE_BRANCHES_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_test_counters() {
    WORKTREES_STAMP_CALLS.with(|c| c.set(0));
    POPULATE_BRANCHES_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn worktrees_stamp_calls() -> usize {
    WORKTREES_STAMP_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn populate_branches_calls() -> usize {
    POPULATE_BRANCHES_CALLS.with(std::cell::Cell::get)
}

/// `<common_dir>/worktrees` 디렉터리와 직속 항목(최대 512개)의 이름·mtime 지문.
/// 외부 `git worktree add/remove`가 일어나면 30초 TTL을 기다리지 않고 즉시 재조회한다.
fn worktrees_stamp(common_dir: &Path) -> u64 {
    #[cfg(test)]
    WORKTREES_STAMP_CALLS.with(|c| c.set(c.get().saturating_add(1)));
    let dir = common_dir.join("worktrees");
    let Ok(dir_meta) = std::fs::symlink_metadata(&dir) else {
        return 0;
    };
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
    let dir_mtime = dir_meta
        .modified()
        .ok()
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
    h.max(1)
}

fn repository_key(cwd: &Path) -> PathBuf {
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

fn include_project_roots(repositories: &mut Vec<RepositoryTrees>, state_dir: &Path) {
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
    let Ok(raw) = std::fs::read_to_string(state_dir.join("projects.toml")) else {
        return;
    };
    let Ok(file) = toml::from_str::<File>(&raw) else {
        return;
    };
    for p in file.projects {
        let cleaned = krill_proto::orchestration::clean_workspace_path_str(&p.path);
        let path = cleaned.as_bytes();
        if p.archived || p.host_id.is_some() || path.is_empty() || path.len() > 4096 {
            continue;
        }
        let path = path.to_vec();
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

fn head_branch(tree: &Path) -> Option<String> {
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

fn discover(cwd: &Path) -> Option<RepositoryTrees> {
    // All reads share the existing repository queue and fixed git environment.
    let queue = crate::git::queue().ok()?;
    let output = queue
        .submit(cwd, ["worktree", "list", "--porcelain", "-z"])
        .recv()
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse(&output.stdout)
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
        let before = snapshot(&cache, &entries).unwrap();
        assert!(
            before.repositories[0]
                .worktrees
                .contains(&w.as_bytes().to_vec())
        );

        // 범위 제한 연결은 세션 없이 요청한다. 이 요청이 기억을 지우면 안 된다.
        snapshot(&cache, &[]).unwrap();
        git(&["-C", r, "worktree", "remove", "--force", w]);
        lock(&cache).invalidate();
        // 세션 2는 지워진 폴더가 아닌 다른 곳으로 옮겼다. 기억한 cwd와 달라 저장소에 붙지 않는다.
        let moved = base.join("elsewhere");
        let after = snapshot(
            &cache,
            &[(SessionId(1), None), (SessionId(2), Some(moved.clone()))],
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
        let first = snapshot(&cache, &[(SessionId(1), Some(repo.clone()))]).unwrap();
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
        let warm = snapshot(&cache, &two_repo_entries).unwrap();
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
        let mut legacy = snapshot(&cache_legacy, &entries).unwrap();
        include_projects(&mut legacy, &base);
        assert_eq!(populate_branches_calls(), 2);

        let cache_single = Arc::new(Mutex::new(Cache::default()));
        reset_test_counters();
        let single = snapshot_with_projects(&cache_single, &entries, Some(&base)).unwrap();
        assert_eq!(populate_branches_calls(), 1);
        assert_eq!(single, legacy);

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
}
