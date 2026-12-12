//! Windows 핸들 소유권·프로세스·ConPTY FFI 경계.
#![expect(unsafe_code, reason = "Win32 핸들 소유권과 STARTUPINFOEX 호출 경계")]
use crate::link::Link;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{
    DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, FreeLibrary, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub const LINK_ENV: &str = "KRILL_HOLDER_LINK";
static TAKEN: AtomicBool = AtomicBool::new(false);
/// # Safety
/// `h` must be a newly created or duplicated handle with exclusive ownership.
unsafe fn owned(h: HANDLE) -> io::Result<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: caller transfers exclusive ownership of a newly created/duplicated handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}
pub fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: valid output pointers; handles are noninheritable by default.
    cvt(unsafe { CreatePipe(&raw mut r, &raw mut w, std::ptr::null(), 0) })?;
    // SAFETY: CreatePipe returned exclusive ownership of both ends.
    let reader = unsafe { owned(r) }?;
    // SAFETY: the independently owned write end returned by CreatePipe.
    let writer = unsafe { owned(w) }?;
    Ok((reader, writer))
}
fn cvt(ok: i32) -> io::Result<()> {
    (ok != 0).then_some(()).ok_or_else(io::Error::last_os_error)
}
pub fn available(pipe: BorrowedHandle<'_>) -> io::Result<u32> {
    let mut n = 0;
    // SAFETY: live borrowed pipe and writable output; data is not consumed.
    cvt(unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &raw mut n,
            std::ptr::null_mut(),
        )
    })?;
    Ok(n)
}
fn received_handles(values: Vec<u64>) -> io::Result<Vec<OwnedHandle>> {
    let mut seen = std::collections::HashSet::new();
    if values
        .iter()
        .any(|v| *v == 0 || usize::try_from(*v).is_err() || *v == u64::MAX || !seen.insert(*v))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Values originate only from our authenticated parent/child via DuplicateHandle.
    let handles = values
        .into_iter()
        .map(|v| {
            let h = usize::try_from(v).map_err(|_| io::ErrorKind::InvalidData)? as HANDLE;
            // SAFETY: authenticated sender transferred this process-local duplicate exactly once.
            unsafe { owned(h) }
        })
        .collect::<io::Result<Vec<_>>>()?;
    for h in &handles {
        // SAFETY: owned live handle; stop inheritance before creating descendants.
        cvt(unsafe {
            windows_sys::Win32::Foundation::SetHandleInformation(h.as_raw_handle(), 1, 0)
        })?;
    }
    Ok(handles)
}
pub fn packet(frame: krill_proto::holder::Frame<'_>) -> io::Result<crate::link::Packet> {
    let (values, body) = frame
        .handles()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(crate::link::Packet {
        kind: frame.kind,
        body: body.to_vec(),
        fds: received_handles(values)?,
    })
}
pub fn inherited_link() -> io::Result<Link> {
    if TAKEN.swap(true, Ordering::AcqRel) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let value = std::env::var(LINK_ENV).map_err(|_| io::ErrorKind::NotFound)?;
    let vals = value
        .split(',')
        .map(|s| {
            s.parse::<u64>()
                .map_err(|_| io::ErrorKind::InvalidData.into())
        })
        .collect::<io::Result<Vec<_>>>()?;
    if vals.len() != 2 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut it = received_handles(vals)?.into_iter();
    Ok(Link::from_handles(
        it.next().ok_or(io::ErrorKind::InvalidData)?,
        it.next().ok_or(io::ErrorKind::InvalidData)?,
    ))
}
/// Failed sends reclaim remote copies; target is always our own child daemon.
#[derive(Debug)]
pub struct Remote<'a> {
    target: BorrowedHandle<'a>,
    values: Vec<u64>,
    committed: bool,
}
impl<'a> Remote<'a> {
    pub fn duplicate(
        target: BorrowedHandle<'a>,
        handles: &[BorrowedHandle<'_>],
    ) -> io::Result<Self> {
        let mut out = Self {
            target,
            values: Vec::new(),
            committed: false,
        };
        // SAFETY: pseudo handle represents the current process and is never closed.
        let current = unsafe { GetCurrentProcess() };
        for h in handles {
            let mut remote = std::ptr::null_mut();
            // SAFETY: both processes and the borrowed local handle stay live during the call.
            cvt(unsafe {
                DuplicateHandle(
                    current,
                    h.as_raw_handle(),
                    target.as_raw_handle(),
                    &raw mut remote,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            })?;
            out.values.push(remote as usize as u64);
        }
        Ok(out)
    }
    pub fn encode(&self, message: &krill_proto::holder::FromHolder) -> io::Result<Vec<u8>> {
        message
            .encode_handles(&self.values)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
    pub fn request(&self, message: &krill_proto::holder::ToHolder) -> io::Result<Vec<u8>> {
        message
            .encode_handles(&self.values)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
    pub fn commit(mut self) {
        self.committed = true;
    }
}
impl Drop for Remote<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for v in &self.values {
            // SAFETY: only uncommitted remote copies are closed; no local copy is created.
            unsafe {
                DuplicateHandle(
                    self.target.as_raw_handle(),
                    usize::try_from(*v).unwrap_or_default() as HANDLE,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    DUPLICATE_CLOSE_SOURCE,
                );
            }
        }
    }
}

use crate::link::Pty;
use krill_proto::holder::WinSize;
use std::ffi::{OsStr, OsString, c_void};
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::Console::{self as winconsole, COORD, HPCON};
use windows_sys::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SEM_FAILCRITICALERRORS, SetErrorMode,
};
use windows_sys::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    CREATE_DEFAULT_ERROR_MODE, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcess,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_DUP_HANDLE,
    PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type Resize = unsafe extern "system" fn(HPCON, COORD) -> i32;
type Close = unsafe extern "system" fn(HPCON);
type Pack = unsafe extern "system" fn(HANDLE, HANDLE, HANDLE, *mut HPCON) -> i32;
#[derive(Clone, Copy, Debug)]
pub struct Api {
    create: Create,
    resize: Resize,
    close: Close,
    pack: Option<Pack>,
}
impl Api {
    pub fn load(fallback: Option<&Path>) -> Self {
        static API: std::sync::OnceLock<Api> = std::sync::OnceLock::new();
        API.get().copied().unwrap_or_else(|| {
            Self::bundle(fallback).map_or_else(
                |error| {
                    tracing::warn!(%error, "bundled ConPTY unavailable; only legacy inbox adoption is supported");
                    Self {
                        create: winconsole::CreatePseudoConsole,
                        resize: winconsole::ResizePseudoConsole,
                        close: winconsole::ClosePseudoConsole,
                        pack: None,
                    }
                },
                |api| *API.get_or_init(|| api),
            )
        })
    }
    fn bundle(fallback: Option<&Path>) -> io::Result<Self> {
        type RawProc = unsafe extern "system" fn() -> isize;
        let exe = std::env::current_exe().ok();
        let console = bundled_console_rel(
            std::env::var_os("PROCESSOR_ARCHITEW6432").as_deref(),
            std::env::var_os("PROCESSOR_ARCHITECTURE").as_deref(),
        );
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
        let mut last = io::Error::from(io::ErrorKind::NotFound);
        for raw in bundle_dirs(exe.as_deref(), fallback).into_iter().flatten() {
            let dir = match normalize_bundle_dir(raw) {
                Ok(dir) => dir,
                Err(err) => {
                    last = err;
                    continue;
                }
            };
            if !dir.join(console).is_file() {
                continue;
            }
            let Ok(path) = wide(dir.join("conpty.dll").as_os_str()) else {
                continue;
            };
            // SAFETY: absolute NUL-terminated path; freed on symbol lookup failure or kept for process lifetime.
            let module = unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), flags) };
            if module.is_null() {
                last = io::Error::last_os_error();
                continue;
            }
            let get = |name: &[u8]| {
                // SAFETY: static NUL-terminated ASCII export name and a loaded module.
                unsafe { GetProcAddress(module, name.as_ptr()) }
            };
            let Some(((c, r), (cl, p))) = get(b"ConptyCreatePseudoConsole\0")
                .zip(get(b"ConptyResizePseudoConsole\0"))
                .zip(get(b"ConptyClosePseudoConsole\0").zip(get(b"ConptyPackPseudoConsole\0")))
            else {
                last = io::Error::from(io::ErrorKind::NotFound);
                // SAFETY: module is a live HMODULE from LoadLibraryExW above and no proc pointer escapes.
                unsafe {
                    FreeLibrary(module);
                }
                continue;
            };
            return Ok(Self {
                // SAFETY: export signatures match conpty.h; LoadLibraryExW reference stays live.
                create: unsafe { std::mem::transmute::<RawProc, Create>(c) },
                // SAFETY: export signature matches conpty.h.
                resize: unsafe { std::mem::transmute::<RawProc, Resize>(r) },
                // SAFETY: export signature matches conpty.h.
                close: unsafe { std::mem::transmute::<RawProc, Close>(cl) },
                // SAFETY: export signature matches conpty.h.
                pack: Some(unsafe { std::mem::transmute::<RawProc, Pack>(p) }),
            });
        }
        Err(last)
    }
    pub fn inbox(self) -> bool {
        self.pack.is_none()
    }
}
fn normalize_bundle_dir(dir: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(dir).map(|p| krill_proto::daemon::executable_path(&p))
}
fn is_transient_update_dir(dir: &Path) -> bool {
    dir.ancestors().any(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("prev") || e.eq_ignore_ascii_case("trash"))
    })
}
fn bundle_dirs<'a>(exe: Option<&'a Path>, fallback: Option<&'a Path>) -> [Option<&'a Path>; 2] {
    let keep = |d: &&'a Path| !d.as_os_str().is_empty() && !is_transient_update_dir(d);
    let first = fallback.filter(keep);
    let second = exe
        .and_then(Path::parent)
        .filter(keep)
        .filter(|d| Some(*d) != first);
    if first.is_some() {
        [first, second]
    } else {
        [second, None]
    }
}
fn bundled_console_rel(wow: Option<&OsStr>, arch: Option<&OsStr>) -> &'static str {
    if [wow, arch]
        .into_iter()
        .flatten()
        .any(|v| v.eq_ignore_ascii_case("ARM64"))
    {
        "arm64/OpenConsole.exe"
    } else {
        "x64/OpenConsole.exe"
    }
}
fn hr(code: i32) -> io::Result<()> {
    if code >= 0 {
        return Ok(());
    }
    if (code.cast_unsigned() & 0xffff_0000) == 0x8007_0000 && (code & 0xffff) != 0 {
        return Err(io::Error::from_raw_os_error(code & 0xffff));
    }
    Err(io::Error::from_raw_os_error(code))
}
fn coord(size: WinSize) -> io::Result<COORD> {
    let (Ok(x), Ok(y)) = (i16::try_from(size.cols), i16::try_from(size.rows)) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    (x > 0 && y > 0)
        .then_some(COORD { X: x, Y: y })
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
}
#[derive(Debug)]
pub struct Console {
    handle: Option<HPCON>,
    api: Api,
    pub pty: Pty,
}
impl Console {
    pub fn create(api: Api, size: WinSize) -> io::Result<Self> {
        // Preserve adoption of existing inbox sessions, but never dereference a new
        // opaque OS HPCON. Only the packaging-pinned bundled ABI is supported here.
        if api.inbox() {
            tracing::error!("new sessions require bundled conpty.dll and OpenConsole.exe");
            // Preserve a meaningful Windows error across the existing errno-only
            // SpawnFailed contract; a synthetic ErrorKind would become access denied.
            return Err(io::Error::from_raw_os_error(126)); // ERROR_MOD_NOT_FOUND
        }
        let (input, writer) = pipe()?;
        let (reader, output) = pipe()?;
        let mut h = 0;
        // SAFETY: pipe ends and output are live. Pinned conpty.h defines 0x08 as
        // PSEUDOCONSOLE_GLYPH_WIDTH_GRAPHEMES; it does not enable VT passthrough.
        hr(unsafe {
            (api.create)(
                coord(size)?,
                input.as_raw_handle(),
                output.as_raw_handle(),
                8,
                &raw mut h,
            )
        })?;
        // SAFETY: the packaging-pinned bundled winconpty.h ABI has these three fields;
        // the undocumented inbox HPCON path was rejected before creation.
        let fields = unsafe { *(h as *const [HANDLE; 3]) };
        let copies = fields
            .into_iter()
            .map(|v| {
                // SAFETY: the ABI fields belong to the live HPCON created above.
                unsafe { duplicate_raw(v, false) }
            })
            .collect::<io::Result<Vec<_>>>();
        let mut fields = copies
            .inspect_err(|_| {
                // SAFETY: creation succeeded and ownership has not escaped.
                unsafe { (api.close)(h) };
            })?
            .into_iter();
        let pty = Pty {
            input: writer,
            output: reader,
            signal: fields.next().ok_or(io::ErrorKind::InvalidData)?,
            reference: fields.next(),
            process: fields.next(),
            recovery: Vec::new(),
        };
        Ok(Self {
            handle: Some(h),
            api,
            pty,
        })
    }
    pub fn resize(&self, size: WinSize) -> io::Result<()> {
        let Some(h) = self.handle else {
            // Inbox has no Pack API. Use the existing signal protocol (OWE-826 §5).
            let size = coord(size)?;
            let buf = [
                8_u16.to_le_bytes(),
                size.X.to_le_bytes(),
                size.Y.to_le_bytes(),
            ]
            .concat();
            return std::fs::File::from(self.pty.signal.try_clone()?).write_all(&buf);
        };
        // SAFETY: this Console owns the live HPCON.
        hr(unsafe { (self.api.resize)(h, coord(size)?) })
    }
    pub fn stop_host(&self) -> io::Result<()> {
        let p = self.pty.process.as_ref().ok_or(io::ErrorKind::NotFound)?;
        // SAFETY: process is the conhost created for this Console, never an unrelated PID.
        cvt(unsafe { TerminateProcess(p.as_raw_handle(), 1) })
    }
    pub fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            // SAFETY: exclusive owner; conhost has exited before this call to avoid output deadlock.
            unsafe {
                (self.api.close)(h);
            }
        }
    }
}
/// # Safety
/// `h` must remain a valid borrowed handle throughout duplication.
unsafe fn duplicate_raw(h: HANDLE, inherit: bool) -> io::Result<OwnedHandle> {
    let mut out = null_mut();
    // SAFETY: pseudo handle, no ownership is acquired.
    let current = unsafe { GetCurrentProcess() };
    // SAFETY: only locally owned live handles reach this private FFI helper.
    cvt(unsafe {
        DuplicateHandle(
            current,
            h,
            current,
            &raw mut out,
            0,
            i32::from(inherit),
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    // SAFETY: DuplicateHandle returned a new exclusively owned local handle.
    unsafe { owned(out) }
}
pub fn inheritable(h: BorrowedHandle<'_>) -> io::Result<OwnedHandle> {
    // SAFETY: BorrowedHandle guarantees validity for this call.
    unsafe { duplicate_raw(h.as_raw_handle(), true) }
}
pub fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut v: Vec<_> = s.encode_wide().collect();
    if v.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    v.push(0);
    Ok(v)
}
/// CommandLineToArgvW/CRT 규칙으로 인수 하나를 인용한다. 공백·탭·개행·따옴표가 없으면 그대로 둔다.
/// cmd.exe는 CRT 규칙으로 파싱하지 않아 `"/c"`처럼 불필요한 따옴표가 `/c` 뒤 명령을 깨뜨린다.
fn quote(s: &OsStr) -> Vec<u16> {
    let raw: Vec<u16> = s.encode_wide().collect();
    if !raw.is_empty() && !raw.iter().any(|c| matches!(c, 9 | 10 | 11 | 32 | 34)) {
        return raw;
    }
    let mut out = vec![34];
    let mut slash = 0;
    for ch in raw {
        if ch == 92 {
            slash += 1;
            continue;
        }
        out.extend(std::iter::repeat_n(
            92,
            if ch == 34 { slash * 2 + 1 } else { slash },
        ));
        out.push(ch);
        slash = 0;
    }
    out.extend(std::iter::repeat_n(92, slash * 2));
    out.push(34);
    out
}
#[derive(Debug)]
pub struct Process {
    pub handle: OwnedHandle,
    pub pid: u32,
}
impl Process {
    /// Stop this owned child process; dropping the handle alone leaves it running.
    pub fn terminate(&self) -> io::Result<()> {
        terminate(self)
    }
    pub fn status(&self) -> io::Result<Option<i32>> {
        // SAFETY: borrowed process handle, nonblocking wait.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            0 => {}
            258 => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut code = 0;
        // SAFETY: live handle and writable DWORD output.
        cvt(unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &raw mut code) })?;
        Ok(Some(i32::from_ne_bytes(code.to_ne_bytes())))
    }
}
struct Attributes {
    buf: Vec<usize>,
}
impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: documented sizing query with null list.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &raw mut bytes);
        }
        let mut buf = vec![0; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: pointer-aligned buffer of the requested size; only constructed on success.
        cvt(unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), count, 0, &raw mut bytes)
        })?;
        let out = Self { buf };
        Ok(out)
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: buffer holds a successfully initialized attribute list.
        unsafe {
            DeleteProcThreadAttributeList(self.buf.as_mut_ptr().cast());
        }
    }
}
/// A process that fails while loading (`0xC000012D` at the commit limit) cannot suppress its own
/// dialog, so the parent must: children inherit this mode. Background helpers stop blocking on an
/// unattended modal and fail with an exit status instead.
pub fn suppress_hard_error_dialogs() {
    // SAFETY: no pointers; only reads this process's error mode.
    let mode = unsafe { GetErrorMode() };
    // SAFETY: no pointers; only changes this process's error mode.
    unsafe { SetErrorMode(mode | SEM_FAILCRITICALERRORS) };
}

/// Programs in a session keep Windows' default. The krilld trampoline stays silent itself and
/// clears the bit before starting the real program.
fn error_mode_flag(args: &[OsString], session: bool) -> u32 {
    let trampoline = args.first().is_some_and(|arg| {
        arg == "--agent-exec" || arg == "--agent-exec-then-shell" || arg == "--shell-exec"
    });
    if session && !trampoline {
        CREATE_DEFAULT_ERROR_MODE
    } else {
        0
    }
}

pub fn spawn(
    path: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
    cwd: Option<&OsStr>,
    console: Option<&Console>,
    inherit: &[BorrowedHandle<'_>],
    job: Option<&Job>,
) -> io::Result<Process> {
    let has_sep = path
        .as_encoded_bytes()
        .iter()
        .any(|&b| b == b'\\' || b == b'/' || b == b':');
    let app = has_sep.then(|| wide(path)).transpose()?;
    let mut cmd = quote(path);
    for arg in args {
        cmd.push(32);
        cmd.extend(quote(arg));
    }
    if cmd.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    cmd.push(0);
    let mut env = env.to_vec();
    env.sort_by_cached_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (k, v) in env {
        let mut entry = k;
        entry.push("=");
        entry.push(v);
        block.extend(wide(&entry)?);
    }
    block.push(0);
    if block.len() == 1 {
        block.push(0);
    }
    let dir = cwd.map(wide).transpose()?;
    let raw: Vec<_> = inherit.iter().map(AsRawHandle::as_raw_handle).collect();
    let n = u32::from(console.is_some()) + u32::from(!raw.is_empty());
    let mut attr = (n != 0).then(|| Attributes::new(n)).transpose()?;
    let list = attr
        .as_mut()
        .map_or(null_mut(), |a| a.buf.as_mut_ptr().cast());
    if let Some(c) = console {
        // SAFETY: list is initialized, HPCON is live, attribute uses the value itself.
        cvt(unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                c.handle.ok_or(io::ErrorKind::NotConnected)? as *const c_void,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            )
        })?;
    }
    if !raw.is_empty() {
        // SAFETY: exact list of inheritable handles, all borrowed for the creation call.
        cvt(unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                raw.as_ptr().cast(),
                size_of_val(raw.as_slice()),
                null_mut(),
                null(),
            )
        })?;
    }
    // SAFETY: STARTUPINFOEXW and PROCESS_INFORMATION have valid all-zero initial states.
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb =
        u32::try_from(size_of::<STARTUPINFOEXW>()).map_err(|_| io::ErrorKind::InvalidInput)?;
    si.lpAttributeList = list;
    if console.is_some() {
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    }
    // SAFETY: PROCESS_INFORMATION is an output-only C struct.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let flags = CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT
        | (u32::from(n != 0) * EXTENDED_STARTUPINFO_PRESENT)
        | (u32::from(console.is_none()) * DETACHED_PROCESS)
        | error_mode_flag(args, console.is_some());
    // SAFETY: all buffers and attribute storage remain live, inheritance is limited by HANDLE_LIST.
    cvt(unsafe {
        CreateProcessW(
            app.as_ref().map_or(null(), Vec::as_ptr),
            cmd.as_mut_ptr(),
            null(),
            null(),
            i32::from(!raw.is_empty()),
            flags,
            block.as_ptr().cast(),
            dir.as_ref().map_or(null(), Vec::as_ptr),
            &raw const si.StartupInfo,
            &raw mut pi,
        )
    })?;
    let process = Process {
        // SAFETY: CreateProcessW returned a new exclusively owned process handle.
        handle: unsafe { owned(pi.hProcess) }?,
        pid: pi.dwProcessId,
    };
    // SAFETY: CreateProcessW returned a new exclusively owned initial thread handle.
    let thread = unsafe { owned(pi.hThread) }?;
    let start = || {
        if let Some(job) = job {
            job.assign(&process)?;
        }
        // SAFETY: own initial thread, suspended until optional Job assignment completes.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    if let Err(e) = start() {
        terminate(&process).ok();
        return Err(e);
    }
    Ok(process)
}
pub fn child_link(path: &OsStr, args: &[OsString]) -> io::Result<(Process, Link)> {
    let (parent, child) = Link::pair()?;
    let input = inheritable(child.input.as_handle())?;
    let output = inheritable(child.output.as_handle())?;
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| k != LINK_ENV && k != "KRILL_HOLDER_STATE")
        .collect();
    let pair = format!(
        "{},{}",
        input.as_raw_handle() as usize,
        output.as_raw_handle() as usize
    );
    env.push((LINK_ENV.into(), pair.into()));
    let handles = [input.as_handle(), output.as_handle()];
    Ok((spawn(path, args, &env, None, None, &handles, None)?, parent))
}
pub fn duplicate_target(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: pid comes from our child or an authenticated same-user IPC peer.
    let raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
    // SAFETY: OpenProcess returns a new owned handle or an error sentinel.
    unsafe { owned(raw) }
}
#[derive(Debug)]
pub struct Job {
    pub handle: OwnedHandle,
    pub port: OwnedHandle,
}
impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: unnamed, noninheritable job; no KILL_ON_JOB_CLOSE or breakaway flags.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        // SAFETY: CreateJobObjectW returned exclusive ownership or an error sentinel.
        let handle = unsafe { owned(raw) }?;
        // SAFETY: INVALID_HANDLE_VALUE creates a new IOCP.
        let raw = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1) };
        // SAFETY: a new exclusively owned IOCP handle or an error sentinel.
        let port = unsafe { owned(raw) }?;
        let info = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: null_mut(),
            CompletionPort: port.as_raw_handle(),
        };
        // SAFETY: correctly sized association structure and live job/port handles.
        cvt(unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectAssociateCompletionPortInformation,
                (&raw const info).cast(),
                u32::try_from(size_of_val(&info)).map_err(|_| io::ErrorKind::InvalidInput)?,
            )
        })?;
        Ok(Self { handle, port })
    }
    pub fn assign(&self, process: &Process) -> io::Result<()> {
        // SAFETY: own suspended child only, assigned before any code runs.
        cvt(unsafe {
            AssignProcessToJobObject(self.handle.as_raw_handle(), process.handle.as_raw_handle())
        })
    }
    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: job contains only shells/descendants created for this session.
        cvt(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) })
    }
    pub fn empty(&self) -> io::Result<bool> {
        let (mut code, mut key, mut overlapped) = (0, 0, null_mut());
        loop {
            // SAFETY: live IOCP, output pointers are valid, zero timeout.
            if unsafe {
                GetQueuedCompletionStatus(
                    self.port.as_raw_handle(),
                    &raw mut code,
                    &raw mut key,
                    &raw mut overlapped,
                    0,
                )
            } == 0
            {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(258) {
                    return Err(e);
                }
                // SAFETY: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION is an output-only POD struct.
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION =
                    unsafe { std::mem::zeroed() };
                // SAFETY: live job handle and writable accounting struct.
                cvt(unsafe {
                    QueryInformationJobObject(
                        self.handle.as_raw_handle(),
                        JobObjectBasicAccountingInformation,
                        (&raw mut info).cast(),
                        u32::try_from(size_of_val(&info))
                            .map_err(|_| io::ErrorKind::InvalidInput)?,
                        null_mut(),
                    )
                })?;
                return Ok(info.ActiveProcesses == 0);
            }
            // JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO (winnt.h)
            if code == 4 {
                return Ok(true);
            }
        }
    }
}
pub fn terminate(process: &Process) -> io::Result<()> {
    // SAFETY: newly created suspended child, used only to unwind failed creation.
    cvt(unsafe { TerminateProcess(process.handle.as_raw_handle(), 1) })
}

use std::os::windows::io::{AsRawSocket, BorrowedSocket, FromRawSocket, OwnedSocket};
use windows_sys::Win32::Networking::WinSock::{
    FROM_PROTOCOL_INFO, INVALID_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSADATA, WSADuplicateSocketW,
    WSAGetLastError, WSAPROTOCOL_INFOW, WSASocketW, WSAStartup,
};
fn winsock() -> io::Result<()> {
    static STATUS: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    let status = *STATUS.get_or_init(|| {
        // SAFETY: WSADATA is a C output structure accepting a zero initial state.
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: request Winsock 2.2, process-lifetime initialization.
        unsafe { WSAStartup(0x202, &raw mut data) }
    });
    (status == 0)
        .then_some(())
        .ok_or_else(|| io::Error::from_raw_os_error(status))
}
pub fn duplicate_socket(socket: BorrowedSocket<'_>, pid: u32) -> io::Result<Vec<u8>> {
    winsock()?;
    // SAFETY: output-only C structure.
    let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
    // SAFETY: borrowed socket, target is the authenticated child/holder PID.
    if unsafe {
        WSADuplicateSocketW(
            usize::try_from(socket.as_raw_socket()).map_err(|_| io::ErrorKind::InvalidInput)?,
            pid,
            &raw mut info,
        )
    } != 0
    {
        return Err(wsa_error());
    }
    // SAFETY: fixed-size, fully initialized protocol info copied as opaque bytes.
    Ok(
        unsafe { std::slice::from_raw_parts((&raw const info).cast::<u8>(), size_of_val(&info)) }
            .to_vec(),
    )
}
pub fn restore_socket(bytes: &[u8]) -> io::Result<OwnedSocket> {
    winsock()?;
    if bytes.len() != size_of::<WSAPROTOCOL_INFOW>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: exact size verified; unaligned copy into the protocol-info struct, no references inside.
    let info = unsafe { bytes.as_ptr().cast::<WSAPROTOCOL_INFOW>().read_unaligned() };
    // SAFETY: info was produced for this PID by WSADuplicateSocketW.
    let socket = unsafe {
        WSASocketW(
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            &raw const info,
            0,
            WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    if socket == INVALID_SOCKET {
        return Err(wsa_error());
    }
    // SAFETY: newly created socket, exclusive ownership transfers into OwnedSocket.
    Ok(unsafe { OwnedSocket::from_raw_socket(socket as _) })
}
fn wsa_error() -> io::Error {
    // SAFETY: retrieves this thread's Winsock error code.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

use std::io::{Read, Write};
use std::os::windows::io::IntoRawHandle;
const STATE_ENV: &str = "KRILL_HOLDER_STATE";
pub fn handoff(
    path: &OsStr,
    args: &[OsString],
    metadata: &str,
    handles: &[BorrowedHandle<'_>],
    listener: Option<BorrowedSocket<'_>>,
) -> io::Result<()> {
    let (boot_read, boot_write) = pipe()?;
    let (ack_read, ack_write) = pipe()?;
    let mut copies = handles
        .iter()
        .copied()
        .chain([boot_read.as_handle(), ack_write.as_handle()])
        .map(inheritable)
        .collect::<io::Result<Vec<_>>>()?;
    let values = copies
        .iter()
        .map(|h| (h.as_raw_handle() as usize).to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut env: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| k != STATE_ENV && k != LINK_ENV)
        .collect();
    env.push((STATE_ENV.into(), format!("{values}\n{metadata}").into()));
    let process = spawn(
        path,
        args,
        &env,
        None,
        None,
        &copies.iter().map(AsHandle::as_handle).collect::<Vec<_>>(),
        None,
    )?;
    copies.clear();
    drop(ack_write);
    drop(boot_read);
    let result = (|| -> io::Result<()> {
        let info = listener
            .map(|s| duplicate_socket(s, process.pid))
            .transpose()?
            .unwrap_or_default();
        let mut boot = std::fs::File::from(boot_write);
        boot.write_all(
            &u32::try_from(info.len())
                .map_err(|_| io::ErrorKind::InvalidData)?
                .to_le_bytes(),
        )?;
        boot.write_all(&info)?;
        drop(boot);
        let mut reader = std::fs::File::from(ack_read);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while available(reader.as_handle()).unwrap_or_default() == 0 {
            if process.status()?.is_some() || std::time::Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut ack = [0];
        reader.read_exact(&mut ack)?;
        if ack != [1] {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })();
    if result.is_err() {
        terminate(&process).ok();
    }
    result
}
type Handoff = (String, Vec<OwnedHandle>, std::fs::File, Option<OwnedSocket>);
pub fn take_handoff() -> io::Result<Option<Handoff>> {
    let Some(state) = std::env::var_os(STATE_ENV) else {
        return Ok(None);
    };
    let state = state.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let (values, metadata) = state.split_once('\n').ok_or(io::ErrorKind::InvalidData)?;
    let values = values
        .split(',')
        .map(|v| v.parse().map_err(|_| io::ErrorKind::InvalidData.into()))
        .collect::<io::Result<Vec<u64>>>()?;
    let mut handles = received_handles(values)?;
    let ack = handles.pop().ok_or(io::ErrorKind::InvalidData)?;
    let mut boot = std::fs::File::from(handles.pop().ok_or(io::ErrorKind::InvalidData)?);
    let mut len = [0; 4];
    boot.read_exact(&mut len)?;
    let len = usize::try_from(u32::from_le_bytes(len)).map_err(|_| io::ErrorKind::InvalidData)?;
    if len != 0 && len != size_of::<WSAPROTOCOL_INFOW>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut info = vec![0; len];
    boot.read_exact(&mut info)?;
    let listener = (!info.is_empty())
        .then(|| restore_socket(&info))
        .transpose()?;
    Ok(Some((metadata.to_owned(), handles, ack.into(), listener)))
}
impl Console {
    pub fn pack(api: Api, pty: Pty) -> io::Result<Self> {
        let Some(pack) = api.pack else {
            return Ok(Self {
                handle: None,
                api,
                pty,
            });
        };
        let (Some(ref_h), Some(proc_h)) = (&pty.reference, &pty.process) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let (signal, reference, process) = (
            pty.signal.try_clone()?,
            ref_h.try_clone()?,
            proc_h.try_clone()?,
        );
        let mut h = 0;
        // SAFETY: live independent copies transferred to HPCON on success; matches conpty.h ABI.
        hr(unsafe {
            pack(
                process.as_raw_handle(),
                reference.as_raw_handle(),
                signal.as_raw_handle(),
                &raw mut h,
            )
        })?;
        // Successful Pack adopts these copies. Pty retains its separate original copies.
        let _transferred = [
            signal.into_raw_handle(),
            reference.into_raw_handle(),
            process.into_raw_handle(),
        ];
        Ok(Self {
            handle: Some(h),
            api,
            pty,
        })
    }
    pub fn relinquish(&mut self) {
        self.handle = None;
    }
}

/// Bootstrap is short-lived: its inherited std/SSH handles die before returning
/// to the caller. Only this raw `CreateProcess` call creates the resident holder.
pub fn bootstrap(args: &[OsString]) -> io::Result<()> {
    spawn_detached(std::env::current_exe()?.as_os_str(), args, true).map(|_| ())
}

/// `CREATE_NEW_PROCESS_GROUP`(bootstrap)이 켠 Ctrl+C 무시 표시는 krilld와 세션 셸까지 상속돼 `ping -t`가
/// Ctrl+C로 멈추지 않았다. 콘솔이 없는 holder에는 Ctrl+C가 오지 않으므로 끄기만 한다.
pub fn enable_ctrl_c() {
    // SAFETY: a NULL handler only clears this process's inheritable Ctrl+C ignore flag.
    if unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0) } == 0 {
        tracing::warn!(error = %io::Error::last_os_error(), "Ctrl+C stays ignored in new sessions");
    }
}

/// Start without inheriting any handles, including captured stdout in ancestors.
/// Only the holder bootstrap needs to escape a caller's Job.
pub fn spawn_detached(path: &OsStr, args: &[OsString], break_away: bool) -> io::Result<Process> {
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, STARTUPINFOW,
    };
    let command_path = wide(path)?;
    let mut command = quote(path);
    for arg in args {
        command.push(32);
        command.extend(quote(arg));
    }
    if command.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    command.push(0);
    let mut in_job = 0;
    // SAFETY: current process pseudo handle and valid output storage; null means any Job.
    let current = unsafe { GetCurrentProcess() };
    if break_away {
        // SAFETY: current is our process pseudo handle and output storage is live.
        cvt(unsafe { IsProcessInJob(current, null_mut(), &raw mut in_job) })?;
    }
    let flags = DETACHED_PROCESS
        | CREATE_NEW_PROCESS_GROUP
        | (u32::from(in_job != 0) * CREATE_BREAKAWAY_FROM_JOB);
    // SAFETY: these Win32 structures accept zero initialization with cb set below.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb =
        u32::try_from(size_of::<STARTUPINFOW>()).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: PROCESS_INFORMATION is output-only storage.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: terminated UTF-16 buffers stay live; no inherited handles, no console,
    // default environment/cwd. A restrictive Job rejects breakaway: never retry in it.
    cvt(unsafe {
        CreateProcessW(
            command_path.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            null(),
            null(),
            &raw const startup,
            &raw mut info,
        )
    })?;
    // SAFETY: successful CreateProcessW returned two exclusive handles. Closing
    // them does not terminate the independent holder process.
    let process = unsafe { owned(info.hProcess) }?;
    // SAFETY: independent exclusive initial thread handle from CreateProcessW.
    let _thread = unsafe { owned(info.hThread) }?;
    Ok(Process {
        handle: process,
        pid: info.dwProcessId,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_session_programs_get_the_default_error_mode() {
        let flag = |args: &[&str], session| {
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            error_mode_flag(&args, session)
        };
        assert_eq!(flag(&["daemon.sock"], false), 0);
        for trampoline in ["--agent-exec", "--agent-exec-then-shell", "--shell-exec"] {
            assert_eq!(flag(&[trampoline, "claude"], true), 0);
        }
        assert_eq!(flag(&["-NoLogo"], true), CREATE_DEFAULT_ERROR_MODE);
        assert_eq!(flag(&[], true), CREATE_DEFAULT_ERROR_MODE);
    }
    /// Re-runs this test as the spawned child, which reports the error mode it actually inherited.
    #[test]
    #[expect(clippy::exit, reason = "the child reports through its exit code")]
    fn spawned_daemon_inherits_the_suppressed_error_mode() -> io::Result<()> {
        const PROBE: &str = "KRILL_TEST_REPORT_ERROR_MODE";
        if std::env::var_os(PROBE).is_some() {
            // SAFETY: no pointers; only reads this process's error mode.
            std::process::exit(unsafe { GetErrorMode() }.cast_signed());
        }
        let test = module_path!().split_once("::").unwrap().1;
        let args = [
            format!("{test}::spawned_daemon_inherits_the_suppressed_error_mode"),
            "--exact".to_owned(),
        ]
        .map(OsString::from);
        let env: Vec<_> = std::env::vars_os()
            .chain([(PROBE.into(), "1".into())])
            .collect();
        let exe = std::env::current_exe()?;
        let child_mode = || -> io::Result<u32> {
            let child = spawn(exe.as_os_str(), &args, &env, None, None, &[], None)?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if let Some(status) = child.status()? {
                    return Ok(status.cast_unsigned());
                }
                assert!(std::time::Instant::now() < deadline, "child did not exit");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        // SAFETY: no pointers; test binary runs this process-wide change on its own.
        let original = unsafe { SetErrorMode(0) };
        let control = child_mode()?;
        suppress_hard_error_dialogs();
        let treated = child_mode()?;
        // SAFETY: no pointers; restores the mode saved above.
        unsafe { SetErrorMode(original) };
        assert_eq!(control & SEM_FAILCRITICALERRORS, 0);
        assert_ne!(treated & SEM_FAILCRITICALERRORS, 0);
        Ok(())
    }
    #[test]
    fn new_inbox_session_is_rejected_before_calling_an_opaque_backend() {
        static CALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        extern "system" fn forbidden_create(
            _: COORD,
            _: HANDLE,
            _: HANDLE,
            _: u32,
            _: *mut HPCON,
        ) -> i32 {
            CALLED.store(true, std::sync::atomic::Ordering::SeqCst);
            -1
        }
        let api = Api {
            create: forbidden_create,
            resize: winconsole::ResizePseudoConsole,
            close: winconsole::ClosePseudoConsole,
            pack: None,
        };
        let error = Console::create(api, WinSize { cols: 80, rows: 24 }).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(126));
        assert!(!CALLED.load(std::sync::atomic::Ordering::SeqCst));
    }
    #[test]
    fn failed_send_reclaims_remote_copy() -> io::Result<()> {
        let target = duplicate_target(std::process::id())?;
        let (input, _output) = pipe()?;
        let remote = Remote::duplicate(target.as_handle(), &[input.as_handle()])?;
        let value = remote
            .values
            .first()
            .copied()
            .ok_or(io::ErrorKind::InvalidData)?;
        let handle = usize::try_from(value).map_err(|_| io::ErrorKind::InvalidData)? as HANDLE;
        let mut flags = 0;
        // SAFETY: DuplicateHandle just created this local-process copy.
        let valid =
            unsafe { windows_sys::Win32::Foundation::GetHandleInformation(handle, &raw mut flags) };
        assert_ne!(valid, 0);
        drop(remote);
        // SAFETY: GetHandleInformation accepts stale handles and reports ERROR_INVALID_HANDLE.
        let valid =
            unsafe { windows_sys::Win32::Foundation::GetHandleInformation(handle, &raw mut flags) };
        assert_eq!(valid, 0);
        Ok(())
    }

    fn quoted(s: &str) -> String {
        String::from_utf16_lossy(&quote(OsStr::new(s)))
    }
    #[test]
    fn quote_leaves_plain_args_and_escapes_the_rest() {
        assert_eq!(quoted("/c"), "/c");
        assert_eq!(quoted(r"C:\dir\x.exe"), r"C:\dir\x.exe");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("a b"), "\"a b\"");
        assert_eq!(quoted(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quoted(r"a b\"), r#""a b\\""#);
        assert_eq!(quoted(r#"a\"b c"#), r#""a\\\"b c""#);
    }
    #[test]
    fn cmd_c_runs_the_quoted_command() -> io::Result<()> {
        let cmd =
            std::env::var_os("ComSpec").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
        let env: Vec<_> = std::env::vars_os().collect();
        let args = ["/d", "/c", "ver >nul & exit 7"].map(OsString::from);
        let child = spawn(&cmd, &args, &env, None, None, &[], None)?;
        // SAFETY: owned live process handle, bounded wait.
        let waited = unsafe { WaitForSingleObject(child.handle.as_raw_handle(), 10_000) };
        assert_eq!(waited, 0);
        assert_eq!(child.status()?, Some(7));
        Ok(())
    }
    #[test]
    fn empty_job_stays_empty_without_iocp_transition() -> io::Result<()> {
        let job = Job::new()?;
        assert!(job.empty()?);
        job.terminate()?;
        assert!(job.empty()?);
        Ok(())
    }
    #[test]
    fn hr_preserves_win32_facility_raw_os_error() {
        assert!(hr(0).is_ok());
        let not_found = hr(0x8007_0002_u32.cast_signed()).unwrap_err();
        assert_eq!(not_found.raw_os_error(), Some(2));
        let access_denied = hr(0x8007_0005_u32.cast_signed()).unwrap_err();
        assert_eq!(access_denied.raw_os_error(), Some(5));
        let generic = hr(0x8000_4005_u32.cast_signed()).unwrap_err();
        assert_eq!(generic.raw_os_error(), Some(0x8000_4005_u32.cast_signed()));
        assert_eq!(
            bundled_console_rel(Some(OsStr::new("arm64")), Some(OsStr::new("AMD64"))),
            "arm64/OpenConsole.exe"
        );
        assert_eq!(
            bundled_console_rel(None, Some(OsStr::new("ARM64"))),
            "arm64/OpenConsole.exe"
        );
        assert_eq!(
            bundled_console_rel(None, Some(OsStr::new("AMD64"))),
            "x64/OpenConsole.exe"
        );
    }
    #[test]
    fn bundle_dirs_prefers_install_fallback_and_excludes_transient_update_dirs() {
        let install = Path::new(r"C:\Krill");
        let trash_exe = Path::new(r"C:\Krill.trash\0-krill-holder.exe");
        let prev_exe = Path::new(r"C:\Krill.prev\krill-holder.exe");
        assert!(is_transient_update_dir(Path::new(r"C:\Krill.prev")));
        assert!(is_transient_update_dir(Path::new(r"C:\Krill.TRASH")));
        assert!(!is_transient_update_dir(install));
        assert_eq!(
            bundle_dirs(Some(trash_exe), Some(install)),
            [Some(install), None]
        );
        assert_eq!(
            bundle_dirs(Some(prev_exe), Some(install)),
            [Some(install), None]
        );
        assert_eq!(bundle_dirs(Some(prev_exe), None), [None, None]);
        let same = Path::new(r"C:\Krill\krill-holder.exe");
        assert_eq!(
            bundle_dirs(Some(same), Some(install)),
            [Some(install), None]
        );
        let test_exe = Path::new(r"C:\TestBundle\krill-holder.exe");
        let target_deps = Path::new(r"C:\Target\deps");
        assert_eq!(
            bundle_dirs(Some(test_exe), Some(target_deps)),
            [Some(target_deps), Some(Path::new(r"C:\TestBundle"))]
        );
        assert_eq!(bundle_dirs(None, Some(install)), [Some(install), None]);
    }
    #[test]
    fn normalize_bundle_dir_strips_verbatim_and_normalizes_separators() -> io::Result<()> {
        assert_eq!(
            krill_proto::daemon::executable_path(Path::new(r"\\?\C:\Program Files\Krill")),
            Path::new(r"C:\Program Files\Krill")
        );
        assert_eq!(
            krill_proto::daemon::executable_path(Path::new(r"\\?\UNC\server\share\Krill")),
            Path::new(r"\\server\share\Krill")
        );
        let dir = std::env::temp_dir().join(format!("krill-conpty-norm-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let slash_rel = PathBuf::from(format!("{}/./", dir.to_string_lossy().replace('\\', "/")));
        let norm = normalize_bundle_dir(&slash_rel)?;
        let text = norm.to_string_lossy();
        assert!(!text.starts_with(r"\\?\"), "unexpected verbatim: {text}");
        assert!(!text.contains('/'), "unexpected forward slash: {text}");
        std::fs::remove_dir_all(&dir).ok();
        Ok(())
    }
}
