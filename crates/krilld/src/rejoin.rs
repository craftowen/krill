//! holder 재결합(OWE-479, 비공개 MK-018 스파이크 기록 '재결합 절차'): holder를 잃은 krilld의 고아 운영과, 새 holder가
//! 띄운 krilld로의 인계.
//!
//! - **고아 운영**([`orphan`]): holder 링크가 끊기면 krilld는 끝나지 않고 세션을 계속 서빙한다. 세션 종료는
//!   `EVFILT_PROC NOTE_EXIT`로 감지하고 상태는 [`STATUS_UNKNOWN`]이다. 새 세션은 holder가 없어 거절된다
//!   (`Failure::NoHolder`). 그리고 `<소켓>.hnd`에서 다음 krilld를 기다린다.
//! - **인계**: 새 holder가 띄운 krilld#2는 소켓 락(MK-022)을 못 잡으면 `<소켓>.hnd`에 붙는다([`Handover::take`]).
//!   krilld#1은 PTY 리더를 모두 멈추고(세그먼트 봉인) holder 기동과 같은 순서(`Hello` → `Session`+master… → `Ready`,
//!   [`krill_proto::holder`] 메시지)로 세션을 넘긴다. krilld#2는 세션을 띄우고 holder에 `Adopt`로 맡긴 뒤
//!   `Ready`를 돌려준다([`adopt`], [`Handover::finish`]). 그 답을 받은 krilld#1이 끝나 소켓 락이 풀리면 krilld#2가
//!   소켓을 게시한다.
//! - master 전송 전 실패는 기존 리더를 재개한다. master 전송을 시도한 뒤 krilld#2가 `Ready` 전에 끊기면
//!   krilld#1은 master를 그대로 쥐고(리더는 멈춘 채) 다음 krilld를 기다린다. 어느
//!   순간에도 master 사본이 하나 이상 있어 세션은 SIGHUP을 받지 않는다. 리더를 멈춘 뒤 넘기므로 원본은 두 krilld에
//!   나뉘어 읽히지 않고, krilld#2는 봉인된 세그먼트 끝에서 이어 기록한다(무손실, ARCHITECTURE §4.1 'holder만 크래시').
//!
//! 잠정 결정 의존: holder 프로토콜 v2 `Adopt`·[`STATUS_UNKNOWN`](OWE-478, 사람 확인 대기). 거부되면 이 모듈과
//! `main.rs`의 인계 분기, `sys::ExitWatch`, `session::halt`를 되돌린다.
//! 개발 경로의 재기동 주체는 클라이언트(OWE-493): 인계 소켓이 준비되면 감시 연결에 holder 상실을 알리고,
//! `krill_proto::daemon::connect`가 기동 락 아래 새 `krill-holder --detach`를 띄운다. 서명 경로는 MK-106에서 전환한다.

use std::collections::HashMap;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::holder::{FromHolder, STATUS_UNKNOWN, ToHolder, WinSize};
use krill_proto::os::net::{UnixListener, UnixStream};

use crate::holder;
#[cfg(unix)]
use crate::holder::link::Link;
use crate::holder::{Kept, Master};
use crate::ipc::{Listener, with_suffix};
use crate::os::AsFd;
use crate::registry::Registry;
use crate::sys;
use crate::sys::ExitWatch;

pub mod recovery;

/// 인계 소켓 이름 = 소켓 경로 + 이 접미사. `.tmp`와 길이가 같아 [`Listener::bind`]의 경로 길이 검사 안에 든다.
const SUFFIX: &str = ".hnd";
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::SocketLink as HandoffLink;
#[cfg(unix)]
type HandoffLink = Link;
/// 인계 중 상대를 기다리는 최대 시간(멈춘 상대가 고아 krilld를 붙잡지 못하게).
const PEER_TIMEOUT: Duration = Duration::from_secs(10);
/// 리더가 멈추기를 기다리는 최대 시간. 리더는 읽은 묶음 하나(최대 64KiB)를 엔진에 넣고 멈춘다.
const HALT_TIMEOUT: Duration = Duration::from_secs(2);
/// krilld#1이 끝나 소켓 락이 풀리기를 기다리는 최대 시간.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
/// 링크가 끊긴 뒤 holder가 정말 끝났는지 보는 시간. holder가 끝나면 링크 EOF가 재부모화(Unix ppid 1,
/// Windows 부모 pid 0)보다 먼저 보일 수 있다. Windows 프로세스 스냅숏 캐시(500ms)보다 길다.
const HOLDER_EXIT_GRACE: Duration = Duration::from_secs(1);
/// accept 오류 뒤 다시 받기 전 쉬는 시간(모바일 게이트웨이와 같은 값).
pub const ACCEPT_RETRY: Duration = Duration::from_millis(50);

#[cfg(all(test, unix))]
mod tests;

fn handoff_path(sock: &Path) -> PathBuf {
    with_suffix(sock, SUFFIX)
}

/// holder pid. holder는 krilld의 부모이고 exec 업그레이드 뒤에도 pid가 같다. 링크를 읽기 전에 부른다.
pub fn holder_pid() -> Option<u32> {
    sys::parent_pid(std::process::id())
        .ok()
        .filter(|&pid| pid > 1)
}

/// holder 링크가 끊긴 뒤(리더 스레드에서) 부른다. 끝낼 때가 되면 `done`으로 알린다.
///
/// holder가 살아 있는데 링크만 끊겼으면 고아를 선언하지 않는다. 고아 선언을 받은 클라이언트는 holder를 하나 더
/// 띄우고, 두 holder가 같은 PTY를 쥔 채 진 쪽이 krilld를 끝없이 다시 띄운다(2026-10-31, 11-04 운영 사례).
/// 대신 리더를 멈춰(기록 봉인) 끝난다. holder는 이를 krilld 크래시로 보고 세션과 소켓을 새 krilld에 넘긴다.
pub fn link_lost(
    reg: &Arc<Registry>,
    sock: &Path,
    holder: Option<u32>,
    lock: Option<&crate::ipc::SocketLock>,
    done: &Sender<()>,
) {
    if let Some(pid) = holder
        && holder_alive(pid)
    {
        tracing::warn!(
            holder = pid,
            "holder link lost but holder alive; exiting for restart"
        );
        park_for_shutdown(reg);
        done.send(()).ok();
        // 프로세스가 끝날 때까지 리더를 멈춰 둔다. `_parked`를 놓으면 리더가 다시 읽는다.
        loop {
            thread::park();
        }
    }
    tracing::warn!("holder link lost and holder gone; serving as orphan");
    if orphan(reg, sock, lock).is_ok() {
        done.send(()).ok();
    }
}

fn holder_alive(holder: u32) -> bool {
    let deadline = Instant::now() + HOLDER_EXIT_GRACE;
    while sys::parent_pid(std::process::id()).ok() == Some(holder) {
        if Instant::now() >= deadline {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

/// 세션 종료 감시를 걸고 다음 krilld를 기다린다. 세션을 넘겼으면
/// `Ok` — 호출자는 프로세스를 끝낸다. 인계 소켓을 열지 못하면 오류(고아 운영만 계속한다).
fn orphan(
    reg: &Arc<Registry>,
    sock: &Path,
    lock: Option<&crate::ipc::SocketLock>,
) -> io::Result<()> {
    watch_exits(reg);
    let path = handoff_path(sock);
    // 소켓 락을 쥔 이 krilld만 이 이름을 쓴다. 남은 파일은 고아인 채 죽은 이전 krilld의 것이다.
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let lis = UnixListener::bind(&path)?;
    #[cfg(unix)]
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    reg.holder_lost();
    let uid = crate::os::euid();
    loop {
        let Ok((s, _)) = lis.accept() else {
            thread::sleep(ACCEPT_RETRY); // EMFILE 같은 오류가 이어지면 쉬지 않고 돈다(C-4)
            continue;
        };
        if sys::peer_uid(s.as_fd()).ok() != Some(uid) {
            continue;
        }
        if let Ok(link) = give(reg, s) {
            fs::remove_file(&path).ok();
            if let Some(lock) = lock {
                lock.release_published(sock);
            }
            drop(link);
            return Ok(());
        }
    }
}

/// 끝나지 않은 세션마다 `NOTE_EXIT`를 걸고, 끝나면 [`STATUS_UNKNOWN`]으로 알린다(holder가 없어 종료 코드는 없다).
// 등록 뒤 pid의 시작 시각을 세션 시작 시각과 대조해, 그새 끝나고 재사용된 pid는 끝난 세션으로 본다.
fn watch_exits(reg: &Arc<Registry>) {
    let Ok(watch) = ExitWatch::new() else { return };
    let mut by_pid = HashMap::new();
    for (id, pid) in reg.running() {
        match watch.add(pid) {
            // pid가 재사용됐으면(시작 시각 불일치) 원래 세션은 이미 끝났다.
            Ok(()) if !reg.root_pid_reused(id, pid) => {
                by_pid.insert(pid, id);
            }
            Ok(()) | Err(_) => reg.on_exited(id, STATUS_UNKNOWN), // ESRCH: 이미 끝났다
        }
    }
    if by_pid.is_empty() {
        return;
    }
    let reg = Arc::clone(reg);
    thread::Builder::new()
        .name("orphan-exit".to_owned())
        .spawn(move || {
            while !by_pid.is_empty() {
                let Ok(pid) = watch.next() else { return };
                if let Some(id) = by_pid.remove(&pid)
                    && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        reg.on_exited(id, STATUS_UNKNOWN);
                    }))
                    .is_err()
                {
                    tracing::warn!("orphan exit callback panicked; continuing");
                }
            }
        })
        .ok();
}

/// Parks all PTY readers and seals active recorders before planned daemon exits.
pub fn park_for_shutdown(reg: &Registry) {
    match halt_all(reg) {
        Ok(pause) => pause.commit(),
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "readers not parked before shutdown");
        }
    }
}

/// 리더를 멈추고 세션을 모두 넘긴 뒤 상대의 `Ready`를 기다린다.
fn give(reg: &Registry, s: UnixStream) -> io::Result<HandoffLink> {
    s.set_read_timeout(Some(PEER_TIMEOUT))?;
    s.set_write_timeout(Some(PEER_TIMEOUT))?;
    #[cfg(unix)]
    let mut link = Link::new(crate::os::link_fd(s)?);
    #[cfg(windows)]
    let mut link = HandoffLink::new(s)?;
    let mut pause = Some(halt_all(reg)?);
    let hello = FromHolder::Hello {
        version: krill_proto::holder::VERSION,
        holder_pid: std::process::id(),
        inbox: false,
    };
    send(&link, &hello, None)?;
    let mut sent = Ok(());
    reg.each(|id, pid, status, session| {
        if sent.is_ok() {
            // An fd/handle send can fail after partial delivery. From the first
            // attempt onward only a successor may consume output. Preparation
            // and Hello failures still drop the guard and resume the old reader.
            if let Some(pause) = pause.take() {
                pause.commit();
            }
            let m = FromHolder::Session {
                id,
                pid,
                status,
                size: session.tap().size().ok(),
            };
            sent = send(&link, &m, Some(session));
        }
    });
    sent?;
    send(&link, &FromHolder::Ready, None)?;
    let p = link.recv()?.ok_or(io::ErrorKind::UnexpectedEof)?;
    match holder::decode(p)? {
        Some((FromHolder::Ready, _)) => Ok(link),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// Park readers after recording and sealing. Dropping preparation resumes the
/// same readers; a successful handoff commits the pause before allowing a successor.
pub(crate) fn halt_all(reg: &Registry) -> io::Result<crate::session::Handoff> {
    // spawn_holder holds this from before Session::start through registry insertion.
    // Once HALTED is set, subsequently created workers park before their first read.
    let _creation = reg.session_start_barrier();
    let deadline = Instant::now() + HALT_TIMEOUT;
    let pause = crate::session::Handoff::begin()?;
    while !all_halted(reg) {
        if Instant::now() > deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        crate::session::wake_halt();
        thread::sleep(Duration::from_millis(1));
    }
    Ok(pause)
}

fn all_halted(reg: &Registry) -> bool {
    let mut all = true;
    reg.each(|_, _, _, s| all &= s.is_closed() || s.is_paused());
    all
}

fn send(link: &HandoffLink, m: &FromHolder, with: Option<&crate::Session>) -> io::Result<()> {
    let frame = m
        .encode()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    match with {
        #[cfg(unix)]
        Some(s) => link.send(&frame, &[s.master()]),
        #[cfg(windows)]
        Some(s) => link.send_session(m, s.master()),
        None => link.send(&frame, &[]),
    }
}

#[derive(Debug)]
pub struct Adopt {
    id: SessionId,
    pid: u32,
    reported_size: Option<WinSize>,
    master: Master,
}

/// krilld#2 쪽: 고아 krilld에게서 받은 세션. [`Handover::merge`] → 레지스트리 생성 → [`adopt`] →
/// [`Handover::finish`] 순서로 쓴다.
#[derive(Debug)]
pub struct Handover {
    link: HandoffLink,
    sessions: Vec<Kept>,
}

/// A missing handover listener is a duplicate start; a failed transfer must be retried.
#[derive(Debug)]
pub enum TakeError {
    Unavailable(io::Error),
    Transfer(io::Error),
}

impl From<io::Error> for TakeError {
    fn from(error: io::Error) -> Self {
        Self::Transfer(error)
    }
}

impl std::fmt::Display for TakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(error) => write!(f, "handover unavailable: {error}"),
            Self::Transfer(error) => write!(f, "handover transfer failed: {error}"),
        }
    }
}

impl std::error::Error for TakeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unavailable(error) | Self::Transfer(error) => Some(error),
        }
    }
}

fn connect_handover(sock: &Path) -> Result<UnixStream, TakeError> {
    UnixStream::connect(handoff_path(sock)).map_err(|error| {
        if krill_proto::daemon::is_absent(&error) {
            TakeError::Unavailable(error)
        } else {
            TakeError::Transfer(error)
        }
    })
}

impl Handover {
    /// `sock`의 인계 소켓에 붙어 세션을 받는다. 고아 krilld가 없으면 오류(다른 krilld가 정상으로 떠 있다).
    ///
    /// # Errors
    /// 인계 소켓이 없거나 `Ready` 전에 끊기면 오류.
    #[cfg(unix)]
    pub fn take(sock: &Path) -> Result<Self, TakeError> {
        let s = connect_handover(sock)?;
        s.set_read_timeout(Some(PEER_TIMEOUT))?;
        s.set_write_timeout(Some(PEER_TIMEOUT))?;
        let mut link = Link::new(crate::os::link_fd(s)?);
        let (_, sessions, _) = holder::receive(&mut link)?;
        Ok(Self { link, sessions })
    }

    /// Windows uses authenticated `AF_UNIX` with process-local `DuplicateHandle` values.
    #[cfg(windows)]
    pub fn take(sock: &Path) -> Result<Self, TakeError> {
        let stream = connect_handover(sock)?;
        stream.set_read_timeout(Some(PEER_TIMEOUT))?;
        stream.set_write_timeout(Some(PEER_TIMEOUT))?;
        let mut link = HandoffLink::new(stream)?;
        let sessions = link.receive()?;
        Ok(Self { link, sessions })
    }

    /// 받은 세션을 holder가 돌려준 목록 `kept`에 더하고, holder에 맡길 세션(끝나지 않은 것)의 id·pid·master 사본을
    /// 돌려준다. holder가 이미 가진 id(맡긴 뒤 krilld#2가 죽어 다시 인계받은 경우)는 버린다.
    ///
    /// # Errors
    /// master fd 복제 실패.
    pub fn merge(&mut self, kept: &mut Vec<Kept>) -> io::Result<Vec<Adopt>> {
        let mut adopt = Vec::new();
        for k in self.sessions.drain(..) {
            if kept.iter().any(|h| h.id == k.id) {
                continue;
            }
            if k.status.is_none() {
                adopt.push(Adopt {
                    id: k.id,
                    pid: k.pid,
                    reported_size: k.size,
                    master: k.master.try_clone()?,
                });
            }
            kept.push(k);
        }
        Ok(adopt)
    }

    /// `Ready`를 돌려주고 krilld#1이 끝나기를 기다린 뒤 소켓을 게시한다.
    ///
    /// # Errors
    /// krilld#1이 [`RELEASE_TIMEOUT`] 안에 소켓 락을 놓지 않으면 `AddrInUse`. 그 밖의 IO 오류.
    pub fn finish(mut self, sock: &Path) -> io::Result<Listener> {
        send(&self.link, &FromHolder::Ready, None)?;
        // krilld#1이 끝나며 연결이 닫힌다(시간 초과도 그냥 넘어간다: 락 대기에 상한이 있다).
        while let Ok(Some(_)) = self.link.recv() {}
        let deadline = Instant::now() + RELEASE_TIMEOUT;
        loop {
            match Listener::bind(sock) {
                Err(e) if e.kind() == io::ErrorKind::AddrInUse && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                r => return r,
            }
        }
    }
}

/// 넘겨받은 세션을 holder에 `Adopt`로 맡긴다(holder 리더 스레드가 돈 뒤). 그새 끝난 세션(`ESRCH`)은 끝난 것으로
/// 표시한다.
// A failed Adopt must not acknowledge handover: the old daemon keeps its handles for a retry.
pub fn adopt(reg: &Registry, sessions: Vec<Adopt>) -> io::Result<()> {
    let h = reg.holder().ok_or(io::ErrorKind::NotConnected)?;
    for a in sessions {
        let resolved = reg.session_size(a.id);
        let size = resolved.or(a.reported_size);
        #[cfg(windows)]
        let r = h.adopt(a.id, a.pid, size, &a.master);
        #[cfg(unix)]
        let r = {
            let _ = size;
            h.request_with(
                |req| ToHolder::Adopt {
                    req,
                    id: a.id,
                    pid: a.pid,
                    size: None,
                },
                &[a.master.as_fd()],
            )
        };
        match r? {
            (FromHolder::Done { .. }, _) => {
                #[cfg(windows)]
                if a.reported_size != resolved
                    && let Some(sz) = resolved
                    && h.version() >= 4
                {
                    h.request(|req| ToHolder::Resize {
                        req,
                        id: a.id,
                        size: sz,
                    })
                    .ok();
                }
            }
            (FromHolder::Failed { errno, .. }, _) if errno == libc::ESRCH => {
                reg.on_exited(a.id, STATUS_UNKNOWN);
            }
            (FromHolder::Failed { errno, .. }, _) => {
                return Err(io::Error::from_raw_os_error(errno));
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    Ok(())
}
