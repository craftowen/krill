use std::process::Command;

use super::*;

mod upgrade;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mk025-{}-{name}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    d
}

fn paths(dir: &Path, holder: &str, krilld: &str) -> Paths {
    Paths {
        socket: dir.join("run/krilld.sock"),
        holder: PathBuf::from(holder),
        krilld: PathBuf::from(krilld),
    }
}

fn hello() -> ClientHello {
    client_hello(ClientRole::Cli, "test")
}

#[cfg(target_os = "macos")]
#[test]
fn closed_prehello_peer_is_a_handshake_transition() {
    let (stream, peer) = UnixStream::pair().unwrap();
    drop(peer);
    let error = handshake_stream(stream, &hello(), HELLO_TIMEOUT).unwrap_err();
    assert!(is_transition(&error), "closed pre-Hello peer: {error:?}");
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}

#[cfg(target_os = "macos")]
#[test]
fn peer_closed_after_buffered_hello_is_a_handshake_transition() {
    let (stream, mut peer) = UnixStream::pair().unwrap();
    let server = ServerHello {
        proto_min: ipc::PROTO_MIN,
        proto_max: ipc::PROTO_MAX,
        features: ipc::FEATURES,
        build: "retiring".into(),
        instance_id: 1,
    };
    peer.write_all(&server.encode().unwrap()).unwrap();
    drop(peer);
    let error = handshake_stream(stream, &hello(), HELLO_TIMEOUT).unwrap_err();
    assert!(
        is_transition(&error),
        "closed peer with buffered ServerHello: {error:?}"
    );
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}

#[cfg(target_os = "macos")]
#[test]
fn einval_probe_keeps_error_when_peer_is_open_with_buffered_bytes() {
    let (mut stream, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(b"still-open").unwrap();
    assert!(!is_peer_closed_after_einval(&mut stream));
}

#[test]
fn zero_handshake_timeout_remains_invalid_with_open_or_closed_peer() {
    for closed in [false, true] {
        let (stream, peer) = UnixStream::pair().unwrap();
        let _peer = (!closed).then_some(peer);
        let error = handshake_stream(stream, &hello(), Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!is_transition(&error));
    }
    assert!(!is_transition(&io::ErrorKind::InvalidInput.into()));
}

/// 명시한 handshake 기한은 그대로 존중한다. 서버가 2초 늦어도 0.2초로 부르면
/// 0.2초 근처에서 끝난다. `krill wait --timeout 0.2`가 30초 붙잡히던 회귀 방지.
#[test]
fn explicit_handshake_timeout_is_respected() {
    for role in [ClientRole::App, ClientRole::Cli, ClientRole::Hook] {
        let d = dir(&format!("explicit-hello-{role:?}"));
        std::fs::create_dir_all(&d).unwrap();
        let socket = d.join("k.sock");
        let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(2));
            let server = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "slow-signature".into(),
                instance_id: 1,
            };
            // 클라이언트는 이미 기한으로 끊었으므로 쓰기·읽기 실패는 무시한다.
            stream.write_all(&server.encode().unwrap()).ok();
            ipc::read_frame(&mut stream).ok();
        });
        let began = Instant::now();
        let result = handshake(
            &socket,
            &client_hello(role, "test"),
            Duration::from_millis(200),
        );
        let elapsed = began.elapsed();
        assert!(
            result.is_err(),
            "{role:?}: slow hello must fail on explicit 0.2s"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "{role:?}: took {elapsed:?}, explicit deadline ignored"
        );
        worker.join().unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }
}

/// 기본 앱·CLI 연결(`connect`)은 macOS 서명 검증 4초 지연을 견딘다.
/// 감시 연결과 실제 연결 두 번 모두 서명 여유를 받는다.
#[test]
fn default_connect_allows_slow_signature_verification() {
    for role in [ClientRole::App, ClientRole::Cli] {
        let d = dir(&format!("default-hello-{role:?}"));
        std::fs::create_dir_all(d.join("run")).unwrap();
        let socket = d.join("run/krilld.sock");
        let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            // 감시 handshake 한 번 + 실제 handshake 한 번.
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                // macOS Security.framework 검증이 Hello 전 4초 걸리는 상황.
                thread::sleep(Duration::from_secs(4));
                let server = ServerHello {
                    proto_min: ipc::PROTO_MIN,
                    proto_max: ipc::PROTO_MAX,
                    features: ipc::FEATURES,
                    build: "slow-signature".into(),
                    instance_id: 1,
                };
                stream.write_all(&server.encode().unwrap()).unwrap();
                let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
                let client = ClientHello::decode(kind, &body).unwrap();
                assert_eq!(client.role, role);
                if is_watch(client.features) && server.features & FEAT_HOLDER_WATCH != 0 {
                    stream
                        .write_all(&HolderStatus::Linked.encode().unwrap())
                        .unwrap();
                }
            }
        });
        let paths = Paths {
            socket: socket.clone(),
            holder: PathBuf::from("/nonexistent/krill-holder"),
            krilld: PathBuf::from("/nonexistent/krilld"),
        };
        let connected = connect(&paths, &client_hello(role, "test"));
        assert!(connected.is_ok(), "{role:?}: {connected:?}");
        assert!(!connected.unwrap().launched);
        worker.join().unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }
}

/// 스냅샷: 바뀌면 launchd 잡 정의가 바뀐 것이다. 의도한 변경이면 `daemon/holder.plist`를 함께 고친다.
#[test]
fn holder_plist_snapshot() {
    let plist = holder_plist(
        "/Applications/Krill.app/Contents/Helpers/R&D/krill-holder",
        "/Applications/Krill.app/Contents/Helpers/R&D/krilld",
        "/Users/me/Library/Application Support/dev.krill.app/run/krilld.sock",
    );
    assert_eq!(plist, include_str!("holder.plist"));
    assert!(plist.contains("<key>AssociatedBundleIdentifiers</key>"));
    // launchd가 띄운 holder는 자기 setsid 금지(CONVENTIONS A1).
    assert!(!plist.contains(DETACH_ARG));
}

/// 생성한 plist를 macOS가 읽을 수 있다.
#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "macOS 전용: plutil(launchd plist)")]
fn holder_plist_lints() {
    let d = dir("plist");
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("holder.plist");
    std::fs::write(&f, holder_plist("/a&b/krill-holder", "/a<b>/krilld", "/s")).unwrap();
    let out = Command::new("/usr/bin/plutil")
        .arg("-lint")
        .arg(&f)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    std::fs::remove_dir_all(&d).ok();
}

/// 전환 중인 krilld(업그레이드로 끝나는 구 krilld 등)가 Hello 전에 연달아 닫아도 `connect`는 holder를 띄우지
/// 않고 다음 krilld에 붙는다. 기동 락 아래 두 번째 EOF를 곧바로 "cannot talk to krilld: unexpected end of file"로
/// 돌려주던 회귀 방지(Windows 업데이트 뒤 빈 터미널).
#[test]
fn transient_close_before_hello_waits_for_successor_without_launch() {
    let d = dir("transition");
    std::fs::create_dir_all(d.join("run")).unwrap();
    let socket = d.join("run/krilld.sock");
    // 실행할 수 없는 일반 파일: 띄우려 하면 `Spawn` 오류로 실패한다.
    let holder = d.join("krill-holder");
    std::fs::write(&holder, b"not an executable").unwrap();
    let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
    let worker = thread::spawn(move || {
        // Retired daemons close the whole connection. On macOS this can race
        // with the client's initial timeout configuration, before its first read.
        for _ in 0..3 {
            let (stream, _) = listener.accept().unwrap();
            drop(stream);
        }
        // 감시 handshake 한 번 + 실제 handshake 한 번.
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let server = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "successor".into(),
                instance_id: 2,
            };
            stream.write_all(&server.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
            let client = ClientHello::decode(kind, &body).unwrap();
            if is_watch(client.features) {
                stream
                    .write_all(&HolderStatus::Linked.encode().unwrap())
                    .unwrap();
            }
        }
    });
    let paths = Paths {
        socket,
        holder: holder.clone(),
        krilld: holder,
    };
    let connected = connect(&paths, &hello()).unwrap_or_else(|e| panic!("{e}"));
    assert!(!connected.launched);
    assert_eq!(connected.server.instance_id, 2);
    worker.join().unwrap();
    std::fs::remove_dir_all(d).unwrap();
}

/// 전환 중인 krilld가 `ServerHello` 바이트를 커널 수신 버퍼에 쓴 직후 소켓을 닫아도
/// macOS의 `setsockopt` EINVAL을 `UnexpectedEof` 전환으로 인식해 holder를 띄우지 않고 다음 krilld에 붙는다.
#[test]
fn transient_close_after_buffered_hello_waits_for_successor_without_launch() {
    let d = dir("buf-hello");
    std::fs::create_dir_all(d.join("run")).unwrap();
    let socket = d.join("run/krilld.sock");
    let holder = d.join("krill-holder");
    std::fs::write(&holder, b"not an executable").unwrap();
    let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
    let retiring = ServerHello {
        proto_min: ipc::PROTO_MIN,
        proto_max: ipc::PROTO_MAX,
        features: ipc::FEATURES,
        build: "retiring".into(),
        instance_id: 1,
    }
    .encode()
    .unwrap();
    let worker = thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(&retiring).ok();
            drop(stream);
        }
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let server = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "successor".into(),
                instance_id: 2,
            };
            stream.write_all(&server.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
            let client = ClientHello::decode(kind, &body).unwrap();
            if is_watch(client.features) {
                stream
                    .write_all(&HolderStatus::Linked.encode().unwrap())
                    .unwrap();
            }
        }
    });
    let paths = Paths {
        socket,
        holder: holder.clone(),
        krilld: holder,
    };
    let connected = connect(&paths, &hello()).unwrap_or_else(|e| panic!("{e}"));
    assert!(!connected.launched);
    assert_eq!(connected.server.instance_id, 2);
    worker.join().unwrap();
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn missing_holder_is_reported() {
    let d = dir("missing");
    let p = paths(&d, "/nonexistent/krill-holder", "/usr/bin/true");
    let e = connect(&p, &hello()).unwrap_err();
    assert!(matches!(&e, Error::Missing(x) if x == &p.holder), "{e}");
    assert!(e.to_string().contains("/nonexistent/krill-holder"));
    assert!(
        e.to_string().contains("cargo build --workspace --bins"),
        "{e}"
    );
}

#[test]
fn holder_that_dies_is_reported() {
    let d = dir("dies");
    #[cfg(unix)]
    let p = paths(&d, "/usr/bin/false", "/usr/bin/true");
    #[cfg(windows)]
    let p = {
        let system = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap()
            .join("System32");
        Paths {
            socket: d.join("run/krilld.sock"),
            holder: system.join("where.exe"),
            krilld: system.join("cmd.exe"),
        }
    };
    let e = connect(&p, &hello()).unwrap_err();
    assert!(matches!(e, Error::HolderExited(s) if !s.success()), "{e}");
    // 바로 다시 붙으면 holder를 또 띄우지 않고 직전 실패를 보고한다.
    let again = connect(&p, &hello()).unwrap_err();
    assert!(
        matches!(&again, Error::Backoff { last, .. } if *last == e.to_string()),
        "{again}"
    );
    assert_eq!(again.holder_exit_code(), e.holder_exit_code());
    std::fs::remove_dir_all(&d).ok();
}

/// A bootstrap that the Job refuses to let break away is not relaunched in this process.
#[cfg(windows)]
#[test]
fn job_denied_holder_is_not_relaunched() {
    static ESCAPES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let d = dir("job-denied");
    std::fs::create_dir_all(&d).unwrap();
    let holder = d.join("holder.cmd");
    std::fs::write(&holder, "@echo x>>\"%~dp0starts.txt\"\r\n@exit /b 5\r\n").unwrap();
    let system = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap()
        .join("System32");
    let p = Paths {
        socket: d.join("run/krilld.sock"),
        holder,
        krilld: system.join("cmd.exe"),
    };
    let e = connect(&p, &hello()).unwrap_err();
    assert!(e.is_job_restricted(), "{e}");
    std::thread::sleep(launch_backoff(1) + Duration::from_millis(200));
    let again = connect(&p, &hello()).unwrap_err();
    assert!(
        matches!(again, Error::Backoff { .. }) && again.is_job_restricted(),
        "{again}"
    );
    let starts = std::fs::read_to_string(d.join("starts.txt")).unwrap();
    assert_eq!(starts.lines().count(), 1, "{starts}");

    // 앱이 Job 밖 기동기를 등록하면 같은 bootstrap 인수로 부르고, 실패하면 거부를 그대로 알리며 백오프 뒤 다시 시도한다.
    set_job_escape(|holder, args, dir| {
        ESCAPES.lock().unwrap().push(format!(
            "{} {args:?} {}",
            holder.display(),
            dir.unwrap().display()
        ));
        Err(io::ErrorKind::NotFound.into())
    });
    std::thread::sleep(launch_backoff(2) + Duration::from_millis(200));
    let e = connect(&p, &hello()).unwrap_err();
    assert!(e.is_job_restricted(), "{e}");
    let starts = std::fs::read_to_string(d.join("starts.txt")).unwrap();
    assert_eq!(starts.lines().count(), 2, "{starts}");
    assert_eq!(
        *ESCAPES.lock().unwrap(),
        [format!(
            "{} {:?} {}",
            p.holder.display(),
            [
                "--bootstrap",
                &*p.krilld.to_string_lossy(),
                &*p.socket.to_string_lossy()
            ],
            d.join("run").display()
        )]
    );
    std::fs::remove_dir_all(&d).ok();
}

/// A-05: 띄운 뒤 핸드셰이크가 다시 해도 안 되는 오류로 끝나면 띄운 holder를 남기지 않는다. 남기면 그 holder가
/// krilld를 30초마다 영구 재기동한다. 그 holder는 고아 krilld에게서 세션을 넘겨받았을 수 있어 SIGKILL하지 않고
/// 종료 신호로 세션을 새 krilld에 넘기고 끝나게 한다.
#[cfg(unix)]
#[test]
fn launched_holder_is_stopped_gracefully_when_connect_fails() {
    use std::os::unix::fs::PermissionsExt as _;
    let d = dir("launch-fails");
    std::fs::create_dir_all(d.join("run")).unwrap();
    let pid_file = d.join("holder.pid");
    let handed = d.join("handed-off");
    let holder = d.join("holder.sh");
    std::fs::write(
        &holder,
        format!(
            "#!/bin/sh\ntrap \"touch '{}'; exit 0\" TERM\necho $$ > '{}'\nwhile :; do sleep 0.05; done\n",
            handed.display(),
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(0o755)).unwrap();
    let p = Paths {
        socket: d.join("run/krilld.sock"),
        holder: holder.clone(),
        krilld: holder,
    };
    let socket = p.socket.clone();
    let pid_wait = pid_file.clone();
    // 띄운 holder가 뜬 뒤에야 소켓이 생기고, 붙으면 깨진 프레임을 보낸다(InvalidData: absent·transition 아님).
    let server = thread::spawn(move || {
        while !pid_wait.exists() {
            thread::sleep(POLL);
        }
        let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(&[0, 0, 0, 0]).unwrap();
        thread::sleep(Duration::from_millis(200));
    });
    let e = connect(&p, &hello()).unwrap_err();
    assert!(matches!(e, Error::Io(_)), "{e}");
    server.join().unwrap();
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let alive = Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .status()
        .unwrap()
        .success();
    Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .ok();
    assert!(!alive, "connect left the launched holder running");
    assert!(
        handed.exists(),
        "connect killed the launched holder before it could hand its sessions off"
    );
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn launch_backoff_grows_to_a_minute() {
    let secs: Vec<_> = [1, 2, 3, 7, 8, 100]
        .map(|n| launch_backoff(n).as_secs())
        .into();
    assert_eq!(secs, [1, 2, 4, 60, 60, 60]);
}

#[test]
fn long_socket_path_is_rejected() {
    let d = dir(&"x".repeat(100));
    let e = connect(&paths(&d, "/usr/bin/true", "/usr/bin/true"), &hello()).unwrap_err();
    assert!(matches!(e, Error::PathTooLong(_)), "{e}");
}

#[test]
fn escape_xml() {
    assert_eq!(escape("a&<b>\"한"), "a&amp;&lt;b&gt;\"한");
}

/// 다른 기동자가 락을 놓지 않으면 무한히 기다리지 않고 `LockTimeout`으로 끝난다(OWE-484).
#[test]
fn held_launch_lock_times_out() {
    let d = dir("lock");
    let sock = d.join("run/krilld.sock");
    let _held = launch_lock(&sock, Duration::ZERO).unwrap();
    // flock은 열린 파일 설명마다라 같은 프로세스에서 다시 열어도 막힌다.
    let e = launch_lock(&sock, Duration::from_millis(50)).unwrap_err();
    assert!(matches!(e, Error::LockTimeout), "{e}");
    std::fs::remove_dir_all(&d).ok();
}

/// krilld가 Hello 직후 연결을 닫아도 협상은 성공한다. macOS는 피어가 닫힌 소켓의 `setsockopt`를 EINVAL로
/// 거부해 타임아웃 해제에서 실패했다(OWE-487). 닫힘 시점이 경합이라 여러 번 돌린다.
#[test]
fn handshake_survives_server_closing_after_hello() {
    const N: usize = 20_000;
    let d = dir("close");
    std::fs::create_dir_all(&d).unwrap();
    let sock = d.join("k.sock");
    let lis = crate::os::net::UnixListener::bind(&sock).unwrap();
    let server = ServerHello {
        proto_min: ipc::PROTO_MIN,
        proto_max: ipc::PROTO_MAX,
        features: ipc::FEATURES,
        build: "test".to_owned(),
        instance_id: 1,
    };
    let frame = server.encode().unwrap();
    let t = thread::spawn(move || {
        for _ in 0..N {
            let (mut s, _) = lis.accept().unwrap();
            s.write_all(&frame).unwrap();
            ipc::read_frame(&mut s).unwrap();
        }
    });
    for _ in 0..N {
        handshake(&sock, &hello(), HELLO_TIMEOUT).unwrap();
    }
    t.join().unwrap();
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn retry_delay_doubles_to_cap() {
    let got: Vec<u128> = (0..6).map(|k| retry_delay(k).as_millis()).collect();
    assert_eq!(got, [50, 100, 200, 400, 500, 500]);
    assert_eq!(retry_delay(u32::MAX), Duration::from_millis(500));
}

#[test]
fn watch_hello_negotiates_only_holder_watch() {
    let h = watch_hello(ClientRole::App, "w");
    assert_eq!(h.features, FEAT_HOLDER_WATCH);
    assert_eq!((h.proto_min, h.proto_max), (ipc::PROTO_MIN, ipc::PROTO_MAX));
}

/// holder 감시 비트는 128(postcard varint 0x80 0x01)이다. 삭제 확장(32)과 혼동하면 fixture가 실패한다.
#[test]
fn watch_hello_feature_fixture() {
    let hello = watch_hello(ClientRole::App, "w");
    let fixture = [8, 0, 0, 0, 0x02, 1, 1, 0x80, 0x01, 0, 1, b'w'];
    assert_eq!(hello.encode().unwrap(), fixture);
    let (kind, body) = ipc::read_frame(&mut &fixture[..]).unwrap().unwrap();
    assert_eq!(ClientHello::decode(kind, &body).unwrap(), hello);
    let server = ServerHello {
        proto_min: ipc::PROTO_MIN,
        proto_max: ipc::PROTO_MAX,
        features: ipc::FEATURES,
        build: "test".to_owned(),
        instance_id: 1,
    };
    let negotiated = ipc::negotiate(&server, &hello).unwrap();
    assert_eq!(negotiated.features, 128);
    assert_eq!(
        negotiated.features & crate::control::FEAT_WORKTREE_REMOVE,
        0
    );
    assert_eq!(negotiated.features & crate::control::FEAT_WORKTREE, 0);
}

#[test]
fn holder_status_frozen_fixtures() {
    for (status, byte) in [
        (HolderStatus::Linked, 0),
        (HolderStatus::Orphan, 1),
        (HolderStatus::Standalone, 2),
    ] {
        let fixture = [2, 0, 0, 0, 0x29, byte];
        assert_eq!(status.encode().unwrap(), fixture);
        let (kind, body) = ipc::read_frame(&mut &fixture[..]).unwrap().unwrap();
        assert_eq!(HolderStatus::decode(kind, &body).unwrap(), status);
    }
    assert!(HolderStatus::decode(HOLDER_STATUS, &[3]).is_err());
    assert!(HolderStatus::decode(0, &[0]).is_err());
}

#[test]
fn holder_loss_wakes_watch_without_waiting_for_eof() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    server
        .write_all(&HolderStatus::Orphan.encode().unwrap())
        .unwrap();
    let started = Instant::now();
    wait_closed(&mut client);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "watch only returned on its read timeout"
    );
    // 서버 연결은 여전히 열려 있다: 프레임 자체가 감시를 깨웠다.
    server.write_all(&[0]).unwrap();
}

#[test]
fn old_daemon_watch_needs_no_status_frame() {
    let d = dir("old-watch");
    std::fs::create_dir_all(&d).unwrap();
    let sock = d.join("k.sock");
    let lis = crate::os::net::UnixListener::bind(&sock).unwrap();
    let t = thread::spawn(move || {
        let (mut s, _) = lis.accept().unwrap();
        s.write_all(
            &ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: 0,
                build: "old".to_owned(),
                instance_id: 1,
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
        ipc::read_frame(&mut s).unwrap();
    });
    let c = handshake(&sock, &watch_hello(ClientRole::App, "old"), HELLO_TIMEOUT).unwrap();
    assert_eq!(c.holder_status, None);
    t.join().unwrap();
    std::fs::remove_dir_all(d).ok();
}

#[test]
#[cfg(unix)]
fn preflight_validates_executable() {
    use std::os::unix::fs::PermissionsExt as _;

    const ENOENT: i32 = 2;
    const ENOEXEC: i32 = 8;
    const EACCES: i32 = 13;

    let d = dir("preflight");
    std::fs::create_dir_all(&d).unwrap();

    assert_eq!(
        preflight(&d.join("missing")).unwrap_err().raw_os_error(),
        Some(ENOENT)
    );
    assert_eq!(
        preflight(Path::new("relative/bin"))
            .unwrap_err()
            .raw_os_error(),
        Some(ENOENT)
    );
    assert_eq!(preflight(&d).unwrap_err().raw_os_error(), Some(ENOENT));

    let noexec = d.join("noexec");
    std::fs::write(&noexec, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&noexec, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(preflight(&noexec).unwrap_err().raw_os_error(), Some(EACCES));

    let badfmt = d.join("badfmt");
    std::fs::write(&badfmt, [0xff_u8; 64]).unwrap();
    std::fs::set_permissions(&badfmt, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        preflight(&badfmt).unwrap_err().raw_os_error(),
        Some(ENOEXEC)
    );

    let valid = d.join("true-copy");
    std::fs::copy("/usr/bin/true", &valid).unwrap();
    preflight(&valid).unwrap();

    // 코드 페이지 해시가 깨진 Mach-O는 macOS arm64에서 페이지 폴트 시 커널이 자식을 SIGKILL로 종료한다 -> EPERM.
    // 코드서명 강제가 없는 Linux(CI 실측 ENOEXEC)·Intel Mac에서는 이 경로가 성립하지 않는다.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        const EPERM: i32 = 1;
        let corrupt = d.join("corrupt");
        let mut bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        // 임의 간격의 바이트는 최적화 빌드에서 실행하지 않는 페이지에 놓일 수 있다.
        // Mach-O 64의 LC_MAIN entryoff를 찾아 반드시 실행되는 코드 페이지 해시를 깨뜨린다.
        assert_eq!(
            u32::from_le_bytes(bytes[..4].try_into().unwrap()),
            0xfeed_facf
        );
        let ncmds = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        let mut offset = 32;
        let mut entry = None;
        for _ in 0..ncmds {
            let command = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
            if command == 0x8000_0028 {
                entry = Some(u64::from_le_bytes(
                    bytes[offset + 8..offset + 16].try_into().unwrap(),
                ));
                break;
            }
            offset += usize::try_from(size).unwrap();
        }
        let entry = usize::try_from(entry.expect("native test binary has LC_MAIN")).unwrap();
        // 서명 강제가 없는 환경에서도 BRK로 즉시 종료한다. 임의 한 바이트만 바꾸면
        // 테스트 실행기가 다시 시작돼 이 검사까지 재귀 실행할 수 있다.
        bytes[entry..entry + 4].copy_from_slice(&0xd420_0000_u32.to_le_bytes());
        std::fs::write(&corrupt, &bytes).unwrap();
        std::fs::set_permissions(&corrupt, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(preflight(&corrupt).unwrap_err().raw_os_error(), Some(EPERM));
    }

    std::fs::remove_dir_all(d).ok();
}

proptest::proptest! {
    #[test]
    fn holder_status_decoder_never_panics(body in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..64)) {
        if let Ok(status) = HolderStatus::decode(HOLDER_STATUS, &body) {
            let frame = status.encode().unwrap();
            let (kind, encoded) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            proptest::prop_assert_eq!(HolderStatus::decode(kind, &encoded).unwrap(), status);
        }
    }
}

#[test]
#[cfg(unix)]
fn paths_resolves_symlink_and_bundle_candidates() {
    use std::os::unix::fs::symlink;

    let d = dir("paths-symlink");
    let state = d.join("state");
    let local_bin = d.join("local-bin");
    let bundle_macos = d.join("Krill.app/Contents/MacOS");
    let bundle_helpers = d.join("Krill.app/Contents/Helpers");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(&bundle_macos).unwrap();
    std::fs::create_dir_all(&bundle_helpers).unwrap();

    let krill = bundle_macos.join("krill");
    let holder = bundle_helpers.join("krill-holder");
    let krilld = bundle_helpers.join("krilld");
    for f in [&krill, &holder, &krilld] {
        std::fs::write(f, b"").unwrap();
    }
    let link = local_bin.join("krill");
    symlink(&krill, &link).unwrap();

    let resolved = Paths::from_exe(&link, &state, &[]).unwrap();
    assert_eq!(resolved.holder, std::fs::canonicalize(&holder).unwrap());
    assert_eq!(resolved.krilld, std::fs::canonicalize(&krilld).unwrap());

    // 심볼릭 링크가 아닌 복사본이어도 앱 번들 후보가 주어지면 거기서 찾는다.
    let copied = d.join("copied/krill");
    std::fs::create_dir_all(copied.parent().unwrap()).unwrap();
    std::fs::write(&copied, b"").unwrap();
    let from_app = Paths::from_exe(&copied, &state, &[d.join("Krill.app")]).unwrap();
    assert_eq!(from_app.holder, holder);
    assert_eq!(from_app.krilld, krilld);

    // 온보딩 헬퍼 점검(OWE-714): 번들 Contents/MacOS 기준으로 Helpers의 holder·krilld를 찾는다.
    assert_eq!(exe_near(&bundle_macos, "krill"), krill);
    assert_eq!(exe_near(&bundle_macos, "krill-holder"), holder);
    assert_eq!(exe_near(&bundle_macos, "krilld"), krilld);

    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn stopped_daemon_is_detected_without_eof() {
    let (mut client, _stopped_server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let result = wait_responsive(&mut client, FEAT_HEARTBEAT);
    assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut));
}

/// 한 번 늦은 PONG은 허용한다(부하 PC에서 연결이 깜빡이지 않게). 첫 지연 뒤에도 정상 응답하는 동안은 버티고, 그 뒤
/// 연속으로 놓치면 그때서야 멈춘 데몬으로 판정한다. 서버는 끝까지 소켓을 닫지 않는다(macOS는 닫힌 피어에 EINVAL을 준다).
#[test]
fn one_late_pong_does_not_declare_the_daemon_stopped() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    let probe = Duration::from_millis(400);
    let answer = std::thread::spawn(move || {
        let (kind, body) = ipc::read_frame(&mut server).unwrap().unwrap();
        let nonce = ping_nonce(kind, &body).unwrap();
        std::thread::sleep(Duration::from_millis(550)); // probe보다 늦다: 한 번 놓친다(두 번째 마감 800ms 안)
        server.write_all(&pong(nonce).unwrap()).unwrap();
        let until = std::time::Instant::now() + Duration::from_millis(600);
        server
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        while std::time::Instant::now() < until {
            if let Ok(Some((kind, body))) = ipc::read_frame(&mut server) {
                let nonce = ping_nonce(kind, &body).unwrap();
                server.write_all(&pong(nonce).unwrap()).unwrap();
            }
        }
        std::thread::sleep(Duration::from_millis(1500)); // 이후 침묵(소켓은 연다)
        drop(server);
    });
    let started = std::time::Instant::now();
    let result = watch_for(&mut client, Duration::from_millis(50), probe);
    let elapsed = started.elapsed();
    assert!(
        result.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut),
        "a silent daemon is still detected"
    );
    // 수정 전에는 첫 놓침(약 400ms)에 바로 끊었다. 지금은 지연 응답(550ms)과 정상 응답 구간(600ms)을 지나서야 끊는다.
    assert!(
        elapsed >= Duration::from_millis(1000),
        "gave up on the first late PONG: {elapsed:?}"
    );
    answer.join().unwrap();
}

/// 멈춘 데몬 감지 번호는 고정이다(ARCHITECTURE §4.3). 바뀌면 N-1 호환 위반이다.
#[test]
fn heartbeat_numbers_are_frozen() {
    assert_eq!(FEAT_HEARTBEAT, 1 << 45);
    assert_eq!((PING, PONG), (0x43, 0x63));
    assert_eq!(
        heartbeat_hello(ClientRole::App, "w").features,
        (1 << 7) | (1 << 45)
    );
    assert!(is_watch(heartbeat_hello(ClientRole::App, "w").features));
    assert!(is_watch(FEAT_HOLDER_WATCH));
    assert!(!is_watch(FEAT_HOLDER_WATCH | crate::input::FEAT_INPUT));
    assert!(!is_watch(0));
}

/// ping/pong nonce는 그대로 되돌아온다. krilld가 답하는 형식과 같다.
#[test]
fn ping_pong_roundtrip() {
    let frame = ping(7).unwrap();
    let (kind, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
    assert_eq!(ping_nonce(kind, &body).unwrap(), 7);
    let frame = pong(7).unwrap();
    let (kind, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
    assert_eq!(pong_nonce(kind, &body).unwrap(), 7);
    assert!(ping_nonce(PONG, &body).is_err());
    assert!(pong_nonce(PING, &body).is_err());
}

/// 미지원 데몬에는 ping을 보내지 않고 기존 EOF 감시로 동작한다.
#[test]
fn unsupported_daemon_falls_back_to_eof_watch() {
    // Orphan 통보가 오면 응답 있음으로 본다.
    let (mut client, mut server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    server
        .write_all(&HolderStatus::Orphan.encode().unwrap())
        .unwrap();
    wait_responsive(&mut client, FEAT_HOLDER_WATCH).unwrap();
    // 조용히 닫힌 연결도 정상 종료로 본다.
    let (mut client, server) = UnixStream::pair().unwrap();
    drop(server);
    wait_responsive(&mut client, 0).unwrap();
}

/// OWE-771: Cargo 테스트 실행 파일(`deps/`)이나 임시 `HOME`(`HOME=/tmp/...`)에서는
/// 설치본 `/Applications/Krill.app` 또는 `~/Applications/Krill.app`을 후보로 쓰지 않는다.
#[test]
fn paths_dev_excludes_installed_krill_app_in_tests_and_temp_home() {
    assert!(!allow_installed_apps_for_paths(
        Path::new("/Volumes/krill-build/targets/shared/debug/deps/krill_app-1234"),
        Some(Path::new("/Users/me")),
    ));
    assert!(!allow_installed_apps_for_paths(
        Path::new("/usr/local/bin/krill"),
        Some(Path::new("/tmp/kint-home.abc")),
    ));
    assert!(!allow_installed_apps_for_paths(
        Path::new("/usr/local/bin/krill"),
        Some(Path::new("/private/tmp/krill-home-123")),
    ));
    assert!(!allow_installed_apps_for_paths(
        Path::new("/usr/local/bin/krill"),
        Some(&std::env::temp_dir().join("owe728-home")),
    ));
    assert!(allow_installed_apps_for_paths(
        Path::new("/usr/local/bin/krill"),
        Some(Path::new("/Users/me")),
    ));

    let dev = Paths::dev().unwrap();
    assert!(
        !dev.holder.starts_with("/Applications/Krill.app"),
        "test Paths::dev() must not fall back to /Applications/Krill.app: {:?}",
        dev.holder
    );
    assert!(
        !dev.krilld.starts_with("/Applications/Krill.app"),
        "test Paths::dev() must not fall back to /Applications/Krill.app: {:?}",
        dev.krilld
    );
}

#[test]
fn absent_socket_errors_are_platform_specific() {
    assert!(is_absent(&io::Error::from(io::ErrorKind::NotFound)));
    assert!(is_absent(&io::Error::from(
        io::ErrorKind::ConnectionRefused
    )));
    assert_eq!(
        is_absent(&io::Error::from_raw_os_error(10050)),
        cfg!(windows)
    );
    assert!(!is_absent(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
}

#[cfg(windows)]
#[test]
fn windows_executable_prefixes_preserve_dos_unc_and_device_paths() {
    for (input, expected) in [
        (
            r"\\?\C:\사용자 이름\Krill\krill.exe",
            r"C:\사용자 이름\Krill\krill.exe",
        ),
        (
            r"\\?\UNC\server\share\Krill\krill.exe",
            r"\\server\share\Krill\krill.exe",
        ),
        (r"\\.\device", r"\\.\device"),
    ] {
        assert_eq!(executable_path(Path::new(input)), Path::new(expected));
    }
}

#[cfg(windows)]
#[test]
fn windows_paths_choose_flat_then_exact_version_holder() {
    let root = dir("windows-holder-candidates");
    std::fs::create_dir_all(&root).unwrap();
    let app = root.join("krill-app.exe");
    let holder = root.join("krill-holder.exe");
    let current = root.join(format!("krill-holder-{}.exe", crate::release_version()));
    let old = root.join("krill-holder-0.0.0.exe");
    for path in [&app, &current, &old] {
        std::fs::write(path, b"MZ").unwrap();
    }
    let paths = Paths::from_exe(&app, &root.join("state"), &[]).unwrap();
    // `from_exe` canonicalizes, which expands 8.3 short names in `temp_dir()` (`RUNNER~1`).
    assert_eq!(
        paths.holder,
        executable_path(&std::fs::canonicalize(&current).unwrap())
    );
    assert!(!paths.holder.to_string_lossy().starts_with(r"\\?\"));
    std::fs::write(&holder, b"MZ").unwrap();
    assert_eq!(exe_near(&root, "krill-holder"), holder);
    std::fs::remove_file(&holder).unwrap();
    std::fs::remove_file(&current).unwrap();
    assert_eq!(exe_near(&root, "krill-holder"), holder);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn short_socket_override_keeps_long_state_and_isolates_installations() {
    let a = PathBuf::from(format!(
        r"C:\Users\{}\AppData\Local\Krill",
        "한글".repeat(50)
    ));
    let root = std::ffi::OsStr::new(r"C:\ks\private-user");
    let socket = socket_path_in(&a, Some(root)).unwrap();
    assert!(socket.starts_with(root));
    assert!(socket.as_os_str().as_encoded_bytes().len() + 4 < SUN_PATH_MAX);
    assert_eq!(socket_path_in(&a, Some(root)).unwrap(), socket);
    assert_ne!(
        socket_path_in(&a.join("another"), Some(root)).unwrap(),
        socket
    );
    assert_eq!(socket_path_in(&a, None).unwrap(), a.join("run/krilld.sock"));
    assert!(socket_path_in(&a, Some("relative".as_ref())).is_err());
    assert!(socket_path_in(&a, Some(format!(r"C:\{}", "long".repeat(30)).as_ref())).is_err());
}

#[test]
fn session_exported_default_state_dir_is_not_isolation() {
    let default = Path::new("/Users/u/Library/Application Support/dev.krill.app");
    let exported = OsStr::new("/Users/u/Library/Application Support/dev.krill.app/");
    assert!(!is_isolated(Some(exported), Some(default)));
    assert!(!is_isolated(None, Some(default)));
    assert!(is_isolated(
        Some(OsStr::new("/tmp/mk-1/state")),
        Some(default)
    ));
    assert!(is_isolated(Some(exported), None));
}

#[test]
fn timeout_invariants_hold_on_every_os() {
    assert_eq!(
        default_hello_timeout_for(ClientRole::App, false),
        HELLO_TIMEOUT
    );
    assert_eq!(
        default_hello_timeout_for(ClientRole::Cli, false),
        HELLO_TIMEOUT
    );
    assert_eq!(
        default_hello_timeout_for(ClientRole::Hook, false),
        HELLO_TIMEOUT
    );
    assert_eq!(
        default_hello_timeout_for(ClientRole::Hook, true),
        HELLO_TIMEOUT
    );
    assert_eq!(
        default_hello_timeout_for(ClientRole::App, true),
        SIGNED_HELLO_TIMEOUT
    );
    assert_eq!(
        default_hello_timeout_for(ClientRole::Cli, true),
        SIGNED_HELLO_TIMEOUT
    );
    assert!(UNDER_LOCK_HELLO_TIMEOUT <= HELLO_TIMEOUT);
    assert!(UNDER_LOCK_BUDGET + Duration::from_secs(1) < LOCK_TIMEOUT);
}

#[test]
fn non_watch_connect_releases_launch_lock_before_second_handshake() {
    let d = dir("rel-lock");
    std::fs::create_dir_all(d.join("run")).unwrap();
    let socket = d.join("run/krilld.sock");
    let holder = d.join("krill-holder");
    std::fs::write(&holder, b"not an executable").unwrap();
    let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
    let (second_entered_tx, second_entered_rx) = std::sync::mpsc::channel();
    let (release_second_tx, release_second_rx) = std::sync::mpsc::channel();

    let server = thread::spawn(move || {
        let server_hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 7,
        };
        // 1) Pre-lock probe hits a transient close -> forces connect_or_launch to acquire `_launch`.
        let (drop_stream, _) = listener.accept().unwrap();
        drop(drop_stream);

        // 2) Under-lock watch probe succeeds -> connect_or_launch must drop `_launch` right after.
        let (mut watch_stream, _) = listener.accept().unwrap();
        watch_stream
            .write_all(&server_hello.encode().unwrap())
            .unwrap();
        let (kind, body) = ipc::read_frame(&mut watch_stream).unwrap().unwrap();
        let watch_client = ClientHello::decode(kind, &body).unwrap();
        assert!(is_watch(watch_client.features));
        watch_stream
            .write_all(&HolderStatus::Linked.encode().unwrap())
            .unwrap();

        // 3) Second (non-watch) handshake stalls until the concurrent locker finishes probing `_launch`.
        let (mut main_stream, _) = listener.accept().unwrap();
        second_entered_tx.send(()).unwrap();
        release_second_rx.recv().unwrap();
        main_stream
            .write_all(&server_hello.encode().unwrap())
            .unwrap();
        let (kind, body) = ipc::read_frame(&mut main_stream).unwrap().unwrap();
        let main_client = ClientHello::decode(kind, &body).unwrap();
        assert!(!is_watch(main_client.features));
    });

    let paths = Paths {
        socket: socket.clone(),
        holder: holder.clone(),
        krilld: holder,
    };
    let conn_thread = thread::spawn(move || connect(&paths, &client_hello(ClientRole::App, "app")));

    second_entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("second handshake should begin");
    // While the second handshake is blocked in-flight, another launcher must acquire `_launch` immediately.
    let contender_lock = launch_lock(&socket, Duration::from_millis(250))
        .expect("`_launch` must be released before the second non-watch handshake");
    drop(contender_lock);
    release_second_tx.send(()).unwrap();

    let connected = conn_thread.join().unwrap().unwrap();
    assert!(!connected.launched);
    assert_eq!(connected.server.instance_id, 7);
    server.join().unwrap();
    std::fs::remove_dir_all(d).ok();
}

#[test]
fn await_successor_within_bounds_stalled_probe_to_deadline() {
    let d = dir("succ-bound");
    std::fs::create_dir_all(d.join("run")).unwrap();
    let socket = d.join("run/krilld.sock");
    let listener = crate::os::net::UnixListener::bind(&socket).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        // Hold accepted sockets open without sending ServerHello until the client finishes.
        let mut held = Vec::new();
        while done_rx.try_recv().is_err() {
            if let Ok((s, _)) = listener.accept() {
                held.push(s);
            }
        }
    });

    let started = Instant::now();
    let lock_deadline = started + Duration::from_millis(200);
    let err = await_successor_within(
        &socket,
        &hello(),
        io::ErrorKind::UnexpectedEof.into(),
        Duration::from_millis(150),
        Duration::from_secs(5),
        lock_deadline,
    )
    .unwrap_err();
    let elapsed = started.elapsed();
    assert!(matches!(err, Error::Io(_)), "{err}");
    assert!(
        elapsed < Duration::from_secs(1),
        "await_successor_within overshot budget ({elapsed:?})"
    );
    done_tx.send(()).ok();
    // Unblock listener.accept() before joining.
    UnixStream::connect(&socket).ok();
    server.join().unwrap();
    std::fs::remove_dir_all(d).ok();
}

#[test]
fn deadline_read_reads_already_buffered_pong_after_deadline_passed() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    server.write_all(&pong(42).unwrap()).unwrap();

    let expired = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut reader = DeadlineRead {
        stream: &mut client,
        deadline: expired,
        read: 0,
    };
    let (kind, body) = ipc::read_frame(&mut reader).unwrap().unwrap();
    assert_eq!(kind, PONG);
    assert_eq!(pong_nonce(kind, &body).unwrap(), 42);
    assert!(reader.read > 0);

    // With nothing further buffered and deadline still expired, it must fail with TimedOut.
    let mut empty_reader = DeadlineRead {
        stream: &mut client,
        deadline: expired,
        read: 0,
    };
    let err = ipc::read_frame(&mut empty_reader).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn paused_watch_reader_recovers_when_pong_is_already_buffered() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    let (pong_sent_tx, pong_sent_rx) = std::sync::mpsc::channel();
    let answer = thread::spawn(move || {
        // First ping: reply immediately before the reader wakes from its simulated App Nap pause.
        let (kind, body) = ipc::read_frame(&mut server).unwrap().unwrap();
        let nonce = ping_nonce(kind, &body).unwrap();
        server.write_all(&pong(nonce).unwrap()).unwrap();
        pong_sent_tx.send(()).unwrap();

        // Second ping after recovery must also succeed normally, then close cleanly.
        let (kind, body) = ipc::read_frame(&mut server).unwrap().unwrap();
        let nonce = ping_nonce(kind, &body).unwrap();
        server.write_all(&pong(nonce).unwrap()).unwrap();
        drop(server);
    });

    let probe = Duration::from_millis(80);
    let mut reads = 0u32;
    let res = watch_for_with(&mut client, Duration::from_millis(20), probe, || {
        reads = reads.saturating_add(1);
        if reads == 1 {
            pong_sent_rx.recv().unwrap();
            thread::sleep(probe.saturating_mul(2));
        }
    });
    assert!(
        res.is_ok(),
        "buffered PONG after wake must not fail: {res:?}"
    );
    answer.join().unwrap();
}

#[test]
fn paused_watch_reader_still_times_out_when_daemon_is_hung() {
    let (mut client, _hung_server) = UnixStream::pair().unwrap();
    let probe = Duration::from_millis(60);
    let mut reads = 0u32;
    let err = watch_for_with(&mut client, Duration::from_millis(20), probe, || {
        reads = reads.saturating_add(1);
        if reads == 1 {
            thread::sleep(probe.saturating_mul(2));
        }
    })
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn partial_pong_frame_timeout_does_not_retry_mid_frame() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    let (partial_sent_tx, partial_sent_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let answer = thread::spawn(move || {
        let (kind, body) = ipc::read_frame(&mut server).unwrap().unwrap();
        let nonce = ping_nonce(kind, &body).unwrap();
        let frame = pong(nonce).unwrap();
        server.write_all(&frame[..2]).unwrap();
        partial_sent_tx.send(()).unwrap();
        done_rx.recv().ok();
    });

    let mut reads = 0u32;
    let err = watch_for_with(
        &mut client,
        Duration::from_millis(50),
        Duration::from_millis(80),
        || {
            reads = reads.saturating_add(1);
            if reads == 1 {
                partial_sent_rx.recv().unwrap();
            }
        },
    )
    .unwrap_err();
    done_tx.send(()).ok();
    answer.join().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        reads, 1,
        "timed-out partial frame must abort immediately instead of retrying mid-frame"
    );
}

#[test]
fn sibling_exe_from_strips_windows_verbatim_prefix_and_finds_siblings() {
    let d = dir("sibling-exe");
    std::fs::create_dir_all(&d).unwrap();
    let suffix = std::env::consts::EXE_SUFFIX;
    let app = d.join(format!("krill-app{suffix}"));
    let cli = d.join(format!("krill{suffix}"));
    std::fs::write(&app, b"").unwrap();
    std::fs::write(&cli, b"").unwrap();

    let canonical_app = std::fs::canonicalize(&app).unwrap();
    let found = sibling_exe_from(&canonical_app, "krill").unwrap();
    assert_eq!(found, crate::os::canonicalize(&cli).unwrap());
    #[cfg(windows)]
    assert!(
        !found.to_string_lossy().starts_with(r"\\?\"),
        "Windows sibling_exe must strip verbatim prefix: {}",
        found.display()
    );
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn connection_refused_with_live_holder_lock_waits_without_launching_duplicate() {
    use std::os::unix::fs::PermissionsExt as _;

    let d = dir("live-holder-lock");
    std::fs::create_dir_all(&d).unwrap();
    let sock = d.join("krilld.sock");
    let launched_marker = d.join("duplicate-holder-launched");

    // Create a stale refusing socket file (simulating full backlog / restarting krilld).
    {
        let _stale = crate::os::net::UnixListener::bind(&sock).unwrap();
    }
    // Hold `<socket>.holder.lock` as a live `krill-holder` does.
    let holder_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(d.join("krilld.sock.holder.lock"))
        .unwrap();
    holder_lock.try_lock().unwrap();

    // Canary holder binary that marks if `connect()` mistakenly tries to launch a duplicate.
    let holder_bin = d.join("fake-holder.sh");
    std::fs::write(
        &holder_bin,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", launched_marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&holder_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let krilld_bin = d.join("fake-krilld");
    std::fs::write(&krilld_bin, b"").unwrap();
    let p = Paths {
        holder: holder_bin,
        krilld: krilld_bin,
        socket: sock.clone(),
    };

    // After 120ms, the existing holder's krilld comes up and serves ServerHello + HolderStatus::Linked.
    let srv_sock = sock.clone();
    let srv = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        std::fs::remove_file(&srv_sock).ok();
        let lis = crate::os::net::UnixListener::bind(&srv_sock).unwrap();
        let (mut stream, _) = lis.accept().unwrap();
        let server = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test-build".into(),
            instance_id: 777,
        };
        stream.write_all(&server.encode().unwrap()).unwrap();
        let _ = ipc::read_frame(&mut stream).unwrap().unwrap();
        stream
            .write_all(&HolderStatus::Linked.encode().unwrap())
            .unwrap();
    });

    let conn = connect(&p, &watch_hello(ClientRole::Cli, "live-holder-wait")).unwrap();
    assert_eq!(conn.server.instance_id, 777);
    assert!(
        !conn.launched,
        "must attach to existing holder without launching"
    );
    assert!(
        !launched_marker.exists(),
        "must not invoke duplicate holder while .holder.lock is held"
    );

    srv.join().unwrap();
    drop(holder_lock);
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn await_live_holder_returns_none_once_holder_lock_releases() {
    let d = dir("holder-lock-release");
    std::fs::create_dir_all(&d).unwrap();
    let sock = d.join("krilld.sock");
    {
        let _stale = crate::os::net::UnixListener::bind(&sock).unwrap();
    }
    let holder_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(d.join("krilld.sock.holder.lock"))
        .unwrap();
    holder_lock.try_lock().unwrap();

    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(80));
        drop(holder_lock);
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    let res = await_live_holder_within(
        &sock,
        &watch_hello(ClientRole::Cli, "release-test"),
        Duration::from_secs(2),
        Duration::from_millis(200),
        deadline,
    )
    .unwrap();
    assert!(
        res.is_none(),
        "once .holder.lock drops, await_live_holder_within must return Ok(None) so caller can launch"
    );
    releaser.join().unwrap();
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn ready_probe_timeout_caps_macos_hello_during_update_ready_window() {
    assert_eq!(
        ready_probe_timeout_for(ClientRole::App, true, true),
        HELLO_TIMEOUT
    );
    assert_eq!(
        ready_probe_timeout_for(ClientRole::App, true, false),
        SIGNED_HELLO_TIMEOUT
    );
    assert_eq!(
        ready_probe_timeout_for(ClientRole::Cli, false, false),
        HELLO_TIMEOUT
    );
}

#[test]
fn parse_lock_pid_and_lsof_pids_filter_invalid_and_self() {
    assert_eq!(parse_lock_pid("12345\n", 999), Some(12345));
    assert_eq!(parse_lock_pid("  42  ", 999), Some(42));
    assert_eq!(parse_lock_pid("", 999), None);
    assert_eq!(parse_lock_pid("0\n", 999), None);
    assert_eq!(parse_lock_pid("1\n", 999), None);
    assert_eq!(parse_lock_pid("999\n", 999), None);
    assert_eq!(parse_lock_pid("not-a-pid\n", 999), None);

    assert_eq!(
        parse_lsof_pids("1\n999\n1040\n1040\n2080\nbogus\n0\n", 999),
        vec![1040, 2080]
    );
}

#[test]
fn is_owned_krilld_ps_output_matches_only_same_uid_krilld() {
    assert!(is_owned_krilld_ps_output(
        "  501 /Applications/Krill.app/Contents/Helpers/krilld\n",
        501
    ));
    assert!(is_owned_krilld_ps_output(
        "501 /Users/owen/My Apps/Krill.app/Contents/Helpers/krilld\n",
        501
    ));
    assert!(is_owned_krilld_ps_output("1000 krilld\n", 1000));
    assert!(!is_owned_krilld_ps_output(
        "502 /Applications/Krill.app/Contents/Helpers/krilld\n",
        501
    ));
    assert!(!is_owned_krilld_ps_output(
        "501 /Applications/Krill.app/Contents/Helpers/krill-holder\n",
        501
    ));
    assert!(!is_owned_krilld_ps_output(
        "501 /Applications/Krill.app/Contents/MacOS/krill-app\n",
        501
    ));
    assert!(!is_owned_krilld_ps_output(
        "501 /Applications/Krill.app/Contents/MacOS/krill\n",
        501
    ));
    assert!(!is_owned_krilld_ps_output("", 501));
}

#[cfg(unix)]
#[test]
fn collect_verified_krilld_pids_falls_back_to_lsof_on_empty_or_stale_lock() {
    let d = dir("collect-pids");
    std::fs::create_dir_all(&d).unwrap();
    let lock = d.join("krilld.sock.lock");

    // 1) Recorded valid PID skips lsof fallback.
    std::fs::write(&lock, "4444\n").unwrap();
    let mut lsof_called = false;
    let pids = collect_verified_krilld_pids(&lock, 999, &|pid| pid == 4444, |_, _| {
        lsof_called = true;
        vec![5555]
    });
    assert_eq!(pids, vec![4444]);
    assert!(!lsof_called);

    // 2) Empty 0-byte lock file (0.4.15/0.4.16 daemon) falls back to lsof.
    std::fs::write(&lock, "").unwrap();
    let pids =
        collect_verified_krilld_pids(&lock, 999, &|pid| pid == 1040, |_, _| vec![1040, 2040]);
    assert_eq!(pids, vec![1040]);

    // 3) Stale unverified PID in lock file falls back to lsof.
    std::fs::write(&lock, "3333\n").unwrap();
    let pids = collect_verified_krilld_pids(&lock, 999, &|pid| pid == 5555, |_, _| vec![5555]);
    assert_eq!(pids, vec![5555]);

    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
fn spawn_flock_holder(lock_path: &Path, ignore_term: bool) -> std::process::Child {
    let script = if ignore_term {
        "import fcntl,os,signal,sys,time; signal.signal(signal.SIGTERM, signal.SIG_IGN); f=open(sys.argv[1],'a+'); fcntl.flock(f, fcntl.LOCK_EX); f.seek(0); f.truncate(0); f.write(f'{os.getpid()}\\n'); f.flush(); time.sleep(30)"
    } else {
        "import fcntl,os,sys,time; f=open(sys.argv[1],'a+'); fcntl.flock(f, fcntl.LOCK_EX); f.seek(0); f.truncate(0); f.write(f'{os.getpid()}\\n'); f.flush(); time.sleep(30)"
    };
    Command::new("python3")
        .args(["-c", script])
        .arg(lock_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[cfg(unix)]
fn wait_for_flock_holder(sock: &Path, lock: &Path, pid: u32) {
    let started = Instant::now();
    loop {
        let locked = socket_lock_held(sock);
        let file_pid = std::fs::read_to_string(lock)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        if locked && file_pid == Some(pid) {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "flock holder {pid} did not lock and write pid (locked={locked}, file_pid={file_pid:?})"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn recover_wedged_lock_terminates_via_term_and_kill_fallback_but_refuses_unverified() {
    let d = dir("recover-wedged");
    std::fs::create_dir_all(&d).unwrap();
    let sock = d.join("krilld.sock");
    let lock = d.join("krilld.sock.lock");

    // 1) Refuses to kill unverified process (e.g. krill-holder or non-krilld).
    let mut unverified = spawn_flock_holder(&lock, false);
    wait_for_flock_holder(&sock, &lock, unverified.id());
    let recovered = recover_wedged_lock_with(
        &sock,
        &lock,
        std::process::id(),
        |_| false,
        |_, _| Vec::new(),
        Duration::from_millis(200),
        Duration::from_millis(200),
    );
    assert!(!recovered, "unverified process must never be signaled");
    assert!(socket_lock_held(&sock));
    unverified.kill().ok();
    unverified.wait().ok();

    // 2) Recovers via SIGTERM when verified.
    let mut termable = spawn_flock_holder(&lock, false);
    let term_pid = termable.id();
    wait_for_flock_holder(&sock, &lock, term_pid);
    let recovered = recover_wedged_lock_with(
        &sock,
        &lock,
        std::process::id(),
        |pid| pid == term_pid,
        |_, _| Vec::new(),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    assert!(
        recovered,
        "verified wedged daemon should release on SIGTERM"
    );
    assert!(!socket_lock_held(&sock));
    termable.wait().ok();

    // 3) Escalates to SIGKILL when SIGTERM is ignored (deadlocked/unresponsive process).
    let mut stuck = spawn_flock_holder(&lock, true);
    let stuck_pid = stuck.id();
    wait_for_flock_holder(&sock, &lock, stuck_pid);
    let recovered = recover_wedged_lock_with(
        &sock,
        &lock,
        std::process::id(),
        |pid| pid == stuck_pid,
        |_, _| Vec::new(),
        Duration::from_millis(150),
        Duration::from_secs(5),
    );
    assert!(
        recovered,
        "verified wedged daemon ignoring SIGTERM must be cleared via SIGKILL"
    );
    assert!(!socket_lock_held(&sock));
    stuck.wait().ok();

    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn recover_wedged_lock_succeeds_when_successor_immediately_reacquires_lock() {
    let d = dir("recover-wedged-respawn");
    std::fs::create_dir_all(&d).unwrap();
    let sock = d.join("krilld.sock");
    let lock = d.join("krilld.sock.lock");

    let mut stuck = spawn_flock_holder(&lock, true);
    let stuck_pid = stuck.id();
    wait_for_flock_holder(&sock, &lock, stuck_pid);

    // Live krill-holder reaps the killed krilld and immediately respawns a successor that
    // re-acquires <socket>.lock before the caller's next poll tick.
    let lock_for_supervisor = lock.clone();
    let supervisor = thread::spawn(move || {
        stuck.wait().ok();
        let successor = spawn_flock_holder(&lock_for_supervisor, false);
        let successor_pid = successor.id();
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&lock_for_supervisor)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                == Some(successor_pid)
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        successor
    });

    let recovered = recover_wedged_lock_with(
        &sock,
        &lock,
        std::process::id(),
        |pid| pid == stuck_pid,
        |_, _| Vec::new(),
        Duration::from_millis(100),
        Duration::from_secs(5),
    );
    assert!(
        recovered,
        "recovery must succeed once the wedged PID exits even if a successor re-locks immediately"
    );

    let mut successor = supervisor.join().unwrap();
    assert!(
        successor.try_wait().unwrap().is_none(),
        "recovery must not terminate the newly spawned successor"
    );
    successor.kill().ok();
    successor.wait().ok();
    std::fs::remove_dir_all(&d).ok();
}
