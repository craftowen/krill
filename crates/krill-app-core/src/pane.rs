//! 칸 하나 ↔ krilld 세션 하나(OWE-490). gpui 없음 — 셸(`main.rs`의 `shell`)이 IO 스레드와 그리기를 맡는다.
//!
//! - **세션**: 칸에 세션이 없거나 krilld 목록에 없으면 제어 연결로 로그인 셸을 만든다([`ensure_session`]). 칸 ↔ 세션은
//!   레이아웃 파일에 저장해 앱을 다시 띄우면 같은 세션에 다시 붙는다(`layout`).
//! - **화면**: 보이는 칸마다 연결 하나로 `Attach(Stream::Screen{known})`([`attach`]) → `Update`를 [`View`]에 적용한다.
//!   적용이 실패하면 RESYNC를 한 번 보내고 스냅샷이 올 때까지 다시 보내지 않는다. 숨긴 칸은 연결을 끊고 상태를 버린다
//!   (MK-035: 앱에 남는 것이 없다).
//! - **입력**: 키 바이트는 칸별 [`Journal`]을 거쳐 같은 연결의 `INPUT`으로 간다(MK-026: 끊긴 동안 보류, 중복 0).
//! - **지연 히스토리**: 위로 스크롤하면 그때 `HISTORY`로 핫 스크롤백을, 다 보면 콜드 페이지를 최신부터 받는다
//!   ([`History`]). 바닥으로 돌아오면 받은 행을 버린다.
//!
//! - **콜드 복원(MK-032)**: 칸의 세션이 krilld 목록에 없으면(재부팅·holder와 krilld 동시 소실) 디스크 기록의 마지막
//!   화면과 스크롤백을 받아 읽기 전용으로 띄운다([`Found::Cold`], [`Pane::show_cold`]). 기록도 없으면 새 세션을 만든다.
//!   잠정 결정 의존: MK-024 세그먼트 저장소(krilld `Request::Cold`)·MK-030 레이아웃. 거부되면 `Found::Cold` 분기와
//!   `show_cold`만 걷어 낸다.
//!
//! 연결은 [`daemon::connect`]로 붙는다(holder까지 죽었을 때만 기동, OWE-491). krilld 기동·재기동은 셸의 감시 연결이 맡는다(MK-025·MK-026).

mod context;
mod diagnostics;
mod hibernation;
mod search_hit;
mod stable_history;

pub use diagnostics::{StartAttempt, record_start_failure};

use krill_proto::os::net::UnixStream;
use std::io::{self, Write};
use std::net::Shutdown;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use krill_proto::SessionId;
use krill_proto::agent::Permission;
pub use krill_proto::control::Program;
use krill_proto::control::{
    AgentLaunch, AgentSettings, Cold, Create, FEAT_AGENTS, FEAT_CLEAR_SCROLLBACK, FEAT_COLD,
    FEAT_CONTROL, FEAT_RESUME, FEAT_SESSION_FORK, Failure, Reply, Request,
};
use krill_proto::daemon::{self, Paths};
use krill_proto::input::{self, InputAck, Journal, Notice, Now};
use krill_proto::ipc::{self, ClientRole};
use krill_proto::roles::{self, FEAT_ROLES};
use krill_proto::screen::{
    ApplyError, Attach, Cell, FEAT_SCREEN, Flags, HistoryRequest, HistoryRows, HistoryScreen,
    Known, MAX_COLS, MAX_HISTORY_ROWS, MAX_LINES, Msg, Refused, Screen, Source, Stream, Update,
    View, kind,
};

/// 칸 크기를 아직 재지 못했을 때의 새 세션 크기. 붙은 뒤 [`Pane::fit`]이 칸 크기로 맞춘다.
pub const SIZE: (u16, u16) = (80, 24);
/// 제어 응답·`Attached`를 기다리는 최대 시간.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// 쓰기가 이만큼 막히면(krilld가 읽지 않음) 연결을 끊고 다시 붙는다.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// 콜드 페이지와 핫 스크롤백의 겹침을 찾을 때 맞춰 보는 핫 맨 위 행 수.
const OVERLAP_ROWS: usize = 8;

use crate::hosts::HostTarget;

fn hello() -> ipc::ClientHello {
    daemon::client_hello(ClientRole::App, "krill-app")
}

fn connect_error(e: daemon::Error) -> io::Error {
    match e {
        daemon::Error::Io(err) => err,
        other => io::Error::other(other.to_string()),
    }
}

/// 붙은 제어 연결.
fn reconnect_conn(target: &HostTarget, need: u64) -> io::Result<daemon::Connection> {
    let c = target.connect(&hello()).map_err(connect_error)?;
    if c.negotiated.features & need != need {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "krilld does not support screen streaming",
        ));
    }
    Ok(c)
}

/// 붙은 제어 연결과 협상한 feature 비트.
fn reconnect(target: &HostTarget, need: u64) -> io::Result<(UnixStream, u64)> {
    let c = reconnect_conn(target, need)?;
    Ok((c.stream, c.negotiated.features))
}

/// 앱이 요청한 krilld 교체(MK-062)와 세션을 만드는 요청(연결부터 답까지)을 직렬화한다. 교체가 끝나는 구 krilld에
/// 닿은 Create·Resume는 답 없이 끊겨 결과를 알 수 없고, 칸은 같은 요청을 다시 보내지 않는다(Windows 실기:
/// 앱 시작 직후 `resume_cold`가 `ConnectionReset` 10054, `outcome_unknown`).
static DAEMON_UPGRADE: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn creating() -> std::sync::RwLockReadGuard<'static, ()> {
    DAEMON_UPGRADE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `target`의 krilld가 이 빌드보다 오래됐으면 교체한다([`HostTarget::upgrade`]). 진행 중인 세션 생성 요청이 끝난 뒤
/// 시작하고, 새 krilld가 받을 때까지 새 생성 요청을 붙든다.
///
/// # Errors
/// [`HostTarget::upgrade`]와 같다.
pub fn upgrade_daemon(
    target: &HostTarget,
    hello: &ipc::ClientHello,
) -> io::Result<Option<ipc::ServerHello>> {
    let _gate = DAEMON_UPGRADE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    target.upgrade(hello)
}

/// 프레임 하나를 기다린다. 닫혔으면 `UnexpectedEof`, 소켓 읽기 시간 초과(`WouldBlock`)는 `TimedOut`.
fn read(s: &mut UnixStream) -> io::Result<(u8, Vec<u8>)> {
    ipc::read_frame(s)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::WouldBlock {
                io::Error::from(io::ErrorKind::TimedOut)
            } else {
                e
            }
        })?
        .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}

/// 세션을 만드는 요청(Create·Resume·Hibernation)을 쓰기 시작한 뒤 답을 받지 못했다(쓰기 중 끊김·끊김·응답 시간
/// 초과·깨진 답). krilld가 이미 세션을 만들었을 수 있으니 자동으로 다시 보내지 않는다. 문구와 종류는 원래 오류 그대로다.
#[derive(Debug)]
struct UnknownOutcome(io::Error);

impl std::fmt::Display for UnknownOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for UnknownOutcome {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

fn unknown_outcome(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), UnknownOutcome(e))
}

/// krilld가 세션을 닫힘·이미 재개됨으로 확정해 거절한 응답([`krill_proto::control::Failure::NoSession`]).
/// 문구는 그대로 두고 타입만 남긴다.
#[derive(Debug)]
struct SessionGone;

impl std::fmt::Display for SessionGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&krill_proto::control::Failure::NoSession, f)
    }
}

impl std::error::Error for SessionGone {}

/// 데몬이 "이 세션은 끝났다"고 확정 응답한 실패인가. attach 거절·일반 `InvalidInput`·전송 오류는 아니다.
#[must_use]
pub fn is_session_gone(e: &io::Error) -> bool {
    matches!(e.get_ref(), Some(inner) if inner.is::<SessionGone>())
}

#[doc(hidden)]
#[must_use]
pub fn session_gone_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, SessionGone)
}

/// 세션을 만드는 요청이 krilld에 닿았는지 알 수 없는 실패다. 같은 요청을 자동으로 다시 보내면 PTY가 둘이 될 수 있다.
#[must_use]
pub fn is_unknown_outcome(e: &io::Error) -> bool {
    matches!(e.get_ref(), Some(inner) if inner.is::<UnknownOutcome>())
}

/// 제어 요청 하나를 보내고 답을 읽는다. 세션을 만드는 요청이면 쓰기 시작한 뒤의 모든 실패를 [`UnknownOutcome`]으로
/// 표시한다(쓰다 끊겨도 krilld가 프레임을 다 받았는지 앱은 알 수 없다).
fn call(s: &mut UnixStream, req: &Request) -> io::Result<Reply> {
    let frame = req.encode()?;
    let reply = s
        .write_all(&frame)
        .and_then(|()| read(s))
        .and_then(|(k, b)| Ok(Reply::decode(k, &b)?));
    let mutates = matches!(
        req,
        Request::Create(_) | Request::Resume { .. } | Request::Hibernation { .. }
    );
    if mutates {
        reply.map_err(unknown_outcome)
    } else {
        reply
    }
}

/// [`ensure_session`]의 결과.
#[derive(Debug)]
pub enum Found {
    /// 붙을 세션. 새로 만들었으면 `true`.
    Live(SessionId, bool),
    /// 프로세스가 사라진 세션의 디스크 기록(읽기 전용, MK-032).
    Cold(SessionId, Cold),
}

/// 디스크에 남은 마지막 화면을 읽는다(AS-27: attach 직전 세션이 끝나 `Refused`→`NotFound`가
/// 돼도 빈 화면 대신 마지막 기록을 보여준다). 없거나 실패하면 `None`.
/// 잠정 결정 의존: MK-024 세그먼트 저장소(krilld `Request::Cold`).
pub fn load_cold(target: impl Into<HostTarget>, session: SessionId) -> Option<Cold> {
    load_cold_inner(&target.into(), session)
        .inspect_err(|error| record_start_failure("load_cold", error, None))
        .ok()
        .flatten()
}

fn load_cold_inner(target: &HostTarget, session: SessionId) -> io::Result<Option<Cold>> {
    let (mut s, features) = reconnect(target, FEAT_CONTROL)?;
    s.set_read_timeout(Some(REPLY_TIMEOUT))?;
    if features & FEAT_COLD == 0 {
        return Ok(None);
    }
    s.write_all(&Request::Cold { session }.encode()?)?;
    let (k, b) = read(&mut s)?;
    match Reply::decode(k, &b)? {
        Reply::Cold(cold) => Ok(Some(cold)),
        Reply::Failed(krill_proto::control::Failure::NoSession) => Ok(None),
        Reply::Failed(failure) => Err(failure_to_io_error(failure)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// 새 데몬이 재개 이력을 디스크에서 제공하는지 확인한다. 구 데몬의 숨은 칸은 보일 때 복원한다.
///
/// # Errors
/// 데몬에 연결하거나 feature를 협상하지 못했다.
pub fn supports_resume_history(target: impl Into<HostTarget>) -> io::Result<bool> {
    let (_, features) = reconnect(&target.into(), FEAT_CONTROL)?;
    Ok(features & krill_proto::control::FEAT_RESUME_HISTORY != 0)
}

/// 세션 `session`의 데몬 쪽 핫·콜드 스크롤백을 제어 연결로 비운다(OWE-873b).
/// 구버전 krilld가 [`FEAT_CLEAR_SCROLLBACK`]을 광고하지 않으면 요청을 보내지 않고 `Ok(false)`를 돌려준다.
///
/// # Errors
/// krilld 연결·프레임 읽기/쓰기가 실패했거나 데몬이 요청을 거부했다.
pub fn clear_scrollback(target: impl Into<HostTarget>, session: SessionId) -> io::Result<bool> {
    let target = target.into();
    let (mut s, features) = reconnect(&target, FEAT_CONTROL)?;
    if features & FEAT_CLEAR_SCROLLBACK == 0 {
        return Ok(false);
    }
    // macOS는 피어가 이미 닫은 소켓의 setsockopt를 EINVAL로 거부한다(OWE-487). 닫힘은 다음 읽기·쓰기에서 드러난다.
    s.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    s.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    s.write_all(&Request::ClearScrollback { session }.encode()?)?;
    let (k, b) = read(&mut s)?;
    match Reply::decode(k, &b)? {
        Reply::ScrollbackCleared => Ok(true),
        Reply::Failed(f) => Err(io::Error::other(f.to_string())),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// 칸이 붙을 세션. `want`가 krilld 목록에 있으면 그것, 없고 디스크 기록이 남았으면 그 콜드 화면, 둘 다 아니면
/// `program`(앱은 로그인 셸)으로 새 세션([`SIZE`]).
///
/// # Errors
/// krilld에 붙지 못했거나 세션을 만들지 못했다(`Failure` 문구).
pub fn ensure_session(
    target: impl Into<HostTarget>,
    want: Option<SessionId>,
    program: &Program,
) -> io::Result<Found> {
    ensure_session_in(
        target,
        want,
        &Create {
            account: None,
            program: program.clone(),
            cwd: Vec::new(),
            cols: SIZE.0,
            rows: SIZE.1,
        },
    )
}

// Runs on the existing pane IO worker before opening a control connection.
fn prepare_status_hook(target: &HostTarget, program: &Program) {
    if target.host().is_local()
        && let Program::Agent { id } = program
    {
        crate::onboarding::actions::ensure_current(id, target.socket());
    }
}

/// [`ensure_session`]과 같되 새 세션은 지정한 폴더·프로그램으로 만든다. 로컬 상태 훅을 먼저 준비한다.
///
/// # Errors
/// krilld에 붙지 못했거나 세션을 만들지 못했다(`Failure` 문구).
pub fn ensure_session_in(
    target: impl Into<HostTarget>,
    want: Option<SessionId>,
    create: &Create,
) -> io::Result<Found> {
    ensure_session_inner(&target.into(), want, create, true, false).map(|(found, _)| found)
}

/// 이미 열린 제어 소켓에서 미리 확인한 [`AgentLaunch`] 결과와 이어 붙일 수 있는 연결.
#[derive(Debug)]
pub struct PreloadedLaunch {
    pub launch: Option<AgentLaunch>,
    conn: Option<daemon::Connection>,
}

impl PreloadedLaunch {
    #[must_use]
    pub fn new(launch: Option<AgentLaunch>) -> Self {
        Self { launch, conn: None }
    }

    fn with_connection(launch: Option<AgentLaunch>, conn: daemon::Connection) -> Self {
        Self {
            launch,
            conn: Some(conn),
        }
    }
}

impl PartialEq for PreloadedLaunch {
    fn eq(&self, other: &Self) -> bool {
        self.launch == other.launch
    }
}

impl Eq for PreloadedLaunch {}

/// [`ensure_session_in`]과 같되 이미 열린 제어 소켓에서 [`AgentLaunch`]까지 함께 확인해,
/// 직후 [`attach_with_launch`]가 별도 제어 소켓을 다시 열지 않게 한다.
pub fn ensure_session_with_launch(
    target: impl Into<HostTarget>,
    want: Option<SessionId>,
    create: &Create,
) -> io::Result<(Found, Option<PreloadedLaunch>)> {
    ensure_session_inner(&target.into(), want, create, true, true)
}

/// 이미 아는 세션만 찾는다: 라이브면 [`Found::Live`], 디스크 기록만 있으면 [`Found::Cold`], 없으면 `None`.
/// 세션을 만들거나 깨우지 않는다 — 앞서 만든 요청의 결과를 모르는 칸([`is_unknown_outcome`])이 쓴다.
///
/// # Errors
/// krilld에 붙지 못했거나 답을 읽지 못했다.
pub fn find_session_in(
    target: impl Into<HostTarget>,
    session: SessionId,
) -> io::Result<Option<Found>> {
    let target = target.into();
    let (mut s, features) = reconnect(&target, FEAT_CONTROL)?;
    s.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    known_session(&target, &mut s, features, session, true, None).map(|(found, _)| found)
}

fn known_session(
    target: &HostTarget,
    s: &mut UnixStream,
    features: u64,
    id: SessionId,
    allow_cold: bool,
    wake_create: Option<&Create>,
) -> io::Result<(Option<Found>, SessionId)> {
    let list = match call(s, &Request::List)? {
        Reply::Sessions(list) => list,
        _ => Vec::new(),
    };
    if list.iter().any(|i| i.session == id) {
        return Ok((Some(Found::Live(id, false)), id));
    }
    if let Some(create) = wake_create
        && let Some(woken) = hibernation::wake(&mut |req| call(s, req), features, id, create)?
    {
        return Ok((Some(Found::Live(woken, true)), id));
    }
    let effective_id = if features & krill_proto::usage::FEAT_PROVIDER_DETAILS != 0 {
        account_handoff(target, id)?.unwrap_or(id)
    } else {
        id
    };
    if effective_id != id {
        if list.iter().any(|i| i.session == effective_id) {
            return Ok((Some(Found::Live(effective_id, false)), effective_id));
        }
        if let Some(create) = wake_create
            && let Some(woken) =
                hibernation::wake(&mut |req| call(s, req), features, effective_id, create)?
        {
            return Ok((Some(Found::Live(woken, true)), effective_id));
        }
    }
    if allow_cold
        && features & FEAT_COLD != 0
        && let Reply::Cold(cold) = call(
            s,
            &Request::Cold {
                session: effective_id,
            },
        )?
    {
        return Ok((Some(Found::Cold(effective_id, cold)), effective_id));
    }
    Ok((None, effective_id))
}

/// # Errors
/// krilld 연결·프레임 읽기가 실패했거나 데몬이 세션 닫힘을 확정했다.
pub fn resolve_observed_session_in(
    target: impl Into<HostTarget>,
    session: SessionId,
    create: &Create,
) -> io::Result<Found> {
    resolve_observed_session_inner(&target.into(), session, create, false).map(|(found, _)| found)
}

/// [`resolve_observed_session_in`]과 같되 열린 제어 연결에서 [`AgentLaunch`]까지 미리 읽고 연결을 유지한다.
///
/// # Errors
/// krilld 연결·프레임 읽기가 실패했거나 데몬이 세션 닫힘을 확정했다.
pub fn resolve_observed_session_with_launch(
    target: impl Into<HostTarget>,
    session: SessionId,
    create: &Create,
) -> io::Result<(Found, Option<PreloadedLaunch>)> {
    resolve_observed_session_inner(&target.into(), session, create, true)
}

fn resolve_observed_session_inner(
    target: &HostTarget,
    session: SessionId,
    create: &Create,
    preload_launch: bool,
) -> io::Result<(Found, Option<PreloadedLaunch>)> {
    let _upgrade = creating();
    let mut conn = reconnect_conn(target, FEAT_CONTROL)?;
    let features = conn.negotiated.features;
    conn.stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    let (found, effective_id) = known_session(
        target,
        &mut conn.stream,
        features,
        session,
        false,
        Some(create),
    )?;
    if let Some(found) = found {
        let launch = match (&found, preload_launch) {
            (Found::Live(live_id, _), true) => preload_agent_launch(conn, *live_id, false),
            _ => None,
        };
        return Ok((found, launch));
    }
    let mut cold_no_session = false;
    if features & FEAT_COLD != 0 {
        match call(
            &mut conn.stream,
            &Request::Cold {
                session: effective_id,
            },
        )? {
            Reply::Cold(cold) => return Ok((Found::Cold(effective_id, cold), None)),
            Reply::Failed(krill_proto::control::Failure::NoSession) => {
                cold_no_session = true;
            }
            Reply::Failed(other) => return Err(failure_to_io_error(other)),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    if features & krill_proto::control::FEAT_SIDEBAR != 0 {
        match call(&mut conn.stream, &Request::Sidebar)? {
            Reply::Sidebar(data) if data.closed_sessions.contains(effective_id) => Err(
                failure_to_io_error(krill_proto::control::Failure::NoSession),
            ),
            Reply::Sidebar(_) => Ok((
                Found::Cold(
                    effective_id,
                    Cold {
                        screen: Vec::new(),
                        history: Vec::new(),
                    },
                ),
                None,
            )),
            Reply::Failed(failure) => Err(failure_to_io_error(failure)),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    } else if cold_no_session {
        Err(failure_to_io_error(
            krill_proto::control::Failure::NoSession,
        ))
    } else {
        Ok((
            Found::Cold(
                effective_id,
                Cold {
                    screen: Vec::new(),
                    history: Vec::new(),
                },
            ),
            None,
        ))
    }
}

/// [`ensure_session_in`]과 같으나 숨은 칸 복원 등에서 콜드 화면 재생(`Request::Cold`)을 거치지 않고
/// 곧바로 라이브 재개(`Request::Resume`)로 이어진다.
///
/// # Errors
/// krilld에 붙지 못했거나 세션을 만들지 못했다(`Failure` 문구).
pub fn ensure_live_session_in(
    target: impl Into<HostTarget>,
    want: Option<SessionId>,
    create: &Create,
) -> io::Result<(SessionId, bool)> {
    match ensure_session_inner(&target.into(), want, create, false, false)?.0 {
        Found::Live(id, created) => Ok((id, created)),
        Found::Cold(id, _) => Ok((id, false)),
    }
}

fn preload_agent_launch(
    mut conn: daemon::Connection,
    session: SessionId,
    fresh_non_agent: bool,
) -> Option<PreloadedLaunch> {
    let features = conn.negotiated.features;
    if fresh_non_agent || features & (FEAT_CONTROL | FEAT_AGENTS) != FEAT_CONTROL | FEAT_AGENTS {
        return Some(PreloadedLaunch::with_connection(None, conn));
    }
    match call(&mut conn.stream, &Request::AgentLaunch { session }).ok()? {
        Reply::AgentLaunch(launch) => Some(PreloadedLaunch::with_connection(launch, conn)),
        _ => None,
    }
}

/// 세션 생성·재개 실패를 운영 로그에 남긴다. 2026-10-29 "새 AI 세션이 되다가 안 된다가"를 신고받았으나 앱 로그에
/// 실패 흔적이 전혀 없어 원인을 추적할 수 없었다. 종류·에이전트 여부·재개 여부만 남기고 경로·오류 문구는 남기지 않는다.
fn ensure_session_inner(
    target: &HostTarget,
    want: Option<SessionId>,
    create: &Create,
    allow_cold: bool,
    preload_launch: bool,
) -> io::Result<(Found, Option<PreloadedLaunch>)> {
    let started = std::time::Instant::now();
    let result = ensure_session_attempt(target, want, create, allow_cold, preload_launch);
    match &result {
        Err(error) if !(want.is_some() && is_session_gone(error)) => tracing::warn!(
            kind = ?error.kind(),
            failure = diagnostics::failure_code(error),
            agent = matches!(create.program, Program::Agent { .. }),
            resume = want.is_some(),
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "session create failed"
        ),
        Ok(_) if started.elapsed() >= Duration::from_secs(2) => tracing::info!(
            agent = matches!(create.program, Program::Agent { .. }),
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "session create slow"
        ),
        Err(_) | Ok(_) => {}
    }
    result
}

fn ensure_session_attempt(
    target: &HostTarget,
    want: Option<SessionId>,
    create: &Create,
    allow_cold: bool,
    preload_launch: bool,
) -> io::Result<(Found, Option<PreloadedLaunch>)> {
    prepare_status_hook(target, &create.program);
    let _upgrade = creating();
    let mut conn = reconnect_conn(target, FEAT_CONTROL)?;
    let features = conn.negotiated.features;
    conn.stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    let mut effective_want = want;
    if let Some(id) = want {
        let (found, effective_id) = known_session(
            target,
            &mut conn.stream,
            features,
            id,
            allow_cold,
            Some(create),
        )?;
        if let Some(found) = found {
            let launch = match (&found, preload_launch) {
                (Found::Live(session, _), true) => preload_agent_launch(conn, *session, false),
                _ => None,
            };
            return Ok((found, launch));
        }
        effective_want = Some(effective_id);
    }
    if create.account.is_some() && features & krill_proto::usage::FEAT_ACCOUNT_POLICY == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "krilld does not support session account selection",
        ));
    }
    if matches!(&create.program, Program::Agent { id } if id.starts_with("fork:"))
        && features & FEAT_SESSION_FORK == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "krilld does not support session forking; update the daemon",
        ));
    }
    // 디스크 출력이 없거나 기록을 껐어도 옛 에이전트 ID는 Resume으로 이어야 한다.
    let req = match effective_want.filter(|_| features & FEAT_RESUME != 0) {
        Some(session) => Request::Resume {
            session,
            create: create.clone(),
        },
        None => Request::Create(create.clone()),
    };
    let fresh_non_agent = matches!(&req, Request::Create(_))
        && matches!(create.program, Program::Login | Program::Custom { .. });
    match call(&mut conn.stream, &req)? {
        Reply::Created { session, .. } | Reply::Resumed { session, .. } => {
            let launch = preload_launch
                .then(|| preload_agent_launch(conn, session, fresh_non_agent))
                .flatten();
            Ok((Found::Live(session, true), launch))
        }
        Reply::Failed(f) => Err(failure_to_io_error(f)),
        _ => Err(unexpected_reply()),
    }
}

/// 세션을 만드는 요청에 디코딩은 됐지만 해석할 수 없는 답이 왔다. 만들어졌는지 모르니 결과 불명으로 다룬다.
fn unexpected_reply() -> io::Error {
    unknown_outcome(io::ErrorKind::InvalidData.into())
}

pub fn failure_to_io_error(failure: krill_proto::control::Failure) -> io::Error {
    match failure {
        krill_proto::control::Failure::NoHolder => {
            diagnostics::failure_error(io::ErrorKind::Other, failure)
        }
        krill_proto::control::Failure::Os(errno) => io::Error::from_raw_os_error(errno),
        krill_proto::control::Failure::NoSession => {
            io::Error::new(io::ErrorKind::InvalidInput, SessionGone)
        }
        other => diagnostics::failure_error(io::ErrorKind::InvalidInput, other),
    }
}

/// Resolve a durable handoff before a missing old terminal can create a fresh conversation.
fn account_handoff(target: &HostTarget, old: SessionId) -> io::Result<Option<SessionId>> {
    use krill_proto::usage::{UsageReply, UsageRequest};
    let mut connection = target.connect(&hello()).map_err(connect_error)?;
    connection.stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    connection
        .stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .ok();
    connection
        .stream
        .write_all(&UsageRequest::ListAccounts.encode()?)?;
    let (kind, body) = read(&mut connection.stream)?;
    let UsageReply::Accounts(snapshot) = UsageReply::decode(kind, &body)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let mut current = old;
    for _ in 0..snapshot.details.handoffs.len().min(128) {
        let Some(next) = snapshot
            .details
            .handoffs
            .iter()
            .find(|h| h.from == current)
            .and_then(|h| h.to)
        else {
            break;
        };
        if next == current {
            break;
        }
        current = next;
    }
    Ok((current != old).then_some(current))
}

/// 종료·콜드 세션 `session`을 다시 시작한다(MK-052). krilld가 [`FEAT_RESUME`]을 협상했으면
/// [`Request::Resume`]`(claude --resume <id>, codex resume [<id>])`으로, 구 데몬이면 [`Request::Create`]로
/// 새 세션을 만든다.
///
/// 잠정 결정 의존: OWE-397 [MK-032] 콜드 복원 뷰(`Found::Cold`·`Shell::restart`). 거부되면 이 함수와
/// `Request::Resume` 경로를 걷어 낸다.
///
/// # Errors
/// krilld에 붙지 못했거나 세션을 만들지 못했다(`Failure` 문구).
pub fn resume_session(
    target: impl Into<HostTarget>,
    session: Option<SessionId>,
    program: &Program,
) -> io::Result<SessionId> {
    resume_session_in(
        target,
        session,
        &Create {
            account: None,
            program: program.clone(),
            cwd: Vec::new(),
            cols: SIZE.0,
            rows: SIZE.1,
        },
    )
}

/// [`resume_session`]과 같되 에이전트 기록이 없을 때의 기본 폴더·프로그램을 지정한다.
///
/// # Errors
/// krilld에 붙지 못했거나 세션을 만들지 못했다(`Failure` 문구).
pub fn resume_session_in(
    target: impl Into<HostTarget>,
    session: Option<SessionId>,
    create: &Create,
) -> io::Result<SessionId> {
    resume_session_inner(&target.into(), session, create, false).map(|(id, _)| id)
}

/// [`resume_session_in`]과 같되 열린 제어 소켓에서 [`AgentLaunch`]도 함께 읽는다.
pub fn resume_session_with_launch(
    target: impl Into<HostTarget>,
    session: Option<SessionId>,
    create: &Create,
) -> io::Result<(SessionId, Option<PreloadedLaunch>)> {
    resume_session_inner(&target.into(), session, create, true)
}

fn resume_session_inner(
    target: &HostTarget,
    session: Option<SessionId>,
    create: &Create,
    preload_launch: bool,
) -> io::Result<(SessionId, Option<PreloadedLaunch>)> {
    prepare_status_hook(target, &create.program);
    let _upgrade = creating();
    let mut conn = reconnect_conn(target, FEAT_CONTROL)?;
    let features = conn.negotiated.features;
    conn.stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    if create.account.is_some() && features & krill_proto::usage::FEAT_ACCOUNT_POLICY == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "krilld does not support session account selection",
        ));
    }
    let req = match session.filter(|_| features & FEAT_RESUME != 0) {
        Some(session) => Request::Resume {
            session,
            create: create.clone(),
        },
        None => Request::Create(create.clone()),
    };
    let fresh_non_agent = matches!(&req, Request::Create(_))
        && matches!(create.program, Program::Login | Program::Custom { .. });
    match call(&mut conn.stream, &req)? {
        Reply::Created { session, .. } | Reply::Resumed { session, .. } => {
            let launch = preload_launch
                .then(|| preload_agent_launch(conn, session, fresh_non_agent))
                .flatten();
            Ok((session, launch))
        }
        Reply::Failed(f) => Err(failure_to_io_error(f)),
        _ => Err(unexpected_reply()),
    }
}

/// 설정 UI의 IPC 경계. gpui 테스트는 소켓 대신 인메모리 구현을 쓴다(CONVENTIONS §6).
pub trait AgentClient: std::fmt::Debug + Send + Sync {
    fn settings(&self, paths: &Paths, permission: Option<Permission>) -> io::Result<AgentSettings>;

    fn settings_for(
        &self,
        target: &HostTarget,
        permission: Option<Permission>,
    ) -> io::Result<AgentSettings> {
        let fallback = Paths {
            socket: target.socket().to_path_buf(),
            holder: std::path::PathBuf::new(),
            krilld: std::path::PathBuf::new(),
        };
        self.settings(target.local_paths().unwrap_or(&fallback), permission)
    }
}

#[derive(Debug)]
pub struct DaemonAgents;

impl AgentClient for DaemonAgents {
    fn settings(&self, paths: &Paths, permission: Option<Permission>) -> io::Result<AgentSettings> {
        agent_settings(paths, permission)
    }

    fn settings_for(
        &self,
        target: &HostTarget,
        permission: Option<Permission>,
    ) -> io::Result<AgentSettings> {
        agent_settings(target, permission)
    }
}

/// 전역 권한·프로필 조회 또는 저장. 저장 응답을 받은 뒤에만 UI 토글 값을 바꾼다.
pub fn agent_settings(
    target: impl Into<HostTarget>,
    permission: Option<Permission>,
) -> io::Result<AgentSettings> {
    let target = target.into();
    match agent_call(&target, &Request::AgentSettings { permission })? {
        Some(Reply::AgentSettings(settings)) => Ok(settings),
        None => Err(io::ErrorKind::Unsupported.into()),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn agent_call(target: &HostTarget, request: &Request) -> io::Result<Option<Reply>> {
    let conn = target.connect(&hello()).map_err(connect_error)?;
    if conn.negotiated.features & (FEAT_CONTROL | FEAT_AGENTS) != FEAT_CONTROL | FEAT_AGENTS {
        return Ok(None); // 이전 데몬에는 새 variant를 보내지 않는다.
    }
    let mut stream = conn.stream;
    stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    stream.write_all(&request.encode()?)?;
    let (kind, body) = read(&mut stream)?;
    match Reply::decode(kind, &body)? {
        // A missing session is permanent: without NotFound the pane retries forever and never
        // reaches the handoff/cold/Resume path that decides what happened to it.
        Reply::Failed(Failure::NoSession) => Err(diagnostics::failure_error(
            io::ErrorKind::NotFound,
            Failure::NoSession,
        )),
        Reply::Failed(failure) => Err(diagnostics::failure_error(io::ErrorKind::Other, failure)),
        reply => Ok(Some(reply)),
    }
}

/// 화면 연결의 쓰기 쪽. `write` 한 번(프레임 하나)을 쓰기 스레드에 넘기고 바로 돌아온다 — 큰 붙여넣기도 UI 스레드를
/// 막지 않는다(OWE-579). 쓰기가 실패하거나 [`WRITE_TIMEOUT`]만큼 막히면, 또는 이 값을 버리면 스레드가 소켓을 닫는다.
/// 그러면 읽는 쪽이 EOF를 받아 셸이 다시 붙는다(끊긴 채 열린 연결에 입력이 보류되지 않는다).
/// 큐 적재 실패는 즉시 소켓을 종료해 재연결 중 이전 큐의 미전송 입력을 추가로 보내지 않는다.
#[derive(Debug)]
pub struct Writer {
    send: mpsc::SyncSender<PendingWrite>,
    bytes: Arc<AtomicUsize>,
    socket: Arc<UnixStream>,
    failed: bool,
}

/// 설계 상한: ACK 대기 입력 1MiB와 제어 프레임 여유를 합친다. 쓰는 중인 프레임도 포함한다.
const WRITE_QUEUE_BYTES: usize = 2 << 20;
const WRITE_QUEUE_FRAMES: usize = 1_024;

#[derive(Debug)]
struct PendingWrite {
    frame: Vec<u8>,
    bytes: Arc<AtomicUsize>,
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        self.bytes.fetch_sub(self.frame.len(), Ordering::Relaxed);
    }
}

impl Writer {
    /// # Errors
    /// 소켓 설정이나 스레드 만들기가 실패했다.
    pub fn spawn(s: UnixStream) -> io::Result<Self> {
        Self::spawn_for(s, None)
    }

    fn spawn_for(s: UnixStream, target: Option<HostTarget>) -> io::Result<Self> {
        s.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
        let socket = Arc::new(s);
        let stream = Arc::clone(&socket);
        let (tx, rx) = mpsc::sync_channel::<PendingWrite>(WRITE_QUEUE_FRAMES);
        let bytes = Arc::new(AtomicUsize::new(0));
        thread::Builder::new()
            .name("pane-writer".to_owned())
            .spawn(move || {
                let _connection_owner = target;
                while let Ok(frame) = rx.recv() {
                    if stream.as_ref().write_all(&frame.frame).is_err() {
                        break;
                    }
                }
                stream.shutdown(Shutdown::Both).ok();
            })?;
        Ok(Self {
            send: tx,
            bytes,
            socket,
            failed: false,
        })
    }

    fn fail(&mut self, kind: io::ErrorKind) -> io::Error {
        self.failed = true;
        // Pane abandons this stream on write failure. Stop queued writes before
        // a replacement connection can deliver newer input to the same PTY.
        self.socket.shutdown(Shutdown::Both).ok();
        kind.into()
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |held| {
                held.checked_add(buf.len())
                    .filter(|n| *n <= WRITE_QUEUE_BYTES)
            })
            .map_err(|_| self.fail(io::ErrorKind::WouldBlock))?;
        let pending = PendingWrite {
            frame: buf.to_vec(),
            bytes: Arc::clone(&self.bytes),
        };
        self.send.try_send(pending).map_err(|error| {
            self.fail(match error {
                mpsc::TrySendError::Full(_) => io::ErrorKind::WouldBlock,
                mpsc::TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe,
            })
        })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 붙은 화면 스트림. `reader`는 IO 스레드가 막고 읽고, `writer`는 UI가 쓴다(같은 소켓).
#[derive(Debug)]
pub struct Linked {
    pub reader: UnixStream,
    pub writer: Writer,
    /// 붙은 krilld 세대(`ServerHello::instance_id`).
    pub instance: u64,
    /// 전역 토글과 무관한 세션 생성 당시의 권한. 이전 데몬·일반 셸은 None.
    pub launch: Option<AgentLaunch>,
    /// `FEAT_ROLES`를 협상했다(칸 크기를 보낼 수 있다).
    pub features: u64,
    /// `FEAT_SEARCH` 협상 여부(MK-059).
    pub search: bool,
}

/// `session`에 화면 스트림으로 붙는다. `known`은 가진 화면(같은 세대·revision이면 krilld가 스냅샷을 생략).
///
/// # Errors
/// 붙지 못했다. 세션이 없으면 `NotFound`.
pub fn attach(
    target: impl Into<HostTarget>,
    session: SessionId,
    known: Option<Known>,
) -> io::Result<Linked> {
    attach_with_launch(target, session, known, None)
}

/// [`attach`]와 같되 이미 확인한 [`AgentLaunch`]와 제어 소켓이 있으면 같은 연결에서 바로 [`Attach`]를 시도하고,
/// 구버전 데몬이 제어 루프 뒤 소켓을 닫으면 새 화면 연결로 투명하게 폴백한다.
pub fn attach_with_launch(
    target: impl Into<HostTarget>,
    session: SessionId,
    known: Option<Known>,
    preloaded_launch: Option<PreloadedLaunch>,
) -> io::Result<Linked> {
    let target = target.into();
    let (launch, reused_conn) = match preloaded_launch {
        Some(PreloadedLaunch { launch, conn }) => (launch, conn),
        None => (
            match agent_call(&target, &Request::AgentLaunch { session })? {
                Some(Reply::AgentLaunch(launch)) => launch,
                None => None,
                _ => return Err(io::ErrorKind::InvalidData.into()),
            },
            None,
        ),
    };
    if let Some(conn) = reused_conn
        && conn.negotiated.features & FEAT_SCREEN != 0
    {
        match attach_on_connection(&target, conn, session, known, launch.clone()) {
            Ok(linked) => return Ok(linked),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                ) => {}
            Err(err) => return Err(err),
        }
    }
    let c = target.connect(&hello()).map_err(connect_error)?;
    attach_on_connection(&target, c, session, known, launch)
}

fn attach_on_connection(
    target: &HostTarget,
    c: daemon::Connection,
    session: SessionId,
    known: Option<Known>,
    launch: Option<AgentLaunch>,
) -> io::Result<Linked> {
    if c.negotiated.features & FEAT_SCREEN == 0 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let search = c.negotiated.features & krill_proto::search::FEAT_SEARCH != 0;
    let mut s = c.stream;
    s.write_all(
        &Attach {
            session,
            stream: Stream::Screen { known },
        }
        .encode()?,
    )?;
    s.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    let (k, b) = read(&mut s)?;
    if k == kind::REFUSED {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{:?}", Refused::decode(k, &b)?),
        ));
    }
    krill_proto::screen::Attached::decode(k, &b)?;
    s.set_read_timeout(None).ok();
    let writer = Writer::spawn_for(s.try_clone()?, Some(target.clone()))?;
    Ok(Linked {
        reader: s,
        writer,
        instance: c.server.instance_id,
        launch,
        features: c.negotiated.features,
        search,
    })
}

/// [`Pane::frame`]의 결과(셸이 할 일).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Events {
    /// One-shot history status; retain the current grid, selection and connection.
    pub history_notice: Option<String>,
    /// 보이는 화면이 바뀌었다.
    pub redraw: bool,
    pub bell: bool,
    /// 세션이 끝났다(마지막 화면은 남는다).
    pub closed: bool,
    pub notice: Option<Notice>,
    /// 프로그램이 OSC 52로 쓴 클립보드 값(MK-033). 셸이 시스템 클립보드에 쓴다.
    pub clipboard: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Live,
    /// 콜드 화면(읽기 전용, 연결 없음).
    Cold,
    /// 세션 프로세스가 끝났다(마지막 화면은 남는다, MK-052).
    Closed,
}

#[derive(Debug, Default, Clone)]
struct SearchState {
    supported: bool,
    req: u32,
    pending: Option<u32>,
    query: String,
    options: krill_proto::search::Options,
    pattern: Option<(
        String,
        krill_proto::search::Options,
        Option<krill_proto::search::Pattern>,
    )>,
    top_request: Option<TopRequest>,
    cursor: Option<krill_proto::search::Cursor>,
    result: Option<krill_proto::search::SearchResult>,
    /// 스크롤백(Hot/Cold) 일치의 이웃 행 요청 번호. 늦은 답·스크롤·입력·연결 끊김 때 버린다.
    hist_req: Option<u32>,
    /// 이웃 행이 오면 고정 보기로 둘 일치 자리(출처 안 행 번호·하이라이트 범위).
    hist_target: Option<SearchTarget>,
    /// 스크롤백 일치를 고정 보기로 두어 히스토리를 가렸는지. 스크롤·입력·검색 닫기·화면 일치 때 걷는다.
    scrolled: bool,
    /// 현재 활성 일치 1개(데몬이 준 범위).
    highlight: Option<crate::terminal::Highlight>,
    /// 화면 일치는 출력 갱신 때 셀 내용을 다시 확인한다. 수동 이동 뒤에는 재활성화하지 않는다.
    track_screen_hit: bool,
    /// 보이는 화면의 일치 범위 전부(활성 포함 가능, 엷게 칠한다).
    highlights: Vec<crate::terminal::Highlight>,
    row_marks: Vec<Vec<(u16, u16)>>,
}

/// 맨 위 이동은 페이지의 행 수를 먼저 확인한 뒤 화면 크기만큼만 읽는다.
#[derive(Debug, Clone, Copy)]
struct TopRequest {
    req: u32,
    source: Source,
    total: Option<u32>,
}

/// 이웃 행(`HISTORY_ROWS`)이 오면 고정 보기로 둘 자리.
#[derive(Debug, Clone, Copy)]
struct SearchTarget {
    row: u32,
    column: u16,
    cols: u16,
}

/// 화면에 그릴 검색 일치 상한(OWE-868). 한 글자 검색어·거대 화면에서도 프레임당 quad를 묶는다.
const MAX_SEARCH_MARKS: usize = 1_000;

/// 한 행에서 리터럴 검색어와 겹치지 않게 일치하는 칸 범위들을 돌려준다.
/// 데몬(`krilld::search`)의 `text_spans`와 같은 셀→글자 대응(SPACER 건너뜀, 넓은 문자 2칸)이다.
#[cfg(all(test, unix))]
fn find_matches(row: &[Cell], query: &str) -> Vec<(u16, u16)> {
    find_matches_with_options(
        row,
        query,
        krill_proto::search::Options {
            case_sensitive: true,
            regex: false,
        },
    )
}

#[cfg(all(test, unix))]
fn find_matches_with_options(
    row: &[Cell],
    query: &str,
    options: krill_proto::search::Options,
) -> Vec<(u16, u16)> {
    if query.is_empty() {
        return Vec::new();
    }
    let Ok(pattern) = options.compile(query) else {
        return Vec::new();
    };
    find_matches_with_pattern(row, &pattern)
}

fn find_matches_with_pattern(
    row: &[Cell],
    pattern: &krill_proto::search::Pattern,
) -> Vec<(u16, u16)> {
    let mut text = String::new();
    let mut spans: Vec<(usize, usize, u16, u16)> = Vec::new();
    for (column, cell) in row.iter().enumerate() {
        if cell.flags.contains(Flags::SPACER) {
            continue;
        }
        let Ok(column) = u16::try_from(column) else {
            break;
        };
        let start = text.len();
        text.push(cell.ch);
        text.extend(&cell.zerowidth);
        let end_column = column.saturating_add(if cell.flags.contains(Flags::WIDE) {
            2
        } else {
            1
        });
        spans.push((start, text.len(), column, end_column));
    }
    let mut out = Vec::new();
    for matched in pattern
        .find_iter(&text)
        .filter(|m| !m.is_empty())
        .take(MAX_SEARCH_MARKS)
    {
        let byte = matched.start();
        let end = matched.end();
        let mut overlaps = spans.iter().filter(|span| span.1 > byte && span.0 < end);
        let Some(first) = overlaps.next() else {
            continue;
        };
        let last = overlaps.next_back().unwrap_or(first);
        out.push((first.2, last.3.saturating_sub(first.2)));
    }
    out
}

impl SearchState {
    fn clear_matches(&mut self) {
        self.pattern = None;
        self.row_marks.clear();
        self.cursor = None;
        self.result = None;
        self.hist_req = None;
        self.hist_target = None;
        self.highlight = None;
        self.track_screen_hit = false;
        self.highlights.clear();
    }

    fn clear(&mut self) {
        self.pending = None;
        self.query.clear();
        self.top_request = None;
        self.scrolled = false;
        self.clear_matches();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountInput {
    Normal,
    Switching,
    Failed,
    Delivering,
}

/// 칸 하나의 연결 상태: 화면 스트림·입력 장부·지연 히스토리. IO는 `out`(붙어 있을 때의 쓰기 쪽)에만 한다.
#[derive(Debug)]
pub struct Pane<W> {
    /// 화면·입력이 가리키는 세션.
    session: Option<SessionId>,
    view: View,
    instance: u64,
    features: u64,
    journal: Journal,
    modes: krill_proto::term_modes::Modes,
    history: History,
    context: Option<context::Copy>,
    search: SearchState,
    out: Option<W>,
    /// RESYNC를 보냈고 스냅샷을 기다린다.
    resync: bool,
    state: State,
    shown: Rc<Screen>,
    /// 칸에 들어가는 (열, 행). 셸이 그린 자리로 잰다([`Pane::fit`]).
    grid: Option<(u16, u16)>,
    /// 이 연결로 보낸 크기.
    sent: Option<(u16, u16)>,
    /// 칸이 방금 보이게 됐다. 그사이 다른 클라이언트가 바꾼 크기를 한 번만 되찾는다([`Pane::show`]).
    reclaim: bool,
    /// 이 연결이 `FEAT_ROLES`를 협상했다.
    roles: bool,
    account_input: AccountInput,
    /// `INPUT_ACK` 왕복 시간의 지수 이동 평균(ms). 원격 예측 로컬 에코 자동 활성화 기준.
    input_rtt_ewma_ms: Option<f32>,
}

impl<W> Default for Pane<W> {
    fn default() -> Self {
        Self {
            session: None,
            view: View::default(),
            instance: 0,
            features: 0,
            journal: Journal::new(),
            modes: krill_proto::term_modes::Modes::default(),
            history: History::default(),
            context: None,
            search: SearchState::default(),
            out: None,
            resync: false,
            state: State::Live,
            shown: Rc::default(),
            grid: None,
            sent: None,
            reclaim: false,
            roles: false,
            account_input: AccountInput::Normal,
            input_rtt_ewma_ms: None,
        }
    }
}

impl<W: Write> Pane<W> {
    pub fn session(&self) -> Option<SessionId> {
        self.session
    }

    /// 보낸 입력의 ACK가 깨어 있는 시간으로 PROBE 이상 지연됐다. 셸이 배너로 보인다.
    pub fn stalled(&self, now: Now) -> bool {
        self.journal.stalled(now)
    }

    pub fn is_linked(&self) -> bool {
        self.out.is_some()
    }

    pub fn features(&self) -> u64 {
        self.features
    }

    /// 콜드 화면을 띄우고 있다(읽기 전용, MK-032).
    pub fn is_cold(&self) -> bool {
        self.state == State::Cold
    }

    /// 붙어 있는 세션의 프로세스가 끝났다(Restart 칩 표시, MK-052).
    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    /// 프로세스가 사라진 세션의 마지막 화면과 스크롤백을 읽기 전용으로 띄운다. 입력은 버리고, 스크롤은 받은
    /// 스크롤백 안에서만 한다.
    ///
    /// # Errors
    /// 화면 키프레임이 잘못됐다(아무것도 바꾸지 않는다).
    pub fn show_cold(&mut self, session: SessionId, cold: Cold) -> Result<(), ApplyError> {
        let mut screen = Screen::default();
        screen.apply(cold.screen)?;
        screen.cursor.visible = false;
        *self = Self {
            session: Some(session),
            view: View {
                screen,
                ..View::default()
            },
            history: History::fixed(cold.history),
            state: State::Cold,
            ..Self::default()
        };
        self.refresh();
        Ok(())
    }

    /// 지금 그릴 화면(스크롤했으면 히스토리를 위에 붙인 것). 커서는 krilld 화면 기준이다.
    pub fn shown(&self) -> Rc<Screen> {
        Rc::clone(&self.shown)
    }

    /// krilld 화면(스크롤과 무관).
    pub fn modes(&self) -> krill_proto::term_modes::Modes {
        self.modes
    }

    pub fn screen(&self) -> &Screen {
        &self.view.screen
    }

    /// 최근 `INPUT_ACK` 왕복 시간의 지수 이동 평균(ms). 아직 측정 전이면 `None`.
    #[must_use]
    pub fn input_rtt_ewma_ms(&self) -> Option<f32> {
        self.input_rtt_ewma_ms
    }

    /// 재접속 때 [`attach`]에 줄 값. 이 세션의 화면을 끝까지 받았을 때만.
    pub fn known(&self, session: SessionId) -> Option<Known> {
        (self.session == Some(session))
            .then(|| self.view.known(self.instance))
            .flatten()
    }

    /// 칸에 들어가는 (열, 행). 아직 재지 않았으면 `None`.
    pub fn grid(&self) -> Option<(u16, u16)> {
        self.grid
    }

    /// 칸이 방금 보이게 됐다(탭 전환, 덮던 화면이 닫힘). 그사이 다른 클라이언트가 세션 크기를 바꿨으면 다음
    /// [`Pane::fit`]이 한 번 되찾는다. 계속 보이는 칸은 되찾지 않는다. 두 기기가 서로 다른 크기로 보면 다시 그릴
    /// 때마다 뺏고 뺏겨 PTY 크기가 번갈아 바뀐다.
    pub fn show(&mut self) {
        self.reclaim = true;
    }

    /// 보이게 된 뒤 세션 크기가 칸과 달라 되찾아야 한다. 이미 같으면 되찾을 일을 끝낸다.
    pub fn reclaims(&mut self, want: (u16, u16)) -> bool {
        let s = &self.view.screen;
        if s.cols == 0 || s.lines == 0 {
            return false;
        }
        if (s.cols, s.lines) == want {
            self.reclaim = false;
        }
        self.reclaim
    }

    /// 칸 크기가 (열, 행)이다. 붙어 있고 보낸 크기와 다르면 `Resize`·`Focus`로 PTY를 맞춘다(MK-050: 이 연결이 크기
    /// 주인이 된다). 끊겨 있으면 다음 [`Pane::link`]에서 보낸다. 쓰기가 실패하면 연결을 끊고 그 알림.
    pub fn fit(&mut self, cols: u16, rows: u16) -> Option<Notice> {
        let want = (cols.clamp(1, MAX_COLS), rows.clamp(1, MAX_LINES));
        self.grid = Some(want);
        if self.sent == Some(want) && !self.reclaims(want) {
            return None;
        }
        if !self.roles || self.out.is_none() {
            return None;
        }
        self.sent = Some(want);
        self.reclaim = false;
        let failed = self
            .send(&roles::Request::Resize {
                cols: want.0,
                rows: want.1,
            })
            .is_err()
            || self.send(&roles::Request::Focus).is_err();
        failed.then(|| self.unlink()).flatten()
    }

    /// `session`에 붙었다. 다른 세션이면 화면을 버리고, 보류 입력은 같은 세션(처음 붙는 칸이면 그 세션)에만 보낸다
    /// (MK-026). 버린 입력은 알림으로. `roles`면 잰 칸 크기를 보낸다([`Pane::fit`]).
    /// 콜드 세션을 재개해 새 세션으로 이어 붙을 때는 콜드 화면·스크롤백을 새 세션 위쪽 히스토리로 보존한다(OWE-842).
    pub fn link(
        &mut self,
        session: SessionId,
        instance: u64,
        out: W,
        features: u64,
        now: Now,
    ) -> Vec<Notice> {
        let was_cold = self.state == State::Cold;
        let was_static = matches!(self.state, State::Cold | State::Closed);
        // 처음 붙는 칸(아직 세션 없음)에서 친 입력은 그 첫 세션에 간다.
        let same = if self.session.is_none_or(|s| s == session) {
            input::Incarnation::Same
        } else {
            input::Incarnation::Changed
        };
        let prior_from_cold = if same == input::Incarnation::Changed
            && was_cold
            && features & krill_proto::control::FEAT_RESUME_HISTORY == 0
        {
            Some(self.collect_cold_prior())
        } else {
            None
        };
        if same == input::Incarnation::Changed || self.instance != instance {
            self.view = View::default();
            self.modes = krill_proto::term_modes::Modes::default();
            self.state = State::Live;
        }
        if same == input::Incarnation::Changed {
            self.forget_search_view();
            if let Some(prior) = prior_from_cold {
                self.history = History::with_prior(prior);
            } else {
                self.history.clear_all();
            }
            self.search.clear();
        } else if was_static {
            // Reattaching to the same session after a transient cold/closed view must
            // release the fixed history lock so live scrollback fetching resumes.
            self.forget_search_view();
            self.history.clear_all();
        }
        self.search.supported = true;
        self.search.pending = None;
        self.search.cursor = None;
        if self.search.track_screen_hit {
            self.search.highlight = None;
            self.search.track_screen_hit = false;
        }
        self.search.hist_req = None;
        self.search.hist_target = None;
        if let Some(cache) = self.history.stable.as_mut() {
            cache.expire();
        }
        self.session = Some(session);
        self.instance = instance;
        self.out = Some(out);
        self.resync = false;
        self.features = features;
        self.roles = features & FEAT_ROLES != 0;
        self.sent = None;
        if matches!(self.state, State::Cold | State::Closed) {
            self.state = State::Live;
        }
        let mut notices = if features & krill_proto::input::FEAT_INPUT == 0 {
            self.journal
                .discard_held(input::Fate::Unsupported)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let (frames, relink_notices) = if self.account_switching() {
            self.journal.pause();
            (Vec::new(), Vec::new())
        } else {
            self.journal.relink(same, now)
        };
        notices.extend(relink_notices);
        for f in frames {
            if let Some(n) = self.send(&f).err().and_then(|()| self.unlink()) {
                notices.push(n);
            }
        }
        if let Some((cols, rows)) = self.grid {
            notices.extend(self.fit(cols, rows));
        }
        if self.out.is_some()
            && self.view.screen.lines > 0
            && self.history.stable.is_none()
            && self.history.offset > 0
        {
            self.fetch();
        }
        notices
    }

    /// 연결이 끊겼다. ack를 못 받은 입력은 결과를 모른다(알림).
    pub fn unlink(&mut self) -> Option<Notice> {
        self.out = None;
        self.context = None;
        self.history.pending = None;
        self.search.top_request = None;
        self.search.pending = None;
        self.search.cursor = None;
        self.search.hist_req = None;
        self.search.hist_target = None;
        self.journal.unlink()
    }

    /// Keep typing in the bounded journal instead of sending new prompts to the old account.
    pub fn pause_account_input(&mut self) {
        self.account_input = AccountInput::Switching;
        self.journal.pause();
    }

    /// A replacement session is being prepared: the original's end is expected, not a failure.
    pub fn awaiting_account_replacement(&self) -> bool {
        self.account_input == AccountInput::Switching
    }

    pub fn account_switching(&self) -> bool {
        matches!(
            self.account_input,
            AccountInput::Switching | AccountInput::Failed
        )
    }

    pub fn account_switch_failed(&self) -> bool {
        self.account_input == AccountInput::Failed
    }

    /// Keep a hidden pane alive until its held prompts have reached the replacement PTY.
    pub fn keep_account_input(&self) -> bool {
        self.account_switching()
            || self.account_input == AccountInput::Delivering && self.journal.has_pending_input()
    }

    /// 계정 전환 때문에 붙들려 아직 보내지 못한 입력이 있다. [`Self::show_cold`]는 이 입력을 지우므로 먼저 확인한다.
    #[must_use]
    pub fn holds_account_input(&self) -> bool {
        self.account_switching() && self.has_pending_input()
    }

    /// 아직 데몬이 확인하지 않은 보류·미확정 입력이 저널에 남아 있으면 `true`.
    pub fn has_pending_input(&self) -> bool {
        self.journal.has_pending_input()
    }

    pub fn input_receipt(&self) -> input::Receipt {
        self.journal.receipt()
    }

    pub fn input_delivery(&self, receipt: input::Receipt) -> input::Delivery {
        self.journal.delivery(receipt)
    }

    /// Held input reaches the original account only after an acknowledged cancellation or when
    /// the switch is still queued behind a busy agent.
    /// Failed switches keep their journal paused for an explicit recovery decision.
    pub fn resume_account_input(&mut self, failed: bool, now: Now) -> Vec<Notice> {
        if failed {
            self.account_input = AccountInput::Failed;
            self.journal.pause();
            return Vec::new();
        }
        if !self.account_switching() {
            return Vec::new();
        }
        self.account_input = if self.journal.has_pending_input() {
            AccountInput::Delivering
        } else {
            AccountInput::Normal
        };
        let mut notices = Vec::new();
        if self.out.is_some() {
            let (frames, relink_notices) = self.journal.relink(input::Incarnation::Same, now);
            notices.extend(relink_notices);
            for frame in frames {
                if let Some(notice) = self.send(&frame).err().and_then(|()| self.unlink()) {
                    notices.push(notice);
                }
            }
        }
        notices
    }

    /// An explicit account handoff keeps only unsent input and the last picture, which the
    /// replacement's first frame replaces. In-flight bytes remain uncertain and are never
    /// replayed to another PTY.
    pub fn handoff_account(&mut self, session: SessionId) -> Option<Notice> {
        let notice = self.unlink();
        let journal = std::mem::take(&mut self.journal);
        let grid = self.grid;
        let shown = Rc::clone(&self.shown);
        let account_input = if journal.has_pending_input() {
            AccountInput::Delivering
        } else {
            AccountInput::Normal
        };
        *self = Self {
            session: Some(session),
            journal,
            grid,
            shown,
            account_input,
            ..Self::default()
        };
        notice
    }

    /// Send a mouse report only to the live, unpaused PTY. Reports must not consume the held
    /// prompt budget, reset scrollback, or appear as lost user input after a disconnect.
    pub fn report(&mut self, bytes: &[u8]) -> Option<Notice> {
        if self.state != State::Live
            || self.out.is_none()
            || self.account_switching()
            || self.features & krill_proto::input::FEAT_INPUT == 0
        {
            return None;
        }
        let frame = self.journal.report(bytes)?;
        self.send(&frame).err().and_then(|()| self.unlink())
    }

    /// 사용자 입력. 스크롤 중이면 바닥으로 돌아간다. 보류 한도를 넘으면 알림.
    pub fn input(&mut self, bytes: &[u8], now: Now) -> Option<Notice> {
        self.search.top_request = None;
        if self.state != State::Live && !self.account_switching() {
            return None;
        }
        // 새 입력 뒤 늦게 도착한 검색 결과가 터미널을 다시 이동시키지 않게 한다.
        self.search.pending = None;
        self.search.track_screen_hit = false;
        let had_mark = self.search.highlight.take().is_some();
        self.search.hist_req = None;
        self.search.hist_target = None;
        let view_dropped = self.forget_search_view();
        if self.history.offset != 0 || had_mark || view_dropped {
            self.history.reset();
            self.refresh();
        }
        if self.out.is_some() && self.features & krill_proto::input::FEAT_INPUT == 0 {
            return Some(Notice {
                fate: input::Fate::Unsupported,
                bytes: bytes.to_vec(),
            });
        }
        match self.journal.input(bytes, now) {
            Ok(frames) => frames
                .iter()
                .find_map(|f| self.send(f).err().and_then(|()| self.unlink())),
            Err(n) => Some(n),
        }
    }

    /// 맨 위는 이력을 전부 적재하지 않고 가장 오래된 페이지의 화면 분량만 보여 준다.
    pub fn scroll_top(&mut self) {
        self.clear_search();
        if self.out.is_none() || self.is_cold() {
            self.scroll(isize::MAX);
            return;
        }
        if self.features & krill_proto::screen::FEAT_HISTORY_VIEW != 0
            && self.history.prior.is_empty()
        {
            self.scroll(isize::MAX);
            if self
                .history
                .stable
                .as_ref()
                .is_none_or(|c| !c.is_stopped() && c.complete_total().is_none())
            {
                self.history.offset = usize::MAX;
                self.fetch();
            }
        } else {
            self.history.reset();
            self.request_top(Source::Cold { page: 0 }, None);
        }
    }

    fn request_top(&mut self, source: Source, total: Option<u32>) {
        let count = self.view.screen.lines.clamp(1, MAX_HISTORY_ROWS);
        self.history.req = self.history.req.wrapping_add(1);
        let req = self.history.req;
        let request = HistoryRequest {
            req,
            source,
            skip: total.map_or(0, |total| total.saturating_sub(u32::from(count))),
            count: if total.is_some() { count } else { 1 },
        };
        self.search.top_request = Some(TopRequest { req, source, total });
        if self.send(&request).is_err() {
            self.search.top_request = None;
            self.unlink();
        }
    }

    fn top_rows(&mut self, rows: &HistoryRows) -> bool {
        let Some(top) = self.search.top_request.filter(|top| top.req == rows.req) else {
            return false;
        };
        self.search.top_request = None;
        if top.total.is_none() {
            if rows.total > 0 {
                self.request_top(top.source, Some(rows.total));
            } else if matches!(top.source, Source::Cold { .. }) {
                self.request_top(Source::Hot, None);
            }
        } else {
            let req = self.history.req;
            let prior = std::mem::take(&mut self.history.prior);
            let mut window = rows.rows.clone();
            window.resize(usize::from(self.view.screen.lines), Vec::new());
            self.history = History::fixed(window);
            self.history.req = req;
            self.history.prior = prior;
            self.history.offset = self.history.rows.len();
            self.search.scrolled = true;
        }
        true
    }

    /// 화면을 `lines`행 위로(음수면 아래로) 넘긴다. 필요하면 히스토리를 요청한다. 화면이 바뀌면 `true`.
    pub fn scroll(&mut self, lines: isize) -> bool {
        self.search.top_request = None;
        self.search.pending = None;
        self.search.track_screen_hit = false;
        let had_mark = self.search.highlight.take().is_some();
        let had_fetch =
            self.search.hist_req.take().is_some() || self.search.hist_target.take().is_some();
        let view_dropped = self.forget_search_view();
        let before = self.history.visible();
        self.history.scroll(lines);
        self.fetch();
        self.freeze_screen_if_scrolled();
        let changed = self.history.visible() != before || had_mark || had_fetch || view_dropped;
        if changed {
            self.refresh();
        }
        changed
    }

    fn freeze_screen_if_scrolled(&mut self) {
        if self.history.visible() > 0
            && self.history.frozen_screen.is_none()
            && self.view.screen.lines > 0
        {
            self.history.frozen_screen = Some(HistoryScreen::from_screen(&self.view.screen));
        }
    }

    /// 스크롤바 클릭·드래그로 `target_offset`(바닥 기준 위로 올린 행 수)으로 바로 이동한다.
    /// `retain_at_bottom`이 참이면 드래그 중 0에 닿아도 받아 둔 스크롤백을 버리지 않아
    /// 마우스를 다시 위로 끌어도 끊기지 않는다.
    pub fn scroll_to_offset(&mut self, target_offset: usize, retain_at_bottom: bool) -> bool {
        self.search.top_request = None;
        self.search.pending = None;
        self.search.track_screen_hit = false;
        let had_mark = self.search.highlight.take().is_some();
        let had_fetch =
            self.search.hist_req.take().is_some() || self.search.hist_target.take().is_some();
        let view_dropped = self.forget_search_view();
        let before = self.history.visible();
        let screen_lines = usize::from(self.view.screen.lines);
        self.history
            .scroll_to(target_offset, screen_lines, retain_at_bottom);
        if self.history.offset > 0 {
            self.fetch();
        }
        self.freeze_screen_if_scrolled();
        let changed = self.history.visible() != before || had_mark || had_fetch || view_dropped;
        if changed {
            self.refresh();
        }
        changed
    }

    /// 스크롤바 드래그를 마쳤을 때 바닥(0)에 멈춰 있으면 보류했던 스크롤백을 정리한다.
    pub fn finish_scroll_drag(&mut self) -> bool {
        if self.history.offset == 0
            && (self.history.frozen_screen.is_some()
                || self.history.visible() > 0
                || (!self.history.fixed
                    && (!self.history.rows.is_empty() || self.history.stable.is_some())))
        {
            self.history.reset();
            self.refresh();
            true
        } else {
            false
        }
    }

    /// 화면 바닥 위로 올린 행 수(0 = 라이브). 셸이 스크롤바·바닥 복귀 배지를 그릴 때 쓴다(OWE-873).
    pub fn scroll_offset(&self) -> usize {
        self.history.visible()
    }

    /// 버퍼 기준 줄의 행([`krill_term::select::Anchored`]: 라이브 화면 맨 위가 0, 스크롤백은 음수).
    /// 받지 않았거나 버린 스크롤백이면 `None`.
    pub fn row(&self, line: i64) -> Option<Vec<Cell>> {
        if let Ok(v) = usize::try_from(line) {
            if self.history.visible() > 0
                && let Some(frozen) = &self.history.frozen_screen
            {
                return (v < frozen.rows.len().max(usize::from(self.view.screen.lines)))
                    .then(|| frozen.rows.get(v).cloned().unwrap_or_default());
            }
            return (v < usize::from(self.view.screen.lines))
                .then(|| self.view.screen.rows.get(v).cloned().unwrap_or_default());
        }
        let idx = usize::try_from(line.checked_neg()?.checked_sub(1)?).ok()?;
        self.history.row(idx).cloned()
    }

    /// 받아 둔 스크롤백 행 수(화면 바로 위부터). 아직 도착하지 않은 요청분은 세지 않는다(OWE-873).
    pub fn scrollback_len(&self) -> usize {
        self.history.total_len()
    }

    /// 스크롤백을 버리고 바닥으로 돌아간다(⌘K, OWE-873 / OWE-873b).
    /// 데몬이 [`FEAT_CLEAR_SCROLLBACK`]을 협상했으면 [`Request::ClearScrollback`]을 함께 보내
    /// 핫·콜드 스크롤백을 비우고, 구버전 데몬이면 로컬 히스토리만 비운다.
    pub fn clear_scrollback(&mut self) {
        self.search.top_request = None;
        self.search.pending = None;
        self.search.hist_req = None;
        self.search.hist_target = None;
        self.search.track_screen_hit = false;
        let had_mark = self.search.highlight.take().is_some();
        let view_dropped = self.forget_search_view();
        let had_local = self.history.offset != 0
            || !self.history.rows.is_empty()
            || !self.history.prior.is_empty()
            || self.history.stable.is_some()
            || self.history.frozen_screen.is_some();
        self.history.clear_scrollback();
        if had_local || view_dropped || had_mark {
            self.refresh();
        }
        if self.state == State::Live && self.out.is_some() {
            let result = if self.features & krill_proto::term_modes::FEAT_CLEAR_VIEWPORT != 0 {
                self.send(&krill_proto::term_modes::ClearViewport)
            } else if self.features & FEAT_CLEAR_SCROLLBACK != 0
                && let Some(session) = self.session
            {
                self.send(&Request::ClearScrollback { session })
            } else {
                Ok(())
            };
            if result.is_err() {
                self.unlink();
            }
        }
    }

    /// krilld에서 온 프레임 하나. 연결을 끊어야 하는 오류(모르는 kind·디코드 실패·쓰기 실패)면 `Err`.
    ///
    /// # Errors
    /// 상대가 프로토콜을 어겼거나 응답(RESYNC·HISTORY)을 쓰지 못했다.
    pub fn frame(&mut self, k: u8, body: &[u8]) -> io::Result<Events> {
        let mut ev = Events::default();
        if let Some(cache) = self.history.stable.as_mut() {
            ev.history_notice = cache.take_notice().or(ev.history_notice);
        }
        match k {
            krill_proto::term_modes::TERM_MODES => {
                self.modes = krill_proto::term_modes::Modes::decode(k, body)?;
            }
            kind::UPDATE => {
                let u = Update::decode(k, body)?;
                let (done, bells) = (u.done, self.view.screen.bells);
                if self.view.apply(u).is_err() {
                    self.view.revision = None;
                    if !self.resync {
                        self.resync = true;
                        self.write(&ipc::encode_frame(kind::RESYNC, &[])?)?;
                    }
                } else if done {
                    self.resync = false;
                    ev.bell = self.view.screen.bells != bells;
                    ev.redraw = true;
                    if self.history.stable.is_some() || self.history.offset > 0 {
                        self.fetch();
                    }
                    self.freeze_screen_if_scrolled();
                    self.refresh();
                }
            }
            kind::HISTORY_VIEW_ROWS => {
                let reply = krill_proto::screen::HistoryViewRows::decode(k, body)?;
                if let Some(cache) = self.history.stable.as_mut() {
                    let accepted = cache.accept(reply);
                    ev.redraw = accepted.redraw;
                    ev.history_notice = cache.take_notice().or(ev.history_notice);
                    if cache.is_stopped() {
                        self.history.offset = cache.visible();
                    } else if let Some(total) = cache.complete_total() {
                        self.history.offset = self.history.offset.min(total);
                    }
                    let should_reset = self.history.offset == 0 && !cache.is_pending();
                    if let Some(screen) = accepted.screen {
                        self.history.frozen_screen = Some(screen);
                    }
                    if should_reset {
                        self.history.reset();
                    } else {
                        self.freeze_screen_if_scrolled();
                    }
                    if ev.redraw {
                        self.refresh();
                    }
                    self.fetch();
                }
            }
            kind::HISTORY_ROWS => {
                let before = self.history.visible();
                let rows = HistoryRows::decode(k, body)?;
                if self.top_rows(&rows) || self.search_hist_rows(&rows) {
                    ev.redraw = true;
                    self.refresh();
                } else {
                    if self.context_rows(&rows) {
                        ev.clipboard = self.advance_context()?;
                    } else {
                        self.history.rows(rows);
                    }
                    self.fetch();
                    self.freeze_screen_if_scrolled();
                    ev.redraw = self.history.visible() != before;
                    if ev.redraw {
                        self.refresh();
                    }
                }
            }
            krill_proto::search::kind::SEARCH_RESULT => {
                let r = krill_proto::search::SearchResult::decode(k, body)?;
                if self.search.pending == Some(r.req) {
                    self.search.pending = None;
                    self.search.hist_req = None;
                    self.search.hist_target = None;
                    // 스크롤백 일치는 이웃 행이 올 때 다시 두기 전에는 활성 표시를 비운다.
                    self.search.highlight = None;
                    self.search.track_screen_hit = false;
                    if let Some(hit) = &r.hit {
                        self.search.cursor = Some(krill_proto::search::Cursor {
                            snapshot: r.snapshot,
                            index: hit.index,
                        });
                        match hit.source {
                            krill_proto::search::Source::Hot => {
                                self.request_search_neighborhood(Source::Hot, hit);
                            }
                            krill_proto::search::Source::Cold { page } => {
                                self.request_search_neighborhood(Source::Cold { page }, hit);
                            }
                            krill_proto::search::Source::Screen => {
                                self.forget_search_view();
                                self.history.reset();
                                self.search.track_screen_hit = true;
                            }
                        }
                    } else {
                        self.search.highlight = None;
                        // 미완료 검색은 일치 없음이 아니다. 과거 화면과 다음 찾기 위치를 유지한다.
                        if !r.incomplete {
                            self.search.cursor = None;
                            self.forget_search_view();
                        }
                    }
                    self.search.result = Some(r);
                    ev.redraw = true;
                    self.refresh();
                }
            }
            input::kind::INPUT_ACK => {
                let (notice, rtt) = self
                    .journal
                    .ack_with_rtt(&InputAck::decode(k, body)?, std::time::Instant::now());
                ev.notice = notice;
                if let Some(rtt) = rtt {
                    let sample = rtt.as_secs_f32() * 1000.0;
                    self.input_rtt_ewma_ms = Some(match self.input_rtt_ewma_ms {
                        Some(prev) => prev * 0.75 + sample * 0.25,
                        None => sample,
                    });
                }
                if self.account_input == AccountInput::Delivering
                    && !self.journal.has_pending_input()
                {
                    self.account_input = AccountInput::Normal;
                }
            }
            kind::CLOSED => {
                krill_proto::screen::Closed::decode(k, body)?;
                self.state = State::Closed;
                self.input_rtt_ewma_ms = None;
                ev.notice = self.unlink();
                self.history.fixed = true;
                self.history.phase = Phase::Done;
                if let Some(cache) = self.history.stable.as_mut() {
                    cache.close();
                    self.history.offset = cache.visible();
                }
                self.view.screen.cursor.visible = false;
                self.refresh();
                ev.closed = true;
                ev.redraw = true;
            }
            krill_proto::clipboard::CLIPBOARD => {
                ev.clipboard = Some(krill_proto::clipboard::Clipboard::decode(k, body)?.text);
            }
            krill_proto::control::kind::REPLY => {
                Reply::decode(k, body)?;
            }
            // REFUSED: 이 연결에서 받을 수 없는 요청을 보냈다(구 krilld). ROLE_ACK: [`Pane::fit`]의 응답(거절돼도 PTY
            // 크기가 그대로일 뿐). 둘 다 무시.
            kind::REFUSED | roles::kind::ROLE_ACK => {}
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        Ok(ev)
    }

    fn fetch(&mut self) {
        let lines = usize::from(self.view.screen.lines);
        if let Some(cache) = self.history.stable.as_mut() {
            cache.show(self.history.offset, lines);
        }
        if self.out.is_some()
            && self.history.offset > 0
            && !self.history.fixed
            && self.history.prior.is_empty()
            && (self.history.stable.is_some() || self.history.rows.is_empty())
            && self.features & krill_proto::screen::FEAT_HISTORY_VIEW != 0
        {
            if lines > 0
                && let Some(session) = self.session
            {
                let cache = self
                    .history
                    .stable
                    .get_or_insert_with(|| stable_history::Cache::new(session));
                let next_req = self.history.req.wrapping_add(1);
                if let Some(req) = cache.next(self.history.offset, lines, next_req) {
                    self.history.req = next_req;
                    if self.send(&req).is_err() {
                        self.unlink();
                    }
                }
            }
            return;
        }
        // A retained token is terminal after reconnect/feature loss; never accumulate invisible legacy rows.
        if self.history.stable.is_some() {
            return;
        }
        if self.out.is_some()
            && let Some(req) = self.history.next_request(lines)
            && self.send(&req).is_err()
        {
            self.unlink();
        }
    }

    fn send<M: Msg>(&mut self, m: &M) -> Result<(), ()> {
        let f = m.encode().map_err(|_| ())?;
        self.write(&f).map_err(|_| ())
    }

    fn write(&mut self, frame: &[u8]) -> io::Result<()> {
        match &mut self.out {
            Some(o) => o.write_all(frame),
            None => Ok(()),
        }
    }

    fn refresh(&mut self) {
        let lines = usize::from(self.view.screen.lines);
        if let Some(cache) = self.history.stable.as_mut()
            && !cache.can_compose(lines)
        {
            if cache.is_stopped() {
                cache.fit_stopped_lines(lines);
                self.history.offset = cache.visible();
                if self.history.offset == 0 {
                    self.history.reset();
                }
            } else {
                return;
            }
        }
        #[cfg(target_os = "macos")]
        let _work = crate::responsiveness::work("pane.refresh");
        let mut s = self.history.compose(&self.view.screen);
        krill_proto::screen::normalize_screen_links(&mut s.rows, &mut s.links);
        let previous = if *self.shown == s {
            Rc::clone(&self.shown)
        } else {
            std::mem::replace(&mut self.shown, Rc::new(s))
        };
        self.search
            .refresh_screen_hit(&self.shown, self.view.revision);
        self.refresh_search_marks(&previous);
    }

    /// 보이는 화면의 검색 일치 범위를 전부 다시 찾는다(OWE-868). 활성 일치는 그대로 둔다.
    fn refresh_search_marks(&mut self, previous: &Screen) {
        self.search.highlights.clear();
        if self.search.query.is_empty() || self.search.result.is_none() {
            self.search.row_marks.clear();
            return;
        }
        if self
            .search
            .pattern
            .as_ref()
            .is_none_or(|(query, options, _)| {
                *query != self.search.query || *options != self.search.options
            })
        {
            self.search.row_marks.clear();
            self.search.pattern = Some((
                self.search.query.clone(),
                self.search.options,
                self.search.options.compile(&self.search.query).ok(),
            ));
        }
        let Some((_, _, Some(pattern))) = &self.search.pattern else {
            return;
        };
        let mut processed = 0;
        let mut recomputed = 0usize;
        for (line, row) in self.shown.rows.iter().enumerate() {
            if self.search.highlights.len() >= MAX_SEARCH_MARKS {
                break;
            }
            let Ok(line) = u16::try_from(line) else {
                break;
            };
            let index = usize::from(line);
            processed = index + 1;
            if self.search.row_marks.len() <= index {
                self.search.row_marks.resize_with(index + 1, Vec::new);
                recomputed += 1;
                self.search.row_marks[index] = find_matches_with_pattern(row, pattern);
            } else if previous.rows.get(index) != Some(row) {
                recomputed += 1;
                self.search.row_marks[index] = find_matches_with_pattern(row, pattern);
            }
            for &(column, cols) in &self.search.row_marks[index] {
                if self.search.highlights.len() >= MAX_SEARCH_MARKS {
                    break;
                }
                self.search
                    .highlights
                    .push(crate::terminal::Highlight { line, column, cols });
            }
        }
        self.search.row_marks.truncate(processed);
        tracing::trace!(
            rows = processed,
            recomputed,
            marks = self.search.highlights.len(),
            "terminal search marks"
        );
    }

    /// 스크롤백 일치의 이웃 행을 달라고 데몬에 요청한다(OWE-868). 일치 행이 뷰포트 안에 오도록
    /// `HISTORY` 한 번으로 화면 높이만큼 가져오고, 답이 오면 고정 보기로 둔다. 쓰기가 실패하면 연결을 끊는다.
    fn request_search_neighborhood(&mut self, source: Source, hit: &krill_proto::search::Hit) {
        let lines = usize::from(self.view.screen.lines.max(1));
        let above = lines / 2;
        let below = lines.saturating_sub(above).saturating_sub(1);
        let depth = u64::from(hit.total_rows)
            .saturating_sub(u64::from(hit.row))
            .saturating_sub(1);
        let skip = u32::try_from(depth.saturating_sub(below as u64)).unwrap_or(u32::MAX);
        let count =
            u16::try_from(lines.min(usize::from(MAX_HISTORY_ROWS))).unwrap_or(MAX_HISTORY_ROWS);
        self.history.req = self.history.req.wrapping_add(1);
        let req = self.history.req;
        let request = HistoryRequest {
            req,
            source,
            skip,
            count,
        };
        self.search.hist_req = Some(req);
        self.search.hist_target = Some(SearchTarget {
            row: hit.row,
            column: hit.column,
            cols: hit.cols,
        });
        if self.send(&request).is_err() {
            self.unlink();
        }
    }

    /// 스크롤백 이웃 행 답을 고정 보기로 둔다. 우리 요청이 아니면 `false`(호출자가 다른 용도로 쓴다).
    fn search_hist_rows(&mut self, rows: &HistoryRows) -> bool {
        if self.search.hist_req != Some(rows.req) {
            return false;
        }
        self.search.hist_req = None;
        let Some(target) = self.search.hist_target.take() else {
            return false;
        };
        self.search.highlight = None;
        if rows.rows.is_empty() {
            return true;
        }
        // 답 끝(아래에서 `skip`행 위)이 출처 끝에서 몇 번째인지를 세어 일치 행의 깊이를 잰다.
        let depth = rows
            .total
            .checked_sub(rows.skip)
            .and_then(|end| end.checked_sub(1))
            .and_then(|newest| newest.checked_sub(target.row))
            .and_then(|d| usize::try_from(d).ok())
            .and_then(|d| d.checked_add(1));
        let lines = usize::from(self.view.screen.lines.max(1));
        let offset = depth.map_or(rows.rows.len(), |depth| {
            rows.rows.len().min(depth.saturating_add(lines / 2))
        });
        let req = self.history.req;
        let prior = std::mem::take(&mut self.history.prior);
        let frozen_screen = self.history.frozen_screen.take().or_else(|| {
            (offset > 0 && self.view.screen.lines > 0)
                .then(|| HistoryScreen::from_screen(&self.view.screen))
        });
        self.history = History::fixed(rows.rows.clone());
        self.history.req = req;
        self.history.prior = prior;
        self.history.frozen_screen = frozen_screen;
        self.history.offset = offset;
        self.search.scrolled = true;
        if let Some(depth) = depth
            && depth >= 1
            && depth <= offset
        {
            self.search.highlight = Some(crate::terminal::Highlight {
                line: u16::try_from(offset - depth).unwrap_or(u16::MAX),
                column: target.column,
                cols: target.cols,
            });
        }
        true
    }

    /// 검색이 둔 스크롤백 고정 보기를 걷고 라이브 히스토리로 되돌린다. 걷었으면 `true`.
    fn forget_search_view(&mut self) -> bool {
        if !self.search.scrolled {
            return false;
        }
        self.search.scrolled = false;
        let req = self.history.req;
        let prior = std::mem::take(&mut self.history.prior);
        self.history = History::default();
        self.history.req = req;
        self.history.prior = prior;
        true
    }

    /// `FEAT_SEARCH` 협상 여부. `false`면 [`Pane::search`]가 요청을 보내지 않는다.
    pub fn set_searchable(&mut self, supported: bool) {
        self.search.supported = supported;
    }

    pub fn is_searchable(&self) -> bool {
        self.search.supported
    }

    /// 데몬에 검색 요청(`SearchRequest`)을 보낸다. 같은 검색어로 다시 부르면 직전 결과의 커서를 `after`에 실어
    /// 다음/이전 결과로 넘어간다.
    pub fn search(&mut self, query: &str, direction: krill_proto::search::Direction) -> bool {
        self.search_with_options(
            query,
            direction,
            krill_proto::search::Options {
                case_sensitive: true,
                regex: false,
            },
        )
    }

    pub fn search_options_supported(&self) -> bool {
        self.features & krill_proto::search::FEAT_SEARCH_OPTIONS != 0
    }

    pub fn search_with_options(
        &mut self,
        query: &str,
        direction: krill_proto::search::Direction,
        options: krill_proto::search::Options,
    ) -> bool {
        self.search.top_request = None;
        let options = if self.search_options_supported() {
            options
        } else {
            krill_proto::search::Options {
                case_sensitive: true,
                regex: false,
            }
        };
        if query.is_empty() || query.len() > krill_proto::search::MAX_QUERY {
            self.clear_search();
            return false;
        }
        if self.search.query != query || self.search.options != options {
            self.search.clear_matches();
        }
        if !self.search.supported || self.is_cold() || self.out.is_none() {
            return false;
        }
        let after = self.search.cursor;
        self.search.options = options;
        query.clone_into(&mut self.search.query);
        self.search.req = self.search.req.wrapping_add(1);
        let req = self.search.req;
        self.search.pending = Some(req);
        let msg = krill_proto::search::SearchRequest {
            req,
            query: self.search.query.clone(),
            direction,
            after,
        };
        let result = if self.search_options_supported() {
            self.send(&krill_proto::search::SearchOptionsRequest {
                request: msg,
                options,
            })
        } else {
            self.send(&msg)
        };
        if result.is_err() {
            self.unlink();
            return false;
        }
        true
    }

    /// 검색 하이라이트·일치 범위·스크롤백 고정 보기를 지운다. 손으로 스크롤한 위치는 유지한다.
    pub fn clear_search(&mut self) {
        let had_mark = self.search.highlight.is_some() || !self.search.highlights.is_empty();
        let had_fetch = self.search.hist_req.is_some() || self.search.hist_target.is_some();
        let view_dropped = self.forget_search_view();
        self.search.clear();
        if had_mark || had_fetch || view_dropped {
            self.refresh();
        }
    }

    pub fn highlight(&self) -> Option<crate::terminal::Highlight> {
        self.search.highlight
    }

    /// 보이는 화면의 검색 일치 범위 전부(OWE-868).
    pub fn highlights(&self) -> &[crate::terminal::Highlight] {
        &self.search.highlights
    }

    pub fn search_result(&self) -> Option<&krill_proto::search::SearchResult> {
        self.search.result.as_ref()
    }

    fn collect_cold_prior(&mut self) -> Vec<Vec<Cell>> {
        const MAX_PRIOR_ROWS: usize = 1_000;
        let is_blank_row = |row: &[Cell]| row.iter().all(|c| c.ch == ' ' || c.ch == '\0');
        let screen_rows = &self.view.screen.rows;
        let non_blank_len = screen_rows
            .iter()
            .rposition(|r| !is_blank_row(r))
            .map_or(0, |idx| idx + 1);
        let mut prior = Vec::new();
        for row in screen_rows.iter().take(non_blank_len).rev() {
            if prior.len() >= MAX_PRIOR_ROWS {
                break;
            }
            prior.push(row.clone());
        }
        for row in self.history.rows.drain(..) {
            if prior.len() >= MAX_PRIOR_ROWS {
                break;
            }
            prior.push(row);
        }
        for row in self.history.prior.drain(..) {
            if prior.len() >= MAX_PRIOR_ROWS {
                break;
            }
            prior.push(row);
        }
        prior
    }
}

/// 받는 단계: 핫 스크롤백 → 콜드 페이지(최신부터) → 끝.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hot { got: u32 },
    Cold { page: u32, got: u32, newest: bool },
    Done,
}

/// 위로 스크롤한 동안의 히스토리(앱 쪽 지연 히스토리, MK-023 결정 4).
// ponytail: 스크롤 중에 새 출력이 오면 받아 둔 행이 krilld 쪽에서 밀려 위치가 어긋난다(바닥에 갔다 오면 새로 받는다).
// 받은 행은 바닥으로 돌아올 때까지 다 든다(핫 1,000행 + 본 콜드 페이지). 콜드를 깊이 보는 일이 잦으면 창 밖 페이지를 버린다.
#[derive(Debug, Clone)]
pub struct History {
    stable: Option<stable_history::Cache>,
    frozen_screen: Option<HistoryScreen>,
    /// 화면 바닥 위로 올린 행 수(0 = 라이브). 받은 행보다 클 수 있다(받는 중).
    offset: usize,
    /// 받은 행, 화면 바로 위부터 위로.
    rows: Vec<Vec<Cell>>,
    /// 콜드 세션을 재개해 새 세션으로 이어 붙었을 때 보존한 이전 화면·스크롤백(최신 행부터, OWE-842).
    prior: Vec<Vec<Cell>>,
    /// `rows` 중 앞쪽 핫 행 수.
    hot: usize,
    phase: Phase,
    /// 받는 중인 콜드 페이지(아래부터).
    page: Vec<Vec<Cell>>,
    req: u32,
    pending: Option<u32>,
    /// 콜드 화면의 스크롤백: 받은 행이 전부라 바닥으로 와도 버리지 않는다.
    fixed: bool,
}

impl Default for History {
    fn default() -> Self {
        Self {
            offset: 0,
            stable: None,
            frozen_screen: None,
            rows: Vec::new(),
            prior: Vec::new(),
            hot: 0,
            phase: Phase::Hot { got: 0 },
            page: Vec::new(),
            req: 0,
            pending: None,
            fixed: false,
        }
    }
}

impl History {
    /// 바닥으로: 받은 행을 버린다(재개된 콜드 히스토리 `prior`는 유지). 늦게 오는 답은 요청 번호가 달라 버려진다.
    fn reset(&mut self) {
        if self.fixed {
            self.offset = 0;
            self.frozen_screen = None;
            if let Some(cache) = self.stable.as_mut() {
                cache.reset_shown();
            }
            return;
        }
        let prior = std::mem::take(&mut self.prior);
        *self = Self {
            req: self.req,
            prior,
            ..Self::default()
        };
    }

    /// 스크롤백 지우기(⌘K, OWE-873b): 고정(콜드·닫힘) 행과 재개 `prior`까지 모두 비우고 바닥으로 돌아간다.
    fn clear_scrollback(&mut self) {
        let fixed = self.fixed;
        *self = Self {
            req: self.req,
            phase: if fixed {
                Phase::Done
            } else {
                Phase::Hot { got: 0 }
            },
            fixed,
            ..Self::default()
        };
    }

    /// 다른 라이브 세션으로 전환할 때 이전 히스토리를 모두 지운다.
    fn clear_all(&mut self) {
        *self = Self {
            req: self.req,
            ..Self::default()
        };
    }

    /// 재개 전 콜드 화면·스크롤백(`prior`, 최신 행부터)을 품은 라이브 히스토리(OWE-842).
    fn with_prior(prior: Vec<Vec<Cell>>) -> Self {
        Self {
            prior,
            ..Self::default()
        }
    }

    /// 다 받은 스크롤백(오래된 행부터).
    fn fixed(rows: Vec<Vec<Cell>>) -> Self {
        let rows: Vec<_> = rows.into_iter().rev().collect();
        Self {
            hot: rows.len(),
            rows,
            phase: Phase::Done,
            fixed: true,
            ..Self::default()
        }
    }

    fn total_len(&self) -> usize {
        if let Some(cache) = &self.stable {
            return cache.total();
        }
        self.rows.len().saturating_add(self.prior.len())
    }

    /// 지금 보이는 히스토리 행 수.
    fn visible(&self) -> usize {
        if let Some(cache) = &self.stable {
            return cache.visible();
        }
        self.offset.min(self.total_len())
    }

    fn scroll(&mut self, lines: isize) {
        if let Some(cache) = &self.stable {
            if !self.fixed
                && (cache.is_stopped() || cache.complete_total() == Some(0))
                && cache.visible() == 0
            {
                self.reset();
                if lines <= 0 {
                    return;
                }
            } else {
                let base = if cache.is_stopped() {
                    self.offset.min(cache.visible())
                } else if let Some(total) = cache.complete_total() {
                    self.offset.min(total)
                } else {
                    self.offset
                };
                let next = base.saturating_add_signed(lines);
                self.offset = if cache.is_stopped() && lines > 0 && !cache.can_compose_at(next) {
                    cache.visible()
                } else if let Some(total) = cache.complete_total() {
                    next.min(total)
                } else if cache.is_pending() && lines > 0 && lines < isize::MAX {
                    next.min(cache.visible().saturating_add(128).max(self.offset))
                } else {
                    next
                };
                if self.offset == 0 {
                    self.reset();
                }
                return;
            }
        }
        let base = if self.phase == Phase::Done {
            self.offset.min(self.total_len())
        } else {
            self.offset
        };
        let next = base.saturating_add_signed(lines);
        // 다 받았으면 더 올라가지 않는다. 받는 중이면 원하는 만큼 누적하고, 행이 오면 그만큼 보인다.
        let cap = if self.phase == Phase::Done {
            self.total_len()
        } else {
            next
        };
        self.offset = next.min(cap);
        if self.offset == 0 {
            self.reset();
        }
    }

    fn scroll_to(&mut self, target_offset: usize, screen_lines: usize, retain_at_bottom: bool) {
        if let Some(cache) = &mut self.stable {
            let total = cache.complete_total().unwrap_or_else(|| cache.total());
            let clamped = target_offset.min(total);
            if clamped == 0 && !retain_at_bottom {
                self.reset();
            } else if cache.is_stopped()
                && clamped > 0
                && !cache.can_compose_with(clamped, screen_lines)
            {
                self.offset = cache.visible();
            } else {
                self.offset = clamped;
                cache.show(clamped, screen_lines);
            }
            return;
        }
        let clamped = target_offset.min(self.total_len());
        self.offset = clamped;
        if clamped == 0 && !retain_at_bottom {
            self.reset();
        }
    }

    /// 화면 `lines`행 위까지 채우는 데 더 필요한 요청. 기다리는 답이 있거나 다 받았으면 `None`.
    fn next_request(&mut self, lines: usize) -> Option<HistoryRequest> {
        if self.offset == 0
            || self.pending.is_some()
            || self.rows.len() >= self.offset.saturating_add(lines)
        {
            return None;
        }
        let (source, skip) = match self.phase {
            Phase::Hot { got } => (Source::Hot, got),
            Phase::Cold { page, got, .. } => (Source::Cold { page }, got),
            Phase::Done => return None,
        };
        // While locating the newest-page overlap, a tiny viewport request would
        // repeatedly decode the same page. Keep full bounded chunks until found.
        let count = if self.hot != 0 && matches!(self.phase, Phase::Cold { newest: true, .. }) {
            MAX_HISTORY_ROWS
        } else {
            u16::try_from(
                self.offset
                    .saturating_add(lines)
                    .saturating_sub(self.rows.len())
                    .min(usize::from(MAX_HISTORY_ROWS)),
            )
            .unwrap_or(MAX_HISTORY_ROWS)
            .max(1)
        };
        self.req = self.req.wrapping_add(1);
        self.pending = Some(self.req);
        Some(HistoryRequest {
            req: self.req,
            source,
            skip,
            count,
        })
    }

    fn rows(&mut self, r: HistoryRows) {
        if self.pending != Some(r.req) {
            return;
        }
        self.pending = None;
        let n = u32::try_from(r.rows.len()).unwrap_or(u32::MAX);
        let first_cold = |pages: u32| match pages.checked_sub(1) {
            Some(page) => Phase::Cold {
                page,
                got: 0,
                newest: true,
            },
            None => Phase::Done,
        };
        match self.phase {
            Phase::Hot { got } => {
                self.rows.extend(r.rows.into_iter().rev());
                self.hot = self.rows.len();
                let got = got.saturating_add(n);
                self.phase = if n == 0 || got >= r.total {
                    first_cold(r.pages)
                } else {
                    Phase::Hot { got }
                };
            }
            Phase::Cold { page, got, newest } => {
                let got = got.saturating_add(n);
                let mut waiting_overlap = newest && self.hot != 0;
                if waiting_overlap {
                    self.page.extend(r.rows.into_iter().rev());
                    let start =
                        after_overlap(&self.page, self.rows.get(..self.hot).unwrap_or_default());
                    // The first matching suffix is identical to the old whole-page rule.
                    // Once found, publish immediately and continue at the exact source skip.
                    if start != 0 || n == 0 || got >= r.total {
                        let page_rows = std::mem::take(&mut self.page);
                        self.rows.extend(page_rows.into_iter().skip(start));
                        waiting_overlap = false;
                    }
                } else {
                    self.rows.extend(r.rows.into_iter().rev());
                }
                if n != 0 && got < r.total {
                    self.phase = Phase::Cold {
                        page,
                        got,
                        newest: waiting_overlap,
                    };
                } else {
                    self.phase = match page.checked_sub(1) {
                        Some(page) => Phase::Cold {
                            page,
                            got: 0,
                            newest: false,
                        },
                        None => Phase::Done,
                    };
                }
            }
            Phase::Done => {}
        }
    }

    /// 받아 둔 히스토리 행(화면 바로 위가 0번).
    fn row(&self, idx: usize) -> Option<&Vec<Cell>> {
        self.stable
            .as_ref()
            .and_then(|cache| cache.row(idx))
            .or_else(|| self.rows.get(idx))
            .or_else(|| self.prior.get(idx.saturating_sub(self.rows.len())))
    }

    /// 화면 위에 보이는 히스토리 행을 붙인 화면. 스크롤하지 않았으면 그대로.
    fn compose(&self, screen: &Screen) -> Screen {
        let off = self.visible();
        if off == 0 {
            return screen.clone();
        }
        let bottom_rows = self
            .frozen_screen
            .as_ref()
            .map_or(&screen.rows, |frozen| &frozen.rows);
        let bottom_links = self
            .frozen_screen
            .as_ref()
            .map_or(&screen.links, |frozen| &frozen.links);
        // 보이는 줄 l은 화면 맨 위에서 l - off번째 줄이다. 음수면 히스토리(화면 바로 위가 0번)에서 off - l - 1번째.
        let pick = |l: usize| {
            if let Some(v) = l.checked_sub(off) {
                let row = bottom_rows.get(v).cloned().unwrap_or_default();
                let links = bottom_links
                    .get(v)
                    .map(|row_links| {
                        row_links
                            .iter()
                            .filter(|link| {
                                link.column
                                    .checked_add(link.cols)
                                    .is_some_and(|end| end <= screen.cols)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                (row, links)
            } else {
                (
                    self.row(off - l - 1).cloned().unwrap_or_default(),
                    Vec::new(),
                )
            }
        };
        // Build only displayed rows, rather than cloning the live grid then replacing it.
        let (rows, links) = (0..screen.rows.len()).map(pick).unzip();
        let mut cursor = screen.cursor;
        cursor.visible = false;
        Screen {
            cols: screen.cols,
            lines: screen.lines,
            rows,
            links,
            cursor,
            title: screen.title.clone(),
            bells: screen.bells,
            cursor_style: screen.cursor_style,
            cursor_explicit: screen.cursor_explicit,
        }
    }
}

/// 가장 최신 콜드 페이지(아래부터 `page`)에서 핫 스크롤백(아래부터 `hot`)보다 오래된 행이 시작하는 자리. 그 페이지는
/// 지금 기록 중인 세그먼트라 아래쪽이 핫·화면과 겹친다. 핫 맨 위 행들(최대 [`OVERLAP_ROWS`])이 이어서 맞는 첫 자리 바로
/// 위부터 남긴다. 못 찾으면 페이지 전체(겹친 행이 두 번 보일 수 있다).
// ponytail: 행 값 비교라 krilld 재기동·리사이즈로 폭이 달라진 행은 못 맞춘다. 정확하게 하려면 행마다 원본 seq를 싣는다.
fn after_overlap(page: &[Vec<Cell>], hot: &[Vec<Cell>]) -> usize {
    let Some(top) = hot.len().checked_sub(1) else {
        return 0;
    };
    let window = hot.len().min(OVERLAP_ROWS);
    (0..page.len())
        .find(|&j| (0..window.min(j + 1)).all(|m| page.get(j - m) == hot.get(top - m)))
        .map_or(0, |j| j + 1)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(test)]
mod upgrade_gate_tests;

#[cfg(test)]
mod search_history_tests {
    use super::*;

    #[test]
    fn search_and_top_fixed_views_preserve_history_req_and_prior_rows() {
        let mut pane = Pane::<Vec<u8>>::default();
        pane.view.screen.lines = 4;
        let prior_row = vec![Cell {
            ch: 'p',
            ..Cell::default()
        }];
        pane.history.prior = vec![prior_row.clone()];
        pane.history.req = 42;
        pane.search.hist_req = Some(42);
        pane.search.hist_target = Some(SearchTarget {
            row: 0,
            column: 0,
            cols: 1,
        });

        let hit_row = vec![Cell {
            ch: 'h',
            ..Cell::default()
        }];
        assert!(pane.search_hist_rows(&HistoryRows {
            req: 42,
            total: 1,
            skip: 0,
            rows: vec![hit_row.clone()],
            pages: 0,
        }));
        assert_eq!(pane.history.req, 42);
        assert_eq!(pane.history.prior, vec![prior_row.clone()]);

        assert!(pane.forget_search_view());
        assert_eq!(pane.history.req, 42);
        assert_eq!(pane.history.prior, vec![prior_row.clone()]);

        pane.search.top_request = Some(TopRequest {
            req: 43,
            source: Source::Hot,
            total: Some(1),
        });
        pane.history.req = 43;
        assert!(pane.top_rows(&HistoryRows {
            req: 43,
            total: 1,
            skip: 0,
            rows: vec![hit_row],
            pages: 0,
        }));
        assert_eq!(pane.history.req, 43);
        assert_eq!(pane.history.prior, vec![prior_row.clone()]);

        assert!(pane.forget_search_view());
        assert_eq!(pane.history.req, 43);
        assert_eq!(pane.history.prior, vec![prior_row]);
    }
}
