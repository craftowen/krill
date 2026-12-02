use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

use krill_proto::ipc;
use krill_proto::os::net::UnixStream;
use krill_proto::screen::{Source, kind};

use super::*;

fn request(req: u32) -> HistoryRequest {
    HistoryRequest {
        req,
        source: Source::Cold { page: 0 },
        skip: 0,
        count: 1,
    }
}

fn reply(req: &HistoryRequest) -> HistoryRows {
    HistoryRows {
        req: req.req,
        total: 0,
        pages: 0,
        skip: req.skip,
        rows: Vec::new(),
    }
}

fn connection() -> (UnixStream, Arc<Conn>) {
    let (client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    (
        client,
        Arc::new(Conn {
            out: Mutex::new(server),
            resync: AtomicBool::new(false),
            echo: AtomicBool::new(false),
            gone: AtomicBool::new(false),
        }),
    )
}

#[test]
fn invalidation_discards_running_and_pending_history_before_new_generation() {
    let (mut client, conn) = connection();
    let (started, starts) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let worker = Worker::spawn(SessionId(1), conn, move |req| {
        started.send(req.req).unwrap();
        released.recv().unwrap();
        reply(req)
    })
    .unwrap();
    worker.submit(request(1)).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    worker.submit(request(2)).unwrap();
    worker.submit(request(3)).unwrap();
    worker.invalidate();
    worker.submit(request(4)).unwrap();
    release.send(()).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(2)).unwrap(), 4);
    release.send(()).unwrap();
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(kind, kind::HISTORY_ROWS);
    assert_eq!(HistoryRows::decode(kind, &body).unwrap().req, 4);
    drop(worker);
}

#[test]
fn pending_history_is_bounded_and_preserves_request_order() {
    let (_client, conn) = connection();
    let (started, starts) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let worker = Worker::spawn(SessionId(1), conn, move |req| {
        started.send(req.req).unwrap();
        released.recv().unwrap();
        reply(req)
    })
    .unwrap();
    worker.submit(request(0)).unwrap();
    assert_eq!(starts.recv_timeout(Duration::from_secs(2)).unwrap(), 0);
    for req in 1..=u32::try_from(MAX_PENDING).unwrap() {
        worker.submit(request(req)).unwrap();
    }
    assert_eq!(
        worker.submit(request(99)).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    for req in 1..=u32::try_from(MAX_PENDING).unwrap() {
        release.send(()).unwrap();
        assert_eq!(starts.recv_timeout(Duration::from_secs(2)).unwrap(), req);
    }
    release.send(()).unwrap();
    drop(worker);
}

#[cfg(unix)]
fn live_tap(id: SessionId) -> (crate::session::Session, std::fs::File) {
    use crate::appearance::Appearance;
    use krill_proto::holder::WinSize;
    use std::io::Write as _;

    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut mode = rustix::termios::tcgetattr(&pty.user).unwrap();
    mode.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &mode).unwrap();
    let session = crate::session::Session::start(
        id,
        pty.controller,
        WinSize { cols: 80, rows: 10 },
        Arc::new(Appearance::load(std::path::PathBuf::new())),
        None,
    )
    .unwrap();
    let mut out = std::fs::File::from(pty.user);
    let mut chunk = Vec::new();
    for i in 0..40_u32 {
        chunk.extend_from_slice(format!("hw-line-{i:02}\r\n").as_bytes());
    }
    out.write_all(&chunk).unwrap();
    session
        .tap()
        .wait_timeout(Duration::from_secs(5), |p| p.end >= chunk.len() as u64);
    (session, out)
}

#[cfg(unix)]
#[test]
fn stalled_peer_does_not_block_unrelated_session_history_worker() {
    let (sess_a, out_a) = live_tap(SessionId(9801));
    let (sess_b, out_b) = live_tap(SessionId(9802));
    let (mut client_a, conn_a) = connection();
    let (mut client_b, conn_b) = connection();

    let worker_a = Worker::start(sess_a.tap(), Arc::clone(&conn_a), 0).unwrap();
    let worker_b = Worker::start(sess_b.tap(), Arc::clone(&conn_b), 0).unwrap();

    // Hold conn_a.out to simulate a stalled peer socket write on session A.
    let stalled_a = lock(&conn_a.out);
    worker_a
        .submit(HistoryRequest {
            req: 11,
            source: Source::Hot,
            skip: 0,
            count: 5,
        })
        .unwrap();

    // Session B must still receive its history reply promptly without waiting on A.
    worker_b
        .submit(HistoryRequest {
            req: 22,
            source: Source::Hot,
            skip: 0,
            count: 5,
        })
        .unwrap();
    let (k, body) = ipc::read_frame(&mut client_b).unwrap().unwrap();
    assert_eq!(k, kind::HISTORY_ROWS);
    assert_eq!(HistoryRows::decode(k, &body).unwrap().req, 22);

    // Release session A and verify its reply arrives cleanly too.
    drop(stalled_a);
    let (k, body) = ipc::read_frame(&mut client_a).unwrap().unwrap();
    assert_eq!(k, kind::HISTORY_ROWS);
    assert_eq!(HistoryRows::decode(k, &body).unwrap().req, 11);

    drop(worker_a);
    drop(worker_b);
    drop(out_a);
    drop(out_b);
    sess_a.wait().unwrap();
    sess_b.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn invalidate_clears_cached_history_view_and_deduplicates_scheduled_queue() {
    let (sess, out) = live_tap(SessionId(9803));
    let (mut client, conn) = connection();
    let worker = Worker::start(sess.tap(), Arc::clone(&conn), 0).unwrap();

    // Open a HistoryView so Service holds a cached frozen View in memory.
    worker
        .submit_view(HistoryViewRequest {
            req: 1,
            view: 0,
            skip: 0,
            count: 5,
        })
        .unwrap();
    let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(k, kind::HISTORY_VIEW_ROWS);
    let rows = krill_proto::screen::HistoryViewRows::decode(k, &body).unwrap();
    assert_eq!(rows.status, krill_proto::screen::HistoryViewStatus::Ready);

    // Hold conn.out while queueing multiple requests so scheduled stays true without duplicating.
    let stalled = lock(&conn.out);
    for req_id in 2..=5 {
        worker
            .submit_view(HistoryViewRequest {
                req: req_id,
                view: rows.view,
                skip: 0,
                count: 5,
            })
            .unwrap();
    }
    assert!(lock(&worker.queue.state).scheduled);
    drop(stalled);

    // Invalidate drops queued work AND immediately clears Service.view.
    worker.invalidate();
    let views = &worker.shared.as_ref().unwrap().2;
    let after = lock(views).load(
        &sess.tap(),
        &HistoryViewRequest {
            req: 99,
            view: rows.view,
            skip: 0,
            count: 5,
        },
        &|| false,
    );
    assert_eq!(
        after.status,
        krill_proto::screen::HistoryViewStatus::Invalidated,
        "Worker::invalidate must drop Service.view so cleared scrollback is not retained"
    );

    drop(worker);
    drop(out);
    sess.wait().unwrap();
}

#[cfg(unix)]
#[test]
fn attach_stream_survives_history_view_queue_full_with_capacity_status() {
    use krill_proto::daemon::client_hello;
    use krill_proto::ipc::{ClientRole, FEATURES, PROTO_MAX, PROTO_MIN, ServerHello};
    use krill_proto::screen::{Attach, HistoryViewStatus, Stream};
    use std::io::Write as _;

    let (sess, mut out) = live_tap(SessionId(9804));
    let tap = sess.tap();
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let hello = ServerHello {
        proto_min: PROTO_MIN,
        proto_max: PROTO_MAX,
        features: FEATURES,
        build: "hw-capacity-test".into(),
        instance_id: 1,
    };
    let serve_tap = tap.clone();
    let server_thread = thread::spawn(move || {
        crate::attach::serve(server, &hello, |_| Some(serve_tap)).ok();
    });
    let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    ServerHello::decode(k, &body).unwrap();
    client
        .write_all(&client_hello(ClientRole::App, "hw-cap").encode().unwrap())
        .unwrap();
    client
        .write_all(
            &Attach {
                session: SessionId(9804),
                stream: Stream::Screen { known: None },
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    // Drain initial Attached + initial Update (snapshot) frame.
    loop {
        let (k, _) = ipc::read_frame(&mut client).unwrap().unwrap();
        if k == kind::UPDATE {
            break;
        }
    }

    // Flood a burst of > MAX_PENDING HistoryViewRequest frames without reading replies first.
    let burst = u32::try_from(MAX_PENDING).unwrap() + 12;
    for req_id in 1..=burst {
        client
            .write_all(
                &HistoryViewRequest {
                    req: req_id,
                    view: 0,
                    skip: 0,
                    count: 5,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
    }

    // Read responses: every response must be either Ready or Capacity, and stream must stay open!
    let mut got = 0u32;
    while got < burst {
        let (k, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        if k == kind::HISTORY_VIEW_ROWS {
            let reply = krill_proto::screen::HistoryViewRows::decode(k, &body).unwrap();
            assert!(
                matches!(
                    reply.status,
                    HistoryViewStatus::Ready | HistoryViewStatus::Capacity
                ),
                "unexpected status: {:?}",
                reply.status
            );
            got += 1;
        }
    }
    // Live attach stream must still deliver new PTY output after queue pressure.
    out.write_all(b"still-alive-after-burst\r\n").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut saw_live = false;
    while std::time::Instant::now() < deadline {
        let (k, _) = ipc::read_frame(&mut client).unwrap().unwrap();
        if k == kind::UPDATE {
            saw_live = true;
            break;
        }
    }
    assert!(
        saw_live,
        "attach stream must stay alive after HistoryView queue-full"
    );

    client.shutdown(Shutdown::Both).ok();
    drop(client);
    server_thread.join().unwrap();
    drop(out);
    sess.wait().unwrap();
}
