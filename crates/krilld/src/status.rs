//! 에이전트 상태 저장소(MK-039, ARCHITECTURE §6). hook 이벤트([`krill_proto::hook`])와 세션 종료를 세션마다 6상태
//! ([`AgentState`]) + 출처 + 신뢰도로 정규화해 들고 있다. 질의는 [`krill_proto::control::Request::States`].
//!
//! - **정규화**: Claude·Codex 계열 hook의 `hook_event_name`([`normalize`]). 모르는 이벤트는 상태를 바꾸지 않는다.
//!   다른 에이전트의 이벤트 이름은 hook 설치(MK-048)와 같이 붙인다.
//! - **중복 제거**: 같은 이벤트가 소켓과 spool 양쪽으로 올 수 있다(ACK가 늦은 경우). 세션마다 마지막으로 반영한
//!   최신 시각의 [`EventId`]들과 근거 시각을 두고, 같은 이벤트이거나 그보다 오래된 이벤트는 버린다(늦게 수거한 spool 이벤트가 새
//!   상태를 되돌리지 않는다).
//! - **지속**: 바뀔 때마다 `<상태 디렉터리>/`[`FILE_NAME`]에 통째로 쓴다(임시 파일 + rename, fsync 없음). krilld가
//!   재기동해도 상태와 중복 제거 기준이 이어진다. 앱은 상태를 갖지 않으므로 앱 재시작은 영향이 없다.
//! - **spool 수거**([`take_spool`]): krilld가 없을 때 `krill hook`이 쌓은 이벤트. 기동 때와 [`SPOOL_POLL`]마다.
//!
//! # 파일 형식
//!
//! `[u8 버전 = 1][postcard Vec<(SessionId, Record)>]`. 읽지 못하면(다른 버전·손상) 빈 저장소로 시작한다(상태가
//! unknown이 될 뿐 세션에는 영향 없음). 필드는 끝에만 붙이고 버전을 올린다.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krill_proto::SessionId;
use krill_proto::control::{AgentState, AgentStatus, Confidence, Source};
use krill_proto::hook::{self, EventId, HookEvent};
use serde::{Deserialize, Serialize};

use crate::registry::persistence::StateWriter;
use crate::session::lock;

pub mod detect;
mod monitor;
#[cfg(any(windows, test))]
pub(crate) mod process_tree;
pub(crate) mod startup;
mod subagents;
pub(crate) use monitor::monitor;

/// 상태 디렉터리 안 파일 이름.
pub const FILE_NAME: &str = "agent-state";
const VERSION: u8 = 1;
/// spool을 다시 확인하는 간격. 소켓 전달이 늦어(ACK 시간 초과) spool로 간 이벤트가 이만큼 안에 반영된다.
pub const SPOOL_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    status: AgentStatus,
    /// 최신 시각에 반영한 hook 이벤트들. 같은 시각의 서로 다른 PID도 각각 한 번만 반영한다.
    last: Vec<EventId>,
    /// 마지막으로 반영한 근거의 시각(UNIX 나노초). 이보다 오래된 hook 이벤트는 버린다.
    last_ns: u64,
}

impl Record {
    fn set(&mut self, state: AgentState, source: Source, ns: u64) {
        if self.status.state != state
            || self.status.source.is_none()
            || (source == Source::Hook && state == AgentState::Done)
        {
            self.status.state = state;
            self.status.since_unix_ns = ns;
        }
        self.status.source = Some(source);
        // hook(L1)과 프로세스 종료(L2)는 둘 다 확정 근거다(T4 §3.1.4). 제목·화면(MK-049)은 낮춰 넣는다.
        self.status.confidence = Confidence::High;
        self.last_ns = self.last_ns.max(ns);
    }
}

/// Memory-only per-session diagnostic trace exposed by `krill agent explain`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExplainMeta {
    pub last_hook_event: Option<String>,
    pub last_hook_unix_ns: u64,
    pub osc_status: Option<crate::term::OscStatus>,
    pub osc_active: bool,
}

/// krilld 전체에 하나.
#[derive(Debug)]
pub struct Statuses {
    path: Option<PathBuf>,
    writer: Option<StateWriter>,
    commit: Mutex<()>,
    map: Mutex<BTreeMap<SessionId, Record>>,
    /// 서브에이전트 목록. 저장하지 않는다(krilld 재기동이면 빈 목록).
    subagents: Mutex<BTreeMap<SessionId, subagents::Roster>>,
    /// 마지막 턴이 프로바이더 오류(예: Antigravity `Stop` + `terminationReason: "ERROR"`)로 끝났을 때의 오류 문구.
    /// 저장하지 않는다(`agent-state` v1 형식 유지).
    turn_errors: Mutex<BTreeMap<SessionId, String>>,
    /// Memory-only explain metadata (last hook event name, OSC 7501 status).
    explain_meta: Mutex<BTreeMap<SessionId, ExplainMeta>>,
}

const STATUS_SAVE_TIMEOUT: Duration = Duration::from_secs(5);

impl Statuses {
    /// `path`의 저장본을 읽는다. 없거나 읽지 못하면 빈 저장소. `None`이면 메모리에만 둔다.
    pub fn open(path: Option<PathBuf>) -> Self {
        let map = path
            .as_deref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| decode(&b))
            .unwrap_or_default();
        let writer = path
            .as_ref()
            .and_then(|p| StateWriter::new("agent-state", p.clone()).ok());
        Self {
            path,
            writer,
            commit: Mutex::new(()),
            map: Mutex::new(map),
            subagents: Mutex::default(),
            turn_errors: Mutex::default(),
            explain_meta: Mutex::default(),
        }
    }

    /// 데몬 종료 시 대기 중인 상태 저장을 제한 시간 내에 비우고 기록 스레드를 정리한다.
    pub(crate) fn shutdown(&self, timeout: Duration) {
        if let Some(writer) = &self.writer {
            writer.shutdown(timeout);
        }
    }

    /// 세션의 지금 상태. 근거가 없으면 [`AgentStatus::UNKNOWN`].
    pub fn get(&self, session: SessionId) -> AgentStatus {
        let mut status = lock(&self.map)
            .get(&session)
            .map_or(AgentStatus::UNKNOWN, |r| r.status.clone());
        if let Some(r) = lock(&self.subagents).get(&session) {
            status.subagents = r.list();
        }
        if status.state == AgentState::Done {
            status.turn_error = lock(&self.turn_errors).get(&session).cloned();
        }
        status
    }

    #[cfg(all(test, unix))]
    pub fn set_state_for_test(&self, session: SessionId, state: AgentState) {
        let mut map = lock(&self.map);
        let r = map.entry(session).or_insert_with(|| Record {
            status: AgentStatus::UNKNOWN,
            last: Vec::new(),
            last_ns: 0,
        });
        r.set(state, Source::Hook, r.last_ns.saturating_add(1));
    }

    /// 서브에이전트 목록에 hook 하나를 반영한다. `from_parent`는 부모 세션 자신의 이벤트인지다. 바뀌었으면 참.
    pub fn subagent_hook(&self, session: SessionId, e: &HookEvent, from_parent: bool) -> bool {
        let mut map = lock(&self.subagents);
        let r = map.entry(session).or_default();
        let changed = r.observe(&e.payload, e.id.unix_ns, from_parent);
        if r.is_empty() {
            map.remove(&session);
        }
        changed
    }

    /// hook 이벤트들을 저장한 뒤 반영한다. 저장 실패면 메모리·중복 제거 기준도 그대로 두어 재시도할 수 있다.
    pub fn hook(&self, events: &[(SessionId, &HookEvent)]) -> io::Result<usize> {
        let _commit = lock(&self.commit);
        let mut next = lock(&self.map).clone();
        let mut n = 0;
        let mut error_updates: Vec<(SessionId, Option<String>)> = Vec::new();
        let mut hook_meta_updates: Vec<(SessionId, Option<String>, u64)> = Vec::new();
        for &(session, e) in events {
            let state = if let Some(state) = normalize(&e.payload) {
                state
            } else if next
                .get(&session)
                .is_some_and(|r| r.status.state == AgentState::Waiting)
                && subagent_clears_waiting(&e.payload)
            {
                AgentState::Working
            } else {
                continue;
            };
            let r = next.entry(session).or_insert_with(|| Record {
                status: AgentStatus::UNKNOWN,
                last: Vec::new(),
                last_ns: 0,
            });
            if r.last.contains(&e.id) || e.id.unix_ns < r.last_ns {
                continue;
            }
            if e.id.unix_ns > r.last_ns {
                r.last.clear();
            }
            r.set(state, Source::Hook, e.id.unix_ns);
            r.status.agent.clone_from(&e.agent);
            r.last.push(e.id);
            let event_name = serde_json::from_slice::<Fields>(&e.payload)
                .ok()
                .and_then(|f| f.hook_event_name);
            hook_meta_updates.push((session, event_name, e.id.unix_ns));
            if state == AgentState::Done && is_agy_stop_failed(&e.payload) {
                let msg =
                    agy_stop_error_message(&e.payload).unwrap_or_else(|| "Turn failed".to_owned());
                let clean = krill_proto::screen::sanitize_title_max(
                    &msg,
                    krill_proto::control::MAX_TITLE_TEXT,
                );
                let final_msg = if clean.trim().is_empty() {
                    "Turn failed".to_owned()
                } else {
                    clean
                };
                error_updates.push((session, Some(final_msg)));
            } else {
                error_updates.push((session, None));
            }
            n += 1;
        }
        if n > 0 {
            self.save_strict(&next)?;
            *lock(&self.map) = next;
            let mut errors = lock(&self.turn_errors);
            for (session, err) in error_updates {
                match err {
                    Some(msg) => {
                        errors.insert(session, msg);
                    }
                    None => {
                        errors.remove(&session);
                    }
                }
            }
            let mut meta = lock(&self.explain_meta);
            for (session, event_name, unix_ns) in hook_meta_updates {
                let entry = meta.entry(session).or_default();
                entry.last_hook_event = event_name;
                entry.last_hook_unix_ns = unix_ns;
                entry.osc_active = false;
            }
        }
        Ok(n)
    }

    /// Snapshot memory-only explain metadata for `session`.
    pub(crate) fn explain_meta(&self, session: SessionId) -> ExplainMeta {
        lock(&self.explain_meta)
            .get(&session)
            .cloned()
            .unwrap_or_default()
    }

    /// Apply a live OSC 7501 program status signal additively.
    /// Never overrides `Source::Process` or `Source::Hook` so hook-backed agents are unaffected.
    pub(crate) fn apply_osc_status(
        &self,
        session: SessionId,
        next: Option<crate::term::OscStatus>,
        ns: u64,
    ) -> bool {
        let _commit = lock(&self.commit);
        let was_active = {
            let mut meta = lock(&self.explain_meta);
            let entry = meta.entry(session).or_default();
            entry.osc_status.clone_from(&next);
            entry.osc_active
        };
        if let Some(osc) = next {
            let snapshot = {
                let mut map = lock(&self.map);
                if let Some(r) = map.get(&session)
                    && matches!(r.status.source, Some(Source::Process | Source::Hook))
                {
                    return false;
                }
                let r = map.entry(session).or_insert_with(|| Record {
                    status: AgentStatus::UNKNOWN,
                    last: Vec::new(),
                    last_ns: 0,
                });
                let hook_ns = r.last_ns;
                r.set(osc.state, Source::Title, ns);
                r.last_ns = hook_ns;
                r.status.confidence = Confidence::High;
                self.path.is_some().then(|| map.clone())
            };
            if osc.state == AgentState::Done {
                let mut errors = lock(&self.turn_errors);
                match osc.detail {
                    Some(msg) => {
                        errors.insert(session, msg);
                    }
                    None => {
                        errors.remove(&session);
                    }
                }
            } else {
                lock(&self.turn_errors).remove(&session);
            }
            lock(&self.explain_meta)
                .entry(session)
                .or_default()
                .osc_active = true;
            if let Some(ref map) = snapshot {
                self.save_best_effort(map);
            }
            true
        } else {
            lock(&self.explain_meta)
                .entry(session)
                .or_default()
                .osc_active = false;
            if !was_active {
                return false;
            }
            let snapshot = {
                let mut map = lock(&self.map);
                if let Some(r) = map.get_mut(&session)
                    && r.status.source == Some(Source::Title)
                {
                    r.status.state = AgentState::Unknown;
                    r.status.source = None;
                    r.status.confidence = Confidence::Low;
                    r.status.since_unix_ns = ns;
                    Some(self.path.is_some().then(|| map.clone()))
                } else {
                    None
                }
            };
            if let Some(maybe_map) = snapshot {
                lock(&self.turn_errors).remove(&session);
                if let Some(ref map) = maybe_map {
                    self.save_best_effort(map);
                }
                return true;
            }
            false
        }
    }

    /// 세션 루트 프로세스가 끝났다(holder `Exited`). 그 전에 시작한 hook 이벤트는 더는 상태를 바꾸지 않는다.
    pub fn exited(&self, session: SessionId) {
        lock(&self.subagents).remove(&session);
        lock(&self.turn_errors).remove(&session);
        if let Some(meta) = lock(&self.explain_meta).get_mut(&session) {
            meta.osc_active = false;
        }
        let _commit = lock(&self.commit);
        let mut map = lock(&self.map).clone();
        let r = map.entry(session).or_insert_with(|| Record {
            status: AgentStatus::UNKNOWN,
            last: Vec::new(),
            last_ns: 0,
        });
        r.set(AgentState::Exited, Source::Process, now_ns());
        *lock(&self.map) = map.clone();
        self.save_best_effort(&map);
    }

    /// 제목·화면의 보조 근거. hook이 이기며, 대화상자 소실 또는 `Esc` 인터럽트·정적 빈 컴포저로
    /// 확인한 해제(`dismissed_since`)만 예외다.
    /// 보조 근거 시각으로 hook 중복 제거 시각을 밀지 않는다(늦게 전달된 새 hook도 반영한다).
    ///
    /// Returns `true` when this update transitions a session from `Working` to `Done` (`DAEMON-7`)
    /// so hookless bot runtimes (`opencode`, `pi`, `grok`, `omp`, unhooked `agy`/`cursor`/`codex`)
    /// finalize their active turn cleanly.
    pub fn inferred(&self, session: SessionId, evidence: detect::Evidence, ns: u64) -> bool {
        let _commit = lock(&self.commit);
        if lock(&self.explain_meta)
            .get(&session)
            .is_some_and(|m| m.osc_active)
            && !matches!(evidence.state, AgentState::Waiting | AgentState::Blocked)
        {
            return false;
        }
        let prev_state = {
            let map = lock(&self.map);
            if let Some(r) = map.get(&session) {
                if r.status.source == Some(Source::Process)
                    || (r.status.source == Some(Source::Hook)
                        && !(matches!(
                            r.status.state,
                            AgentState::Waiting | AgentState::Blocked | AgentState::Working
                        ) && evidence.dismissed_since == Some(r.status.since_unix_ns))
                        && !(!matches!(r.status.state, AgentState::Waiting | AgentState::Blocked)
                            && evidence.source == Source::Screen
                            && matches!(evidence.state, AgentState::Waiting | AgentState::Blocked)))
                {
                    return false;
                }
                if r.status.state == evidence.state
                    && r.status.source == Some(evidence.source)
                    && r.status.confidence == evidence.confidence
                {
                    return false;
                }
                Some(r.status.state)
            } else {
                None
            }
        };
        let mut map = lock(&self.map).clone();
        let r = map.entry(session).or_insert_with(|| Record {
            status: AgentStatus::UNKNOWN,
            last: Vec::new(),
            last_ns: 0,
        });
        let hook_ns = r.last_ns;
        r.set(evidence.state, evidence.source, ns);
        r.last_ns = hook_ns;
        r.status.confidence = evidence.confidence;
        *lock(&self.map) = map.clone();
        self.save_best_effort(&map);
        prev_state == Some(AgentState::Working) && evidence.state == AgentState::Done
    }

    /// 새 전경 에이전트가 확인되면 이전 에이전트의 종료 표식을 지운다. 셸 작업에는 호출하지 않는다.
    pub(crate) fn started(&self, session: SessionId) {
        let _commit = lock(&self.commit);
        let mut map = lock(&self.map).clone();
        if let Some(r) = map.get_mut(&session)
            && r.status.source == Some(Source::Process)
            && r.status.state == AgentState::Exited
        {
            r.status.state = AgentState::Unknown;
            r.status.source = None;
            r.status.confidence = Confidence::Low;
            r.status.since_unix_ns = now_ns();
            *lock(&self.map) = map.clone();
            self.save_best_effort(&map);
        }
    }

    /// 지운 세션의 상태를 버린다.
    pub fn remove(&self, session: SessionId) {
        lock(&self.subagents).remove(&session);
        lock(&self.turn_errors).remove(&session);
        lock(&self.explain_meta).remove(&session);
        let _commit = lock(&self.commit);
        let mut map = lock(&self.map).clone();
        if map.remove(&session).is_some() {
            *lock(&self.map) = map.clone();
            self.save_best_effort(&map);
        }
    }

    /// `live`에 없는 세션의 상태를 버린다(krilld 기동 때: 그사이 사라진 세션).
    pub fn retain(&self, live: &[SessionId]) {
        lock(&self.turn_errors).retain(|id, _| live.contains(id));
        lock(&self.explain_meta).retain(|id, _| live.contains(id));
        let _commit = lock(&self.commit);
        let mut map = lock(&self.map).clone();
        let before = map.len();
        map.retain(|id, _| live.contains(id));
        if map.len() != before {
            *lock(&self.map) = map.clone();
            self.save_best_effort(&map);
        }
    }

    /// 엄격 저장(hook용): 디스크 쓰기 실패 시 정직한 오류를 돌려주고 미반영 스냅샷 재시도를 취소해
    /// 호출자(spool)가 재시도할 수 있게 하면서도 백그라운드 writer 스레드는 살려 둔다.
    fn save_strict(&self, map: &BTreeMap<SessionId, Record>) -> io::Result<()> {
        if let Some(writer) = &self.writer {
            let bytes = encode(map)?;
            let version = writer.save(bytes);
            if let Err(err) = writer.flush_saved(Some(version), STATUS_SAVE_TIMEOUT) {
                writer.discard_if_current(version);
                return Err(err);
            }
            return Ok(());
        }
        if let Some(p) = &self.path {
            krill_proto::os::write_atomic_0600(p, &encode(map)?)?;
        }
        Ok(())
    }

    /// 복원력 저장(`exited`/`inferred`/`started`/`remove`/`retain`용): 디스크가 가득 차도
    /// 세션을 막지 않고 백그라운드 writer가 공간이 돌아오면 자동으로 최신 스냅샷을 기록한다.
    fn save_best_effort(&self, map: &BTreeMap<SessionId, Record>) {
        if let Some(writer) = &self.writer {
            if let Ok(bytes) = encode(map) {
                writer.save(bytes);
                writer.flush_observed(Duration::from_millis(200)).ok();
            }
            return;
        }
        if let Some(p) = &self.path
            && let Ok(bytes) = encode(map)
        {
            krill_proto::os::write_atomic_0600(p, &bytes).ok();
        }
    }
}

fn encode(map: &BTreeMap<SessionId, Record>) -> io::Result<Vec<u8>> {
    let rows: Vec<(SessionId, &Record)> = map.iter().map(|(&id, r)| (id, r)).collect();
    let mut out = vec![VERSION];
    out.extend(postcard::to_stdvec(&rows).map_err(io::Error::other)?);
    Ok(out)
}

fn decode(b: &[u8]) -> Option<BTreeMap<SessionId, Record>> {
    let (&VERSION, rest) = b.split_first()? else {
        return None;
    };
    let rows: Vec<(SessionId, Record)> = postcard::from_bytes(rest).ok()?;
    Some(rows.into_iter().collect())
}

pub(crate) fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Antigravity 등 중첩 `toolCall` 객체에서 도구 이름을 읽는 보조 필드.
#[derive(Deserialize)]
struct ToolCallFields {
    #[serde(alias = "toolName", alias = "tool_name")]
    name: Option<String>,
}

/// hook payload(JSON)에서 읽는 필드. 나머지는 무시한다.
#[derive(Deserialize)]
struct Fields {
    #[serde(alias = "hookEventName", alias = "event")]
    hook_event_name: Option<String>,
    #[serde(alias = "toolName", alias = "name")]
    tool_name: Option<String>,
    #[serde(alias = "toolCall")]
    tool_call: Option<ToolCallFields>,
    #[serde(alias = "notificationType")]
    notification_type: Option<String>,
    #[serde(alias = "agentId", alias = "subagent_id", alias = "subagentId")]
    agent_id: Option<String>,
    #[serde(alias = "parentSessionId")]
    parent_session_id: Option<String>,
    #[serde(alias = "teammateId")]
    teammate_id: Option<String>,
    #[serde(default, alias = "isSubagent")]
    is_subagent: bool,
    #[serde(alias = "fullyIdle")]
    fully_idle: Option<bool>,
    #[serde(alias = "terminationReason")]
    termination_reason: Option<String>,
    error: Option<String>,
    #[serde(alias = "lastAssistantMessage")]
    last_assistant_message: Option<String>,
}

/// Claude·Codex·Cursor·OpenCode·Antigravity hook payload 하나를 상태로. 상태를 바꾸지 않는 이벤트(서브에이전트·압축 등)와
/// JSON이 아닌 payload는 `None`. 이벤트 이름이 에이전트끼리 겹쳐도 뜻이 같아 에이전트별로 나누지 않는다.
///
/// | 이벤트 | 상태 |
/// |---|---|
/// | `SessionStart`, Cursor `sessionStart` | done(프롬프트에서 대기, 턴 완료 여부는 wait 기준점으로 구분) |
/// | `Stop`, `StopFailure`, `Interrupt`, Cursor `stop` | done(프롬프트에서 대기) |
/// | `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, Antigravity `PreInvocation`·`PostInvocation`, Cursor `beforeSubmitPrompt`·`afterShellExecution`·`afterMCPExecution` | working |
/// | `PermissionRequest`, 질문 도구(`AskUserQuestion`·`ExitPlanMode`·`request_user_input`·`ask_question`·`ask_permission`·`question`)의 `PreToolUse`/`BeforeTool` | waiting |
/// | `Notification`의 `permission_prompt`·`elicitation_dialog` | waiting(`idle_prompt`는 Stop 약 60초 뒤라 무시) |
/// | `SessionEnd`, Cursor `sessionEnd` | exited |
pub fn normalize(payload: &[u8]) -> Option<AgentState> {
    let f: Fields = serde_json::from_slice(payload).ok()?;
    let is_subagent = f.is_subagent
        || f.agent_id.as_deref().is_some_and(|s| !s.is_empty())
        || f.parent_session_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        || f.teammate_id.as_deref().is_some_and(|s| !s.is_empty());
    let tool = f
        .tool_name
        .as_deref()
        .or_else(|| f.tool_call.as_ref()?.name.as_deref());
    let asks = tool.is_some_and(asks_user);
    let state = match f.hook_event_name.as_deref()? {
        "Stop" if f.fully_idle == Some(false) => return None,
        "SessionStart" | "sessionStart" | "Stop" | "StopFailure" | "Interrupt" | "AfterAgent"
        | "stop" => AgentState::Done,
        "PreToolUse" | "BeforeTool" if asks => AgentState::Waiting,
        "UserPromptSubmit"
        | "PreToolUse"
        | "PostToolUse"
        | "PostToolUseFailure"
        | "ElicitationResult"
        | "BeforeAgent"
        | "BeforeTool"
        | "AfterTool"
        | "PreInvocation"
        | "PostInvocation"
        | "beforeSubmitPrompt"
        | "afterShellExecution"
        | "afterMCPExecution" => AgentState::Working,
        "PermissionRequest" | "Elicitation" | "AskUserQuestion" => AgentState::Waiting,
        "Notification"
            if matches!(
                f.notification_type.as_deref(),
                Some("permission_prompt" | "elicitation_dialog" | "ToolPermission")
            ) =>
        {
            AgentState::Waiting
        }
        "SessionEnd" | "sessionEnd" => AgentState::Exited,
        _ => return None,
    };
    if is_subagent {
        return (state == AgentState::Waiting).then_some(AgentState::Waiting);
    }
    Some(state)
}

/// 부모 세션이 한 턴을 끝내고 프롬프트로 돌아왔음을 뜻하는 hook인가.
/// 기동(`SessionStart`), 중간 단계(`PostInvocation`), 한도·인터럽트(`StopFailure`·`Interrupt`), 서브에이전트는 제외한다.
pub(crate) fn is_turn_stop(payload: &[u8]) -> bool {
    let Ok(f) = serde_json::from_slice::<Fields>(payload) else {
        return false;
    };
    let is_subagent = f.is_subagent
        || f.agent_id.as_deref().is_some_and(|s| !s.is_empty())
        || f.parent_session_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        || f.teammate_id.as_deref().is_some_and(|s| !s.is_empty());
    if is_subagent {
        return false;
    }
    match f.hook_event_name.as_deref() {
        Some("Stop") => f.fully_idle != Some(false),
        Some("AfterAgent" | "stop") => true,
        _ => false,
    }
}

/// Returns true when an Antigravity `Stop` hook still has work in flight (`fullyIdle: false`).
#[must_use]
pub fn is_agy_stop_still_busy(payload: &[u8]) -> bool {
    serde_json::from_slice::<Fields>(payload).is_ok_and(|f| f.fully_idle == Some(false))
}

/// Returns true when an idle Antigravity `Stop` hook ended on a provider error such as quota
/// exhaustion (`terminationReason: "ERROR"`, Orca `b342cee0` / `#46999`).
/// Non-idle stops (`fullyIdle: false`) stay working and return `false`.
#[must_use]
pub fn is_agy_stop_failed(payload: &[u8]) -> bool {
    let Ok(f) = serde_json::from_slice::<Fields>(payload) else {
        return false;
    };
    let is_stop = matches!(f.hook_event_name.as_deref(), Some("Stop" | "stop"));
    if !is_stop || f.fully_idle == Some(false) {
        return false;
    }
    f.termination_reason
        .as_deref()
        .is_some_and(|r| r.trim().eq_ignore_ascii_case("error"))
}

/// Extracts the error text for a failed Antigravity `Stop` turn (Orca `b342cee0` / `#46999`):
/// prefers `error` over `last_assistant_message`, skipping transcript reads.
#[must_use]
pub fn agy_stop_error_message(payload: &[u8]) -> Option<String> {
    if !is_agy_stop_failed(payload) {
        return None;
    }
    let f = serde_json::from_slice::<Fields>(payload).ok()?;
    f.error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            f.last_assistant_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(ToOwned::to_owned)
}

/// 서브에이전트가 띄운 권한·질문(`Waiting`)이 끝났음을 뜻하는 서브에이전트 후속 이벤트인가(Orca `claude-roster-state` 준용).
fn subagent_clears_waiting(payload: &[u8]) -> bool {
    let Ok(f) = serde_json::from_slice::<Fields>(payload) else {
        return false;
    };
    let is_subagent = f.is_subagent
        || f.agent_id.as_deref().is_some_and(|s| !s.is_empty())
        || f.parent_session_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        || f.teammate_id.as_deref().is_some_and(|s| !s.is_empty());
    let Some(event) = f.hook_event_name.as_deref() else {
        return false;
    };
    if matches!(event, "SubagentStop" | "TeammateIdle") {
        return true;
    }
    if !is_subagent {
        return false;
    }
    let tool = f
        .tool_name
        .as_deref()
        .or_else(|| f.tool_call.as_ref().and_then(|t| t.name.as_deref()));
    let asks = tool.is_some_and(asks_user);
    match event {
        "PostToolUse" | "PostToolUseFailure" | "AfterTool" | "ElicitationResult" => true,
        "PreToolUse" | "BeforeTool" => !asks,
        _ => false,
    }
}

/// 사람에게 묻는 도구(Claude `AskUserQuestion`·`ExitPlanMode`, Codex `request_user_input`, Antigravity `ask_question`·`ask_permission`, `OpenCode` `question`). 대소문자·구분자 무시.
fn asks_user(tool: &str) -> bool {
    let n: String = tool
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        n.as_str(),
        "askuserquestion"
            | "exitplanmode"
            | "requestuserinput"
            | "askquestion"
            | "askpermission"
            | "question"
    )
}

/// Claude `StopFailure` 한도 도달 감지(OWE-710). 정규화는 [`krill_proto::agent::claude`]에 둔다.
/// 상태 판정([`normalize`]: 한도여도 `Done`)과 분리돼, 세션·계정의 한도 도달 표시에 쓴다.
pub fn stop_failure_rate_limited(payload: &[u8]) -> bool {
    krill_proto::agent::claude::is_rate_limit(payload)
}

/// agy 한도 도달 감지(OWE-901). `Stop`·`PostInvocation`의 `error: "rate_limit"` 완전 일치만 본다.
/// Claude `StopFailure`와 같은 상수를 공유해 오탐을 막는다. 그 밖의 문구(쿼터·429 등)는 다루지 않는다.
pub fn agy_rate_limited(payload: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct AgyFields {
        #[serde(alias = "hookEventName", alias = "event")]
        hook_event_name: Option<String>,
        error: Option<String>,
    }
    let Ok(fields): Result<AgyFields, _> = serde_json::from_slice(payload) else {
        return false;
    };
    matches!(
        fields.hook_event_name.as_deref(),
        Some("Stop" | "PostInvocation")
    ) && fields.error.as_deref() == Some(krill_proto::agent::claude::STOP_FAILURE_RATE_LIMIT)
}

/// spool을 수거한다: flock 아래에서 다 읽고, 이벤트를 시각 순으로 `apply`에 넘긴 뒤 비운다. 반영(저장)한 다음에
/// 비우므로 그 사이 krilld가 죽으면 다음 기동이 다시 읽고 중복 제거가 거른다. 파일이 없거나 비었으면 아무것도 안
/// 한다.
///
/// 락은 `apply` 동안 쥔다(이벤트 몇 개의 세션 판정 + 저장 한 번). `krill hook`은 락을 수 ms 기다린다
/// ([`hook::append_spool`]).
///
/// # Errors
/// 열기·락·읽기·반영·비우기 실패. 저장 실패면 spool을 보존해 다음 수거가 다시 읽는다.
pub fn take_spool(
    path: &Path,
    apply: impl FnOnce(Vec<HookEvent>) -> io::Result<()>,
) -> io::Result<()> {
    let mut f = match OpenOptions::new().read(true).write(true).open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    if f.metadata()?.len() == 0 {
        return Ok(());
    }
    let spool_lock = hook::spool_lock(path, &f)?;
    spool_lock.lock()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let mut events = hook::read_spool(&buf);
    events.sort_by_key(|e| e.id.unix_ns);
    apply(events)?;
    f.set_len(0)
}

/// OWE-872: 루트 셸(`root`)과 전경 프로세스 그룹(`fg`)을 비교해, 루트 셸이 아닌 전경 프로세스가
/// 돌고 있으면 그 이름을 돌려준다. 루트 셸 자신이거나 끝난 세션·이름 불명이면 `None`.
pub(crate) fn foreground_process(
    root: u32,
    fg: Option<u32>,
    exited: bool,
    resolve: impl FnOnce(u32) -> Option<String>,
) -> Option<String> {
    if exited {
        return None;
    }
    let pid = fg.filter(|&pid| pid != 0 && pid != root)?;
    resolve(pid)
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && name.len() <= krill_proto::control::MAX_AGENT_TEXT)
}

/// 전경 그룹이 루트(셸 복귀 래퍼)이면 그 그룹의 유일한 자식(에이전트)을 전경으로 본다([`crate::sys::wrapped_child`]).
pub(crate) fn effective_foreground(root: u32, fg: Option<u32>) -> Option<u32> {
    #[cfg(unix)]
    if fg == Some(root) {
        return crate::sys::wrapped_child(root).or(fg);
    }
    #[cfg(not(unix))]
    let _ = root;
    fg
}

/// Revision counter bumped when a Windows background console foreground probe finishes with new data.
pub(crate) fn foreground_swr_revision() -> u64 {
    #[cfg(windows)]
    {
        crate::sys::foreground_swr_revision()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Unix reports the terminal foreground group. Windows instead identifies an unambiguous
/// native agent in this session's process tree, without treating generic runtimes as agents.
pub(crate) fn session_foreground(root: u32, fg: Option<u32>, exited: bool) -> Option<String> {
    if exited {
        return None;
    }
    let fg = effective_foreground(root, fg);
    #[cfg(windows)]
    let fg = fg.or_else(|| crate::sys::session_agent_process(root));
    foreground_process(root, fg, false, |pid| crate::sys::process_name(pid).ok())
}

/// Non-blocking stale-while-revalidate variant of [`session_foreground`] for mobile snapshots and RPCs.
pub(crate) fn session_foreground_swr(root: u32, fg: Option<u32>, exited: bool) -> Option<String> {
    if exited {
        return None;
    }
    let fg = effective_foreground(root, fg);
    #[cfg(windows)]
    let fg = fg.or_else(|| crate::sys::session_agent_process_swr(root));
    foreground_process(root, fg, false, |pid| crate::sys::process_name(pid).ok())
}

#[cfg(test)]
mod tests;
