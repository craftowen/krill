//! Visibility-controlled `FSEvents` backend API for MK-053. The owner calls `poll` at least every
//! 100ms while visible, and reads `snapshot` when it returns true. No UI integration lives here.
//! Hidden is the initial state: no watcher, polling, or git children. Hiding cancels and reaps
//! pending work before returning. Filesystem notifications use one bounded wake slot.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::git::Changes;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

use super::{GitQueue, changes};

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

/// A watcher for one worktree root (not a subdirectory). Retain it until the panel closes.
/// notify owns the platform `FSEvents` thread on macOS; all git work uses the shared queue.
#[must_use = "retain the watcher while observing worktree changes"]
pub struct Watch {
    q: Arc<GitQueue>,
    repo: PathBuf,
    visible: bool,
    watcher: Option<ActiveWatcher>,
    setup: Option<Receiver<Result<ActiveWatcher, String>>>,
    events: Receiver<()>,
    pace: Pace,
    cancel: Arc<AtomicBool>,
    pending: Option<Receiver<Result<Changes, String>>>,
    latest: Option<Result<Arc<Changes>, String>>,
}

const FAST_POLL_INTERVAL: Duration = Duration::from_millis(400);
const SLOW_POLL_INTERVAL: Duration = Duration::from_secs(3);
const FALLBACK_GRACE_WINDOW: Duration = FAST_POLL_INTERVAL;
const FALLBACK_LOG_COOLDOWN: Duration = Duration::from_secs(60);
const STAT_ENTRY_BUDGET: usize = 1024;
const STAT_MAX_DEPTH: usize = 8;
const IGNORED_WORKTREE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".venv",
];

/// Fixed git metadata files stat'd on every fast (400ms) poll per metadata root.
/// Covers commit (`logs/HEAD`, `index`, plus the cached current branch loose ref),
/// stage (`index`), checkout/branch switch (`HEAD`, `index`, `logs/HEAD`),
/// stash (`refs/stash`, `logs/refs/stash`), fetch (`FETCH_HEAD`, `packed-refs`),
/// reset/merge/amend (`ORIG_HEAD`, `MERGE_HEAD`), and config changes (`config`).
const FAST_METADATA_FILES: &[&str] = &[
    "HEAD",
    "index",
    "packed-refs",
    "config",
    "logs/HEAD",
    "FETCH_HEAD",
    "ORIG_HEAD",
    "MERGE_HEAD",
    "refs/stash",
    "logs/refs/stash",
];

#[cfg(all(test, unix))]
const FAST_MAX_STATS_PER_ROOT: usize = FAST_METADATA_FILES.len() + 1;

struct ActiveWatcher {
    _watcher: RecommendedWatcher,
    stop: Arc<AtomicBool>,
    poller: Option<thread::JoinHandle<()>>,
    fallback_hits: Arc<AtomicU64>,
}

impl Drop for ActiveWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.poller.take() {
            handle.thread().unpark();
        }
    }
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
            visible: false,
            watcher: None,
            setup: None,
            events: mpsc::channel().1,
            pace: Pace::default(),
            cancel: Arc::new(AtomicBool::new(true)),
            pending: None,
            latest: None,
        }
    }

    /// Start `FSEvents`, or stop it and synchronously cancel/reap outstanding git work.
    /// Revealing always refreshes, including edits made while hidden. The first query waits for
    /// `FSEvents` registration, so no edit falls between the snapshot and the watcher.
    pub fn set_visibility(&mut self, visibility: Visibility) -> Result<(), String> {
        if visibility == Visibility::Hidden {
            self.visible = false;
            self.cancel.store(true, Ordering::Release);
            self.setup = None;
            if let Some(watcher) = self.watcher.take() {
                // Stopping the stream is another fseventsd round trip; drop inline only if spawn fails.
                thread::Builder::new()
                    .name("git-watch-stop".into())
                    .spawn(move || drop(watcher))
                    .ok();
            }
            if let Some(rx) = self.pending.take() {
                rx.recv_timeout(HIDE_REAP_WAIT).ok();
            }
            self.pace.dirty = None;
            self.pace.started = None;
            return Ok(());
        }
        if self.visible {
            return Ok(());
        }
        let canonical = fs::canonicalize(&self.repo).map_err(|e| e.to_string())?;
        let repo = canonical
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                "fatal: not a git repository (or any of the parent directories): .git".to_owned()
            })?;
        let metadata = metadata_dirs(&repo)?;
        let (tx, rx) = mpsc::sync_channel(1);
        let (setup_tx, setup_rx) = mpsc::channel();
        let watched_repo = repo.clone();
        thread::Builder::new()
            .name("git-watch-setup".into())
            .spawn(move || {
                setup_tx.send(register(tx, &watched_repo, metadata)).ok();
            })
            .map_err(|e| e.to_string())?;
        self.repo = repo;
        self.events = rx;
        self.visible = true;
        self.setup = Some(setup_rx);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.force_refresh();
        self.finish_setup(SETUP_WAIT)
    }

    /// Installs the watcher once registration finishes. A failure hides the watch so the next
    /// reveal retries, matching a failed synchronous setup.
    fn finish_setup(&mut self, wait: Duration) -> Result<(), String> {
        let Some(rx) = &self.setup else {
            return Ok(());
        };
        let result = match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => return Ok(()),
            Err(RecvTimeoutError::Disconnected) => Err("FSEvents setup thread exited".to_owned()),
        };
        self.setup = None;
        match result {
            Ok(watcher) => {
                self.watcher = Some(watcher);
                Ok(())
            }
            Err(e) => {
                self.set_visibility(Visibility::Hidden).ok();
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
                    self.latest = Some(result.map(Arc::new));
                    self.pending = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.latest = Some(Err("git queue disconnected".to_owned()));
                    self.pending = None;
                    changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none() && self.pace.due(now) {
            self.pace.start(now);
            self.pending = Some(changes::query(
                &self.q,
                self.repo.clone(),
                Arc::clone(&self.cancel),
            ));
        }
        changed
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

const MAX_WATCHES: usize = 16;
const STALE_WATCH: Duration = Duration::from_secs(5);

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
        use krill_proto::git::GitWatchReply;
        use krill_proto::os::ffi::OsStrExt as _;
        let now = Instant::now();
        let raw_key = PathBuf::from(std::ffi::OsStr::from_bytes(&req.repo));
        if !req.visible {
            if raw_key.as_os_str().is_empty() {
                for entry in self.entries.values_mut() {
                    entry.subscribers.remove(subscriber);
                    entry
                        .subscribers
                        .retain(|_, seen| now.saturating_duration_since(*seen) <= STALE_WATCH);
                    if entry.subscribers.is_empty() {
                        entry.watch.set_visibility(Visibility::Hidden).ok();
                    }
                }
            } else {
                let key = resolve_key(&raw_key);
                for k in [raw_key, key] {
                    if let Some(entry) = self.entries.get_mut(&k) {
                        entry.subscribers.remove(subscriber);
                        entry
                            .subscribers
                            .retain(|_, seen| now.saturating_duration_since(*seen) <= STALE_WATCH);
                        if entry.subscribers.is_empty() {
                            entry.watch.set_visibility(Visibility::Hidden).ok();
                        }
                    }
                }
            }
            return GitWatchReply::Hidden;
        }
        let key = resolve_key(&raw_key);
        for (k, entry) in &mut self.entries {
            entry
                .subscribers
                .retain(|_, seen| now.saturating_duration_since(*seen) <= STALE_WATCH);
            if *k != key
                && entry.subscribers.is_empty()
                && now.saturating_duration_since(entry.last_seen) > STALE_WATCH
            {
                entry.watch.set_visibility(Visibility::Hidden).ok();
            }
        }
        if !self.entries.contains_key(&key) {
            if self.entries.len() >= MAX_WATCHES
                && let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| (e.subscribers.len(), e.last_seen))
                    .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
            let queue = match &self.q {
                Some(q) => Ok(Arc::clone(q)),
                None => super::queue().map(Arc::clone),
            };
            let watch = match queue {
                Ok(q) => Watch::new(q, key.clone()),
                Err(e) => {
                    return GitWatchReply::Failed {
                        generation: 1,
                        error: e,
                    };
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
            return GitWatchReply::Hidden;
        };
        entry.last_seen = now;
        entry.subscribers.insert(subscriber.to_owned(), now);
        let was_hidden = !entry.watch.visible;
        if let Err(e) = entry.watch.set_visibility(Visibility::Visible) {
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
    let stop = Arc::new(AtomicBool::new(false));
    let poller_stop = Arc::clone(&stop);
    let fallback_hits = Arc::new(AtomicU64::new(0));
    let mut state = StatPoller::new(
        repo.to_path_buf(),
        metadata,
        fsevents_seq,
        Arc::clone(&fallback_hits),
        Instant::now(),
    );
    let poller = thread::Builder::new()
        .name("git-watch-stat".into())
        .spawn(move || {
            crate::alloc::mobile_thread().ok();
            while !poller_stop.load(Ordering::Acquire) {
                thread::park_timeout(FAST_POLL_INTERVAL);
                if poller_stop.load(Ordering::Acquire) {
                    break;
                }
                if state.step(Instant::now()).changed() {
                    tx.try_send(()).ok();
                }
            }
        })
        .ok();
    Ok(ActiveWatcher {
        _watcher: watcher,
        stop,
        poller,
        fallback_hits,
    })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct StatCounts {
    stats: usize,
    read_dirs: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SlowOutcome {
    #[default]
    Skipped,
    Unchanged,
    ChangedWithFsevents,
    PendingFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingFallback {
    detected_at: Instant,
    baseline_seq: u64,
    counts: StatCounts,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PollStep {
    fast_changed: bool,
    slow: SlowOutcome,
    #[cfg(all(test, unix))]
    fallback_confirmed: bool,
    #[cfg(all(test, unix))]
    counts: StatCounts,
}

impl PollStep {
    fn changed(self) -> bool {
        self.fast_changed
            || matches!(
                self.slow,
                SlowOutcome::ChangedWithFsevents | SlowOutcome::PendingFallback
            )
    }
}

#[derive(Debug, Default)]
struct HeadRefCache {
    head_hash: Option<u64>,
    target: Option<PathBuf>,
}

impl HeadRefCache {
    fn resolve(&mut self, head_path: &Path, head_hash: Option<u64>) -> Option<&Path> {
        if head_hash != self.head_hash {
            self.head_hash = head_hash;
            self.target = head_hash.and_then(|_| read_symbolic_head_ref(head_path));
        }
        self.target.as_deref()
    }
}

struct StatPoller {
    repo: PathBuf,
    metadata: Vec<PathBuf>,
    head_cache: HeadRefCache,
    prev_fast: u64,
    prev_slow: u64,
    last_slow: Instant,
    last_slow_fsevents_seq: u64,
    pending_fallback: Option<PendingFallback>,
    last_fallback_log: Option<Instant>,
    fsevents_seq: Arc<AtomicU64>,
    fallback_hits: Arc<AtomicU64>,
}

impl StatPoller {
    fn new(
        repo: PathBuf,
        metadata: Vec<PathBuf>,
        fsevents_seq: Arc<AtomicU64>,
        fallback_hits: Arc<AtomicU64>,
        now: Instant,
    ) -> Self {
        Self::new_with_worktree(
            repo,
            metadata,
            fsevents_seq,
            fallback_hits,
            now,
            worktree_fingerprint,
        )
    }

    fn new_with_worktree(
        repo: PathBuf,
        metadata: Vec<PathBuf>,
        fsevents_seq: Arc<AtomicU64>,
        fallback_hits: Arc<AtomicU64>,
        now: Instant,
        scan_worktree: impl FnOnce(&Path, &mut StatCounts) -> u64,
    ) -> Self {
        let mut head_cache = HeadRefCache::default();
        let mut counts = StatCounts::default();
        // Capture the FSEvents watermark BEFORE walking the worktree so events arriving
        // mid-scan are not consumed as already covered by the initial baseline.
        let last_slow_fsevents_seq = fsevents_seq.load(Ordering::Acquire);
        // Hash fixed git metadata before the worktree walk so large worktrees cannot starve
        // metadata detection out of the entry budget.
        let prev_fast = fast_fingerprint(&metadata, &mut head_cache, &mut counts);
        let prev_slow = scan_worktree(&repo, &mut counts);
        Self {
            repo,
            metadata,
            head_cache,
            prev_fast,
            prev_slow,
            last_slow: now,
            last_slow_fsevents_seq,
            pending_fallback: None,
            last_fallback_log: None,
            fsevents_seq,
            fallback_hits,
        }
    }

    fn step(&mut self, now: Instant) -> PollStep {
        self.step_with_worktree(now, worktree_fingerprint)
    }

    fn step_with_worktree(
        &mut self,
        now: Instant,
        scan_worktree: impl FnOnce(&Path, &mut StatCounts) -> u64,
    ) -> PollStep {
        let mut fallback_confirmed = false;
        if let Some(pending) = self.pending_fallback {
            let cur_fs_seq = self.fsevents_seq.load(Ordering::Acquire);
            if cur_fs_seq != pending.baseline_seq {
                // FSEvents arrived within the grace window: cancel the pending fallback hit and
                // advance the watermark so this late event cannot mask a genuine miss next cycle.
                self.pending_fallback = None;
                self.last_slow_fsevents_seq = cur_fs_seq;
            } else if now.saturating_duration_since(pending.detected_at) >= FALLBACK_GRACE_WINDOW {
                self.pending_fallback = None;
                fallback_confirmed = true;
                self.record_fallback_hit(now, pending.counts);
            }
        }

        let mut counts = StatCounts::default();
        let next_fast = fast_fingerprint(&self.metadata, &mut self.head_cache, &mut counts);
        let fast_changed = next_fast != self.prev_fast;
        if fast_changed {
            self.prev_fast = next_fast;
        }

        let slow = if now.saturating_duration_since(self.last_slow) >= SLOW_POLL_INTERVAL {
            self.last_slow = now;
            // Read the FSEvents watermark BEFORE scanning the worktree so mid-scan FSEvents
            // are never consumed by an earlier snapshot of a visited file.
            let seq_before = self.fsevents_seq.load(Ordering::Acquire);
            let next_slow = scan_worktree(&self.repo, &mut counts);
            let seq_after = self.fsevents_seq.load(Ordering::Acquire);
            if next_slow == self.prev_slow {
                self.last_slow_fsevents_seq = seq_before;
                SlowOutcome::Unchanged
            } else {
                self.prev_slow = next_slow;
                if seq_after == self.last_slow_fsevents_seq {
                    // Wake immediately via PollStep::changed(), but defer counting/logging the
                    // fallback hit across FALLBACK_GRACE_WINDOW so async FSEvents delivery lag
                    // does not create false positives.
                    self.pending_fallback = Some(PendingFallback {
                        detected_at: now,
                        baseline_seq: seq_after,
                        counts,
                    });
                    SlowOutcome::PendingFallback
                } else {
                    // Advance only to `seq_before` when pre-scan FSEvents already explain the
                    // change, preserving mid-scan events for the next slow scan; if the event
                    // arrived during the scan itself, advance to `seq_after` so it does not leak.
                    self.last_slow_fsevents_seq = if seq_before == self.last_slow_fsevents_seq {
                        seq_after
                    } else {
                        seq_before
                    };
                    SlowOutcome::ChangedWithFsevents
                }
            }
        } else {
            SlowOutcome::Skipped
        };

        let _ = fallback_confirmed;
        PollStep {
            fast_changed,
            slow,
            #[cfg(all(test, unix))]
            fallback_confirmed,
            #[cfg(all(test, unix))]
            counts,
        }
    }

    fn record_fallback_hit(&mut self, now: Instant, counts: StatCounts) {
        let hits = self.fallback_hits.fetch_add(1, Ordering::Relaxed) + 1;
        let should_log = self
            .last_fallback_log
            .is_none_or(|t| now.saturating_duration_since(t) >= FALLBACK_LOG_COOLDOWN);
        if should_log {
            self.last_fallback_log = Some(now);
            tracing::debug!(
                fallback_hits = hits,
                stats = counts.stats,
                read_dirs = counts.read_dirs,
                "git watch slow poller detected worktree change without fsevents"
            );
        }
    }
}

fn fast_fingerprint(
    metadata: &[PathBuf],
    head_cache: &mut HeadRefCache,
    counts: &mut StatCounts,
) -> u64 {
    let mut acc = 0_u64;
    let mut primary_head_hash = None;
    for (idx, root) in metadata.iter().enumerate() {
        for leaf in FAST_METADATA_FILES {
            let path = root.join(leaf);
            counts.stats += 1;
            if let Ok(meta) = fs::symlink_metadata(&path) {
                let entry_hash = hash_entry(&path, &meta);
                if idx == 0 && *leaf == "HEAD" {
                    primary_head_hash = Some(entry_hash);
                }
                acc = acc.wrapping_add(entry_hash);
            }
        }
    }
    // Stat the current branch's loose ref in the commondir (last root, matching gitdir for a
    // normal repository and shared `.git` for a linked worktree).
    if let (Some(gitdir), Some(commondir)) = (metadata.first(), metadata.last()) {
        let head_path = gitdir.join("HEAD");
        if let Some(ref_rel) = head_cache.resolve(&head_path, primary_head_hash) {
            let ref_path = commondir.join(ref_rel);
            counts.stats += 1;
            if let Ok(meta) = fs::symlink_metadata(&ref_path) {
                acc = acc.wrapping_add(hash_entry(&ref_path, &meta));
            }
        }
    }
    acc
}

fn read_symbolic_head_ref(head_path: &Path) -> Option<PathBuf> {
    let bytes = fs::read(head_path).ok()?;
    let rest = bytes.strip_prefix(b"ref:")?.trim_ascii();
    if rest.is_empty() {
        return None;
    }
    let rel = path_from_line(rest);
    let mut clean = PathBuf::new();
    for component in rel.components() {
        match component {
            std::path::Component::Normal(part) => clean.push(part),
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

fn worktree_fingerprint(repo: &Path, counts: &mut StatCounts) -> u64 {
    let mut budget = STAT_ENTRY_BUDGET;
    let mut acc = 0_u64;
    visit_dir(repo, 0, &mut budget, &mut acc, counts);
    acc
}

fn visit_dir(dir: &Path, depth: usize, budget: &mut usize, acc: &mut u64, counts: &mut StatCounts) {
    if *budget == 0 || depth > STAT_MAX_DEPTH {
        return;
    }
    counts.read_dirs += 1;
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        let name = entry.file_name();
        if IGNORED_WORKTREE_DIRS.iter().any(|s| name == *s) {
            continue;
        }
        let path = entry.path();
        counts.stats += 1;
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        *budget -= 1;
        *acc = acc.wrapping_add(hash_entry(&path, &meta));
        if meta.is_dir() && depth < STAT_MAX_DEPTH {
            visit_dir(&path, depth + 1, budget, acc, counts);
        }
    }
}

fn hash_entry(path: &Path, meta: &fs::Metadata) -> u64 {
    use krill_proto::os::ffi::OsStrExt as _;
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in path.as_os_str().as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= meta.len();
    h = h.wrapping_mul(0x0100_0000_01b3);
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    h ^= mtime.as_secs();
    h = h.wrapping_mul(0x0100_0000_01b3);
    h ^= u64::from(mtime.subsec_nanos());
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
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
}
