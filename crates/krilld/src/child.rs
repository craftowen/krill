//! 자식 파이프·프로세스 그룹 제어. 명령 자식은 PTY 세션과 독립적으로 정리한다.

use std::io;
#[cfg(unix)]
pub(crate) use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
#[cfg(windows)]
pub(crate) use std::os::windows::io::AsHandle as AsFd;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

/// 자식을 새 프로세스 그룹의 리더로 띄운다([`kill_and_reap`]이 그룹째 죽인다). Windows는 Job Object(Phase 3)
/// 전까지 아무것도 하지 않는다.
pub(crate) fn own_group(cmd: &mut Command) -> &mut Command {
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// 유일한 리더가 소유하는 파이프. Windows는 읽을 수 있는 바이트만 읽어 취소·시간 제한을 지킨다.
pub(crate) struct PipeReader<T>(T);

impl<T: AsFd> PipeReader<T> {
    pub(crate) fn new(pipe: T) -> io::Result<Self> {
        #[cfg(unix)]
        nonblocking(&pipe)?;
        #[cfg(windows)]
        crate::sys::pipe_available(pipe.as_handle())?;
        Ok(Self(pipe))
    }
}

impl<T: io::Read + AsFd> io::Read for PipeReader<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(windows)]
        {
            if buf.is_empty() {
                return Ok(0);
            }
            let Some(available) = crate::sys::pipe_available(self.0.as_handle())? else {
                return Ok(0);
            };
            if available == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let count = buf
                .len()
                .min(usize::try_from(available).unwrap_or(usize::MAX));
            let slice = buf.get_mut(..count).ok_or(io::ErrorKind::InvalidInput)?;
            self.0.read(slice)
        }
        #[cfg(unix)]
        self.0.read(buf)
    }
}

#[cfg(unix)]
impl<T: AsFd> AsFd for PipeReader<T> {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(windows)]
impl<T: AsFd> AsFd for PipeReader<T> {
    fn as_handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        self.0.as_handle()
    }
}

/// RAII cleanup includes descendants, even if only the leader has exited.
pub(crate) struct Process {
    child: Child,
    reaped: bool,
    #[cfg(windows)]
    job: crate::sys::CommandJob,
}

impl Process {
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status)
    }

    pub(crate) fn kill_and_reap(&mut self) {
        if self.reaped {
            return;
        }
        #[cfg(windows)]
        self.job.terminate();
        kill_and_reap(&mut self.child);
        self.reaped = true;
    }

    pub(crate) fn terminate_gracefully(&mut self, grace: Duration) {
        #[cfg(windows)]
        self.job.terminate();
        terminate_gracefully(&mut self.child, grace);
        self.reaped = true;
    }

    #[cfg(test)]
    pub(crate) fn is_reaped(&self) -> bool {
        self.reaped
    }
}

impl std::ops::Deref for Process {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}

impl std::ops::DerefMut for Process {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        #[cfg(windows)]
        self.job.terminate();
        kill_and_reap(&mut self.child);
        self.reaped = true;
    }
}

pub(crate) fn spawn(cmd: &mut Command) -> io::Result<Process> {
    #[cfg(windows)]
    let job = {
        use std::os::windows::process::CommandExt as _;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        crate::sys::CommandJob::new()?
    };
    let child = cmd.spawn()?;
    let process = Process {
        child,
        reaped: false,
        #[cfg(windows)]
        job,
    };
    #[cfg(windows)]
    process.job.start(&process.child)?;
    Ok(process)
}

#[cfg(unix)]
pub(crate) fn nonblocking(pipe: &impl AsFd) -> io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(pipe)?;
    rustix::fs::fcntl_setfl(pipe, flags | rustix::fs::OFlags::NONBLOCK)?;
    Ok(())
}

/// 열린 파이프 중 하나가 읽을 거리·EOF를 가질 때까지 최대 `timeout` 기다린다(sleep 폴링 대신 poll(2)).
/// 열린 파이프가 없으면(둘 다 EOF, 자식 종료 대기) 1ms만 쉬어 바쁜 루프를 막는다. poll 오류·EINTR은 바로
/// 돌아가 호출자가 다시 읽고 판단한다.
#[cfg(unix)]
pub(crate) fn wait_readable(pipes: &[Option<&dyn AsFd>], timeout: Duration) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds: Vec<PollFd<'_>> = pipes
        .iter()
        .flatten()
        .map(|pipe| PollFd::from_borrowed_fd(pipe.as_fd(), PollFlags::IN))
        .collect();
    if fds.is_empty() {
        thread::sleep(Duration::from_millis(1));
        return;
    }
    // 변환 실패를 무한 대기(None)로 넘기면 취소 확인이 멈춘다.
    let Ok(limit) = Timespec::try_from(timeout) else {
        thread::sleep(timeout);
        return;
    };
    poll(&mut fds, Some(&limit)).ok();
}

/// Windows 익명 파이프는 poll할 수 없다(Phase 3 리더 스레드 전까지 기존 sleep 폴링).
#[cfg(windows)]
pub(crate) fn wait_readable(_pipes: &[Option<&dyn AsFd>], timeout: Duration) {
    thread::sleep(timeout);
}

pub(crate) fn kill_and_reap(child: &mut Child) {
    #[cfg(unix)]
    let pgid = rustix::process::Pid::from_raw(child.id().cast_signed());
    #[cfg(unix)]
    if let Some(pid) = pgid {
        rustix::process::kill_process_group(pid, rustix::process::Signal::KILL).ok();
    }
    child.kill().ok();
    child.wait().ok();
    // `kill_process_group(SIGKILL)` returns before the kernel finishes tearing down
    // reparented grandchildren in the process group; wait briefly for the group to drain.
    #[cfg(unix)]
    if let Some(pid) = pgid {
        let deadline = Instant::now() + Duration::from_millis(200);
        while rustix::process::test_kill_process_group(pid).is_ok() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// 그룹 SIGTERM으로 lockfile 정리 유예를 준 뒤, 남은 그룹을 SIGKILL하고 회수한다. Windows는 바로 죽인다.
pub(crate) fn terminate_gracefully(child: &mut Child, grace: Duration) {
    #[cfg(unix)]
    let grouped = rustix::process::Pid::from_raw(child.id().cast_signed())
        .map(|pid| rustix::process::kill_process_group(pid, rustix::process::Signal::TERM))
        .is_some();
    #[cfg(windows)]
    let grouped = false;
    if !grouped {
        child.kill().ok();
    }
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                // 부모가 TERM 정리를 마쳐도 hook 자식은 TERM을 무시할 수 있다.
                kill_and_reap(child);
                return;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    kill_and_reap(child);
}

#[cfg(all(test, windows))]
#[path = "child/windows_tests.rs"]
mod windows_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_marks_reaped_on_try_wait_and_skips_double_reap_on_drop() {
        #[cfg(unix)]
        let mut cmd = Command::new("/usr/bin/true");
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "exit", "0"]);
            c
        };
        own_group(&mut cmd);
        let mut proc = spawn(&mut cmd).unwrap();
        assert!(!proc.is_reaped());
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = proc.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "child did not exit");
            thread::sleep(Duration::from_millis(5));
        };
        assert!(status.success());
        assert!(proc.is_reaped());
        // Second try_wait stays reaped and returns the cached status without signaling.
        assert!(proc.try_wait().unwrap().is_some());
        assert!(proc.is_reaped());
        drop(proc);
    }
}
