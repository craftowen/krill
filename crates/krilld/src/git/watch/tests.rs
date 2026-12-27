use super::super::changes::tests::Dir;
use super::stat_poll::*;
use super::*;
use std::thread;

#[test]
fn pacing_debounces_without_starvation_and_has_safety_poll() {
    let start = Instant::now();
    let mut pace = Pace::default();
    pace.event(start);
    assert!(!pace.due(start + DEBOUNCE.checked_sub(Duration::from_millis(1)).unwrap()));
    assert!(pace.due(start + DEBOUNCE));
    pace.start(start + DEBOUNCE);
    for n in 1..35 {
        pace.event(start + Duration::from_millis(n * 100));
    }
    assert!(!pace.due(start + Duration::from_secs(3)));
    assert!(pace.due(start + DEBOUNCE + MIN_INTERVAL));
    pace.start(start + DEBOUNCE + MIN_INTERVAL);
    assert!(
        !pace.due(
            start
                + DEBOUNCE
                + MIN_INTERVAL
                + SAFETY_INTERVAL
                    .checked_sub(Duration::from_millis(1))
                    .unwrap()
        )
    );
    assert!(pace.due(start + DEBOUNCE + MIN_INTERVAL + SAFETY_INTERVAL));
}

#[test]
fn ignored_build_events_and_git_metadata_are_distinguished() {
    let repo = Path::new("/repo");
    let metadata = vec![repo.join(".git"), PathBuf::from("/common/.git")];
    for path in [
        "/repo/node_modules/a",
        "/repo/target/a",
        "/repo/dist/a",
        "/repo/.git/objects/a",
    ] {
        assert!(!relevant(Path::new(path), repo, &metadata));
    }
    for path in [
        "/repo/src/a",
        "/repo/.git/index",
        "/repo/.git/HEAD",
        "/common/.git/packed-refs",
        "/common/.git/worktrees/topic/HEAD",
    ] {
        assert!(relevant(Path::new(path), repo, &metadata));
    }
}

#[test]
fn hidden_watch_never_calls_git_and_hide_cancels_pending_query() {
    let dir = Dir::new("hidden");
    dir.git(&["init", "-q"]);
    let q =
        Arc::new(GitQueue::with_program(dir.script("echo $$ >> calls; exec sleep 30"), 1).unwrap());
    let mut watch = Watch::new(q, dir.0.clone());
    for _ in 0..20 {
        assert!(!watch.poll());
    }
    assert!(!dir.0.join("calls").exists());
    watch.set_visibility(Visibility::Visible).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    // The first query waits for FSEvents registration, which may finish after set_visibility.
    while !dir.0.join("calls").exists() {
        assert!(Instant::now() < deadline);
        watch.poll();
        thread::sleep(Duration::from_millis(5));
    }
    watch.set_visibility(Visibility::Hidden).unwrap();
    let calls = fs::read_to_string(dir.0.join("calls")).unwrap();
    let pid: i32 = calls.trim().parse().unwrap();
    assert!(
        rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_err()
    );
    for _ in 0..20 {
        assert!(!watch.poll());
    }
    assert_eq!(fs::read_to_string(dir.0.join("calls")).unwrap(), calls);
}

/// K-16: 끝나지 않는 조회가 있어도 숨김 처리는 `Hub` 잠금을 오래 쥐지 않는다.
#[test]
fn hide_does_not_block_on_stuck_query() {
    let dir = Dir::new("hide-stuck");
    dir.git(&["init", "-q"]);
    let mut watch = Watch::new(Arc::new(GitQueue::new().unwrap()), dir.0.clone());
    // 절대 끝나지 않는 대기 중 조회를 흉내낸다(송신 쪽은 살려 둬 recv가 막히게 한다).
    let (tx, rx) = mpsc::channel::<Result<Changes, String>>();
    watch.pending = Some(rx);
    let start = Instant::now();
    watch.set_visibility(Visibility::Hidden).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "hide blocked the caller on a stuck query"
    );
    drop(tx);
}

#[test]
fn fsevents_updates_saved_file_and_reveal_refreshes_hidden_edits() {
    let dir = Dir::new("events");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("file"), "one\n").unwrap();
    dir.git(&["add", "file"]);
    dir.git(&["commit", "-qm", "initial"]);
    let mut watch = Watch::new(Arc::new(GitQueue::new().unwrap()), dir.0.clone());
    watch.set_visibility(Visibility::Visible).unwrap();
    // Reveals include FSEvents registration (over 4s right after a rebuild); saves get 4s.
    wait(&mut watch, SETUP, |c| c.files.is_empty());
    fs::write(dir.0.join("file"), "one\ntwo\n").unwrap();
    wait(&mut watch, SAVE, |c| {
        c.files.iter().any(|f| {
            f.path == b"file"
                && f.unstaged
                    == Some(krill_proto::git::Numstat {
                        added: Some(1),
                        deleted: Some(0),
                    })
        })
    });
    watch.set_visibility(Visibility::Hidden).unwrap();
    fs::write(dir.0.join("file"), "one\ntwo\nthree\n").unwrap();
    watch.set_visibility(Visibility::Visible).unwrap();
    wait(&mut watch, SETUP, |c| {
        c.files
            .iter()
            .any(|f| f.unstaged.is_some_and(|s| s.added == Some(2)))
    });
}

const SAVE: Duration = Duration::from_secs(4);
const SETUP: Duration = Duration::from_secs(20);

fn wait(watch: &mut Watch, within: Duration, matches: impl Fn(&Changes) -> bool) {
    let deadline = Instant::now() + within;
    loop {
        watch.poll();
        if let Some(result) = watch.snapshot()
            && matches(result.as_ref().unwrap())
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no update within {within:?}: {:?}",
            watch.snapshot()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn hub_resolves_subdirectory_omits_unchanged_generation_and_reports_non_git() {
    use krill_proto::git::{GitWatchReply, GitWatchRequest};
    use krill_proto::os::ffi::OsStrExt;

    let mut hub = Hub::default();
    let non_git = Dir::new("hub_non_git");
    let deadline = Instant::now() + Duration::from_secs(20);
    let non_git_err = loop {
        let reply = hub.handle(&GitWatchRequest {
            repo: non_git.0.as_os_str().as_bytes().to_vec(),
            visible: true,
            since: 0,
            force: false,
        });
        if let GitWatchReply::Failed { error, .. } = reply {
            break error;
        }
        assert!(
            Instant::now() < deadline,
            "Hub did not report non-git error"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert!(!non_git_err.is_empty());

    let dir = Dir::new("hub_subdir");
    dir.git(&["init", "-q"]);
    let subdir = dir.0.join("nested/sub");
    fs::create_dir_all(&subdir).unwrap();
    fs::write(subdir.join("hello.rs"), "fn main() {}\n").unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    let (generation, changes) = loop {
        let reply = hub.handle(&GitWatchRequest {
            repo: subdir.as_os_str().as_bytes().to_vec(),
            visible: true,
            since: 0,
            force: false,
        });
        if let GitWatchReply::Changed {
            generation,
            changes,
        } = reply
        {
            break (generation, changes);
        }
        assert!(
            Instant::now() < deadline,
            "Hub did not produce initial snapshot"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert!(generation > 0);
    assert_eq!(changes.files.len(), 1);

    let unchanged = hub.handle(&GitWatchRequest {
        repo: subdir.as_os_str().as_bytes().to_vec(),
        visible: true,
        since: generation,
        force: false,
    });
    assert!(matches!(unchanged, GitWatchReply::Unchanged { .. }));

    let hidden = hub.handle(&GitWatchRequest {
        repo: subdir.as_os_str().as_bytes().to_vec(),
        visible: false,
        since: generation,
        force: false,
    });
    assert_eq!(hidden, GitWatchReply::Hidden);
}

#[test]
fn hub_keeps_watch_visible_until_all_subscribers_hide() {
    use krill_proto::git::{GitWatchReply, GitWatchRequest};
    use krill_proto::os::ffi::OsStrExt;

    let mut hub = Hub::default();
    let dir = Dir::new("hub_refcount");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("tracked.rs"), "pub fn one() {}\n").unwrap();
    let repo_bytes = dir.0.as_os_str().as_bytes().to_vec();

    let deadline = Instant::now() + Duration::from_secs(20);
    let gen1 = loop {
        let reply = hub.handle_for(
            "krill-app-sidebar",
            &GitWatchRequest {
                repo: repo_bytes.clone(),
                visible: true,
                since: 0,
                force: false,
            },
        );
        if let GitWatchReply::Changed { generation, .. } = reply {
            break generation;
        }
        assert!(Instant::now() < deadline, "sidebar initial watch timed out");
        thread::sleep(Duration::from_millis(20));
    };

    // Diff subscribes to the same repo and immediately receives the cached snapshot.
    let diff_reply = hub.handle_for(
        "krill-app-diff",
        &GitWatchRequest {
            repo: repo_bytes.clone(),
            visible: true,
            since: 0,
            force: false,
        },
    );
    assert!(matches!(diff_reply, GitWatchReply::Changed { generation, .. } if generation == gen1));

    // Hiding diff must NOT hide the underlying watch while sidebar is still subscribed.
    let hidden = hub.handle_for(
        "krill-app-diff",
        &GitWatchRequest {
            repo: repo_bytes.clone(),
            visible: false,
            since: gen1,
            force: false,
        },
    );
    assert_eq!(hidden, GitWatchReply::Hidden);
    assert!(
        hub.entries
            .values()
            .all(|e| e.watch.visible && e.subscribers.contains_key("krill-app-sidebar"))
    );

    // Hiding sidebar (last subscriber) hides the underlying watch.
    let hidden_last = hub.handle_for(
        "krill-app-sidebar",
        &GitWatchRequest {
            repo: repo_bytes,
            visible: false,
            since: gen1,
            force: false,
        },
    );
    assert_eq!(hidden_last, GitWatchReply::Hidden);
    assert!(hub.entries.values().all(|e| !e.watch.visible));
}

fn populate_worktree_files(root: &Path, subdirs: usize, files_per_dir: usize) {
    for d in 0..subdirs {
        let dir = root.join(format!("d{d:02}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..files_per_dir {
            fs::write(dir.join(format!("f{f:03}.txt")), "x\n").unwrap();
        }
    }
}

#[test]
fn fast_poll_stat_count_is_bounded_for_2000_file_repo() {
    let dir = Dir::new("fast_stat_2000");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("seed.txt"), "seed\n").unwrap();
    dir.git(&["add", "seed.txt"]);
    dir.git(&["commit", "-qm", "initial"]);
    populate_worktree_files(&dir.0, 20, 100);

    let metadata = metadata_dirs(&dir.0).unwrap();
    assert_eq!(metadata.len(), 1);
    let t0 = Instant::now();
    let mut poller = StatPoller::new(
        dir.0.clone(),
        metadata.clone(),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        t0,
    );

    // Fast tick (400ms): fixed metadata files + current branch loose ref only, no dir walks.
    let fast = poller.step(t0 + FAST_POLL_INTERVAL);
    assert_eq!(fast.slow, SlowOutcome::Skipped);
    assert!(!fast.changed());
    assert_eq!(fast.counts.read_dirs, 0);
    assert!(
        fast.counts.stats <= FAST_MAX_STATS_PER_ROOT * metadata.len(),
        "fast poll stats {} exceeded bound {} for {} metadata roots",
        fast.counts.stats,
        FAST_MAX_STATS_PER_ROOT * metadata.len(),
        metadata.len()
    );

    // Confirm the 2,000-file fixture actually exhausts the slow worktree walk budget.
    let slow = poller.step(t0 + SLOW_POLL_INTERVAL);
    assert_eq!(slow.slow, SlowOutcome::Unchanged);
    assert!(slow.counts.read_dirs > 0);
    assert!(slow.counts.stats >= STAT_ENTRY_BUDGET);

    // Linked worktree (2 metadata roots: worktree gitdir + commondir) stays bounded per root.
    let wt_parent = Dir::new("fast_stat_2000_wt");
    let wt_path = wt_parent.0.join("linked");
    dir.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "wt-branch",
        wt_path.to_str().unwrap(),
    ]);
    let wt_metadata = metadata_dirs(&wt_path).unwrap();
    assert_eq!(wt_metadata.len(), 2);
    let mut wt_poller = StatPoller::new(
        wt_path,
        wt_metadata.clone(),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        t0,
    );
    let wt_fast = wt_poller.step(t0 + FAST_POLL_INTERVAL);
    assert_eq!(wt_fast.slow, SlowOutcome::Skipped);
    assert_eq!(wt_fast.counts.read_dirs, 0);
    assert!(
        wt_fast.counts.stats <= FAST_MAX_STATS_PER_ROOT * wt_metadata.len(),
        "linked worktree fast stats {} exceeded bound {}",
        wt_fast.counts.stats,
        FAST_MAX_STATS_PER_ROOT * wt_metadata.len()
    );
}

#[test]
fn metadata_changes_update_fingerprint_above_1024_entry_budget() {
    let dir = Dir::new("meta_above_1024");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("tracked.txt"), "v1\n").unwrap();
    dir.git(&["add", "tracked.txt"]);
    dir.git(&["commit", "-qm", "initial"]);
    populate_worktree_files(&dir.0, 12, 100);

    // Prove the repo exhausts STAT_ENTRY_BUDGET (the old code skipped all git metadata here).
    let mut wt_counts = StatCounts::default();
    let _ = worktree_fingerprint(&dir.0, &mut wt_counts);
    assert_eq!(wt_counts.stats, STAT_ENTRY_BUDGET);

    let metadata = metadata_dirs(&dir.0).unwrap();
    let t0 = Instant::now();
    let mut tick = t0;
    let mut poller = StatPoller::new(
        dir.0.clone(),
        metadata,
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        t0,
    );
    let mut next_fast_tick = |poller: &mut StatPoller| {
        tick += Duration::from_millis(10);
        let step = poller.step(tick);
        assert_eq!(step.slow, SlowOutcome::Skipped);
        assert_eq!(step.counts.read_dirs, 0);
        step
    };

    // 1. `index` change (stage)
    fs::write(dir.0.join("tracked.txt"), "v2-staged\n").unwrap();
    dir.git(&["add", "tracked.txt"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "staging (index) must change fast fingerprint above 1,024 worktree entries"
    );

    // 2. `HEAD` change (branch checkout)
    dir.git(&["checkout", "-qb", "topic"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "branch switch (HEAD) must change fast fingerprint above 1,024 worktree entries"
    );

    // 3. `packed-refs` change
    dir.git(&["pack-refs", "--all"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "pack-refs (packed-refs) must change fast fingerprint above 1,024 worktree entries"
    );

    // 4. Commit with reflog disabled and no index change (current branch loose ref)
    dir.git(&[
        "-c",
        "core.logAllRefUpdates=false",
        "commit",
        "-qm",
        "empty-on-topic",
        "--allow-empty",
    ]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "commit without reflog must change fast fingerprint via current branch loose ref"
    );

    // 5. Stash push & drop (`refs/stash` + `logs/refs/stash`)
    fs::write(dir.0.join("tracked.txt"), "v3-for-stash\n").unwrap();
    dir.git(&["stash", "push", "-q", "-m", "wip"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "stash push must change fast fingerprint"
    );
    dir.git(&["stash", "drop", "-q"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "stash drop must change fast fingerprint"
    );

    // 6. Fetch (`FETCH_HEAD`) from a local bare remote
    let remote = Dir::new("meta_above_1024_remote");
    remote.git(&["init", "--bare", "-q"]);
    dir.git(&["remote", "add", "origin", remote.0.to_str().unwrap()]);
    dir.git(&["push", "-q", "origin", "topic"]);
    let _ = next_fast_tick(&mut poller);
    dir.git(&["fetch", "-q", "origin"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "fetch (FETCH_HEAD) must change fast fingerprint"
    );

    // 7. Config change (`config`)
    dir.git(&["config", "krill.watchtest", "enabled"]);
    assert!(
        next_fast_tick(&mut poller).fast_changed,
        "config edit must change fast fingerprint"
    );
}

#[test]
fn slow_cycle_catches_worktree_edits_and_records_fallback_hits() {
    let dir = Dir::new("slow_fallback");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("file.txt"), "one\n").unwrap();
    dir.git(&["add", "file.txt"]);
    dir.git(&["commit", "-qm", "initial"]);

    let metadata = metadata_dirs(&dir.0).unwrap();
    let fsevents_seq = Arc::new(AtomicU64::new(0));
    let fallback_hits = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let mut poller = StatPoller::new(
        dir.0.clone(),
        metadata,
        Arc::clone(&fsevents_seq),
        Arc::clone(&fallback_hits),
        t0,
    );

    // Worktree-only edit: fast ticks must not walk the worktree or report a change.
    fs::write(dir.0.join("file.txt"), "one\ntwo\n").unwrap();
    let fast1 = poller.step(t0 + FAST_POLL_INTERVAL);
    assert_eq!(fast1.slow, SlowOutcome::Skipped);
    assert!(!fast1.changed());
    assert_eq!(fast1.counts.read_dirs, 0);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    let fast2 = poller.step(
        t0 + SLOW_POLL_INTERVAL
            .checked_sub(Duration::from_millis(1))
            .unwrap(),
    );
    assert_eq!(fast2.slow, SlowOutcome::Skipped);
    assert!(!fast2.changed());
    assert_eq!(fast2.counts.read_dirs, 0);

    // Slow tick (3s) with no FSEvents activity wakes immediately and enters grace.
    let t_slow1 = t0 + SLOW_POLL_INTERVAL;
    let slow1 = poller.step(t_slow1);
    assert!(!slow1.fast_changed);
    assert_eq!(slow1.slow, SlowOutcome::PendingFallback);
    assert!(slow1.changed());
    assert!(!slow1.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    // After FALLBACK_GRACE_WINDOW with still no FSEvents, the fallback hit is confirmed & logged.
    let t_confirm1 = t_slow1 + FALLBACK_GRACE_WINDOW;
    let confirm1 = poller.step(t_confirm1);
    assert_eq!(confirm1.slow, SlowOutcome::Skipped);
    assert!(confirm1.fallback_confirmed);
    assert!(!confirm1.changed());
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 1);
    assert_eq!(poller.last_fallback_log, Some(t_confirm1));

    // When FSEvents fired in the preceding interval, slow scan does not count a fallback hit.
    fs::write(dir.0.join("file.txt"), "one\ntwo\nthree\n").unwrap();
    fsevents_seq.fetch_add(1, Ordering::Release);
    let t_slow2 = t_slow1 + SLOW_POLL_INTERVAL;
    let slow2 = poller.step(t_slow2);
    assert_eq!(slow2.slow, SlowOutcome::ChangedWithFsevents);
    assert!(slow2.changed());
    assert!(!slow2.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 1);

    // Another missed FSEvents edit within FALLBACK_LOG_COOLDOWN increments the counter after
    // grace without advancing the rate-limited debug log timestamp.
    fs::write(dir.0.join("file.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    let t_slow3 = t_slow2 + SLOW_POLL_INTERVAL;
    let slow3 = poller.step(t_slow3);
    assert_eq!(slow3.slow, SlowOutcome::PendingFallback);
    assert!(slow3.changed());
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 1);
    let confirm3 = poller.step(t_slow3 + FALLBACK_GRACE_WINDOW);
    assert!(confirm3.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 2);
    assert_eq!(poller.last_fallback_log, Some(t_confirm1));

    // Once FALLBACK_LOG_COOLDOWN elapses, logging is re-armed on confirmation.
    fs::write(dir.0.join("file.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
    let t_slow4 = t_confirm1 + FALLBACK_LOG_COOLDOWN;
    let slow4 = poller.step(t_slow4);
    assert_eq!(slow4.slow, SlowOutcome::PendingFallback);
    let t_confirm4 = t_slow4 + FALLBACK_GRACE_WINDOW;
    let confirm4 = poller.step(t_confirm4);
    assert!(confirm4.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 3);
    assert_eq!(poller.last_fallback_log, Some(t_confirm4));
}

#[test]
fn mid_scan_fsevents_are_not_consumed_as_false_fallback_hit() {
    // 1. Mid-scan FSEvents during an Unchanged slow scan must remain unconsumed for the next scan.
    let dir = Dir::new("mid_scan_unchanged");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("a.txt"), "v1\n").unwrap();
    fs::write(dir.0.join("b.txt"), "v1\n").unwrap();
    dir.git(&["add", "a.txt", "b.txt"]);
    dir.git(&["commit", "-qm", "initial"]);

    let metadata = metadata_dirs(&dir.0).unwrap();
    let fsevents_seq = Arc::new(AtomicU64::new(0));
    let fallback_hits = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let mut poller = StatPoller::new(
        dir.0.clone(),
        metadata.clone(),
        Arc::clone(&fsevents_seq),
        Arc::clone(&fallback_hits),
        t0,
    );

    let t_slow1 = t0 + SLOW_POLL_INTERVAL;
    let seq_for_scan = Arc::clone(&fsevents_seq);
    let slow1 = poller.step_with_worktree(t_slow1, |repo, counts| {
        let fp = worktree_fingerprint(repo, counts);
        // Simulate an edit to an already-visited file and its FSEvents firing before scan returns.
        fs::write(repo.join("a.txt"), "v2-mid-scan\n").unwrap();
        seq_for_scan.fetch_add(1, Ordering::Release);
        fp
    });
    assert_eq!(slow1.slow, SlowOutcome::Unchanged);
    assert_eq!(poller.last_slow_fsevents_seq, 0);

    let t_slow2 = t_slow1 + SLOW_POLL_INTERVAL;
    let slow2 = poller.step(t_slow2);
    assert_eq!(slow2.slow, SlowOutcome::ChangedWithFsevents);
    assert!(slow2.changed());
    let after2 = poller.step(t_slow2 + FALLBACK_GRACE_WINDOW);
    assert!(!after2.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    // 2. Mid-scan FSEvents during a ChangedWithFsevents scan must also remain unconsumed.
    fs::write(dir.0.join("b.txt"), "v2-pre-scan\n").unwrap();
    fsevents_seq.fetch_add(1, Ordering::Release);
    let t_slow3 = t_slow2 + SLOW_POLL_INTERVAL;
    let seq_for_scan2 = Arc::clone(&fsevents_seq);
    let slow3 = poller.step_with_worktree(t_slow3, |repo, counts| {
        let fp = worktree_fingerprint(repo, counts);
        fs::write(repo.join("a.txt"), "v3-mid-changed-scan\n").unwrap();
        seq_for_scan2.fetch_add(1, Ordering::Release);
        fp
    });
    assert_eq!(slow3.slow, SlowOutcome::ChangedWithFsevents);
    let t_slow4 = t_slow3 + SLOW_POLL_INTERVAL;
    let slow4 = poller.step(t_slow4);
    assert_eq!(slow4.slow, SlowOutcome::ChangedWithFsevents);
    let after4 = poller.step(t_slow4 + FALLBACK_GRACE_WINDOW);
    assert!(!after4.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    // 3. Mid-scan FSEvents during StatPoller::new initial baseline must not be consumed either.
    let init_seq = Arc::new(AtomicU64::new(0));
    let init_hits = Arc::new(AtomicU64::new(0));
    let seq_for_init = Arc::clone(&init_seq);
    let mut init_poller = StatPoller::new_with_worktree(
        dir.0.clone(),
        metadata,
        Arc::clone(&init_seq),
        Arc::clone(&init_hits),
        t0,
        |repo, counts| {
            let fp = worktree_fingerprint(repo, counts);
            fs::write(repo.join("a.txt"), "v4-during-init\n").unwrap();
            seq_for_init.fetch_add(1, Ordering::Release);
            fp
        },
    );
    assert_eq!(init_poller.last_slow_fsevents_seq, 0);
    let first_slow = init_poller.step(t0 + SLOW_POLL_INTERVAL);
    assert_eq!(first_slow.slow, SlowOutcome::ChangedWithFsevents);
    assert_eq!(init_hits.load(Ordering::Relaxed), 0);
}

#[test]
fn fallback_grace_cancels_late_fsevents_and_confirms_true_misses() {
    let dir = Dir::new("fallback_grace");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("file.txt"), "v1\n").unwrap();
    dir.git(&["add", "file.txt"]);
    dir.git(&["commit", "-qm", "initial"]);

    let metadata = metadata_dirs(&dir.0).unwrap();
    let fsevents_seq = Arc::new(AtomicU64::new(0));
    let fallback_hits = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let mut poller = StatPoller::new(
        dir.0.clone(),
        metadata,
        Arc::clone(&fsevents_seq),
        Arc::clone(&fallback_hits),
        t0,
    );

    // Case 1: Slow scan catches save just before async FSEvents arrives.
    // Wake must go out immediately, and late FSEvents within grace must cancel the fallback hit
    // and advance the watermark so it cannot mask the next interval.
    fs::write(dir.0.join("file.txt"), "v2-late-fsevents\n").unwrap();
    let t_slow1 = t0 + SLOW_POLL_INTERVAL;
    let slow1 = poller.step(t_slow1);
    assert_eq!(slow1.slow, SlowOutcome::PendingFallback);
    assert!(slow1.changed(), "wake signal must fire immediately");
    assert!(!slow1.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    fsevents_seq.fetch_add(1, Ordering::Release);
    let cancel1 = poller.step(t_slow1 + FALLBACK_GRACE_WINDOW);
    assert!(!cancel1.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);
    assert!(poller.pending_fallback.is_none());
    assert_eq!(poller.last_slow_fsevents_seq, 1);

    // Case 2: Genuine FSEvents miss in the very next interval (no FSEvents increment).
    // Wake fires immediately; hit is NOT counted before grace elapses, and IS confirmed once
    // FALLBACK_GRACE_WINDOW expires without FSEvents.
    fs::write(dir.0.join("file.txt"), "v3-genuine-miss\n").unwrap();
    let t_slow2 = t_slow1 + SLOW_POLL_INTERVAL;
    let slow2 = poller.step(t_slow2);
    assert_eq!(slow2.slow, SlowOutcome::PendingFallback);
    assert!(slow2.changed(), "wake signal must fire immediately");
    assert!(!slow2.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    let before_grace = poller.step(
        t_slow2
            + FALLBACK_GRACE_WINDOW
                .checked_sub(Duration::from_millis(1))
                .unwrap(),
    );
    assert!(!before_grace.fallback_confirmed);
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);

    let at_grace = poller.step(t_slow2 + FALLBACK_GRACE_WINDOW);
    assert!(at_grace.fallback_confirmed);
    assert!(!at_grace.changed());
    assert_eq!(fallback_hits.load(Ordering::Relaxed), 1);
}

#[test]
fn linked_worktree_reflogless_commit_detected_on_fast_cycle() {
    let main_dir = Dir::new("linked_wt_reflogless_main");
    main_dir.git(&["init", "-q"]);
    fs::write(main_dir.0.join("seed.txt"), "seed\n").unwrap();
    main_dir.git(&["add", "seed.txt"]);
    main_dir.git(&["commit", "-qm", "initial"]);

    let wt_parent = Dir::new("linked_wt_reflogless_wt");
    let wt_path = wt_parent.0.join("linked");
    main_dir.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "wt-topic",
        wt_path.to_str().unwrap(),
    ]);

    let wt_metadata = metadata_dirs(&wt_path).unwrap();
    assert_eq!(wt_metadata.len(), 2);
    let t0 = Instant::now();
    let mut poller = StatPoller::new(
        wt_path.clone(),
        wt_metadata.clone(),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        t0,
    );

    let run_wt_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&wt_path)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // Commit with reflog disabled and no index change updates only commondir/refs/heads/wt-topic.
    run_wt_git(&[
        "-c",
        "core.logAllRefUpdates=false",
        "commit",
        "-qm",
        "wt-empty-1",
        "--allow-empty",
    ]);
    let fast1 = poller.step(t0 + FAST_POLL_INTERVAL);
    assert_eq!(fast1.slow, SlowOutcome::Skipped);
    assert_eq!(fast1.counts.read_dirs, 0);
    assert!(fast1.counts.stats <= FAST_MAX_STATS_PER_ROOT * wt_metadata.len());
    assert!(
        fast1.fast_changed,
        "linked worktree reflog-less commit must change fast fingerprint via commondir loose ref"
    );

    // Branch switch updates HEAD cache, and a subsequent reflog-less commit on the new branch
    // must also be caught via the new branch's commondir loose ref.
    run_wt_git(&["checkout", "-qb", "wt-topic-2"]);
    let fast2 = poller.step(t0 + FAST_POLL_INTERVAL * 2);
    assert_eq!(fast2.slow, SlowOutcome::Skipped);
    assert!(fast2.fast_changed);

    run_wt_git(&[
        "-c",
        "core.logAllRefUpdates=false",
        "commit",
        "-qm",
        "wt-empty-2",
        "--allow-empty",
    ]);
    let fast3 = poller.step(t0 + FAST_POLL_INTERVAL * 3);
    assert_eq!(fast3.slow, SlowOutcome::Skipped);
    assert_eq!(fast3.counts.read_dirs, 0);
    assert!(
        fast3.fast_changed,
        "linked worktree reflog-less commit after branch switch must change fast fingerprint"
    );
}

#[test]
fn worktree_fsevents_filter_excludes_commondir_and_other_worktrees() {
    let repo = Path::new("/repo-wt");
    assert!(relevant_worktree_path(
        Path::new("/repo-wt/src/lib.rs"),
        repo
    ));
    assert!(!relevant_worktree_path(Path::new("/repo-wt/.git"), repo));
    assert!(!relevant_worktree_path(
        Path::new("/repo-wt/target/debug/out"),
        repo
    ));
    assert!(!relevant_worktree_path(
        Path::new("/common/.git/worktrees/other-wt/HEAD"),
        repo
    ));
    assert!(!relevant_worktree_path(
        Path::new("/common/.git/index"),
        repo
    ));
}

#[test]
fn symbolic_head_ref_rejects_detached_and_traversal() {
    let dir = Dir::new("head_ref_parse");
    let head = dir.0.join("HEAD");
    fs::write(&head, "ref: refs/heads/feat/watch\r\n").unwrap();
    assert_eq!(
        read_symbolic_head_ref(&head),
        Some(PathBuf::from("refs/heads/feat/watch"))
    );

    fs::write(&head, "0123456789abcdef0123456789abcdef01234567\n").unwrap();
    assert_eq!(read_symbolic_head_ref(&head), None);

    fs::write(&head, "ref: ../outside\n").unwrap();
    assert_eq!(read_symbolic_head_ref(&head), None);

    fs::write(&head, "ref: /etc/passwd\n").unwrap();
    assert_eq!(read_symbolic_head_ref(&head), None);
}

#[test]
fn deferred_stat_poller_skips_sync_walk_and_shared_scheduler_uses_single_thread() {
    let dir = Dir::new("deferred_shared_stat");
    dir.git(&["init", "-q"]);
    fs::write(dir.0.join("file.txt"), "v1\n").unwrap();
    dir.git(&["add", "file.txt"]);
    dir.git(&["commit", "-qm", "init"]);

    let metadata = metadata_dirs(&dir.0).unwrap();
    let fsevents_seq = Arc::new(AtomicU64::new(0));
    let fallback_hits = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();

    // Deferred construction must perform zero synchronous directory walks.
    let mut poller = StatPoller::new_deferred(
        dir.0.clone(),
        metadata,
        Arc::clone(&fsevents_seq),
        Arc::clone(&fallback_hits),
        t0,
    );
    // First fast tick seeds prev_fast without firing a spurious change.
    let first_fast = poller.step(t0 + FAST_POLL_INTERVAL);
    assert!(!first_fast.fast_changed);
    assert_eq!(first_fast.slow, SlowOutcome::Skipped);
    assert_eq!(first_fast.counts.read_dirs, 0);

    // First slow tick seeds prev_slow without firing a spurious fallback hit.
    let t_slow1 = t0 + SLOW_POLL_INTERVAL;
    let first_slow = poller.step(t_slow1);
    assert_eq!(first_slow.slow, SlowOutcome::Unchanged);
    assert!(!first_slow.changed());
    assert!(first_slow.counts.read_dirs > 0);

    // Subsequent edit without FSEvents is detected on the next slow tick.
    fs::write(dir.0.join("file.txt"), "v2\n").unwrap();
    let second_slow = poller.step(t_slow1 + SLOW_POLL_INTERVAL);
    assert_eq!(second_slow.slow, SlowOutcome::PendingFallback);
    assert!(second_slow.changed());

    // Multiple registered watches share ONE background timer thread.
    let sched = SharedStatScheduler::global();
    let active_before = crate::session::lock(&sched.state).active_ids.len();
    let mut guards = Vec::new();
    for _ in 0..4 {
        let (tx, _rx) = mpsc::sync_channel(1);
        let p = StatPoller::new_deferred(
            dir.0.clone(),
            Vec::new(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Instant::now(),
        );
        guards.push(sched.register(p, tx));
    }
    {
        let st = crate::session::lock(&sched.state);
        assert_eq!(
            st.thread_spawns, 1,
            "shared stat scheduler must spawn at most 1 background thread"
        );
        assert_eq!(st.active_ids.len(), active_before + 4);
    }
    drop(guards);
    assert_eq!(
        crate::session::lock(&sched.state).active_ids.len(),
        active_before
    );
}
