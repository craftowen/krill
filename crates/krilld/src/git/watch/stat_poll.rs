use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::{IGNORED_WORKTREE_DIRS, path_from_line};

pub(super) const FAST_POLL_INTERVAL: Duration = Duration::from_millis(400);
pub(super) const SLOW_POLL_INTERVAL: Duration = Duration::from_secs(15);
/// Slow worktree walks exceeding this duration trigger exponential backoff up to `SLOW_POLL_MAX_INTERVAL`.
pub(super) const SLOW_FS_THRESHOLD: Duration = Duration::from_millis(200);
pub(super) const SLOW_POLL_MAX_INTERVAL: Duration = Duration::from_secs(60);
pub(super) const FALLBACK_GRACE_WINDOW: Duration = FAST_POLL_INTERVAL;
pub(super) const FALLBACK_LOG_COOLDOWN: Duration = Duration::from_secs(60);
pub(super) const STAT_ENTRY_BUDGET: usize = 1024;
const STAT_MAX_DEPTH: usize = 8;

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
pub(super) const FAST_MAX_STATS_PER_ROOT: usize = FAST_METADATA_FILES.len() + 1;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct StatCounts {
    pub(super) stats: usize,
    pub(super) read_dirs: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum SlowOutcome {
    #[default]
    Skipped,
    Unchanged,
    ChangedWithFsevents,
    PendingFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingFallback {
    detected_at: Instant,
    baseline_seq: u64,
    counts: StatCounts,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct PollStep {
    pub(super) fast_changed: bool,
    pub(super) slow: SlowOutcome,
    #[cfg(all(test, unix))]
    pub(super) fallback_confirmed: bool,
    #[cfg(all(test, unix))]
    pub(super) counts: StatCounts,
}

impl PollStep {
    pub(super) fn changed(self) -> bool {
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

pub(super) struct StatPoller {
    repo: PathBuf,
    metadata: Vec<PathBuf>,
    head_cache: HeadRefCache,
    prev_fast: Option<u64>,
    prev_slow: Option<u64>,
    last_slow: Instant,
    slow_interval: Duration,
    pub(super) last_slow_fsevents_seq: u64,
    pub(super) pending_fallback: Option<PendingFallback>,
    pub(super) last_fallback_log: Option<Instant>,
    fsevents_seq: Arc<AtomicU64>,
    fallback_hits: Arc<AtomicU64>,
}

impl StatPoller {
    /// Constructs a deferred poller without performing any synchronous filesystem walks.
    /// The initial fast metadata baseline and slow worktree baseline are populated lazily on
    /// the shared background timer thread so `register()` never stalls request threads.
    pub(super) fn new_deferred(
        repo: PathBuf,
        metadata: Vec<PathBuf>,
        fsevents_seq: Arc<AtomicU64>,
        fallback_hits: Arc<AtomicU64>,
        now: Instant,
    ) -> Self {
        let last_slow_fsevents_seq = fsevents_seq.load(Ordering::Acquire);
        Self {
            repo,
            metadata,
            head_cache: HeadRefCache::default(),
            prev_fast: None,
            prev_slow: None,
            last_slow: now,
            slow_interval: SLOW_POLL_INTERVAL,
            last_slow_fsevents_seq,
            pending_fallback: None,
            last_fallback_log: None,
            fsevents_seq,
            fallback_hits,
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn new(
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

    #[cfg(test)]
    pub(super) fn new_with_worktree(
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
        let scan_started = Instant::now();
        let prev_slow = scan_worktree(&repo, &mut counts);
        let mut poller = Self {
            repo,
            metadata,
            head_cache,
            prev_fast: Some(prev_fast),
            prev_slow: Some(prev_slow),
            last_slow: now,
            slow_interval: SLOW_POLL_INTERVAL,
            last_slow_fsevents_seq,
            pending_fallback: None,
            last_fallback_log: None,
            fsevents_seq,
            fallback_hits,
        };
        poller.adjust_slow_interval(scan_started.elapsed());
        poller
    }

    #[cfg(test)]
    pub(super) fn slow_interval(&self) -> Duration {
        self.slow_interval
    }

    pub(super) fn adjust_slow_interval(&mut self, scan_elapsed: Duration) {
        if scan_elapsed >= SLOW_FS_THRESHOLD {
            let next = self
                .slow_interval
                .saturating_mul(2)
                .min(SLOW_POLL_MAX_INTERVAL);
            if next != self.slow_interval {
                tracing::debug!(
                    elapsed_ms = u64::try_from(scan_elapsed.as_millis()).unwrap_or(u64::MAX),
                    next_interval_ms = u64::try_from(next.as_millis()).unwrap_or(u64::MAX),
                    "git watch slow poller backing off on slow filesystem"
                );
                self.slow_interval = next;
            }
        } else if self.slow_interval > SLOW_POLL_INTERVAL {
            self.slow_interval = (self.slow_interval / 2).max(SLOW_POLL_INTERVAL);
        }
    }

    pub(super) fn step(&mut self, now: Instant) -> PollStep {
        self.step_with_worktree(now, worktree_fingerprint)
    }

    pub(super) fn step_with_worktree(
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
        let fast_changed = self.prev_fast.is_some_and(|prev| next_fast != prev);
        self.prev_fast = Some(next_fast);

        let slow = if now.saturating_duration_since(self.last_slow) >= self.slow_interval {
            self.last_slow = now;
            // Read the FSEvents watermark BEFORE scanning the worktree so mid-scan FSEvents
            // are never consumed by an earlier snapshot of a visited file.
            let seq_before = self.fsevents_seq.load(Ordering::Acquire);
            let scan_started = Instant::now();
            let next_slow = scan_worktree(&self.repo, &mut counts);
            self.adjust_slow_interval(scan_started.elapsed());
            let seq_after = self.fsevents_seq.load(Ordering::Acquire);
            match self.prev_slow {
                None => {
                    self.prev_slow = Some(next_slow);
                    self.last_slow_fsevents_seq = seq_before;
                    SlowOutcome::Unchanged
                }
                Some(prev) if next_slow == prev => {
                    self.last_slow_fsevents_seq = seq_before;
                    SlowOutcome::Unchanged
                }
                Some(_) => {
                    self.prev_slow = Some(next_slow);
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

/// Fixed-cost git metadata fingerprint (HEAD, index, packed-refs, branch loose ref, etc.)
/// used both by the fast stat poller and by `Hub::cached_if_clean`.
pub(super) fn fast_metadata_stamp(metadata: &[PathBuf]) -> u64 {
    let mut head_cache = HeadRefCache::default();
    let mut counts = StatCounts::default();
    fast_fingerprint(metadata, &mut head_cache, &mut counts)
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

pub(super) fn read_symbolic_head_ref(head_path: &Path) -> Option<PathBuf> {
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

pub(super) fn worktree_fingerprint(repo: &Path, counts: &mut StatCounts) -> u64 {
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

#[cfg(test)]
mod backoff_tests {
    use super::*;

    #[test]
    fn slow_fs_walk_backs_off_exponentially_and_recovers_when_fast() {
        let dir =
            std::env::temp_dir().join(format!("krill-stat-poll-backoff-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let t0 = Instant::now();
        let mut poller = StatPoller::new_with_worktree(
            dir.clone(),
            Vec::new(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            t0,
            |_, _| 1,
        );
        assert_eq!(poller.slow_interval(), SLOW_POLL_INTERVAL);

        // Simulate a slow worktree walk (> 200ms) -> backs off 3s -> 6s -> 12s ... capped at 60s.
        poller.adjust_slow_interval(SLOW_FS_THRESHOLD);
        assert_eq!(poller.slow_interval(), SLOW_POLL_INTERVAL * 2);

        // Intermediate 3s tick must be skipped while backed off to 6s.
        let skipped = poller.step_with_worktree(t0 + SLOW_POLL_INTERVAL, |_, _| 1);
        assert_eq!(skipped.slow, SlowOutcome::Skipped);

        // At 6s, slow scan runs (fast this time) and smoothly steps back down toward 3s.
        let ran = poller.step_with_worktree(t0 + SLOW_POLL_INTERVAL * 2, |_, _| 1);
        assert_eq!(ran.slow, SlowOutcome::Unchanged);
        assert_eq!(poller.slow_interval(), SLOW_POLL_INTERVAL);

        // Repeated slow walks cap at SLOW_POLL_MAX_INTERVAL (60s).
        for _ in 0..8 {
            poller.adjust_slow_interval(SLOW_FS_THRESHOLD + Duration::from_millis(50));
        }
        assert_eq!(poller.slow_interval(), SLOW_POLL_MAX_INTERVAL);

        // Real elapsed walk exceeding 200ms automatically triggers backoff in step_with_worktree.
        let t_next = t0 + SLOW_POLL_INTERVAL * 2 + SLOW_POLL_MAX_INTERVAL;
        poller.slow_interval = SLOW_POLL_INTERVAL;
        let slow_step = poller.step_with_worktree(t_next, |_, _| {
            std::thread::sleep(SLOW_FS_THRESHOLD + Duration::from_millis(15));
            1
        });
        assert_eq!(slow_step.slow, SlowOutcome::Unchanged);
        assert_eq!(poller.slow_interval(), SLOW_POLL_INTERVAL * 2);

        fs::remove_dir_all(&dir).ok();
    }
}
