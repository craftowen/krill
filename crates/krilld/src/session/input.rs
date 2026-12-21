//! 연결 취소를 관찰하는 입력 직렬화와 프레임 경계를 넘는 bracketed paste 복구.

use crate::os::OwnedFd;
use std::sync::TryLockError;
use std::time::Instant;

use super::{BorrowedFd, Duration, MutexGuard, Tap, io, thread};
use crate::os::AsFd as _;
#[cfg(unix)]
use rustix::event::{PollFd, PollFlags, Timespec, poll};
#[cfg(unix)]
use rustix::io::{Errno, write};

const START: &[u8] = b"\x1b[200~";
const END: &[u8] = b"\x1b[201~";
/// Split-frame grace window for a partial bracketed-paste `START` prefix (`0x1b`, `\x1b[`, ...).
/// Beyond this window, a standalone `Esc` keypress must not block interrupts or guarded commands.
const PARTIAL_START_GRACE: Duration = Duration::from_millis(50);
#[cfg(unix)]
const WAIT: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 20_000_000,
};

#[derive(Default)]
pub(super) struct State {
    paste: bool,
    matched: usize,
    matched_at: Option<Instant>,
    owner: Option<thread::ThreadId>,
    peer: Option<OwnedFd>,
}

impl State {
    fn orphaned(&self, writer: thread::ThreadId) -> bool {
        self.owner != Some(writer)
            && self
                .peer
                .as_ref()
                .is_some_and(|fd| disconnected(fd.as_fd()).unwrap_or(false))
    }

    fn expire_stale_start_prefix(&mut self) {
        if !self.paste
            && self.matched > 0
            && self
                .matched_at
                .is_none_or(|at| at.elapsed() >= PARTIAL_START_GRACE)
        {
            self.matched = 0;
            self.matched_at = None;
            self.owner = None;
            self.peer = None;
        }
    }

    fn record(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        for &byte in bytes {
            let marker = if self.paste { END } else { START };
            if marker.get(self.matched) == Some(&byte) {
                self.matched += 1;
                if self.matched == marker.len() {
                    self.paste = !self.paste;
                    self.matched = 0;
                }
            } else {
                self.matched = usize::from(byte == 0x1b);
            }
        }
        self.matched_at = (!self.paste && self.matched > 0).then(Instant::now);
    }

    fn finish(&mut self, tap: &Tap) -> io::Result<()> {
        // 이미 쓴 종료 표지의 접두사는 반복하지 않는다.
        let result = if self.paste {
            write_all(tap, END.get(self.matched..).unwrap_or(END), None, self)
        } else {
            Ok(())
        };
        self.paste = false;
        self.matched = 0;
        self.matched_at = None;
        self.owner = None;
        self.peer = None;
        result
    }
}

#[cfg(unix)]
fn disconnected(peer: BorrowedFd<'_>) -> io::Result<bool> {
    let mut fds = [PollFd::from_borrowed_fd(peer, PollFlags::HUP)];
    match poll(
        &mut fds,
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    ) {
        Ok(_) => Ok(fds.first().is_some_and(|fd| !fd.revents().is_empty())),
        Err(Errno::INTR) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Windows: `WSAPoll`은 요청 마스크의 `HUP`를 거부하고(WSAEINVAL) 정상 종료(FIN)는 `HUP` 없이 "읽을 수 있음"으로만
/// 보일 수 있어, 소켓 전용 판정([`crate::sys::socket_disconnected`])을 쓴다. Unix의 `HUP` 폴링은 그대로다.
#[cfg(windows)]
fn disconnected(peer: BorrowedFd<'_>) -> io::Result<bool> {
    crate::sys::socket_disconnected(peer)
}

fn alive(tap: &Tap, peer: Option<BorrowedFd<'_>>) -> io::Result<()> {
    if tap.pulse().closed {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    if let Some(peer) = peer
        && disconnected(peer)?
    {
        return Err(io::ErrorKind::ConnectionAborted.into());
    }
    Ok(())
}

fn turn<'a>(tap: &'a Tap, peer: Option<BorrowedFd<'_>>) -> io::Result<MutexGuard<'a, State>> {
    let mut waited = false;
    loop {
        // 이미 받은 완전한 프레임은 즉시 처리한다. detach 직전 보낸 입력을 HUP만으로 버리지 않는다.
        alive(tap, if waited { peer } else { None })?;
        match tap.0.input.try_lock() {
            Ok(guard) => return Ok(guard),
            // 이미 PTY에 쓴 접두사와 장부의 대응을 증명할 수 없으므로 입력만 거부한다.
            Err(TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("terminal input state poisoned"));
            }
            Err(TryLockError::WouldBlock) => {
                waited = true;
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(unix)]
fn write_all(
    tap: &Tap,
    mut bytes: &[u8],
    peer: Option<BorrowedFd<'_>>,
    state: &mut State,
) -> io::Result<()> {
    while !bytes.is_empty() {
        alive(tap, None)?;
        let result = {
            let _live = tap.0.live();
            write_once(tap, bytes)
        };
        match result {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                state.record(bytes.get(..n).unwrap_or_default());
                if state.paste || state.matched > 0 {
                    if state.owner.is_none() {
                        state.owner = Some(thread::current().id());
                    }
                    if state.peer.is_none() {
                        state.peer = peer.map(|fd| fd.try_clone_to_owned()).transpose()?;
                    }
                } else {
                    state.peer = None;
                    state.owner = None;
                }
                bytes = bytes.get(n..).unwrap_or_default();
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [PollFd::new(&tap.0.master, PollFlags::OUT)]
                    .into_iter()
                    .chain(peer.map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::HUP)))
                    .collect::<Vec<_>>();
                match poll(&mut fds, Some(&WAIT)) {
                    Ok(_) | Err(Errno::INTR) => {}
                    Err(err) => return Err(err.into()),
                }
                alive(tap, peer)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Windows(daemon-02): 막히는 `WriteFile`은 세션 writer 스레드가 하고, 이 스레드는 20ms마다 세션 종료·연결 HUP만
/// 본다. 취소되면 writer가 실제로 쓴 접두사만 장부에 적는다(큐에 넣은 바이트가 곧 쓴 바이트가 아니다).
#[cfg(windows)]
fn write_all(
    tap: &Tap,
    bytes: &[u8],
    peer: Option<BorrowedFd<'_>>,
    state: &mut State,
) -> io::Result<()> {
    alive(tap, None)?;
    let (written, result) = tap.0.writer.write(bytes, || alive(tap, peer));
    state.record(bytes.get(..written).unwrap_or_default());
    if state.paste || state.matched > 0 {
        if state.owner.is_none() {
            state.owner = Some(thread::current().id());
        }
        if state.peer.is_none() {
            state.peer = peer.map(|fd| fd.try_clone_to_owned()).transpose()?;
        }
    } else {
        state.peer = None;
        state.owner = None;
    }
    result
}

#[cfg(unix)]
fn write_once(tap: &Tap, bytes: &[u8]) -> io::Result<usize> {
    loop {
        match write(&tap.0.master, bytes) {
            Err(Errno::INTR) => {}
            other => return other.map_err(io::Error::from),
        }
    }
}

/// A short local CLI command, serialized with every other writer. The caller must recognize
/// both the empty composer and its exact echoed command before Enter is permitted.
#[cfg(unix)]
pub(super) fn guarded_command(
    tap: &Tap,
    revision: u64,
    command: &[u8],
    accepts: impl Fn(&krill_proto::screen::Screen, bool) -> bool,
) -> io::Result<()> {
    write_command(tap, Some(revision), command, accepts)
}

/// Output never settles during an agent turn, so the composer inspected under the live lock is
/// the only authority here.
#[cfg(unix)]
pub(super) fn streaming_command(
    tap: &Tap,
    command: &[u8],
    accepts: impl Fn(&krill_proto::screen::Screen, bool) -> bool,
) -> io::Result<()> {
    write_command(tap, None, command, accepts)
}

/// Cleans up an abandoned slash command that was already written to the PTY before failing
/// to confirm echo or submit `\r`, so leftover `/model ...` text never glues onto the next prompt.
/// Caller holds `tap.0.input` (`state`) and must NOT hold `clients` or `live`.
#[cfg(unix)]
fn cleanup_abandoned_command(
    tap: &Tap,
    state: &mut State,
    accepts: &impl Fn(&krill_proto::screen::Screen, bool) -> bool,
) {
    state.finish(tap).ok();
    if tap.pulse().closed {
        return;
    }
    write_all(tap, b"\x1b", None, state).ok();
    state.matched = 0;
    state.matched_at = None;
    state.owner = None;
    state.peer = None;
    thread::sleep(Duration::from_millis(60));
    if tap.pulse().closed {
        return;
    }
    write_all(tap, b"\x15\x0b", None, state).ok();
    state.matched = 0;
    state.matched_at = None;
    state.owner = None;
    state.peer = None;
    let started = Instant::now();
    let mut sent_extra_ctrl_u = false;
    loop {
        if tap.pulse().closed {
            break;
        }
        let empty = {
            let live = tap.0.live();
            accepts(&live.engine.screen(), false)
        };
        if empty || started.elapsed() >= Duration::from_millis(400) {
            break;
        }
        if !sent_extra_ctrl_u && started.elapsed() >= Duration::from_millis(150) {
            sent_extra_ctrl_u = true;
            write_all(tap, b"\x15", None, state).ok();
            state.matched = 0;
            state.matched_at = None;
            state.owner = None;
            state.peer = None;
        }
        thread::sleep(Duration::from_millis(25));
    }
    state.matched = 0;
    state.matched_at = None;
    state.owner = None;
    state.peer = None;
    tap.0.live().last_input_ns = crate::status::now_ns();
}

#[cfg(unix)]
fn write_command(
    tap: &Tap,
    settled: Option<u64>,
    command: &[u8],
    accepts: impl Fn(&krill_proto::screen::Screen, bool) -> bool,
) -> io::Result<()> {
    if command.is_empty() || command.len() > 256 || command.iter().any(u8::is_ascii_control) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut state = tap
        .0
        .input
        .try_lock()
        .map_err(|_| io::Error::other("Terminal input is busy"))?;
    let clients = tap
        .0
        .clients
        .lock()
        .map_err(|_| io::Error::other("Terminal client state unavailable"))?;
    let mut live = tap.0.live();
    state.expire_stale_start_prefix();
    if clients.sleeping
        || state.paste
        || state.matched != 0
        || settled.is_some_and(|revision| {
            live.revision != revision || live.last_output.elapsed() < Duration::from_millis(100)
        })
        || crate::status::now_ns().saturating_sub(live.last_input_ns) < 250_000_000
        || !accepts(&live.engine.screen(), false)
    {
        return Err(io::Error::other(
            "Wait for an idle terminal with an empty native composer",
        ));
    }
    let revision = live.revision;
    let bytes = if live
        .engine
        .input_modes()
        .contains(krill_proto::term_modes::Modes::BRACKETED_PASTE)
    {
        [START, command, END].concat()
    } else {
        command.to_vec()
    };
    // The screen authority and the first write share the live lock; a resize/output cannot
    // invalidate the inspected empty composer before these bytes enter the PTY.
    let written = match write_once(tap, &bytes) {
        Ok(written) => written,
        Err(err) => {
            state.matched = 0;
            state.matched_at = None;
            state.owner = None;
            return Err(err);
        }
    };
    state.record(bytes.get(..written).unwrap_or_default());
    state.owner = Some(thread::current().id());
    live.input_since_done = true;
    live.last_input_ns = crate::status::now_ns();
    drop(live);
    drop(clients);
    if written != bytes.len() {
        if written > 0 {
            cleanup_abandoned_command(tap, &mut state, &accepts);
        } else {
            state.finish(tap).ok();
        }
        return Err(io::Error::other(
            "Command delivery was partial; no Enter was sent",
        ));
    }
    state.owner = None;
    // Codex coalesces fast text+Enter as paste. Wait for its actual echo, without allowing
    // another user's input to be interleaved between text and submission.
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(1500) {
        thread::sleep(Duration::from_millis(25));
        let mut live = tap.0.live();
        if started.elapsed() < Duration::from_millis(250) || live.revision <= revision {
            continue;
        }
        if accepts(&live.engine.screen(), true) {
            match write_once(tap, b"\r") {
                Ok(1) => {
                    live.last_input_ns = crate::status::now_ns();
                    return Ok(());
                }
                Ok(_) => {
                    drop(live);
                    cleanup_abandoned_command(tap, &mut state, &accepts);
                    return Err(io::Error::other("Command submission was not confirmed"));
                }
                Err(err) => {
                    drop(live);
                    cleanup_abandoned_command(tap, &mut state, &accepts);
                    return Err(err);
                }
            }
        }
    }
    cleanup_abandoned_command(tap, &mut state, &accepts);
    Err(io::Error::other(
        "Native command echo was not recognized; no Enter was sent",
    ))
}

/// Atomically checks a live-screen predicate under the input/live locks and sends a single `\r`.
/// Returns `Ok(true)` if `\r` was written, `Ok(false)` if the predicate or terminal state did not allow it.
#[cfg(unix)]
pub(super) fn guarded_enter(
    tap: &Tap,
    accepts: impl Fn(&krill_proto::screen::Screen) -> bool,
) -> io::Result<bool> {
    let mut state = tap
        .0
        .input
        .try_lock()
        .map_err(|_| io::Error::other("Terminal input is busy"))?;
    let clients = tap
        .0
        .clients
        .lock()
        .map_err(|_| io::Error::other("Terminal client state unavailable"))?;
    let mut live = tap.0.live();
    state.expire_stale_start_prefix();
    if clients.sleeping || state.paste || state.matched != 0 || !accepts(&live.engine.screen()) {
        return Ok(false);
    }
    let written = write_once(tap, b"\r")?;
    if written != 1 {
        return Err(io::Error::other("Command submission was not confirmed"));
    }
    live.last_input_ns = crate::status::now_ns();
    Ok(true)
}

#[cfg(windows)]
pub(super) fn guarded_command(
    _tap: &Tap,
    _revision: u64,
    _command: &[u8],
    _accepts: impl Fn(&krill_proto::screen::Screen, bool) -> bool,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Verified atomic model input is unavailable on Windows",
    ))
}

#[cfg(windows)]
pub(super) fn streaming_command(
    tap: &Tap,
    command: &[u8],
    accepts: impl Fn(&krill_proto::screen::Screen, bool) -> bool,
) -> io::Result<()> {
    guarded_command(tap, 0, command, accepts)
}

#[cfg(windows)]
pub(super) fn guarded_enter(
    _tap: &Tap,
    _accepts: impl Fn(&krill_proto::screen::Screen) -> bool,
) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Verified atomic model input is unavailable on Windows",
    ))
}

/// Returns true when `bytes` consists solely of non-typing terminal reports (mouse events,
/// focus in/out, cursor/device query replies, or OSC replies) so clicking, hovering, or terminal
/// auto-responses never trip Draft Wait.
pub(super) fn is_non_typing_terminal_report(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some(after_esc) = rest.strip_prefix(b"\x1b") else {
            return false;
        };
        if let Some(csi) = after_esc.strip_prefix(b"[") {
            if let Some(after_focus) = csi.strip_prefix(b"I").or_else(|| csi.strip_prefix(b"O")) {
                rest = after_focus;
                continue;
            }
            // X10 mouse report: ESC [ M <cb> <cx> <cy>
            if let Some(after_m) = csi.strip_prefix(b"M") {
                if let Some(tail) = after_m.get(3..) {
                    rest = tail;
                    continue;
                }
                return false;
            }
            // SGR mouse (ESC [ < ... M/m) or DA/DSR/CPR reply (ESC [ ? ... c / ESC [ ... R / n)
            let (is_sgr_mouse, scan) = if let Some(s) = csi.strip_prefix(b"<") {
                (true, s)
            } else {
                (false, csi)
            };
            let Some(pos) = scan.iter().position(|&b| (0x40..=0x7e).contains(&b)) else {
                return false;
            };
            let Some(&final_byte) = scan.get(pos) else {
                return false;
            };
            let params = scan.get(..pos).unwrap_or_default();
            let params_ok = params
                .iter()
                .all(|&b| b.is_ascii_digit() || matches!(b, b';' | b'?' | b'>' | b'='));
            if !params_ok {
                return false;
            }
            let valid_final = if is_sgr_mouse {
                matches!(final_byte, b'M' | b'm')
            } else {
                matches!(final_byte, b'R' | b'c' | b'n')
            };
            if !valid_final {
                return false;
            }
            rest = scan.get(pos.saturating_add(1)..).unwrap_or_default();
            continue;
        }
        if let Some(osc) = after_esc.strip_prefix(b"]") {
            // OSC reply terminated by BEL (\x07) or ST (\x1b\\).
            if let Some(bel_pos) = osc.iter().position(|&b| b == 0x07) {
                rest = osc.get(bel_pos.saturating_add(1)..).unwrap_or_default();
                continue;
            }
            if let Some(st_pos) = osc.windows(2).position(|w| w == b"\x1b\\") {
                rest = osc.get(st_pos.saturating_add(2)..).unwrap_or_default();
                continue;
            }
            return false;
        }
        return false;
    }
    true
}

pub(super) fn write_input(tap: &Tap, bytes: &[u8], peer: Option<BorrowedFd<'_>>) -> io::Result<()> {
    write_input_with_source(tap, bytes, peer, false)
}

pub(super) fn write_human_input(
    tap: &Tap,
    bytes: &[u8],
    peer: Option<BorrowedFd<'_>>,
) -> io::Result<()> {
    write_input_with_source(tap, bytes, peer, true)
}

fn write_input_with_source(
    tap: &Tap,
    bytes: &[u8],
    peer: Option<BorrowedFd<'_>>,
    human: bool,
) -> io::Result<()> {
    let mut state = turn(tap, peer)?;
    {
        let clients = tap
            .0
            .clients
            .lock()
            .map_err(|_| io::Error::other("terminal client state poisoned"))?;
        if clients.sleeping {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let now = crate::status::now_ns();
        let mut live = tap.0.live();
        live.input_since_done = true;
        live.last_input_ns = now;
        if human && !is_non_typing_terminal_report(bytes) {
            live.last_human_input_ns = now;
        }
    }
    let owner = thread::current().id();
    // 이전 연결의 정리가 다른 입력과 경합해 잠금을 못 얻었어도, 그 연결의 paste를 이어받지 않는다.
    if state.orphaned(owner) {
        state.finish(tap)?;
        state.matched = 0;
        state.matched_at = None;
        state.peer = None;
    }
    state.expire_stale_start_prefix();
    if !state.paste && state.matched == 0 {
        state.owner = Some(owner);
        state.peer = None;
    }
    let result = write_all(tap, bytes, peer, &mut state);
    if (result.is_err() && state.owner == Some(owner)) || state.orphaned(owner) {
        // 본문은 버리고 종료 표지만 보충한다. 입력 큐가 차도 엔진 잠금은 쥐지 않는다.
        // 자식이 읽지 않는 동안 이 쓰기 스레드만 기다리며, 다른 잠금 대기자는 HUP으로 취소할 수 있다.
        state.finish(tap).ok();
    }
    result
}

/// Atomically verifies under the input lock that no input arrived after `expected_last_input_ns`
/// and no bracketed paste is open, then writes `bytes` and returns the updated `last_input_ns`.
/// Returns `Ok(None)` without writing when newer input has already touched this PTY.
pub(super) fn write_input_if_untouched(
    tap: &Tap,
    bytes: &[u8],
    expected_last_input_ns: u64,
) -> io::Result<Option<u64>> {
    let mut state = turn(tap, None)?;
    let owner = thread::current().id();
    if state.orphaned(owner) {
        state.finish(tap)?;
        state.matched = 0;
        state.matched_at = None;
        state.peer = None;
    }
    state.expire_stale_start_prefix();
    if state.paste || state.matched != 0 {
        return Ok(None);
    }
    let stamp = {
        let clients = tap
            .0
            .clients
            .lock()
            .map_err(|_| io::Error::other("terminal client state poisoned"))?;
        if clients.sleeping {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let mut live = tap.0.live();
        if live.last_input_ns != expected_last_input_ns {
            return Ok(None);
        }
        let stamp = crate::status::now_ns().max(expected_last_input_ns.saturating_add(1));
        live.input_since_done = true;
        live.last_input_ns = stamp;
        stamp
    };
    state.owner = Some(owner);
    state.peer = None;
    let result = write_all(tap, bytes, None, &mut state);
    if result.is_err() || state.orphaned(owner) {
        state.finish(tap).ok();
    } else if !state.paste && state.matched == 0 {
        state.owner = None;
    }
    result.map(|()| Some(stamp))
}

/// 모바일 정지 요청: 입력 잠금을 잡은 상태에서 열린 bracketed paste가 없고
/// 세션이 여전히 작업 중일 때만 지정한 인터럽트 시퀀스(에이전트 `Esc` `\x1b` 또는 셸 `Ctrl+C` `\x03`)를 쓴다.
pub(super) fn write_interrupt(
    tap: &Tap,
    bytes: &[u8],
    still_working: impl FnOnce() -> bool,
) -> io::Result<bool> {
    if bytes.is_empty() || tap.pulse().closed {
        return Ok(false);
    }
    let mut state = match turn(tap, None) {
        Ok(state) => state,
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(false),
        Err(err) => return Err(err),
    };
    let owner = thread::current().id();
    if state.orphaned(owner) {
        state.finish(tap)?;
        state.matched = 0;
        state.matched_at = None;
        state.peer = None;
    }
    state.expire_stale_start_prefix();
    if state.paste || state.matched != 0 || !still_working() {
        return Ok(false);
    }
    {
        let clients = tap
            .0
            .clients
            .lock()
            .map_err(|_| io::Error::other("terminal client state poisoned"))?;
        if clients.sleeping {
            return Ok(false);
        }
        let mut live = tap.0.live();
        live.input_since_done = true;
        live.last_input_ns = crate::status::now_ns();
    }
    state.owner = Some(owner);
    state.peer = None;
    let result = write_all(tap, bytes, None, &mut state);
    if bytes == b"\x1b" && !state.paste {
        // Standalone Esc cancel is not a split bracketed-paste START prefix; clear matched
        // immediately so rapid follow-up input or cancel within 50ms is never dropped.
        state.matched = 0;
        state.matched_at = None;
    }
    state.owner = None;
    match result {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err),
    }
}

impl Tap {
    /// Internal synthetic probe write (such as `handle_capture_ex` SGR wheel scroll probing)
    /// that writes to the PTY under the session input lock without mutating `live.input_since_done`,
    /// `live.last_input_ns`, or `live.last_human_input_ns` so idle hibernation is never blocked.
    pub(crate) fn write_probe_input(
        &self,
        bytes: &[u8],
    ) -> Result<(), krill_proto::control::Failure> {
        let mut state = turn(self, None).map_err(|e| {
            krill_proto::control::Failure::Os(e.raw_os_error().unwrap_or(libc::EIO))
        })?;
        let owner = thread::current().id();
        if state.orphaned(owner) {
            state.finish(self).map_err(|e| {
                krill_proto::control::Failure::Os(e.raw_os_error().unwrap_or(libc::EIO))
            })?;
            state.matched = 0;
            state.matched_at = None;
            state.peer = None;
        }
        state.expire_stale_start_prefix();
        if state.paste || state.matched != 0 {
            return Err(krill_proto::control::Failure::BadRequest);
        }
        {
            let clients = self
                .0
                .clients
                .lock()
                .map_err(|_| krill_proto::control::Failure::Os(libc::EIO))?;
            if clients.sleeping {
                return Err(krill_proto::control::Failure::Os(libc::EPIPE));
            }
        }
        state.owner = Some(owner);
        state.peer = None;
        let result = write_all(self, bytes, None, &mut state);
        if (result.is_err() && state.owner == Some(owner)) || state.orphaned(owner) {
            state.finish(self).ok();
        } else if !state.paste && state.matched == 0 {
            state.owner = None;
        }
        result.map_err(|e| krill_proto::control::Failure::Os(e.raw_os_error().unwrap_or(libc::EIO)))
    }
}

pub(super) fn finish_input(tap: &Tap) {
    let mut state = match tap.0.input.try_lock() {
        Ok(state) => state,
        // 상태가 불확실하면 종료 표지조차 임의로 PTY에 쓰지 않는다.
        Err(TryLockError::Poisoned(_) | TryLockError::WouldBlock) => return,
    };
    if state.owner == Some(thread::current().id()) {
        state.finish(tap).ok();
        state.matched = 0;
        state.matched_at = None;
        state.owner = None;
        state.peer = None;
    }
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(all(test, unix))]
mod prefix_recovery_tests {
    use super::*;
    use crate::appearance::Appearance;
    use crate::session::{Session, lock};
    use krill_proto::{SessionId, holder::WinSize};
    use std::io::{Read as _, Write as _};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn partial_paste_prefix_finish_resets_matched_and_unblocks_write_command() {
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
        termios.make_raw();
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios)
            .unwrap();
        rustix::fs::fcntl_setfl(
            &pty.user,
            rustix::fs::fcntl_getfl(&pty.user).unwrap() | rustix::fs::OFlags::NONBLOCK,
        )
        .unwrap();
        let session = Session::start(
            SessionId(92),
            pty.controller,
            WinSize { cols: 80, rows: 24 },
            Arc::new(Appearance::load(PathBuf::new())),
            None,
        )
        .unwrap();
        let mut user = std::fs::File::from(pty.user);
        user.write_all(b"EMPTY").unwrap();
        let started = Instant::now();
        while !session.screen_text().contains("EMPTY") {
            assert!(started.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }

        let tap = session.tap();
        {
            let mut state = lock(&tap.0.input);
            state.record(b"\x1b[20");
            assert!(!state.paste);
            assert_eq!(state.matched, 4);
            state.owner = Some(thread::current().id());
            state.finish(&tap).unwrap();
            assert!(!state.paste);
            assert_eq!(state.matched, 0);
            assert!(state.owner.is_none());
        }

        let writer = tap.clone();
        let command = b"/model actual";
        let worker = thread::spawn(move || {
            streaming_command(&writer, command, |s, pasted| {
                let text: String = s.rows.iter().flatten().map(|c| c.ch).collect();
                text.contains(if pasted { "/model actual" } else { "EMPTY" })
            })
        });
        let mut received = Vec::new();
        let read_started = Instant::now();
        while received.len() < command.len() {
            let mut chunk = [0u8; 64];
            match user.read(&mut chunk) {
                Ok(n) => received.extend_from_slice(chunk.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                other => {
                    assert!(matches!(other, Ok(0)), "unexpected PTY read: {other:?}");
                }
            }
            assert!(read_started.elapsed() < Duration::from_secs(3));
        }
        assert_eq!(received, command);
        user.write_all(b"\x1b[2J\x1b[H/model actual").unwrap();
        worker.join().unwrap().unwrap();
        drop(user);
        session.wait().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lone_escape_does_not_permanently_block_write_input_if_untouched() {
        use std::io::Read as _;

        let pty = rustix_openpty::openpty(None, None).unwrap();
        let mut termios = rustix::termios::tcgetattr(&pty.user).unwrap();
        termios.make_raw();
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &termios)
            .unwrap();
        rustix::fs::fcntl_setfl(
            &pty.user,
            rustix::fs::fcntl_getfl(&pty.user).unwrap() | rustix::fs::OFlags::NONBLOCK,
        )
        .unwrap();
        let session = Session::start(
            SessionId(93),
            pty.controller,
            WinSize { cols: 80, rows: 24 },
            Arc::new(Appearance::load(PathBuf::new())),
            None,
        )
        .unwrap();
        let mut user = std::fs::File::from(pty.user);
        let tap = session.tap();

        // Simulate a connected UI client sending a lone Escape (matches byte 0 of `\x1b[200~`).
        write_input(&tap, b"\x1b", None).unwrap();
        let stamp_after_esc = tap.0.live().last_input_ns;
        {
            let state = lock(&tap.0.input);
            assert_eq!(state.matched, 1);
        }

        // Wait past PARTIAL_START_GRACE (50ms); untouched automated write must now succeed.
        thread::sleep(PARTIAL_START_GRACE + Duration::from_millis(20));
        let delivered = write_input_if_untouched(&tap, b"ok", stamp_after_esc).unwrap();
        assert!(
            delivered.is_some(),
            "stale lone Escape prefix must expire and allow write_input_if_untouched"
        );

        let mut buf = [0u8; 16];
        let mut read_all = Vec::new();
        let start = Instant::now();
        while !read_all.windows(2).any(|w| w == b"ok") && start.elapsed() < Duration::from_secs(1) {
            match user.read(&mut buf) {
                Ok(n) if n > 0 => read_all.extend_from_slice(&buf[..n]),
                _ => thread::sleep(Duration::from_millis(5)),
            }
        }
        assert!(
            read_all.windows(2).any(|w| w == b"ok"),
            "expected 'ok' delivered to PTY, got {read_all:?}"
        );

        drop(user);
        session.wait().unwrap();
    }
}
