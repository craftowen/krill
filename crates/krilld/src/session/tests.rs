use krill_proto::os::net::UnixStream;
use std::io::Write;
use std::net::Shutdown;
use std::path::PathBuf;

use krill_proto::input::{FEAT_INPUT, Input, InputAck, InputId, InputResult};
use krill_proto::ipc;
use krill_proto::roles::Role;
use krill_proto::screen::{Attach, Msg, Stream};
use krill_proto::search::{Direction, FEAT_SEARCH, SearchRequest};

use super::*;

#[test]
fn cross_review_recording_panic_still_publishes_raw_output_and_sequence() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(1),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let (_, rev, _) = guarded(&tap.0, 3, |engine| {
        engine.feed(b"abc", Feed::Live, &tap.0.look)
    });
    assert!(!publish_batch(&tap.0, 0, b"abc", rev, || panic!(
        "record failure"
    )));
    let end = lock(&tap.0.out).end;
    let actual = tap.read(0, 3);
    drop(pty.user);
    session.wait().unwrap();
    assert_eq!(
        end, 3,
        "capture/search must not wait forever after a recorder panic"
    );
    assert_eq!(actual, Read::Bytes(b"abc".to_vec()));
}

#[test]
fn input_is_processed_while_search_waits_for_recording() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(1),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    // 엔진 반영과 디스크 기록 사이를 고정한다. 검색은 publish까지 기다리지만 입력은 처리돼야 한다.
    lock(&tap.0.live).seq = 1;
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let attached = tap.clone();
    let worker = thread::spawn(move || {
        crate::attach::run_as(
            server,
            Attach {
                session: SessionId(1),
                stream: Stream::Screen { known: None },
            },
            1,
            FEAT_SEARCH | FEAT_INPUT,
            Some(attached),
            Role::Observer,
            crate::attach::FRAME_MIN,
        )
    });
    assert_eq!(
        ipc::read_frame(&mut client).unwrap().unwrap().0,
        krill_proto::screen::kind::ATTACHED
    );
    client
        .write_all(
            &SearchRequest {
                req: 1,
                query: "needle".into(),
                direction: Direction::Next,
                after: None,
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    client
        .write_all(
            &Input {
                id: InputId(1),
                bytes: b"input".to_vec(),
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    let reply = loop {
        match ipc::read_frame(&mut client) {
            Ok(Some((kind, body))) if kind == krill_proto::input::kind::INPUT_ACK => {
                break InputAck::decode(kind, &body).ok();
            }
            Ok(Some(_)) => {}
            _ => break None,
        }
    };
    // 실패해도 우리가 띄운 스레드·PTY를 정리한 뒤 판정한다.
    tap.0.publish(b"x", 0, false);
    client.shutdown(Shutdown::Both).unwrap();
    drop(client);
    worker.join().unwrap().ok();
    drop(pty.user);
    session.wait().unwrap();
    assert_eq!(
        reply,
        Some(InputAck {
            id: InputId(1),
            result: InputResult::Denied,
        }),
        "search must not block the input request loop"
    );
}

/// 콜드 세그먼트의 read를 FIFO에서 멈춰 두어도 같은 연결의 INPUT을 처리한다.
#[test]
fn input_is_processed_while_cold_history_read_is_blocked() {
    use crate::store::{Limits, Store};
    use krill_proto::screen::{HistoryRequest, Source};
    use std::os::unix::fs::OpenOptionsExt as _;

    let root = std::env::temp_dir().join(format!("krill-history-input-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let store = Store::open(&root, Limits::default()).unwrap();
    let size = WinSize { cols: 80, rows: 24 };
    let rec = store.recorder(SessionId(1), size).unwrap();
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(1),
        pty.controller,
        size,
        Arc::new(Appearance::load(PathBuf::new())),
        Some(rec),
    )
    .unwrap();
    let tap = session.tap();
    let fifo = store
        .session_dir(SessionId(1))
        .join("seg-00000000000000000000.krs");
    std::fs::create_dir_all(fifo.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("/usr/bin/mkfifo")
            .args(["-m", "600"])
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let attached = tap.clone();
    let worker = thread::spawn(move || {
        crate::attach::run_as(
            server,
            Attach {
                session: SessionId(1),
                stream: Stream::Screen { known: None },
            },
            1,
            FEAT_INPUT,
            Some(attached),
            Role::Observer,
            crate::attach::FRAME_MIN,
        )
    });
    client
        .write_all(
            &HistoryRequest {
                req: 1,
                source: Source::Cold { page: 0 },
                skip: 0,
                count: 1,
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    // 제한된 시간 안에 읽기 시작을 확인하고 fd를 유지해 read의 EOF를 막는다.
    let writer = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(file) => return Some(file),
                Err(error)
                    if error.raw_os_error() == Some(libc::ENXIO) && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(2));
                }
                _ => return None,
            }
        }
    });
    let blocked_read = writer.join().unwrap();
    let started = blocked_read.is_some();
    client
        .write_all(
            &Input {
                id: InputId(1),
                bytes: b"input".to_vec(),
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    let reply = loop {
        match ipc::read_frame(&mut client) {
            Ok(Some((kind, body))) if kind == krill_proto::input::kind::INPUT_ACK => {
                break InputAck::decode(kind, &body).ok();
            }
            Ok(Some(_)) => {}
            _ => break None,
        }
    };
    // 회귀 시에도 read를 풀고 테스트 소유 스레드와 PTY부터 정리한다.
    drop(blocked_read);
    client.shutdown(Shutdown::Both).unwrap();
    worker.join().unwrap().ok();
    drop(pty.user);
    session.wait().unwrap();
    std::fs::remove_dir_all(root).ok();
    assert!(started, "cold history must start reading the test segment");
    assert_eq!(
        reply,
        Some(InputAck {
            id: InputId(1),
            result: InputResult::Denied
        }),
        "cold history must not block the input request loop"
    );
}

/// OWE-474: `guarded`는 엔진 panic을 잡고 엔진을 새로 만든 뒤 `false`를 돌려준다.
/// 실제 주입원이던 kitty 키보드 스택 overflow는 좁은 포크에서 고쳐져 출력 바이트로는
/// 더 이상 panic을 일으킬 수 없으므로, panic 자체를 클로저로 넣어 격리 기제(P4)를 확인한다.
#[test]
fn guarded_rebuilds_engine_after_panic() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let size = WinSize { cols: 80, rows: 24 };
    let look = Arc::new(Appearance::load(PathBuf::new()));
    let shared = Shared {
        id: SessionId(1),
        clients: Mutex::default(),
        composer_turn: Mutex::default(),
        input: Mutex::default(),
        capture: Mutex::default(),
        history_access: Mutex::default(),
        live: Mutex::new(Live {
            engine: Engine::new(size),
            revision: 0,
            history_epoch: 0,
            seq: 0,
            last_output: Instant::now(),
            input_since_done: true,
            last_input_ns: 0,
            last_human_input_ns: 0,
            done_ns: 0,
            viewers: 0,
            epoch: 0,
            parked: false,
            resized: None,
            size,
        }),
        gaps: Mutex::new(Vec::new()),
        master: pty.controller,
        look: Arc::clone(&look),
        out: Mutex::new(Out {
            ring: VecDeque::new(),
            end: 0,
            revision: 0,
            closed: false,
            generation: 0,
        }),
        changed: Condvar::new(),
        shown: Condvar::new(),
        paused: AtomicBool::new(false),
        store: None,
        reader: Mutex::new(None),
    };
    // panic한 묶음은 `false`를 돌리고, 원본 끝은 먹은 바이트만큼 민다.
    // 복구 엔진은 시작 크기가 아니라 현재 크기(리사이즈 반영)로 만든다(K-19).
    lock(&shared.live).size = WinSize {
        cols: 100,
        rows: 40,
    };
    let (ok, ..) = guarded(&shared, 3, |_| panic!("OWE-474 격리 확인용 주입"));
    assert!(!ok);
    assert_eq!(lock(&shared.live).seq, 3);
    assert_eq!(
        lock(&shared.live).engine.screen_text().lines().count(),
        40,
        "recovered engine must use the current size, not the start size"
    );
    // 교체된 엔진은 다시 정상 동작한다.
    let (ok, ..) = guarded(&shared, 0, |e| e.feed(b"hi", Feed::Live, &look));
    assert!(ok);
    assert!(
        lock(&shared.live).engine.screen_text().contains("hi"),
        "교체된 엔진이 출력을 반영해야 한다"
    );
    drop(pty.user);
}

/// OWE-586: 유휴 세션은 화면을 문자열화하지 않는다. revision이 그대로면 `None`이라
/// 보조 감시(monitor)가 100ms마다 20세션 전체를 문자열화하는 비용이 사라진다.
#[test]
fn idle_sessions_do_not_restringify_unchanged_evidence() {
    let look = Arc::new(Appearance::load(PathBuf::new()));
    let mut sessions = Vec::new();
    for id in 0..20 {
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let session = Session::start(
            SessionId(id),
            pty.controller,
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&look),
            None,
        )
        .unwrap();
        sessions.push((session, pty.user));
    }
    let mut extractions = 0;
    for (session, _) in &sessions {
        let tap = session.tap();
        let (_, _, revision) = tap.evidence_since(None).unwrap();
        for _ in 0..200 {
            extractions += usize::from(tap.evidence_since(Some(revision)).is_some());
        }
        // resize도 revision을 올리므로 출력 없이 캐시를 무효화해야 한다.
        tap.resize(WinSize {
            cols: 100,
            rows: 30,
        })
        .unwrap();
        assert!(tap.evidence_since(Some(revision)).is_some());
    }
    for (session, user) in sessions {
        drop(user);
        session.wait().unwrap();
    }
    assert_eq!(extractions, 0, "unchanged screen was stringified");
}

#[test]
fn disconnected_input_waiter_cancels_before_turn_is_available() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(609),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let held_tap = tap.clone();
    let held = lock(&held_tap.0.input);
    let (client, server) = UnixStream::pair().unwrap();
    let (done, recv) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        done.send(tap.write_input(b"must not write", Some(server.as_fd())))
            .unwrap();
    });
    drop(client);
    let result = recv
        .recv_timeout(Duration::from_secs(1))
        .expect("HUP must cancel a lock waiter");
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
    drop(held);
    worker.join().unwrap();
    drop(pty.user);
}

/// 실제 raw PTY 입력 큐를 채운 뒤 연결을 닫는다. 프레임을 가로지른 시작 표지와 잘린 본문을 복구한다.
#[test]
fn disconnected_paste_appends_end_marker_after_partial_write() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
    termios.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios).unwrap();
    let session = Session::start(
        SessionId(610),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let (client, server) = UnixStream::pair().unwrap();
    let (done, recv) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        tap.write_input(b"\x1b[20", Some(server.as_fd())).unwrap();
        let mut body = b"0~".to_vec();
        body.extend(vec![b'x'; 1024 * 1024]);
        body.extend_from_slice(b"\x1b[201~");
        done.send(tap.write_input(&body, Some(server.as_fd())))
            .unwrap();
    });
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    // 64바이트 이상은 시작 표지뿐 아니라 본문도 PTY에 들어갔음을 보장한다.
    while got.len() < 64 {
        assert!(Instant::now() < deadline, "paste must reach the PTY");
        let mut fds = [PollFd::new(&pty.user, PollFlags::IN)];
        if poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 100_000_000,
            }),
        )
        .unwrap()
            > 0
        {
            let mut bytes = [0; 64];
            let n = read(&pty.user, &mut bytes).unwrap();
            got.extend_from_slice(bytes.get(..n).unwrap());
        }
    }
    assert!(matches!(
        recv.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(client);
    while !got.ends_with(b"\x1b[201~") {
        assert!(Instant::now() < deadline, "missing paste end marker");
        let mut fds = [PollFd::new(&pty.user, PollFlags::IN)];
        if poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 100_000_000,
            }),
        )
        .unwrap()
            > 0
        {
            let mut bytes = [0; 4096];
            let n = read(&pty.user, &mut bytes).unwrap();
            got.extend_from_slice(bytes.get(..n).unwrap());
        }
    }
    assert!(got.starts_with(b"\x1b[200~"));
    assert!(
        got.len() < 1024 * 1024,
        "abandoned paste body must be discarded"
    );
    assert_eq!(
        recv.recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap_err()
            .kind(),
        io::ErrorKind::ConnectionAborted
    );
    worker.join().unwrap();
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn disconnect_between_paste_frames_also_closes_the_paste() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
    termios.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios).unwrap();
    let session = Session::start(
        SessionId(611),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let worker = thread::spawn(move || {
        crate::attach::run(
            server,
            Attach {
                session: SessionId(611),
                stream: Stream::Screen { known: None },
            },
            1,
            FEAT_INPUT,
            Some(tap),
        )
    });
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    ipc::read_frame(&mut client).unwrap().unwrap();
    client
        .write_all(
            &Input {
                id: InputId(1),
                bytes: b"\x1b[200~body\x1b[20".to_vec(),
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    // ack까지 기다려 첫 프레임의 입력이 적용됐음을 보장한다.
    loop {
        if ipc::read_frame(&mut client).unwrap().unwrap().0 == krill_proto::input::kind::INPUT_ACK {
            break;
        }
    }
    drop(client);
    let result = worker.join().unwrap();
    assert!(
        result.is_ok()
            || result.is_err_and(|error| matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ))
    );
    let mut bytes = [0; 64];
    let n = read(&pty.user, &mut bytes).unwrap();
    assert_eq!(bytes.get(..n).unwrap(), b"\x1b[200~body\x1b[201~");
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn paste_cleanup_race_is_repaired_before_the_next_writer() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
    termios.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios).unwrap();
    let session = Session::start(
        SessionId(612),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let (client, server) = UnixStream::pair().unwrap();
    tap.write_input(b"\x1b[200~body", Some(server.as_fd()))
        .unwrap();
    drop(client);
    let held = lock(&tap.0.input);
    tap.finish_input(); // 다른 입력이 잠금을 쥐고 있어 연결 정리가 즉시 끝난 경우.
    drop(held);
    thread::spawn(move || tap.write_input(b"NEXT", None))
        .join()
        .unwrap()
        .unwrap();
    let mut bytes = [0; 64];
    let n = read(&pty.user, &mut bytes).unwrap();
    assert_eq!(bytes.get(..n).unwrap(), b"\x1b[200~body\x1b[201~NEXT");
    drop(pty.user);
    session.wait().unwrap();
}

/// K-05: PTY 읽기 오류 재시도 간격은 25ms부터 두 배로 최대 800ms다.
/// 상한이 없으면 영구 오류 때 CPU를 쓰고, 재시도 자체가 없으면 리더가 끝나
/// PTY를 읽는 쪽이 없어 세션 출력이 영구 정지한다.
#[test]
fn read_error_backoff_is_capped() {
    assert_eq!(super::backoff(0), Duration::from_millis(25));
    assert_eq!(super::backoff(1), Duration::from_millis(50));
    assert_eq!(super::backoff(5), Duration::from_millis(800));
    assert_eq!(super::backoff(u32::MAX), Duration::from_millis(800));
}

/// K-19: 엔진 panic 복구에 쓰는 크기는 마지막 리사이즈 크기다.
/// 시작 크기로 되돌리면 화면 격자가 PTY 크기와 다음 resize까지 어긋난다.
#[test]
fn live_size_tracks_resize_for_panic_recovery() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(613),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    assert_eq!(lock(&tap.0.live).size, WinSize { cols: 80, rows: 24 });
    tap.resize(WinSize {
        cols: 100,
        rows: 40,
    })
    .unwrap();
    assert_eq!(
        lock(&tap.0.live).size,
        WinSize {
            cols: 100,
            rows: 40
        }
    );
    // 거대 크기는 잘린 값으로 기록된다(K-01). 복구 엔진도 잘린 격자다.
    tap.resize(WinSize {
        cols: u16::MAX,
        rows: u16::MAX,
    })
    .unwrap();
    assert_eq!(
        lock(&tap.0.live).size,
        WinSize {
            cols: krill_proto::screen::MAX_COLS,
            rows: krill_proto::screen::MAX_LINES,
        }
    );
    drop(pty.user);
    session.wait().unwrap();
}

/// OWE-873b: 화면 스트림에서 `ClearScrollback`을 보내면 핫·콜드 스크롤백이 모두 비워져
/// 지운 줄이 다시 돌아오지 않고, 그 뒤 새 출력은 정상으로 스크롤백에 쌓인다.
#[test]
fn clear_scrollback_drops_hot_and_cold_history_and_keeps_new_output() {
    use crate::store::{Limits, Store};
    use krill_proto::control::{FEAT_CLEAR_SCROLLBACK, Reply, Request};
    use krill_proto::screen::{HistoryRequest, HistoryRows, Source, kind};

    let root = std::env::temp_dir().join(format!(
        "krill-session-clear-scrollback-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&root).ok();
    let store = Store::open(&root, Limits::default()).unwrap();
    let size = WinSize { cols: 20, rows: 3 };
    let rec = store.recorder(SessionId(1), size).unwrap();

    let pty = rustix_openpty::openpty(
        None,
        Some(&rustix::termios::Winsize {
            ws_col: size.cols,
            ws_row: size.rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }),
    )
    .unwrap();
    let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
    termios.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios).unwrap();

    let session = Session::start(
        SessionId(1),
        pty.controller,
        size,
        Arc::new(Appearance::load(PathBuf::new())),
        Some(rec),
    )
    .unwrap();
    let tap = session.tap();

    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let attached = tap.clone();
    let worker = thread::spawn(move || {
        crate::attach::run_as(
            server,
            Attach {
                session: SessionId(1),
                stream: Stream::Screen { known: None },
            },
            1,
            FEAT_INPUT | FEAT_CLEAR_SCROLLBACK | krill_proto::term_modes::FEAT_CLEAR_VIEWPORT,
            Some(attached),
            Role::Interactive,
            crate::attach::FRAME_MIN,
        )
    });
    assert_eq!(
        ipc::read_frame(&mut client).unwrap().unwrap().0,
        kind::ATTACHED
    );

    rustix::io::write(&pty.user, b"old1\r\nold2\r\nold3\r\nold4\r\nold5").unwrap();
    tap.wait(|p| p.end >= 28);
    assert_eq!(tap.history(0, 10).0, 2);

    client
        .write_all(
            &Request::ClearScrollback {
                session: SessionId(1),
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    let cleared = loop {
        let (k, b) = ipc::read_frame(&mut client).unwrap().unwrap();
        if k == krill_proto::control::kind::REPLY {
            break Reply::decode(k, &b).unwrap();
        }
    };
    assert_eq!(cleared, Reply::ScrollbackCleared);

    // 지운 뒤 히스토리 요청: 핫·콜드 모두 0이다.
    client
        .write_all(
            &HistoryRequest {
                req: 1,
                source: Source::Hot,
                skip: 0,
                count: 10,
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    let rows = loop {
        let (k, b) = ipc::read_frame(&mut client).unwrap().unwrap();
        if k == kind::HISTORY_ROWS {
            break HistoryRows::decode(k, &b).unwrap();
        }
    };
    assert_eq!(rows.total, 0);
    assert_eq!(rows.pages, 0);
    assert!(rows.rows.is_empty());

    // 지운 뒤 새 출력: 지운 시점 화면에 있던 줄이 위로 밀려나며 새 스크롤백이 쌓이고, old1·old2는 돌아오지 않는다.
    rustix::io::write(&pty.user, b"\r\nnew1\r\nnew2").unwrap();
    tap.wait(|p| p.end >= 40);

    for (req, source) in [(2, Source::Hot), (3, Source::Cold { page: 0 })] {
        client
            .write_all(
                &HistoryRequest {
                    req,
                    source,
                    skip: 0,
                    count: 10,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        let rows = loop {
            let (k, b) = ipc::read_frame(&mut client).unwrap().unwrap();
            if k == kind::HISTORY_ROWS {
                let decoded = HistoryRows::decode(k, &b).unwrap();
                if decoded.req == req {
                    break decoded;
                }
            }
        };
        assert_eq!(rows.total, 2);
        let texts: Vec<String> = rows
            .rows
            .iter()
            .map(|r| r.iter().map(|c| c.ch).collect::<String>())
            .collect();
        assert_eq!(texts, vec!["old3", "old4"]);
    }

    let (_, before_revision, before_seq) = tap.capture();
    client
        .write_all(&krill_proto::term_modes::ClearViewport.encode().unwrap())
        .unwrap();
    loop {
        let (kind, _) = ipc::read_frame(&mut client).unwrap().unwrap();
        if kind == krill_proto::screen::kind::UPDATE && tap.capture().1 > before_revision {
            break;
        }
    }
    let (cleared, after_revision, after_seq) = tap.capture();
    assert!(after_revision > before_revision);
    assert_eq!(
        after_seq, before_seq,
        "clear must not produce terminal input/output"
    );
    assert_eq!(cleared.cursor.line, 0);
    assert_eq!(tap.history(0, 0).0, 0);

    client.shutdown(Shutdown::Both).unwrap();
    drop(client);
    worker.join().unwrap().ok();
    drop(pty.user);
    session.wait().unwrap();
    std::fs::remove_dir_all(&root).ok();
}

/// 모바일 연결은 계속 바뀌는 화면을 `MOBILE_FRAME_MIN` 간격으로 보낸다.
#[test]
fn mobile_attach_paces_continuous_updates() {
    use krill_proto::screen::kind;
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
    termios.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios).unwrap();
    let session = Session::start(
        SessionId(1),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let attached = tap.clone();
    let worker = thread::spawn(move || {
        crate::attach::run_as(
            server,
            Attach {
                session: SessionId(1),
                stream: Stream::Screen { known: None },
            },
            1,
            0,
            Some(attached),
            Role::Interactive,
            crate::attach::MOBILE_FRAME_MIN,
        )
    });
    // 붙을 때의 스냅샷을 비운다.
    client
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    while ipc::read_frame(&mut client).is_ok() {}
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut update_after = |text: &[u8]| {
        rustix::io::write(&pty.user, text).unwrap();
        loop {
            let (k, _) = ipc::read_frame(&mut client).unwrap().unwrap();
            if k == kind::UPDATE {
                return std::time::Instant::now();
            }
        }
    };
    let first = update_after(b"a");
    let second = update_after(b"b");
    assert!(second - first >= Duration::from_millis(25));
    client.shutdown(Shutdown::Both).ok();
    drop(session);
    worker.join().unwrap().ok();
}

#[test]
fn slow_record_warning_is_rate_limited_to_one_per_second() {
    let t0 = Instant::now();
    let slow = SLOW_RECORD + Duration::from_millis(1);
    let mut last = None;
    assert!(
        !slow_record_due(&mut last, SLOW_RECORD, t0),
        "100ms 이하는 경고하지 않는다"
    );
    assert!(slow_record_due(&mut last, slow, t0));
    assert!(!slow_record_due(
        &mut last,
        slow,
        t0 + Duration::from_millis(999)
    ));
    assert!(slow_record_due(
        &mut last,
        slow,
        t0 + Duration::from_secs(1)
    ));
    assert_eq!(last, Some(t0 + Duration::from_secs(1)));
}

#[test]
fn shared_capture_invalidates_on_output_and_clear_and_retains_no_old_grid() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(81),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let first = tap.capture_shared_with_modes();
    let again = tap.capture_shared_with_modes();
    assert!(Arc::ptr_eq(&first.0, &again.0));
    let (_, revision, _) = guarded(&tap.0, 6, |engine| {
        engine.feed(b"SECRET", Feed::Live, &tap.0.look)
    });
    tap.0.publish(b"SECRET", revision, false);
    let updated = tap.capture_shared_with_modes();
    assert!(!Arc::ptr_eq(&first.0, &updated.0));
    assert!(
        tap.preview_tail()
            .iter()
            .any(|line| line.contains("SECRET"))
    );
    let (_, revision, _) = guarded(&tap.0, 0, |engine| {
        engine.feed(b"\x1b[2J\x1b[H", Feed::Live, &tap.0.look)
    });
    tap.0.publish(&[], revision, false);
    let cleared = tap.capture_shared_with_modes();
    assert!(!Arc::ptr_eq(&updated.0, &cleared.0));
    assert!(
        !tap.preview_tail()
            .iter()
            .any(|line| line.contains("SECRET"))
    );
    // Keep a live subscription and an old epoch: either condition must veto a stale timer.
    let viewer = tap.watch();
    let epoch = lock(&tap.0.live).epoch;
    tap.0.park(epoch);
    assert!(!tap.is_parked());
    drop(viewer);
    tap.0.park(epoch);
    assert!(
        !tap.is_parked(),
        "a previous grace epoch cannot demote a new one"
    );
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn capture_since_checks_session_revision_resize_clear_and_sync_without_publish_wait() {
    use krill_proto::control::Reply;
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(991),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let Reply::CaptureSince {
        stamp,
        bytes: Some(_),
    } = tap.capture_plain_since(None).unwrap()
    else {
        panic!("first capture");
    };
    assert_eq!(
        tap.capture_plain_since(Some(stamp)).unwrap(),
        Reply::CaptureSince { stamp, bytes: None }
    );
    let mut wrong = stamp;
    wrong.session = SessionId(992);
    assert!(matches!(
        tap.capture_plain_since(Some(wrong)).unwrap(),
        Reply::CaptureSince { bytes: Some(_), .. }
    ));
    tap.resize(WinSize { cols: 90, rows: 24 }).unwrap();
    let Reply::CaptureSince {
        stamp: resized,
        bytes: Some(_),
    } = tap.capture_plain_since(Some(stamp)).unwrap()
    else {
        panic!("resize capture");
    };
    assert_eq!(stamp.seq, resized.seq);
    assert_ne!(stamp.revision, resized.revision);
    assert!(tap.clear_viewport());
    let Reply::CaptureSince {
        stamp: cleared,
        bytes: Some(_),
    } = tap.capture_plain_since(Some(resized)).unwrap()
    else {
        panic!("clear capture");
    };
    assert_eq!(cleared.seq, resized.seq);
    assert_ne!(cleared.revision, resized.revision);
    let raw = b"\x1b[?2026hready";
    guarded(&tap.0, raw.len(), |engine| {
        engine.feed(raw, Feed::Live, &tap.0.look)
    });
    let Reply::CaptureSince { stamp: pending, .. } =
        tap.capture_plain_since(Some(cleared)).unwrap()
    else {
        panic!("pending capture");
    };
    guarded(&tap.0, 0, |engine| engine.end_sync(Feed::Live, &tap.0.look));
    let Reply::CaptureSince {
        stamp: flushed,
        bytes: Some(bytes),
    } = tap.capture_plain_since(Some(pending)).unwrap()
    else {
        panic!("sync capture");
    };
    assert_eq!(pending.seq, flushed.seq);
    assert_ne!(pending.revision, flushed.revision);
    assert!(String::from_utf8_lossy(&bytes).contains("ready"));
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn stable_history_publish_rechecks_clear_epoch_without_losing_newer_view() {
    use krill_proto::screen::{HistoryViewRows, HistoryViewStatus};
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(993),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let snapshot = tap.history_snapshot(&|| false).unwrap();
    assert!(tap.clear_viewport());
    let mut reply = HistoryViewRows {
        req: 1,
        view: 1,
        session: tap.id(),
        epoch: snapshot.stamp,
        status: HistoryViewStatus::Ready,
        identity: None,
        skip: 0,
        total: 1,
        complete: true,
        rows: vec![Vec::new()],
        screen: Some(snapshot.screen),
    };
    let mut encoded = Vec::new();
    tap.publish_history(&mut reply, &|| false, |bytes| {
        encoded.extend_from_slice(bytes);
        Ok(())
    })
    .unwrap();
    let (kind, body) = ipc::read_frame(&mut encoded.as_slice()).unwrap().unwrap();
    let result = HistoryViewRows::decode(kind, &body).unwrap();
    assert_eq!(result.status, HistoryViewStatus::Invalidated);
    assert!(result.rows.is_empty());
    assert!(result.screen.is_none());
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn history_snapshot_captures_hot_and_screen_at_same_cutoff() {
    use std::fmt::Write as _;
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(995),
        pty.controller,
        WinSize { cols: 40, rows: 4 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let mut data = String::new();
    for i in 1..=10 {
        write!(data, "row-{i:02}\r\n").unwrap();
    }
    data.push_str("row-11");
    let raw = data.into_bytes();
    guarded(&tap.0, raw.len(), |engine| {
        engine.feed(&raw, Feed::Live, &tap.0.look)
    });
    let seq = lock(&tap.0.live).seq;
    lock(&tap.0.out).end = seq;
    tap.0.changed.notify_all();

    let snapshot = tap.history_snapshot(&|| false).unwrap();
    assert_eq!(snapshot.seq, seq);
    let text = |cells: &[krill_proto::screen::Cell]| -> String {
        cells
            .iter()
            .map(|c| c.ch)
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    assert_eq!(snapshot.rows.len(), 7);
    assert_eq!(text(&snapshot.rows[0]), "row-07");
    assert_eq!(text(&snapshot.rows[6]), "row-01");
    let screen_texts: Vec<String> = snapshot.screen.rows.iter().map(|r| text(r)).collect();
    assert_eq!(screen_texts, vec!["row-08", "row-09", "row-10", "row-11"]);
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn frozen_snapshot_waits_for_publication_but_cancels_without_holding_pty_live_lock() {
    use std::sync::{atomic::AtomicBool, mpsc};
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(994),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    lock(&tap.0.live).seq = 1_000_000;
    let cancel = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&cancel);
    let waiting = tap.clone();
    let (done, finished) = mpsc::channel();
    let (parked, at_publication_wait) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let polls = std::cell::Cell::new(0_u32);
        let result = waiting.history_snapshot(&|| {
            // The first cancellation probe admits snapshot access; the next
            // occurs after the initial live snapshot, at the publication wait.
            if polls.replace(polls.get() + 1) > 0 {
                parked.try_send(()).ok();
            }
            stopped.load(Ordering::Acquire)
        });
        done.send(result.err().map(|e| e.kind())).unwrap();
    });
    at_publication_wait
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert!(
        finished.try_recv().is_err(),
        "unpublished source must not become a frozen manifest"
    );
    assert!(
        tap.0.live.try_lock().is_ok(),
        "snapshot waiting must not block parsing/input"
    );
    super::input::write_input(&tap, b"x", None).unwrap();
    cancel.store(true, Ordering::Release);
    assert_eq!(
        finished.recv_timeout(Duration::from_secs(1)).unwrap(),
        Some(io::ErrorKind::Interrupted)
    );
    worker.join().unwrap();
    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn clear_viewport_invalidates_capture_cache_and_recovers_poison_and_unwind() {
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(995),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let (_, rev1, _) = guarded(&tap.0, 12, |engine| {
        engine.feed(b"before\r\nkeep", Feed::Live, &tap.0.look)
    });
    tap.0.publish(b"before\r\nkeep", rev1, false);
    let cached_before = tap.capture_shared_with_modes();
    assert!(cached_before.0.rows.first().is_some_and(|r| {
        r.iter()
            .map(|c| c.ch)
            .collect::<String>()
            .contains("before")
    }));

    assert!(tap.clear_viewport());
    let cached_after = tap.capture_shared_with_modes();
    assert!(!Arc::ptr_eq(&cached_before.0, &cached_after.0));
    assert_eq!(tap.pulse().revision, cached_after.1.0);
    let first_row: String = cached_after
        .0
        .rows
        .first()
        .map(|r| r.iter().map(|c| c.ch).collect())
        .unwrap_or_default();
    assert!(first_row.contains("keep"), "{first_row:?}");

    // Unwind inside clear_viewport_with replaces engine, invalidates capture cache, and publishes bumped revision.
    let rev_before_panic = tap.pulse().revision;
    assert!(!tap.clear_viewport_with(|_| panic!("boom")));
    assert!(lock(&tap.0.capture).is_none());
    assert!(tap.pulse().revision > rev_before_panic);

    // Stop the PTY reader first so its startup/poll loop cannot race ahead and recover the
    // poisoned live mutex before `clear_viewport` runs.
    drop(pty.user);
    session.wait().unwrap();

    // Poisoned live mutex is recovered by clear_viewport without panicking.
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = tap.0.live.lock().unwrap();
            panic!("poison live");
        }))
        .is_err()
    );
    assert!(tap.0.live.is_poisoned());
    let rev_before_poison_clear = tap.pulse().revision;
    assert!(tap.clear_viewport());
    assert!(!tap.0.live.is_poisoned());
    assert!(tap.pulse().revision > rev_before_poison_clear);
}

#[test]
fn rebuild_preserves_concurrent_resize_park_and_clear() {
    use crate::store::{Limits, Store};

    let root = std::env::temp_dir().join(format!("krill-rebuild-race-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let store = Store::open(&root, Limits::default()).unwrap();
    let id = SessionId(9701);
    let start_size = WinSize { cols: 80, rows: 24 };
    let look = Arc::new(Appearance::load(PathBuf::new()));
    {
        let mut rec = store.recorder(id, start_size).unwrap();
        let mut payload = Vec::new();
        for i in 0..40_u32 {
            payload.extend_from_slice(format!("rebuild-line-{i:02}\r\n").as_bytes());
        }
        rec.append(&payload);
        rec.seal();
    }

    let make_shared = |size: WinSize, parked: bool, history_epoch: u64, seq: u64| {
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let shared = Shared {
            id,
            clients: Mutex::default(),
            composer_turn: Mutex::default(),
            input: Mutex::default(),
            capture: Mutex::default(),
            history_access: Mutex::default(),
            live: Mutex::new(Live {
                engine: Engine::new(size),
                revision: 0,
                history_epoch,
                seq,
                last_output: Instant::now(),
                input_since_done: true,
                last_input_ns: 0,
                last_human_input_ns: 0,
                done_ns: 0,
                viewers: 0,
                epoch: 0,
                parked,
                resized: None,
                size,
            }),
            gaps: Mutex::new(Vec::new()),
            master: pty.controller,
            look: Arc::clone(&look),
            out: Mutex::new(Out {
                ring: VecDeque::new(),
                end: seq,
                revision: 0,
                closed: false,
                generation: 0,
            }),
            changed: Condvar::new(),
            shown: Condvar::new(),
            paused: AtomicBool::new(false),
            store: Some(Arc::clone(&store)),
            reader: Mutex::new(None),
        };
        (pty.user, shared)
    };

    // 1. Concurrent resize before rebuild commits: keep resized live.size and engine dimensions.
    {
        let rec = store.recorder(id, start_size).unwrap();
        let resized = WinSize {
            cols: 120,
            rows: 40,
        };
        let (_slave, shared) = make_shared(resized, false, 0, rec.seq());
        rebuild(&shared, &rec, start_size);
        let live = shared.live();
        assert_eq!(live.size, resized);
        let screen = live.engine.screen();
        assert_eq!((screen.cols, screen.lines), (120, 40));
        assert!(live.engine.screen_text().contains("rebuild-line-39"));
    }

    // 2. Concurrent park before rebuild commits: restored engine must be demoted to 0 hot lines.
    {
        let rec = store.recorder(id, start_size).unwrap();
        let (_slave, shared) = make_shared(start_size, true, 0, rec.seq());
        rebuild(&shared, &rec, start_size);
        let live = shared.live();
        assert!(live.parked);
        assert_eq!(live.engine.history_len(), 0);
        assert!(live.engine.screen_text().contains("rebuild-line-39"));
    }

    // 3. Concurrent clear_scrollback/clear_viewport (history_epoch > 0): abort rebuild.
    {
        let rec = store.recorder(id, start_size).unwrap();
        let (_slave, shared) = make_shared(start_size, false, 1, rec.seq());
        rebuild(&shared, &rec, start_size);
        let live = shared.live();
        assert_eq!(live.revision, 0);
        assert_eq!(live.engine.history_len(), 0);
        assert!(!live.engine.screen_text().contains("rebuild-line-39"));
    }

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn out_ring_shrinks_after_burst_quiesce() {
    use crate::store::{Limits, Piece, Store};

    let root = std::env::temp_dir().join(format!("krill-ring-quiesce-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let store = Store::open(&root, Limits::default()).unwrap();
    let id = SessionId(9601);
    let size = WinSize { cols: 80, rows: 24 };
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut mode = rustix::termios::tcgetattr(&pty.user).unwrap();
    mode.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &mode).unwrap();
    let session = Session::start(
        id,
        pty.controller,
        size,
        Arc::new(Appearance::load(PathBuf::new())),
        Some(store.recorder(id, size).unwrap()),
    )
    .unwrap();
    let tap = session.tap();
    let viewer = tap.watch();
    let mut output = std::fs::File::from(pty.user);

    // Emit a 320 KiB burst so Out.ring fills to RING (256 KiB) and grows capacity >= 256 KiB.
    let chunk = vec![b'Z'; 16 * 1024];
    let total = 20 * chunk.len() as u64;
    for _ in 0..20 {
        output.write_all(&chunk).unwrap();
    }
    let pulse = tap.wait_timeout(Duration::from_secs(5), |p| p.end >= total);
    assert_eq!(pulse.end, total);
    let peak_cap = lock(&tap.0.out).ring.capacity();
    assert!(
        peak_cap >= RING,
        "expected burst ring cap >= {RING}, got {peak_cap}"
    );

    // Wait for the 1s sliding post-burst quiesce timer to fire on the active session.
    let deadline = Instant::now() + Duration::from_secs(4);
    while lock(&tap.0.out).ring.capacity() > RING_IDLE_BASELINE * 2 {
        assert!(
            Instant::now() < deadline,
            "active post-burst quiesce did not shrink Out.ring: cap={}",
            lock(&tap.0.out).ring.capacity()
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert!(lock(&tap.0.out).ring.len() <= RING_IDLE_BASELINE);

    // Parking shrinks the disk-backed ring all the way to 0 bytes, while Tap::read + Tap::disk
    // still recover 100% of the burst cleanly.
    tap.0.quiesce_ring(true);
    assert_eq!(lock(&tap.0.out).ring.len(), 0);
    assert_eq!(lock(&tap.0.out).ring.capacity(), 0);

    let mut recovered = 0u64;
    match tap.read(0, 64) {
        Read::Disk { to } => {
            assert_eq!(to, total);
            tap.disk(0, to, |piece| {
                if let Piece::Data { bytes, .. } = piece {
                    recovered += bytes.len() as u64;
                }
                Ok(())
            })
            .unwrap();
        }
        other => panic!("expected Read::Disk after parked ring shrink, got {other:?}"),
    }
    assert_eq!(recovered, total);

    drop(viewer);
    drop(output);
    session.wait().unwrap();
    std::fs::remove_dir_all(&root).ok();
}
