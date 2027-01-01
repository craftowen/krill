//! holder의 SIGCHLD/Exited는 루트 종료를 맡는다. krilld는 자식이 아닌 전경 pgid 리더를
//! `tcgetpgrp` + `NOTE_EXIT`로 확인한다. pgid 변화(작업 중지·백그라운드 이동)만으로 종료라고 하지 않는다.
//! PTY 읽기 스레드는 건드리지 않고, 데몬 전체 감시 스레드 하나가 그룹과 조용해진 화면을 확인한다.

use std::collections::BTreeMap;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use krill_proto::SessionId;
use krill_proto::agent::rules::ScreenRules;
use krill_proto::control::{AgentState, AgentStatus};

use super::detect::{Detector, Evidence};
use crate::registry::Registry;
use crate::sys::ExitWatch;

const POLL: Duration = Duration::from_millis(100);
const IDLE_POLL: Duration = Duration::from_millis(500);
const PROCESS_POLL: Duration = Duration::from_secs(1);

/// `reg.screen_rules()`를 틱당 한 번만 비교해 같은 규칙이면 같은 `Arc`를 모든 세션에 공유한다.
/// 세션별 규칙 확인은 `Arc::ptr_eq` 포인터 비교 한 번으로 끝난다(MK-091 교체 즉시 반영).
struct RulesCache {
    shared: Arc<ScreenRules>,
    checked_at: Option<Instant>,
}

impl Default for RulesCache {
    fn default() -> Self {
        Self {
            shared: Arc::new(ScreenRules::default()),
            checked_at: None,
        }
    }
}

impl RulesCache {
    fn current(&mut self, fetched: ScreenRules) -> Arc<ScreenRules> {
        if self.shared.as_ref() != &fetched {
            self.shared = Arc::new(fetched);
        }
        Arc::clone(&self.shared)
    }

    fn current_if_due(
        &mut self,
        now: Instant,
        fetch: impl FnOnce() -> ScreenRules,
    ) -> Arc<ScreenRules> {
        if self
            .checked_at
            .is_some_and(|at| now.saturating_duration_since(at) < PROCESS_POLL)
        {
            return Arc::clone(&self.shared);
        }
        self.checked_at = Some(now);
        self.current(fetch())
    }
}

/// Cached foreground-process probe so idle sessions don't invoke `wrapped_child` / `start_us` /
/// `process_args` at 10 Hz (`POLL`).
struct ForegroundProbe {
    raw: Option<u32>,
    resolved: Option<u32>,
    start_us: Option<u64>,
    rev: u64,
    checked_at: Instant,
}

#[derive(Default)]
struct Tracked {
    detector: Detector,
    /// pid 재사용을 구분하는 시작 시각. 이전 그룹의 늦은 종료는 새 그룹을 종료시키지 않는다.
    process: Option<(u32, u64)>,
    process_checked: Option<Instant>,
    /// Name lookups may be reused only after start identity is revalidated each tick.
    name: Option<(u32, u64, Instant, String)>,
    /// 마지막으로 문자열화한 화면(revision·제목·평문). revision이 그대로면 다시 문자열화하지 않고
    /// 이 캐시로 감지한다(OWE-586: 유휴 20세션 문자열화 비용 제거).
    evidence: Option<(u64, String, String)>,
    /// `(revision, canonical_agent, idle_composer)` 캐시. `Waiting | Blocked | Working`을 벗어나면 비운다.
    idle_composer: Option<(u64, String, bool)>,
    fg_probe: Option<ForegroundProbe>,
    /// Last `(rev, checked_at)` when `process_args(root)` checked wrapped-shell exit.
    #[cfg(unix)]
    wrapper_checked: Option<(u64, Instant)>,
    /// [`Registry::wrapped`] 결과. 세션 수명 동안 바뀌지 않아 한 번만 읽는다.
    #[cfg(unix)]
    launched: Option<bool>,
    /// Last applied OSC 7501 status sequence from [`Tap::osc_status`].
    osc_status_seq: u64,
    /// Last persisted OSC 7577 resume argv sequence from [`Tap::osc_resume_argv`].
    osc_resume_seq: u64,
    #[cfg(test)]
    idle_composer_evals: usize,
}

fn resolve_foreground_probe(
    cache: &mut Option<ForegroundProbe>,
    raw: Option<u32>,
    rev: u64,
    has_evidence: bool,
    now: Instant,
    probe: impl FnOnce() -> (Option<u32>, Option<u64>),
) -> (Option<u32>, Option<u64>) {
    if !has_evidence
        && let Some(cached) = cache.as_ref()
        && cached.raw == raw
        && cached.rev == rev
        && now.saturating_duration_since(cached.checked_at) < PROCESS_POLL
    {
        return (cached.resolved, cached.start_us);
    }
    let (resolved, start_us) = probe();
    *cache = Some(ForegroundProbe {
        raw,
        resolved,
        start_us,
        rev,
        checked_at: now,
    });
    (resolved, start_us)
}

#[cfg(unix)]
fn should_probe_wrapper_args(cache: &mut Option<(u64, Instant)>, rev: u64, now: Instant) -> bool {
    if let Some((c_rev, at)) = *cache
        && c_rev == rev
        && now.saturating_duration_since(at) < PROCESS_POLL
    {
        return false;
    }
    *cache = Some((rev, now));
    true
}

fn resolve_idle_composer(
    cache: &mut Option<(u64, String, bool)>,
    rev: u64,
    status: &AgentStatus,
    check: impl FnOnce(&str) -> bool,
) -> bool {
    let needs_composer = matches!(
        status.state,
        AgentState::Waiting | AgentState::Blocked | AgentState::Working
    );
    if !needs_composer {
        *cache = None;
        return false;
    }
    let canonical = krill_proto::agent::canonical_id(&status.agent);
    if let Some((cached_rev, cached_agent, cached_val)) = cache.as_ref()
        && *cached_rev == rev
        && cached_agent == canonical
    {
        return *cached_val;
    }
    let value = check(&status.agent);
    *cache = Some((rev, canonical.to_owned(), value));
    value
}

fn is_missing_process(error: &io::Error, is_windows: bool) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || error.raw_os_error() == Some(libc::ESRCH)
        || (is_windows && error.raw_os_error() == Some(87))
}

impl Tracked {
    /// Kernel notifications are an optimization. Keep checking the original identity,
    /// including when the agent moved to the background or the watch could not be installed.
    fn ended(
        &mut self,
        exits: &[u32],
        now: Instant,
        start_us: impl FnOnce(u32) -> io::Result<u64>,
    ) -> bool {
        let Some((pid, start)) = self.process else {
            return false;
        };
        let notified = exits.contains(&pid);
        if !notified
            && self
                .process_checked
                .is_some_and(|at| now.saturating_duration_since(at) < PROCESS_POLL)
        {
            return false;
        }
        self.process_checked = Some(now);
        let ended = match start_us(pid) {
            Ok(current) => current != start || notified,
            Err(e) => notified || is_missing_process(&e, cfg!(windows)),
        };
        if ended {
            self.process = None;
        }
        ended
    }
    fn observe_session_with_evidence(
        &mut self,
        tap: &crate::session::Tap,
        fresh_evidence: Option<(String, String, u64)>,
        rules: &Arc<ScreenRules>,
        status: &AgentStatus,
        now: Instant,
    ) -> Option<Evidence> {
        self.detector.set_rules_shared(Arc::clone(rules));
        if let Some((title, screen, rev)) = fresh_evidence {
            self.evidence = Some((rev, title, screen));
        }
        let (rev, title, screen) = self.evidence.as_ref()?;
        let rev = *rev;
        #[cfg(test)]
        let evals = &mut self.idle_composer_evals;
        let idle_composer = resolve_idle_composer(&mut self.idle_composer, rev, status, |agent| {
            #[cfg(test)]
            {
                *evals += 1;
            }
            tap.is_idle_composer(agent)
        });
        self.detector
            .observe_with_composer(title, screen, rev, status, now, idle_composer)
    }

    #[cfg(all(test, unix))]
    fn observe_session(
        &mut self,
        tap: &crate::session::Tap,
        rules: &Arc<ScreenRules>,
        status: &AgentStatus,
        now: Instant,
    ) -> Option<Evidence> {
        let fresh = tap.evidence_since(self.evidence.as_ref().map(|e| e.0));
        self.observe_session_with_evidence(tap, fresh, rules, status, now)
    }
}

pub(crate) fn monitor(reg: &Registry) {
    // 기동 검사가 panic해도 감시 없이 돌지 않게 `None`(감시 없음)으로 떨어진다(K-06).
    let watch = panic::catch_unwind(ExitWatch::new)
        .ok()
        .and_then(std::result::Result::ok);
    let mut tracked: BTreeMap<SessionId, Tracked> = BTreeMap::new();
    let mut rules_cache = RulesCache::default();
    loop {
        // 한 바퀴의 panic이 감시 전체를 영구 정지시키지 않는다. 죽으면 GC(디스크 상한)·상태
        // 감지·동면·Exited 처리가 로그 한 줄 외에는 조용히 멈춘다(K-06).
        let Ok(active) = panic::catch_unwind(AssertUnwindSafe(|| {
            tick(reg, watch.as_ref(), &mut tracked, &mut rules_cache)
        })) else {
            tracing::warn!("agent-status tick panicked; continuing after backoff");
            thread::sleep(POLL * 10);
            continue;
        };
        thread::sleep(if active { POLL } else { IDLE_POLL });
    }
}

/// 감시 한 바퀴(GC·종료 감지·상태 추론·동면). 활성 세션이 있으면 `true`를 돌려준다.
/// panic하면 호출자(`monitor`)가 잡고 다음 바퀴에 계속한다.
fn tick(
    reg: &Registry,
    watch: Option<&ExitWatch>,
    tracked: &mut BTreeMap<SessionId, Tracked>,
    rules_cache: &mut RulesCache,
) -> bool {
    let now = Instant::now();
    reg.gc_due(now, SystemTime::now());
    reg.retry_held_orchestration_mail();
    let exits = watch.and_then(|w| w.drain().ok()).unwrap_or_default();
    for (&id, t) in &mut *tracked {
        if t.ended(&exits, now, crate::sys::start_us) {
            reg.agent_exited(id);
        }
    }
    let mut sessions = Vec::new();
    reg.each(|id, root, exited, s| {
        if exited.is_none() && !s.is_closed() {
            sessions.push((id, root, s.tap()));
        }
    });
    tracked.retain(|id, _| sessions.iter().any(|(live, _, _)| id == live));
    if sessions.is_empty() {
        return !tracked.is_empty();
    }
    // 서명 규칙 파일이 교체되면 다음 1Hz 폴링부터 새 규칙을 쓴다(재시작 없음, MK-091).
    let rules = rules_cache.current_if_due(now, || reg.screen_rules());
    for (id, root, tap) in sessions {
        let t = tracked.entry(id).or_default();
        let snap = tap.monitor_snapshot(
            t.osc_status_seq,
            t.osc_resume_seq,
            t.evidence.as_ref().map(|e| e.0),
        );
        if let Some((osc_seq, osc_status)) = snap.osc_status {
            t.osc_status_seq = osc_seq;
            let osc_working = osc_status
                .as_ref()
                .is_some_and(|o| o.state == krill_proto::control::AgentState::Working);
            if reg.with_status(id, |s| s.apply_osc_status(id, osc_status, super::now_ns()))
                == Some(true)
                && osc_working
            {
                reg.agent_control().clear_rate_limited(id);
            }
        }
        if let Some((resume_seq, osc_resume)) = snap.osc_resume {
            t.osc_resume_seq = resume_seq;
            reg.remember_osc_resume_argv(id, osc_resume);
        }
        let Some(status) = reg.with_status(id, |s| s.get(id)) else {
            continue;
        };
        let now = Instant::now();
        let evidence = t.observe_session_with_evidence(&tap, snap.evidence, &rules, &status, now);
        let Some(rev) = t.evidence.as_ref().map(|e| e.0) else {
            continue;
        };
        let raw = tap.foreground();
        let (foreground, mut identity) =
            resolve_foreground_probe(&mut t.fg_probe, raw, rev, evidence.is_some(), now, || {
                let foreground = super::effective_foreground(root, raw);
                #[cfg(windows)]
                let foreground = foreground.or_else(|| crate::sys::session_agent_process(root));
                let identity = foreground.and_then(|pid| crate::sys::start_us(pid).ok());
                (foreground, identity)
            });
        if let Some(pid) = foreground {
            // `raw == Some(root)`에서 `effective_foreground`가 `wrapped_child(root)`로 돌려준 자식은
            // 래퍼 로그인 셸의 rc 자식(`$(brew shellenv)`)이거나 직접 실행된 에이전트(예: `pi`)가
            // 같은 프로세스 그룹에 띄운 단명 자식(`fd` 다운로드, 훅, 도구)일 수 있다. 그 종료를
            // 세션 전체 에이전트 종료로 오판하지 않는다.
            let same_root_group_child = raw == Some(root) && pid != root;
            let name = if let Some((cached_pid, cached_start, at, name)) = &t.name
                && *cached_pid == pid
                && identity == Some(*cached_start)
                && now.saturating_duration_since(*at) < PROCESS_POLL
            {
                name.clone()
            } else {
                let name = crate::sys::process_name(pid).unwrap_or_default();
                if crate::sys::start_us(pid).ok() != identity {
                    identity = None;
                }
                t.name = identity.map(|start| (pid, start, now, name.clone()));
                name
            };
            let name = name.to_ascii_lowercase();
            let agent = !same_root_group_child
                && (krill_proto::agent::is_known_agent_process(&name)
                    || (pid != root
                        && (matches!(name.as_str(), "node" | "bun" | "python" | "python3")
                            && !status.agent.is_empty()
                            || evidence.is_some_and(|e| {
                                e.source == krill_proto::control::Source::Title
                            }) && status.source
                                != Some(krill_proto::control::Source::Process))));
            if agent
                && let Some(start) = identity
                && t.process != Some((pid, start))
            {
                // Retain identity even if kernel watching is unavailable; polling still
                // detects exit. A foreground-group change alone does not end an agent.
                t.process = Some((pid, start));
                t.process_checked = None;
                reg.with_status(id, |s| s.started(id));
                // 먼저 등록해 직후 종료도 놓치지 않는다.
                if let Some(w) = watch {
                    match w.add(pid) {
                        Err(e)
                            if e.raw_os_error() == Some(libc::ESRCH)
                                || cfg!(windows) && e.raw_os_error() == Some(87) =>
                        {
                            t.process = None;
                            reg.agent_exited(id);
                        }
                        Ok(()) | Err(_) => {}
                    }
                }
            }
        }
        // 셸 복귀 래퍼가 로그인 셸로 바뀌었으면(인자에서 `mk-agent`가 사라짐) 에이전트가 끝났다.
        // 래퍼 그룹 안의 에이전트는 자식 종료가 아니라 이 전환이나 루트 종료로만 끝난다.
        #[cfg(unix)]
        if raw == Some(root)
            && foreground == raw
            && !(status.state == krill_proto::control::AgentState::Exited
                && status.source == Some(krill_proto::control::Source::Process))
            && *t.launched.get_or_insert_with(|| reg.wrapped(id))
            && should_probe_wrapper_args(&mut t.wrapper_checked, rev, now)
            && crate::sys::process_args(root)
                .is_ok_and(|args| !args.iter().any(|a| a == crate::agent::WRAPPER_ARG0))
        {
            reg.agent_exited(id);
        }
        if let Some(e) = evidence {
            let inferred_working = e.state == krill_proto::control::AgentState::Working;
            let inferred_source = e.source;
            let finished = reg.with_status(id, |s| s.inferred(id, e, super::now_ns()));
            if inferred_working
                && finished.is_some()
                && reg
                    .with_status(id, |s| {
                        let st = s.get(id);
                        st.state == krill_proto::control::AgentState::Working
                            && st.source == Some(inferred_source)
                    })
                    .unwrap_or(false)
            {
                reg.agent_control().clear_rate_limited(id);
            }
            if finished == Some(true) {
                reg.on_inferred_turn_done(id);
            }
        }
    }
    true
}

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod tests;
