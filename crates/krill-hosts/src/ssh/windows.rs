//! Windows SSH: 로컬 `AF_UNIX` 연결마다 `ssh -T -W <원격.sock>` 자식의 stdio에 잇는다.
//!
//! Windows ssh.exe는 Unix 소켓 `-L`을 지원하지 않는다. `Stdio::piped()`·`std::io::pipe()`도
//! 멈추므로 양쪽 끝이 overlapped인 named pipe를 안전 API로 만든다(OWE-915 VM 실측).
//! 인증·생존 확인용 keepalive 1개와 연결당 ssh 1개를 사용한다. 로컬 TCP 포트는 열지 않는다.
//! 자세한 결과·제약: `docs/research/windows-spike-OWE-915.md`.

use super::SshOptions;
use krill_proto::os::net::{UnixListener, UnixStream};
use std::ffi::OsStr;
use std::io::{self, Read as _, Write as _};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) mod stdio;
use stdio::{Cancel, ChildGuard, Pipe, Process};

const READY: &[u8] = b"__KRILL_SSH_READY__";
const POLL: Duration = Duration::from_millis(50);
const READ_POLL: Duration = Duration::from_millis(250);
const MAX_CONNECTIONS: usize = 128;

pub struct Tunnel {
    child: ChildGuard,
    _stdin: Pipe,
    cancel_io: Cancel,
    socket: PathBuf,
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tunnel")
            .field("child", &self.child)
            .field("socket", &self.socket)
            .field("stopped", &self.stopped)
            .field("cancel_triggered", &self.cancel_io.is_triggered())
            .finish_non_exhaustive()
    }
}

fn read_exact_cancellable(pipe: &mut Pipe, mut buf: &mut [u8], cancel: &Cancel) -> io::Result<()> {
    while !buf.is_empty() {
        match pipe.read_cancellable(buf, READ_POLL, cancel) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(n) => {
                buf = buf.get_mut(n..).unwrap_or(&mut []);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                if cancel.is_triggered() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
impl Tunnel {
    pub fn start_at_with_program(
        opts: &SshOptions,
        local: PathBuf,
        remote: &Path,
        ssh_bin: &OsStr,
    ) -> io::Result<Self> {
        opts.validate()?;
        if !remote.to_str().is_some_and(super::valid_remote_socket) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid remote socket",
            ));
        }
        if let Some(dir) = local.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // 인스턴스 전용 경로. 기존 소켓을 다른 터널이 쓰고 있을 수 있어 덮어쓰지 않는다.
        let listener = UnixListener::bind(&local)?;
        let result = Self::start_bound(opts, local.clone(), remote, ssh_bin, listener);
        if result.is_err() {
            std::fs::remove_file(local).ok();
        }
        result
    }

    fn start_bound(
        opts: &SshOptions,
        socket: PathBuf,
        remote: &Path,
        ssh_bin: &OsStr,
        listener: UnixListener,
    ) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let args = keepalive_args(opts);
        let Process {
            mut child,
            stdin,
            mut stdout,
            mut stderr,
        } = stdio::spawn(ssh_bin, &args)?;
        let cancel_io = Cancel::default();
        let cancel_ready = cancel_io.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("ssh-ready".into())
            .spawn(move || {
                let mut marker = [0; READY.len()];
                let result = read_exact_cancellable(&mut stdout, &mut marker, &cancel_ready)
                    .and_then(|()| {
                        if marker == READY {
                            Ok(())
                        } else {
                            Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "invalid ssh readiness marker",
                            ))
                        }
                    });
                tx.send(result).ok();
                if cancel_ready.is_triggered() {
                    return;
                }
                let mut sink_buf = [0_u8; 4096];
                loop {
                    match stdout.read_cancellable(&mut sink_buf, READ_POLL, &cancel_ready) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                            ) =>
                        {
                            if cancel_ready.is_triggered() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })?;
        let stderr_tail = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stderr_sink = Arc::clone(&stderr_tail);
        let cancel_stderr = cancel_io.clone();
        let stderr_reader = thread::Builder::new()
            .name("ssh-keepalive-stderr".into())
            .spawn(move || {
                const CAP: usize = 16 * 1024;
                let mut buf = [0u8; 4096];
                loop {
                    match stderr.read_cancellable(&mut buf, READ_POLL, &cancel_stderr) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut collected) = stderr_sink.lock()
                                && collected.len() < CAP
                            {
                                let room = CAP - collected.len();
                                if let Some(slice) = buf.get(..n.min(room)) {
                                    collected.extend_from_slice(slice);
                                }
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                            ) =>
                        {
                            if cancel_stderr.is_triggered() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })?;
        let ready = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|e| io::Error::new(io::ErrorKind::TimedOut, e))
            .and_then(|result| result);
        if let Err(error) = ready {
            // Unix 터널처럼 ssh가 끝나고 stderr를 다 읽은 뒤에 메시지를 만든다. 먼저 읽으면
            // `Permission denied`를 놓쳐 인증 실패 백오프가 걸리지 않는다.
            drop(stdin);
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while matches!(child.0.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            child.stop();
            let drain_deadline = std::time::Instant::now() + Duration::from_millis(100);
            while !stderr_reader.is_finished() && std::time::Instant::now() < drain_deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cancel_io.trigger();
            stderr_reader.join().ok();
            let detail = stderr_tail
                .lock()
                .ok()
                .map(|raw| String::from_utf8_lossy(&raw).trim().to_owned())
                .filter(|s| !s.is_empty());
            let message = match detail {
                Some(detail) => format!("ssh forwarding to {} failed: {detail}", opts.destination),
                None => format!("ssh forwarding to {} failed: {error}", opts.destination),
            };
            return Err(io::Error::new(error.kind(), message));
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        let opts = opts.clone();
        let remote = remote.to_owned();
        let program = ssh_bin.to_owned();
        let worker = thread::Builder::new()
            .name("ssh-accept".into())
            .spawn(move || accept(&listener, &opts, &remote, &program, &stop))?;
        Ok(Self {
            child,
            _stdin: stdin,
            cancel_io,
            socket,
            stopped,
            worker: Some(worker),
        })
    }
    pub fn socket(&self) -> &Path {
        &self.socket
    }
    pub fn pid(&self) -> u32 {
        self.child.0.id()
    }
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.0.try_wait(), Ok(None))
            && !self.stopped.load(Ordering::Acquire)
            && self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }
    /// Windows 클라이언트는 원격 중계(`RemoteEndpoint::Bridge`)를 아직 열지 않으므로 항상 `None`.
    #[expect(clippy::unused_self, reason = "Unix Tunnel과 같은 모양의 API")]
    pub fn remote_os(&self) -> Option<&str> {
        None
    }
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel_io.trigger();
        self.child.stop();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
        std::fs::remove_file(&self.socket).ok();
    }
}

fn accept(
    listener: &UnixListener,
    opts: &SshOptions,
    remote: &Path,
    program: &OsStr,
    stopped: &Arc<AtomicBool>,
) {
    let mut workers = Vec::<JoinHandle<()>>::new();
    while !stopped.load(Ordering::Acquire) {
        workers.retain(|worker| !worker.is_finished());
        match listener.accept() {
            Ok((socket, _)) if workers.len() < MAX_CONNECTIONS => {
                let opts = opts.clone();
                let remote = remote.to_owned();
                let program = program.to_owned();
                let stopped = Arc::clone(stopped);
                if let Ok(worker) =
                    thread::Builder::new()
                        .name("ssh-forward".into())
                        .spawn(move || {
                            bridge(socket, &opts, &remote, &program, &stopped).ok();
                        })
                {
                    workers.push(worker);
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(_) => break,
        }
    }
    stopped.store(true, Ordering::Release);
    for worker in workers {
        worker.join().ok();
    }
}

fn keepalive_args(opts: &SshOptions) -> Vec<String> {
    let mut args = opts.common_args(10);
    args.extend([
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPath=none".to_owned(),
        "-T".to_owned(),
        opts.destination.clone(),
        "printf __KRILL_SSH_READY__; cat >/dev/null".to_owned(),
    ]);
    args
}

fn bridge_args(opts: &SshOptions, remote: &Path) -> Vec<String> {
    let mut args = opts.common_args(10);
    args.extend([
        "-o".into(),
        "ControlMaster=no".into(),
        "-o".into(),
        "ControlPath=none".into(),
        "-T".into(),
        "-W".into(),
        remote.to_string_lossy().into_owned(),
        opts.destination.clone(),
    ]);
    args
}

fn prepare_accepted_socket(socket: &UnixStream) -> io::Result<UnixStream> {
    // Winsock2 accept() inherits FIONBIO from the non-blocking listener.
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(READ_POLL))?;
    socket.set_write_timeout(Some(READ_POLL))?;
    socket.try_clone()
}

fn bridge(
    mut socket: UnixStream,
    opts: &SshOptions,
    remote: &Path,
    program: &OsStr,
    stopped: &AtomicBool,
) -> io::Result<()> {
    let mut back = prepare_accepted_socket(&socket)?;
    let socket_cancel = socket.try_clone()?;
    let args = bridge_args(opts, remote);
    let Process {
        mut child,
        mut stdin,
        mut stdout,
        mut stderr,
    } = stdio::spawn(program, &args)?;
    let cancel_io = Cancel::default();
    let finished = AtomicBool::new(false);
    let child_exited = AtomicBool::new(false);
    thread::scope(|scope| {
        let cancel_local = cancel_io.clone();
        let cancel_remote = cancel_io.clone();
        let cancel_stderr = cancel_io.clone();
        let finished_ref = &finished;
        let child_exited_ref = &child_exited;
        let from_local = scope.spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            'pump: while !finished_ref.load(Ordering::Acquire) && !stopped.load(Ordering::Acquire) {
                let n = match socket.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        if child_exited_ref.load(Ordering::Acquire) {
                            break;
                        }
                        continue;
                    }
                    Err(_) => break,
                };
                let mut offset = 0;
                while offset < n {
                    if finished_ref.load(Ordering::Acquire)
                        || stopped.load(Ordering::Acquire)
                        || child_exited_ref.load(Ordering::Acquire)
                    {
                        break 'pump;
                    }
                    match stdin.write_cancellable(
                        buffer.get(offset..n).unwrap_or_default(),
                        READ_POLL,
                        &cancel_local,
                    ) {
                        Ok(0) => break 'pump,
                        Ok(written) => offset += written,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(_) => break 'pump,
                    }
                }
            }
            drop(stdin);
        });
        let from_remote = scope.spawn(move || {
            let mut buffer = vec![0; 64 * 1024];
            'pump: while !stopped.load(Ordering::Acquire) {
                let n = match stdout.read_cancellable(&mut buffer, READ_POLL, &cancel_remote) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        if stopped.load(Ordering::Acquire)
                            || child_exited_ref.load(Ordering::Acquire)
                        {
                            break;
                        }
                        continue;
                    }
                    Err(_) => break,
                };
                let mut offset = 0;
                while offset < n {
                    if stopped.load(Ordering::Acquire) {
                        break 'pump;
                    }
                    match back.write(buffer.get(offset..n).unwrap_or_default()) {
                        Ok(0) => break 'pump,
                        Ok(written) => offset += written,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(_) => break 'pump,
                    }
                }
            }
            back.shutdown(Shutdown::Write).ok();
            finished_ref.store(true, Ordering::Release);
        });
        let errors = scope.spawn(move || {
            let mut chunk = [0_u8; 4096];
            while !stopped.load(Ordering::Acquire) {
                match stderr.read_cancellable(&mut chunk, READ_POLL, &cancel_stderr) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        if stopped.load(Ordering::Acquire)
                            || child_exited_ref.load(Ordering::Acquire)
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        while !stopped.load(Ordering::Acquire) && !finished.load(Ordering::Acquire) {
            if !matches!(child.0.try_wait(), Ok(None)) {
                break;
            }
            thread::sleep(POLL);
        }
        child.stop();
        child_exited.store(true, Ordering::Release);
        if stopped.load(Ordering::Acquire) {
            cancel_io.trigger();
            socket_cancel.shutdown(Shutdown::Both).ok();
        }
        while !from_remote.is_finished() {
            if stopped.load(Ordering::Acquire) {
                cancel_io.trigger();
                socket_cancel.shutdown(Shutdown::Both).ok();
                break;
            }
            thread::sleep(POLL);
        }
        finished.store(true, Ordering::Release);
        cancel_io.trigger();
        socket_cancel.shutdown(Shutdown::Both).ok();
        from_local.join().ok();
        from_remote.join().ok();
        errors.join().ok();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::screen::Msg as _;
    use krill_proto::{daemon, ipc, screen};

    #[test]
    fn keepalive_and_bridge_args_disable_control_master() {
        let mut opts = SshOptions::new("owen@mac-studio.local");
        opts.port = Some(2222);
        for args in [
            keepalive_args(&opts),
            bridge_args(&opts, Path::new("/tmp/krilld.sock")),
        ] {
            let pairs: Vec<_> = args.windows(2).collect();
            assert!(
                pairs.contains(&["-o".to_owned(), "ControlMaster=no".to_owned()].as_slice()),
                "missing ControlMaster=no in {args:?}"
            );
            assert!(
                pairs.contains(&["-o".to_owned(), "ControlPath=none".to_owned()].as_slice()),
                "missing ControlPath=none in {args:?}"
            );
        }
    }

    #[test]
    fn missing_ssh_removes_only_new_forward_socket() {
        let path = std::env::temp_dir().join(format!("kh915-{}.sock", std::process::id()));
        let result = Tunnel::start_at_with_program(
            &SshOptions::new("owner@test"),
            path.clone(),
            Path::new("/remote.sock"),
            OsStr::new("Z:\\no-such-ssh.exe"),
        );
        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn accepted_socket_from_nonblocking_listener_becomes_blocking_with_timeout() {
        let path = std::env::temp_dir().join(format!("kh915-nb-{}.sock", std::process::id()));
        std::fs::remove_file(&path).ok();
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = UnixStream::connect(&path).unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        let _back = prepare_accepted_socket(&accepted).unwrap();
        let started = std::time::Instant::now();
        let mut buf = [0u8; 16];
        let err = accepted.read(&mut buf).unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ),
            "unexpected read error: {err:?}"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "accepted socket remained non-blocking: elapsed {:?}",
            started.elapsed()
        );
        drop((accepted, client, listener));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn cancellable_keepalive_readers_abort_while_inherited_handles_remain_open() {
        let Process {
            mut child,
            stdin,
            mut stdout,
            mut stderr,
        } = stdio::spawn(
            OsStr::new("cmd.exe"),
            &["/d".into(), "/c".into(), "more".into()],
        )
        .unwrap();
        let cancel = Cancel::default();
        let cancel_out = cancel.clone();
        let out_thread = thread::spawn(move || {
            let mut marker = [0_u8; READY.len()];
            read_exact_cancellable(&mut stdout, &mut marker, &cancel_out)
        });
        let cancel_err = cancel.clone();
        let err_thread = thread::spawn(move || {
            let mut buf = [0_u8; 64];
            stderr.read_cancellable(&mut buf, READ_POLL, &cancel_err)
        });
        thread::sleep(Duration::from_millis(30));
        let started = std::time::Instant::now();
        cancel.trigger();
        assert_eq!(
            out_thread.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            err_thread.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(stdin);
        child.stop();
    }

    // 외부 네트워크를 쓰는 실측은 명시 실행한다. 일반 테스트는 네트워크에 접속하지 않는다.
    #[test]
    #[ignore = "requires OWE-915 dedicated POSIX sshd and remote test session"]
    fn real_ssh_home_query_and_remote_session_attach() {
        let mut opts = SshOptions::new(std::env::var("KRILL_SSH_E2E_DEST").unwrap());
        opts.port = Some(
            std::env::var("KRILL_SSH_E2E_PORT")
                .unwrap()
                .parse()
                .unwrap(),
        );
        opts.identity_file = Some(std::env::var("KRILL_SSH_E2E_KEY").unwrap());
        let program = std::env::var_os("KRILL_SSH_E2E_PROGRAM").unwrap_or_else(|| "ssh.exe".into());
        let home = super::super::query_remote_home_with_program(&opts, &program).unwrap();
        assert!(home.starts_with('/'));
        let remote = PathBuf::from(std::env::var("KRILL_SSH_E2E_SOCKET").unwrap());
        let session = krill_proto::SessionId(
            std::env::var("KRILL_SSH_E2E_SESSION")
                .unwrap()
                .parse()
                .unwrap(),
        );
        let local = std::env::temp_dir().join(format!("kh915-e2e-{}.sock", std::process::id()));
        let mut tunnel =
            Tunnel::start_at_with_program(&opts, local.clone(), &remote, &program).unwrap();
        assert!(tunnel.is_alive());
        let hello = daemon::client_hello(ipc::ClientRole::Cli, "OWE-915");
        let mut connection =
            super::super::dial_tunnel(tunnel.socket(), &hello, Duration::from_secs(15)).unwrap();
        assert!(!connection.launched);
        connection
            .stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        connection
            .stream
            .write_all(
                &screen::Attach {
                    session,
                    stream: screen::Stream::Raw {
                        from: screen::Seq(0),
                    },
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        let mut attached = false;
        let mut bytes = Vec::new();
        while !bytes
            .windows(b"OWE915_READY".len())
            .any(|b| b == b"OWE915_READY")
        {
            let (kind, body) = ipc::read_frame(&mut connection.stream).unwrap().unwrap();
            if kind == screen::kind::ATTACHED {
                attached = true;
            }
            if kind == screen::kind::OUTPUT {
                bytes.extend_from_slice(screen::decode_output(kind, &body).unwrap().1);
            }
        }
        assert!(attached);
        drop(connection);
        drop(tunnel);
        assert!(!local.exists());
    }
}
