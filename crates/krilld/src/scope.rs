//! 피어 계보(MK-036, T2-D11). 연결한 프로세스가 어느 세션의 후손인지 `LOCAL_PEERPID` + ppid 체인으로 판정한다.
//! 세션 안에서 온 요청(에이전트·hook·에이전트가 실행한 `krill`)도 외부 셸과 같은 전체 권한을 받는다(Orca와 같은
//! 소유자 권한 모델). 계보는 hook 귀속·setup 크기처럼 "어느 세션에서 왔는지"를 알아야 하는 곳에만 쓴다.
//! 거부는 감사 로그에 남긴다.
//!
//! 같은 UID 프로세스는 이미 같은 권한으로 명령을 실행할 수 있으므로 세션 사이를 막는 것은 보안 경계가 아니다
//! (ARCHITECTURE §3). 계보를 끝까지 확인하지 못한 피어만 [`Scope::Restricted`]로 막는다.
//!
//! | 피어 | 범위 |
//! |---|---|
//! | 체인이 세션 루트에 닿지 않고 launchd(PID 1)까지 가거나 확인할 수 없는 부모(종료·PID 재사용·접근 불가)에서 끊김(외부 셸·앱·서비스 아래) | [`Scope::Full`] |
//! | 세션 X 루트 프로세스 또는 그 후손 | [`Scope::Session`]`(X)` — 전체 권한, 출신 세션 X를 기억 |
//! | 피어 PID, 체인 위 프로세스 자신의 부모·시작 시각 조회 실패, 체인이 [`MAX_DEPTH`]를 넘음 | [`Scope::Restricted`] — 어떤 세션도 못 다룸 |

use crate::os::AsFd;
use krill_proto::os::fs::OpenOptionsExt;
use krill_proto::os::net::UnixStream;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::SessionId;

use crate::sys::{self, CodeSign};

/// ppid 체인을 따라 올라가는 최대 단계. 넘으면 조회 실패로 본다.
pub const MAX_DEPTH: usize = 128;
/// 감사 로그가 이 크기를 넘으면 `<path>.1`로 밀어내고 새로 쓴다(직전 한 벌만 보관).
const AUDIT_MAX: u64 = 1 << 20;

/// 피어의 출신과 권한.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// 세션 밖(외부 셸·앱). 전체 권한.
    Full,
    /// 이 세션의 후손. 전체 권한이며 출신 세션을 기억한다.
    Session(SessionId),
    /// 계보 조회 실패. 아무 권한도 없다.
    Restricted,
}

impl Scope {
    /// 모든 세션과 전역 요청을 다룰 수 있는지. 계보를 확인한 피어는 세션 안이든 밖이든 전부 허용한다.
    pub fn full(self) -> bool {
        self != Self::Restricted
    }
}

/// 세션 루트 프로세스(holder가 띄운 셸·에이전트) 목록. PID 재사용을 구분하려고 등록 시점의 시작 시각을 같이 둔다.
#[derive(Debug, Default)]
pub struct Roots {
    pids: HashMap<u32, (SessionId, u64)>,
}

impl Roots {
    /// 세션 `id`의 루트 `pid`를 등록한다(holder `Spawned`·`Session`을 받은 직후).
    ///
    /// # Errors
    /// 프로세스가 이미 없으면 등록하지 않고 오류(남은 후손은 launchd에 입양돼 [`Scope::Full`]로 보인다).
    pub fn insert(&mut self, id: SessionId, pid: u32) -> io::Result<()> {
        let start = sys::start_us(pid)?;
        self.pids.insert(pid, (id, start));
        Ok(())
    }

    /// 세션 `id`의 루트를 지운다(세션 종료).
    pub fn remove(&mut self, id: SessionId) {
        self.pids.retain(|_, (sid, _)| *sid != id);
    }

    /// `pid`가 등록된 루트이고 시작 시각도 같으면(재사용된 PID가 아니면) 그 세션.
    fn session(&self, pid: u32, start_us: impl Fn(u32) -> io::Result<u64>) -> Option<SessionId> {
        let &(id, start) = self.pids.get(&pid)?;
        (start_us(pid).ok()? == start).then_some(id)
    }

    /// `pid`가 세션 `id`의 루트로 기록돼 있는데 시작 시각이 달라졌으면(재사용된 PID) `true`.
    /// 기록이 없거나 시작 시각을 못 읽으면 `false`(살아 있는 세션을 끝난 것으로 보지 않는다).
    pub(crate) fn pid_reused(&self, id: SessionId, pid: u32) -> bool {
        matches!(self.pids.get(&pid), Some(&(sid, start))
            if sid == id && sys::start_us(pid).is_ok_and(|now| now != start))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn insert_with_start_us(&mut self, id: SessionId, pid: u32, start_us: u64) {
        self.pids.insert(pid, (id, start_us));
    }
}

/// 프로세스 조회. 실제는 [`Sys`], 테스트는 가짜 트리.
trait Procs {
    fn parent(&self, pid: u32) -> io::Result<u32>;
    fn start_us(&self, pid: u32) -> io::Result<u64>;
}

struct Sys;

impl Procs for Sys {
    fn parent(&self, pid: u32) -> io::Result<u32> {
        sys::parent_pid(pid)
    }
    fn start_us(&self, pid: u32) -> io::Result<u64> {
        sys::start_us(pid)
    }
}

/// `pid`에서 ppid를 따라 올라가며 범위를 정한다.
///
/// 부모가 자식보다 먼저 시작했음을 확인한 링크만 따른다. 부모 시작 시각을 못 읽거나(이미 끝남, Windows의 다른
/// 사용자·서비스 프로세스) 자식보다 늦으면(죽은 부모의 PID 재사용) 진짜 부모는 이미 없는 것이라, 고아가
/// launchd(1)에 입양된 것처럼 세션 밖([`Scope::Full`])으로 끝낸다. 확인 못 한 링크를 따라가면 남의 계보를 돌다
/// 순환해 [`MAX_DEPTH`]에 걸린다(재부팅한 Windows에서 services 아래 svchost가 wininit의 죽은 부모 PID를 재사용).
/// 이 규칙은 걸음을 일찍 끝낼 뿐 늘리지 않으므로 [`Scope::Session`] 판정이 새로 생기지 않는다.
fn walk(mut pid: u32, roots: &Roots, procs: &impl Procs) -> Scope {
    for _ in 0..MAX_DEPTH {
        if pid <= 1 {
            return Scope::Full; // launchd(1) 또는 kernel_task(0)에 닿음
        }
        if let Some(id) = roots.session(pid, |p| procs.start_us(p)) {
            return Scope::Session(id);
        }
        let (Ok(ppid), Ok(start)) = (procs.parent(pid), procs.start_us(pid)) else {
            return Scope::Restricted;
        };
        if !procs.start_us(ppid).is_ok_and(|p| p <= start) {
            return Scope::Full;
        }
        pid = ppid;
    }
    Scope::Restricted
}

/// `pid`(또는 그 조상)가 루트인 세션. 외부 프로세스이거나 계보를 확인하지 못하면 `None`.
pub fn session_of(pid: u32, roots: &Roots) -> Option<SessionId> {
    match walk(pid, roots, &Sys) {
        Scope::Session(id) => Some(id),
        Scope::Full | Scope::Restricted => None,
    }
}

/// 피어 코드서명 검증 정책 파일 이름(상태 디렉터리 아래, MK-096).
pub const SIGNING_POLICY_FILE: &str = "peer-signing.toml";

/// 피어 코드서명 검증 정책(MK-096). **기본 꺼짐**(Apple Developer 미가입·ad hoc 개발 빌드, 오웬 결정 #1).
/// `require_signed`을 켜거나 요구 식별자·팀을 지정하면 강제된다.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_field_names,
    reason = "TOML 정책 필드는 require_ 접두어로 의도적(설정 가독성)"
)]
pub struct SigningPolicy {
    /// 켜면 전체 범위 피어에 유효한 서명을 요구한다.
    #[serde(default)]
    pub require_signed: bool,
    /// 지정하면 피어 식별자가 이와 같아야 한다(다르면 거부).
    #[serde(default)]
    pub require_identifier: Option<String>,
    /// 지정하면 피어 팀 식별자가 이와 같아야 한다.
    #[serde(default)]
    pub require_team: Option<String>,
}

impl SigningPolicy {
    /// 정책 파일이 있지만 읽지 못했거나 문법·필드가 틀렸을 때의 거부 정책(fail-closed).
    pub fn deny_all() -> Self {
        Self {
            require_signed: true,
            require_identifier: Some("\0invalid-policy".to_owned()),
            require_team: None,
        }
    }

    /// 검증이 강제되는지. 요구 식별자·팀을 지정한 것만으로도 강제다.
    pub fn enforced(&self) -> bool {
        self.require_signed || self.require_identifier.is_some() || self.require_team.is_some()
    }

    /// 강제되지 않으면 항상 통과(기존 동작). 강제되면 유효한 서명 + 지정된 식별자·팀 일치가 필요하다.
    /// 검증 자체가 실패한 피어(`None`·무효)는 미서명으로 보고 거부한다.
    pub fn allows(&self, sign: Option<&CodeSign>) -> bool {
        if !self.enforced() {
            return true;
        }
        let Some(sign) = sign else {
            return false;
        };
        if !sign.valid {
            return false;
        }
        if self
            .require_identifier
            .as_ref()
            .is_some_and(|want| Some(want) != sign.identifier.as_ref())
        {
            return false;
        }
        if self
            .require_team
            .as_ref()
            .is_some_and(|want| Some(want) != sign.team.as_ref())
        {
            return false;
        }
        true
    }

    /// 상태 디렉터리에서 정책을 읽는다. 파일이 없으면 꺼짐(기본값)이고, 파일이 있는데 읽지 못하거나 깨졌으면
    /// fail-closed([`Self::deny_all`])로 거부한다. 빈 식별자·팀은 지정하지 않은 것으로 본다.
    pub fn load(dir: Option<&Path>) -> Self {
        let path = dir.map(|d| d.join(SIGNING_POLICY_FILE));
        let text = match path {
            Some(path) => match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::default(),
                Err(e) => {
                    tracing::warn!(kind = ?e.kind(), errno = e.raw_os_error(), "peer signing policy unreadable");
                    return Self::deny_all();
                }
            },
            None => return Self::default(),
        };
        let mut policy: Self = match toml::from_str(&text) {
            Ok(policy) => policy,
            Err(e) => {
                tracing::warn!(
                    span = ?e.span(),
                    "peer signing policy malformed, denying full peers"
                );
                return Self::deny_all();
            }
        };
        if policy
            .require_identifier
            .as_deref()
            .is_some_and(str::is_empty)
        {
            policy.require_identifier = None;
        }
        if policy.require_team.as_deref().is_some_and(str::is_empty) {
            policy.require_team = None;
        }
        policy
    }
}

/// accept한 연결의 피어.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    /// connect 시점 PID(`LOCAL_PEERPID`). 못 읽었으면 `None`.
    pub pid: Option<u32>,
    pub scope: Scope,
}

impl Peer {
    /// 연결 `s`의 피어 범위를 판정한다. 실패는 오류가 아니라 [`Scope::Restricted`]다.
    pub fn of(s: &UnixStream, roots: &Roots) -> Self {
        let pid = sys::peer_pid(s.as_fd()).ok();
        let scope = pid.map_or(Scope::Restricted, |p| walk(p, roots, &Sys));
        Self { pid, scope }
    }

    /// `op`(정적 이름, 예: `"send"`)로 `target`을 다뤄도 되는지. 안 되면 감사 로그에 한 줄 남기고 `false`.
    /// 감사 로그 쓰기 실패는 판정을 바꾸지 않는다(거부는 그대로 거부).
    pub fn authorize(&self, op: &'static str, target: SessionId, audit: &Audit) -> bool {
        if self.scope.full() {
            return true;
        }
        audit.deny(self, op, target).ok();
        false
    }

    /// 서명 정책을 전체 권한 피어(세션 피어 포함)에 적용한다(MK-096). 정책이 꺼졌거나 제한 피어면 그대로 두고 `false`.
    /// 정책을 못 넘긴 전체 피어는 [`Scope::Restricted`]으로 내리고 감사 로그(`op=peer-sign`)에 남긴 뒤 `true`를
    /// 돌려준다. 호출자는 `true`면 연결을 닫는다(감시 연결 같은 범위 검사가 없는 경로도 막는다).
    pub fn gate_signing(
        &mut self,
        policy: &SigningPolicy,
        sign: Option<&CodeSign>,
        audit: &Audit,
    ) -> bool {
        if !self.scope.full() || policy.allows(sign) {
            return false;
        }
        audit.deny(self, "peer-sign", SessionId(0)).ok();
        self.scope = Scope::Restricted;
        true
    }

    /// 세션 무관 요청(`target=0`) 거부를 감사 로그에 남긴다.
    pub fn deny(&self, op: &'static str, audit: &Audit) {
        audit.deny(self, op, SessionId(0)).ok();
    }
}

/// 거부 감사 로그(append-only 텍스트, 0600). A8: 명령줄·경로·터미널 내용은 남기지 않는다.
#[derive(Debug, Clone)]
pub struct Audit {
    path: PathBuf,
}

impl Audit {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// 한 줄: `<unix 초> deny op=<op> target=<세션> peer_pid=<pid|?> scope=<session:N|restricted|full>`.
    fn deny(&self, peer: &Peer, op: &'static str, target: SessionId) -> io::Result<()> {
        // ponytail: 크기 확인과 rename 사이 경쟁은 한 벌을 더 밀어낼 뿐이다. 거부는 드물어 단순 회전으로 충분하다.
        if fs::metadata(&self.path).is_ok_and(|m| m.len() >= AUDIT_MAX) {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            fs::rename(&self.path, old)?;
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let pid = peer.pid.map_or_else(|| "?".to_owned(), |p| p.to_string());
        let scope = match peer.scope {
            Scope::Full => "full".to_owned(),
            Scope::Session(id) => format!("session:{}", id.0),
            Scope::Restricted => "restricted".to_owned(),
        };
        let line = format!(
            "{secs} deny op={op} target={} peer_pid={pid} scope={scope}\n",
            target.0
        );
        OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&self.path)?
            .write_all(line.as_bytes()) // O_APPEND 한 번 쓰기라 연결 스레드끼리 줄이 섞이지 않는다
    }
}

#[cfg(test)]
mod lineage_tests;
#[cfg(test)]
#[cfg(unix)]
mod tests;
