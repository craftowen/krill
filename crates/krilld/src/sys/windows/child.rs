//! Bounded command IO and lifetime; these jobs never contain holder/PTY sessions.

use std::io;
use std::os::windows::io::{AsHandle as _, AsRawHandle as _, BorrowedHandle, OwnedHandle};
use std::process::Child;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, HANDLE, NTSTATUS, RtlNtStatusToDosError};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> NTSTATUS;
}

/// None means EOF, zero means no data yet. Only the owning reader consumes this pipe.
pub(crate) fn pipe_available(pipe: BorrowedHandle<'_>) -> io::Result<Option<u32>> {
    let mut available = 0;
    // SAFETY: live borrowed pipe, writable count; no data is read or removed.
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &raw mut available,
            ptr::null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE.cast_signed()) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(available))
}

pub(crate) struct CommandJob(OwnedHandle);

impl CommandJob {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: creates an unnamed noninheritable job; only this object owns its handle.
        let handle = super::owned(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: valid job and correctly sized readonly limit information.
        if unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                u32::try_from(size_of_val(&info)).map_err(|_| io::ErrorKind::InvalidInput)?,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    /// Caller created this child suspended. Assign before resuming so helpers cannot escape.
    pub(crate) fn start(&self, child: &Child) -> io::Result<()> {
        // SAFETY: borrowed owned child; job contains only this command and its future descendants.
        if unsafe {
            AssignProcessToJobObject(self.0.as_raw_handle(), child.as_handle().as_raw_handle())
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // std closes the initial thread handle. Finding that thread again needs a Toolhelp
        // snapshot of every thread in the system, so resume through the process handle instead.
        // SAFETY: borrowed owned child with full access; its only thread has never run user code.
        let status = unsafe { NtResumeProcess(child.as_handle().as_raw_handle()) };
        if status < 0 {
            // SAFETY: converts a status value; no pointers.
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(code.cast_signed()));
        }
        Ok(())
    }

    pub(crate) fn terminate(&self) {
        // SAFETY: this job owns only the command tree; session/holder jobs are never passed here.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}
