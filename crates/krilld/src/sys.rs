//! krilld의 unsafe 전부: libc FFI와 커널 이벤트 대기. OS별 구현은 `macos`·`linux`·`windows` 하위 모듈이다.
#![cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "getpeereid·LOCAL_PEERPID·proc_pidinfo·proc_listallpids·getpwuid_r은 libc에만 있다(rustix의 피어 자격 조회는 Linux 전용, T2-C2. passwd·libproc 조회는 rustix에 없음). rustix kevent는 unsafe API다"
    )
)]
#![cfg_attr(
    windows,
    expect(
        unsafe_code,
        reason = "Toolhelp·psapi·토큰 SID·WSAIoctl(SIO_AF_UNIX_GETPEERPID)·DPAPI는 windows-sys FFI뿐이다(OWE-833)"
    )
)]

#[cfg(unix)]
use std::ffi::{CStr, c_char};
use std::io;
#[cfg(unix)]
use std::mem::MaybeUninit;
#[cfg(unix)]
use std::ptr;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// 네이티브 설치 Claude Code는 실행 파일이 `…/claude/versions/<버전>`이라 커널의 짧은 이름이
/// 버전 번호(`2.1.309`)다. 그 경로면 `claude`로 바꿔 이름만 보는 에이전트 감지가 놓치지 않게 한다.
/// 숫자로 시작하는 이름에서만 경로를 조회해 평소 폴링 비용을 늘리지 않는다.
#[cfg(unix)]
fn versioned_agent_name(
    name: String,
    exe: impl FnOnce() -> io::Result<std::path::PathBuf>,
) -> String {
    if !name.starts_with(|c: char| c.is_ascii_digit()) {
        return name;
    }
    let Ok(exe) = exe() else {
        return name;
    };
    let mut dirs = exe.ancestors().skip(1).map(std::path::Path::file_name);
    if dirs.next() == Some(Some("versions".as_ref()))
        && dirs.next() == Some(Some("claude".as_ref()))
    {
        "claude".to_owned()
    } else {
        name
    }
}

/// UTC cron calendar fields `[분, 시, 일, 월(1~12), 요일(일=0)]`, independent of process timezone and daylight saving.
/// 그레고리력 날짜 계산(Howard Hinnant `civil_from_days`)이라 OS 호출이 없다.
#[expect(
    clippy::unnecessary_wraps,
    reason = "호출자가 실패를 견디는 시그니처(예전 gmtime_r 판)"
)]
pub(crate) fn cron_calendar(seconds: u64) -> io::Result<[u32; 5]> {
    let days = seconds / 86_400;
    let rem = seconds % 86_400;
    let minute = rem / 60 % 60;
    let hour = rem / 3_600;
    let weekday = (days + 4) % 7; // 1970-01-01은 목요일
    // 0000-03-01 기준 일수. 400년 주기(146,097일) 안에서 연·월·일을 구한다.
    let z = days + 719_468;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    Ok([minute, hour, day, month, weekday].map(|v| u32::try_from(v).unwrap_or(u32::MAX)))
}

/// `LOCAL_PEERTOKEN`이 돌려주는 감사 토큰 바이트 수(`audit_token_t` 8×u32).
pub const AUDIT_TOKEN_LEN: usize = 32;

/// UDS 피어의 코드서명 검증 결과(MK-096). 서명(ad hoc 포함)이 있고 식별자가 읽히면 유효하다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeSign {
    pub valid: bool,
    pub identifier: Option<String>,
    pub team: Option<String>,
}

impl CodeSign {
    /// 검증 실패·미서명. 전체 권한을 주지 않는다.
    pub fn invalid() -> Self {
        Self {
            valid: false,
            identifier: None,
            team: None,
        }
    }
}

/// 현재 사용자의 passwd 항목. login(1)이 HOME·USER·LOGNAME·SHELL을 채우는 출처와 같다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: Vec<u8>,
    pub home: Vec<u8>,
    pub shell: Vec<u8>,
}

/// `Toolhelp` 스냅숏의 한 항목.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessEntry {
    pub(crate) pid: u32,
    pub(crate) parent: u32,
    /// 실행 파일 이름(경로 없이, 예: `node.exe`).
    pub(crate) exe: String,
}

/// `Toolhelp` 스냅숏 캐시. 이미 종료된 부모 PID(`explorer.exe`의 옛 `userinit.exe` 등) 조회가
/// 신선한 스냅숏을 매 소켓 연결마다 무효화하지 않게 한다.
#[cfg(any(windows, test))]
pub(crate) struct ProcessCache {
    at: std::time::Instant,
    list: Vec<ProcessEntry>,
    absent: std::collections::HashSet<u32>,
}

#[cfg(any(windows, test))]
impl ProcessCache {
    pub(crate) fn query(
        slot: &mut Option<Self>,
        pid: Option<u32>,
        ttl: std::time::Duration,
        now: std::time::Instant,
        exists: impl FnOnce(u32) -> bool,
        take_snapshot: impl FnOnce() -> io::Result<Vec<ProcessEntry>>,
    ) -> io::Result<Vec<ProcessEntry>> {
        let need_refresh = match slot.as_ref() {
            None => true,
            Some(c) if now.saturating_duration_since(c.at) >= ttl => true,
            Some(c) => match pid {
                None => false,
                Some(p) if c.list.iter().any(|e| e.pid == p) => false,
                Some(p) if c.absent.contains(&p) => return Ok(Vec::new()),
                Some(p) if !exists(p) => return Ok(Vec::new()),
                Some(_) => true,
            },
        };
        if need_refresh {
            let list = take_snapshot()?;
            let mut absent = std::collections::HashSet::new();
            if let Some(p) = pid
                && !list.iter().any(|e| e.pid == p)
            {
                absent.insert(p);
            }
            *slot = Some(Self {
                at: now,
                list,
                absent,
            });
        }
        let list = slot.as_ref().map(|c| c.list.as_slice()).unwrap_or_default();
        Ok(match pid {
            Some(p) => list.iter().filter(|e| e.pid == p).cloned().collect(),
            None => list.to_vec(),
        })
    }
}

/// Bounded stale-while-revalidate cache for Windows console member probes.
/// Callers hold the cache lock only during `lookup`/`finish`/`abort`, never across subprocess I/O.
#[cfg(any(windows, test))]
type ConsoleMembersEntry = (u64, std::time::Instant, Vec<(u32, u64)>);

#[cfg(any(windows, test))]
#[derive(Default)]
pub(crate) struct ConsoleMembersCache {
    entries: std::collections::BTreeMap<u32, ConsoleMembersEntry>,
    in_flight: std::collections::BTreeSet<(u32, u64)>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConsoleMembersLookup {
    Fresh(Vec<(u32, u64)>),
    StaleOrCold {
        members: Option<Vec<(u32, u64)>>,
        should_refresh: bool,
    },
}

#[cfg(any(windows, test))]
impl ConsoleMembersCache {
    pub(crate) fn lookup(
        &mut self,
        root: u32,
        root_start: u64,
        now: std::time::Instant,
        fresh_ttl: std::time::Duration,
        stale_ttl: std::time::Duration,
        max_in_flight: usize,
    ) -> ConsoleMembersLookup {
        self.entries
            .retain(|_, (_, at, _)| now.saturating_duration_since(*at) < stale_ttl);
        let matching = self
            .entries
            .get(&root)
            .filter(|(start, _, _)| *start == root_start);
        if let Some((_, at, members)) = matching
            && now.saturating_duration_since(*at) < fresh_ttl
        {
            return ConsoleMembersLookup::Fresh(members.clone());
        }
        let members = matching.map(|(_, _, members)| members.clone());
        let key = (root, root_start);
        let should_refresh = !self.in_flight.contains(&key)
            && self.in_flight.len() < max_in_flight
            && self.in_flight.insert(key);
        ConsoleMembersLookup::StaleOrCold {
            members,
            should_refresh,
        }
    }

    pub(crate) fn finish(
        &mut self,
        root: u32,
        root_start: u64,
        now: std::time::Instant,
        members: Vec<(u32, u64)>,
    ) -> bool {
        self.in_flight.remove(&(root, root_start));
        let changed = self
            .entries
            .get(&root)
            .is_none_or(|(start, _, prev)| *start != root_start || *prev != members);
        self.entries.insert(root, (root_start, now, members));
        changed
    }

    pub(crate) fn abort(&mut self, root: u32, root_start: u64) {
        self.in_flight.remove(&(root, root_start));
    }
}

/// Drains a non-blocking pipe after a finite helper exits. Unlike `Read::read_to_end`, this
/// tolerates `WouldBlock` (e.g. a transiently duplicated write handle on Windows) up to
/// `drain_deadline` and enforces `max_bytes` before growing `bytes`.
#[cfg(any(windows, test))]
pub(crate) fn drain_pipe_nonblocking<R: io::Read>(
    reader: &mut R,
    bytes: &mut Vec<u8>,
    max_bytes: usize,
    drain_deadline: std::time::Instant,
) -> io::Result<()> {
    let mut buffer = [0u8; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let slice = buffer.get(..n).ok_or(io::ErrorKind::InvalidData)?;
                if bytes.len().saturating_add(slice.len()) > max_bytes {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                bytes.extend_from_slice(slice);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= drain_deadline {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(e) => return Err(e),
        }
    }
}

/// 에이전트 셸 복귀 래퍼(`agent::PREFLIGHT`, `set +m`)는 에이전트를 루트와 같은 프로세스 그룹에 둔다.
/// `root` 그룹에 속한 직계 자식이 하나뿐이면 그 PID. 작업 제어가 켜진 셸의 작업은 그룹이 달라 빠진다.
#[cfg(unix)]
pub(crate) fn wrapped_child(root: u32) -> Option<u32> {
    let group = |pid: u32| {
        let pid = rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?;
        rustix::process::getpgid(Some(pid)).ok()
    };
    let leader = group(root)?;
    let mut same = child_pids(root)
        .ok()?
        .into_iter()
        .filter(|&pid| group(pid) == Some(leader));
    match (same.next(), same.next()) {
        (Some(child), None) => Some(child),
        _ => None,
    }
}

/// `getpwuid_r(getuid())`. 버퍼가 모자라면(ERANGE) 1MiB까지 늘려 다시 묻는다.
#[cfg(unix)]
pub fn user() -> io::Result<User> {
    let uid = rustix::process::getuid().as_raw();
    let mut buf = vec![0 as c_char; 1_024];
    let mut pw = MaybeUninit::<libc::passwd>::uninit();
    loop {
        let mut found: *mut libc::passwd = ptr::null_mut();
        // SAFETY: `pw`·`buf`·`found`는 이 함수가 가진 유효한 쓰기 위치이고 `buf.len()`이 `buf`의 실제 길이다.
        let r = unsafe {
            libc::getpwuid_r(
                uid,
                pw.as_mut_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &raw mut found,
            )
        };
        match r {
            0 if found.is_null() => return Err(io::ErrorKind::NotFound.into()),
            0 => break,
            libc::ERANGE if buf.len() < 1 << 20 => buf.resize(buf.len().saturating_mul(2), 0),
            e => return Err(io::Error::from_raw_os_error(e)),
        }
    }
    // SAFETY: getpwuid_r이 0을 돌려주고 `found`가 null이 아니면 `pw`를 채운 것이다.
    let pw = unsafe { pw.assume_init_ref() };
    // SAFETY: 세 필드 모두 getpwuid_r이 채운 값이고 `buf`는 아직 살아 있다.
    let name = unsafe { field(pw.pw_name) };
    // SAFETY: 위와 같다.
    let home = unsafe { field(pw.pw_dir) };
    // SAFETY: 위와 같다.
    let shell = unsafe { field(pw.pw_shell) };
    Ok(User { name, home, shell })
}

/// passwd 문자열 필드를 복사한다(빈 값은 null일 수 있다).
///
/// # Safety
///
/// `p`는 null이거나, 읽는 동안 살아 있는 NUL 종료 문자열을 가리켜야 한다.
#[cfg(unix)]
unsafe fn field(p: *const c_char) -> Vec<u8> {
    if p.is_null() {
        return Vec::new();
    }
    // SAFETY: 호출자 계약대로 null이 아닌 `p`는 살아 있는 NUL 종료 문자열이다.
    unsafe { CStr::from_ptr(p) }.to_bytes().to_vec()
}

/// 활성 비루프백 IPv4 인터페이스. getifaddrs 목록은 이 함수 안에서만 빌리고 반드시 반환한다.
#[cfg(unix)]
pub(crate) fn ipv4_interfaces() -> io::Result<Vec<(String, std::net::Ipv4Addr)>> {
    let mut head = ptr::null_mut();
    // SAFETY: head는 getifaddrs가 목록 포인터를 쓸 유효한 위치다.
    if unsafe { libc::getifaddrs(&raw mut head) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut cursor = head;
    let mut out = Vec::new();
    while !cursor.is_null() {
        // SAFETY: 성공한 getifaddrs 목록이며 freeifaddrs 전까지 유효하다.
        let entry = unsafe { &*cursor };
        if !entry.ifa_addr.is_null()
            && !entry.ifa_name.is_null()
            && entry.ifa_flags & u32::try_from(libc::IFF_UP).unwrap_or(0) != 0
        {
            // SAFETY: ifa_addr는 해당 목록 노드에 속한 유효한 sockaddr다.
            let address = unsafe { &*entry.ifa_addr };
            if i32::from(address.sa_family) == libc::AF_INET {
                // SAFETY: AF_INET 주소이므로 sockaddr_in 크기·정렬을 갖는다.
                let ipv4 = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
                let ip = std::net::Ipv4Addr::from(ipv4.sin_addr.s_addr.to_ne_bytes());
                if !ip.is_loopback() && !ip.is_unspecified() {
                    // SAFETY: ifa_name은 freeifaddrs 전까지 유효한 NUL 종료 문자열이다.
                    let name = unsafe { CStr::from_ptr(entry.ifa_name) }
                        .to_string_lossy()
                        .into_owned();
                    out.push((name, ip));
                }
            }
        }
        cursor = entry.ifa_next;
    }
    // SAFETY: head는 이번 getifaddrs 호출이 반환했고 아직 해제하지 않았다.
    unsafe { libc::freeifaddrs(head) };
    Ok(out)
}

/// PTY 마스터의 전경 프로세스 그룹 ID(`tcgetpgrp`). 그룹이 없거나(0) 실패하면 `None`.
#[cfg(unix)]
pub(crate) fn tcgetpgrp(fd: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: `fd`는 호출 동안 살아 있는 유효한 파일 디스크립터다.
    let pgrp = unsafe { libc::tcgetpgrp(fd.as_raw_fd()) };
    (pgrp > 0).then(|| u32::try_from(pgrp).ok()).flatten()
}

#[cfg(unix)]
static STOP_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(unix)]
fn stop_signal_pipe() -> std::io::Result<(std::io::PipeReader, std::io::PipeWriter)> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    let (reader, writer) = std::io::pipe()?;
    let flags = fcntl_getfl(&writer)?;
    fcntl_setfl(&writer, flags | OFlags::NONBLOCK)?;
    Ok((reader, writer))
}

#[cfg(unix)]
fn wait_for_stop_byte(mut reader: impl std::io::Read) -> bool {
    let mut buf = [0u8; 1];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return false,
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// SIGTERM·SIGINT를 받으면 `done` 채널을 깨워 main이 `RunGuard`를 정상 정리하고 종료하게 한다.
#[cfg(unix)]
pub fn notify_on_stop_signal(done: std::sync::mpsc::Sender<()>) {
    use std::os::fd::IntoRawFd as _;
    use std::sync::atomic::Ordering;
    extern "C" fn on_signal(_: libc::c_int) {
        let fd = STOP_PIPE.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = 1u8;
            // SAFETY: write(2)는 async-signal-safe이며 실패해도 무시하므로 panic하지 않는다(U10).
            unsafe {
                libc::write(fd, (&raw const byte).cast(), 1);
            }
        }
    }
    let Ok((reader, writer)) = stop_signal_pipe() else {
        return;
    };
    let raw_writer = writer.into_raw_fd();
    if STOP_PIPE
        .compare_exchange(-1, raw_writer, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        // SAFETY: 방금 into_raw_fd로 꺼낸 fd이며 전역에 저장되지 않았다.
        unsafe {
            libc::close(raw_writer);
        }
        return;
    }
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: `on_signal`은 원자 읽기와 write(2)만 수행하는 async-signal-safe 핸들러다.
        unsafe {
            libc::signal(sig, on_signal as *const () as libc::sighandler_t);
        }
    }
    std::thread::Builder::new()
        .name("sig-stop".to_owned())
        .stack_size(64 * 1024)
        .spawn(move || {
            if wait_for_stop_byte(reader) {
                krill_proto::error_reporting::runs::mark_clean_active();
                done.send(()).ok();
            }
        })
        .ok();
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn process_args_reads_a_childs_argv() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let args = super::process_args(child.id());
        child.kill().ok();
        child.wait().ok();
        assert_eq!(args.unwrap(), ["sleep", "30"]);
    }

    #[test]
    fn stop_signal_pipe_sets_cloexec_and_nonblocking_writer() {
        use rustix::fs::{OFlags, fcntl_getfl};
        use rustix::io::{FdFlags, fcntl_getfd};
        let (reader, writer) = super::stop_signal_pipe().unwrap();
        assert!(fcntl_getfd(&reader).unwrap().contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfd(&writer).unwrap().contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfl(&writer).unwrap().contains(OFlags::NONBLOCK));
    }

    #[test]
    fn wait_for_stop_byte_retries_interrupted_and_ignores_eof() {
        struct ScriptedRead<'a>(&'a [std::io::Result<u8>]);
        impl std::io::Read for ScriptedRead<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let Some((first, rest)) = self.0.split_first() else {
                    return Ok(0);
                };
                self.0 = rest;
                match first {
                    Ok(byte) => {
                        if let Some(slot) = buf.first_mut() {
                            *slot = *byte;
                        }
                        Ok(1)
                    }
                    Err(e) => Err(std::io::Error::from(e.kind())),
                }
            }
        }

        let interrupted_then_byte = [
            Err(std::io::Error::from(std::io::ErrorKind::Interrupted)),
            Ok(1),
        ];
        assert!(super::wait_for_stop_byte(ScriptedRead(
            &interrupted_then_byte
        )));

        let interrupted_then_eof = [Err(std::io::Error::from(std::io::ErrorKind::Interrupted))];
        assert!(!super::wait_for_stop_byte(ScriptedRead(
            &interrupted_then_eof
        )));
    }
}

#[cfg(test)]
mod cache_tests {
    use std::time::{Duration, Instant};

    use super::{ProcessCache, ProcessEntry};

    fn entry(pid: u32, parent: u32, exe: &str) -> ProcessEntry {
        ProcessEntry {
            pid,
            parent,
            exe: exe.to_owned(),
        }
    }

    #[test]
    fn dead_parent_pid_does_not_invalidate_fresh_process_snapshot() {
        let t0 = Instant::now();
        let ttl = Duration::from_millis(500);
        let mut cache = None;
        let mut snapshots = 0_usize;

        let got = ProcessCache::query(
            &mut cache,
            Some(4500),
            ttl,
            t0,
            |_| unreachable!("initial load snapshots unconditionally"),
            || {
                snapshots += 1;
                Ok(vec![entry(4500, 3200, "explorer.exe")])
            },
        )
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(snapshots, 1);

        // Exited parent PID 3200 (`exists == false`) must not trigger a new Toolhelp snapshot.
        for ms in [1_u64, 10, 100] {
            let dead = ProcessCache::query(
                &mut cache,
                Some(3200),
                ttl,
                t0 + Duration::from_millis(ms),
                |pid| {
                    assert_eq!(pid, 3200);
                    false
                },
                || panic!("dead PID must not refresh fresh snapshot"),
            )
            .unwrap();
            assert!(dead.is_empty());
        }
        assert_eq!(snapshots, 1);

        // Newly spawned live PID 9000 (`exists == true`, including recycled 3200) refreshes once.
        let spawned = ProcessCache::query(
            &mut cache,
            Some(3200),
            ttl,
            t0 + Duration::from_millis(120),
            |_| true,
            || {
                snapshots += 1;
                Ok(vec![
                    entry(4500, 3200, "explorer.exe"),
                    entry(3200, 4500, "krill.exe"),
                ])
            },
        )
        .unwrap();
        assert_eq!(spawned.len(), 1);
        assert_eq!(snapshots, 2);

        // Zombie handle (`exists == true`, absent from snapshot) refreshes at most once per TTL.
        for _ in 0..3 {
            let zombie = ProcessCache::query(
                &mut cache,
                Some(7777),
                ttl,
                t0 + Duration::from_millis(150),
                |_| true,
                || {
                    snapshots += 1;
                    Ok(vec![entry(4500, 3200, "explorer.exe")])
                },
            )
            .unwrap();
            assert!(zombie.is_empty());
        }
        assert_eq!(snapshots, 3);
    }

    #[test]
    fn console_members_cache_deduplicates_in_flight_serves_stale_and_invalidates_pid_reuse() {
        use super::{ConsoleMembersCache, ConsoleMembersLookup};
        let t0 = Instant::now();
        let fresh = Duration::from_secs(2);
        let stale = Duration::from_secs(15);
        let mut cache = ConsoleMembersCache::default();

        // Cold miss claims refresh once; concurrent lookup for same (root, start) deduplicates.
        assert_eq!(
            cache.lookup(100, 10, t0, fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: true,
            }
        );
        assert_eq!(
            cache.lookup(100, 10, t0, fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: false,
            }
        );
        // Max in-flight cap bounds concurrent spawns across distinct roots.
        assert_eq!(
            cache.lookup(200, 20, t0, fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: true,
            }
        );
        assert_eq!(
            cache.lookup(300, 30, t0, fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: false,
            }
        );
        cache.abort(200, 20);
        assert_eq!(
            cache.lookup(300, 30, t0, fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: true,
            }
        );
        cache.abort(300, 30);

        // Finishing stores fresh entry and reports change.
        assert!(cache.finish(100, 10, t0, vec![(100, 10), (101, 11)]));
        assert_eq!(
            cache.lookup(100, 10, t0 + Duration::from_secs(1), fresh, stale, 2),
            ConsoleMembersLookup::Fresh(vec![(100, 10), (101, 11)])
        );

        // Past fresh_ttl but within stale_ttl returns stale members immediately and schedules once.
        assert_eq!(
            cache.lookup(100, 10, t0 + Duration::from_secs(3), fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: Some(vec![(100, 10), (101, 11)]),
                should_refresh: true,
            }
        );
        assert_eq!(
            cache.lookup(100, 10, t0 + Duration::from_secs(3), fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: Some(vec![(100, 10), (101, 11)]),
                should_refresh: false,
            }
        );
        // Identical result reports unchanged.
        assert!(!cache.finish(
            100,
            10,
            t0 + Duration::from_secs(3),
            vec![(100, 10), (101, 11)],
        ));

        // Recycled PID with a different start timestamp never receives the old process's members.
        assert_eq!(
            cache.lookup(100, 99, t0 + Duration::from_secs(4), fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: true,
            }
        );
        cache.abort(100, 99);

        // Past stale_ttl evicts the entry completely.
        assert_eq!(
            cache.lookup(100, 10, t0 + Duration::from_secs(20), fresh, stale, 2),
            ConsoleMembersLookup::StaleOrCold {
                members: None,
                should_refresh: true,
            }
        );
    }

    #[test]
    fn drain_pipe_nonblocking_tolerates_would_block_and_enforces_cap() {
        use super::drain_pipe_nonblocking;
        use std::io;
        struct ScriptedReader {
            steps: std::collections::VecDeque<io::Result<&'static [u8]>>,
        }
        impl io::Read for ScriptedReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.steps.pop_front() {
                    Some(Ok(chunk)) => {
                        let n = chunk.len().min(buf.len());
                        buf[..n].copy_from_slice(&chunk[..n]);
                        Ok(n)
                    }
                    Some(Err(err)) => Err(err),
                    None => Err(io::ErrorKind::WouldBlock.into()),
                }
            }
        }

        let mut reader = ScriptedReader {
            steps: std::collections::VecDeque::from([
                Ok(&b"100\n"[..]),
                Err(io::ErrorKind::WouldBlock.into()),
                Ok(&b"200\n"[..]),
                Err(io::ErrorKind::WouldBlock.into()),
            ]),
        };
        let mut bytes = Vec::new();
        drain_pipe_nonblocking(
            &mut reader,
            &mut bytes,
            64,
            Instant::now() + Duration::from_millis(10),
        )
        .unwrap();
        assert_eq!(bytes, b"100\n200\n");

        let mut huge = ScriptedReader {
            steps: std::collections::VecDeque::from([Ok(&b"1234567890"[..])]),
        };
        let mut capped = Vec::new();
        let err = drain_pipe_nonblocking(
            &mut huge,
            &mut capped,
            5,
            Instant::now() + Duration::from_millis(10),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
