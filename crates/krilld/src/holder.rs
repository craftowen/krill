//! holder 링크(OWE-486). holder가 krilld를 띄울 때 만든 socketpair가 krilld의 stdin이다. 프로토콜은
//! [`krill_proto::holder`], 전송로는 holder와 같은 [`krill_holder::link`].
//!
//! - 기동: holder가 먼저 `Hello` → 보관 중인 세션마다 `Session`(+master fd) → (`Listener`) → `Ready`를 보낸다.
//!   [`Holder::connect`]가 `Ready`까지 받는다. krilld가 `kill -9`로 죽었다 다시 떠도 세션은 여기로 돌아온다.
//! - listen 소켓: 새로 게시한 krilld가 [`Holder::hold_listener`]로 holder에 맡기고, 다시 뜬 krilld는 `Listener`로
//!   돌려받아 이어 쓴다(OWE-491). holder가 살아 있는 동안 소켓이 죽지 않아 클라이언트가 holder를 하나 더 띄우지 않는다.
//! - 요청은 아무 스레드에서나 [`Holder::request`]로 보내고 같은 `req`의 답을 기다린다. 답과 `Exited`는
//!   [`Holder::run`]을 도는 리더 스레드 하나가 받아 나눠 준다.
//! - 링크가 끊기면(holder 크래시) 기다리던 요청과 새 요청은 모두 `NotConnected`다. krilld는 끝나지 않고 들고 있는
//!   세션을 계속 서빙한다(비공개 MK-018 스파이크 기록 '재결합 절차' 2). 그 뒤의 고아 운영과 재결합은 [`crate::rejoin`].

use std::collections::HashMap;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub use krill_holder::link;
use krill_proto::SessionId;
use krill_proto::holder::{Error as WireError, FromHolder, ToHolder, WinSize};

use self::link::{Link, Packet};
use crate::os::{BorrowedFd, OwnedFd};
use crate::session::lock;

/// 세션 전송 핸들: Unix master fd 또는 Windows `ConPTY` 핸들 묶음.
#[cfg(unix)]
pub type Master = OwnedFd;
#[cfg(windows)]
pub type Master = link::Pty;

/// holder가 다시 넘겨준 세션(krilld 재기동).
#[derive(Debug)]
pub struct Kept {
    pub id: SessionId,
    pub pid: u32,
    /// 이미 끝났으면 `waitpid` 원시 상태.
    pub status: Option<i32>,
    pub size: Option<WinSize>,
    pub master: Master,
}

/// 답(`Spawned`면 master fd가 붙는다).
pub type Answer = (FromHolder, Option<Master>);

/// 답을 기다리는 요청들. `None`이면 링크가 끊겼다.
type Pending = Option<HashMap<u32, Sender<Answer>>>;

const READER_NOT_STARTED: u8 = 0;
const READER_RUNNING: u8 = 1;
const READER_STOPPED: u8 = 2;

/// Maximum wait for [`Holder::run`] to enter its reader loop if a request races with daemon
/// startup. Prevents an infinite deadlock if a caller sends a request before the reader thread
/// has been spawned.
const READER_READY_TIMEOUT: Duration = Duration::from_secs(2);

/// krilld 쪽 holder 링크. 보내기는 여러 스레드가 나눠 쓰고 받기는 [`Holder::run`] 하나가 한다.
#[derive(Debug)]
pub struct Holder {
    version: AtomicU16,
    #[cfg(windows)]
    pid: AtomicU32,
    /// 받는 쪽과 같은 소켓의 사본. 프레임 하나를 한 번에 보내도록 잠근다.
    out: Mutex<Link>,
    pending: Mutex<Pending>,
    next: AtomicU32,
    reader_state: AtomicU8,
    reader_gate: (Mutex<u8>, Condvar),
}

impl Holder {
    /// holder 링크 `sock`에서 `Ready`까지 받는다. 돌려준 [`Link`]는 리더 스레드의 [`Holder::run`]에 넘긴다.
    ///
    /// # Errors
    /// `Ready` 전에 링크가 끊기거나 `Hello`가 없으면 오류.
    ///
    /// 마지막 값은 holder가 맡아 둔 listen 소켓(앞선 krilld가 [`Holder::hold_listener`]로 맡긴 것)이다.
    #[cfg(unix)]
    pub fn connect(sock: OwnedFd) -> io::Result<(Self, Link, Vec<Kept>, Option<OwnedFd>)> {
        let out = Link::new(sock.try_clone()?);
        let mut link = Link::new(sock);
        let (version, kept, listener) = receive(&mut link)?;
        let holder = Self {
            version: AtomicU16::new(version),
            out: Mutex::new(out),
            pending: Mutex::new(Some(HashMap::new())),
            next: AtomicU32::new(1),
            reader_state: AtomicU8::new(READER_NOT_STARTED),
            reader_gate: (Mutex::new(READER_NOT_STARTED), Condvar::new()),
        };
        Ok((holder, link, kept, listener))
    }

    /// Windows: holder가 명시적으로 상속한 익명 파이프 두 개로 연결한다.
    #[cfg(windows)]
    pub fn connect_inherited() -> io::Result<(Self, Link, Vec<Kept>, Option<OwnedFd>)> {
        let mut link = Link::inherited()?;
        let out = link.try_clone()?;
        let (version, kept, listener) = receive(&mut link)?;
        Ok((
            Self {
                version: AtomicU16::new(version),
                pid: AtomicU32::new(link.peer_pid.ok_or(io::ErrorKind::InvalidData)?),
                out: Mutex::new(out),
                pending: Mutex::new(Some(HashMap::new())),
                next: AtomicU32::new(1),
                reader_state: AtomicU8::new(READER_NOT_STARTED),
                reader_gate: (Mutex::new(READER_NOT_STARTED), Condvar::new()),
            },
            link,
            kept,
            listener,
        ))
    }

    /// Windows에서는 소켓이 아닌 상속 파이프로만 연결한다.
    #[cfg(windows)]
    pub fn connect(_sock: OwnedFd) -> io::Result<(Self, Link, Vec<Kept>, Option<OwnedFd>)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// holder의 프로토콜 버전(`Hello.version`). v3 미만이면 `Terminate`가 없다.
    pub fn version(&self) -> u16 {
        self.version.load(Ordering::Acquire)
    }

    /// An orphan daemon must not claim scheduled work for a disconnected holder.
    pub(crate) fn is_connected(&self) -> bool {
        if lock(&self.pending).is_none() {
            return false;
        }
        #[cfg(unix)]
        {
            use rustix::event::{PollFd, PollFlags, Timespec, poll};
            use rustix::io::Errno;
            use std::os::fd::AsFd as _;
            let out = lock(&self.out);
            let mut fds = [PollFd::from_borrowed_fd(out.as_fd(), PollFlags::HUP)];
            loop {
                match poll(
                    &mut fds,
                    Some(&Timespec {
                        tv_sec: 0,
                        tv_nsec: 0,
                    }),
                ) {
                    Ok(_) => return fds.first().is_none_or(|fd| fd.revents().is_empty()),
                    Err(Errno::INTR) => {}
                    Err(_) => return false,
                }
            }
        }
        #[cfg(windows)]
        true
    }

    /// `make(req)`를 보내고 같은 `req`의 답을 기다린다. holder는 요청마다 바로 답한다.
    ///
    /// # Errors
    /// 링크가 끊겼으면 `NotConnected`.
    pub fn request(&self, make: impl FnOnce(u32) -> ToHolder) -> io::Result<Answer> {
        self.request_with(make, &[])
    }

    fn set_reader_state(&self, next: u8) {
        let mut state = lock(&self.reader_gate.0);
        *state = next;
        self.reader_state.store(next, Ordering::Release);
        self.reader_gate.1.notify_all();
    }

    /// Waits up to `timeout` for [`Holder::run`] to begin reading replies.
    ///
    /// Fast-paths via a single atomic load once the reader loop is active. If no reader thread
    /// ever starts within `timeout`, fails with `NotConnected` instead of deadlocking forever.
    ///
    /// # Errors
    /// Returns `NotConnected` if the reader thread stops or has not started within `timeout`.
    pub fn wait_reader_ready(&self, timeout: Duration) -> io::Result<()> {
        match self.reader_state.load(Ordering::Acquire) {
            READER_RUNNING => return Ok(()),
            READER_STOPPED => return Err(io::ErrorKind::NotConnected.into()),
            _ => {}
        }
        let deadline = Instant::now().checked_add(timeout);
        let mut state = lock(&self.reader_gate.0);
        loop {
            match *state {
                READER_RUNNING => return Ok(()),
                READER_STOPPED => return Err(io::ErrorKind::NotConnected.into()),
                _ => {}
            }
            let remaining = deadline.map_or(Duration::ZERO, |d| {
                d.saturating_duration_since(Instant::now())
            });
            if remaining.is_zero() {
                tracing::error!(
                    wait_ms = timeout.as_millis(),
                    "holder request aborted: holder reader thread not started"
                );
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "holder reader thread not started",
                ));
            }
            let (guard, result) = self
                .reader_gate
                .1
                .wait_timeout(state, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = guard;
            if result.timed_out() && *state == READER_NOT_STARTED {
                tracing::error!(
                    wait_ms = timeout.as_millis(),
                    "holder request aborted: holder reader thread not started"
                );
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "holder reader thread not started",
                ));
            }
        }
    }

    /// [`Holder::request`]와 같고 요청에 `fds`를 붙인다(`Adopt`의 master).
    ///
    /// # Errors
    /// 링크가 끊겼거나 리더 스레드가 시작되지 않았으면 `NotConnected`.
    pub fn request_with(
        &self,
        make: impl FnOnce(u32) -> ToHolder,
        fds: &[BorrowedFd<'_>],
    ) -> io::Result<Answer> {
        self.wait_reader_ready(READER_READY_TIMEOUT)?;
        let (req, rx) = self.register()?;
        if let Err(e) = self.send(&make(req), fds) {
            self.unregister(req);
            return Err(e);
        }
        rx.recv().map_err(|_| io::ErrorKind::NotConnected.into())
    }

    /// `UpgradeHolder{path}`(exec 핸드오프, MK-062). holder 계약대로 답이 올 때까지 다른 스레드가 아무것도 보내지
    /// 못하게 송신 잠금을 쥔 채 기다린다. 답은 새 holder 이미지가 보낸다.
    ///
    /// # Errors
    /// 링크가 끊겼거나 리더 스레드가 시작되지 않았으면 `NotConnected`.
    pub fn upgrade_holder(&self, path: Vec<u8>) -> io::Result<Answer> {
        self.wait_reader_ready(READER_READY_TIMEOUT)?;
        let out = lock(&self.out);
        let (req, rx) = self.register()?;
        let sent = ToHolder::UpgradeHolder { req, path }
            .encode()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
            .and_then(|frame| out.send(&frame, &[]));
        if let Err(e) = sent {
            self.unregister(req);
            return Err(e);
        }
        rx.recv().map_err(|_| io::ErrorKind::NotConnected.into())
    }

    fn register(&self) -> io::Result<(u32, mpsc::Receiver<Answer>)> {
        let req = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&self.pending)
            .as_mut()
            .ok_or(io::ErrorKind::NotConnected)?
            .insert(req, tx);
        Ok((req, rx))
    }

    fn unregister(&self, req: u32) {
        if let Some(p) = lock(&self.pending).as_mut() {
            p.remove(&req);
        }
    }

    /// 답을 기다리지 않고 보낸다(리더 스레드 안에서는 [`Holder::request`]를 쓰면 스스로를 기다린다). 답은 버려진다.
    pub fn notify(&self, make: impl FnOnce(u32) -> ToHolder) -> io::Result<()> {
        self.send(&make(self.next.fetch_add(1, Ordering::Relaxed)), &[])
    }

    /// listen 소켓을 holder에 맡긴다(`HoldListener`, 답은 버린다). 클라이언트를 받기 전에 보내야 세션을 가진
    /// holder는 늘 소켓도 쥐고 있다.
    pub fn hold_listener(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        let req = self.next.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        return self.send(
            &ToHolder::HoldListener {
                req,
                info: link::duplicate_socket(fd, self.pid.load(Ordering::Acquire))?,
            },
            &[],
        );
        #[cfg(unix)]
        self.send(
            &ToHolder::HoldListener {
                req,
                info: Vec::new(),
            },
            &[fd],
        )
    }

    fn send(&self, m: &ToHolder, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
        let frame = m
            .encode()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        lock(&self.out).send(&frame, fds)
    }

    #[cfg(windows)]
    pub(crate) fn adopt(
        &self,
        id: SessionId,
        pid: u32,
        size: Option<WinSize>,
        master: &Master,
    ) -> io::Result<Answer> {
        use std::os::windows::io::AsHandle as _;
        self.wait_reader_ready(READER_READY_TIMEOUT)?;
        let (req, rx) = self.register()?;
        let sent = (|| {
            let target = link::duplicate_target(self.pid.load(Ordering::Acquire))?;
            let remote = link::Remote::duplicate(target.as_handle(), &master.handles())?;
            let frame = remote.request(&ToHolder::Adopt { req, id, pid, size })?;
            lock(&self.out).send(&frame, &[])?;
            remote.commit();
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = sent {
            self.unregister(req);
            return Err(error);
        }
        rx.recv().map_err(|_| io::ErrorKind::NotConnected.into())
    }

    /// 리더: 답을 기다리는 요청에 나눠 주고 `Exited` 처리는 별도 큐로 넘긴다. 그 큐의 `Release` 송신이
    /// exec 핸드오프의 송신 잠금을 기다려도 리더는 `Done`을 받아 잠금을 풀 수 있다. 링크가 끊기면 기다리던
    /// 요청을 모두 `NotConnected`로 끝낸 뒤 종료 이벤트 큐를 비운다. holder가 닫은 것이 아니면 소켓을 닫아
    /// 살아 있는 holder가 바로 krilld를 다시 띄우게 한다. 고아 선언 여부는 호출자가 holder 생존으로 정한다
    /// ([`crate::rejoin::link_lost`], A-01).
    pub fn run(&self, mut link: Link, mut exited: impl FnMut(SessionId, i32) + Send) {
        self.set_reader_state(READER_RUNNING);
        let mut closed = false;
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let worker = std::thread::Builder::new()
                .name("holder-events".to_owned())
                .spawn_scoped(scope, move || {
                    for (id, status) in rx {
                        // 한 세션의 종료 처리가 panic해도 워커는 살아남는다. 워커가 죽으면
                        // 이후 `Exited`가 버려져 closing 세션이 Release되지 않는다(K-06).
                        if panic::catch_unwind(AssertUnwindSafe(|| exited(id, status))).is_err() {
                            tracing::warn!(session = id.0, "holder exited handler panicked");
                        }
                    }
                });
            if worker.is_ok() {
                // `decode`·송신 panic에도 `pending` 정리가 실행되게 격리한다.
                // 정리 없이 죽으면 holder 요청이 영원히 걸린다(K-06).
                if panic::catch_unwind(AssertUnwindSafe(|| {
                    closed = self.read(&mut link, |id, status| {
                        tx.send((id, status)).ok();
                    });
                }))
                .is_err()
                {
                    tracing::warn!("holder link reader panicked; treating link as down");
                }
            }
            if !closed {
                tracing::warn!("holder link broken");
                // `out`이 같은 소켓을 쥐고 있어 닫지 않으면 holder는 끊김을 모른다.
                #[cfg(unix)]
                rustix::net::shutdown(&link, rustix::net::Shutdown::Both).ok();
            }
            *lock(&self.pending) = None;
            self.set_reader_state(READER_STOPPED);
            drop(tx);
        });
    }

    /// holder가 링크를 닫았으면(EOF) `true`. 수신 오류·프로토콜 위반이면 `false`: holder는 살아 있을 수 있다.
    fn read(&self, link: &mut Link, mut exited: impl FnMut(SessionId, i32)) -> bool {
        loop {
            let p = match link.recv() {
                Ok(Some(p)) => p,
                Ok(None) => {
                    tracing::info!("holder link closed");
                    return true;
                }
                Err(e) => {
                    tracing::warn!(kind = ?e.kind(), errno = e.raw_os_error(), "holder link receive failed");
                    return false;
                }
            };
            // 프로토콜 위반: 끊긴 것으로 본다
            let m = match decode(p) {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!(kind = ?e.kind(), errno = e.raw_os_error(), "holder link frame undecodable");
                    return false;
                }
            };
            match m {
                Some((
                    FromHolder::Hello {
                        version,
                        #[cfg(windows)]
                        holder_pid,
                        ..
                    },
                    _,
                )) => {
                    self.version.store(version, Ordering::Release);
                    #[cfg(windows)]
                    {
                        self.pid.store(holder_pid, Ordering::Release);
                        link.peer_pid = Some(holder_pid);
                    }
                }
                Some((FromHolder::Exited { id, status }, _)) => exited(id, status),
                Some((
                    m @ (FromHolder::Spawned { req, .. }
                    | FromHolder::Done { req }
                    | FromHolder::Failed { req, .. }),
                    fd,
                )) => {
                    let tx = lock(&self.pending).as_mut().and_then(|p| p.remove(&req));
                    if let Some(tx) = tx {
                        tx.send((m, fd)).ok();
                    }
                }
                _ => {}
            }
        }
    }
}

/// `Hello` → `Session`(+master)… → (`Listener`) → `Ready`를 받아 `Hello.version`, 세션 목록, 맡긴 listen 소켓을
/// 돌려준다. holder 기동 순서와 같고, krilld 간 인계([`crate::rejoin`])도 같은 순서로 보낸다(`Listener` 없이).
///
/// # Errors
/// `Ready` 전에 링크가 끊기거나 `Hello`가 없으면 오류.
pub(crate) fn receive(link: &mut Link) -> io::Result<(u16, Vec<Kept>, Option<OwnedFd>)> {
    let mut version = None;
    let mut kept = Vec::new();
    let mut listener = None;
    loop {
        let p = link.recv()?.ok_or(io::ErrorKind::UnexpectedEof)?;
        #[cfg(windows)]
        match FromHolder::decode(p.frame()) {
            Ok(FromHolder::Hello { holder_pid, .. }) => link.peer_pid = Some(holder_pid),
            Ok(FromHolder::Listener { info }) => {
                listener = Some(link::restore_socket(&info)?);
                continue;
            }
            _ => {}
        }
        match decode(p)? {
            Some((FromHolder::Hello { version: v, .. }, _)) => version = Some(v),
            Some((
                FromHolder::Session {
                    id,
                    pid,
                    status,
                    size,
                },
                Some(master),
            )) => {
                kept.push(Kept {
                    id,
                    pid,
                    status,
                    size: size.filter(|s| s.cols > 0 && s.rows > 0),
                    master,
                });
            }
            #[cfg(unix)]
            Some((FromHolder::Listener { .. }, fd)) => listener = fd,
            #[cfg(windows)]
            Some((FromHolder::Listener { .. }, _)) => {}
            Some((FromHolder::Ready, _)) => break,
            _ => {}
        }
    }
    Ok((version.ok_or(io::ErrorKind::InvalidData)?, kept, listener))
}

/// 모르는 kind(새 holder)는 붙은 fd를 닫고 `None`. 그 밖의 디코드 실패는 오류.
pub(crate) fn decode(mut p: Packet) -> io::Result<Option<Answer>> {
    match FromHolder::decode(p.frame()) {
        Ok(m) => {
            #[cfg(unix)]
            let master = p.fds.pop();
            #[cfg(windows)]
            let master = if p.fds.is_empty() {
                None
            } else {
                Some(Master::from_handles(std::mem::take(&mut p.fds))?)
            };
            Ok(Some((m, master)))
        }
        Err(WireError::UnknownKind(_)) => Ok(None),
        Err(e) => Err(io::Error::new(io::ErrorKind::InvalidData, e)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    fn connected_pair() -> io::Result<(Holder, Link, Link)> {
        let (holder_end, daemon_end) = UnixStream::pair()?;
        let holder_link = Link::new(OwnedFd::from(holder_end));
        for msg in [
            FromHolder::Hello {
                version: krill_proto::holder::VERSION,
                holder_pid: std::process::id(),
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            let encoded = msg
                .encode()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            holder_link.send(&encoded, &[])?;
        }
        let (holder, daemon_link, _, _) = Holder::connect(OwnedFd::from(daemon_end))?;
        Ok((holder, daemon_link, holder_link))
    }

    #[test]
    fn request_without_started_reader_fails_fast_instead_of_deadlocking() {
        let (holder, _daemon_link, _holder_link) = connected_pair().unwrap();
        let started = Instant::now();
        let err = holder
            .wait_reader_ready(Duration::from_millis(40))
            .expect_err("unstarted holder reader must fail instead of hanging");
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "expected bounded wait, took {:?}",
            started.elapsed()
        );

        let err = holder
            .request(|req| ToHolder::Release {
                req,
                id: SessionId(1),
            })
            .expect_err("request without running reader must abort with NotConnected");
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
    }

    #[test]
    fn request_waits_for_concurrent_reader_startup_and_succeeds() {
        use std::sync::Arc;

        let (holder, daemon_link, mut holder_link) = connected_pair().unwrap();
        let holder = Arc::new(holder);

        let responder = std::thread::spawn(move || {
            let pkt = holder_link.recv().unwrap().unwrap();
            let ToHolder::Release { req, id } = ToHolder::decode(pkt.frame()).unwrap() else {
                panic!("expected Release request");
            };
            assert_eq!(id, SessionId(42));
            holder_link
                .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                .unwrap();
            drop(holder_link);
        });

        let reader_holder = Arc::clone(&holder);
        let reader = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            reader_holder.run(daemon_link, |_, _| {});
        });

        let (reply, _) = holder
            .request(|req| ToHolder::Release {
                req,
                id: SessionId(42),
            })
            .expect("request must succeed once reader thread enters Holder::run");
        assert!(matches!(reply, FromHolder::Done { .. }));

        responder.join().unwrap();
        reader.join().unwrap();

        let after_stop = holder
            .request(|req| ToHolder::Release {
                req,
                id: SessionId(43),
            })
            .expect_err("request after reader exits must fail immediately");
        assert_eq!(after_stop.kind(), io::ErrorKind::NotConnected);
    }
}
