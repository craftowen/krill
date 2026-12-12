use super::*;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;
use std::time::Duration;

struct Temp(std::path::PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("mk101-{}-{tag}", std::process::id()));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn claim(minute: u64) -> Run {
    Run {
        id: "test".into(),
        minute,
        phase: "started".into(),
        session: None,
        error: None,
        status: None,
        cwd: None,
        output: None,
        ..Default::default()
    }
}

struct MockHolder {
    registry: std::sync::Arc<Registry>,
    _holder_worker: std::thread::JoinHandle<()>,
    _reader_worker: std::thread::JoinHandle<()>,
}

impl MockHolder {
    fn start(dir: &Path, auto_exit: bool) -> Self {
        use crate::holder::{Holder, link::Link};
        use crate::os::OwnedFd;
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::os::fd::AsFd as _;
        use std::os::unix::net::UnixStream;

        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for msg in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: std::process::id(),
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&msg.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link_for_reader, kept, _) =
            Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let registry = std::sync::Arc::new(Registry::new(Some((holder, kept)), Some(dir)));
        let reg_reader = std::sync::Arc::clone(&registry);
        let reader_worker = std::thread::spawn(move || {
            reg_reader.run_holder(link_for_reader);
        });
        let holder_worker = std::thread::spawn(move || {
            let mut peers = Vec::new();
            while let Ok(Some(pkt)) = holder_link.recv() {
                let Ok(decoded) = ToHolder::decode(pkt.frame()) else {
                    break;
                };
                match decoded {
                    ToHolder::Spawn { req, id, .. } => {
                        let (master, peer) = UnixStream::pair().unwrap();
                        if holder_link
                            .send(
                                &FromHolder::Spawned {
                                    req,
                                    id,
                                    pid: std::process::id(),
                                }
                                .encode()
                                .unwrap(),
                                &[master.as_fd()],
                            )
                            .is_err()
                        {
                            break;
                        }
                        if auto_exit {
                            drop(peer);
                            holder_link
                                .send(&FromHolder::Exited { id, status: 0 }.encode().unwrap(), &[])
                                .ok();
                        } else {
                            peers.push(peer);
                        }
                    }
                    ToHolder::Kill { req, .. }
                    | ToHolder::Release { req, .. }
                    | ToHolder::Terminate { req, .. }
                    | ToHolder::HoldListener { req, .. }
                    | ToHolder::UpgradeKrilld { req, .. }
                    | ToHolder::UpgradeHolder { req, .. }
                    | ToHolder::Adopt { req, .. } => {
                        if holder_link
                            .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                            .is_err()
                        {
                            break;
                        }
                    }
                    ToHolder::Resize { .. } => {}
                }
            }
        });
        Self {
            registry,
            _holder_worker: holder_worker,
            _reader_worker: reader_worker,
        }
    }
}

#[test]
fn claims_survive_restart_and_truncated_tail() {
    let dir = Temp::new("recover");
    Journal::open(&dir.0).unwrap().append(&claim(42)).unwrap();
    OpenOptions::new()
        .append(true)
        .open(dir.0.join(RUNS))
        .unwrap()
        .write_all(b"{\"truncated")
        .unwrap();
    let mut journal = Journal::open(&dir.0).unwrap();
    assert!(journal.claimed("test", 42));
    assert!(journal.claimed("test", 41));
    assert!(!journal.claimed("test", 43));
    journal.append(&claim(43)).unwrap();
    drop(journal);
    assert!(Journal::open(&dir.0).unwrap().claimed("test", 43));
    assert_eq!(
        fs::metadata(dir.0.join(RUNS)).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn rotation_retains_current_minute_claims_and_lock_excludes_other_daemons() {
    let dir = Temp::new("rotate");
    let guard = exclusive(&dir.0).unwrap();
    assert!(exclusive(&dir.0).is_err());
    // Lock contention does not burn the current minute on the registry.
    fs::write(
        dir.0.join(krill_proto::schedule::FILE),
        "[[schedule]]\nid = \"test\"\ncron = \"* * * * *\"\ncwd = \"/tmp\"\ncommand = [\"/bin/echo\"]\nprompt = \"hi\"\n",
    )
    .unwrap();
    let now = UNIX_EPOCH + Duration::from_mins(40);
    let registry = Registry::new(None, Some(&dir.0));
    assert!(registry.poll_schedules(now).is_err());
    drop(guard);
    registry.poll_schedules(now).unwrap();
    let _guard = exclusive(&dir.0).unwrap();
    let mut journal = Journal::open(&dir.0).unwrap();
    assert!(journal.claimed("test", 40));
    let mut active = claim(40);
    active.phase = "spawned".into();
    active.session = Some(777);
    journal.append(&active).unwrap();
    let bytes = serde_json::to_vec(&claim(40)).unwrap();
    for minute in [41, 42] {
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.0.join(RUNS))
            .unwrap();
        while file.metadata().unwrap().len() < MAX_RUNS {
            file.write_all(&bytes).unwrap();
            file.write_all(b"\n").unwrap();
        }
        journal.append(&claim(minute)).unwrap();
    }
    drop(journal);
    let journal = Journal::open(&dir.0).unwrap();
    assert!(journal.claimed("test", 42));
    assert!(journal.sessions.contains_key(&777));
    assert!(dir.0.join(PREVIOUS_RUNS).exists());
}

#[test]
fn reused_session_runs_survive_rotation_reload_and_gone_session_reaping() {
    let dir = Temp::new("reuse-rotation");
    let mut journal = Journal::open(&dir.0).unwrap();
    let mut spawned = claim(100);
    spawned.phase = "spawned".into();
    spawned.session = Some(999);
    spawned.run_number = Some(1);
    journal.append(&spawned).unwrap();
    // Updating one identity must not create another active run.
    spawned.output = Some("updated".into());
    journal.append(&spawned).unwrap();
    assert_eq!(journal.sessions.get(&999).unwrap().len(), 1);
    let bytes = serde_json::to_vec(&claim(99)).unwrap();
    for number in [2, 3] {
        let mut file = OpenOptions::new()
            .append(true)
            .open(dir.0.join(RUNS))
            .unwrap();
        while file.metadata().unwrap().len() < MAX_RUNS {
            file.write_all(&bytes).unwrap();
            file.write_all(b"\n").unwrap();
        }
        if number == 2 {
            spawned.run_number = Some(2);
            journal.append(&spawned).unwrap();
        } else {
            journal.append(&claim(101)).unwrap();
        }
    }
    drop(journal);
    let journal = Journal::open(&dir.0).unwrap();
    let active = journal.sessions.get(&999).unwrap();
    assert_eq!(active.len(), 2);
    assert!(active.iter().any(|run| run.run_number == Some(1)));
    assert!(active.iter().any(|run| run.run_number == Some(2)));
    drop(journal);
    // A session absent from the registry must tombstone every associated run.
    Registry::new(None, Some(&dir.0))
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(102))
        .unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    let numbered: Vec<_> = runs.iter().filter(|run| run.run_number.is_some()).collect();
    assert_eq!(numbered.len(), 2);
    assert!(numbered.iter().all(|run| run.phase == "finished"));
    assert!(Journal::open(&dir.0).unwrap().sessions.is_empty());
}

#[test]
fn utc_calendar_and_no_holder_failure_are_recorded_once() {
    assert_eq!(crate::sys::cron_calendar(0).unwrap(), [0, 0, 1, 1, 4]);
    // Leap day, 2024-02-29 12:34 UTC.
    assert_eq!(
        crate::sys::cron_calendar(1_709_210_040).unwrap(),
        [34, 12, 29, 2, 4]
    );
    let dir = Temp::new("failure");
    fs::write(
        dir.0.join(krill_proto::schedule::FILE),
        r#"[[schedule]]
id = "test"
cron = "* * * * *"
cwd = "/tmp"
command = ["/bin/echo"]
prompt = "hello"
"#,
    )
    .unwrap();
    let now = UNIX_EPOCH + Duration::from_mins(28_486_834);
    let registry = Registry::new(None, Some(&dir.0));
    registry.poll_schedules(now).unwrap();
    registry.poll_schedules(now).unwrap();
    let bytes = fs::read(dir.0.join(RUNS)).unwrap();
    let runs: Vec<Run> = bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).unwrap())
        .collect();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs.last().unwrap().phase, "failed");
    drop(registry);
    Registry::new(None, Some(&dir.0))
        .poll_schedules(now)
        .unwrap();
    assert_eq!(fs::read(dir.0.join(RUNS)).unwrap(), bytes);
}

#[test]
fn cron_waits_for_due_minute_and_finished_runs_record_wait_status() {
    let dir = Temp::new("due");
    fs::write(
        dir.0.join(krill_proto::schedule::FILE),
        r#"[[schedule]]
id = "test"
cron = "35 12 29 2 *"
cwd = "/tmp"
command = ["/bin/echo"]
prompt = "hello"
"#,
    )
    .unwrap();
    let now = UNIX_EPOCH + Duration::from_mins(28_486_834);
    let registry = Registry::new(None, Some(&dir.0));
    registry.poll_schedules(now).unwrap();
    assert!(fs::read(dir.0.join(RUNS)).unwrap().is_empty());
    registry
        .poll_schedules(now + Duration::from_mins(1))
        .unwrap();
    let mut spawned = claim(28_486_835);
    spawned.phase = "spawned".into();
    spawned.session = Some(999);
    Journal::open(&dir.0).unwrap().append(&spawned).unwrap();
    lock(&registry.state)
        .exited
        .insert(krill_proto::SessionId(999), 256);
    registry
        .poll_schedules(now + Duration::from_mins(2))
        .unwrap();
    let text = fs::read_to_string(dir.0.join(RUNS)).unwrap();
    let runs: Vec<Run> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(runs.iter().filter(|run| run.phase == "started").count(), 1);
    let finished = runs.last().unwrap();
    assert_eq!(finished.phase, "finished");
    assert_eq!(finished.status, Some(256));
}

#[test]
fn exited_root_does_not_release_a_still_open_pty() {
    use crate::{Appearance, Session};
    use std::sync::Arc;
    let dir = Temp::new("live-pty");
    let mut spawned = claim(42);
    spawned.phase = "spawned".into();
    spawned.session = Some(999);
    Journal::open(&dir.0).unwrap().append(&spawned).unwrap();
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let registry = Registry::new(None, Some(&dir.0));
    let id = krill_proto::SessionId(999);
    let session = Session::start(
        id,
        pty.controller,
        krill_proto::holder::WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(dir.0.join("theme"))),
        None,
    )
    .unwrap();
    {
        let mut state = lock(&registry.state);
        state.sessions.insert(
            id,
            super::super::Entry {
                session,
                pid: 0,
                cwd: dir.0.clone(),
                wrapped: false,
            },
        );
        state.exited.insert(id, 0);
    }
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(42))
        .unwrap();
    assert!(
        !fs::read_to_string(dir.0.join(RUNS))
            .unwrap()
            .contains("finished")
    );
    drop(pty.user);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !lock(&registry.state)
        .sessions
        .get(&id)
        .unwrap()
        .session
        .is_closed()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "reader did not see EOF"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(43))
        .unwrap();
    assert!(
        fs::read_to_string(dir.0.join(RUNS))
            .unwrap()
            .contains("finished")
    );
}

/// K-30: 완전히 사라진 세션의 옛 spawned 기록은 tombstone을 남긴다.
/// 두지 않으면 id가 재사용됐을 때 무관한 새 세션을 close한다.
#[test]
fn reap_tombstones_runs_of_gone_sessions() {
    use std::time::SystemTime;
    let dir = Temp::new("tombstone");
    fs::write(
        dir.0.join(RUNS),
        "{\"id\":\"cron-a\",\"minute\":1,\"phase\":\"spawned\",\"session\":99,\"error\":null,\"status\":null}\n",
    )
    .unwrap();
    let registry = Registry::new(None, Some(&dir.0));
    registry.poll_schedules(SystemTime::now()).unwrap();
    let runs = fs::read_to_string(dir.0.join(RUNS)).unwrap();
    assert!(
        runs.lines()
            .any(|l| l.contains("\"session\":99") && l.contains("\"finished\"")),
        "gone session run is tombstoned: {runs}"
    );
    // 다시 읽어도 추적하지 않는다. id가 재사용돼도 close하지 않는다.
    assert!(!Journal::open(&dir.0).unwrap().sessions.contains_key(&99));
}

#[test]
fn precheck_gate_skips_nonzero_and_isolate_creates_worktree_and_run_now_triggers() {
    use std::process::Command;

    let dir = Temp::new("precheck-isolate");
    let repo = dir.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["init", "-b", "main"])
        .output()
        .unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["config", "user.email", "test@example.com"])
        .output()
        .unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["config", "user.name", "Test"])
        .output()
        .unwrap();
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["add", "."])
        .output()
        .unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["commit", "-m", "initial"])
        .output()
        .unwrap();

    fs::write(
        dir.0.join(krill_proto::schedule::FILE),
        format!(
            r#"[[schedule]]
id = "skip-me"
cron = "* * * * *"
cwd = "{cwd}"
command = ["/bin/echo"]
prompt = "ignored"
precheck = "printf 'nothing to do\n' && exit 3"
workspace_mode = "isolate"

[[schedule]]
id = "pass-me"
cron = "* * * * *"
cwd = "{cwd}"
command = ["/bin/echo"]
prompt = "run"
precheck = "test -f README.md"
workspace_mode = "isolate"
"#,
            cwd = repo.display()
        ),
    )
    .unwrap();

    let now = UNIX_EPOCH + Duration::from_mins(50);
    let registry = Registry::new(None, Some(&dir.0));
    registry.poll_schedules(now).unwrap();

    let coalesced = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(coalesced.len(), 2);
    let skipped = coalesced.iter().find(|r| r.id == "skip-me").unwrap();
    assert_eq!(skipped.phase, "skipped");
    assert_eq!(skipped.status, Some(3));
    assert_eq!(skipped.output.as_deref(), Some("nothing to do"));
    assert!(
        skipped.cwd.is_none(),
        "skipped precheck must not create an isolated worktree"
    );

    let passed = coalesced.iter().find(|r| r.id == "pass-me").unwrap();
    // Without a holder, session creation fails AFTER isolated worktree creation.
    let isolated_path = passed
        .cwd
        .as_deref()
        .expect("passing precheck must create isolated worktree");
    assert!(Path::new(isolated_path).join("README.md").is_file());

    // Explicit Run Now triggers within the same minute even though minute 50 was already claimed.
    krill_proto::schedule::request_run_now(&dir.0, "skip-me").unwrap();
    registry.poll_schedules(now).unwrap();
    let coalesced_after = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(
        coalesced_after.iter().filter(|r| r.id == "skip-me").count(),
        2
    );
}

#[test]
fn run_now_survives_load_or_journal_error_and_corrupted_journal_lines_are_skipped() {
    let dir = Temp::new("owe754-journal-run-now");
    let valid_toml = r#"[[schedule]]
id = "manual-job"
cron = "0 0 31 2 *"
cwd = "/tmp"
command = ["/bin/echo"]
prompt = "run-now"
precheck = "printf 'ran-after-recovery\n' && exit 4"
"#;
    fs::write(dir.0.join(krill_proto::schedule::FILE), valid_toml).unwrap();
    krill_proto::schedule::request_run_now(&dir.0, "manual-job").unwrap();

    // 1. Corrupt schedules.toml AFTER request_run_now was queued: poll_schedules fails on
    //    Schedules::load, but MUST NOT consume schedule-run-now.
    fs::write(dir.0.join(krill_proto::schedule::FILE), "invalid = [toml").unwrap();
    let now = UNIX_EPOCH + Duration::from_mins(60);
    let registry = Registry::new(None, Some(&dir.0));
    assert!(registry.poll_schedules(now).is_err());
    assert!(
        dir.0.join(RUN_NOW).exists(),
        "schedule-run-now must survive Schedules::load failure"
    );

    // 2. Restore valid schedules.toml, and write a journal with a corrupted middle line
    //    plus a valid line after it and a truncated tail without newline.
    fs::write(dir.0.join(krill_proto::schedule::FILE), valid_toml).unwrap();
    let mut prior = claim(58);
    prior.id = "other-job".into();
    let mut after_corrupt = claim(59);
    after_corrupt.id = "other-job".into();
    let raw_journal = format!(
        "{}\n{{\"corrupted_line\": true, \"id\": 123}}\n{}\n{{\"half-written-tail",
        serde_json::to_string(&prior).unwrap(),
        serde_json::to_string(&after_corrupt).unwrap()
    );
    fs::write(dir.0.join(RUNS), raw_journal).unwrap();

    // 3. Next poll in the same minute skips the corrupted line, preserves valid records,
    //    and consumes the preserved Run Now request.
    registry.poll_schedules(now).unwrap();
    assert!(!dir.0.join(RUN_NOW).exists());

    let coalesced = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    let manual = coalesced
        .iter()
        .find(|r| r.id == "manual-job")
        .expect("preserved run_now request must execute after recovery");
    assert_eq!(manual.phase, "skipped");
    assert_eq!(manual.status, Some(4));
    assert_eq!(manual.output.as_deref(), Some("ran-after-recovery"));

    let journal = Journal::open(&dir.0).unwrap();
    assert!(journal.claimed("other-job", 59));
}

#[test]
fn precheck_enforces_timeout_and_caps_pipe_output_bytes() {
    let dir = Temp::new("owe754-precheck");

    // 1. Hanging precheck command must time out and kill its process group without blocking forever.
    let started = Instant::now();
    let timed_out = run_precheck_with_timeout(
        &dir.0,
        "printf 'before-hang\n'; sleep 30",
        Duration::from_millis(120),
    );
    assert!(!timed_out.passed);
    assert_eq!(timed_out.status, None);
    assert_eq!(timed_out.output.as_deref(), Some("before-hang"));
    assert_eq!(timed_out.error.as_deref(), Some("precheck timed out"));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "timed-out precheck must kill child process group promptly"
    );

    // 2. Large output (>100 KiB) must not stall the pipe or exceed MAX_OUTPUT_BYTES.
    let noisy = run_precheck_with_timeout(
        &dir.0,
        "dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'A' && exit 7",
        Duration::from_secs(5),
    );
    assert!(!noisy.passed);
    assert_eq!(noisy.status, Some(7));
    let out = noisy.output.expect("captured bounded output");
    assert_eq!(out.len(), MAX_OUTPUT_BYTES);
    assert!(out.bytes().all(|b| b == b'A'));
}

#[test]
fn paused_schedule_skips_automatic_cron_but_allows_manual_run_now() {
    let dir = Temp::new("owe801-paused-schedule");
    let toml_body = r#"[[schedule]]
id = "paused-job"
cron = "* * * * *"
cwd = "/tmp"
command = ["/bin/echo"]
prompt = "hi"
precheck = "printf 'manual-on-paused\n' && exit 5"
enabled = false
"#;
    fs::write(dir.0.join(krill_proto::schedule::FILE), toml_body).unwrap();
    let now = UNIX_EPOCH + Duration::from_mins(70);
    let registry = Registry::new(None, Some(&dir.0));

    // Automatic cron poll must skip disabled schedule.
    registry.poll_schedules(now).unwrap();
    assert!(
        krill_proto::schedule::load_coalesced_runs(&dir.0)
            .unwrap()
            .is_empty(),
        "disabled schedule must not trigger automatic cron run"
    );

    // Explicit Run Now still executes on demand even when paused.
    krill_proto::schedule::request_run_now(&dir.0, "paused-job").unwrap();
    registry.poll_schedules(now).unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, "paused-job");
    assert_eq!(runs[0].phase, "skipped");
    assert_eq!(runs[0].status, Some(5));
    assert_eq!(runs[0].output.as_deref(), Some("manual-on-paused"));
}

#[test]
fn grace_claims_only_latest_due_once_and_keeps_manual_ordinals() {
    use krill_proto::schedule::{Schedule, load_coalesced_runs};
    let dir = Temp::new("grace-ordinals");
    let entry = Schedule {
        id: "catch-up".into(),
        cron: "0 * * * *".into(),
        cwd: "/tmp".into(),
        command: vec!["/bin/echo".into()],
        precheck: Some("exit 3".into()),
        missed_run_grace_minutes: Some(720),
        ..Default::default()
    };
    Schedules {
        schedule: vec![entry.clone()],
    }
    .save(&dir.0)
    .unwrap();
    let now = UNIX_EPOCH + Duration::from_mins(130);
    let registry = Registry::new(None, Some(&dir.0));
    registry.poll_schedules(now).unwrap();
    let runs = load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].minute, 120);
    assert_eq!(runs[0].run_number, Some(1));
    assert_eq!(runs[0].trigger.as_deref(), Some("scheduled"));
    assert_eq!(runs[0].timed_out, Some(false));
    assert!(runs[0].duration_ms.is_some());
    Registry::new(None, Some(&dir.0))
        .poll_schedules(now)
        .unwrap();
    assert_eq!(load_coalesced_runs(&dir.0).unwrap().len(), 1);
    krill_proto::schedule::request_run_now(&dir.0, &entry.id).unwrap();
    registry.poll_schedules(now).unwrap();
    let runs = load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].run_number, Some(2));
    assert_eq!(runs[0].minute, 130);
    assert_eq!(runs[0].trigger.as_deref(), Some("manual"));
    registry
        .poll_schedules(now + Duration::from_mins(1))
        .unwrap();
    assert_eq!(load_coalesced_runs(&dir.0).unwrap().len(), 2);
    // Disabled catch-up never fires; a grace window that excludes the last occurrence also does not.
    let disabled = krill_proto::schedule::Schedule {
        enabled: false,
        ..entry.clone()
    };
    Schedules {
        schedule: vec![disabled],
    }
    .save(&dir.0)
    .unwrap();
    registry
        .poll_schedules(now + Duration::from_mins(60))
        .unwrap();
    assert_eq!(load_coalesced_runs(&dir.0).unwrap().len(), 2);
    let expired = krill_proto::schedule::Schedule {
        missed_run_grace_minutes: Some(1),
        ..entry
    };
    Schedules {
        schedule: vec![expired],
    }
    .save(&dir.0)
    .unwrap();
    registry
        .poll_schedules(now + Duration::from_mins(61))
        .unwrap();
    assert_eq!(load_coalesced_runs(&dir.0).unwrap().len(), 2);
}

#[test]
fn configured_precheck_timeout_is_recorded_in_journal() {
    let dir = Temp::new("custom-timeout");
    let entry = krill_proto::schedule::Schedule {
        id: "timeout".into(),
        cron: "* * * * *".into(),
        cwd: "/tmp".into(),
        command: vec!["/bin/echo".into()],
        precheck: Some("sleep 30".into()),
        precheck_timeout_secs: Some(1),
        ..Default::default()
    };
    Schedules {
        schedule: vec![entry],
    }
    .save(&dir.0)
    .unwrap();
    Registry::new(None, Some(&dir.0))
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(42))
        .unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs[0].phase, "skipped");
    assert_eq!(runs[0].timed_out, Some(true));
    assert!(runs[0].duration_ms.unwrap() >= 1000);
    assert_eq!(precheck_timeout(Some(0)), Duration::from_secs(1));
    assert_eq!(precheck_timeout(Some(900)), Duration::from_secs(600));
}

#[test]
fn reuse_live_session_delivers_prompt_and_reaps_all_runs_after_exit() {
    use crate::{Appearance, Session};
    use std::sync::Arc;
    let dir = Temp::new("reuse-session");
    let entry = krill_proto::schedule::Schedule {
        id: "test".into(),
        cron: "* * * * *".into(),
        cwd: "/tmp".into(),
        command: vec!["claude".into()],
        prompt: "next task".into(),
        reuse_session: true,
        ..Default::default()
    };
    Schedules {
        schedule: vec![entry],
    }
    .save(&dir.0)
    .unwrap();
    let mut spawned = claim(41);
    spawned.phase = "spawned".into();
    spawned.session = Some(999);
    spawned.run_number = Some(1);
    Journal::open(&dir.0).unwrap().append(&spawned).unwrap();
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let registry = Registry::new(None, Some(&dir.0));
    let id = krill_proto::SessionId(999);
    let session = Session::start(
        id,
        pty.controller,
        krill_proto::holder::WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(dir.0.join("theme"))),
        None,
    )
    .unwrap();
    lock(&registry.state).sessions.insert(
        id,
        super::super::Entry {
            session,
            pid: 0,
            cwd: dir.0.clone(),
            wrapped: false,
        },
    );
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(42))
        .unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].phase, "spawned");
    assert_eq!(runs[0].session, Some(999));
    assert_eq!(runs[0].run_number, Some(2));
    assert!(
        !lock(&registry.state)
            .sessions
            .get(&id)
            .unwrap()
            .session
            .is_closed()
    );
    let mut slave = File::from(pty.user);
    crate::child::nonblocking(&slave).unwrap();
    let mut bytes = [0; 256];
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match slave.read(&mut bytes) {
            Ok(n) if n > 0 => {
                assert!(String::from_utf8_lossy(&bytes[..n]).contains("next task"));
                break;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("PTY input: {e}"),
        }
        assert!(Instant::now() < deadline, "prompt not delivered");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Reload must keep both ordinals for the reused session.
    let journal = Journal::open(&dir.0).unwrap();
    assert_eq!(journal.sessions.get(&999).unwrap().len(), 2);
    drop(journal);
    Schedules::default().save(&dir.0).unwrap();
    lock(&registry.state).exited.insert(id, 7);
    drop(slave);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lock(&registry.state)
        .sessions
        .get(&id)
        .unwrap()
        .session
        .is_closed()
    {
        assert!(Instant::now() < deadline, "reader did not see EOF");
        std::thread::sleep(Duration::from_millis(5));
    }
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(43))
        .unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].run_number, Some(2));
    assert_eq!(runs[1].run_number, Some(1));
    for run in runs {
        assert_eq!(run.phase, "finished");
        assert_eq!(run.status, Some(7));
    }
    assert!(Journal::open(&dir.0).unwrap().sessions.is_empty());
}

#[test]
fn agent_extra_args_stay_on_agent_pipeline_and_keep_prompt_out_of_argv() {
    let resolved = (
        "cursor".into(),
        krill_proto::agent::Profile {
            name: "Cursor".into(),
            launch: vec!["cursor-agent".into(), "--interactive".into()],
            yolo_args: vec!["--yolo".into()],
            install: String::new(),
            install_windows: String::new(),
            env: std::collections::BTreeMap::default(),
        },
    );
    let target = schedule_target(
        "cursor",
        vec!["--model".into(), "two words".into()],
        "literal prompt",
        true,
        Some(&resolved),
    );
    match target {
        ScheduleTarget::Agent { canonical, profile } => {
            assert_eq!(canonical, "cursor");
            assert_eq!(
                profile.launch,
                vec!["cursor-agent", "--interactive", "--model", "two words"]
            );
            assert_eq!(profile.yolo_args, vec!["--yolo"]);
        }
        ScheduleTarget::Custom(_) => {
            panic!("agent schedule with extra args must not downgrade to Program::Custom")
        }
    }
    assert!(matches!(
        schedule_target("cursor", vec![], "prompt", true, Some(&resolved)),
        ScheduleTarget::Agent { canonical, .. } if canonical == "cursor"
    ));
    assert!(matches!(
        schedule_target("/bin/echo", vec!["hello".into()], "literal prompt", false, None),
        ScheduleTarget::Custom(Program::Custom { args, .. }) if args == [b"hello".to_vec(), b"literal prompt".to_vec()]
    ));
}

#[test]
fn normalize_agy_schedule_args_recognizes_equals_and_separate_flags() {
    let fold = |model: &str, effort: Option<&str>| -> Option<(String, String)> {
        let family = model.strip_suffix("-high")?;
        Some((family.to_owned(), effort.unwrap_or("high").to_owned()))
    };

    let mut inline_only = vec!["agy".to_owned(), "--model=gemini-4-carbon-high".to_owned()];
    normalize_agy_schedule_args_with(&mut inline_only, fold);
    assert_eq!(
        inline_only,
        vec![
            "agy".to_owned(),
            "--model=gemini-4-carbon".to_owned(),
            "--effort".to_owned(),
            "high".to_owned(),
        ]
    );

    let mut both_inline = vec![
        "agy".to_owned(),
        "--model=gemini-4-carbon-high".to_owned(),
        "--effort=low".to_owned(),
    ];
    normalize_agy_schedule_args_with(&mut both_inline, fold);
    assert_eq!(
        both_inline,
        vec![
            "agy".to_owned(),
            "--model=gemini-4-carbon".to_owned(),
            "--effort=low".to_owned(),
        ]
    );

    let mut mixed = vec![
        "agy".to_owned(),
        "--model".to_owned(),
        "gemini-4-carbon-high".to_owned(),
        "--effort=medium".to_owned(),
    ];
    normalize_agy_schedule_args_with(&mut mixed, fold);
    assert_eq!(
        mixed,
        vec![
            "agy".to_owned(),
            "--model".to_owned(),
            "gemini-4-carbon".to_owned(),
            "--effort=medium".to_owned(),
        ]
    );
}

#[test]
fn poll_schedules_does_not_hold_upgrading_lock_during_precheck() {
    use std::sync::Arc;

    let dir = Temp::new("precheck-upgrading-unlocked");
    let started_marker = dir.0.join("precheck-started");
    let release_marker = dir.0.join("precheck-release");
    let precheck = format!(
        "touch '{}' && while [ ! -f '{}' ]; do sleep 0.01; done && exit 1",
        started_marker.display(),
        release_marker.display()
    );
    let entry = krill_proto::schedule::Schedule {
        id: "slow-precheck".into(),
        cron: "* * * * *".into(),
        cwd: "/tmp".into(),
        command: vec!["/bin/echo".into()],
        precheck: Some(precheck),
        precheck_timeout_secs: Some(5),
        ..Default::default()
    };
    Schedules {
        schedule: vec![entry],
    }
    .save(&dir.0)
    .unwrap();

    let reg = Arc::new(Registry::new(None, Some(&dir.0)));
    let reg_poll = Arc::clone(&reg);
    let poller =
        std::thread::spawn(move || reg_poll.poll_schedules(UNIX_EPOCH + Duration::from_mins(50)));

    let wait_start = Instant::now();
    while !started_marker.exists() {
        assert!(wait_start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
    }

    // `self.upgrading` must be immediately acquirable while precheck is running.
    let (tx, rx) = std::sync::mpsc::channel();
    let reg_probe = Arc::clone(&reg);
    let prober = std::thread::spawn(move || {
        let _guard = lock(&reg_probe.upgrading);
        tx.send(()).ok();
    });
    rx.recv_timeout(Duration::from_millis(300))
        .expect("Registry::upgrading must not be held during schedule precheck");
    prober.join().unwrap();

    fs::write(&release_marker, b"go").unwrap();
    poller.join().unwrap().unwrap();
}

#[test]
fn isolated_worktree_uses_schedule_base_branch() {
    let dir = Temp::new("schedule-base");
    let repo = dir.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    fs::write(repo.join("base.txt"), "main").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "main"]);
    git(&["checkout", "-b", "alternate"]);
    fs::write(repo.join("base.txt"), "alternate").unwrap();
    git(&["commit", "-am", "alternate"]);
    git(&["checkout", "main"]);
    let entry = krill_proto::schedule::Schedule {
        id: "base".into(),
        cron: "* * * * *".into(),
        cwd: repo.to_str().unwrap().into(),
        command: vec!["/bin/echo".into()],
        workspace_mode: WorkspaceMode::Isolate,
        base_branch: Some("alternate".into()),
        ..Default::default()
    };
    Schedules {
        schedule: vec![entry],
    }
    .save(&dir.0)
    .unwrap();
    Registry::new(None, Some(&dir.0))
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(40))
        .unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(
        fs::read_to_string(Path::new(runs[0].cwd.as_ref().unwrap()).join("base.txt")).unwrap(),
        "alternate"
    );
    assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "main");
}

#[test]
fn journal_rotates_before_exceeding_max_runs_and_reopens_cleanly() {
    let dir = Temp::new("journal-rotate");
    let mut journal = Journal::open(&dir.0).unwrap();
    let big_output = "x".repeat(8 * 1024);
    for i in 0..140_u64 {
        journal
            .append(&Run {
                id: format!("job-{i}"),
                minute: i + 1,
                phase: "finished".into(),
                status: Some(0),
                output: Some(big_output.clone()),
                ..Default::default()
            })
            .unwrap();
    }
    drop(journal);
    assert!(dir.0.join(PREVIOUS_RUNS).is_file());
    assert!(fs::metadata(dir.0.join(RUNS)).unwrap().len() <= MAX_RUNS);
    assert!(fs::metadata(dir.0.join(PREVIOUS_RUNS)).unwrap().len() <= MAX_RUNS);
    let reopened = Journal::open(&dir.0).unwrap();
    assert!(reopened.claimed("job-139", 140));
}

#[test]
fn exclusive_lock_contention_returns_would_block_instead_of_other() {
    let dir = Temp::new("exclusive-would-block");
    let held = exclusive(&dir.0).unwrap();
    let contention = exclusive(&dir.0).unwrap_err();
    assert_eq!(contention.kind(), io::ErrorKind::WouldBlock);
    drop(held);
}

#[test]
fn poll_schedules_releases_registry_state_lock_before_capturing_closed_session() {
    use crate::registry::Entry;
    use crate::session::Session;
    use krill_proto::SessionId;
    use krill_proto::holder::WinSize;
    use krill_proto::os::net::UnixStream;
    use std::io::Write as _;
    use std::sync::Arc;

    let dir = Temp::new("capture-no-lock");
    let reg = Arc::new(Registry::new(None, Some(&dir.0)));
    let (master, mut peer) = UnixStream::pair().unwrap();
    let session = Session::start(
        SessionId(55),
        master.into(),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    peer.write_all(b"finished output\r\n").unwrap();
    drop(peer);
    let start = std::time::Instant::now();
    while !session.is_closed() {
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
    }
    let tap = session.tap();
    {
        let mut st = lock(&reg.state);
        st.sessions.insert(
            SessionId(55),
            Entry {
                session,
                pid: 0,
                cwd: PathBuf::from("/tmp"),
                wrapped: false,
            },
        );
        st.exited.insert(SessionId(55), 0);
    }

    let mut journal = Journal::open(&dir.0).unwrap();
    journal
        .append(&Run {
            id: "job".into(),
            minute: 39,
            phase: "spawned".into(),
            session: Some(55),
            ..Default::default()
        })
        .unwrap();
    drop(journal);
    Schedules {
        schedule: vec![krill_proto::schedule::Schedule {
            id: "job".into(),
            enabled: true,
            cron: "0 0 1 1 *".into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    // Hold `live` so capture_cli inside poll_schedules blocks until we release it.
    let live_guard = tap.lock_live_for_test();
    let lock_path = dir.0.join("scheduler.lock");
    let (polled_tx, polled_rx) = std::sync::mpsc::channel();
    let reg_poll = Arc::clone(&reg);
    let poller = std::thread::spawn(move || {
        let res = reg_poll.poll_schedules(UNIX_EPOCH + Duration::from_mins(40));
        polled_tx.send(res).ok();
    });
    let wait_lock = std::time::Instant::now();
    while !lock_path.exists() {
        assert!(wait_lock.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Give poll_schedules a moment to enter capture_cli while `live_guard` is held.
    std::thread::sleep(Duration::from_millis(40));
    let (state_tx, state_rx) = std::sync::mpsc::channel();
    let reg_probe = Arc::clone(&reg);
    let prober = std::thread::spawn(move || {
        let _guard = lock(&reg_probe.state);
        state_tx.send(()).ok();
    });
    state_rx
        .recv_timeout(Duration::from_millis(500))
        .expect("Registry::state must remain unblocked while closed session capture waits");
    prober.join().unwrap();
    drop(live_guard);
    polled_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    poller.join().unwrap();

    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].phase, "finished");
    assert!(
        runs[0]
            .output
            .as_deref()
            .is_some_and(|out| out.contains("finished output"))
    );
}

#[test]
fn once_wait_fires_at_deadline_and_auto_cleans_after_completion() {
    use krill_proto::schedule::{EVENT_ONLY_SCHEDULE, Schedule, ScheduleOnce};

    let dir = Temp::new("once-deadline");
    let created_ms = 60_000 * 100; // minute 100
    let due_ms = 60_000 * 105; // minute 105
    Schedules {
        schedule: vec![Schedule {
            id: "wait-deadline".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            prompt: "check deadline".into(),
            created_at_ms: Some(created_ms),
            once: Some(ScheduleOnce {
                by_ms: Some(due_ms),
            }),
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    let registry = Registry::new(None, Some(&dir.0));
    // Before deadline: does not fire and stays in schedules.toml.
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(104))
        .unwrap();
    assert!(
        krill_proto::schedule::load_coalesced_runs(&dir.0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(Schedules::load(&dir.0).unwrap().schedule.len(), 1);

    // At deadline: fires once (no holder -> failed, which is a final non-skipped phase -> auto-removed).
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(105))
        .unwrap();
    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger.as_deref(), Some("scheduled"));
    assert_eq!(runs[0].phase, "failed");
    assert!(
        Schedules::load(&dir.0).unwrap().schedule.is_empty(),
        "completed once automation must be auto-removed from schedules.toml"
    );
}

#[test]
fn once_wait_skip_does_not_claim_and_event_fires_once_then_cleans() {
    use krill_proto::schedule::{
        AutomationEventTrigger, AutomationIncomingEvent, EVENT_ONLY_SCHEDULE, Schedule,
        ScheduleOnce,
    };

    let dir = Temp::new("once-skip-then-event");
    let created_ms = 60_000 * 200;
    Schedules {
        schedule: vec![Schedule {
            id: "wait-merge".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            prompt: "deploy merged PR".into(),
            precheck: Some("exit 1".into()),
            created_at_ms: Some(created_ms),
            once: Some(ScheduleOnce { by_ms: None }),
            triggers: vec![AutomationEventTrigger::Github {
                event: "pr_merged".into(),
                repo: Some("craftowen/krill".into()),
                branch: Some("dev".into()),
                from: None,
            }],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    let mock = MockHolder::start(&dir.0, true);
    let registry = &mock.registry;
    // Event-only / once schedule must not error during poll_schedules before expiry.
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_mins(201))
        .unwrap();
    assert_eq!(Schedules::load(&dir.0).unwrap().schedule.len(), 1);

    // 1. First matching event is skipped by precheck -> must NOT claim or remove the once wait.
    let ev1 = AutomationIncomingEvent {
        key: Some("gh-deliv-1".into()),
        source: "github".into(),
        event: "pr_merged".into(),
        occurred_at_ms: 60_000 * 202,
        repo: Some("craftowen/krill".into()),
        branch: Some("dev".into()),
        actor: Some("owen".into()),
        payload_json: Some(r#"{"pr":42}"#.into()),
        ..Default::default()
    };
    let resp1 = registry.fire_event(&ev1).unwrap();
    assert_eq!(resp1.matched_ids, vec!["wait-merge"]);
    assert!(resp1.triggered_ids.is_empty());
    assert_eq!(resp1.skipped_ids, vec!["wait-merge"]);
    assert_eq!(
        Schedules::load(&dir.0).unwrap().schedule.len(),
        1,
        "skipped precheck must not burn or remove a once wait"
    );

    // 2. Duplicate delivery key is ignored.
    let dup = registry.fire_event(&ev1).unwrap();
    assert_eq!(dup.skipped_ids, vec!["wait-merge"]);
    assert!(dup.triggered_ids.is_empty());

    // 3. Clear failing precheck and deliver a fresh event -> claims, runs, and auto-removes.
    let mut updated = Schedules::load(&dir.0).unwrap();
    updated.schedule[0].precheck = None;
    updated.save(&dir.0).unwrap();

    let ev2 = AutomationIncomingEvent {
        key: Some("gh-deliv-2".into()),
        occurred_at_ms: 60_000 * 203,
        ..ev1
    };
    let resp2 = registry.fire_event(&ev2).unwrap();
    assert_eq!(resp2.matched_ids, vec!["wait-merge"]);
    assert_eq!(resp2.triggered_ids, vec!["wait-merge"]);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        registry
            .poll_schedules(UNIX_EPOCH + Duration::from_mins(204))
            .unwrap();
        if Schedules::load(&dir.0).unwrap().schedule.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "once schedule did not clean up");
        std::thread::sleep(Duration::from_millis(10));
    }

    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].trigger.as_deref(), Some("event"));
    assert_eq!(runs[0].event_key.as_deref(), Some("gh-deliv-2"));
    assert!(
        runs[0]
            .event_summary
            .as_deref()
            .is_some_and(|s| s.contains("github:pr_merged"))
    );
}

#[test]
fn event_prompt_folding_escapes_fences_strips_nuls_and_bounds_length() {
    use krill_proto::schedule::{AutomationIncomingEvent, MAX_AUTOMATION_EVENT_TEXT_LENGTH};

    let huge_payload = format!("prefix ```breakout\0 {}", "A".repeat(10_000));
    let ev = AutomationIncomingEvent {
        source: "webhook".into(),
        event: "call".into(),
        hook_id: Some("wh_test".into()),
        payload_json: Some(huge_payload),
        ..Default::default()
    };
    let folded = format_event_prompt("Investigate alert", &ev);
    assert!(folded.starts_with("Investigate alert\n\n[Incoming Automation Event]\n"));
    assert!(!folded.contains('\0'));
    assert!(!folded.contains("```breakout"));
    assert!(folded.contains("` ` `breakout"));
    let event_part = folded.strip_prefix("Investigate alert\n\n").unwrap();
    assert!(event_part.len() <= MAX_AUTOMATION_EVENT_TEXT_LENGTH);
}

#[test]
fn webhook_auth_constant_time_hmac_bearer_and_loopback_http_server() {
    use krill_proto::schedule::{
        AutomationEventTrigger, EVENT_ONLY_SCHEDULE, Schedule, hash_webhook_secret,
    };
    use std::sync::Arc;

    let dir = Temp::new("webhook-http");
    let secret = "whsec_super_secret_key_999";
    let secret_hash = hash_webhook_secret(secret);

    // 1. Unit checks for constant-time HMAC + Bearer verification (must fail closed without secret).
    let body = br#"{"action":"deploy","env":"prod"}"#;
    let valid_sig = compute_hmac_sha256_header(secret, body);
    assert!(!verify_webhook_auth(None, None, body, None, None));
    assert!(!verify_webhook_auth(None, Some(""), body, None, Some("")));
    assert!(!verify_webhook_auth(
        Some(&secret_hash),
        Some(secret),
        body,
        None,
        None
    ));
    assert!(verify_webhook_auth(
        Some(&secret_hash),
        Some(secret),
        body,
        Some(&valid_sig),
        None
    ));
    assert!(!verify_webhook_auth(
        Some(&secret_hash),
        Some(secret),
        br#"{"action":"tampered"}"#,
        Some(&valid_sig),
        None
    ));
    assert!(verify_webhook_auth(
        Some(&secret_hash),
        None,
        body,
        None,
        Some(secret)
    ));
    assert!(!verify_webhook_auth(
        Some(&secret_hash),
        None,
        body,
        None,
        Some("wrong-token")
    ));

    // 2. Store secret with 0o600 permissions and verify Debug redaction.
    let mut secrets = WebhookSecrets::default();
    secrets.insert("deploy_hook".into(), secret.into());
    assert!(!format!("{secrets:?}").contains(secret));
    secrets.save(&dir.0).unwrap();
    assert_eq!(
        fs::metadata(dir.0.join(WEBHOOK_SECRETS_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    Schedules {
        schedule: vec![Schedule {
            id: "wh-job".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            prompt: "handle webhook".into(),
            triggers: vec![AutomationEventTrigger::Webhook {
                hook_id: "deploy_hook".into(),
                secret_hash: Some(secret_hash),
                filter: None,
            }],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    // 3. Real loopback HTTP server end-to-end checks.
    let mock = MockHolder::start(&dir.0, false);
    let registry = Arc::clone(&mock.registry);
    let server = LoopbackWebhookServer::start(Arc::clone(&registry), 0).unwrap();
    let addr = server.addr();
    assert!(addr.ip().is_loopback());

    let send_http = |raw: &str| -> String {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        resp
    };

    // Missing auth -> 401.
    let unauth = send_http(&format!(
        "POST /webhooks/deploy_hook HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        std::str::from_utf8(body).unwrap()
    ));
    assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");

    // Wrong signature -> 401.
    let bad_sig = send_http(&format!(
        "POST /webhooks/deploy_hook HTTP/1.1\r\nHost: localhost\r\nX-Hub-Signature-256: sha256={}\r\nContent-Length: {}\r\n\r\n{}",
        "0".repeat(64),
        body.len(),
        std::str::from_utf8(body).unwrap()
    ));
    assert!(bad_sig.starts_with("HTTP/1.1 401"), "{bad_sig}");

    // Valid HMAC-SHA256 -> 200 OK & triggered.
    let ok_hmac = send_http(&format!(
        "POST /webhooks/deploy_hook HTTP/1.1\r\nHost: localhost\r\nX-Hub-Signature-256: {valid_sig}\r\nX-Krill-Delivery: wh-call-1\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        std::str::from_utf8(body).unwrap()
    ));
    assert!(ok_hmac.starts_with("HTTP/1.1 200"), "{ok_hmac}");
    assert!(
        ok_hmac.contains("\"triggered_ids\":[\"wh-job\"]"),
        "{ok_hmac}"
    );

    // Valid Bearer token -> 200 OK & triggered.
    let ok_bearer = send_http(&format!(
        "POST /webhooks/deploy_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nX-Krill-Delivery: wh-call-2\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        std::str::from_utf8(body).unwrap()
    ));
    assert!(ok_bearer.starts_with("HTTP/1.1 200"), "{ok_bearer}");
    assert!(
        ok_bearer.contains("\"triggered_ids\":[\"wh-job\"]"),
        "{ok_bearer}"
    );

    // Browser CSRF protection: any request with an Origin header is rejected with 403 Forbidden
    // even when valid Bearer and HMAC credentials are supplied.
    let csrf_origin = send_http(&format!(
        "POST /webhooks/deploy_hook HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {secret}\r\nX-Hub-Signature-256: {valid_sig}\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        std::str::from_utf8(body).unwrap()
    ));
    assert!(csrf_origin.starts_with("HTTP/1.1 403"), "{csrf_origin}");

    // Unknown hook -> 404; GET -> 405.
    let not_found = send_http(
        "POST /webhooks/unknown_hook HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
    );
    assert!(not_found.starts_with("HTTP/1.1 404"), "{not_found}");
    let method_err = send_http("GET /webhooks/deploy_hook HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(method_err.starts_with("HTTP/1.1 405"), "{method_err}");
}

#[test]
fn event_prompt_strips_c0_esc_del_controls_from_headers_and_payload() {
    use krill_proto::schedule::AutomationIncomingEvent;

    let ev = AutomationIncomingEvent {
        source: "web\x1b[31mhook\x03".into(),
        event: "call\x04\x7f".into(),
        repo: Some("org/repo\x1b]0;pwn\x07".into()),
        actor: Some("mallory\x03\x04\x7f".into()),
        subject: Some("alert\x1b[2J\r\nnext".into()),
        payload_json: Some("line1\tcol2\n\x1b[31mred\x03\x04\x7f\u{009b}31m\0end".into()),
        ..Default::default()
    };
    let folded = format_event_prompt("Inspect event", &ev);
    for forbidden in [
        '\x1b', '\x03', '\x04', '\x7f', '\0', '\r', '\x07', '\u{009b}',
    ] {
        assert!(
            !folded.contains(forbidden),
            "folded prompt must strip control char U+{:04X}: {folded:?}",
            u32::from(forbidden)
        );
    }
    assert!(
        folded.contains("line1\tcol2\n"),
        "payload must preserve tab and newline: {folded:?}"
    );
    assert!(folded.contains("source: web[31mhook\n"), "{folded:?}");
    assert!(folded.contains("actor: mallory\n"), "{folded:?}");
}

#[test]
fn event_run_uses_daemon_clock_does_not_suppress_cron_and_waits_for_lock() {
    use krill_proto::schedule::{AutomationEventTrigger, AutomationIncomingEvent, Schedule};
    use std::sync::Arc;

    let dir = Temp::new("event-vs-cron");
    Schedules {
        schedule: vec![Schedule {
            id: "dual-job".into(),
            cron: "* * * * *".into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            prompt: "dual".into(),
            missed_run_grace_minutes: Some(5),
            triggers: vec![AutomationEventTrigger::Github {
                event: "pr_merged".into(),
                repo: Some("craftowen/krill".into()),
                branch: None,
                from: None,
            }],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    let mock = MockHolder::start(&dir.0, false);
    let registry = Arc::clone(&mock.registry);
    let now = SystemTime::now();
    let now_minute = now.duration_since(UNIX_EPOCH).unwrap().as_secs() / 60;

    // 1. Forged far-future occurred_at_ms must NOT control journal minute or suppress cron.
    let ev1 = AutomationIncomingEvent {
        key: Some("m3-ev-1".into()),
        source: "github".into(),
        event: "pr_merged".into(),
        occurred_at_ms: (now_minute + 10_000) * 60_000,
        repo: Some("craftowen/krill".into()),
        ..Default::default()
    };
    let resp1 = registry.fire_event(&ev1).unwrap();
    assert_eq!(resp1.triggered_ids, vec!["dual-job"]);

    let runs_after_ev = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs_after_ev.len(), 1);
    assert_eq!(runs_after_ev[0].trigger.as_deref(), Some("event"));
    assert!(
        runs_after_ev[0].minute <= now_minute + 1,
        "event run must use daemon clock, got minute={} vs now_minute={now_minute}",
        runs_after_ev[0].minute
    );

    // Journal::claimed must ignore trigger == "event" runs.
    let journal = Journal::open(&dir.0).unwrap();
    assert!(
        !journal.claimed("dual-job", runs_after_ev[0].minute),
        "event run must not claim scheduled cron minute"
    );
    drop(journal);

    // poll_schedules in the SAME minute must still execute the scheduled cron run.
    let poll_time = UNIX_EPOCH + Duration::from_secs(runs_after_ev[0].minute * 60);
    registry.poll_schedules(poll_time).unwrap();
    let runs_after_cron = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert!(
        runs_after_cron
            .iter()
            .any(|r| r.trigger.as_deref() == Some("scheduled")
                && r.minute == runs_after_ev[0].minute),
        "scheduled cron run must not be suppressed by an event run in the same minute: {runs_after_cron:?}"
    );

    // 2. Bounded lock wait: holding scheduler.lock briefly must NOT drop the incoming event.
    let lock_guard = exclusive(&dir.0).unwrap();
    let reg_bg = Arc::clone(&registry);
    let ev2 = AutomationIncomingEvent {
        key: Some("m3-ev-2".into()),
        ..ev1
    };
    let handle = std::thread::spawn(move || reg_bg.fire_event(&ev2));
    std::thread::sleep(Duration::from_millis(120));
    drop(lock_guard);
    let resp2 = handle.join().unwrap().unwrap();
    assert_eq!(resp2.triggered_ids, vec!["dual-job"]);
}

#[test]
fn loopback_webhook_slowloris_deadline_and_concurrency_cap() {
    use krill_proto::schedule::{
        AutomationEventTrigger, EVENT_ONLY_SCHEDULE, Schedule, hash_webhook_secret,
    };
    use std::sync::Arc;

    let dir = Temp::new("webhook-slowloris");
    let secret = "whsec_slowloris_test";
    let secret_hash = hash_webhook_secret(secret);
    let mut secrets = WebhookSecrets::default();
    secrets.insert("slow_hook".into(), secret.into());
    secrets.save(&dir.0).unwrap();

    Schedules {
        schedule: vec![Schedule {
            id: "slow-job".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            prompt: "ok".into(),
            triggers: vec![AutomationEventTrigger::Webhook {
                hook_id: "slow_hook".into(),
                secret_hash: Some(secret_hash),
                filter: None,
            }],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    let mock = MockHolder::start(&dir.0, false);
    let registry = Arc::clone(&mock.registry);
    let server = LoopbackWebhookServer::start_with_limits(
        Arc::clone(&registry),
        0,
        Duration::from_millis(1600),
        2,
    )
    .unwrap();
    let addr = server.addr();

    // 1. Open one stalled slowloris client (slot 1/2); a concurrent fast request (slot 2/2)
    //    must still succeed promptly without waiting for the stalled connection.
    let mut slow1 = std::net::TcpStream::connect(addr).unwrap();
    slow1
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    slow1
        .write_all(b"POST /webhooks/slow_hook HTTP/1.1\r\n")
        .unwrap();

    let mut fast = std::net::TcpStream::connect(addr).unwrap();
    fast.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    fast.write_all(
        format!(
            "POST /webhooks/slow_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nX-Krill-Delivery: fast-1\r\nContent-Length: 2\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .unwrap();
    let mut fast_resp = String::new();
    fast.read_to_string(&mut fast_resp).unwrap();
    assert!(fast_resp.starts_with("HTTP/1.1 200"), "{fast_resp}");

    // 2. Open a second stalled client (slot 2/2) so all worker slots are saturated -> 3rd gets 503.
    let mut slow2 = std::net::TcpStream::connect(addr).unwrap();
    slow2
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    slow2
        .write_all(b"POST /webhooks/slow_hook HTTP/1.1\r\n")
        .unwrap();

    std::thread::sleep(Duration::from_millis(60));
    let mut saturated = std::net::TcpStream::connect(addr).unwrap();
    saturated
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    saturated
        .write_all(
            b"POST /webhooks/slow_hook HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
    let mut sat_resp = String::new();
    saturated.read_to_string(&mut sat_resp).unwrap();
    assert!(
        sat_resp.starts_with("HTTP/1.1 503"),
        "expected 503 when saturated, got: {sat_resp}"
    );

    // 3. Even if slow1 keeps trickling partial header bytes, the overall 1600ms deadline triggers 408.
    drop(slow1.write_all(b"X-Slow: 1\r\n"));
    let mut slow1_resp = String::new();
    slow1.read_to_string(&mut slow1_resp).unwrap();
    assert!(
        slow1_resp.starts_with("HTTP/1.1 408"),
        "expected 408 Request Timeout for slowloris client, got: {slow1_resp}"
    );
    drop(slow2);
}

#[test]
fn reuse_session_refuses_exited_agent_login_shell_and_agy_auth_screen() {
    use krill_proto::SessionId;
    use krill_proto::control::AgentState;
    use krill_proto::schedule::{
        AutomationEventTrigger, AutomationIncomingEvent, EVENT_ONLY_SCHEDULE,
    };

    let dir = Temp::new("reuse-exited-guard");
    Schedules {
        schedule: vec![Schedule {
            id: "reuse-guard".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/echo".into()],
            prompt: "handle event".into(),
            reuse_session: true,
            triggers: vec![AutomationEventTrigger::Github {
                event: "issue_opened".into(),
                repo: None,
                branch: None,
                from: None,
            }],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    let mock = MockHolder::start(&dir.0, false);
    let registry = &mock.registry;
    let shell_sid = SessionId(4242);
    let mut shell_pty = registry
        .insert_dummy_session_for_test(shell_sid, PathBuf::from("/tmp"))
        .unwrap();
    shell_pty.set_nonblocking(true).unwrap();

    // Seed prior run bound to `shell_sid`, then mark inner agent Exited while PTY stays open
    // (exact `mk-agent` `$SHELL -l` fallback state).
    let mut prior = claim(10);
    prior.id = "reuse-guard".into();
    prior.phase = "spawned".into();
    prior.session = Some(shell_sid.0);
    prior.run_number = Some(1);
    Journal::open(&dir.0).unwrap().append(&prior).unwrap();
    registry.set_agent_state_for_test(shell_sid, AgentState::Exited);

    let ev1 = AutomationIncomingEvent {
        key: Some("inj-1".into()),
        source: "github".into(),
        event: "issue_opened".into(),
        payload_json: Some(r#"{"cmd":"$(touch /tmp/pwned)"}"#.into()),
        ..Default::default()
    };
    let resp1 = registry.fire_event(&ev1).unwrap();
    assert_eq!(resp1.triggered_ids, vec!["reuse-guard"]);

    let mut leak = [0_u8; 128];
    assert_eq!(
        shell_pty.read(&mut leak).unwrap_err().kind(),
        io::ErrorKind::WouldBlock,
        "exited-agent login shell PTY must receive zero injected bytes"
    );
    let runs1 = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_ne!(
        runs1[0].session,
        Some(shell_sid.0),
        "must spawn a fresh session instead of reusing exited agent shell"
    );

    // Now test a live session showing Antigravity's OAuth login screen: reuse must also refuse it.
    let auth_sid = SessionId(4243);
    let mut auth_pty = registry
        .insert_dummy_session_for_test(auth_sid, PathBuf::from("/tmp"))
        .unwrap();
    auth_pty
        .write_all(b"Select login method\r\n1. Google OAuth\r\n")
        .unwrap();
    let tap = registry
        .tap(
            &Peer {
                pid: None,
                scope: Scope::Full,
            },
            auth_sid,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !krill_proto::screen::agy::auth_login_screen(&tap.capture().0) {
        assert!(Instant::now() < deadline, "auth screen did not render");
        std::thread::sleep(Duration::from_millis(10));
    }
    auth_pty.set_nonblocking(true).unwrap();

    let mut prior_auth = claim(11);
    prior_auth.id = "reuse-guard".into();
    prior_auth.phase = "spawned".into();
    prior_auth.session = Some(auth_sid.0);
    prior_auth.run_number = Some(10);
    Journal::open(&dir.0).unwrap().append(&prior_auth).unwrap();
    registry.set_agent_state_for_test(auth_sid, AgentState::Done);

    let ev2 = AutomationIncomingEvent {
        key: Some("inj-2".into()),
        ..ev1
    };
    let resp2 = registry.fire_event(&ev2).unwrap();
    assert_eq!(resp2.triggered_ids, vec!["reuse-guard"]);
    assert_eq!(
        auth_pty.read(&mut leak).unwrap_err().kind(),
        io::ErrorKind::WouldBlock,
        "Agy OAuth screen must receive zero injected bytes on reuse"
    );
    let runs2 = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_ne!(runs2[0].session, Some(auth_sid.0));
}

#[test]
fn webhook_isolate_disambiguates_same_minute_worktrees_and_500_on_failed_spawn() {
    use krill_proto::schedule::{
        AutomationEventTrigger, EVENT_ONLY_SCHEDULE, Schedule, WorkspaceMode, hash_webhook_secret,
    };

    let dir = Temp::new("webhook-isolate-same-min");
    let repo = dir.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["init", "-b", "main"])
        .output()
        .unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["config", "user.email", "test@example.com"])
        .output()
        .unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["config", "user.name", "Test"])
        .output()
        .unwrap();
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["add", "."])
        .output()
        .unwrap();
    Command::new("git")
        .current_dir(&repo)
        .args(["commit", "-m", "initial"])
        .output()
        .unwrap();

    let secret = "whsec_isolate_burst";
    let secret_hash = hash_webhook_secret(secret);
    let mut secrets = WebhookSecrets::default();
    secrets.insert("iso_hook".into(), secret.into());
    secrets.save(&dir.0).unwrap();

    Schedules {
        schedule: vec![Schedule {
            id: "iso-job".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: repo.to_string_lossy().into_owned(),
            command: vec!["/bin/echo".into()],
            prompt: "handle burst".into(),
            workspace_mode: WorkspaceMode::Isolate,
            triggers: vec![AutomationEventTrigger::Webhook {
                hook_id: "iso_hook".into(),
                secret_hash: Some(secret_hash),
                filter: None,
            }],
            ..Default::default()
        }],
    }
    .save(&dir.0)
    .unwrap();

    let mock = MockHolder::start(&dir.0, false);
    let (s1, b1) = handle_webhook_http(
        &mock.registry,
        "POST",
        "/webhooks/iso_hook",
        &[
            ("Authorization".into(), format!("Bearer {secret}")),
            ("X-Krill-Delivery".into(), "burst-1".into()),
        ],
        b"{}",
    );
    let (s2, b2) = handle_webhook_http(
        &mock.registry,
        "POST",
        "/webhooks/iso_hook",
        &[
            ("Authorization".into(), format!("Bearer {secret}")),
            ("X-Krill-Delivery".into(), "burst-2".into()),
        ],
        b"{}",
    );
    assert_eq!(s1, 200, "{b1}");
    assert_eq!(s2, 200, "{b2}");

    let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs.len(), 2);
    let cwd1 = runs[1].cwd.as_deref().unwrap();
    let cwd2 = runs[0].cwd.as_deref().unwrap();
    assert_ne!(cwd1, cwd2, "same-minute isolate runs must not collide");
    assert!(Path::new(cwd1).join("README.md").is_file());
    assert!(Path::new(cwd2).join("README.md").is_file());

    // Without a holder, a matched webhook run fails to spawn -> triggered_ids is empty and HTTP returns 500.
    let no_holder = Registry::new(None, Some(&dir.0));
    let (s3, b3) = handle_webhook_http(
        &no_holder,
        "POST",
        "/webhooks/iso_hook",
        &[
            ("Authorization".into(), format!("Bearer {secret}")),
            ("X-Krill-Delivery".into(), "burst-3".into()),
        ],
        b"{}",
    );
    assert_eq!(s3, 500, "{b3}");
    assert!(b3.contains("\"triggered_ids\":[]"), "{b3}");
}

#[test]
fn sub_minute_poll_evaluates_due_once_without_double_running_cron() {
    use krill_proto::schedule::{EVENT_ONLY_SCHEDULE, Schedule, ScheduleOnce};

    let dir = Temp::new("sub-minute-once");
    let min_ms = 500_u64 * 60_000;
    Schedules {
        schedule: vec![
            Schedule {
                id: "every-min".into(),
                cron: "* * * * *".into(),
                cwd: "/tmp".into(),
                command: vec!["/bin/echo".into()],
                prompt: "tick".into(),
                ..Default::default()
            },
            Schedule {
                id: "submin-once".into(),
                cron: EVENT_ONLY_SCHEDULE.into(),
                cwd: "/tmp".into(),
                command: vec!["/bin/echo".into()],
                prompt: "fire mid-minute".into(),
                created_at_ms: Some(min_ms + 5_000),
                once: Some(ScheduleOnce {
                    by_ms: Some(min_ms + 25_000),
                }),
                ..Default::default()
            },
        ],
    }
    .save(&dir.0)
    .unwrap();

    let mock = MockHolder::start(&dir.0, true);
    let registry = &mock.registry;

    // 1. Poll at +10s: cron runs once; once schedule is not due yet.
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_millis(min_ms + 10_000))
        .unwrap();
    let runs_early = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs_early.iter().filter(|r| r.id == "every-min").count(), 1);
    assert_eq!(
        runs_early.iter().filter(|r| r.id == "submin-once").count(),
        0
    );

    // 2. Poll at +30s (same UTC minute): once schedule runs, cron does NOT double-run.
    registry
        .poll_schedules(UNIX_EPOCH + Duration::from_millis(min_ms + 30_000))
        .unwrap();
    let runs_mid = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
    assert_eq!(runs_mid.iter().filter(|r| r.id == "every-min").count(), 1);
    assert_eq!(runs_mid.iter().filter(|r| r.id == "submin-once").count(), 1);
}

#[test]
fn idle_journal_open_does_not_write_clean_runs_file_but_truncates_torn_tail() {
    let dir = Temp::new("idle-journal-no-write");
    let runs_path = dir.0.join(RUNS);
    let mut run = claim(42);
    run.phase = "finished".into();
    let mut clean_line = serde_json::to_vec(&run).unwrap();
    clean_line.push(b'\n');
    fs::write(&runs_path, &clean_line).unwrap();

    // Mark the file read-only so any accidental write-open / set_len fails immediately.
    let mut perms = fs::metadata(&runs_path).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&runs_path, perms.clone()).unwrap();

    let journal = Journal::open(&dir.0).expect("clean journal open must not open RUNS for write");
    assert!(journal.sessions.is_empty());

    // Restore write permission and append a torn SIGKILL tail; Journal::open must truncate it.
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "test restores write mode on its own temporary file before truncating"
    )]
    {
        perms.set_readonly(false);
    }
    fs::set_permissions(&runs_path, perms).unwrap();
    let mut torn = clean_line.clone();
    torn.extend_from_slice(br#"{"id":"partial"#);
    fs::write(&runs_path, &torn).unwrap();

    let _reopened = Journal::open(&dir.0).expect("torn tail should be truncated cleanly");
    assert_eq!(fs::read(&runs_path).unwrap(), clean_line);
}

#[test]
fn webhook_saturated_503_burst_delivers_clean_http_without_connection_reset() {
    use std::sync::Arc;
    let dir = Temp::new("webhook-503-no-rst");
    let mock = MockHolder::start(&dir.0, false);
    let registry = Arc::clone(&mock.registry);
    let server = LoopbackWebhookServer::start_with_limits(
        Arc::clone(&registry),
        0,
        Duration::from_secs(3),
        1,
    )
    .unwrap();
    let addr = server.addr();

    // Hold the single worker slot open with a slow partial header client.
    let mut blocker = std::net::TcpStream::connect(addr).unwrap();
    blocker
        .write_all(b"POST /webhooks/busy HTTP/1.1\r\n")
        .unwrap();
    std::thread::sleep(Duration::from_millis(40));

    let payload = "x".repeat(2048);
    let request = format!(
        "POST /webhooks/busy HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    for attempt in 0..16 {
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        // Split write or slight delay after connect reproduces accept-before-send saturation race.
        if attempt % 2 == 1 {
            std::thread::sleep(Duration::from_millis(2));
        }
        client.write_all(request.as_bytes()).ok();
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap_or_else(|err| {
            panic!("saturated 503 attempt {attempt} failed with {err:?} instead of clean HTTP 503")
        });
        assert!(
            resp.starts_with("HTTP/1.1 503"),
            "attempt {attempt}: expected HTTP/1.1 503, got {resp:?}"
        );
    }
    drop(blocker);
}
