//! Visibility-controlled `FSEvents` backend API for MK-053. The owner calls `poll` at least every
//! 100ms while visible, and reads `snapshot` when it returns true. No UI integration lives here.
//! Hidden is the initial state: no watcher, polling, or git children. Hiding cancels and reaps
//! pending work before returning. Filesystem notifications use one bounded wake slot.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::git::Changes;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

use super::{GitQueue, changes};
use stat_poll::{FAST_POLL_INTERVAL, StatPoller};

mod stat_poll;

pub(super) fn fast_metadata_stamp(metadata: &[PathBuf]) -> u64 {
    stat_poll::fast_metadata_stamp(metadata)
}

pub const DEBOUNCE: Duration = Duration::from_millis(200);
pub const MIN_INTERVAL: Duration = Duration::from_secs(3);
pub const SAFETY_INTERVAL: Duration = Duration::from_secs(60);
/// K-16: 숨김 처리 때 진행 중 조회를 회수하려고 기다리는 상한. `Hub` 잠금을 쥔 요청 경로라
/// 같은 레포 작업 대기(최대 30초)를 그대로 기다리면 모든 `GitWatch` 요청이 앱 타임아웃을 넘는다.
/// 취소 플래그가 먼저 서 있어 실행 중 조회는 수십 ms 안에 끝나고, 차례 대기 중이던 조회는
/// 워커가 끝나면 전송 실패로 조용히 버려지므로 유예를 넘기면 그냥 버리고 잠금을 놓는다.
const HIDE_REAP_WAIT: Duration = Duration::from_millis(100);
/// How long `set_visibility` waits for `FSEvents` registration before finishing it in the
/// background. Registration is a synchronous fseventsd round trip: normally under 1ms, but it
/// stalled 5.6-6.5s while other watchers churned, past the app's 5s daemon read timeout.
const SETUP_WAIT: Duration = Duration::from_millis(200);
/// Shorter wait for passive batched sidebar watches (`!req.force`) so cold setup across
/// multiple repositories does not stall a connection for `N * 200ms` serially.
const SETUP_WAIT_PASSIVE: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Hidden,
    Visible,
}

#[derive(Debug, Default)]
struct Pace {
    dirty: Option<Instant>,
    started: Option<Instant>,
}

impl Pace {
    fn event(&mut self, now: Instant) {
        self.dirty.get_or_insert(now);
    }
    fn due(&self, now: Instant) -> bool {
        let elapsed = self.started.map(|t| now.saturating_duration_since(t));
        if elapsed.is_some_and(|d| d < MIN_INTERVAL) {
            return false;
        }
        self.dirty
            .is_some_and(|t| now.saturating_duration_since(t) >= DEBOUNCE)
            || elapsed.is_some_and(|d| d >= SAFETY_INTERVAL)
    }
    fn start(&mut self, now: Instant) {
        self.dirty = None;
        self.started = Some(now);
    }
}

/// Shared one-shot slot for background `FSEvents` registration so `Hub::handle_locked`
/// can await up to `SETUP_WAIT` *outside* the global `Mutex<Hub>`.
struct SetupSlot {
    outcome: Mutex<Option<Result<ActiveWatcher, String>>>,
    ready: Condvar,
}

impl SetupSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(None),
            ready: Condvar::new(),
        })
    }

    fn complete(&self, res: Result<ActiveWatcher, String>) {
        let mut guard = crate::session::lock(&self.outcome);
        *guard = Some(res);
        self.ready.notify_all();
    }

    fn wait_ready(&self, wait: Duration) {
        if wait.is_zero() {
            return;
        }
        let deadline = Instant::now() + wait;
        let mut guard = crate::session::lock(&self.outcome);
        while guard.is_none() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            guard = self
                .ready
                .wait_timeout(guard, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn try_take(&self) -> Option<Result<ActiveWatcher, String>> {
        crate::session::lock(&self.outcome).take()
    }
}

/// A watcher for one worktree root (not a subdirectory). Retain it until the panel closes.
type PendingSidecar = Arc<Mutex<Option<(String, u64)>>>;
type ChangesRx = Receiver<Result<Changes, String>>;
type PreparedOutcome = (PreparedReply, Vec<ChangesRx>, Option<Arc<SetupSlot>>);

/// notify owns the platform `FSEvents` thread on macOS; all git work uses the shared queue.
#[must_use = "retain the watcher while observing worktree changes"]
pub struct Watch {
    q: Arc<GitQueue>,
    repo: PathBuf,
    metadata: Vec<PathBuf>,
    visible: bool,
    watcher: Option<ActiveWatcher>,
    setup: Option<Arc<SetupSlot>>,
    events: Receiver<()>,
    pace: Pace,
    cancel: Arc<AtomicBool>,
    pending: Option<ChangesRx>,
    pending_sidecar: Option<PendingSidecar>,
    latest: Option<Result<Arc<Changes>, String>>,
    latest_branch: Option<String>,
    latest_meta_stamp: Option<u64>,
}

const IGNORED_WORKTREE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".venv",
];

struct StatTask {
    id: u64,
    poller: StatPoller,
    tx: SyncSender<()>,
    next_due: Instant,
}

#[derive(Default)]
struct SharedStatState {
    next_id: u64,
    active_ids: BTreeSet<u64>,
    tasks: BTreeMap<u64, StatTask>,
    thread_spawned: bool,
    #[cfg(test)]
    thread_spawns: usize,
}

/// Process-global shared background timer thread that steps every active `StatPoller`
/// without spawning one idle OS thread per watched repository.
struct SharedStatScheduler {
    state: Mutex<SharedStatState>,
    changed: Condvar,
}

impl SharedStatScheduler {
    fn global() -> &'static Self {
        static SCHEDULER: OnceLock<SharedStatScheduler> = OnceLock::new();
        SCHEDULER.get_or_init(|| Self {
            state: Mutex::new(SharedStatState::default()),
            changed: Condvar::new(),
        })
    }

    fn register(&self, poller: StatPoller, tx: SyncSender<()>) -> StatTaskGuard {
        let mut state = crate::session::lock(&self.state);
        state.next_id = state.next_id.wrapping_add(1).max(1);
        let id = state.next_id;
        state.active_ids.insert(id);
        state.tasks.insert(
            id,
            StatTask {
                id,
                poller,
                tx,
                next_due: Instant::now() + FAST_POLL_INTERVAL,
            },
        );
        if !state.thread_spawned {
            state.thread_spawned = true;
            #[cfg(test)]
            {
                state.thread_spawns = state.thread_spawns.saturating_add(1);
            }
            let spawned = thread::Builder::new()
                .name("git-watch-stat".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    crate::alloc::mobile_thread().ok();
                    Self::global().run_loop();
                });
            if spawned.is_err() {
                state.thread_spawned = false;
                #[cfg(test)]
                {
                    state.thread_spawns = state.thread_spawns.saturating_sub(1);
                }
            }
        }
        self.changed.notify_one();
        StatTaskGuard { id }
    }

    fn unregister(&self, id: u64) {
        let mut state = crate::session::lock(&self.state);
        state.active_ids.remove(&id);
        state.tasks.remove(&id);
    }

    fn run_loop(&self) {
        loop {
            let task = {
                let mut state = crate::session::lock(&self.state);
                loop {
                    let Some((&earliest_id, earliest_due)) = state
                        .tasks
                        .iter()
                        .min_by_key(|(_, t)| t.next_due)
                        .map(|(id, t)| (id, t.next_due))
                    else {
                        state = self
                            .changed
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                        continue;
                    };
                    let now = Instant::now();
                    if earliest_due > now {
                        state = self
                            .changed
                            .wait_timeout(state, earliest_due - now)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                        continue;
                    }
                    if let Some(task) = state.tasks.remove(&earliest_id) {
                        break task;
                    }
                }
            };
            let mut task = task;
            let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                task.poller.step(Instant::now())
            }));
            match step {
                Ok(outcome) if outcome.changed() => {
                    task.tx.try_send(()).ok();
                }
                Ok(_) => {}
                Err(_) => {
                    tracing::error!("git-watch-stat poll panicked; isolated");
                }
            }
            task.next_due = Instant::now() + FAST_POLL_INTERVAL;
            let mut state = crate::session::lock(&self.state);
            if state.active_ids.contains(&task.id) {
                state.tasks.insert(task.id, task);
            }
        }
    }
}

struct StatTaskGuard {
    id: u64,
}

impl Drop for StatTaskGuard {
    fn drop(&mut self) {
        SharedStatScheduler::global().unregister(self.id);
    }
}

struct ActiveWatcher {
    _watcher: RecommendedWatcher,
    _stat_guard: StatTaskGuard,
    fallback_hits: Arc<AtomicU64>,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("visible", &self.visible)
            .field("pending", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}

impl Watch {
    pub fn new(q: Arc<GitQueue>, repo: PathBuf) -> Self {
        Self {
            q,
            repo,
            metadata: Vec::new(),
            visible: false,
            watcher: None,
            setup: None,
            events: mpsc::channel().1,
            pace: Pace::default(),
            cancel: Arc::new(AtomicBool::new(true)),
            pending: None,
            pending_sidecar: None,
            latest: None,
            latest_branch: None,
            latest_meta_stamp: None,
        }
    }

    /// Cancels watching without blocking on `HIDE_REAP_WAIT`; returns the pending query
    /// receiver so callers holding `Mutex<Hub>` can reap it after dropping the lock.
    fn hide_nonblocking(&mut self) -> Option<Receiver<Result<Changes, String>>> {
        self.visible = false;
        self.cancel.store(true, Ordering::Release);
        if let Some(slot) = self.setup.take()
            && let Some(Ok(watcher)) = slot.try_take()
        {
            stop_watcher_async(watcher);
        }
        if let Some(watcher) = self.watcher.take() {
            stop_watcher_async(watcher);
        }
        self.pending_sidecar = None;
        self.pace.dirty = None;
        self.pace.started = None;
        self.pending.take()
    }

    /// Start `FSEvents`, or stop it and synchronously cancel/reap outstanding git work.
    /// Revealing always refreshes, including edits made while hidden. The first query waits for
    /// `FSEvents` registration, so no edit falls between the snapshot and the watcher.
    pub fn set_visibility(&mut self, visibility: Visibility) -> Result<(), String> {
        if visibility == Visibility::Hidden {
            if let Some(rx) = self.hide_nonblocking() {
                rx.recv_timeout(HIDE_REAP_WAIT).ok();
            }
            return Ok(());
        }
        if self.visible {
            return Ok(());
        }
        let (repo, metadata) = resolve_repo_and_metadata(&self.repo)?;
        let slot = self.start_visible_prepared(repo, metadata)?;
        slot.wait_ready(SETUP_WAIT);
        self.finish_setup(Duration::ZERO)
    }

    /// Starts visibility using pre-resolved `(repo, metadata)` without performing any FS syscalls
    /// or waiting for `SETUP_WAIT` on the caller's lock.
    fn start_visible_prepared(
        &mut self,
        repo: PathBuf,
        metadata: Vec<PathBuf>,
    ) -> Result<Arc<SetupSlot>, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        let slot = SetupSlot::new();
        let setup_slot = Arc::clone(&slot);
        let watched_repo = repo.clone();
        let watched_meta = metadata.clone();
        thread::Builder::new()
            .name("git-watch-setup".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                crate::alloc::mobile_thread().ok();
                setup_slot.complete(register(tx, &watched_repo, watched_meta));
            })
            .map_err(|e| e.to_string())?;
        self.repo = repo;
        self.metadata = metadata;
        self.events = rx;
        self.visible = true;
        self.setup = Some(Arc::clone(&slot));
        self.cancel = Arc::new(AtomicBool::new(false));
        self.force_refresh();
        Ok(slot)
    }

    /// Installs the watcher once registration finishes. A failure hides the watch so the next
    /// reveal retries, matching a failed synchronous setup.
    fn finish_setup(&mut self, wait: Duration) -> Result<(), String> {
        let Some(slot) = self.setup.as_ref().map(Arc::clone) else {
            return Ok(());
        };
        if !wait.is_zero() {
            slot.wait_ready(wait);
        }
        let Some(result) = slot.try_take() else {
            return Ok(());
        };
        self.setup = None;
        match result {
            Ok(watcher) => {
                if self.visible {
                    self.watcher = Some(watcher);
                    Ok(())
                } else {
                    stop_watcher_async(watcher);
                    Ok(())
                }
            }
            Err(e) => {
                let _ = self.hide_nonblocking();
                Err(e)
            }
        }
    }

    /// Force an immediate refresh on the next `poll()`, bypassing `MIN_INTERVAL` cooldown.
    pub fn force_refresh(&mut self) {
        self.pace.started = None;
        self.pace.dirty = Some(
            Instant::now()
                .checked_sub(DEBOUNCE)
                .unwrap_or_else(Instant::now),
        );
    }

    /// Whether a git query is currently in flight or queued for debounce/cooldown.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.pending.is_some() || self.pace.dirty.is_some()
    }

    /// Nonblocking scheduler step. Returns true when `snapshot` has changed (including errors).
    /// Event bursts cannot postpone an update indefinitely: debounce starts at the first event.
    pub fn poll(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        if let Err(e) = self.finish_setup(Duration::ZERO) {
            self.latest = Some(Err(e));
            return true;
        }
        if self.setup.is_some() {
            return false;
        }
        let now = Instant::now();
        while self.events.try_recv().is_ok() {
            self.pace.event(now);
        }
        let mut changed = false;
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    let meta_info = self
                        .pending_sidecar
                        .take()
                        .and_then(|s| crate::session::lock(&s).take());
                    match result {
                        Ok(changes) => {
                            self.latest = Some(Ok(Arc::new(changes)));
                            if let Some((branch, stamp)) = meta_info {
                                self.latest_branch = Some(branch);
                                self.latest_meta_stamp = Some(stamp);
                            } else {
                                self.latest_branch = None;
                                self.latest_meta_stamp = None;
                            }
                        }
                        Err(e) => {
                            self.latest = Some(Err(e));
                            self.latest_branch = None;
                            self.latest_meta_stamp = None;
                        }
                    }
                    self.pending = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.latest = Some(Err("git queue disconnected".to_owned()));
                    self.latest_branch = None;
                    self.latest_meta_stamp = None;
                    self.pending_sidecar = None;
                    self.pending = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none() && self.pace.due(now) {
            self.pace.start(now);
            let sidecar = Arc::new(Mutex::new(None));
            self.pending_sidecar = Some(Arc::clone(&sidecar));
            self.pending = Some(changes::query_with_watch_meta(
                &self.q,
                self.repo.clone(),
                self.metadata.clone(),
                Arc::clone(&self.cancel),
                sidecar,
            ));
        }
        changed
    }

    /// Extracts the latest clean snapshot and its metadata stamp info if the watcher is active,
    /// settled (no pending events or in-flight query), and within `SAFETY_INTERVAL`.
    fn clean_snapshot_candidate(
        &mut self,
        now: Instant,
    ) -> Option<(Arc<Changes>, String, Vec<PathBuf>, u64)> {
        if !self.visible || self.watcher.is_none() || self.setup.is_some() {
            return None;
        }
        while self.events.try_recv().is_ok() {
            self.pace.event(now);
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    let meta_info = self
                        .pending_sidecar
                        .take()
                        .and_then(|s| crate::session::lock(&s).take());
                    match result {
                        Ok(changes) => {
                            self.latest = Some(Ok(Arc::new(changes)));
                            if let Some((branch, stamp)) = meta_info {
                                self.latest_branch = Some(branch);
                                self.latest_meta_stamp = Some(stamp);
                            } else {
                                self.latest_branch = None;
                                self.latest_meta_stamp = None;
                            }
                        }
                        Err(e) => {
                            self.latest = Some(Err(e));
                            self.latest_branch = None;
                            self.latest_meta_stamp = None;
                        }
                    }
                    self.pending = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.latest = Some(Err("git queue disconnected".to_owned()));
                    self.latest_branch = None;
                    self.latest_meta_stamp = None;
                    self.pending_sidecar = None;
                    self.pending = None;
                }
                Err(TryRecvError::Empty) => return None,
            }
        }
        if self.pending.is_some() || self.pace.dirty.is_some() {
            return None;
        }
        let started = self.pace.started?;
        if now.saturating_duration_since(started) >= SAFETY_INTERVAL {
            return None;
        }
        let Some(Ok(changes)) = &self.latest else {
            return None;
        };
        let branch = self.latest_branch.clone()?;
        let stamp = self.latest_meta_stamp?;
        Some((Arc::clone(changes), branch, self.metadata.clone(), stamp))
    }

    /// Arc keeps repeated UI reads from copying the bounded path list.
    pub fn snapshot(&self) -> Option<&Result<Arc<Changes>, String>> {
        self.latest.as_ref()
    }

    /// Count of slow worktree fallback hits that observed a change without any preceding
    /// `FSEvents` event in the same interval.
    #[must_use]
    pub fn fallback_hits(&self) -> u64 {
        self.watcher
            .as_ref()
            .map_or(0, |w| w.fallback_hits.load(Ordering::Relaxed))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.set_visibility(Visibility::Hidden).ok();
    }
}

const MAX_WATCHES: usize = 32;
const STALE_WATCH: Duration = Duration::from_secs(30);

fn stop_watcher_async(watcher: ActiveWatcher) {
    // Stopping the stream is another fseventsd round trip; drop inline only if spawn fails.
    thread::Builder::new()
        .name("git-watch-stop".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            drop(watcher);
        })
        .ok();
}

fn resolve_repo_and_metadata(raw: &Path) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let canonical = fs::canonicalize(raw).map_err(|e| e.to_string())?;
    let repo = canonical
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            "fatal: not a git repository (or any of the parent directories): .git".to_owned()
        })?;
    let metadata = metadata_dirs(&repo)?;
    Ok((repo, metadata))
}

struct PreparedRequest {
    raw_key: PathBuf,
    key: PathBuf,
    resolved: Option<Result<(PathBuf, Vec<PathBuf>), String>>,
}

fn prepare_request(req: &krill_proto::git::GitWatchRequest) -> PreparedRequest {
    use krill_proto::os::ffi::OsStrExt as _;
    let raw_key = PathBuf::from(std::ffi::OsStr::from_bytes(&req.repo));
    if !req.visible {
        let key = if raw_key.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            resolve_key(&raw_key)
        };
        return PreparedRequest {
            raw_key,
            key,
            resolved: None,
        };
    }
    let resolved = resolve_repo_and_metadata(&raw_key);
    let key = match &resolved {
        Ok((repo, _)) => repo.clone(),
        Err(_) => resolve_key(&raw_key),
    };
    PreparedRequest {
        raw_key,
        key,
        resolved: Some(resolved),
    }
}

struct HubEntry {
    watch: Watch,
    generation: u64,
    setup_error: Option<String>,
    last_seen: Instant,
    subscribers: std::collections::BTreeMap<String, Instant>,
}

/// OWE-585(MK-053): 데몬 제어 요청(`Request::GitWatch`)을 저장소별 [`Watch`]에 연결한다.
#[derive(Default)]
pub struct Hub {
    q: Option<Arc<GitQueue>>,
    entries: std::collections::BTreeMap<PathBuf, HubEntry>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

fn resolve_key(raw: &Path) -> PathBuf {
    let Ok(canonical) = fs::canonicalize(raw) else {
        return raw.to_path_buf();
    };
    canonical
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
        .unwrap_or(canonical)
}

impl Hub {
    #[must_use]
    pub fn with_queue(q: Arc<GitQueue>) -> Self {
        Self {
            q: Some(q),
            entries: std::collections::BTreeMap::new(),
        }
    }

    pub fn handle(
        &mut self,
        req: &krill_proto::git::GitWatchRequest,
    ) -> krill_proto::git::GitWatchReply {
        self.handle_for("", req)
    }

    pub fn handle_for(
        &mut self,
        subscriber: &str,
        req: &krill_proto::git::GitWatchRequest,
    ) -> krill_proto::git::GitWatchReply {
        let prepared = prepare_request(req);
        let (outcome, reap_rxs, wait_slot) = self.apply_prepared(subscriber, req, prepared);
        if let Some(slot) = wait_slot {
            slot.wait_ready(SETUP_WAIT);
            let reply = self.finish_visible_after_wait(req, &outcome.key, outcome.was_hidden);
            for rx in reap_rxs {
                rx.recv_timeout(HIDE_REAP_WAIT).ok();
            }
            return reply;
        }
        for rx in reap_rxs {
            rx.recv_timeout(HIDE_REAP_WAIT).ok();
        }
        outcome.reply
    }

    /// Runs all blocking FS syscalls (`resolve_key`, `metadata_dirs`) and `SETUP_WAIT`/`HIDE_REAP_WAIT`
    /// completely OUTSIDE the global `Mutex<Hub>` so one slow repository cannot stall concurrent
    /// `GitWatch` or `cached_if_clean` callers on healthy repositories.
    pub fn handle_locked(
        hub: &Mutex<Self>,
        subscriber: &str,
        req: &krill_proto::git::GitWatchRequest,
    ) -> krill_proto::git::GitWatchReply {
        let prepared = prepare_request(req);
        let (outcome, reap_rxs, wait_slot) = {
            let mut guard = crate::session::lock(hub);
            guard.apply_prepared(subscriber, req, prepared)
        };
        if let Some(slot) = wait_slot {
            let wait = if req.force {
                SETUP_WAIT
            } else {
                SETUP_WAIT_PASSIVE
            };
            slot.wait_ready(wait);
            let reply = {
                let mut guard = crate::session::lock(hub);
                guard.finish_visible_after_wait(req, &outcome.key, outcome.was_hidden)
            };
            for rx in reap_rxs {
                rx.recv_timeout(HIDE_REAP_WAIT).ok();
            }
            return reply;
        }
        for rx in reap_rxs {
            rx.recv_timeout(HIDE_REAP_WAIT).ok();
        }
        outcome.reply
    }

    /// Reuses an active FS-watcher snapshot when `dirty == false` and the git metadata stamp is
    /// unchanged. Performs `resolve_key` and `fast_metadata_stamp` completely OUTSIDE `Mutex<Hub>`.
    pub fn cached_if_clean(hub: &Mutex<Self>, raw_root: &Path) -> Option<(Arc<Changes>, String)> {
        let key = resolve_key(raw_root);
        let now = Instant::now();
        let (changes, branch, metadata, expected_stamp) = {
            let mut guard = crate::session::lock(hub);
            let entry = guard.entries.get_mut(&key)?;
            entry.watch.clean_snapshot_candidate(now)?
        };
        if fast_metadata_stamp(&metadata) != expected_stamp {
            if let Some(entry) = crate::session::lock(hub).entries.get_mut(&key) {
                entry.watch.pace.event(Instant::now());
            }
            return None;
        }
        Some((changes, branch))
    }

    fn apply_prepared(
        &mut self,
        subscriber: &str,
        req: &krill_proto::git::GitWatchRequest,
        prepared: PreparedRequest,
    ) -> PreparedOutcome {
        use krill_proto::git::GitWatchReply;
        let now = Instant::now();
        let mut reap_rxs = Vec::new();
        if !req.visible {
            if prepared.raw_key.as_os_str().is_empty() {
                for entry in self.entries.values_mut() {
                    entry.subscribers.remove(subscriber);
                    entry
                        .subscribers
                        .retain(|_, seen| now.saturating_duration_since(*seen) <= STALE_WATCH);
                    if entry.subscribers.is_empty()
                        && let Some(rx) = entry.watch.hide_nonblocking()
                    {
                        reap_rxs.push(rx);
                    }
                }
            } else {
                for k in [prepared.raw_key, prepared.key] {
                    if let Some(entry) = self.entries.get_mut(&k) {
                        entry.subscribers.remove(subscriber);
                        entry
                            .subscribers
                            .retain(|_, seen| now.saturating_duration_since(*seen) <= STALE_WATCH);
                        if entry.subscribers.is_empty()
                            && let Some(rx) = entry.watch.hide_nonblocking()
                        {
                            reap_rxs.push(rx);
                        }
                    }
                }
            }
            return (
                PreparedReply {
                    key: PathBuf::new(),
                    was_hidden: false,
                    reply: GitWatchReply::Hidden,
                },
                reap_rxs,
                None,
            );
        }
        let key = prepared.key;
        for (k, entry) in &mut self.entries {
            entry
                .subscribers
                .retain(|_, seen| now.saturating_duration_since(*seen) <= STALE_WATCH);
            if *k != key
                && entry.subscribers.is_empty()
                && now.saturating_duration_since(entry.last_seen) > STALE_WATCH
                && let Some(rx) = entry.watch.hide_nonblocking()
            {
                reap_rxs.push(rx);
            }
        }
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_WATCHES
                && let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| (e.subscribers.len(), e.last_seen))
                    .map(|(k, _)| k.clone())
                && let Some(mut evicted) = self.entries.remove(&oldest)
                && let Some(rx) = evicted.watch.hide_nonblocking()
            {
                reap_rxs.push(rx);
            }
            let queue = match &self.q {
                Some(q) => Ok(Arc::clone(q)),
                None => super::queue().map(Arc::clone),
            };
            let watch = match queue {
                Ok(q) => Watch::new(q, key.clone()),
                Err(e) => {
                    return (
                        PreparedReply {
                            key,
                            was_hidden: false,
                            reply: GitWatchReply::Failed {
                                generation: 1,
                                error: e,
                            },
                        },
                        reap_rxs,
                        None,
                    );
                }
            };
            self.entries.insert(
                key.clone(),
                HubEntry {
                    watch,
                    generation: 0,
                    setup_error: None,
                    last_seen: now,
                    subscribers: std::collections::BTreeMap::new(),
                },
            );
        }
        let Some(entry) = self.entries.get_mut(&key) else {
            return (
                PreparedReply {
                    key,
                    was_hidden: false,
                    reply: GitWatchReply::Hidden,
                },
                reap_rxs,
                None,
            );
        };
        entry.last_seen = now;
        entry.subscribers.insert(subscriber.to_owned(), now);
        let was_hidden = !entry.watch.visible;
        if was_hidden {
            let setup_res = match prepared.resolved {
                Some(Ok((repo, metadata))) => entry.watch.start_visible_prepared(repo, metadata),
                Some(Err(e)) => Err(e),
                None => Err("missing watch metadata".to_owned()),
            };
            match setup_res {
                Ok(slot) => {
                    return (
                        PreparedReply {
                            key,
                            was_hidden: true,
                            reply: GitWatchReply::Unchanged { pending: true },
                        },
                        reap_rxs,
                        Some(slot),
                    );
                }
                Err(e) => {
                    if entry.setup_error.as_deref() != Some(e.as_str()) {
                        entry.generation = entry.generation.wrapping_add(1).max(1);
                        entry.setup_error = Some(e.clone());
                    }
                    let reply = if req.since < entry.generation || req.force {
                        GitWatchReply::Failed {
                            generation: entry.generation,
                            error: e,
                        }
                    } else {
                        GitWatchReply::Unchanged { pending: false }
                    };
                    return (
                        PreparedReply {
                            key,
                            was_hidden: true,
                            reply,
                        },
                        reap_rxs,
                        None,
                    );
                }
            }
        }
        let reply = self.poll_visible_entry(req, &key, false);
        (
            PreparedReply {
                key,
                was_hidden: false,
                reply,
            },
            reap_rxs,
            None,
        )
    }

    fn finish_visible_after_wait(
        &mut self,
        req: &krill_proto::git::GitWatchRequest,
        key: &Path,
        was_hidden: bool,
    ) -> krill_proto::git::GitWatchReply {
        use krill_proto::git::GitWatchReply;
        let Some(entry) = self.entries.get_mut(key) else {
            return GitWatchReply::Hidden;
        };
        if let Err(e) = entry.watch.finish_setup(Duration::ZERO) {
            if entry.setup_error.as_deref() != Some(e.as_str()) {
                entry.generation = entry.generation.wrapping_add(1).max(1);
                entry.setup_error = Some(e.clone());
            }
            return if req.since < entry.generation || req.force {
                GitWatchReply::Failed {
                    generation: entry.generation,
                    error: e,
                }
            } else {
                GitWatchReply::Unchanged { pending: false }
            };
        }
        self.poll_visible_entry(req, key, was_hidden)
    }

    fn poll_visible_entry(
        &mut self,
        req: &krill_proto::git::GitWatchRequest,
        key: &Path,
        was_hidden: bool,
    ) -> krill_proto::git::GitWatchReply {
        use krill_proto::git::GitWatchReply;
        let Some(entry) = self.entries.get_mut(key) else {
            return GitWatchReply::Hidden;
        };
        entry.setup_error = None;
        if req.force && !was_hidden {
            entry.watch.force_refresh();
        }
        let changed = entry.watch.poll();
        if changed {
            entry.generation = entry.generation.wrapping_add(1).max(1);
        }
        let fresh = changed || (!req.force && !was_hidden && req.since < entry.generation);
        if fresh {
            match entry.watch.snapshot() {
                Some(Ok(changes)) => GitWatchReply::Changed {
                    generation: entry.generation,
                    changes: (**changes).clone(),
                },
                Some(Err(e)) => GitWatchReply::Failed {
                    generation: entry.generation,
                    error: e.clone(),
                },
                None => GitWatchReply::Unchanged {
                    pending: entry.watch.is_pending(),
                },
            }
        } else {
            GitWatchReply::Unchanged {
                pending: entry.watch.is_pending(),
            }
        }
    }
}

struct PreparedReply {
    key: PathBuf,
    was_hidden: bool,
    reply: krill_proto::git::GitWatchReply,
}

// Runs off the request path: fseventsd round trips can stall for seconds.
fn register(
    tx: SyncSender<()>,
    repo: &Path,
    metadata: Vec<PathBuf>,
) -> Result<ActiveWatcher, String> {
    let roots = metadata.clone();
    let watched_repo = repo.to_path_buf();
    let notify_tx = tx.clone();
    let fsevents_seq = Arc::new(AtomicU64::new(0));
    let notify_seq = Arc::clone(&fsevents_seq);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let (is_relevant, is_worktree) = match event {
            Ok(e) => {
                if e.need_rescan() {
                    (true, true)
                } else {
                    let wt = e
                        .paths
                        .iter()
                        .any(|path| relevant_worktree_path(path, &watched_repo));
                    let rel = wt
                        || e.paths
                            .iter()
                            .any(|path| relevant(path, &watched_repo, &roots));
                    (rel, wt)
                }
            }
            Err(_) => (true, true),
        };
        // Only count FSEvents targeting this worktree's scanned tree (or rescan/error) so
        // unrelated commondir/other-worktree events cannot mask slow worktree fallback misses.
        if is_worktree {
            notify_seq.fetch_add(1, Ordering::Release);
        }
        if is_relevant {
            notify_tx.try_send(()).ok();
        }
    })
    .map_err(|e| e.to_string())?;
    // On macOS every `watch()` restarts the stream (stop, purge, start); add all roots, start once.
    let mut paths = watcher.paths_mut();
    paths
        .add(repo, RecursiveMode::Recursive)
        .map_err(|e| e.to_string())?;
    for root in &metadata {
        paths
            .add(root, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;
        for (leaf, mode) in [
            ("logs", RecursiveMode::NonRecursive),
            ("worktrees", RecursiveMode::Recursive),
        ] {
            let path = root.join(leaf);
            if path.is_dir() {
                paths.add(&path, mode).map_err(|e| e.to_string())?;
            }
        }
    }
    paths.commit().map_err(|e| e.to_string())?;
    let fallback_hits = Arc::new(AtomicU64::new(0));
    let state = StatPoller::new_deferred(
        repo.to_path_buf(),
        metadata,
        fsevents_seq,
        Arc::clone(&fallback_hits),
        Instant::now(),
    );
    let stat_guard = SharedStatScheduler::global().register(state, tx);
    Ok(ActiveWatcher {
        _watcher: watcher,
        _stat_guard: stat_guard,
        fallback_hits,
    })
}

// Resolve .git and commondir using files rather than starting git during watcher setup.
fn metadata_dirs(repo: &Path) -> Result<Vec<PathBuf>, String> {
    let dot = repo.join(".git");
    let git = if dot.is_dir() {
        dot
    } else {
        let text = fs::read(&dot).map_err(|e| e.to_string())?;
        let path = text.strip_prefix(b"gitdir: ").ok_or("invalid .git file")?;
        repo.join(path_from_line(path))
    };
    let git = fs::canonicalize(git).map_err(|e| e.to_string())?;
    let mut dirs = vec![git.clone()];
    match fs::read(git.join("commondir")) {
        Ok(bytes) => {
            let common =
                fs::canonicalize(git.join(path_from_line(&bytes))).map_err(|e| e.to_string())?;
            if common != git {
                dirs.push(common);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    Ok(dirs)
}

fn path_from_line(bytes: &[u8]) -> &Path {
    use krill_proto::os::ffi::OsStrExt as _;
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    Path::new(std::ffi::OsStr::from_bytes(bytes))
}

fn relevant_worktree_path(path: &Path, repo: &Path) -> bool {
    path.strip_prefix(repo).is_ok_and(|p| {
        !p.components()
            .any(|c| IGNORED_WORKTREE_DIRS.iter().any(|s| c.as_os_str() == *s))
    })
}

fn relevant(path: &Path, repo: &Path, metadata: &[PathBuf]) -> bool {
    if metadata.iter().any(|root| {
        path.strip_prefix(root).is_ok_and(|p| {
            p.as_os_str().is_empty()
                || p.components().next().is_some_and(|c| {
                    [
                        "HEAD",
                        "index",
                        "packed-refs",
                        "config",
                        "logs",
                        "worktrees",
                        "refs",
                    ]
                    .iter()
                    .any(|s| c.as_os_str() == *s)
                })
        })
    }) {
        return true;
    }
    relevant_worktree_path(path, repo)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(all(test, unix))]
mod crlf_tests {
    use super::*;

    #[test]
    fn metadata_dirs_resolves_crlf_dot_git_and_commondir() {
        let root =
            std::env::temp_dir().join(format!("krill-git-watch-crlf-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let common = root.join("main-git");
        let wt_git = common.join("worktrees").join("feature");
        let wt_repo = root.join("feature-wt");
        fs::create_dir_all(&wt_git).unwrap();
        fs::create_dir_all(&wt_repo).unwrap();
        fs::write(
            wt_repo.join(".git"),
            format!("gitdir: {}\r\n", wt_git.display()),
        )
        .unwrap();
        fs::write(wt_git.join("commondir"), "../..\r\n").unwrap();

        let resolved = metadata_dirs(&wt_repo).unwrap();
        assert_eq!(
            resolved,
            vec![
                fs::canonicalize(&wt_git).unwrap(),
                fs::canonicalize(&common).unwrap(),
            ]
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cached_if_clean_reuses_snapshot_until_git_metadata_changes() {
        use krill_proto::git::{GitWatchReply, GitWatchRequest};
        use krill_proto::os::ffi::OsStrExt as _;
        use std::process::Command;

        let root = std::env::temp_dir().join(format!(
            "krill-git-watch-clean-cache-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        fs::write(root.join("tracked.txt"), "hello\n").unwrap();
        git(&["add", "tracked.txt"]);
        git(&["commit", "-qm", "init"]);
        fs::write(root.join("tracked.txt"), "hello\nworld\n").unwrap();

        let hub = Mutex::new(Hub::default());
        assert!(
            Hub::cached_if_clean(&hub, &root).is_none(),
            "inactive watch must not return a cached snapshot"
        );

        let req = GitWatchRequest {
            repo: root.as_os_str().as_bytes().to_vec(),
            visible: true,
            since: 0,
            force: false,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut saw_changed = false;
        let (changes, branch) = loop {
            if let GitWatchReply::Changed { .. } =
                Hub::handle_locked(&hub, "krill-app-sidebar", &req)
            {
                saw_changed = true;
            }
            // Wait until the initial snapshot completes and any delayed pre-watch
            // FSEvents notifications from repo setup settle cleanly.
            if saw_changed
                && let Some((first_changes, first_branch)) = Hub::cached_if_clean(&hub, &root)
                && let Some((second_changes, second_branch)) = Hub::cached_if_clean(&hub, &root)
            {
                assert!(
                    Arc::ptr_eq(&first_changes, &second_changes),
                    "repeated clean cache reads must reuse the same snapshot Arc"
                );
                assert_eq!(first_branch, second_branch);
                break (first_changes, first_branch);
            }
            assert!(
                Instant::now() < deadline,
                "clean active watch did not settle to return cached snapshot without spawning git"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(branch, "main");
        assert_eq!(changes.files.len(), 1);
        assert_eq!(changes.files[0].path, b"tracked.txt");

        // Staging updates `.git/index` -> fast_metadata_stamp changes -> cached_if_clean invalidates immediately.
        git(&["add", "tracked.txt"]);
        assert!(
            Hub::cached_if_clean(&hub, &root).is_none(),
            "git index change must immediately invalidate cached_if_clean"
        );

        Hub::handle_locked(
            &hub,
            "krill-app-sidebar",
            &GitWatchRequest {
                visible: false,
                ..req
            },
        );
        fs::remove_dir_all(&root).ok();
    }
}
