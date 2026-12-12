//! Console probes run in a separate, bounded helper: attaching the daemon itself
//! would change process-global console state and race other sessions.

use std::io::{self, Read as _, Write as _};
use std::os::windows::io::AsHandle as _;
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::sys::{ConsoleMembersCache, ConsoleMembersLookup, drain_pipe_nonblocking};

const FRESH_TTL: Duration = Duration::from_secs(2);
const STALE_TTL: Duration = Duration::from_secs(15);
const MAX_IN_FLIGHT: usize = 4;
const PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const DRAIN_BUDGET: Duration = Duration::from_millis(20);
const MAX_PROBE_BYTES: usize = 64 * 1024;

static CACHE: OnceLock<Mutex<ConsoleMembersCache>> = OnceLock::new();
static FOREGROUND_SWR_REV: AtomicU64 = AtomicU64::new(0);

pub(crate) fn foreground_swr_revision() -> u64 {
    FOREGROUND_SWR_REV.load(Ordering::Relaxed)
}

/// Non-blocking stale-while-revalidate lookup for mobile snapshots and RPCs.
/// Never spawns a subprocess synchronously or waits on another thread's probe.
pub(crate) fn session_agent_process_swr(root: u32) -> Option<u32> {
    session_agent_process_inner(root, false)
}

pub(crate) fn session_agent_process(root: u32) -> Option<u32> {
    session_agent_process_inner(root, true)
}

fn session_agent_process_inner(root: u32, allow_sync_probe: bool) -> Option<u32> {
    let tree = super::processes(None)
        .ok()?
        .into_iter()
        .map(|process| (process.pid, process.parent, process.exe))
        .collect::<Vec<_>>();
    if !crate::status::process_tree::has_session_agent(root, &tree) {
        return None;
    }
    let root_start = super::start_us(root).ok()?;
    let lookup = {
        let mut cache = CACHE.get_or_init(Mutex::default).lock().ok()?;
        cache.lookup(
            root,
            root_start,
            Instant::now(),
            FRESH_TTL,
            STALE_TTL,
            MAX_IN_FLIGHT,
        )
    };
    let members = match lookup {
        ConsoleMembersLookup::Fresh(members) => members,
        ConsoleMembersLookup::StaleOrCold {
            members,
            should_refresh,
        } => {
            if let Some(stale) = members {
                if let Some(candidate) = resolve_candidate(&tree, root, root_start, &stale) {
                    if should_refresh {
                        spawn_refresh(root, root_start);
                    }
                    return Some(candidate);
                }
                if !allow_sync_probe {
                    if should_refresh {
                        spawn_refresh(root, root_start);
                    }
                    return None;
                }
                if !should_refresh {
                    return None;
                }
                probe_and_store(root, root_start)
            } else if !allow_sync_probe {
                if should_refresh {
                    spawn_refresh(root, root_start);
                }
                return None;
            } else if should_refresh {
                probe_and_store(root, root_start)
            } else {
                return None;
            }
        }
    };
    resolve_candidate(&tree, root, root_start, &members)
}

fn resolve_candidate(
    tree: &[(u32, u32, String)],
    root: u32,
    root_start: u64,
    members: &[(u32, u64)],
) -> Option<u32> {
    if !members.contains(&(root, root_start)) {
        return None;
    }
    let candidate = crate::status::process_tree::session_agent_in_console(
        root,
        tree,
        |pid| super::start_us(pid).ok(),
        |pid| super::start_us(pid).is_ok_and(|start| members.contains(&(pid, start))),
    )?;
    (super::start_us(root).ok() == Some(root_start)).then_some(candidate)
}

struct InFlightGuard {
    root: u32,
    root_start: u64,
    armed: bool,
}

impl InFlightGuard {
    fn new(root: u32, root_start: u64) -> Self {
        Self {
            root,
            root_start,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed
            && let Some(mutex) = CACHE.get()
            && let Ok(mut cache) = mutex.lock()
        {
            cache.abort(self.root, self.root_start);
        }
    }
}

fn spawn_refresh(root: u32, root_start: u64) {
    let mut guard = InFlightGuard::new(root, root_start);
    let spawned = std::thread::Builder::new()
        .name("win-fg-probe".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let _ = probe_and_store(root, root_start);
        });
    if spawned.is_ok() {
        // Ownership of the in-flight slot transfers to `probe_and_store` in the worker thread.
        guard.disarm();
    }
}

fn probe_and_store(root: u32, root_start: u64) -> Vec<(u32, u64)> {
    let mut guard = InFlightGuard::new(root, root_start);
    let members: Vec<_> = probe(root)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pid| super::start_us(pid).ok().map(|start| (pid, start)))
        .collect();
    if let Ok(mut cache) = CACHE.get_or_init(Mutex::default).lock() {
        let changed = cache.finish(root, root_start, Instant::now(), members.clone());
        guard.disarm();
        if changed {
            FOREGROUND_SWR_REV.fetch_add(1, Ordering::Relaxed);
        }
    }
    members
}

fn probe(root: u32) -> io::Result<Vec<u32>> {
    let mut command = krill_proto::os::background_command(std::env::current_exe()?);
    command
        .args(["--console-members", &root.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = crate::child::spawn(&mut command)?;
    let output = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let mut output = crate::child::PipeReader::new(output)?;
    let mut bytes = Vec::new();
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        let mut buffer = [0; 4096];
        match output.read(&mut buffer) {
            Ok(0) => {}
            Ok(n) => bytes.extend_from_slice(buffer.get(..n).ok_or(io::ErrorKind::InvalidData)?),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        if bytes.len() > MAX_PROBE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::ErrorKind::NotFound.into());
            }
            // The finite helper writes less than the cap before exiting; drain any remaining
            // bytes without failing on transient `WouldBlock`.
            let drain_deadline = deadline.min(Instant::now() + DRAIN_BUDGET);
            drain_pipe_nonblocking(&mut output, &mut bytes, MAX_PROBE_BYTES, drain_deadline)?;
            return String::from_utf8(bytes)
                .map_err(|_| io::ErrorKind::InvalidData)?
                .lines()
                .map(|line| line.parse().map_err(|_| io::ErrorKind::InvalidData.into()))
                .collect();
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn run_probe(pid: u32) -> ExitCode {
    // AttachConsole may replace standard handles. Pin the inherited output pipe
    // before attachment, so probing never writes PID text into the user's terminal.
    let output = io::stdout().as_handle().try_clone_to_owned();
    match (output, console_members(pid)) {
        (Ok(output), Ok(members)) => {
            let mut output = std::fs::File::from(output);
            for member in members {
                if writeln!(output, "{member}").is_err() {
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        _ => ExitCode::FAILURE,
    }
}

fn console_members(pid: u32) -> io::Result<Vec<u32>> {
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GetConsoleProcessList, SetConsoleCtrlHandler,
    };
    // SAFETY: this dedicated helper owns no sessions and may detach its own console.
    unsafe { FreeConsole() };
    // The holder no longer passes down an ignored Ctrl+C. A user's Ctrl+C in the session
    // must not end this probe while it is attached there.
    // SAFETY: a NULL handler only sets this helper's own Ctrl+C ignore flag.
    unsafe { SetConsoleCtrlHandler(None, 1) };
    // SAFETY: attaches only this short-lived helper, never the daemon or holder.
    if unsafe { AttachConsole(pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut members = vec![0; 256];
    loop {
        let capacity = u32::try_from(members.len()).map_err(|_| io::ErrorKind::InvalidData)?;
        // SAFETY: members is writable for capacity u32 values.
        let count = unsafe { GetConsoleProcessList(members.as_mut_ptr(), capacity) };
        if count == 0 {
            return Err(io::Error::last_os_error());
        }
        if count > 4096 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if count <= capacity {
            members.truncate(usize::try_from(count).map_err(|_| io::ErrorKind::InvalidData)?);
            return Ok(members);
        }
        members.resize(
            usize::try_from(count).map_err(|_| io::ErrorKind::InvalidData)?,
            0,
        );
    }
}
