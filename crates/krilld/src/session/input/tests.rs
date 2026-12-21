#![allow(
    clippy::expect_used,
    reason = "Real PTY fixture setup must fail the test on any OS error"
)]
use super::*;
use crate::appearance::Appearance;
use crate::session::{Session, lock};
use krill_proto::{SessionId, holder::WinSize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

fn fixture() -> (Session, std::fs::File) {
    let pty = rustix_openpty::openpty(None, None).expect("PTY fixture operation");
    let mut termios = rustix::termios::tcgetattr(&pty.user).expect("PTY fixture operation");
    termios.make_raw();
    rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios)
        .expect("PTY fixture operation");
    rustix::fs::fcntl_setfl(
        &pty.user,
        rustix::fs::fcntl_getfl(&pty.user).expect("PTY fixture operation")
            | rustix::fs::OFlags::NONBLOCK,
    )
    .expect("PTY fixture operation");
    let session = Session::start(
        SessionId(91),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .expect("PTY fixture operation");
    let mut user = std::fs::File::from(pty.user);
    user.write_all(b"EMPTY").expect("PTY fixture operation");
    let started = Instant::now();
    while !session.screen_text().contains("EMPTY") {
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(110));
    (session, user)
}

fn text(screen: &krill_proto::screen::Screen) -> String {
    screen.rows.iter().flatten().map(|c| c.ch).collect()
}
fn read_until(user: &mut std::fs::File, expected: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let started = Instant::now();
    while bytes.len() < expected {
        let mut chunk = [0; 512];
        match user.read(&mut chunk) {
            Ok(n) => bytes.extend_from_slice(chunk.get(..n).expect("read count within buffer")),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            other => {
                assert!(matches!(other, Ok(0)), "unexpected PTY read: {other:?}");
            }
        }
        assert!(started.elapsed() < Duration::from_secs(3));
    }
    bytes
}

#[test]
fn stale_busy_draft_and_incomplete_paste_write_nothing() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    let (_, revision, _) = tap.capture();
    assert!(
        guarded_command(
            &tap,
            revision.0.saturating_add(1),
            b"/model actual",
            |_, _| true
        )
        .is_err()
    );
    assert!(guarded_command(&tap, revision.0, b"/model actual", |_, _| false).is_err());
    {
        let _busy = lock(&tap.0.input);
        assert!(guarded_command(&tap, revision.0, b"/model actual", |_, _| true).is_err());
    }
    lock(&tap.0.input).paste = true;
    assert!(guarded_command(&tap, revision.0, b"/model actual", |_, _| true).is_err());
    lock(&tap.0.input).paste = false;
    let mut b = [0; 512];
    assert_eq!(
        user.read(&mut b)
            .expect_err("write must be rejected")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[test]
fn a_streaming_turn_needs_the_composer_check_but_not_settled_output() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    user.write_all(b"\x1b[2J\x1b[HEMPTY")
        .expect("PTY fixture operation");
    while !text(&tap.capture().0).contains("EMPTY") {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(streaming_command(&tap, b"/model actual", |_, _| false).is_err());
    let mut b = [0; 512];
    assert_eq!(
        user.read(&mut b)
            .expect_err("write must be rejected")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    let writer = tap.clone();
    let command = b"/model actual";
    let worker = thread::spawn(move || {
        streaming_command(&writer, command, |s, pasted| {
            text(s).contains(if pasted { "/model actual" } else { "EMPTY" })
        })
    });
    assert_eq!(read_until(&mut user, command.len()), command);
    user.write_all(b"\x1b[2J\x1b[H/model actual")
        .expect("PTY fixture operation");
    assert_eq!(read_until(&mut user, 1), b"\r");
    worker
        .join()
        .expect("PTY fixture operation")
        .expect("PTY fixture operation");
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[test]
fn echo_precedes_enter_and_other_input_cannot_interleave() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    let (_, revision, _) = tap.capture();
    let writer = tap.clone();
    let command = b"/model actual";
    let worker = thread::spawn(move || {
        guarded_command(&writer, revision.0, command, |s, pasted| {
            text(s).contains(if pasted { "/model actual" } else { "EMPTY" })
        })
    });
    assert_eq!(read_until(&mut user, command.len()), command);
    let mut b = [0; 512];
    assert_eq!(
        user.read(&mut b)
            .expect_err("write must be rejected")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    let other = tap.clone();
    let competing = thread::spawn(move || other.write_input(b"other", None));
    user.write_all(b"\x1b[2J\x1b[H/model actual")
        .expect("PTY fixture operation");
    assert_eq!(read_until(&mut user, 6), b"\rother");
    worker
        .join()
        .expect("PTY fixture operation")
        .expect("PTY fixture operation");
    competing
        .join()
        .expect("PTY fixture operation")
        .expect("PTY fixture operation");
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[test]
fn unknown_echo_never_submits_and_releases_input_gate() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    let (_, revision, _) = tap.capture();
    let writer = tap.clone();
    let worker = thread::spawn(move || {
        guarded_command(&writer, revision.0, b"/model actual", |_, pasted| !pasted)
    });
    assert_eq!(read_until(&mut user, 13), b"/model actual");
    // Unrecognized echo must send Esc + Ctrl+U + Ctrl+K cleanup and never Enter (`\r`).
    assert_eq!(read_until(&mut user, 3), b"\x1b\x15\x0b");
    assert!(worker.join().expect("PTY fixture operation").is_err());
    tap.write_input(b"other", None)
        .expect("PTY fixture operation");
    assert_eq!(read_until(&mut user, 5), b"other");
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[test]
fn unrecognized_echo_clears_abandoned_command_and_never_leaves_model_stranded() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    let (_, revision, _) = tap.capture();
    let command = b"/model gemini-4-neon-high";
    let writer = tap.clone();
    let worker = thread::spawn(move || {
        guarded_command(&writer, revision.0, command, |s, pasted| {
            let screen = text(s);
            if pasted {
                // Simulate unrecognized echo (e.g. truncated narrow menu).
                false
            } else {
                screen.contains("EMPTY")
            }
        })
    });

    assert_eq!(read_until(&mut user, command.len()), command);
    // Simulate TUI echoing `/model gemini-4-neon-high` in the composer (no longer EMPTY).
    user.write_all(b"\x1b[2J\x1b[H> /model gemini-4-neon-high")
        .expect("PTY echo");

    // After echo timeout, cleanup sends Esc, then 60ms later Ctrl+U + Ctrl+K,
    // and because screen is still not EMPTY after ~150ms, one extra Ctrl+U.
    let cleanup = read_until(&mut user, 4);
    assert_eq!(cleanup, b"\x1b\x15\x0b\x15");
    assert!(!cleanup.contains(&b'\r'), "cleanup must never send Enter");

    // Simulate TUI clearing the composer on the retry Ctrl+U.
    user.write_all(b"\x1b[2J\x1b[HEMPTY")
        .expect("PTY clear to EMPTY");
    assert!(worker.join().expect("worker join").is_err());

    // Subsequent prompt enters a clean composer and never glues onto `/model ...`.
    tap.write_input(b"hello\r", None)
        .expect("follow-up prompt write");
    assert_eq!(read_until(&mut user, 6), b"hello\r");
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[test]
fn composer_turn_lock_does_not_block_human_input_or_interrupt() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    let turn = tap.lock_composer_turn();

    // Raw human input and Interrupt must NEVER acquire composer_turn.
    tap.write_human_input(b"hi", None)
        .expect("human input while composer_turn is held");
    assert_eq!(read_until(&mut user, 2), b"hi");
    assert!(
        tap.write_interrupt(b"\x1b", || true)
            .expect("Esc interrupt while composer_turn is held")
    );
    assert_eq!(read_until(&mut user, 1), b"\x1b");
    assert!(
        tap.write_interrupt(b"\x03", || true)
            .expect("Ctrl+C interrupt while composer_turn is held")
    );
    assert_eq!(read_until(&mut user, 1), b"\x03");

    drop(turn);
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[cfg(unix)]
#[test]
fn guarded_enter_respects_screen_predicate_and_writes_single_cr() {
    let (session, mut user) = fixture();
    let tap = session.tap();
    assert!(!guarded_enter(&tap, |_| false).expect("guarded_enter predicate rejection"));
    let mut b = [0; 64];
    assert_eq!(
        user.read(&mut b)
            .expect_err("write must be rejected when predicate is false")
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(
        guarded_enter(&tap, |s| text(s).contains("EMPTY"))
            .expect("guarded_enter predicate acceptance")
    );
    assert_eq!(read_until(&mut user, 1), b"\r");
    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[cfg(unix)]
#[test]
fn lone_esc_expires_after_grace_and_does_not_block_interrupt_or_guarded_commands() {
    let (session, mut user) = fixture();
    let tap = session.tap();

    // Standalone Esc written with peer: None leaves matched == 1 briefly.
    write_input(&tap, b"\x1b", None).expect("write lone Esc");
    assert_eq!(read_until(&mut user, 1), b"\x1b");
    assert_eq!(lock(&tap.0.input).matched, 1);
    assert!(!lock(&tap.0.input).paste);

    // Wait past PARTIAL_START_GRACE (50ms) and guarded_command's 250ms idle input window.
    thread::sleep(Duration::from_millis(270));

    // Mobile Stop (write_interrupt) must succeed after lone Esc instead of staying wedged.
    assert!(write_interrupt(&tap, b"\x03", || true).expect("write_interrupt after lone Esc"));
    assert_eq!(read_until(&mut user, 1), b"\x03");

    // Standalone Esc interrupt clears PasteGuard matched immediately so rapid follow-up cancel
    // or guarded_enter within 50ms is never dropped.
    assert!(write_interrupt(&tap, b"\x1b", || true).expect("first Esc interrupt"));
    assert_eq!(read_until(&mut user, 1), b"\x1b");
    assert_eq!(lock(&tap.0.input).matched, 0);
    assert!(lock(&tap.0.input).matched_at.is_none());
    assert!(write_interrupt(&tap, b"\x1b", || true).expect("rapid second Esc interrupt"));
    assert_eq!(read_until(&mut user, 1), b"\x1b");
    assert!(
        guarded_enter(&tap, |s| text(s).contains("EMPTY"))
            .expect("guarded_enter after Esc interrupt")
    );
    assert_eq!(read_until(&mut user, 1), b"\r");

    // Another lone Esc followed by grace expiry must not block guarded_enter.
    write_input(&tap, b"\x1b", None).expect("write second lone Esc");
    assert_eq!(read_until(&mut user, 1), b"\x1b");
    thread::sleep(Duration::from_millis(70));
    assert!(guarded_enter(&tap, |s| text(s).contains("EMPTY")).expect("guarded_enter after Esc"));
    assert_eq!(read_until(&mut user, 1), b"\r");

    // Another lone Esc followed by 270ms must not block streaming_command.
    write_input(&tap, b"\x1b", None).expect("write third lone Esc");
    assert_eq!(read_until(&mut user, 1), b"\x1b");
    thread::sleep(Duration::from_millis(270));
    let writer = tap.clone();
    let worker = thread::spawn(move || {
        streaming_command(&writer, b"/model next", |s, pasted| {
            text(s).contains(if pasted { "/model next" } else { "EMPTY" })
        })
    });
    assert_eq!(read_until(&mut user, 11), b"/model next");
    user.write_all(b"\x1b[2J\x1b[H/model next")
        .expect("PTY echo");
    assert_eq!(read_until(&mut user, 1), b"\r");
    worker
        .join()
        .expect("worker join")
        .expect("streaming_command after lone Esc");

    // A genuine split START marker arriving immediately (< grace) still enters paste mode.
    write_input(&tap, b"\x1b[20", None).expect("write split paste start 1");
    write_input(&tap, b"0~hi", None).expect("write split paste start 2");
    assert!(lock(&tap.0.input).paste);
    write_input(&tap, b"\x1b[201~", None).expect("close paste");
    assert!(!lock(&tap.0.input).paste);

    drop(user);
    session.wait().expect("PTY fixture operation");
}

#[cfg(unix)]
#[test]
fn multi_chunk_bracketed_paste_clears_peer_and_owner_on_completion() {
    use krill_proto::os::net::UnixStream;
    use std::os::fd::AsFd as _;

    let (session, mut user) = fixture();
    let tap = session.tap();
    let (peer_a, _peer_b) = UnixStream::pair().expect("unix stream pair");

    let mut payload = Vec::with_capacity(4096 + 12);
    payload.extend_from_slice(b"\x1b[200~");
    payload.extend(std::iter::repeat_n(b'p', 4096));
    payload.extend_from_slice(b"\x1b[201~");
    let expected_len = payload.len();

    let reader = thread::spawn(move || read_until(&mut user, expected_len));
    write_input(&tap, &payload, Some(peer_a.as_fd())).expect("multi-chunk bracketed paste");

    let state = lock(&tap.0.input);
    assert!(!state.paste, "paste flag must be cleared on closing marker");
    assert_eq!(state.matched, 0);
    assert!(
        state.peer.is_none(),
        "completed bracketed paste must release duplicated client IPC fd"
    );
    assert!(
        state.owner.is_none(),
        "completed bracketed paste must clear state.owner"
    );
    drop(state);

    let received = reader.join().expect("reader thread");
    assert_eq!(received.len(), expected_len);
    session.wait().expect("PTY fixture operation");
}

#[cfg(unix)]
#[test]
fn prefix_bytes_before_unclosed_bracketed_paste_retain_owner_for_finish_input() {
    use krill_proto::os::net::UnixStream;
    use std::os::fd::AsFd as _;

    let (session, mut user) = fixture();
    let tap = session.tap();
    let (peer_a, _peer_b) = UnixStream::pair().expect("unix stream pair");

    // Large normal prefix forces multiple partial PTY writes before the unclosed START marker.
    let mut payload = vec![b'x'; 16 * 1024];
    payload.extend_from_slice(b"\x1b[200~unclosed");
    let expected_total = payload.len() + b"\x1b[201~".len();

    let reader = thread::spawn(move || read_until(&mut user, expected_total));
    write_input(&tap, &payload, Some(peer_a.as_fd())).expect("prefix + unclosed paste");

    {
        let state = lock(&tap.0.input);
        assert!(state.paste, "unclosed paste must stay open");
        assert_eq!(
            state.owner,
            Some(thread::current().id()),
            "partial write clearing owner after prefix bytes must re-assign owner when paste opens"
        );
        assert!(state.peer.is_some(), "open paste must track client peer fd");
    }

    finish_input(&tap);

    {
        let state = lock(&tap.0.input);
        assert!(!state.paste, "finish_input must close the open paste");
        assert!(state.owner.is_none());
        assert!(state.peer.is_none());
    }

    let received = reader.join().expect("reader thread");
    assert_eq!(received.len(), expected_total);
    assert!(
        received.ends_with(b"\x1b[201~"),
        "finish_input must write bracketed paste END marker"
    );
    session.wait().expect("PTY fixture operation");
}
