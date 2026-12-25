//! 앱·`krill`가 krilld에 붙는 길(MK-025): 소켓 위치, 없으면 데몬 기동, Hello 협상. launchd plist 생성도 여기 있다.
//!
//! # 기동 경로
//!
//! - **개발 빌드(ad hoc 서명)**: 실행 파일 옆의 `krill-holder --detach <krilld> <소켓>`을 std `Command`(macOS에서는
//!   `posix_spawn`)로 띄운다. holder가 `--detach`를 보고 스스로 `setsid`해 띄운 쪽의 제어 터미널·프로세스
//!   그룹에서 떨어진다. TCC 귀속은 띄운 앱을 따라가 불안정하다(T2 §3.4 기동 경로 4).
//! - **서명·정식 설치 빌드**: [`holder_plist`]로 만든 launchd 비지속 잡(`RunAtLoad=true`, `KeepAlive=false`)을
//!   `~/Library/LaunchAgents/dev.krill.app.holder.plist`에 등록해 로그인·부팅 시 자동 기동하고, 콜드 스타트 시
//!   `launchctl bootstrap gui/<uid>`로 띄운다(Windows는 `HKCU\...\Run`에 `--bootstrap` 등록). launchd가 띄운
//!   holder는 자기 `setsid` 금지(CONVENTIONS A1)라 plist에는 `--detach`가 없다.
//!
//! 단일 인스턴스는 krilld의 소켓 락(MK-022)과 holder가 쥔 listen 소켓(OWE-491)이 보장한다. holder가 살아 있으면
//! krilld가 재기동 중이어도 소켓이 연결을 받아 두므로(`ConnectionRefused`가 아님) holder를 새로 띄우지 않는다.
//! 여기서는 앱과 `krill`가 동시에 기동하다 holder를 둘 띄우지 않도록 `<소켓>.launch` flock 아래에서 다시 확인하고 띄운다.
//! 다시 확인할 때도 Hello 전에 닫히면(업그레이드·재기동 전환) 띄우지 않고 핸드셰이크만 다시 해 다음 krilld를 기다린다.
//!
//! # 업그레이드 (MK-062)
//!
//! 앱은 붙은 krilld의 `ServerHello.build`가 자기 빌드보다 오래됐으면 [`upgrade`]로 교체를 요청한다. krilld는 holder를
//! 새 바이너리로 exec 핸드오프하고 다음 krilld 경로를 바꾼 뒤 끝난다. holder가 새 krilld를 바로 띄워 세션을 넘긴다
//! (세대 공존 없음 → 고아 데몬 0). 새 빌드의 krilld에 구 앱(N-1)이 붙으면 아무것도 요청하지 않는다(다운그레이드 금지).
//! Windows는 활성 세션의 holder를 유지하고 krilld만 교체한다. 이를 보장하지 않는 구 데몬에는
//! Upgrade를 보내지 않는다. 구 런타임은 OS 재시작 등으로 자연 종료된 뒤 새 바이너리로 기동된다.
//!
//! # 끊김과 재연결 (MK-026)
//!
//! - 앱은 [`heartbeat_hello`]로 붙은 감시 연결 하나를 들고 [`wait_responsive`]로 막혀 있다. 2초마다 ping을
//!   보내 EOF 없이 멈춘 krilld도 안다(미지원 데몬에는 기존 EOF 감시로 동작한다). krilld가 죽으면 커널이 소켓을
//!   닫아 바로 EOF가 난다. holder만 죽으면 재결합 소켓 준비 뒤 `Orphan` 프레임으로 깨운다(유휴 웨이크업 0).
//! - 끊기면 [`reconnect_until`]이 50ms에서 두 배씩(상한 500ms) 간격으로 [`connect`]한다(포기하지 않음). holder가
//!   살아 있으면 연결은 backlog에서 krilld를 기다렸다 붙는다. 고아 상태도 초기 감시 프레임으로 확인해 holder를
//!   다시 띄운다. 앱 없이 실행한 `krill`도 같은 경로로 복구한다.

mod autostart;

use crate::os::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use crate::os::net::UnixStream;
pub use autostart::{ensure_autostart, is_autostart_registered};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{DirBuilder, OpenOptions, TryLockError};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::control::{
    FEAT_UPGRADE, FEAT_WINDOWS_UPGRADE, Reply, Request, Upgrade, Upgraded, is_newer,
};
use crate::ipc::{self, ClientHello, ClientRole, Negotiated, ServerHello};
use crate::screen::Msg as _;

/// 감시 연결에만 초기 holder 상태와 상실 통보를 보낸다. 기존 Hello DTO는 바꾸지 않는다.
pub const FEAT_HOLDER_WATCH: u64 = 1 << 7;
/// holder 아래에서 뜬 krilld가 소켓 락을 못 잡고 인계 상대(고아 krilld)도 없을 때의 종료 코드(OWE-589).
/// 이미 건강한 데몬이 떠 있는 중복 기동이다. 정상(0)·실패(1)·인자 오류(2)와 구별해 holder가 재기동 없이
/// 끝낸다. 직접 실행한 krilld는 MK-022대로 0으로 끝낸다.
pub const KRILLD_DUPLICATE: u8 = 3;
/// holder 아래에서 뜬 krilld가 고아 krilld에게서 세션을 넘겨받지 못하고 끝날 때의 종료 코드. 상대를 기다리느라 1초
/// 넘게 살았어도 holder는 뜨자마자 죽은 것으로 세어 백오프한다. 바로 다시 띄우면 시도마다 고아의 리더가 멈추고
/// 세션 없는 holder는 포기하지 못한다. 이 코드를 모르는 holder는 일반 실패로 본다.
pub const KRILLD_HANDOVER_FAILED: u8 = 4;
/// holder 아래에서 뜬 krilld가 재시도해도 풀리지 않는 설정·경로·권한 오류로 리스너를 열지 못했을 때의 종료 코드.
/// 살아있는 세션이 없는 holder는 5회 반복 재기동 대신 즉시 종료한다.
pub const KRILLD_FATAL_CONFIG: u8 = 5;
/// EOF 없이 멈춘 데몬을 감지하는 감시 연결 확장(OWE-586, ARCHITECTURE §4.3).
pub const FEAT_HEARTBEAT: u64 = 1 << 45;
/// 데몬→클라이언트 holder 상태 프레임(ARCHITECTURE §4.3).
pub const HOLDER_STATUS: u8 = 0x29;
/// 감시 연결 ping/pong kind. 값은 영구다.
pub const PING: u8 = 0x43;
pub const PONG: u8 = 0x63;
/// 정상 응답 뒤 다음 ping까지의 간격. 세션 수와 무관하게 앱당 감시 연결 하나다.
pub const INTERVAL: Duration = Duration::from_secs(2);
/// PONG를 이만큼 연속으로 놓치면 데몬이 멈춘 것으로 본다(멈춘 데몬 감지는 `MISSES × PROBE` 안에 끝난다).
const MISSES: u32 = 2;

/// 감시 연결용 Hello에 ping/pong 지원을 더한다. 구 Hello fixture는 유지한다.
pub fn heartbeat_hello(role: ClientRole, name: &str) -> ClientHello {
    ClientHello {
        features: FEAT_HOLDER_WATCH | FEAT_HEARTBEAT,
        ..watch_hello(role, name)
    }
}

/// 감시 연결인지(화면·제어 연결이 아님). holder 상태 읽기와 감시 전용 판정에 쓴다.
fn is_watch(features: u64) -> bool {
    features & FEAT_HOLDER_WATCH != 0 && features & !(FEAT_HOLDER_WATCH | FEAT_HEARTBEAT) == 0
}

/// 감시 연결 PING 한 프레임. `nonce`는 PONG 되돌림 확인용이다.
pub fn ping(nonce: u64) -> Result<Vec<u8>, ipc::Error> {
    ipc::encode(PING, &nonce)
}

/// 받은 PING의 nonce. kind가 다르면 오류다.
pub fn ping_nonce(kind: u8, body: &[u8]) -> Result<u64, ipc::Error> {
    ipc::decode(PING, kind, body)
}

/// PING에 대한 답 한 프레임. `nonce`는 받은 그대로 되돌린다.
pub fn pong(nonce: u64) -> Result<Vec<u8>, ipc::Error> {
    ipc::encode(PONG, &nonce)
}

/// 받은 PONG의 nonce. kind가 다르면 오류다.
pub fn pong_nonce(kind: u8, body: &[u8]) -> Result<u64, ipc::Error> {
    ipc::decode(PONG, kind, body)
}

/// 협상한 감시 연결의 응답을 확인한다. 미지원 데몬에는 ping을 보내지 않고 기존 EOF 감시를 쓴다.
/// 응답 제한은 입력 ACK와 같은 PROBE이며, 실패한 연결은 호출자가 버리고 다시 붙어야 한다.
pub fn wait_responsive(stream: &mut UnixStream, features: u64) -> io::Result<()> {
    if features & FEAT_HEARTBEAT == 0 {
        wait_closed(stream);
        return Ok(());
    }
    watch_for(stream, INTERVAL, crate::input::PROBE)
}

fn watch_for(stream: &mut UnixStream, interval: Duration, probe: Duration) -> io::Result<()> {
    watch_for_with(stream, interval, probe, || {})
}

fn watch_for_with(
    stream: &mut UnixStream,
    interval: Duration,
    probe: Duration,
    mut before_read: impl FnMut(),
) -> io::Result<()> {
    stream.set_write_timeout(Some(probe))?;
    let mut nonce = 0u64;
    stream.write_all(&ping(nonce)?)?;
    let mut pending = true;
    let mut missed = 0u32;
    let mut deadline = Instant::now()
        .checked_add(probe)
        .ok_or(io::ErrorKind::TimedOut)?;
    loop {
        before_read();
        let mut reader = DeadlineRead {
            stream,
            deadline,
            read: 0,
        };
        let frame = ipc::read_frame(&mut reader);
        let consumed = reader.read;
        match frame {
            Ok(Some((kind, body))) if kind == HOLDER_STATUS => {
                if HolderStatus::decode(kind, &body)? == HolderStatus::Orphan {
                    return Ok(());
                }
            }
            Ok(Some((kind, body))) if pending && kind == PONG => {
                let echoed = pong_nonce(kind, &body)?;
                if echoed != nonce {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                pending = false;
                missed = 0;
                deadline = Instant::now()
                    .checked_add(interval)
                    .ok_or(io::ErrorKind::TimedOut)?;
            }
            // 부하가 큰 PC에서는 멀쩡한 데몬의 PONG도 한 번쯤 늦는다. 한 번 놓친 것으로 연결을 끊으면 사이드바가
            // 재연결로 깜빡이고 알림·계정 폴링이 끊기므로, 연속 `MISSES`번 놓칠 때만 멈춘 것으로 본다.
            Err(e)
                if e.kind() == io::ErrorKind::TimedOut
                    && pending
                    && consumed == 0
                    && missed.saturating_add(1) < MISSES =>
            {
                missed = missed.saturating_add(1);
                deadline = Instant::now()
                    .checked_add(probe)
                    .ok_or(io::ErrorKind::TimedOut)?;
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut && !pending && consumed == 0 => {
                nonce = nonce.wrapping_add(1);
                stream.write_all(&ping(nonce)?)?;
                pending = true;
                deadline = Instant::now()
                    .checked_add(probe)
                    .ok_or(io::ErrorKind::TimedOut)?;
            }
            Ok(None) => return Ok(()),
            Ok(Some(_)) => return Err(io::ErrorKind::InvalidData.into()),
            Err(e) => return Err(e),
        }
    }
}

/// [`ipc::read_frame`]의 길이·`body` 읽기 전체에 같은 마감. 조각 수신·`EINTR`로 마감을 밀지 않는다.
/// 소켓 타임아웃이 잠자기를 포함해 먼저 끝나도 깨어 있는 시계의 남은 시간만큼 다시 기다린다.
/// App Nap 등으로 마감을 넘겨 깨어난 경우에도 커널 버퍼에 이미 도착한 응답·EOF는 비차단 읽기로 확인한다.
struct DeadlineRead<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
    read: usize,
}

impl DeadlineRead<'_> {
    fn try_read_nonblocking(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_nonblocking(true)?;
        let res = loop {
            match self.stream.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                other => break other,
            }
        };
        let restore = self.stream.set_nonblocking(false);
        match res {
            Ok(0) => {
                if buf.is_empty() {
                    restore?;
                }
                Ok(0)
            }
            Ok(n) => {
                restore?;
                self.read = self.read.saturating_add(n);
                Ok(n)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                restore?;
                Err(io::ErrorKind::TimedOut.into())
            }
            Err(e) => {
                restore.ok();
                Err(e)
            }
        }
    }
}

impl io::Read for DeadlineRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining < Duration::from_micros(1) {
                return self.try_read_nonblocking(buf);
            }
            match self.stream.set_read_timeout(Some(remaining)) {
                Ok(()) => {}
                #[cfg(target_os = "macos")]
                Err(e) if e.raw_os_error() == Some(22) => {
                    return self.try_read_nonblocking(buf);
                }
                Err(e) => return Err(e),
            }
            match self.stream.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Ok(n) => {
                    self.read = self.read.saturating_add(n);
                    return Ok(n);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// 감시 연결의 holder 상태. `Orphan`은 인계 소켓 준비가 끝나 새 holder를 띄워도 되는 상태다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HolderStatus {
    Linked,
    Orphan,
    /// holder 없이 직접 띄운 진단용 krilld. 자동 재결합 대상이 아니다.
    Standalone,
}

impl HolderStatus {
    pub fn encode(self) -> Result<Vec<u8>, ipc::Error> {
        ipc::encode(HOLDER_STATUS, &self)
    }

    pub fn decode(kind: u8, body: &[u8]) -> Result<Self, ipc::Error> {
        ipc::decode(HOLDER_STATUS, kind, body)
    }
}

/// 앱 번들 id. 상태 디렉터리 이름과 plist의 `AssociatedBundleIdentifiers`에 쓴다(MK-170, 2026-10-17 오웬 결정).
pub const BUNDLE_ID: &str = "dev.krill.app";
/// holder launchd 잡 이름. 헬퍼는 앱과 다른 고유 identifier(CONVENTIONS A3).
pub const HOLDER_LABEL: &str = "dev.krill.app.holder";
/// holder에게 "launchd 밖에서 떴으니 스스로 setsid하라"고 알리는 첫 인자. launchd 경로에서는 주지 않는다.
pub const DETACH_ARG: &str = "--detach";
/// macOS `sockaddr_un.sun_path` 크기(NUL 포함). 소켓 경로는 자르지 않고 오류로 본다(CONVENTIONS A6).
#[cfg(not(windows))]
pub const SUN_PATH_MAX: usize = 104;
/// Windows `afunix.h` `UNIX_PATH_MAX`(NUL 포함).
#[cfg(windows)]
pub const SUN_PATH_MAX: usize = 108;
/// launchd 잡 소프트 fd 한도(launchd 기본 256, C2 실측). holder가 스스로 올리는 값과 같다.
const NOFILE: u32 = 10_240;
/// 띄운 뒤 소켓이 생길 때까지 기다리는 최대 시간.
/// macOS 앱 업데이트 직후 `launchd`·`syspolicyd` 콜드 스타트 지연을 흡수하도록 `UNDER_LOCK_BUDGET`(15s) 안에서 넉넉히 잡는다.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(12);
/// 실패한 기동의 holder가 SIGTERM으로 끝나기를 기다리는 최대 시간(세션을 새 krilld에 넘기는 시간 포함).
#[cfg(unix)]
const STOP_TIMEOUT: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(10);
/// 붙은 뒤 `ServerHello`를 기다리는 최대 시간. krilld가 멈춰 있어도 앱·CLI가 붙잡히지 않게 한다.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// macOS 락 밖 앱·CLI 연결의 첫 Hello에는 피어 코드서명 검증 IO가 포함된다.
const SIGNED_HELLO_TIMEOUT: Duration = Duration::from_secs(30);
/// 기동 락을 쥔 동안 단일 감시 탐침이 기다리는 최대 시간.
const UNDER_LOCK_HELLO_TIMEOUT: Duration = HELLO_TIMEOUT;
/// 기동 락 보유 전체 상한(Unix `STOP_TIMEOUT` 여유 포함 시에도 [`LOCK_TIMEOUT`]보다 짧다).
const UNDER_LOCK_BUDGET: Duration = Duration::from_secs(15);
/// 업그레이드 답을 기다리는 최대 시간. holder exec 핸드오프와 리더 정지(최대 2초)를 넉넉히 덮는다.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(10);
/// 재연결 간격: 50ms에서 두 배씩, 상한 500ms. krilld가 다시 뜬 뒤 붙기까지 최대 0.5초(설계값).
const RETRY_FIRST: Duration = Duration::from_millis(50);
const RETRY_CAP: Duration = Duration::from_millis(500);
/// `<소켓>.launch` 락을 기다리는 최대 시간. 락을 쥔 쪽은 [`UNDER_LOCK_BUDGET`]과 종료 대기 안에 놓으므로
/// 그보다 길게 잡는다. 넘으면 락을 쥔 채 멈춘 프로세스가 있는 것이다.
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
/// 업데이터가 새 앱에 전달하는 준비 신호 파일 환경 변수(`crates/krill-app-core/src/updater.rs`와 동일).
const UPDATE_READY_ENV: &str = "KRILL_UPDATE_READY_FILE";
/// `<소켓>.lock`이 잡혀 있는데 소켓이 거절/부재일 때 기동 직후 경합과 구별하기 위한 재확인 대기.
#[cfg(unix)]
const WEDGED_RECHECK_DELAY: Duration = Duration::from_secs(1);
/// 멈춘 `krilld` 재확인 핸드셰이크 타임아웃.
#[cfg(unix)]
const WEDGED_RECHECK_TIMEOUT: Duration = Duration::from_secs(2);
/// 살아 있는 holder가 있을 때 멈춘 `krilld`를 회수하기 전 먼저 기다리는 상한.
#[cfg(unix)]
const LIVE_HOLDER_RECOVERY_WAIT: Duration = Duration::from_secs(6);
/// 멈춘 `krilld`에 `SIGTERM`을 보낸 뒤 락 해제를 기다리는 시간(넘으면 `SIGKILL`).
#[cfg(unix)]
const WEDGED_TERM_GRACE: Duration = Duration::from_millis(500);
/// 멈춘 `krilld`에 `SIGKILL`을 보낸 뒤 락 해제를 기다리는 시간.
#[cfg(unix)]
const WEDGED_KILL_WAIT: Duration = Duration::from_secs(1);

/// `HOME` 기준 상태 디렉터리(`~/Library/Application Support/<번들 id>`).
#[cfg(not(any(windows, target_os = "linux")))]
pub fn state_dir_in(home: &Path) -> PathBuf {
    home.join("Library/Application Support").join(BUNDLE_ID)
}

/// Windows: `local_app_data`(`%LOCALAPPDATA%`) 아래 `Krill`.
#[cfg(windows)]
pub fn state_dir_in(local_app_data: &Path) -> PathBuf {
    local_app_data.join("Krill")
}

/// Linux(원격 호스트): `~/.local/share/<번들 id>`.
#[cfg(target_os = "linux")]
pub fn state_dir_in(home: &Path) -> PathBuf {
    home.join(LINUX_STATE_PARENT).join(BUNDLE_ID)
}

/// Linux 상태 디렉터리의 부모(`HOME` 기준). 원격 소켓 탐색(`krill-hosts`)도 쓴다.
pub const LINUX_STATE_PARENT: &str = ".local/share";

/// 상태 디렉터리 재정의 환경변수(`KRILL_STATE_DIR`, 개발·테스트 격리). 상태 디렉터리 재정의 여부는 모두 이 함수로 판단한다.
pub fn state_dir_override() -> Option<OsString> {
    std::env::var_os("KRILL_STATE_DIR")
}

/// 상태 디렉터리가 기본 위치 밖으로 격리됐는지(테스트·임시 실행). Krill 세션 셸은 기본 경로를 그대로
/// `KRILL_STATE_DIR`로 내보내므로 값이 있다는 것만으로는 격리가 아니다.
pub fn state_dir_isolated() -> bool {
    is_isolated(
        state_dir_override().as_deref(),
        default_state_dir().as_deref(),
    )
}

fn is_isolated(state_override: Option<&OsStr>, default: Option<&Path>) -> bool {
    state_override.is_some_and(|dir| Some(Path::new(dir)) != default)
}

/// 상태 디렉터리. [`state_dir_override`]가 있으면 그것, 없으면 `~/Library/Application Support/<번들 id>`
/// (Windows는 `%LOCALAPPDATA%\Krill`).
pub fn state_dir() -> Option<PathBuf> {
    if let Some(dir) = state_dir_override() {
        return Some(PathBuf::from(dir));
    }
    default_state_dir()
}

/// Native default state directory, ignoring `KRILL_STATE_DIR`.
/// Windows uses `%LOCALAPPDATA%`, which can differ from the user profile directory.
pub fn default_state_dir() -> Option<PathBuf> {
    #[cfg(not(windows))]
    let base = std::env::var_os("HOME")?;
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(state_dir_in(Path::new(&base)))
}

/// Windows users with long profiles may select a short, private socket directory
/// using `KRILL_SOCKET_DIR`. Persistent state remains in `LOCALAPPDATA/Krill`.
#[cfg_attr(
    not(windows),
    expect(
        clippy::unnecessary_wraps,
        reason = "Windows validates the socket directory override"
    )
)]
pub fn socket_path(state: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        socket_path_in(state, std::env::var_os("KRILL_SOCKET_DIR").as_deref())
    }
    #[cfg(not(windows))]
    {
        Ok(state.join("run/krilld.sock"))
    }
}

#[cfg(windows)]
fn socket_path_in(state: &Path, root: Option<&std::ffi::OsStr>) -> io::Result<PathBuf> {
    let Some(root) = root else {
        return Ok(state.join("run/krilld.sock"));
    };
    let root = Path::new(root);
    if !root.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "KRILL_SOCKET_DIR must be an absolute, private directory",
        ));
    }
    // Scope the endpoint to the state directory even when one override serves
    // multiple installations. Do not expose the profile path in the filename.
    let state = std::path::absolute(state)?;
    let hash = ring::digest::digest(&ring::digest::SHA256, state.as_os_str().as_encoded_bytes());
    let mut name = String::from("krilld-");
    for byte in hash.as_ref().iter().take(12) {
        use std::fmt::Write as _;
        write!(name, "{byte:02x}").map_err(io::Error::other)?;
    }
    name.push_str(".sock");
    let path = root.join(name);
    if path.as_os_str().as_encoded_bytes().len().saturating_add(4) >= SUN_PATH_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "KRILL_SOCKET_DIR is too long; choose a shorter private directory",
        ));
    }
    Ok(path)
}

/// 데몬 기동에 필요한 경로.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub socket: PathBuf,
    pub holder: PathBuf,
    pub krilld: PathBuf,
}

impl Paths {
    /// 개발 빌드·앱 번들: 소켓은 `<상태 디렉터리>/run/krilld.sock`, `krill-holder`·`krilld`는
    /// 심볼릭 링크를 푼 실행 파일 옆이나 앱 번들(`Contents/Helpers`·`Contents/MacOS`)에서 찾는다.
    pub fn dev() -> io::Result<Self> {
        let state = state_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        Self::with_state_dir(&state)
    }

    /// `dev()`와 같되 상태 디렉터리를 직접 지정한다(`--state-dir`).
    pub fn with_state_dir(state: &Path) -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut apps = Vec::new();
        if allow_installed_apps(&exe, home.as_deref()) {
            if let Some(home) = &home {
                apps.push(home.join("Applications/Krill.app"));
            }
            apps.push(PathBuf::from("/Applications/Krill.app"));
        }
        Self::from_exe(&exe, state, &apps)
    }

    fn from_exe(exe: &Path, state: &Path, apps: &[PathBuf]) -> io::Result<Self> {
        let exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
        #[cfg(windows)]
        let exe = executable_path(&exe);
        let bin = exe.parent().ok_or(io::ErrorKind::NotFound)?;
        Ok(Self {
            socket: socket_path(state)?,
            holder: find_exe(bin, apps, "krill-holder"),
            krilld: find_exe(bin, apps, "krilld"),
        })
    }
}

/// Canonicalization adds Win32 verbatim prefixes. Pass ordinary DOS/UNC paths to
/// launchers and shell integrations, without a lossy Unicode round trip. Other
/// device namespaces stay verbatim (stripping them would change their meaning).
#[cfg(windows)]
pub fn executable_path(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let base = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
            Prefix::VerbatimUNC(server, share) => {
                let mut base = PathBuf::from(r"\\");
                base.push(server);
                base.push(share);
                base
            }
            _ => return path.to_owned(),
        },
        _ => return path.to_owned(),
    };
    components
        .filter(|c| !matches!(c, Component::RootDir))
        .fold(base, |mut base, part| {
            base.push(part.as_os_str());
            base
        })
}

fn is_temp_home(home: &Path) -> bool {
    let temp = std::env::temp_dir();
    let canon_home = crate::os::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let canon_temp = crate::os::canonicalize(&temp).unwrap_or_else(|_| temp.clone());
    if crate::path::within(home, &temp) || crate::path::within(&canon_home, &canon_temp) {
        return true;
    }
    #[cfg(windows)]
    {
        for base in [
            std::env::var_os("LOCALAPPDATA").map(|v| PathBuf::from(v).join("Temp")),
            std::env::var_os("SystemRoot").map(|v| PathBuf::from(v).join("Temp")),
        ]
        .into_iter()
        .flatten()
        {
            let canon_base = crate::os::canonicalize(&base).unwrap_or(base);
            if crate::path::within(&canon_home, &canon_base) {
                return true;
            }
        }
    }
    home.starts_with("/tmp")
        || home.starts_with("/private/tmp")
        || home.starts_with("/var/folders")
        || home.starts_with("/private/var/folders")
}

/// 설치본 `Krill.app`(`~/Applications`·`/Applications`) 헬퍼 후보를 허용할지 판정한다(OWE-771).
///
/// `KRILL_STATE_DIR` 오버라이드, Cargo 테스트 실행 파일(`target/.../deps/...`), 테스트·빌드 러너 환경변수,
/// 임시 `HOME`(`HOME=/tmp/...` 등)에서는 호스트에 설치된 운영 `/Applications/Krill.app`의 헬퍼를
/// 띄워 고아 holder·krilld를 남기지 않도록 제외한다.
fn allow_installed_apps(exe: &Path, home: Option<&Path>) -> bool {
    if cfg!(test) || state_dir_isolated() {
        return false;
    }
    if !allow_installed_apps_for_paths(exe, home) {
        return false;
    }
    for var in [
        "KRILL_TEST_OFFLINE",
        "NEXTEST",
        "NEXTEST_EXECUTION_MODE",
        "RUST_TEST_THREADS",
        "CARGO",
        "CARGO_MANIFEST_DIR",
    ] {
        if std::env::var_os(var).is_some() {
            return false;
        }
    }
    true
}

fn allow_installed_apps_for_paths(exe: &Path, home: Option<&Path>) -> bool {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    for candidate in [exe, resolved.as_path()] {
        if candidate
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "deps")
        {
            return false;
        }
    }
    if home.is_some_and(is_temp_home) {
        return false;
    }
    true
}

/// 심볼릭 링크를 푼 지금 실행 파일 옆이나 같은 앱 번들(`Contents/Helpers`·`Contents/MacOS`)에서 `name`을 찾는다.
/// 없으면 진단 메시지가 기대 위치를 가리키도록 `<실행 파일 디렉터리>/<name>`을 돌려준다.
pub fn sibling_exe(name: &str) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    sibling_exe_from(&exe, name)
}

fn sibling_exe_from(exe: &Path, name: &str) -> io::Result<PathBuf> {
    let exe = crate::os::canonicalize(exe).unwrap_or_else(|_| crate::os::shell_path(exe));
    let bin = exe.parent().ok_or(io::ErrorKind::NotFound)?;
    Ok(find_exe(bin, &[], name))
}

/// `bin`(심볼릭 링크를 푼 실행 파일 디렉터리) 옆이나 같은 앱 번들(`Contents/Helpers`·`Contents/MacOS`)에서
/// `name`을 찾는다. 없으면 `<bin>/<name>`을 돌려준다.
pub fn exe_near(bin: &Path, name: &str) -> PathBuf {
    find_exe(bin, &[], name)
}

fn find_exe(bin: &Path, apps: &[PathBuf], name: &str) -> PathBuf {
    let name = &format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let direct = bin.join(name);
    if direct.is_file() {
        return direct;
    }
    // Exact-version side-by-side holder only: never choose a random old holder
    // left behind by an update. The flat zip layout remains the first choice.
    #[cfg(windows)]
    if name == "krill-holder.exe" {
        let versioned = bin.join(format!("krill-holder-{}.exe", crate::release_version()));
        if versioned.is_file() {
            return versioned;
        }
    }
    if let Some(contents) = bin
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "Contents"))
        .or_else(|| bin.parent())
    {
        for sub in ["Helpers", "MacOS"] {
            let candidate = contents.join(sub).join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for app in apps {
        for sub in ["Contents/Helpers", "Contents/MacOS"] {
            let candidate = app.join(sub).join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    direct
}

/// 협상을 마친 연결.
#[derive(Debug)]
pub struct Connection {
    pub stream: UnixStream,
    pub server: ServerHello,
    pub daemon_identity: Option<ipc::DaemonIdentity>,
    pub machine_identity: Option<ipc::MachineIdentity>,
    pub negotiated: Negotiated,
    /// 이 호출이 holder를 띄웠다.
    pub launched: bool,
    /// 감시 연결에서 받은 상태. 구 데몬·일반 연결에서는 `None`.
    pub holder_status: Option<HolderStatus>,
}

/// 기동·연결 실패. 앱 배너와 `krill doctor`가 그대로 보여준다.
#[derive(Debug)]
pub enum Error {
    /// 소켓 경로(임시 이름 `.tmp` 포함)가 [`SUN_PATH_MAX`]를 넘는다.
    PathTooLong(PathBuf),
    /// 띄울 실행 파일이 없다.
    Missing(PathBuf),
    /// holder를 띄우지 못했다.
    Spawn(io::Error),
    /// holder가 소켓이 생기기 전에 끝났다.
    HolderExited(ExitStatus),
    /// 띄운 뒤 [`LAUNCH_TIMEOUT`] 안에 소켓이 생기지 않았다(krilld가 계속 죽는 경우 등).
    Timeout,
    /// 다른 기동자가 [`LOCK_TIMEOUT`] 넘게 `<소켓>.launch` 락을 쥐고 있다.
    LockTimeout,
    /// 이 프로세스의 직전 holder 기동이 실패해 [`launch_backoff`]가 끝날 때까지 다시 띄우지 않는다.
    /// 직전 실패 문구와 holder 종료 코드를 담는다.
    Backoff { last: String, code: Option<i32> },
    /// 연결·협상 실패(버전 불일치는 `InvalidData`).
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathTooLong(p) => write!(
                f,
                "socket path too long (must be under {} bytes): {}; choose a short KRILL_STATE_DIR or, on Windows, a private KRILL_SOCKET_DIR",
                SUN_PATH_MAX.saturating_sub(4),
                p.display()
            ),
            Self::Missing(p) => write!(
                f,
                "executable not found: {} (run `cargo build --workspace --bins` first)",
                p.display()
            ),
            Self::Spawn(e) => write!(f, "failed to start krill-holder: {e}"),
            Self::HolderExited(s) => write!(f, "krill-holder exited before krilld was ready ({s})"),
            Self::Timeout => write!(
                f,
                "krilld did not publish its socket within {}s",
                LAUNCH_TIMEOUT.as_secs()
            ),
            Self::LockTimeout => write!(
                f,
                "another launcher held the launch lock for over {}s",
                LOCK_TIMEOUT.as_secs()
            ),
            Self::Backoff { last, .. } => write!(f, "{last}"),
            Self::Io(e) => write!(f, "cannot talk to krilld: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Windows holder bootstrap이 Job 밖으로 나가지 못해(breakaway 거부, 작업 스케줄러 등) 끝날 때의 종료 코드
/// (`ERROR_ACCESS_DENIED`). 같은 프로세스에서는 다시 띄워도 소용없다. krill-holder bootstrap과 같은 값이어야 한다.
pub const HOLDER_JOB_DENIED: i32 = 5;

/// Windows: [`HOLDER_JOB_DENIED`]로 끝난 bootstrap을 호출자 Job 밖에서 다시 띄우는 기동기
/// (`holder`, 인수, 작업 폴더). 요청만 하고 돌아온다. 앱이 Explorer로 등록하고, 등록이 없으면 지금처럼 안내로 끝난다.
#[cfg(windows)]
pub type JobEscape = fn(&Path, &[&std::ffi::OsStr], Option<&Path>) -> io::Result<()>;

#[cfg(windows)]
static JOB_ESCAPE: std::sync::OnceLock<JobEscape> = std::sync::OnceLock::new();

/// [`JobEscape`]를 프로세스에 한 번 등록한다(두 번째부터는 무시).
#[cfg(windows)]
pub fn set_job_escape(escape: JobEscape) {
    JOB_ESCAPE.set(escape).ok();
}

fn can_escape_job() -> bool {
    #[cfg(windows)]
    return JOB_ESCAPE.get().is_some();
    #[cfg(not(windows))]
    false
}

impl Error {
    /// holder가 krilld 전에 끝난 종료 코드(직전 실패로 기동을 미룬 경우 포함).
    #[must_use]
    pub fn holder_exit_code(&self) -> Option<i32> {
        match self {
            Self::HolderExited(status) => status.code(),
            Self::Backoff { code, .. } => *code,
            _ => None,
        }
    }

    /// Windows에서 Job 제한 때문에 세션 데몬을 띄울 수 없다([`HOLDER_JOB_DENIED`]).
    #[must_use]
    pub fn is_job_restricted(&self) -> bool {
        cfg!(windows) && self.holder_exit_code() == Some(HOLDER_JOB_DENIED)
    }
}

/// 이 빌드의 프로토콜 범위로 만든 [`ClientHello`].
pub fn client_hello(role: ClientRole, name: &str) -> ClientHello {
    ClientHello {
        proto_min: ipc::PROTO_MIN,
        proto_max: ipc::PROTO_MAX,
        features: ipc::FEATURES,
        role,
        name: name.to_owned(),
    }
}

/// 감시 연결용 Hello. 지원하는 krilld는 초기 holder 상태를 보내고, holder 상실 시 `Orphan`을 보낸다.
/// 구 데몬은 feature 교집합이 0이라 기존 EOF 감시로 동작한다.
pub fn watch_hello(role: ClientRole, name: &str) -> ClientHello {
    ClientHello {
        features: FEAT_HOLDER_WATCH,
        ..client_hello(role, name)
    }
}

/// krilld 종료·크래시 또는 holder 상실 통보까지 막고 기다린다(유휴 웨이크업 없음).
pub fn wait_closed(stream: &mut UnixStream) {
    while let Ok(Some((kind, body))) = ipc::read_frame(stream) {
        if HolderStatus::decode(kind, &body) == Ok(HolderStatus::Orphan) {
            return;
        }
    }
}

/// 업그레이드할 `krill-holder`·`krilld` 실행 파일을 인자 없이 한 번 띄워 사전 검증·예열한다(OWE-497).
///
/// - 새 실행 파일(새 vnode)의 첫 `execve`는 macOS `AppleSystemPolicy`(`syspolicyd`·`XProtect`·`tccd`) 평가로
///   약 60ms 막힌다. 핸드오프·리더 정지 전에 자식 프로세스에서 먼저 실행해 커널 vnode 캐시와 페이지 캐시를 데운다.
/// - Apple Silicon에서 서명·코드 페이지가 깨진 Mach-O를 그대로 `execve`하면 커널이 호출 프로세스에 `SIGKILL`을
///   보내 holder 자체가 죽는다. 자식이 시그널로 죽으면(`code() == None`) `EPERM`으로 거절한다.
///
/// # Errors
/// 절대 경로의 일반 파일이 아니면 `ENOENT`, 실행 실패는 OS 오류(`EACCES`·`ENOEXEC` 등), 시그널 종료는 `EPERM`.
pub fn preflight(path: &Path) -> io::Result<()> {
    use std::io::Read as _;

    if !path.is_absolute() || !path.is_file() {
        return Err(io::Error::from_raw_os_error(2)); // ENOENT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if std::fs::metadata(path)?.permissions().mode() & 0o111 == 0 {
            return Err(io::Error::from_raw_os_error(13)); // EACCES
        }
    }
    // std::process::Command는 내부에서 posix_spawnp를 써서 ENOEXEC를 만나면 /bin/sh로 폴백한다.
    // holder execve가 받는 Mach-O(단일·fat)·ELF(Linux 원격 호스트)·PE(Windows) 또는 #! 스크립트 매직인지 먼저 확인한다.
    let mut magic = [0_u8; 4];
    let n = std::fs::File::open(path)?.read(&mut magic)?;
    let valid_magic = magic.starts_with(b"#!")
        || (cfg!(target_os = "linux") && magic == *b"\x7fELF")
        || (cfg!(windows) && magic.starts_with(b"MZ"))
        || (n == 4
            && matches!(
                u32::from_ne_bytes(magic),
                0xfeed_face
                    | 0xfeed_facf
                    | 0xcefa_edfe
                    | 0xcffa_edfe
                    | 0xcafe_babe
                    | 0xbeba_feca
                    | 0xcafe_babf
                    | 0xbfba_feca
            ));
    if !valid_magic {
        return Err(io::Error::from_raw_os_error(8)); // ENOEXEC
    }
    let mut command = crate::os::background_command(path);
    let status = command
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    match status.code() {
        None => Err(io::Error::from_raw_os_error(1)), // EPERM(코드서명 오류 SIGKILL 등)
        Some(126 | 127) => Err(io::Error::from_raw_os_error(8)), // ENOEXEC(posix_spawnp /bin/sh 폴백)
        Some(_) => Ok(()),
    }
}

/// 붙은 krilld가 이 빌드(`crate::build_id()`)보다 오래됐으면 `paths`의 holder·krilld로 교체를 요청하고 새 krilld가
/// 클라이언트를 받을 때까지 기다린다(MK-062). 교체했으면 새 krilld의 `ServerHello`. krilld가 업그레이드를 모르거나
/// (`FEAT_UPGRADE` 없음) 같거나 새 빌드면(다운그레이드 금지) 아무것도 하지 않고 `None`.
/// Windows 구 데몬이 holder 보존을 지원하지 않으면 런타임 교체를 보류한다(`None`).
///
/// # Errors
/// 연결·협상 실패, krilld의 거절(`Failed`, 범위 밖·holder 없음·실행 파일 없음), 새 krilld가 제때 뜨지 않음.
pub fn upgrade(paths: &Paths, hello: &ClientHello) -> io::Result<Option<ServerHello>> {
    upgrade_as(paths, hello, crate::build_id())
}

/// [`upgrade`]와 같고 이 빌드 대신 `build`로 요청한다(테스트·진단용). krilld도 다운그레이드를 거절한다.
///
/// # Errors
/// [`upgrade`]와 같다.
pub fn upgrade_as(
    paths: &Paths,
    hello: &ClientHello,
    build: &str,
) -> io::Result<Option<ServerHello>> {
    let platform = if cfg!(windows) {
        UpgradePlatform::Windows
    } else {
        UpgradePlatform::Other
    };
    upgrade_as_on(paths, hello, build, platform)
}

#[derive(Clone, Copy)]
enum UpgradePlatform {
    Windows,
    Other,
}

fn upgrade_as_on(
    paths: &Paths,
    hello: &ClientHello,
    build: &str,
    platform: UpgradePlatform,
) -> io::Result<Option<ServerHello>> {
    let control = client_hello(hello.role, &hello.name);
    let mut c = handshake(&paths.socket, &control, HELLO_TIMEOUT)?;
    if c.negotiated.features & FEAT_UPGRADE == 0 || is_newer(build, &c.server.build) != Some(true) {
        return Ok(None);
    }
    c.stream.set_read_timeout(Some(UPGRADE_TIMEOUT))?;
    // The running daemon/holder still contains the OLD implementation during
    // the first fixed app update. Do not ask it to hand off live ConPTYs.
    // A List snapshot cannot fence a concurrent Spawn in an old daemon. Leave
    // that runtime intact until its next natural cold start, even if idle now.
    if matches!(platform, UpgradePlatform::Windows)
        && c.negotiated.features & FEAT_WINDOWS_UPGRADE == 0
    {
        return Ok(None);
    }
    let request = Request::Upgrade(Upgrade {
        build: build.to_owned(),
        holder: paths.holder.as_os_str().as_encoded_bytes().to_vec(),
        krilld: paths.krilld.as_os_str().as_encoded_bytes().to_vec(),
    });
    c.stream.write_all(&request.encode()?)?;
    let (kind, body) = ipc::read_frame(&mut c.stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
    match Reply::decode(kind, &body)? {
        Reply::Upgrade(Upgraded::Started) => {}
        Reply::Upgrade(Upgraded::NotNewer) => return Ok(None),
        Reply::Failed(f) => return Err(io::Error::other(f.to_string())),
        _ => return Err(io::ErrorKind::InvalidData.into()),
    }
    let old = c.server.instance_id;
    drop(c);
    // holder가 listen 소켓을 쥐고 있어 연결은 backlog에서 새 krilld를 기다린다. 구 krilld가 아직 받으면 다시 붙는다.
    let deadline = Instant::now()
        .checked_add(LAUNCH_TIMEOUT)
        .ok_or(io::ErrorKind::TimedOut)?;
    loop {
        match handshake(&paths.socket, &control, HELLO_TIMEOUT) {
            Ok(n) if n.server.instance_id != old => {
                ensure_autostart(paths);
                return Ok(Some(n.server));
            }
            Ok(_) => {}
            Err(e) if is_absent(&e) || is_transition(&e) => {}
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(POLL);
    }
}

/// 실패한 `attempt`번째(0부터) 재연결 뒤 기다릴 시간.
fn retry_delay(attempt: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX))
        .min(RETRY_CAP)
}

/// 붙을 때까지 [`connect`]를 다시 시도한다(포기하지 않음, 막힘).
// ponytail: 실패 이유는 버린다(배너는 "재연결 중"만). 오래 못 붙는 이유를 보여야 하면 콜백으로 넘긴다.
pub fn reconnect_until(paths: &Paths, hello: &ClientHello) -> Connection {
    let mut attempt = 0u32;
    loop {
        if let Ok(c) = connect(paths, hello) {
            return c;
        }
        thread::sleep(retry_delay(attempt));
        attempt = attempt.saturating_add(1);
    }
}

/// 소켓별 연속 holder 기동 실패. 앱의 여러 연결(감시·칸·사이드바)이 각자 재시도해도 실패한 holder를
/// 1분에 수백 번 다시 띄우지 않게 프로세스 전역으로 둔다.
struct LaunchFailure {
    socket: PathBuf,
    count: u32,
    at: Instant,
    last: String,
    code: Option<i32>,
}

static LAUNCH_FAILURE: std::sync::Mutex<Option<LaunchFailure>> = std::sync::Mutex::new(None);

/// `failures`번 연속 기동에 실패한 뒤 다음 기동까지 기다릴 시간: 1초에서 두 배씩, 상한 60초.
fn launch_backoff(failures: u32) -> Duration {
    Duration::from_secs(1)
        .saturating_mul(1u32 << failures.saturating_sub(1).min(6))
        .min(Duration::from_secs(60))
}

/// krilld에 붙는다. 소켓이 없거나 죽어 있거나 고아 상태면 holder를 띄우고 재결합까지 기다린다.
/// 직전 기동이 실패했으면 [`launch_backoff`] 동안(Job 제한이면 계속) 띄우지 않고 [`Error::Backoff`]를 돌려준다.
pub fn connect(paths: &Paths, hello: &ClientHello) -> Result<Connection, Error> {
    let result = connect_or_launch(paths, hello);
    let mut failure = LAUNCH_FAILURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = failure.as_ref().filter(|f| f.socket == paths.socket);
    match &result {
        Ok(_) if previous.is_some() => *failure = None,
        Err(e @ (Error::Spawn(_) | Error::HolderExited(_) | Error::Timeout)) => {
            *failure = Some(LaunchFailure {
                socket: paths.socket.clone(),
                count: previous.map_or(0, |f| f.count).saturating_add(1),
                at: Instant::now(),
                last: e.to_string(),
                code: e.holder_exit_code(),
            });
        }
        _ => {}
    }
    result
}

fn launch_gate(socket: &Path) -> Result<(), Error> {
    let failure = LAUNCH_FAILURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match failure.as_ref().filter(|f| f.socket == socket) {
        Some(f)
            if (cfg!(windows) && f.code == Some(HOLDER_JOB_DENIED) && !can_escape_job())
                || f.at.elapsed() < launch_backoff(f.count) =>
        {
            Err(Error::Backoff {
                last: f.last.clone(),
                code: f.code,
            })
        }
        _ => Ok(()),
    }
}

fn connect_or_launch(paths: &Paths, hello: &ClientHello) -> Result<Connection, Error> {
    // krilld는 `<소켓>.tmp`에 bind한다.
    let mut tmp = paths.socket.clone().into_os_string();
    tmp.push(".tmp");
    if tmp.len() >= SUN_PATH_MAX {
        return Err(Error::PathTooLong(paths.socket.clone()));
    }
    match ready_handshake(&paths.socket, hello) {
        Ok(Some(c)) => {
            ensure_autostart(paths);
            return Ok(c);
        }
        Ok(None) => {}
        Err(e) if is_absent(&e) || is_transition(&e) || e.kind() == io::ErrorKind::TimedOut => {}
        Err(e) => return Err(Error::Io(e)),
    }
    for exe in [&paths.holder, &paths.krilld] {
        if !exe.is_file() {
            return Err(Error::Missing(exe.clone()));
        }
    }
    let watch_ready = {
        let _launch = launch_lock(&paths.socket, LOCK_TIMEOUT)?;
        let lock_deadline = Instant::now()
            .checked_add(UNDER_LOCK_BUDGET)
            .ok_or(Error::Timeout)?;
        let probe_timeout = under_lock_probe_timeout(lock_deadline)?;
        // 락을 기다리는 동안 다른 클라이언트가 띄웠을 수 있다. 락 아래에서는 단일 감시 탐침만 수행해
        // 비감시 두 번째 핸드셰이크 전에 락을 즉시 놓는다.
        match probe_watch(&paths.socket, hello, probe_timeout) {
            Ok(Some(c)) => Ok(c),
            Ok(None) => Err(None),
            Err(e) if is_absent(&e) && holder_owns_socket(&paths.socket) => {
                match await_live_holder_or_recover(&paths.socket, hello, lock_deadline)? {
                    Some(c) => Ok(c),
                    None => Err(None),
                }
            }
            Err(e) if is_absent(&e) => {
                match confirm_or_recover_wedged_absent(&paths.socket, hello, lock_deadline) {
                    Some(c) => Ok(c),
                    None => Err(None),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                match recover_after_probe_timeout(&paths.socket, hello, e, lock_deadline)? {
                    Some(c) => Ok(c),
                    None => Err(None),
                }
            }
            Err(e) if is_transition(&e) => {
                match await_successor_within(
                    &paths.socket,
                    hello,
                    e,
                    LAUNCH_TIMEOUT,
                    UNDER_LOCK_HELLO_TIMEOUT,
                    lock_deadline,
                )? {
                    Some(c) => Ok(c),
                    None => Err(None),
                }
            }
            Err(e) => return Err(Error::Io(e)),
        }
        .or_else(|_: Option<()>| {
            launch_gate(&paths.socket)?;
            // 죽은 bootstrap 포트(옛 로그인 세션)에서 띄운 holder는 세션 전체를 같은 상태로 만든다.
            // 현재 로그인 세션의 클라이언트가 띄울 때까지 기다린다.
            if crate::os::bootstrap_dead() {
                return Err(Error::Backoff {
                    last: "this process belongs to a previous macOS login session and cannot start krill-holder; quit and reopen Krill".to_owned(),
                    code: None,
                });
            }
            ensure_autostart(paths);
            #[cfg(target_os = "macos")]
            let bootstrapped = autostart::try_bootstrap(paths);
            #[cfg(not(target_os = "macos"))]
            let bootstrapped = false;
            let mut holder = if bootstrapped {
                None
            } else {
                let mut command = Command::new(&paths.holder);
                #[cfg(unix)]
                command.arg(DETACH_ARG);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt as _;
                    // Short-lived bootstrap only. The holder FFI boundary creates the real
                    // holder with bInheritHandles=false and explicit Job breakaway.
                    command
                        .arg("--bootstrap")
                        .creation_flags(0x0000_0008 | 0x0000_0200);
                    // holder와 그 krilld는 이 cwd를 물려받아 세션 내내 쥔다. Windows는 프로세스의 현재 폴더를
                    // 지우거나 이름을 바꾸지 못하게 하므로, 띄운 곳(워크트리·설치 폴더) 대신 소켓 폴더를 쥔다.
                    // `launch_lock`이 이 폴더를 이미 만들었다.
                    if let Some(dir) = paths.socket.parent().filter(|d| !d.as_os_str().is_empty()) {
                        command.current_dir(dir);
                    }
                }
                Some(
                    command
                        .arg(&paths.krilld)
                        .arg(&paths.socket)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(Error::Spawn)?,
                )
            };
            #[cfg_attr(
                not(windows),
                expect(unused_mut, reason = "Job 밖 기동은 Windows만 기한을 늘린다")
            )]
            let mut deadline = Instant::now()
                .checked_add(LAUNCH_TIMEOUT)
                .ok_or(Error::Timeout)?
                .min(lock_deadline);
            #[cfg(windows)]
            let mut escaped = false;
            let ready = loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let probe_timeout = remaining.min(UNDER_LOCK_HELLO_TIMEOUT);
                if probe_timeout >= Duration::from_micros(1) {
                    match probe_watch(&paths.socket, hello, probe_timeout) {
                        Ok(Some(c)) => break Ok(c),
                        Ok(None) => {}
                        Err(e) if is_absent(&e) || is_transition(&e) => {}
                        Err(e)
                            if e.kind() == io::ErrorKind::TimedOut
                                && probe_timeout < UNDER_LOCK_HELLO_TIMEOUT
                                && Instant::now() >= deadline => {}
                        Err(e) => break Err(Error::Io(e)),
                    }
                }
                if let Some(holder) = holder.as_mut() {
                    match holder.try_wait() {
                        #[cfg(unix)]
                        Ok(Some(status)) => break Err(Error::HolderExited(status)),
                        #[cfg(windows)]
                        Ok(Some(status)) if !status.success() && !escaped => {
                            escaped = status.code() == Some(HOLDER_JOB_DENIED) && escape_job(paths);
                            if !escaped {
                                break Err(Error::HolderExited(status));
                            }
                            match Instant::now().checked_add(LAUNCH_TIMEOUT) {
                                Some(d) => deadline = d.min(lock_deadline),
                                None => break Err(Error::Timeout),
                            }
                        }
                        Err(e) => break Err(Error::Io(e)),
                        _ => {}
                    }
                }
                if Instant::now() >= deadline {
                    // Job 밖 기동도 제때 붙지 않았으면 처음 거부를 그대로 돌려준다(백오프 뒤 다시 시도).
                    #[cfg(windows)]
                    if let Some(holder) = holder.as_mut()
                        && let Ok(Some(status)) = holder.try_wait()
                        && !status.success()
                    {
                        break Err(Error::HolderExited(status));
                    }
                    break Err(Error::Timeout);
                }
                thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
            };
            // 실패한 기동의 holder를 남기면 krilld를 백오프로 영구 재기동한다(A-05). Windows에서 띄운 것은 곧바로 끝나는
            // bootstrap이라 실제 holder에 닿지 않는다. 그 holder는 세션이 없으면 스스로 포기한다.
            #[cfg(unix)]
            if ready.is_err() {
                if let Some(holder) = holder.as_mut() {
                    stop_launched(holder);
                }
                #[cfg(target_os = "macos")]
                if bootstrapped {
                    autostart::bootout();
                }
            }
            // ponytail: 붙으면 holder는 띄운 프로세스의 자식으로 남는다(앱이 먼저 끝나면 launchd가 거둔다).
            // 앱보다 먼저 죽으면 앱이 끝날 때까지 좀비 하나가 남는다. 거슬리면 앱에서 waitpid 스레드.
            ready.map(|c| Connection {
                launched: true,
                ..c
            })
        })
    }?;
    ensure_autostart(paths);
    finish_handshake(&paths.socket, hello, watch_ready).map_err(Error::Io)
}

/// 띄운 holder를 SIGTERM으로 끝낸다. 그 holder는 고아 krilld에게서 세션을 넘겨받아 master 마지막 사본을 쥐고 있을 수
/// 있어 SIGKILL하지 않는다. SIGTERM이면 holder가 세션을 krilld에 넘기고 끝난다. [`STOP_TIMEOUT`] 안에 끝나지 않는
/// holder는 세션이 있는지 알 수 없어 그대로 둔다.
#[cfg(unix)]
fn stop_launched(holder: &mut std::process::Child) {
    use rustix::process::{Pid, Signal, kill_process};
    // 아직 거두지 않은 자식이라 pid가 재사용되지 않았다.
    if let Some(pid) = i32::try_from(holder.id()).ok().and_then(Pid::from_raw) {
        kill_process(pid, Signal::TERM).ok();
    }
    let deadline = Instant::now().checked_add(STOP_TIMEOUT);
    while matches!(holder.try_wait(), Ok(None)) && deadline.is_some_and(|d| Instant::now() < d) {
        thread::sleep(POLL);
    }
}

/// 등록된 [`JobEscape`]로 같은 bootstrap을 Job 밖에서 띄운다. 요청했으면 `true`.
#[cfg(windows)]
fn escape_job(paths: &Paths) -> bool {
    let Some(escape) = JOB_ESCAPE.get() else {
        return false;
    };
    let args = [
        std::ffi::OsStr::new("--bootstrap"),
        paths.krilld.as_os_str(),
        paths.socket.as_os_str(),
    ];
    let dir = paths.socket.parent().filter(|d| !d.as_os_str().is_empty());
    escape(&paths.holder, &args, dir).is_ok()
}

/// 소켓은 살아 있는데 Hello 전에 닫혔다(업그레이드로 끝나는 구 krilld, 재결합 중 닫힌 구 krilld, 막 뜬 뒤 죽은
/// krilld). 이것만으로 띄우지 않고 기동 락 아래 다시 확인한다.
fn is_transition(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
    )
}

/// `true` if a live `krill-holder` currently holds `<socket>.holder.lock` (meaning it owns the
/// listen socket and is actively keeping `krilld` running or restarting it).
#[cfg(unix)]
fn holder_owns_socket(socket: &Path) -> bool {
    let mut name = OsString::from(socket);
    name.push(".holder.lock");
    let Ok(file) = std::fs::File::open(name) else {
        return false;
    };
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}

#[cfg(not(unix))]
fn holder_owns_socket(_socket: &Path) -> bool {
    false
}

/// `<socket>.lock`을 다른 프로세스가 쥐고 있는지 확인한다.
#[cfg(unix)]
fn socket_lock_held(socket: &Path) -> bool {
    let mut name = OsString::from(socket);
    name.push(".lock");
    let Ok(file) = std::fs::File::open(name) else {
        return false;
    };
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}

/// `<socket>.lock`에 기록된 PID 한 줄을 파싱한다. 자기 자신이나 PID 0/1은 무시한다.
#[cfg(any(unix, test))]
fn parse_lock_pid(content: &str, self_pid: u32) -> Option<u32> {
    let pid = content.trim().parse::<u32>().ok()?;
    (pid > 1 && pid != self_pid).then_some(pid)
}

/// `lsof -n -P -t -- <lock>` 출력에서 유효한 PID 목록을 중복 없이 뽑는다.
#[cfg(any(unix, test))]
fn parse_lsof_pids(stdout: &str, self_pid: u32) -> Vec<u32> {
    let mut pids = Vec::new();
    for line in stdout.lines() {
        if let Ok(pid) = line.trim().parse::<u32>()
            && pid > 1
            && pid != self_pid
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    pids
}

/// `ps -ww -p <pid> -o uid= -o comm=` 출력이 현재 UID의 `krilld` 실행 파일인지 판정한다.
/// `krill-holder`·`krill-app`·기타 프로세스는 절대 일치하지 않는다.
#[cfg(any(unix, test))]
fn is_owned_krilld_ps_output(stdout: &str, expected_uid: u32) -> bool {
    let Some(line) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return false;
    };
    let Some(uid_str) = line.split_whitespace().next() else {
        return false;
    };
    let Ok(uid) = uid_str.parse::<u32>() else {
        return false;
    };
    if uid != expected_uid {
        return false;
    }
    let Some(comm) = line.strip_prefix(uid_str).map(str::trim) else {
        return false;
    };
    if comm.is_empty() {
        return false;
    }
    Path::new(comm)
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name == "krilld")
}

#[cfg(unix)]
fn collect_verified_krilld_pids(
    lock_path: &Path,
    self_pid: u32,
    verify_krilld: &impl Fn(u32) -> bool,
    fallback_lsof: impl FnOnce(&Path, u32) -> Vec<u32>,
) -> Vec<u32> {
    if let Ok(content) = std::fs::read_to_string(lock_path)
        && let Some(pid) = parse_lock_pid(&content, self_pid)
        && verify_krilld(pid)
    {
        return vec![pid];
    }
    fallback_lsof(lock_path, self_pid)
        .into_iter()
        .filter(|&pid| verify_krilld(pid))
        .collect()
}

#[cfg(unix)]
fn lsof_lock_pids(lock_path: &Path, self_pid: u32) -> Vec<u32> {
    let lsof = if Path::new("/usr/sbin/lsof").is_file() {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let Ok(out) = Command::new(lsof)
        .args(["-n", "-P", "-t", "--"])
        .arg(lock_path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_lsof_pids(&String::from_utf8_lossy(&out.stdout), self_pid)
}

#[cfg(unix)]
fn is_owned_krilld_process(pid: u32) -> bool {
    let Ok(out) = Command::new("/bin/ps")
        .args(["-ww", "-p", &pid.to_string(), "-o", "uid=", "-o", "comm="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let expected_uid = rustix::process::getuid().as_raw();
    is_owned_krilld_ps_output(&String::from_utf8_lossy(&out.stdout), expected_uid)
}

#[cfg(unix)]
fn wait_wedged_targets_cleared(
    socket: &Path,
    targets: &[rustix::process::Pid],
    timeout: Duration,
) -> bool {
    use rustix::io::Errno;
    use rustix::process::test_kill_process;
    let poll = Duration::from_millis(10);
    let deadline = Instant::now().checked_add(timeout);
    loop {
        // 락이 풀렸거나, 살아 있는 krill-holder가 죽은 krilld를 즉시 거두고 새 krilld로
        // 교체해 락을 다시 잡았으면(모든 대상 PID가 ESRCH) 멈춘 대상 회수가 끝난 것이다.
        if !socket_lock_held(socket)
            || targets
                .iter()
                .all(|&pid| matches!(test_kill_process(pid), Err(Errno::SRCH)))
        {
            return true;
        }
        let Some(remaining) = deadline.map(|d| d.saturating_duration_since(Instant::now())) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        thread::sleep(poll.min(remaining));
    }
}

/// 소켓에 응답하지 않는 채 `<socket>.lock`만 쥔 멈춘 `krilld`를 회수한다.
/// `krill-holder`는 절대 건드리지 않으며(세션 보존, AGENTS 규칙 1), 현재 UID의 `krilld` 프로세스로
/// 확인된 PID에만 `SIGTERM` → `SIGKILL`을 보낸다. 락이 풀렸으면 `true`.
#[cfg(unix)]
fn recover_wedged_daemon(socket: &Path) -> bool {
    let mut lock_name = OsString::from(socket);
    lock_name.push(".lock");
    let lock_path = PathBuf::from(lock_name);
    recover_wedged_lock_with(
        socket,
        &lock_path,
        std::process::id(),
        is_owned_krilld_process,
        lsof_lock_pids,
        WEDGED_TERM_GRACE,
        WEDGED_KILL_WAIT,
    )
}

#[cfg(unix)]
fn recover_wedged_lock_with(
    socket: &Path,
    lock_path: &Path,
    self_pid: u32,
    verify_krilld: impl Fn(u32) -> bool,
    fallback_lsof: impl FnOnce(&Path, u32) -> Vec<u32>,
    term_grace: Duration,
    kill_wait: Duration,
) -> bool {
    use rustix::process::{Pid, Signal, kill_process};
    if !socket_lock_held(socket) {
        return true;
    }
    let targets: Vec<Pid> =
        collect_verified_krilld_pids(lock_path, self_pid, &verify_krilld, fallback_lsof)
            .into_iter()
            .filter_map(|pid| i32::try_from(pid).ok().and_then(Pid::from_raw))
            .collect();
    if targets.is_empty() {
        return false;
    }
    for &pid in &targets {
        kill_process(pid, Signal::TERM).ok();
    }
    if wait_wedged_targets_cleared(socket, &targets, term_grace) {
        return true;
    }
    for &pid in &targets {
        kill_process(pid, Signal::KILL).ok();
    }
    wait_wedged_targets_cleared(socket, &targets, kill_wait)
}

#[cfg(unix)]
fn is_live_holder_timeout(err: &Error) -> bool {
    matches!(err, Error::Timeout)
        || matches!(err, Error::Io(e) if e.kind() == io::ErrorKind::TimedOut)
}

#[cfg(unix)]
fn await_live_holder_or_recover(
    socket: &Path,
    hello: &ClientHello,
    lock_deadline: Instant,
) -> Result<Option<Connection>, Error> {
    await_live_holder_or_recover_with(
        socket,
        hello,
        LIVE_HOLDER_RECOVERY_WAIT,
        UNDER_LOCK_HELLO_TIMEOUT,
        LAUNCH_TIMEOUT,
        lock_deadline,
        recover_wedged_daemon,
    )
}

#[cfg(unix)]
fn await_live_holder_or_recover_with(
    socket: &Path,
    hello: &ClientHello,
    initial_wait: Duration,
    hello_timeout: Duration,
    retry_wait: Duration,
    lock_deadline: Instant,
    mut recover: impl FnMut(&Path) -> bool,
) -> Result<Option<Connection>, Error> {
    match await_live_holder_within(socket, hello, initial_wait, hello_timeout, lock_deadline) {
        Ok(res) => Ok(res),
        Err(err) if is_live_holder_timeout(&err) && socket_lock_held(socket) && recover(socket) => {
            await_live_holder_within(socket, hello, retry_wait, hello_timeout, lock_deadline)
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn await_live_holder_or_recover(
    socket: &Path,
    hello: &ClientHello,
    lock_deadline: Instant,
) -> Result<Option<Connection>, Error> {
    await_live_holder_within(
        socket,
        hello,
        LAUNCH_TIMEOUT,
        UNDER_LOCK_HELLO_TIMEOUT,
        lock_deadline,
    )
}

#[cfg(unix)]
fn confirm_or_recover_wedged_absent(
    socket: &Path,
    hello: &ClientHello,
    lock_deadline: Instant,
) -> Option<Connection> {
    if !socket_lock_held(socket) {
        return None;
    }
    let remaining = lock_deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    thread::sleep(WEDGED_RECHECK_DELAY.min(remaining));
    if !socket_lock_held(socket) {
        return None;
    }
    let probe_timeout = lock_deadline
        .saturating_duration_since(Instant::now())
        .min(WEDGED_RECHECK_TIMEOUT);
    if probe_timeout < Duration::from_micros(1) {
        return None;
    }
    match probe_watch(socket, hello, probe_timeout) {
        Ok(Some(c)) => Some(c),
        Err(e) if is_absent(&e) || e.kind() == io::ErrorKind::TimedOut => {
            if socket_lock_held(socket) && !holder_owns_socket(socket) {
                recover_wedged_daemon(socket);
            }
            None
        }
        Ok(None) | Err(_) => None,
    }
}

#[cfg(not(unix))]
fn confirm_or_recover_wedged_absent(
    _socket: &Path,
    _hello: &ClientHello,
    _lock_deadline: Instant,
) -> Option<Connection> {
    None
}

#[cfg(unix)]
fn recover_after_probe_timeout(
    socket: &Path,
    hello: &ClientHello,
    err: io::Error,
    lock_deadline: Instant,
) -> Result<Option<Connection>, Error> {
    if !socket_lock_held(socket) {
        return if holder_owns_socket(socket) {
            Err(Error::Io(err))
        } else {
            Ok(None)
        };
    }
    if !recover_wedged_daemon(socket) {
        return Err(Error::Io(err));
    }
    if holder_owns_socket(socket) {
        await_live_holder_within(
            socket,
            hello,
            LAUNCH_TIMEOUT,
            UNDER_LOCK_HELLO_TIMEOUT,
            lock_deadline,
        )
    } else {
        Ok(None)
    }
}

#[cfg(not(unix))]
fn recover_after_probe_timeout(
    _socket: &Path,
    _hello: &ClientHello,
    err: io::Error,
    _lock_deadline: Instant,
) -> Result<Option<Connection>, Error> {
    Err(Error::Io(err))
}

/// Live `krill-holder` still owns `<socket>.holder.lock` while `connect()` returned
/// `NotFound` or `ConnectionRefused` (e.g. cold boot before bind or momentary listen backlog
/// saturation during daemon restart). Waits for that holder's `krilld` instead of issuing
/// `launchctl bootout` (which would SIGTERM the live holder) or spawning a duplicate holder.
///
/// Returns `Ok(Some(c))` once `krilld` answers, `Ok(None)` if the holder exits or `krilld`
/// becomes an orphan (so the caller can launch a new holder), or `Err(Error::Timeout)` /
/// `Err(Error::Io(TimedOut))` if the deadline or per-probe hello timeout expires while the
/// holder lock remains held.
fn await_live_holder_within(
    socket: &Path,
    hello: &ClientHello,
    launch_timeout: Duration,
    hello_timeout: Duration,
    lock_deadline: Instant,
) -> Result<Option<Connection>, Error> {
    let deadline = Instant::now()
        .checked_add(launch_timeout)
        .ok_or(Error::Timeout)?
        .min(lock_deadline);
    let mut attempt = 0u32;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Timeout);
        }
        thread::sleep(retry_delay(attempt).min(remaining));
        attempt = attempt.saturating_add(1);
        let probe_timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(hello_timeout);
        if probe_timeout < Duration::from_micros(1) {
            return Err(Error::Timeout);
        }
        match probe_watch(socket, hello, probe_timeout) {
            Ok(Some(c)) => return Ok(Some(c)),
            Ok(None) => return Ok(None),
            Err(e) if is_absent(&e) && !holder_owns_socket(socket) => return Ok(None),
            Err(e) if is_absent(&e) || is_transition(&e) => {}
            Err(e)
                if e.kind() == io::ErrorKind::TimedOut
                    && probe_timeout < hello_timeout
                    && Instant::now() >= deadline =>
            {
                return Err(Error::Timeout);
            }
            Err(e) => return Err(Error::Io(e)),
        }
    }
}

/// 기동 락 아래에서도 전환 중이면 holder를 띄우지 않고 다음 krilld를 `launch_timeout`과 `lock_deadline`
/// 안쪽까지 기다린다. 다시 보내는 것은 핸드셰이크뿐이라 요청이 두 번 가지 않는다. 붙으면 감시 연결,
/// 소켓이 사라졌거나 고아면 `None`(호출자가 holder를 띄운다). 기한까지 계속 닫히면 마지막 오류.
fn await_successor_within(
    socket: &Path,
    hello: &ClientHello,
    mut last: io::Error,
    launch_timeout: Duration,
    hello_timeout: Duration,
    lock_deadline: Instant,
) -> Result<Option<Connection>, Error> {
    let deadline = Instant::now()
        .checked_add(launch_timeout)
        .ok_or(Error::Timeout)?
        .min(lock_deadline);
    let mut attempt = 0u32;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Io(last));
        }
        thread::sleep(retry_delay(attempt).min(remaining));
        attempt = attempt.saturating_add(1);
        let probe_timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(hello_timeout);
        if probe_timeout < Duration::from_micros(1) {
            return Err(Error::Io(last));
        }
        match probe_watch(socket, hello, probe_timeout) {
            Ok(c) => return Ok(c),
            Err(e) if is_absent(&e) => return Ok(None),
            Err(e) if is_transition(&e) => last = e,
            Err(e) => return Err(Error::Io(e)),
        }
    }
}

fn under_lock_probe_timeout(lock_deadline: Instant) -> Result<Duration, Error> {
    let remaining = lock_deadline.saturating_duration_since(Instant::now());
    let timeout = remaining.min(UNDER_LOCK_HELLO_TIMEOUT);
    if timeout < Duration::from_micros(1) {
        return Err(Error::Timeout);
    }
    Ok(timeout)
}

/// 초기 상태는 전용 감시 연결에서 읽는다. 일반 제어·화면 연결에는 새 프레임을 섞지 않는다.
/// `None`이면 고아 krilld라 소켓이 살아 있어도 holder를 띄워야 한다.
fn probe_watch(
    socket: &Path,
    hello: &ClientHello,
    timeout: Duration,
) -> io::Result<Option<Connection>> {
    let mut watch = watch_hello(hello.role, &hello.name);
    if hello.features & FEAT_HEARTBEAT != 0 {
        watch.features |= FEAT_HEARTBEAT;
    }
    let c = handshake(socket, &watch, timeout)?;
    if c.holder_status == Some(HolderStatus::Orphan) {
        return Ok(None);
    }
    Ok(Some(c))
}

fn finish_handshake(
    socket: &Path,
    hello: &ClientHello,
    watch: Connection,
) -> io::Result<Connection> {
    if is_watch(hello.features) {
        Ok(watch)
    } else {
        let launched = watch.launched;
        drop(watch);
        handshake(socket, hello, default_hello_timeout(hello.role))
            .map(|c| Connection { launched, ..c })
    }
}

fn ready_handshake(socket: &Path, hello: &ClientHello) -> io::Result<Option<Connection>> {
    let first_hello = ready_probe_timeout(hello.role);
    let Some(c) = probe_watch(socket, hello, first_hello)? else {
        return Ok(None);
    };
    finish_handshake(socket, hello, c).map(Some)
}

/// `ready_handshake`의 첫 탐침 타임아웃. 앱 자체 업데이트 준비 창(`KRILL_UPDATE_READY_FILE`)
/// 안에서는 멈춘 구 데몬에 30초를 다 써 롤백되지 않도록 [`HELLO_TIMEOUT`]으로 제한한다.
fn ready_probe_timeout(role: ClientRole) -> Duration {
    ready_probe_timeout_for(
        role,
        cfg!(target_os = "macos"),
        std::env::var_os(UPDATE_READY_ENV).is_some_and(|v| !v.is_empty()),
    )
}

fn ready_probe_timeout_for(role: ClientRole, macos: bool, updating: bool) -> Duration {
    if updating {
        HELLO_TIMEOUT
    } else {
        default_hello_timeout_for(role, macos)
    }
}

/// 기본 앱·CLI 연결이 락 밖에서 `ServerHello`를 기다리는 상한. macOS에서는 피어 코드서명 검증 IO가
/// 느린 머신에서도 붙도록 [`SIGNED_HELLO_TIMEOUT`]을 쓰고, 다른 OS와 hook·명시 기한 경로는
/// [`HELLO_TIMEOUT`]을 쓴다.
fn default_hello_timeout(role: ClientRole) -> Duration {
    default_hello_timeout_for(role, cfg!(target_os = "macos"))
}

fn default_hello_timeout_for(role: ClientRole, macos: bool) -> Duration {
    if macos && matches!(role, ClientRole::App | ClientRole::Cli) {
        HELLO_TIMEOUT.max(SIGNED_HELLO_TIMEOUT)
    } else {
        HELLO_TIMEOUT
    }
}

/// 소켓 파일이 없거나(처음) 죽은 소켓만 남았다(krilld가 죽음).
pub fn is_absent(e: &io::Error) -> bool {
    // Windows AF_UNIX reports a missing socket as WSAENETDOWN (OWE-828).
    if cfg!(windows) && e.raw_os_error() == Some(10050) {
        return true;
    }
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

/// `<소켓>.launch`의 flock을 `timeout`까지 기다려 잡는다. 소켓 디렉터리를 krilld와 같은 규칙(0700)으로
/// 먼저 만든다.
fn launch_lock(socket: &Path, timeout: Duration) -> Result<std::fs::File, Error> {
    if let Some(dir) = socket.parent().filter(|d| !d.as_os_str().is_empty()) {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(Error::Io)?;
    }
    let mut name = OsString::from(socket);
    name.push(".launch");
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(name)
        .map_err(Error::Io)?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or(Error::LockTimeout)?;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(POLL),
            Err(TryLockError::WouldBlock) => return Err(Error::LockTimeout),
            Err(TryLockError::Error(e)) => return Err(Error::Io(e)),
        }
    }
}

/// 이미 떠 있는 krilld에 붙어서 `ServerHello`를 받고 `hello`로 답한 뒤 협상한다(데몬을 띄우지 않는다). 순서는
/// [`crate::ipc`] 핸드셰이크와 같다. `timeout`은 Hello 읽기·쓰기 각각의 상한이고, 돌려준 스트림에는 타임아웃이
/// 없다. 명시한 기한은 그대로 존중한다. macOS 기본 앱·CLI 연결은 [`connect`]가 락 밖 경로에서
/// [`SIGNED_HELLO_TIMEOUT`]으로, 락 안·다른 OS에서는 [`HELLO_TIMEOUT`]으로 이 함수를 부른다. 소켓 파일이
/// 없으면 `NotFound`, krilld가 죽었으면 `ConnectionRefused`.
pub fn handshake(socket: &Path, hello: &ClientHello, timeout: Duration) -> io::Result<Connection> {
    handshake_stream(UnixStream::connect(socket)?, hello, timeout)
}

fn map_blocking_timeout(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::WouldBlock {
        io::ErrorKind::TimedOut.into()
    } else {
        error
    }
}

#[cfg(target_os = "macos")]
fn is_peer_closed_after_einval(stream: &mut UnixStream) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [PollFd::new(
        &*stream,
        PollFlags::IN | PollFlags::HUP | PollFlags::ERR,
    )];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let polled = loop {
        match poll(&mut fds, Some(&zero)) {
            Err(rustix::io::Errno::INTR) => {}
            other => break other,
        }
    };
    if polled.is_ok() && fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR) {
        return true;
    }
    if stream.set_nonblocking(true).is_ok() {
        use std::io::Read as _;
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte) {
                Ok(0) => return true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return true;
                }
                _ => return false,
            }
        }
    }
    false
}

fn handshake_stream(
    mut stream: UnixStream,
    hello: &ClientHello,
    timeout: Duration,
) -> io::Result<Connection> {
    let configured = stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)));
    #[cfg(target_os = "macos")]
    let configured = configured.map_err(|error| {
        // macOS rejects setsockopt with EINVAL after a peer closes, even when
        // bytes (e.g., ServerHello) remain buffered for reading. Confirm closure
        // with a nonblocking poll (POLLHUP/POLLERR) or read before any hello or
        // request was sent. Other invalid arguments (including a zero timeout)
        // retain their original error.
        if !timeout.is_zero()
            && error.raw_os_error() == Some(22)
            && is_peer_closed_after_einval(&mut stream)
        {
            return io::ErrorKind::UnexpectedEof.into();
        }
        error
    });
    configured?;
    let (kind, body) = ipc::read_frame(&mut stream)
        .map_err(map_blocking_timeout)?
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    let (server, daemon_identity, machine_identity, server_ext) =
        ServerHello::decode_with_extensions(kind, &body)?;
    let client_ext = if is_watch(hello.features) {
        0
    } else {
        ipc::EXT_FEATURES & server_ext
    };
    stream
        .write_all(&hello.encode_with_ext(client_ext)?)
        .map_err(map_blocking_timeout)?;
    let negotiated = ipc::negotiate_ext(&server, server_ext, hello, client_ext)
        .ok_or(ipc::Error::Incompatible)?;
    let holder_status = if is_watch(hello.features) && negotiated.features & FEAT_HOLDER_WATCH != 0
    {
        let (kind, body) = ipc::read_frame(&mut stream)
            .map_err(map_blocking_timeout)?
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        Some(HolderStatus::decode(kind, &body)?)
    } else {
        None
    };
    // macOS는 피어가 이미 닫은 소켓의 setsockopt를 EINVAL로 거부한다(OWE-487). 협상은 끝났고 닫힘은 다음
    // 읽기에서 EOF로 드러나므로 실패로 보지 않는다.
    stream.set_read_timeout(None).ok();
    stream.set_write_timeout(None).ok();
    Ok(Connection {
        stream,
        server,
        daemon_identity,
        machine_identity,
        negotiated,
        launched: false,
        holder_status,
    })
}

/// 서명 빌드에서 `launchctl bootstrap gui/<uid>`에 줄 holder 잡 plist(ARCHITECTURE §4 기동, MK-106에서 사용).
///
/// 비지속 잡(`RunAtLoad`, `KeepAlive=false`), 세션이 holder의 프로세스 그룹 밖으로 나가도 죽이지 않게
/// `AbandonProcessGroup`, 스로틀 없는 `ProcessType=Interactive`, 앱에 귀속되는 `AssociatedBundleIdentifiers`.
/// [`DETACH_ARG`]는 넣지 않는다(launchd가 띄운 holder는 자기 setsid 금지, CONVENTIONS A1).
pub fn holder_plist(holder: &str, krilld: &str, socket: &str) -> String {
    let mut args = String::new();
    for a in [holder, krilld, socket] {
        args.push_str("\t\t<string>");
        args.push_str(&escape(a));
        args.push_str("</string>\n");
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{HOLDER_LABEL}</string>
	<key>ProgramArguments</key>
	<array>
{args}	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<false/>
	<key>AbandonProcessGroup</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>AssociatedBundleIdentifiers</key>
	<array>
		<string>{BUNDLE_ID}</string>
	</array>
	<key>SoftResourceLimits</key>
	<dict>
		<key>NumberOfFiles</key>
		<integer>{NOFILE}</integer>
	</dict>
</dict>
</plist>
"#
    )
}

/// plist `<string>` 안에 넣을 수 있게 XML 특수 문자를 바꾼다.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod audit_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    fn audit_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mk-audit-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        d
    }

    #[test]
    fn socket_not_found_with_live_holder_lock_waits_without_launching_duplicate() {
        let d = audit_dir("live-holder-not-found");
        std::fs::create_dir_all(&d).unwrap();
        let sock = d.join("krilld.sock");
        let launched_marker = d.join("duplicate-holder-launched");

        // Do NOT create `sock` so the initial probe observes `io::ErrorKind::NotFound`
        // while `<socket>.holder.lock` is held by a live holder still starting `krilld`.
        let holder_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(d.join("krilld.sock.holder.lock"))
            .unwrap();
        holder_lock.try_lock().unwrap();

        let holder_bin = d.join("fake-holder.sh");
        std::fs::write(
            &holder_bin,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", launched_marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&holder_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let krilld_bin = d.join("fake-krilld");
        std::fs::write(&krilld_bin, b"").unwrap();
        let p = Paths {
            holder: holder_bin,
            krilld: krilld_bin,
            socket: sock.clone(),
        };

        let srv_sock = sock.clone();
        let srv = thread::spawn(move || {
            thread::sleep(Duration::from_millis(120));
            let lis = crate::os::net::UnixListener::bind(&srv_sock).unwrap();
            let (mut stream, _) = lis.accept().unwrap();
            let server = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test-build".into(),
                instance_id: 778,
            };
            stream.write_all(&server.encode().unwrap()).unwrap();
            let _ = ipc::read_frame(&mut stream).unwrap().unwrap();
            stream
                .write_all(&HolderStatus::Linked.encode().unwrap())
                .unwrap();
        });

        let conn = connect(&p, &watch_hello(ClientRole::Cli, "live-holder-not-found")).unwrap();
        assert_eq!(conn.server.instance_id, 778);
        assert!(
            !conn.launched,
            "must wait for existing holder on NotFound without launching duplicate"
        );
        assert!(
            !launched_marker.exists(),
            "must not invoke duplicate holder while .holder.lock is held and socket is NotFound"
        );

        srv.join().unwrap();
        drop(holder_lock);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn await_live_holder_recovers_wedged_daemon_after_hello_timeout() {
        let d = audit_dir("d02-rec");
        std::fs::create_dir_all(&d).unwrap();
        let sock = d.join("krilld.sock");

        // Hold both `.holder.lock` (live holder) and `.lock` (wedged krilld).
        let holder_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(d.join("krilld.sock.holder.lock"))
            .unwrap();
        holder_lock.try_lock().unwrap();
        let daemon_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(d.join("krilld.sock.lock"))
            .unwrap();
        daemon_lock.try_lock().unwrap();

        // Bind a wedged listener that accepts connections and never sends ServerHello.
        let wedged_lis = crate::os::net::UnixListener::bind(&sock).unwrap();
        let held_conns: Arc<Mutex<Vec<UnixStream>>> = Arc::new(Mutex::new(Vec::new()));
        let held_for_wedged = Arc::clone(&held_conns);
        let wedged_thread = thread::spawn(move || {
            if let Ok((stream, _)) = wedged_lis.accept() {
                held_for_wedged.lock().unwrap().push(stream);
            }
        });

        let recovered = AtomicBool::new(false);
        let healthy_handle: Arc<Mutex<Option<thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
        let healthy_for_recover = Arc::clone(&healthy_handle);
        let deadline = Instant::now() + Duration::from_secs(5);

        // `hello_timeout` (120ms) < `initial_wait` (1s) mirrors production
        // `UNDER_LOCK_HELLO_TIMEOUT` (5s) < `LIVE_HOLDER_RECOVERY_WAIT` (6s), where
        // `await_live_holder_within` returns `Err(Error::Io(TimedOut))` rather than `Error::Timeout`.
        let conn = await_live_holder_or_recover_with(
            &sock,
            &watch_hello(ClientRole::Cli, "hello-timeout-recover"),
            Duration::from_secs(1),
            Duration::from_millis(120),
            Duration::from_secs(2),
            deadline,
            |path| {
                recovered.store(true, Ordering::SeqCst);
                std::fs::remove_file(path).ok();
                let healthy_lis = crate::os::net::UnixListener::bind(path).unwrap();
                let handle = thread::spawn(move || {
                    let (mut stream, _) = healthy_lis.accept().unwrap();
                    let server = ServerHello {
                        proto_min: ipc::PROTO_MIN,
                        proto_max: ipc::PROTO_MAX,
                        features: ipc::FEATURES,
                        build: "recovered-build".into(),
                        instance_id: 779,
                    };
                    stream.write_all(&server.encode().unwrap()).unwrap();
                    let _ = ipc::read_frame(&mut stream).unwrap().unwrap();
                    stream
                        .write_all(&HolderStatus::Linked.encode().unwrap())
                        .unwrap();
                });
                *healthy_for_recover.lock().unwrap() = Some(handle);
                true
            },
        )
        .unwrap()
        .expect("should connect to recovered daemon");

        assert!(
            recovered.load(Ordering::SeqCst),
            "TimedOut after hello_timeout under live holder must trigger wedged daemon recovery"
        );
        assert_eq!(conn.server.instance_id, 779);

        if let Some(handle) = healthy_handle.lock().unwrap().take() {
            handle.join().unwrap();
        }
        held_conns.lock().unwrap().clear();
        wedged_thread.join().unwrap();
        drop(daemon_lock);
        drop(holder_lock);
        std::fs::remove_dir_all(&d).ok();
    }
}
