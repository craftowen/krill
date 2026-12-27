//! MK-049의 순수 보조 감지 규칙. 화면은 원본 바이트가 아니라 엔진이 만든 현재 가시 화면이다.
//! 제목 글리프는 MK-006 Claude 2.1.299·Codex 녹화본에 근거한다. 모르는 제목은 추측하지 않는다.
//!
//! 문구·글리프 지식은 [`ScreenRules`]에 있고 서명 규칙 파일(MK-091)로 교체할 수 있다.
//! 기본값은 내장 규칙이다.

use std::sync::Arc;
use std::time::{Duration, Instant};

use krill_proto::agent::rules::{MenuHit, ScreenRules, has_pending_question};
use krill_proto::control::{AgentState, AgentStatus, Confidence, Source};

/// 일반 메뉴는 화면 갱신이, 비동기 질문은 질문 표시가 이 시간 동안 안정된 뒤 판정한다.
pub const QUIET: Duration = Duration::from_millis(300);

/// 대화상자를 한 번도 못 본 Claude hook waiting을 떠도는 hook으로 보는 유예. 실제 대화상자는 이 안에 그려진다.
pub const STRAY_WAITING: Duration = Duration::from_secs(5);

/// hook `Working` 상태에서 스피너·진행 표시 없이 빈 컴포저로 정지해 있으면 누락된 `Stop` 훅으로 보는 유예.
pub const STRAY_WORKING: Duration = Duration::from_secs(3);

/// `agy`는 스웜 워커·서브에이전트·긴 도구 대기 중에도 컴포저가 잠시 조용해지므로 3초 유예에서
/// `Working <-> Done` 진동이 생기지 않게 긴 유예를 둔다. `Esc` 취소는 [`ScreenEval::agy_interrupted`]로
/// 즉시(`QUIET`) 복구하고, 정상 종료는 `Stop`(`fullyIdle: true`) 훅이 바로 `Done`을 반영한다.
pub const AGY_STRAY_WORKING: Duration = Duration::from_secs(15);

/// 제목·화면으로 얻은 상태. 프로세스 종료와 hook은 별도 경로다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence {
    pub state: AgentState,
    pub source: Source,
    pub confidence: Confidence,
    /// 같은 hook 상태 동안 화면 복귀(대화상자 소실 또는 `Esc` 중단·빈 컴포저 복귀)를 확인했다.
    pub(crate) dismissed_since: Option<u64>,
}

/// UI가 출처·신뢰도와 함께 표시할 배지. hook·확정 종료에는 붙이지 않는다.
pub fn badge(status: &AgentStatus) -> Option<&'static str> {
    status.badge()
}

/// `(revision, title, rules)`가 같을 때 재사용하는 화면·제목 판정 결과.
/// 시간 조건(`QUIET`, `STRAY_WAITING`, `STRAY_WORKING`)과 `AgentStatus` 분기는 캐시하지 않고 매 틱 평가한다.
#[derive(Debug, Clone, Copy)]
struct ScreenEval {
    menu: Option<AgentState>,
    title_state: Option<AgentState>,
    flags: u8,
}

impl ScreenEval {
    const PENDING_QUESTION: u8 = 1 << 0;
    const IS_PROMPT: u8 = 1 << 1;
    const ACTIVE_WORK: u8 = 1 << 2;
    const AGY_INTERRUPTED: u8 = 1 << 3;

    const fn pending_question(self) -> bool {
        self.flags & Self::PENDING_QUESTION != 0
    }

    const fn is_prompt(self) -> bool {
        self.flags & Self::IS_PROMPT != 0
    }

    const fn active_work(self) -> bool {
        self.flags & Self::ACTIVE_WORK != 0
    }

    const fn agy_interrupted(self) -> bool {
        self.flags & Self::AGY_INTERRUPTED != 0
    }
}

#[derive(Debug, Clone)]
struct ScreenEvalCache {
    revision: u64,
    title: String,
    eval: ScreenEval,
}

#[cfg(test)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EvalCounts {
    pub(crate) screen_evals: usize,
    pub(crate) pending_question: usize,
    pub(crate) auth_login: usize,
    pub(crate) menu_hit: usize,
    pub(crate) title_state: usize,
    pub(crate) is_prompt: usize,
    pub(crate) active_work: usize,
    pub(crate) agy_interrupted: usize,
    pub(crate) rules_swaps: usize,
}

/// 세션별 화면 이력. 저장하지 않는다: 재기동 직후에는 waiting 해제를 위해 대화상자를 다시 봐야 한다.
#[derive(Debug)]
pub struct Detector {
    revision: Option<u64>,
    changed: Option<Instant>,
    /// 비동기 질문은 스피너·작업 출력과 함께 갱신되므로 화면 전체의 quiet와 따로 잰다.
    pending_question_since: Option<Instant>,
    /// Codex의 일반 제목은 idle 때 글리프가 없다. 스피너를 실제 본 세션에서만 Done으로 해석한다.
    spinning_title: Option<String>,
    dialog_waiting_since: Option<u64>,
    /// 대화상자 없이 관찰 중인 hook waiting(`since_unix_ns`)과 처음 본 시각.
    stray_waiting: Option<(u64, Instant)>,
    /// hook `Working` 중 스피너·출력 변화 없이 빈 컴포저가 유지된 `(since_unix_ns, revision, first_seen)`.
    idle_working: Option<(u64, u64, Instant)>,
    rules: Arc<ScreenRules>,
    screen_cache: Option<ScreenEvalCache>,
    #[cfg(test)]
    eval_counts: EvalCounts,
    #[cfg(test)]
    bypass_cache: bool,
}

impl Default for Detector {
    fn default() -> Self {
        Self::with_rules(ScreenRules::default())
    }
}

impl Detector {
    /// 서명 규칙(MK-091)으로 화면 지식을 교체한다. 앱 업데이트 없이 바뀐다.
    pub fn with_rules(rules: ScreenRules) -> Self {
        Self {
            revision: None,
            changed: None,
            pending_question_since: None,
            spinning_title: None,
            dialog_waiting_since: None,
            stray_waiting: None,
            idle_working: None,
            rules: Arc::new(rules),
            screen_cache: None,
            #[cfg(test)]
            eval_counts: EvalCounts::default(),
            #[cfg(test)]
            bypass_cache: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn uncached_with_rules(rules: ScreenRules) -> Self {
        let mut detector = Self::with_rules(rules);
        detector.bypass_cache = true;
        detector
    }

    #[cfg(test)]
    pub(crate) fn eval_counts(&self) -> EvalCounts {
        self.eval_counts
    }

    #[cfg(test)]
    pub(crate) fn reset_eval_counts(&mut self) {
        self.eval_counts = EvalCounts::default();
    }

    /// 현재 쓰는 화면 규칙.
    pub fn rules(&self) -> &ScreenRules {
        &self.rules
    }

    /// 화면 규칙을 바꾼다. 서명 파일이 교체되면 감시 루프가 호출한다.
    pub fn set_rules(&mut self, rules: ScreenRules) {
        if self.rules.as_ref() == &rules {
            return;
        }
        self.rules = Arc::new(rules);
        self.screen_cache = None;
        #[cfg(test)]
        {
            self.eval_counts.rules_swaps += 1;
        }
    }

    /// 공유된 규칙 `Arc`로 교체한다. 포인터가 같으면 깊은 비교·복제·캐시 무효화를 건너뛴다.
    pub(crate) fn set_rules_shared(&mut self, rules: Arc<ScreenRules>) {
        if Arc::ptr_eq(&self.rules, &rules) {
            return;
        }
        self.rules = rules;
        self.screen_cache = None;
        #[cfg(test)]
        {
            self.eval_counts.rules_swaps += 1;
        }
    }
}

impl Detector {
    pub fn observe(
        &mut self,
        title: &str,
        screen: &str,
        revision: u64,
        status: &AgentStatus,
        now: Instant,
    ) -> Option<Evidence> {
        self.observe_with_composer(title, screen, revision, status, now, false)
    }

    pub fn observe_with_composer(
        &mut self,
        title: &str,
        screen: &str,
        revision: u64,
        status: &AgentStatus,
        now: Instant,
        idle_composer: bool,
    ) -> Option<Evidence> {
        if self.revision != Some(revision) {
            self.revision = Some(revision);
            self.changed = Some(now);
        }
        let quiet = self
            .changed
            .is_some_and(|at| now.saturating_duration_since(at) >= QUIET);
        let eval = self.cached_or_eval_screen(title, screen, revision);
        let question_quiet = if eval.pending_question() {
            now.saturating_duration_since(*self.pending_question_since.get_or_insert(now)) >= QUIET
        } else {
            self.pending_question_since = None;
            false
        };
        let menu = eval.menu;
        let title_state = eval.title_state;
        let at_prompt = idle_composer || eval.is_prompt();
        if matches!(status.state, AgentState::Waiting | AgentState::Blocked)
            && matches!(status.source, Some(Source::Hook | Source::Screen))
        {
            if menu.is_some() {
                self.dialog_waiting_since = Some(status.since_unix_ns);
            }
            // 턴이 끝난 뒤 들어온 보조 프로세스 hook 등으로 대화상자 없는 waiting이 남으면 다음 hook까지
            // '확인 필요'에 갇힌다. Claude는 대화상자가 입력줄을 대신하므로 빈 입력줄이 계속 보이면 푼다.
            // ponytail: Claude만. 다른 에이전트는 질문 UI가 메뉴 규칙에 다 잡히는지 확인한 뒤 넓힌다.
            if status.source == Some(Source::Hook)
                && status.agent == "claude"
                && self.dialog_waiting_since != Some(status.since_unix_ns)
            {
                let first = match self.stray_waiting {
                    Some((since, at)) if since == status.since_unix_ns => at,
                    _ => {
                        self.stray_waiting = Some((status.since_unix_ns, now));
                        now
                    }
                };
                if quiet
                    && menu.is_none()
                    && at_prompt
                    && now.saturating_duration_since(first) >= STRAY_WAITING
                {
                    self.stray_waiting = None;
                    let state = if title_state == Some(AgentState::Working) {
                        AgentState::Working
                    } else {
                        AgentState::Done
                    };
                    return Some(Evidence {
                        state,
                        source: Source::Screen,
                        confidence: Confidence::Low,
                        dismissed_since: Some(status.since_unix_ns),
                    });
                }
            }
            if quiet
                && menu.is_none()
                && title_state != Some(AgentState::Working)
                && at_prompt
                && (self.dialog_waiting_since == Some(status.since_unix_ns)
                    || status.source == Some(Source::Screen))
            {
                self.dialog_waiting_since = None;
                return Some(Evidence {
                    state: AgentState::Done,
                    source: Source::Screen,
                    confidence: Confidence::Low,
                    dismissed_since: Some(status.since_unix_ns),
                });
            }
        } else {
            self.dialog_waiting_since = None;
            self.stray_waiting = None;
        }
        if status.state == AgentState::Working
            && status.source == Some(Source::Hook)
            && menu.is_none()
            && title_state != Some(AgentState::Working)
            && idle_composer
            && !eval.active_work()
        {
            let is_agy = krill_proto::agent::canonical_id(&status.agent) == "agy";
            if is_agy && quiet && eval.agy_interrupted() {
                self.idle_working = None;
                return Some(Evidence {
                    state: AgentState::Done,
                    source: Source::Screen,
                    confidence: Confidence::Low,
                    dismissed_since: Some(status.since_unix_ns),
                });
            }
            let first = match self.idle_working {
                Some((since, rev, at)) if since == status.since_unix_ns && rev == revision => at,
                _ => {
                    self.idle_working = Some((status.since_unix_ns, revision, now));
                    now
                }
            };
            let grace = if is_agy {
                AGY_STRAY_WORKING
            } else {
                STRAY_WORKING
            };
            if quiet && now.saturating_duration_since(first) >= grace {
                self.idle_working = None;
                return Some(Evidence {
                    state: AgentState::Done,
                    source: Source::Screen,
                    confidence: Confidence::Low,
                    dismissed_since: Some(status.since_unix_ns),
                });
            }
        } else {
            self.idle_working = None;
        }
        if matches!(status.state, AgentState::Waiting | AgentState::Blocked)
            && status.source == Some(Source::Screen)
            && !quiet
            && title_state != Some(AgentState::Working)
        {
            return None;
        }
        let (state, source, confidence) = if (quiet || question_quiet)
            && let Some(state) = menu
        {
            (state, Source::Screen, Confidence::Low)
        } else if let Some(state) = title_state {
            (state, Source::Title, Confidence::Medium)
        } else if quiet
            && status.source == Some(Source::Screen)
            && matches!(status.state, AgentState::Waiting | AgentState::Blocked)
        {
            (AgentState::Working, Source::Screen, Confidence::Low)
        } else {
            return None;
        };
        Some(Evidence {
            state,
            source,
            confidence,
            dismissed_since: None,
        })
    }

    fn cached_or_eval_screen(&mut self, title: &str, screen: &str, revision: u64) -> ScreenEval {
        let use_cache = {
            #[cfg(test)]
            {
                !self.bypass_cache
            }
            #[cfg(not(test))]
            {
                true
            }
        };
        if use_cache
            && let Some(cached) = self.screen_cache.as_ref()
            && cached.revision == revision
            && cached.title == title
        {
            return cached.eval;
        }
        let eval = self.eval_screen(title, screen);
        if use_cache {
            self.screen_cache = Some(ScreenEvalCache {
                revision,
                title: title.to_owned(),
                eval,
            });
        }
        eval
    }

    fn eval_screen(&mut self, title: &str, screen: &str) -> ScreenEval {
        #[cfg(test)]
        {
            self.eval_counts.screen_evals += 1;
            self.eval_counts.pending_question += 1;
            self.eval_counts.auth_login += 1;
        }
        let pending_question = has_pending_question(screen);
        let agy_auth_blocked = krill_proto::screen::agy::auth_login_text(screen);
        let menu = if agy_auth_blocked {
            Some(AgentState::Blocked)
        } else {
            #[cfg(test)]
            {
                self.eval_counts.menu_hit += 1;
            }
            self.rules
                .menu_hit(screen)
                .map(|hit| match hit {
                    MenuHit::Blocked => AgentState::Blocked,
                    MenuHit::Waiting => AgentState::Waiting,
                })
                .or(pending_question.then_some(AgentState::Waiting))
        };
        #[cfg(test)]
        {
            self.eval_counts.title_state += 1;
            self.eval_counts.is_prompt += 1;
            self.eval_counts.active_work += 1;
            self.eval_counts.agy_interrupted += 1;
        }
        let title_state = self.title_state(title);
        let is_prompt = self.rules.is_prompt(screen);
        let active_work = screen_shows_active_work(screen);
        let agy_interrupted = has_agy_interrupted_marker(screen);
        let mut flags = 0u8;
        if pending_question {
            flags |= ScreenEval::PENDING_QUESTION;
        }
        if is_prompt {
            flags |= ScreenEval::IS_PROMPT;
        }
        if active_work {
            flags |= ScreenEval::ACTIVE_WORK;
        }
        if agy_interrupted {
            flags |= ScreenEval::AGY_INTERRUPTED;
        }
        ScreenEval {
            menu,
            title_state,
            flags,
        }
    }

    fn title_state(&mut self, title: &str) -> Option<AgentState> {
        let title = title.trim();
        if title == "π !" || title.starts_with("π ! ") {
            return Some(AgentState::Waiting);
        }
        let mut chars = title.chars();
        let glyph = chars.next()?;
        let rest = chars.as_str();
        let rules = &self.rules;
        if rest.starts_with(char::is_whitespace) {
            if glyph == rules.done_glyph || glyph == '◇' {
                return Some(AgentState::Done);
            }
            if rules.waiting_glyphs.contains(&glyph) {
                return Some(AgentState::Waiting);
            }
            if rules.working_glyphs.contains(&glyph) {
                return Some(AgentState::Working);
            }
            if rules.spinner_glyphs.contains(&glyph) {
                // Codex도 스피너가 사라진 직후 제목의 본문은 유지한다.
                self.spinning_title = Some(
                    rest.trim_start_matches(|c: char| {
                        c.is_whitespace()
                            || rules.spinner_glyphs.contains(&c)
                            || rules.spinner_separators.contains(&c)
                    })
                    .to_owned(),
                );
                return Some(AgentState::Working);
            }
        }
        if title_indicates_agent_waiting(title) {
            return Some(AgentState::Waiting);
        }
        (self.spinning_title.as_deref() == Some(title) && !title.is_empty())
            .then_some(AgentState::Done)
    }
}

fn title_indicates_agent_waiting(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    // Codex는 질문·승인 대기 중 제목을 `[ ! ] Action Required`와 `[ . ] Action Required`로
    // 번갈아 바꾼다. 에이전트 이름이 없으므로 이 접두 모양으로만 인식한다.
    if let Some(rest) = lower
        .strip_prefix("[ ! ]")
        .or_else(|| lower.strip_prefix("[ . ]"))
        && rest.trim_start().starts_with("action required")
    {
        return true;
    }
    let has_waiting_keyword = lower.contains("action required") || lower.contains("permission");
    if !has_waiting_keyword {
        return false;
    }
    [
        "claude",
        "codex",
        "agy",
        "antigravity",
        "gemini",
        "cursor",
        "opencode",
        "pi",
        "copilot",
        "aider",
        "kimi",
        "qwen",
        "droid",
        "hermes",
    ]
    .iter()
    .any(|agent| lower.contains(agent))
}

fn has_agy_interrupted_marker(screen: &str) -> bool {
    screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .take(12)
        .any(|line| {
            line.contains("What should Antigravity CLI do instead?")
                || (line.contains("Interrupted") && line.contains('⎿'))
        })
}

fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|window| window.eq_ignore_ascii_case(needle_lower))
}

fn screen_shows_active_work(screen: &str) -> bool {
    screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .take(12)
        .any(|line| {
            contains_ascii_ci(line, b"esc to interrupt")
                || contains_ascii_ci(line, b"esc to cancel")
                || contains_ascii_ci(line, b"esc interrupt")
                || contains_ascii_ci(line, b"esc again to interrupt")
                || line.contains("• Working")
                || contains_ascii_ci(line, b"working...")
                || line.contains("Generating...")
                || line.contains("Thinking...")
                || line
                    .chars()
                    .next()
                    .is_some_and(|ch| ('\u{2801}'..='\u{28ff}').contains(&ch))
        })
}

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod tests;
