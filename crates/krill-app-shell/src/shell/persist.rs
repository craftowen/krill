//! UI-coalesced snapshots feed one replaceable pending write and durable barriers.

use std::cell::{Cell, RefCell};
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use krill_app_core::layout::Layout;

pub(super) const DELAY: Duration = Duration::from_millis(150);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: u32 = 5;

fn retry_delay(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(1).min(20);
    DELAY.saturating_mul(1_u32 << shift).min(MAX_RETRY_DELAY)
}

/// UI requests retain no Layout. The capacity-one wake only starts an idle
/// actor; another wake resets the quiet timer without spawning another task.
pub(super) struct Requests {
    pending: Cell<bool>,
    wake: tokio::sync::mpsc::Sender<()>,
    #[cfg(test)]
    snapshots: Cell<usize>,
}

impl Requests {
    pub(super) fn new() -> (Self, tokio::sync::mpsc::Receiver<()>) {
        let (wake, recv) = tokio::sync::mpsc::channel(1);
        (
            Self {
                pending: Cell::new(false),
                wake,
                #[cfg(test)]
                snapshots: Cell::new(0),
            },
            recv,
        )
    }

    pub(super) fn request(&self) {
        self.pending.set(true);
        // An already queued wake covers the newest pending state as well.
        self.wake.try_send(()).ok();
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.get()
    }

    pub(super) fn take(&self) -> bool {
        let pending = self.pending.replace(false);
        #[cfg(test)]
        if pending {
            self.snapshots.set(self.snapshots.get() + 1);
        }
        pending
    }

    #[cfg(all(test, unix))]
    pub(super) fn snapshots(&self) -> usize {
        self.snapshots.get()
    }
}

pub(super) fn schedule(
    mut recv: tokio::sync::mpsc::Receiver<()>,
    cx: &mut gpui::Context<super::Shell>,
) -> gpui::Task<()> {
    cx.spawn(async move |this, cx| {
        while recv.recv().await.is_some() {
            let Ok(pending) = this.read_with(cx, |shell, _| shell.layout_save_requests.is_pending()) else { return };
            if !pending { continue; }
            loop {
                tokio::select! {
                    // Drain requests before a ready timer so a same-turn final
                    // geometry/cursor update always starts another quiet period.
                    biased;
                    request = recv.recv() => {
                        if request.is_none() { return; }
                    }
                    () = cx.background_executor().timer(DELAY) => {
                        if this.update(cx, |shell, _| { shell.flush_layout_snapshot(); }).is_err() { return; }
                        break;
                    }
                }
            }
        }
    })
}

#[derive(Default)]
struct Pending {
    layout: Option<Box<Layout>>,
    generation: u64,
    durable: u64,
    abandoned: u64,
    attempts: u32,
    retry_delay: Option<Duration>,
    barriers: Vec<(u64, mpsc::Sender<bool>)>,
    closed: bool,
}

#[derive(Default)]
struct Mailbox {
    pending: Mutex<Pending>,
    wake: Condvar,
}

impl Mailbox {
    fn close(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.closed = true;
            self.wake.notify_one();
        }
    }

    fn barrier(&self, done: mpsc::Sender<bool>) -> bool {
        let Ok(mut pending) = self.pending.lock() else {
            return false;
        };
        if pending.closed {
            return false;
        }
        if pending.durable == pending.generation {
            done.send(true).ok();
        } else if pending.abandoned == pending.generation {
            done.send(false).ok();
        } else {
            let generation = pending.generation;
            pending.barriers.push((generation, done));
            self.wake.notify_one();
        }
        true
    }
}

#[derive(Default)]
pub(super) struct Saver {
    worker: Rc<RefCell<Option<Worker>>>,
}

struct Worker {
    mailbox: Arc<Mailbox>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Saver {
    /// The app owns the join even after its window disappears.
    pub(super) fn new(cx: &mut gpui::App) -> Self {
        let saver = Self::default();
        let worker = saver.worker.clone();
        cx.on_app_quit(move |cx| {
            let worker = worker.clone();
            let executor = cx.background_executor().clone();
            async move {
                let task = worker.borrow_mut().as_mut().and_then(|worker| {
                    worker.mailbox.close();
                    worker.task.take()
                });
                executor
                    .spawn(async move {
                        if let Some(task) = task {
                            task.join().ok();
                        }
                    })
                    .await;
            }
        })
        .detach();
        saver
    }

    /// Resolves only after this generation (or a newer snapshot) is durable.
    pub(super) fn barrier(&self, cx: &gpui::App) -> gpui::Task<bool> {
        let (send, recv) = mpsc::channel();
        let worker = self.worker.borrow();
        let Some(worker) = worker.as_ref() else {
            return gpui::Task::ready(true);
        };
        let queued = worker.mailbox.barrier(send);
        cx.background_executor()
            .spawn(async move { queued && recv.recv().unwrap_or(false) })
    }

    pub(super) fn save_snapshot(&self, path: &Path, layout: Layout) -> bool {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let path = path.to_owned();
            let mailbox = Arc::new(Mailbox::default());
            let receiver = mailbox.clone();
            match std::thread::Builder::new()
                .name("layout-save".into())
                .spawn(move || run(&path, &receiver))
            {
                Ok(task) => {
                    *worker = Some(Worker {
                        mailbox,
                        task: Some(task),
                    });
                }
                Err(err) => {
                    tracing::error!(kind = ?err.kind(), "layout save worker failed to start");
                }
            }
        }
        if let Some(worker) = worker.as_ref()
            && let Ok(mut pending) = worker.mailbox.pending.lock()
            && !pending.closed
        {
            pending.generation = pending.generation.saturating_add(1);
            pending.layout = Some(Box::new(layout));
            pending.attempts = 0;
            pending.retry_delay = None;
            worker.mailbox.wake.notify_one();
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(super) fn flush(&self) {
        let (send, recv) = mpsc::channel();
        if let Some(worker) = self.worker.borrow().as_ref() {
            assert!(worker.mailbox.barrier(send));
            assert!(recv.recv_timeout(Duration::from_secs(5)).unwrap());
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.borrow().as_ref() {
            worker.mailbox.close();
        }
    }
}

fn wait_real_backoff<'a>(
    mailbox: &'a Mailbox,
    mut pending: MutexGuard<'a, Pending>,
    delay: Duration,
) -> Option<MutexGuard<'a, Pending>> {
    let deadline = Instant::now() + delay;
    let waited_generation = pending.generation;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || pending.closed || pending.generation != waited_generation {
            return Some(pending);
        }
        let (next, _) = mailbox.wake.wait_timeout(pending, remaining).ok()?;
        pending = next;
    }
}

fn run(path: &Path, mailbox: &Mailbox) {
    run_with(mailbox, |layout| layout.save(path), wait_real_backoff);
}

fn run_with<S, W>(mailbox: &Mailbox, mut save: S, mut wait_backoff: W)
where
    S: FnMut(&Layout) -> io::Result<()>,
    W: for<'a> FnMut(
        &'a Mailbox,
        MutexGuard<'a, Pending>,
        Duration,
    ) -> Option<MutexGuard<'a, Pending>>,
{
    loop {
        let Ok(mut pending) = mailbox.pending.lock() else {
            return;
        };
        loop {
            if pending.closed {
                break;
            }
            if let Some(delay) = pending.retry_delay.take() {
                let Some(next) = wait_backoff(mailbox, pending, delay) else {
                    return;
                };
                pending = next;
                continue;
            }
            // Normal snapshots already passed UI quiet time. Only failed
            // transient writes back off; do not add another save debounce.
            if pending.layout.is_some() || !pending.barriers.is_empty() {
                break;
            }
            let Ok(next) = mailbox.wake.wait(pending) else {
                return;
            };
            pending = next;
        }
        let generation = pending.generation;
        let attempt = pending.attempts.saturating_add(1);
        let Some(layout) = pending.layout.take() else {
            let durable = pending.durable;
            let closed = pending.closed;
            for (target, done) in pending.barriers.drain(..) {
                done.send(target <= durable).ok();
            }
            if closed {
                return;
            }
            continue;
        };
        drop(pending);

        // Disk IO never holds the producer lock.
        let result = save(&layout);

        let Ok(mut pending) = mailbox.pending.lock() else {
            return;
        };
        let superseded = pending.generation != generation || pending.layout.is_some();
        let mut log_error: Option<(io::ErrorKind, u32, Option<Duration>)> = None;
        let saved = match &result {
            Ok(()) => {
                pending.durable = pending.durable.max(generation);
                if !superseded {
                    pending.attempts = 0;
                    pending.retry_delay = None;
                }
                pending.barriers.retain(|(target, done)| {
                    if *target <= generation {
                        done.send(true).ok();
                        false
                    } else {
                        true
                    }
                });
                true
            }
            Err(err) => {
                let kind = err.kind();
                let retryable = kind != io::ErrorKind::InvalidData;
                let will_retry =
                    !pending.closed && !superseded && retryable && attempt < MAX_ATTEMPTS;
                if will_retry {
                    let delay = retry_delay(attempt);
                    pending.attempts = attempt;
                    pending.layout = Some(layout);
                    pending.retry_delay = Some(delay);
                    log_error = Some((kind, attempt, Some(delay)));
                } else {
                    if !superseded {
                        pending.abandoned = generation;
                        pending.attempts = 0;
                        pending.retry_delay = None;
                        pending.barriers.retain(|(target, done)| {
                            if *target <= generation {
                                done.send(false).ok();
                                false
                            } else {
                                true
                            }
                        });
                    }
                    log_error = Some((kind, attempt, None));
                }
                false
            }
        };
        let should_exit = if pending.closed && (pending.layout.is_none() || !saved) {
            for (_, done) in pending.barriers.drain(..) {
                done.send(false).ok();
            }
            true
        } else {
            false
        };
        drop(pending);

        if let Some((kind, attempt, next_delay)) = log_error {
            if let Some(delay) = next_delay {
                tracing::error!(
                    ?kind,
                    attempt,
                    max_attempts = MAX_ATTEMPTS,
                    retrying = true,
                    retry_in_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    "layout save failed"
                );
            } else {
                tracing::error!(?kind, attempt, retrying = false, "layout save failed");
            }
        }
        if should_exit {
            return;
        }
    }
}

#[test]
fn closing_saver_flushes_latest_layout() {
    let dir = std::env::temp_dir().join(format!("mk-layout-save-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let path = dir.join("layout.bin");
    let saver = Saver::default();
    let mut layout = Layout::default();
    assert!(saver.save_snapshot(&path, layout.clone()));
    layout.new_tab();
    assert!(saver.save_snapshot(&path, layout.clone()));
    let worker = saver.worker.clone();
    drop(saver);
    worker
        .borrow_mut()
        .as_mut()
        .unwrap()
        .task
        .take()
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(Layout::load(&path).unwrap(), layout);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dropping_saver_does_not_wait_for_a_stalled_worker() {
    let (release, wait) = mpsc::channel();
    let (started, ready) = mpsc::channel();
    let task = std::thread::spawn(move || {
        started.send(()).unwrap();
        // Timeout lets an old blocking Drop fail instead of hanging the suite.
        wait.recv_timeout(Duration::from_secs(2)).ok();
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let saver = Saver::default();
    *saver.worker.borrow_mut() = Some(Worker {
        mailbox: std::sync::Arc::new(Mailbox::default()),
        task: Some(task),
    });
    let worker = saver.worker.clone();
    let began = std::time::Instant::now();
    drop(saver);
    let elapsed = began.elapsed();
    release.send(()).ok();
    worker
        .borrow_mut()
        .as_mut()
        .unwrap()
        .task
        .take()
        .unwrap()
        .join()
        .unwrap();
    assert!(
        elapsed < Duration::from_secs(1),
        "UI Drop waited for disk worker: {elapsed:?}"
    );
}

#[test]
fn burst_replaces_one_pending_snapshot_and_barrier_waits_for_latest() {
    let dir = std::env::temp_dir().join(format!("mk-layout-burst-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let path = dir.join("layout.bin");
    let mailbox = Arc::new(Mailbox::default());
    // A parked worker makes queue size and generation ordering deterministic.
    let saver = Saver::default();
    *saver.worker.borrow_mut() = Some(Worker {
        mailbox: mailbox.clone(),
        task: None,
    });
    let mut layout = Layout::default();
    for _ in 0..40 {
        layout.new_tab();
        assert!(saver.save_snapshot(&path, layout.clone()));
    }
    let (done, wait) = mpsc::channel();
    assert!(mailbox.barrier(done));
    {
        let pending = mailbox.pending.lock().unwrap();
        assert_eq!(pending.generation, 40);
        assert_eq!(pending.layout.as_deref(), Some(&layout));
        assert_eq!(pending.barriers.len(), 1);
    }
    assert!(wait.try_recv().is_err());
    mailbox.close();
    run(&path, &mailbox);
    assert!(wait.recv_timeout(Duration::from_secs(1)).unwrap());
    assert_eq!(Layout::load(&path).unwrap(), layout);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn closed_failed_save_drains_remaining_barriers() {
    let dir = std::env::temp_dir().join(format!("mk-layout-fail-barrier-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    // Create a directory at the target file path so Layout::save fails deterministically.
    std::fs::create_dir_all(&dir).unwrap();
    let mailbox = Arc::new(Mailbox::default());
    let (done1, wait1) = mpsc::channel();
    let (done2, wait2) = mpsc::channel();
    {
        let mut pending = mailbox.pending.lock().unwrap();
        pending.generation = 1;
        pending.layout = Some(Box::new(Layout::default()));
        pending.barriers.push((1, done1));
        pending.barriers.push((2, done2));
        pending.closed = true;
    }
    run(&dir, &mailbox);
    assert_eq!(wait1.recv_timeout(Duration::from_secs(1)), Ok(false));
    assert_eq!(wait2.recv_timeout(Duration::from_secs(1)), Ok(false));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn invalid_data_error_drops_snapshot_without_retry_and_recovers_on_newer_snapshot() {
    let mailbox = Arc::new(Mailbox::default());
    let worker_mailbox = mailbox.clone();
    let (attempt_tx, attempt_rx) = mpsc::channel::<usize>();
    let (backoff_tx, backoff_rx) = mpsc::channel::<Duration>();

    let handle = std::thread::spawn(move || {
        run_with(
            &worker_mailbox,
            |layout| {
                let tabs = layout.tabs().len();
                attempt_tx.send(tabs).unwrap();
                if tabs == 1 {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "layout file too large",
                    ))
                } else {
                    Ok(())
                }
            },
            |_mailbox, pending, delay| {
                backoff_tx.send(delay).unwrap();
                Some(pending)
            },
        );
    });

    let saver = Saver::default();
    *saver.worker.borrow_mut() = Some(Worker {
        mailbox: mailbox.clone(),
        task: Some(handle),
    });
    let dummy_path = Path::new("/unused/layout.bin");

    // 1) Queue an invalid snapshot (1 tab) + a pending barrier before the attempt completes.
    let mut layout = Layout::default();
    let (pending_done, pending_wait) = mpsc::channel();
    {
        let mut pending = mailbox.pending.lock().unwrap();
        pending.generation = 1;
        pending.layout = Some(Box::new(layout.clone()));
        pending.barriers.push((1, pending_done));
        mailbox.wake.notify_one();
    }

    assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(1));
    assert_eq!(pending_wait.recv_timeout(Duration::from_secs(2)), Ok(false));
    {
        let pending = mailbox.pending.lock().unwrap();
        assert!(pending.layout.is_none(), "invalid snapshot must be dropped");
        assert_eq!(pending.abandoned, 1);
        assert_eq!(pending.attempts, 0);
        assert_eq!(pending.retry_delay, None);
    }
    assert!(backoff_rx.try_recv().is_err());

    // 2) Subsequent barriers queued after the snapshot was dropped resolve immediately with false.
    let (subsequent_done, subsequent_wait) = mpsc::channel();
    assert!(mailbox.barrier(subsequent_done));
    assert_eq!(
        subsequent_wait.recv_timeout(Duration::from_secs(1)),
        Ok(false)
    );

    // 3) Submitting a newer valid snapshot (2 tabs) recovers and resolves barriers with true.
    layout.new_tab();
    assert!(saver.save_snapshot(dummy_path, layout));
    let (recovered_done, recovered_wait) = mpsc::channel();
    assert!(mailbox.barrier(recovered_done));
    // Next attempt is immediately for the 2-tab snapshot, proving the 1-tab snapshot never retried.
    assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(2));
    assert_eq!(
        recovered_wait.recv_timeout(Duration::from_secs(2)),
        Ok(true)
    );

    let (post_done, post_wait) = mpsc::channel();
    assert!(mailbox.barrier(post_done));
    assert_eq!(post_wait.recv_timeout(Duration::from_secs(1)), Ok(true));
    assert!(attempt_rx.try_recv().is_err());
    assert!(backoff_rx.try_recv().is_err());

    let task = saver.worker.borrow_mut().as_mut().unwrap().task.take();
    drop(saver);
    task.unwrap().join().unwrap();
}

#[test]
fn transient_error_backs_off_exponentially_caps_attempts_and_resets_on_new_snapshot() {
    use std::collections::VecDeque;

    // Verify exponential doubling and 60s cap across the full range.
    assert_eq!(retry_delay(1), Duration::from_millis(150));
    assert_eq!(retry_delay(2), Duration::from_millis(300));
    assert_eq!(retry_delay(3), Duration::from_millis(600));
    assert_eq!(retry_delay(4), Duration::from_millis(1200));
    assert_eq!(retry_delay(9), Duration::from_millis(38_400));
    assert_eq!(retry_delay(10), MAX_RETRY_DELAY);
    assert_eq!(retry_delay(u32::MAX), MAX_RETRY_DELAY);

    let mailbox = Arc::new(Mailbox::default());
    let worker_mailbox = mailbox.clone();
    let (attempt_tx, attempt_rx) = mpsc::channel::<usize>();
    let (backoff_tx, backoff_rx) = mpsc::channel::<(u64, Duration)>();
    let outcomes: Arc<Mutex<VecDeque<io::Result<()>>>> = Arc::new(Mutex::new(VecDeque::new()));
    let worker_outcomes = outcomes.clone();

    let handle = std::thread::spawn(move || {
        run_with(
            &worker_mailbox,
            |layout| {
                attempt_tx.send(layout.tabs().len()).unwrap();
                worker_outcomes
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "transient disk lock",
                        ))
                    })
            },
            |mb, mut pending, delay| {
                let generation = pending.generation;
                backoff_tx.send((generation, delay)).unwrap();
                // Simulate a newer snapshot arriving mid-backoff during generation 2's 300ms wait.
                if generation == 2 && delay == Duration::from_millis(300) {
                    drop(pending);
                    let mut newer = Layout::default();
                    newer.new_tab();
                    newer.new_tab(); // 3 tabs
                    let mut guard = mb.pending.lock().unwrap();
                    guard.generation = guard.generation.saturating_add(1);
                    guard.layout = Some(Box::new(newer));
                    guard.attempts = 0;
                    guard.retry_delay = None;
                    pending = guard;
                }
                Some(pending)
            },
        );
    });

    let saver = Saver::default();
    *saver.worker.borrow_mut() = Some(Worker {
        mailbox: mailbox.clone(),
        task: Some(handle),
    });
    let dummy_path = Path::new("/unused/layout.bin");

    // Phase 1: Transient failures exhaust MAX_ATTEMPTS with exponential backoff and then stop without spinning.
    let mut layout = Layout::default(); // 1 tab
    let (pending_done, pending_wait) = mpsc::channel();
    {
        let mut pending = mailbox.pending.lock().unwrap();
        pending.generation = 1;
        pending.layout = Some(Box::new(layout.clone()));
        pending.barriers.push((1, pending_done));
        mailbox.wake.notify_one();
    }

    for _ in 0..MAX_ATTEMPTS {
        assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(1));
    }
    assert_eq!(pending_wait.recv_timeout(Duration::from_secs(2)), Ok(false));
    {
        let pending = mailbox.pending.lock().unwrap();
        assert!(
            pending.layout.is_none(),
            "exhausted snapshot must be dropped"
        );
        assert_eq!(pending.abandoned, 1);
        assert_eq!(pending.attempts, 0);
        assert_eq!(pending.retry_delay, None);
    }

    let delays: Vec<(u64, Duration)> = backoff_rx.try_iter().collect();
    assert_eq!(
        delays,
        vec![
            (1, Duration::from_millis(150)),
            (1, Duration::from_millis(300)),
            (1, Duration::from_millis(600)),
            (1, Duration::from_millis(1200)),
        ]
    );

    // Subsequent barrier after exhausted retries resolves immediately with false.
    let (after_done, after_wait) = mpsc::channel();
    assert!(mailbox.barrier(after_done));
    assert_eq!(after_wait.recv_timeout(Duration::from_secs(1)), Ok(false));

    // Phase 2: Submitting snapshot #2 (2 tabs) resets backoff to 150ms.
    // Script: gen 2 fails twice (150ms, 300ms -> superseded mid-backoff by gen 3 with 3 tabs),
    // then gen 3 fails once (resetting backoff to 150ms instead of 600ms!) and succeeds on retry #2!
    {
        let mut q = outcomes.lock().unwrap();
        q.push_back(Err(io::Error::new(io::ErrorKind::PermissionDenied, "fail")));
        q.push_back(Err(io::Error::new(io::ErrorKind::PermissionDenied, "fail")));
        q.push_back(Err(io::Error::new(io::ErrorKind::PermissionDenied, "fail")));
        q.push_back(Ok(()));
    }
    layout.new_tab(); // 2 tabs (generation 2)
    assert!(saver.save_snapshot(dummy_path, layout));
    let (recover_done, recover_wait) = mpsc::channel();
    assert!(mailbox.barrier(recover_done));

    assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(2));
    assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(2));
    assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(3));
    assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(3));
    // Barrier queued on generation 2 resolves with true once superseding generation 3 succeeds!
    assert_eq!(recover_wait.recv_timeout(Duration::from_secs(2)), Ok(true));

    let phase2_delays: Vec<(u64, Duration)> = backoff_rx.try_iter().collect();
    assert_eq!(
        phase2_delays,
        vec![
            (2, Duration::from_millis(150)),
            (2, Duration::from_millis(300)),
            (3, Duration::from_millis(150)),
        ],
        "new snapshot must reset attempt counter and backoff back to base DELAY"
    );

    // Phase 3: After a successful save, a subsequent transient failure starts backoff fresh at 150ms.
    let mut fourth = Layout::default();
    fourth.new_tab();
    fourth.new_tab();
    fourth.new_tab(); // 4 tabs (generation 4)
    assert!(saver.save_snapshot(dummy_path, fourth));
    let (fourth_done, fourth_wait) = mpsc::channel();
    assert!(mailbox.barrier(fourth_done));
    for _ in 0..MAX_ATTEMPTS {
        assert_eq!(attempt_rx.recv_timeout(Duration::from_secs(2)), Ok(4));
    }
    assert_eq!(fourth_wait.recv_timeout(Duration::from_secs(2)), Ok(false));
    let phase3_delays: Vec<Duration> = backoff_rx.try_iter().map(|(_, d)| d).collect();
    assert_eq!(
        phase3_delays,
        vec![
            Duration::from_millis(150),
            Duration::from_millis(300),
            Duration::from_millis(600),
            Duration::from_millis(1200),
        ]
    );

    let task = saver.worker.borrow_mut().as_mut().unwrap().task.take();
    drop(saver);
    task.unwrap().join().unwrap();
}
