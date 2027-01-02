use super::*;

#[test]
fn classify_reads_ready_probe() {
    let probe = classify(
        "krill-os=windows\nkrill-arch=x86_64\nkrill-version=0.1.44+abc\r\nkrill-bridge=ok\r\n",
        "",
        Some(0),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        probe,
        Probe {
            os: "windows".to_owned(),
            arch: "x86_64".to_owned(),
            version: "0.1.44+abc".to_owned(),
        }
    );
}

#[test]
fn classify_explains_windows_failures_and_ignores_posix_hosts() {
    let stopped = classify("krill-bridge-error=No such file\n", "", Some(1)).unwrap_err();
    assert_eq!(stopped.kind(), io::ErrorKind::ConnectionRefused);
    assert!(
        stopped.to_string().contains("open Krill there"),
        "{stopped}"
    );

    let old = classify("", "usage: krill mobile pair/devices …", Some(2)).unwrap_err();
    assert!(old.to_string().contains("too old"), "{old}");

    let missing = classify("", "'krill' is not recognized", Some(CMD_NOT_FOUND)).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);

    // POSIX 원격에서 krill이 없을 때(127)는 중계 대상이 아니다. 호출자가 원래 오류를 쓴다.
    assert!(
        classify("", "sh: krill: not found", Some(127))
            .unwrap()
            .is_none()
    );
}

#[cfg(unix)]
#[test]
fn reached_remote_separates_ssh_failure_from_remote_command_failure() {
    use std::os::unix::process::ExitStatusExt as _;
    let code = |c: i32| std::process::ExitStatus::from_raw(c << 8);
    assert!(reached_remote(code(1)));
    assert!(!reached_remote(code(SSH_FAILED)));
    assert!(!reached_remote(code(0)));
    // 신호로 끝난 ssh는 원격에 닿았는지 모른다.
    assert!(!reached_remote(std::process::ExitStatus::from_raw(9)));
}

#[cfg(unix)]
#[test]
fn relay_args_share_quoted_control_master() {
    let mut opts = SshOptions::new("user@win-pc");
    opts.port = Some(2222);
    let control = std::path::Path::new("/Users/a b/Application Support/run/c-1-0");
    let keepalive = keepalive_args(&opts, Some(control), 10);
    let keepalive_short = keepalive_args(&opts, Some(control), 3);
    let relay = relay_args(&opts, Some(control));
    let quoted = "ControlPath=\"/Users/a b/Application Support/run/c-1-0\"".to_owned();
    assert!(keepalive.contains(&"ConnectTimeout=10".to_owned()));
    assert!(keepalive_short.contains(&"ConnectTimeout=3".to_owned()));
    assert!(!keepalive_short.contains(&"ConnectTimeout=10".to_owned()));
    assert!(keepalive.contains(&"ControlMaster=yes".to_owned()));
    assert!(keepalive.contains(&"ControlPersist=no".to_owned()));
    assert!(keepalive.contains(&quoted));
    assert_eq!(
        keepalive.last().map(String::as_str),
        Some("krill __bridge --probe")
    );
    assert!(relay.contains(&"ControlMaster=no".to_owned()));
    assert!(relay.contains(&quoted));
    assert_eq!(relay.last().map(String::as_str), Some("krill __bridge"));
    assert!(relay.contains(&"2222".to_owned()));
    assert_eq!(
        control_option(std::path::Path::new("/tmp/100%/c")),
        "ControlPath=\"/tmp/100%%/c\""
    );
    // 다중화를 못 하면(경로가 길면) 연결마다 그냥 인증한다.
    assert!(
        !relay_args(&opts, None)
            .iter()
            .any(|a| a.starts_with("Control"))
    );
}

#[cfg(unix)]
#[test]
fn control_path_leaves_room_for_ssh_temporary_suffix() {
    let short = control_path(std::path::Path::new("/tmp/run/fwd-x.sock")).unwrap();
    assert!(short.starts_with("/tmp/run"));
    let long_dir = format!("/{}/fwd-x.sock", "d".repeat(daemon::SUN_PATH_MAX - 20));
    assert!(control_path(std::path::Path::new(&long_dir)).is_none());
}

#[cfg(unix)]
fn write_fake_bridge_ssh(dir: &std::path::Path, relay_body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).unwrap();
    let script = dir.join("fake-ssh");
    let contents = format!(
        "#!/bin/sh\nlast=\"\"\nfor a in \"$@\"; do last=\"$a\"; done\ncase \"$last\" in\n  *--probe)\n    printf 'krill-os=windows\\nkrill-arch=x86_64\\nkrill-version=0.2.9\\nkrill-bridge=ok\\n'\n    exec cat >/dev/null\n    ;;\n  *)\n    {relay_body}\n    ;;\nesac\n"
    );
    std::fs::write(&script, contents).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    script
}

#[cfg(unix)]
#[test]
fn bridge_teardown_cancels_wedged_local_writer() {
    let dir = PathBuf::from(format!("/tmp/mk-br-wedge-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let ssh_bin = write_fake_bridge_ssh(
        &dir,
        "chunk='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n    while :; do printf '%s%s%s%s' \"$chunk\" \"$chunk\" \"$chunk\" \"$chunk\" || exit 0; done",
    );
    let sock = dir.join("fwd.sock");
    let opts = SshOptions::new("user@win-pc");
    let tunnel =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock, ssh_bin.as_os_str()).unwrap();
    let mut client = UnixStream::connect(tunnel.socket()).unwrap();
    let mut initial = [0_u8; 4096];
    client.read_exact(&mut initial).unwrap();
    assert!(initial.iter().all(u8::is_ascii_hexdigit));
    // 로컬 소비자가 읽기를 멈춰 커널 송수신 버퍼를 가득 채운다.
    thread::sleep(Duration::from_millis(200));

    let (tx, rx) = mpsc::channel();
    let started = std::time::Instant::now();
    thread::spawn(move || {
        drop(tunnel);
        tx.send(started.elapsed()).ok();
    });
    let elapsed = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("Tunnel::drop hung on blocked local UDS write");
    assert!(elapsed < Duration::from_secs(2), "elapsed={elapsed:?}");
    drop(client);
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn bridge_normal_remote_eof_delivers_complete_payload() {
    let dir = PathBuf::from(format!("/tmp/mk-br-eof-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let ssh_bin = write_fake_bridge_ssh(
        &dir,
        "line='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n    i=0\n    while [ $i -lt 2048 ]; do printf '%s' \"$line\"; i=$((i + 1)); done",
    );
    let sock = dir.join("fwd.sock");
    let opts = SshOptions::new("user@win-pc");
    let tunnel =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock, ssh_bin.as_os_str()).unwrap();
    let mut client = UnixStream::connect(tunnel.socket()).unwrap();
    // 원격 프로세스가 먼저 종료된 뒤에도 파이프에 남은 바이트를 끝까지 전달해야 한다.
    thread::sleep(Duration::from_millis(120));
    let mut received = Vec::new();
    client.read_to_end(&mut received).unwrap();
    assert_eq!(received.len(), 2048 * 64);
    assert!(
        received
            .as_chunks::<64>()
            .0
            .iter()
            .all(|c| c == b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
    drop(tunnel);
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn bridge_unlinks_control_path_on_drop_and_startup_failure_or_timeout() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = PathBuf::from(format!("/tmp/mk-br-ctrl-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("fake-ctrl-ssh");
    let write_mode = |probe_body: &str| {
        let contents = format!(
            "#!/bin/sh\nctrl=\"\"\nfor a in \"$@\"; do\n  case \"$a\" in\n    ControlPath=*) ctrl=$(printf '%s' \"${{a#ControlPath=}}\" | tr -d '\"') ;;\n  esac\ndone\nif [ -n \"$ctrl\" ]; then\n  : > \"$ctrl\"\n  : > \"$ctrl.tmpbind\"\nfi\n{probe_body}\n"
        );
        std::fs::write(&script, contents).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let count_ctrl = || {
        std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("c-"))
            .count()
    };

    // 1. Normal start + Tunnel::drop removes both fwd.sock and ControlPath artifacts.
    write_mode("printf 'krill-os=windows\\nkrill-bridge=ok\\n'\nexec cat >/dev/null");
    let opts = SshOptions::new("user@win-pc");
    let sock = dir.join("fwd.sock");
    let tunnel =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock.clone(), script.as_os_str())
            .unwrap();
    assert!(count_ctrl() >= 2, "ControlPath artifacts should exist");
    drop(tunnel);
    assert!(!sock.exists());
    assert_eq!(count_ctrl(), 0, "Tunnel::drop must unlink ControlPath");

    // 2. Relay::start immediate probe failure unlinks ControlPath artifacts.
    write_mode("printf 'krill-bridge-error=stopped\\n'\nexit 1");
    let err =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock.clone(), script.as_os_str())
            .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    assert!(!sock.exists());
    assert_eq!(count_ctrl(), 0, "probe failure must unlink ControlPath");

    // 3. Relay::start timeout unlinks ControlPath artifacts.
    write_mode("sleep 5");
    let listener = UnixListener::bind(&sock).unwrap();
    let ctrl = control_path(&sock).unwrap();
    let err = Relay::start_with_timeout(
        &opts,
        listener,
        Some(ctrl.as_path()),
        script.as_os_str(),
        10,
        Duration::from_millis(60),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(!ctrl.exists());
    assert_eq!(count_ctrl(), 0, "timeout must unlink ControlPath");
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn control_path_rejects_shell_and_control_metacharacters() {
    for bad in [
        "/tmp/bad$dir/fwd.sock",
        "/tmp/bad\"dir/fwd.sock",
        "/tmp/bad'dir/fwd.sock",
        "/tmp/bad\\dir/fwd.sock",
        "/tmp/bad\ndir/fwd.sock",
    ] {
        assert_eq!(
            control_path(std::path::Path::new(bad)),
            None,
            "should reject {bad}"
        );
    }
    assert!(control_path(std::path::Path::new("/tmp/safe/fwd.sock")).is_some());
}

#[cfg(unix)]
#[test]
fn bridge_teardown_does_not_hang_when_grandchild_holds_stdio_open() {
    let dir = PathBuf::from(format!("/tmp/mk-br-grandchild-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let pid_file = dir.join("grandchild.pid");
    let pid_path = pid_file.display().to_string();
    // Simulate ControlMaster (SCM_RIGHTS) or a ProxyCommand grandchild retaining
    // stdout/stderr fds even after the direct relay ssh child is killed.
    let relay_body = format!(
        "sleep 30 &\n    echo $! > '{pid_path}'\n    printf 'READY'\n    exec cat >/dev/null"
    );
    let ssh_bin = write_fake_bridge_ssh(&dir, &relay_body);
    let sock = dir.join("fwd.sock");
    let opts = SshOptions::new("user@win-pc");
    let tunnel =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock, ssh_bin.as_os_str()).unwrap();
    let mut client = UnixStream::connect(tunnel.socket()).unwrap();
    let mut ready = [0_u8; 5];
    client.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"READY");

    let (tx, rx) = mpsc::channel();
    let started = std::time::Instant::now();
    thread::spawn(move || {
        drop(tunnel);
        tx.send(started.elapsed()).ok();
    });
    let elapsed = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("Tunnel::drop deadlocked on inherited stdout/stderr fds");
    assert!(elapsed < Duration::from_secs(2), "elapsed={elapsed:?}");
    drop(client);
    if let Ok(pid) = std::fs::read_to_string(&pid_file) {
        let pid = pid.trim();
        if !pid.is_empty() {
            std::process::Command::new("kill")
                .args(["-KILL", pid])
                .status()
                .ok();
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn bridge_teardown_does_not_hang_when_grandchild_holds_stdin_open() {
    let dir = PathBuf::from(format!("/tmp/mk-br-stdin-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let pid_file = dir.join("grandchild.pid");
    let pid_path = pid_file.display().to_string();
    // Grandchild inherits stdin (without reading it) and outlives the killed relay ssh,
    // mirroring ControlMaster (SCM_RIGHTS) or a wedged ProxyCommand holding stdin open.
    let relay_body =
        format!("sleep 30 &\n    echo $! > '{pid_path}'\n    printf 'READY'\n    exec sleep 30");
    let ssh_bin = write_fake_bridge_ssh(&dir, &relay_body);
    let sock = dir.join("fwd.sock");
    let opts = SshOptions::new("user@win-pc");
    let tunnel =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock, ssh_bin.as_os_str()).unwrap();
    let mut client = UnixStream::connect(tunnel.socket()).unwrap();
    client
        .set_write_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut ready = [0_u8; 5];
    client.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"READY");

    // Pump enough data from the local client to saturate both the local UDS and the
    // bridge -> ssh stdin socketpair so `from_local` blocks inside `stdin.write()`.
    let chunk = vec![b'A'; 64 * 1024];
    for _ in 0..32 {
        if client.write_all(&chunk).is_err() {
            break;
        }
    }
    thread::sleep(Duration::from_millis(50));

    let (tx, rx) = mpsc::channel();
    let started = std::time::Instant::now();
    thread::spawn(move || {
        drop(tunnel);
        tx.send(started.elapsed()).ok();
    });
    let elapsed = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("Tunnel::drop deadlocked on blocked stdin write held open by grandchild");
    assert!(elapsed < Duration::from_secs(2), "elapsed={elapsed:?}");
    drop(client);
    if let Ok(pid) = std::fs::read_to_string(&pid_file) {
        let pid = pid.trim();
        if !pid.is_empty() {
            std::process::Command::new("kill")
                .args(["-KILL", pid])
                .status()
                .ok();
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn bridge_stdin_eof_propagates_to_remote_while_cancel_handle_exists() {
    let dir = PathBuf::from(format!("/tmp/mk-br-stdin-eof-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    // `cat` exits only after seeing EOF on stdin; `stdin.shutdown(Shutdown::Write)` must
    // deliver EOF even though `stdin_cancel` stays open until teardown.
    let ssh_bin = write_fake_bridge_ssh(&dir, "exec cat");
    let sock = dir.join("fwd.sock");
    let opts = SshOptions::new("user@win-pc");
    let tunnel =
        crate::ssh::Tunnel::start_bridge_with_program(&opts, sock, ssh_bin.as_os_str()).unwrap();
    let mut client = UnixStream::connect(tunnel.socket()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let payload = b"hello through socketpair stdin";
    client.write_all(payload).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    let mut echoed = Vec::new();
    client.read_to_end(&mut echoed).unwrap();
    assert_eq!(echoed, payload);
    drop(client);
    drop(tunnel);
    std::fs::remove_dir_all(&dir).ok();
}
