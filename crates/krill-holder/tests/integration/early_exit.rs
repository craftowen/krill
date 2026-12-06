//! LL-01 & LL-03 regressions: signal monitoring before first spawn/reap and
//! teardown / adopted-exit cleanup.

use std::fs;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use krill_holder::link::Link;
use krill_proto::SessionId;
use krill_proto::holder::{FromHolder, ToHolder, VERSION};

const HOLDER: &str = env!("CARGO_BIN_EXE_krill-holder");

/// LL-01: if krilld exits immediately on startup (e.g., `KRILLD_DUPLICATE` = 3),
/// holder must not miss SIGCHLD and hang forever in `kevent`/`epoll_wait`.
#[test]
fn immediate_duplicate_krilld_exit_does_not_hang_holder() {
    let dir = std::env::temp_dir().join(format!("krill-ll01-dup-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for attempt in 0..8 {
        let mut child = Command::new(HOLDER)
            .args(["/bin/sh", "-c", "exit 3"])
            .env("KRILL_LOG_DIR", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                child.kill().ok();
                child.wait().ok();
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let status = status.unwrap_or_else(|| {
            panic!("attempt {attempt}: holder hung after immediate KRILLD_DUPLICATE exit")
        });
        assert!(status.success(), "attempt {attempt}: {status}");
    }
    fs::remove_dir_all(&dir).ok();
}

/// Non-retryable listener/config failure (`KRILLD_FATAL_CONFIG` = 5) must stop an idle holder
/// immediately without amplifying into 5 crash-restart attempts.
#[test]
fn immediate_fatal_config_krilld_exit_stops_without_retrying() {
    let dir = std::env::temp_dir().join(format!("krill-fatal-cfg-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let count_file = dir.join("runs");
    let script = format!("echo x >> '{}'; exit 5", count_file.display());
    let mut child = Command::new(HOLDER)
        .args(["/bin/sh", "-c", &script])
        .env("KRILL_LOG_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().ok();
            child.wait().ok();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let runs = fs::read_to_string(&count_file)
        .unwrap_or_default()
        .lines()
        .count();
    fs::remove_dir_all(&dir).ok();
    let status = status.expect("holder hung after KRILLD_FATAL_CONFIG exit");
    assert!(status.success(), "{status}");
    assert_eq!(runs, 1, "holder must not retry KRILLD_FATAL_CONFIG");
}

/// LL-01: repeated immediate crash exits (status 1) must hit `GIVE_UP` and exit cleanly.
#[test]
fn immediate_crashing_krilld_hits_give_up_instead_of_hanging() {
    let dir = std::env::temp_dir().join(format!("krill-ll01-crash-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(HOLDER)
        .arg("/usr/bin/false")
        .env("KRILL_LOG_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().ok();
            child.wait().ok();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    fs::remove_dir_all(&dir).ok();
    let status = status.expect("holder hung instead of hitting GIVE_UP");
    assert!(status.success(), "unexpected holder exit status: {status}");
}

#[test]
fn role_ll03_krilld() {
    if std::env::var("MKL_ROLE").as_deref() != Ok("ll03") {
        return;
    }
    let dir = PathBuf::from(std::env::var("MKL_DIR").unwrap());
    let mut link = Link::new(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    loop {
        let p = link.recv().unwrap().unwrap();
        match FromHolder::decode(p.frame()).unwrap() {
            FromHolder::Hello { version, .. } => assert_eq!(version, VERSION),
            FromHolder::Ready => break,
            other => panic!("unexpected during handshake: {other:?}"),
        }
    }
    // Adopt a short-lived process, wait for Exited, then UpgradeHolder.
    // After restore, holder must NOT watch the already-exited adopted session's PID again.
    let mut adopted_proc = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    let null = OwnedFd::from(fs::File::open("/dev/null").unwrap());
    link.send(
        &ToHolder::Adopt {
            req: 1,
            id: SessionId(7),
            pid: adopted_proc.id(),
            size: None,
        }
        .encode()
        .unwrap(),
        &[null.as_fd()],
    )
    .unwrap();
    let p = link.recv().unwrap().unwrap();
    assert_eq!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Done { req: 1 }
    );

    adopted_proc.kill().ok();
    adopted_proc.wait().ok();
    let mut saw_exited = false;
    while !saw_exited {
        let p = link.recv().unwrap().unwrap();
        if let FromHolder::Exited { id, .. } = FromHolder::decode(p.frame()).unwrap()
            && id == SessionId(7)
        {
            saw_exited = true;
        }
    }

    link.send(
        &ToHolder::UpgradeHolder {
            req: 2,
            path: HOLDER.as_bytes().to_vec(),
        }
        .encode()
        .unwrap(),
        &[],
    )
    .unwrap();
    let p = link.recv().unwrap().unwrap();
    assert!(matches!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Hello { .. }
    ));
    let p = link.recv().unwrap().unwrap();
    assert_eq!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Done { req: 2 }
    );

    // Confirm no spurious second Exited arrives for the already-exited adopted session.
    link.send(
        &ToHolder::Release {
            req: 3,
            id: SessionId(7),
        }
        .encode()
        .unwrap(),
        &[],
    )
    .unwrap();
    let p = link.recv().unwrap().unwrap();
    assert_eq!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Done { req: 3 }
    );

    // Exercise Terminate followed immediately by Release before the leader exits.
    let mut alive_proc = Command::new("/bin/sleep").arg("60").spawn().unwrap();
    link.send(
        &ToHolder::Adopt {
            req: 4,
            id: SessionId(8),
            pid: alive_proc.id(),
            size: None,
        }
        .encode()
        .unwrap(),
        &[null.as_fd()],
    )
    .unwrap();
    let p = link.recv().unwrap().unwrap();
    assert_eq!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Done { req: 4 }
    );
    link.send(
        &ToHolder::Terminate {
            req: 5,
            id: SessionId(8),
        }
        .encode()
        .unwrap(),
        &[],
    )
    .unwrap();
    let p = link.recv().unwrap().unwrap();
    assert_eq!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Done { req: 5 }
    );
    link.send(
        &ToHolder::Release {
            req: 6,
            id: SessionId(8),
        }
        .encode()
        .unwrap(),
        &[],
    )
    .unwrap();
    let p = link.recv().unwrap().unwrap();
    assert_eq!(
        FromHolder::decode(p.frame()).unwrap(),
        FromHolder::Done { req: 6 }
    );
    alive_proc.wait().ok();

    fs::write(dir.join("ok"), "done").unwrap();
    while link.recv().unwrap().is_some() {}
}

/// LL-03: `UpgradeHolder` skips re-watching already-exited adopted sessions and
/// Terminate+Release cleanly handles exit notifications.
#[test]
fn upgrade_skips_exited_adopted_watch_and_terminate_release_completes() {
    let dir = std::env::temp_dir().join(format!("krill-ll03-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let mut holder = Command::new(HOLDER)
        .arg(std::env::current_exe().unwrap())
        .args(["early_exit::role_ll03_krilld", "--exact", "--nocapture"])
        .env("MKL_ROLE", "ll03")
        .env("MKL_DIR", &dir)
        .env("KRILL_LOG_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.join("ok").exists() {
        assert!(Instant::now() < deadline, "LL-03 scenario timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
    holder.kill().ok();
    holder.wait().ok();
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[expect(
    clippy::exit,
    reason = "simulated krilld exits with KRILLD_DUPLICATE to test holder retry"
)]
fn role_socket_owner_dup_krilld() {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;

    if std::env::var("MKL_ROLE").as_deref() != Ok("socket_owner_dup") {
        return;
    }
    let dir = PathBuf::from(std::env::var("MKL_DIR").unwrap());
    let mut link = Link::new(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    let mut restored_sessions = Vec::new();
    let mut restored_listener = None;
    loop {
        let p = link.recv().unwrap().unwrap();
        let m = FromHolder::decode(p.frame()).unwrap();
        match m {
            FromHolder::Hello { .. } => {}
            FromHolder::Session { id, pid, .. } => restored_sessions.push((id, pid)),
            FromHolder::Listener { .. } => restored_listener = p.fds.into_iter().next(),
            FromHolder::Ready => break,
            other => panic!("unexpected during handshake: {other:?}"),
        }
    }

    let count_path = dir.join("runs");
    let run_idx = fs::read_to_string(&count_path).map_or(0, |s| s.lines().count()) + 1;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&count_path)
        .unwrap();
    writeln!(f, "{run_idx}").unwrap();
    drop(f);

    if run_idx == 1 {
        let spawn = ToHolder::Spawn {
            req: 1,
            id: SessionId(1),
            argv: vec![b"/bin/sleep".to_vec(), b"60".to_vec()],
            env: Vec::new(),
            cwd: Vec::new(),
            size: krill_proto::holder::WinSize { cols: 80, rows: 24 },
        };
        link.send(&spawn.encode().unwrap(), &[]).unwrap();
        let p = link.recv().unwrap().unwrap();
        let FromHolder::Spawned { pid, .. } = FromHolder::decode(p.frame()).unwrap() else {
            panic!("expected Spawned");
        };
        fs::write(dir.join("session_pid"), pid.to_string()).unwrap();

        let tmp = dir.join("krilld.sock.tmp");
        let listener = UnixListener::bind(&tmp).unwrap();
        link.send(
            &ToHolder::HoldListener {
                req: 2,
                info: Vec::new(),
            }
            .encode()
            .unwrap(),
            &[listener.as_fd()],
        )
        .unwrap();
        // Yield until holder receives HoldListener and acquires <sock>.holder.lock.
        let deadline = Instant::now() + Duration::from_secs(2);
        let lock_path = PathBuf::from(format!("{}.holder.lock", dir.join("krilld.sock").display()));
        while !lock_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::process::exit(i32::from(krill_proto::daemon::KRILLD_DUPLICATE));
    }

    if run_idx <= 6 {
        std::process::exit(i32::from(krill_proto::daemon::KRILLD_DUPLICATE));
    }

    assert_eq!(restored_sessions.len(), 1, "live session was dropped");
    assert!(restored_listener.is_some(), "listener fd was dropped");
    fs::write(dir.join("recovered"), restored_sessions[0].1.to_string()).unwrap();
    while let Ok(Some(_)) = link.recv() {}
}

#[test]
fn socket_owner_with_live_session_does_not_park_on_duplicate() {
    let dir = std::env::temp_dir().join(format!("krill-owner-dup-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let mut holder = Command::new(HOLDER)
        .arg(std::env::current_exe().unwrap())
        .args([
            "early_exit::role_socket_owner_dup_krilld",
            "--exact",
            "--nocapture",
        ])
        .env("MKL_ROLE", "socket_owner_dup")
        .env("MKL_DIR", &dir)
        .env("KRILL_LOG_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    while !dir.join("recovered").exists() {
        if let Some(st) = holder.try_wait().unwrap() {
            panic!("socket-owning holder parked prematurely with status {st}");
        }
        assert!(Instant::now() < deadline, "socket-owning holder stalled");
        std::thread::sleep(Duration::from_millis(20));
    }
    let session_pid: i32 = fs::read_to_string(dir.join("session_pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    holder.kill().ok();
    holder.wait().ok();
    if let Some(pid) = rustix::process::Pid::from_raw(session_pid) {
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).ok();
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[expect(
    clippy::exit,
    reason = "simulated krilld tests UpgradeKrilld rollback across KRILLD_FATAL_CONFIG"
)]
fn role_upgrade_fatal_krilld() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    if std::env::var("MKL_ROLE").as_deref() != Ok("upgrade_fatal") {
        return;
    }
    let dir = PathBuf::from(std::env::var("MKL_DIR").unwrap());
    let mut link = Link::new(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    loop {
        let p = link.recv().unwrap().unwrap();
        if matches!(FromHolder::decode(p.frame()).unwrap(), FromHolder::Ready) {
            break;
        }
    }

    let marker = dir.join("gen1_upgraded");
    if !marker.exists() {
        fs::write(&marker, "1").unwrap();
        let bad = dir.join("bad-krilld.sh");
        fs::write(&bad, "#!/bin/sh\nexit 5\n").unwrap();
        fs::set_permissions(&bad, fs::Permissions::from_mode(0o755)).unwrap();
        link.send(
            &ToHolder::UpgradeKrilld {
                req: 1,
                path: bad.as_os_str().as_bytes().to_vec(),
            }
            .encode()
            .unwrap(),
            &[],
        )
        .unwrap();
        let p = link.recv().unwrap().unwrap();
        assert_eq!(
            FromHolder::decode(p.frame()).unwrap(),
            FromHolder::Done { req: 1 }
        );
        std::process::exit(0);
    }

    fs::write(dir.join("rolled_back"), "ok").unwrap();
    while let Ok(Some(_)) = link.recv() {}
}

#[test]
fn upgrade_krilld_fatal_config_rolls_back_without_duplicate_log() {
    let dir = std::env::temp_dir().join(format!("krill-upg-fatal-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let mut holder = Command::new(HOLDER)
        .arg(std::env::current_exe().unwrap())
        .args([
            "early_exit::role_upgrade_fatal_krilld",
            "--exact",
            "--nocapture",
        ])
        .env("MKL_ROLE", "upgrade_fatal")
        .env("MKL_DIR", &dir)
        .env("KRILL_LOG_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.join("rolled_back").exists() {
        if let Some(st) = holder.try_wait().unwrap() {
            panic!("holder exited with {st} instead of rolling back UpgradeKrilld");
        }
        assert!(
            Instant::now() < deadline,
            "UpgradeKrilld rollback timed out"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let holder_pid = holder.id();
    holder.kill().ok();
    holder.wait().ok();

    let log = fs::read_to_string(dir.join("krill-holder.log")).unwrap_or_default();
    let pid_marker = format!("pid={holder_pid} ");
    for line in log.lines().filter(|l| l.contains(&pid_marker)) {
        assert!(
            !line.contains("daemon duplicate"),
            "mislabelled fatal config log in {line}"
        );
    }
    fs::remove_dir_all(&dir).ok();
}
