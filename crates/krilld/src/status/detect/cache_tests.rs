use std::sync::Arc;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent::rules::ScreenRules;
use krill_proto::control::{AgentState, AgentStatus, Confidence, Source};
use krill_proto::holder::WinSize;

use super::*;
use crate::appearance::Appearance;
use crate::status::Statuses;
use crate::term::{Engine, Feed};

const POLL: Duration = Duration::from_millis(100);
const ID: SessionId = SessionId(72);

type EquivalenceStep<'a> = (
    Option<ScreenRules>,
    &'a str,
    &'a str,
    u64,
    AgentStatus,
    u64,
    bool,
);

fn status(state: AgentState, source: Option<Source>, agent: &str, since: u64) -> AgentStatus {
    AgentStatus {
        state,
        source,
        confidence: match source {
            Some(Source::Hook | Source::Process) => Confidence::High,
            Some(Source::Title) => Confidence::Medium,
            Some(Source::Screen) | None => Confidence::Low,
        },
        agent: agent.to_owned(),
        since_unix_ns: since,
        ..AgentStatus::UNKNOWN
    }
}

/// 통과 기준 A (Detector 계층): 화면이 그대로인 N=20개 세션을 200틱 돌릴 때
/// 캐시된 Detector는 화면 판정 함수 호출 수가 0이며, 캐시 없는 기준선은 매 틱 재계산한다.
#[test]
fn idle_detectors_do_not_reevaluate_unchanged_screens() {
    let cases = [
        (
            "✳ Claude Code",
            "────\n❯ \n────",
            status(AgentState::Done, Some(Source::Hook), "claude", 10),
            false,
        ),
        (
            "",
            "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel",
            status(AgentState::Waiting, Some(Source::Hook), "claude", 20),
            false,
        ),
        (
            "◇ Ready (krill)",
            "Welcome to the Antigravity CLI. You are currently not signed in.\n\
             Select login method:\n> 1. Google OAuth",
            status(AgentState::Blocked, Some(Source::Screen), "agy", 30),
            false,
        ),
        (
            "⠋ | Codex task",
            "• Working (14m 03s • esc to interrupt)\n• Queued follow-up inputs\n  ? 1 question\n  ⇧← to answer",
            status(AgentState::Working, Some(Source::Hook), "codex", 40),
            true,
        ),
        (
            "",
            "Answer finished.\n> ",
            status(AgentState::Unknown, None, "", 0),
            false,
        ),
    ];

    let rules = Arc::new(ScreenRules::default());
    let now = Instant::now();
    let mut cached: Vec<Detector> = (0..20)
        .map(|_| {
            let mut d = Detector::default();
            d.set_rules_shared(Arc::clone(&rules));
            d
        })
        .collect();
    let mut uncached: Vec<Detector> = (0..20)
        .map(|_| {
            let mut d = Detector::uncached_with_rules(ScreenRules::default());
            d.set_rules_shared(Arc::clone(&rules));
            d
        })
        .collect();

    // 1틱 워밍업으로 초기 revision을 캐시에 적재한다.
    for (idx, (c, u)) in cached.iter_mut().zip(uncached.iter_mut()).enumerate() {
        let (title, screen, st, idle_composer) = &cases[idx % cases.len()];
        let _ = c.observe_with_composer(title, screen, 1, st, now, *idle_composer);
        let _ = u.observe_with_composer(title, screen, 1, st, now, *idle_composer);
        c.reset_eval_counts();
        u.reset_eval_counts();
    }

    // 20세션 × 200틱 = 4,000 유휴 세션-틱 동안 캐시는 0회, 미캐시는 매 틱 재계산한다.
    for tick in 1..=200u64 {
        let at = now + POLL * u32::try_from(tick).unwrap();
        for (idx, (c, u)) in cached.iter_mut().zip(uncached.iter_mut()).enumerate() {
            let (title, screen, st, idle_composer) = &cases[idx % cases.len()];
            c.set_rules_shared(Arc::clone(&rules));
            let c_ev = c.observe_with_composer(title, screen, 1, st, at, *idle_composer);
            let u_ev = u.observe_with_composer(title, screen, 1, st, at, *idle_composer);
            assert_eq!(c_ev, u_ev, "tick={tick} session={idx}");
        }
    }

    let cached_total = cached.iter().fold(EvalCounts::default(), |mut acc, d| {
        let c = d.eval_counts();
        acc.screen_evals += c.screen_evals;
        acc.pending_question += c.pending_question;
        acc.auth_login += c.auth_login;
        acc.menu_hit += c.menu_hit;
        acc.title_state += c.title_state;
        acc.is_prompt += c.is_prompt;
        acc.active_work += c.active_work;
        acc.agy_interrupted += c.agy_interrupted;
        acc.rules_swaps += c.rules_swaps;
        acc
    });
    assert_eq!(
        cached_total,
        EvalCounts::default(),
        "unchanged screens must not re-run screen judgments"
    );

    let uncached_screen_evals: usize = uncached.iter().map(|d| d.eval_counts().screen_evals).sum();
    let uncached_menu_hits: usize = uncached.iter().map(|d| d.eval_counts().menu_hit).sum();
    assert_eq!(uncached_screen_evals, 4_000);
    // 20세션 중 4세션은 agy auth 화면이라 menu_hit을 단락하므로 16 × 200 = 3,200.
    assert_eq!(uncached_menu_hits, 3_200);
}

/// 통과 기준 B (Detector 계층): revision 변경, 제목 변경, 규칙 교체, 에이전트 변경,
/// Waiting/Blocked 진입·이탈 각각에서 캐시가 올바르게 무효화되거나 상태 입력이 즉시 반영된다.
#[test]
fn detector_cache_invalidates_on_revision_title_rules_agent_and_waiting_transitions() {
    let now = Instant::now();
    let mut d = Detector::default();
    let shared_default = Arc::new(ScreenRules::default());
    d.set_rules_shared(Arc::clone(&shared_default));
    d.reset_eval_counts();

    let unknown = AgentStatus::UNKNOWN;

    // 1. 초기 평가 -> 1회, 같은 입력 반복 -> 0회.
    let _ = d.observe("⠋ Codex", "Working...", 1, &unknown, now);
    assert_eq!(d.eval_counts().screen_evals, 1);
    let _ = d.observe("⠋ Codex", "Working...", 1, &unknown, now + POLL);
    assert_eq!(d.eval_counts().screen_evals, 1);

    // 2. revision 변경 -> 재계산.
    let _ = d.observe("⠋ Codex", "Working...", 2, &unknown, now + POLL * 2);
    assert_eq!(d.eval_counts().screen_evals, 2);

    // 3. 제목 변경(같은 revision) -> 재계산 + 스피너 종료 Done 반영.
    let done = d
        .observe("Codex", "Working...", 2, &unknown, now + POLL * 3)
        .expect("spinner body without glyph must resolve to Done");
    assert_eq!(done.state, AgentState::Done);
    assert_eq!(d.eval_counts().screen_evals, 3);
    assert_eq!(d.eval_counts().title_state, 3);

    // 4. 같은 Arc 규칙 전달 -> 교체 0회, 재계산 0회.
    d.set_rules_shared(Arc::clone(&shared_default));
    let _ = d.observe("Codex", "Working...", 2, &unknown, now + POLL * 4);
    assert_eq!(d.eval_counts().rules_swaps, 0);
    assert_eq!(d.eval_counts().screen_evals, 3);

    // 5. 규칙 교체(MK-091 서명 규칙 변경 모사) -> 같은 revision·제목에서도 재계산해 새 규칙 적용.
    let mut custom = ScreenRules::default();
    custom
        .blocked_phrases
        .push("custom approve gate".to_owned());
    custom.done_glyph = '★';
    let menu = "custom approve gate\n❯ 1. Yes";
    let _ = d.observe("★ Task", menu, 3, &unknown, now + POLL * 5);
    assert_eq!(d.eval_counts().screen_evals, 4);
    // 기본 규칙에서는 Blocked가 아니다.
    let before_swap = d.observe("★ Task", menu, 3, &unknown, now + POLL * 5 + QUIET);
    assert!(before_swap.is_none());
    assert_eq!(d.eval_counts().screen_evals, 4);

    d.set_rules_shared(Arc::new(custom));
    assert_eq!(d.eval_counts().rules_swaps, 1);
    let after_swap = d
        .observe("★ Task", menu, 3, &unknown, now + POLL * 5 + QUIET)
        .expect("swapped rules must classify custom blocked phrase");
    assert_eq!(after_swap.state, AgentState::Blocked);
    assert_eq!(d.eval_counts().screen_evals, 5);

    // 6. 에이전트 변경(같은 revision·제목·규칙): codex -> claude면 STRAY_WAITING 대상이 되고,
    //    codex -> agy면 interrupted marker 즉시 복구가 동작한다.
    let mut d_agent = Detector::default();
    let idle = "────\n❯ \n────";
    let codex_waiting = status(AgentState::Waiting, Some(Source::Hook), "codex", 100);
    let claude_waiting = status(AgentState::Waiting, Some(Source::Hook), "claude", 100);
    let _ = d_agent.observe("✳ Claude Code", idle, 1, &codex_waiting, now);
    let _ = d_agent.observe(
        "✳ Claude Code",
        idle,
        1,
        &codex_waiting,
        now + STRAY_WAITING * 2,
    );
    // codex에서는 dismissed_since가 나오지 않는다.
    let codex_ev = d_agent
        .observe(
            "✳ Claude Code",
            idle,
            1,
            &codex_waiting,
            now + STRAY_WAITING * 2,
        )
        .unwrap();
    assert_eq!(codex_ev.dismissed_since, None);
    // 같은 revision에서 agent가 claude로 바뀌면 stray_waiting 타이머가 시작되고 STRAY_WAITING 뒤 해제된다.
    let t0 = now + STRAY_WAITING * 3;
    let _ = d_agent.observe("✳ Claude Code", idle, 1, &claude_waiting, t0);
    let claude_ev = d_agent
        .observe(
            "✳ Claude Code",
            idle,
            1,
            &claude_waiting,
            t0 + STRAY_WAITING,
        )
        .unwrap();
    assert_eq!(claude_ev.state, AgentState::Done);
    assert_eq!(claude_ev.dismissed_since, Some(100));

    let mut d_agy = Detector::default();
    let interrupted = "  ⎿  Interrupted · What should Antigravity CLI do instead?\n> ";
    let codex_work = status(AgentState::Working, Some(Source::Hook), "codex", 200);
    let agy_work = status(AgentState::Working, Some(Source::Hook), "agy", 200);
    assert!(
        d_agy
            .observe_with_composer("", interrupted, 1, &codex_work, now, true)
            .is_none()
    );
    assert!(
        d_agy
            .observe_with_composer("", interrupted, 1, &codex_work, now + QUIET, true)
            .is_none()
    );
    let agy_ev = d_agy
        .observe_with_composer("", interrupted, 1, &agy_work, now + QUIET, true)
        .expect("changing agent to agy at same revision must trigger interrupted recovery");
    assert_eq!(agy_ev.state, AgentState::Done);
    assert_eq!(agy_ev.dismissed_since, Some(200));

    // 7. Waiting/Blocked 진입과 이탈(같은 revision): 상태 전이에 따라 판정이 즉시 바뀐다.
    let mut d_state = Detector::default();
    let waiting_screen = status(AgentState::Waiting, Some(Source::Screen), "claude", 300);
    let blocked_screen = status(AgentState::Blocked, Some(Source::Screen), "agy", 301);
    let done_status = status(AgentState::Done, Some(Source::Screen), "claude", 302);
    // Done 상태에서 빈 프롬프트 -> None.
    assert!(d_state.observe("", "❯", 1, &done_status, now).is_none());
    assert!(
        d_state
            .observe("", "❯", 1, &done_status, now + QUIET)
            .is_none()
    );
    // 같은 revision에서 Waiting(Screen) 진입 -> 빈 프롬프트라 Done 해제 근거 생성.
    let entered_waiting = d_state
        .observe("", "❯", 1, &waiting_screen, now + QUIET)
        .expect("entering Waiting on quiet prompt must emit dismissal evidence");
    assert_eq!(entered_waiting.state, AgentState::Done);
    assert_eq!(entered_waiting.dismissed_since, Some(300));
    // Waiting 이탈 -> Done 상태에서는 다시 None.
    assert!(
        d_state
            .observe("", "❯", 1, &done_status, now + QUIET)
            .is_none()
    );
    // Blocked(Screen) 진입 -> 동일하게 해제 근거 생성, 이탈 시 None.
    let entered_blocked = d_state
        .observe("", "❯", 1, &blocked_screen, now + QUIET)
        .expect("entering Blocked on quiet prompt must emit dismissal evidence");
    assert_eq!(entered_blocked.state, AgentState::Done);
    assert_eq!(entered_blocked.dismissed_since, Some(301));
    assert!(
        d_state
            .observe("", "❯", 1, &done_status, now + QUIET)
            .is_none()
    );
}

/// 통과 기준 C: 화면이 그대로인 채로 `QUIET`(300ms), `question_quiet`(300ms),
/// `STRAY_WAITING`(5초), `STRAY_WORKING`(3초) 전이가 미캐시 기준선과 정확히 같은 틱에 일어난다.
#[test]
fn time_transitions_occur_on_exact_same_tick_while_screen_is_cached() {
    let now = Instant::now();

    // 1. QUIET (300ms = tick 3) on Blocked/Waiting menu.
    for (screen, expected) in [
        (
            "Do you trust this folder?\n❯ 1. Yes, I trust this folder",
            AgentState::Blocked,
        ),
        (
            "Would you like to run this command?\n1. Yes\n2. No",
            AgentState::Waiting,
        ),
    ] {
        let mut cached = Detector::default();
        let mut uncached = Detector::uncached_with_rules(ScreenRules::default());
        let mut fired_tick = None;
        for tick in 0..=5u32 {
            let at = now + POLL * tick;
            let c = cached.observe("", screen, 1, &AgentStatus::UNKNOWN, at);
            let u = uncached.observe("", screen, 1, &AgentStatus::UNKNOWN, at);
            assert_eq!(c, u, "QUIET mismatch at tick {tick}");
            if tick == 0 {
                cached.reset_eval_counts();
            }
            if c.is_some() && fired_tick.is_none() {
                fired_tick = Some(tick);
            }
        }
        assert_eq!(fired_tick, Some(3), "QUIET must fire at tick 3 (300ms)");
        assert_eq!(cached.eval_counts().screen_evals, 0);
        assert_eq!(
            cached
                .observe("", screen, 1, &AgentStatus::UNKNOWN, now + QUIET)
                .unwrap()
                .state,
            expected
        );
    }

    // 2. question_quiet (300ms = tick 3) on Codex pending question with unchanged screen.
    {
        let screen = "• Queued follow-up inputs\n? 1 question\n⇧← to answer\n›";
        let mut cached = Detector::default();
        let mut uncached = Detector::uncached_with_rules(ScreenRules::default());
        let mut fired_tick = None;
        for tick in 0..=5u32 {
            let at = now + POLL * tick;
            let c = cached.observe("", screen, 1, &AgentStatus::UNKNOWN, at);
            let u = uncached.observe("", screen, 1, &AgentStatus::UNKNOWN, at);
            assert_eq!(c, u, "question_quiet mismatch at tick {tick}");
            if tick == 0 {
                cached.reset_eval_counts();
            }
            if c.is_some() && fired_tick.is_none() {
                fired_tick = Some(tick);
            }
        }
        assert_eq!(fired_tick, Some(3));
        assert_eq!(cached.eval_counts().screen_evals, 0);
    }

    // 3. STRAY_WAITING (5,000ms = tick 50) for Claude hook Waiting on unchanged idle prompt.
    {
        let mut cached = Detector::default();
        let mut uncached = Detector::uncached_with_rules(ScreenRules::default());
        let claude_waiting = status(AgentState::Waiting, Some(Source::Hook), "claude", 777);
        let idle = "────\n❯ \n────";
        let mut dismissed_tick = None;
        for tick in 0..=55u32 {
            let at = now + POLL * tick;
            let c = cached.observe("✳ Claude Code", idle, 1, &claude_waiting, at);
            let u = uncached.observe("✳ Claude Code", idle, 1, &claude_waiting, at);
            assert_eq!(c, u, "STRAY_WAITING mismatch at tick {tick}");
            if tick == 0 {
                cached.reset_eval_counts();
            }
            if c.is_some_and(|e| e.dismissed_since == Some(777)) && dismissed_tick.is_none() {
                dismissed_tick = Some(tick);
            }
        }
        assert_eq!(
            dismissed_tick,
            Some(50),
            "STRAY_WAITING must dismiss at tick 50 (5000ms)"
        );
        assert_eq!(cached.eval_counts().screen_evals, 0);
    }

    // 4. STRAY_WORKING (3,000ms = tick 30 for claude; 15,000ms = tick 150 for agy)
    // for Hook Working with unchanged idle composer.
    for (agent, expected_tick, max_tick) in [("claude", 30u32, 35u32), ("agy", 150u32, 155u32)] {
        let mut cached = Detector::default();
        let mut uncached = Detector::uncached_with_rules(ScreenRules::default());
        let working = status(AgentState::Working, Some(Source::Hook), agent, 888);
        let idle = "Answer finished.\n> ";
        let mut dismissed_tick = None;
        for tick in 0..=max_tick {
            let at = now + POLL * tick;
            let c = cached.observe_with_composer("", idle, 1, &working, at, true);
            let u = uncached.observe_with_composer("", idle, 1, &working, at, true);
            assert_eq!(c, u, "STRAY_WORKING mismatch for {agent} at tick {tick}");
            if tick == 0 {
                cached.reset_eval_counts();
            }
            if c.is_some_and(|e| e.dismissed_since == Some(888)) && dismissed_tick.is_none() {
                dismissed_tick = Some(tick);
            }
        }
        assert_eq!(
            dismissed_tick,
            Some(expected_tick),
            "STRAY_WORKING for {agent} must dismiss at tick {expected_tick}"
        );
        assert_eq!(cached.eval_counts().screen_evals, 0);
    }
}

/// 통과 기준 D: 기존 녹화 fixture(`claude-code`, `codex`)와 복합 상태 전이 열에서
/// 캐시를 쓴 결과와 쓰지 않은 결과가 매 틱 완전히 같다.
#[test]
fn cached_and_uncached_detectors_are_equivalent_on_fixtures_and_sequences() {
    let claude = include_bytes!("../../../tests/fixtures/claude-code.120x40.rec");
    let codex = include_bytes!("../../../tests/fixtures/codex.120x40.rec");
    let look = Appearance::load("/nonexistent/t2-equiv/theme".into());

    for (name, recording) in [("claude", claude.as_slice()), ("codex", codex.as_slice())] {
        for chunk in [1, 17, 1024] {
            let mut engine = Engine::new(WinSize {
                cols: 120,
                rows: 40,
            });
            let st_cached = Statuses::open(None);
            let st_uncached = Statuses::open(None);
            let mut cached = Detector::default();
            let mut uncached = Detector::uncached_with_rules(ScreenRules::default());
            let mut now = Instant::now();
            let mut start = 0;

            for end in recording
                .iter()
                .enumerate()
                .filter_map(|(i, &b)| (b == 7).then_some(i + 1))
                .chain(std::iter::once(recording.len()))
            {
                for bytes in recording.get(start..end).unwrap().chunks(chunk) {
                    assert!(engine.feed(bytes, Feed::Replay, &look).is_empty());
                }
                assert!(engine.end_sync(Feed::Replay, &look).is_empty());
                let title = engine.title().to_owned();
                let screen = engine.screen_text();
                let rev = u64::try_from(end).unwrap();

                // 같은 revision에서 여러 틱(0ms, 100ms, 300ms)을 폴링하며 캐시 히트 경로까지 대조한다.
                for extra_tick in 0..=3u32 {
                    let at = now + POLL * extra_tick;
                    let c_ev = cached.observe(&title, &screen, rev, &st_cached.get(ID), at);
                    let u_ev = uncached.observe(&title, &screen, rev, &st_uncached.get(ID), at);
                    assert_eq!(
                        c_ev, u_ev,
                        "fixture={name} chunk={chunk} rev={rev} extra_tick={extra_tick}"
                    );
                    if let Some(e) = c_ev {
                        st_cached.inferred(ID, e, rev * 10 + u64::from(extra_tick));
                    }
                    if let Some(e) = u_ev {
                        st_uncached.inferred(ID, e, rev * 10 + u64::from(extra_tick));
                    }
                    assert_eq!(st_cached.get(ID), st_uncached.get(ID));
                }
                now += Duration::from_secs(1);
                start = end;
            }
        }
    }

    // 복합 입력 열: 권한 대화상자, stray waiting, Codex 질문, agy 로그인·중단, 규칙 교체, 제목 변경.
    let mut cached = Detector::default();
    let mut uncached = Detector::uncached_with_rules(ScreenRules::default());
    let now = Instant::now();

    let mut custom_rules = ScreenRules::default();
    custom_rules
        .blocked_phrases
        .push("custom policy lock".to_owned());
    custom_rules.done_glyph = '★';

    let steps: Vec<EquivalenceStep<'_>> = vec![
        (
            None,
            "✳ Claude Code",
            "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel",
            1,
            status(AgentState::Waiting, Some(Source::Hook), "claude", 10),
            0,
            false,
        ),
        (
            None,
            "✳ Claude Code",
            "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel",
            1,
            status(AgentState::Waiting, Some(Source::Hook), "claude", 10),
            300,
            false,
        ),
        (
            None,
            "✳ Claude Code",
            "❯\u{a0}Try \"fix the build\"",
            2,
            status(AgentState::Waiting, Some(Source::Hook), "claude", 10),
            400,
            true,
        ),
        (
            None,
            "✳ Claude Code",
            "❯\u{a0}Try \"fix the build\"",
            2,
            status(AgentState::Waiting, Some(Source::Hook), "claude", 10),
            700,
            true,
        ),
        (
            None,
            "⠋ | Codex task",
            "• Queued follow-up inputs\n  ? 1 question\n  ⇧← to answer",
            3,
            status(AgentState::Working, Some(Source::Hook), "codex", 20),
            800,
            false,
        ),
        (
            None,
            "⠋ | Codex task",
            "• Queued follow-up inputs\n  ? 1 question\n  ⇧← to answer",
            3,
            status(AgentState::Working, Some(Source::Hook), "codex", 20),
            1100,
            false,
        ),
        (
            None,
            "Codex task",
            "• Working\n› Ask Codex to do anything",
            4,
            status(AgentState::Waiting, Some(Source::Screen), "codex", 25),
            1200,
            false,
        ),
        (
            None,
            "◇ Ready (krill)",
            "Welcome to the Antigravity CLI. You are currently not signed in.\nSelect login method:\n> 1. Google OAuth",
            5,
            AgentStatus::UNKNOWN,
            1500,
            false,
        ),
        (
            None,
            "◇ Ready (krill)",
            "Welcome to the Antigravity CLI. You are currently not signed in.\nSelect login method:\n> 1. Google OAuth",
            5,
            AgentStatus::UNKNOWN,
            1800,
            false,
        ),
        (
            None,
            "",
            "  ⎿  Interrupted · What should Antigravity CLI do instead?\n> ",
            6,
            status(AgentState::Working, Some(Source::Hook), "agy", 30),
            1900,
            true,
        ),
        (
            None,
            "",
            "  ⎿  Interrupted · What should Antigravity CLI do instead?\n> ",
            6,
            status(AgentState::Working, Some(Source::Hook), "agy", 30),
            2200,
            true,
        ),
        (
            Some(custom_rules),
            "★ Custom",
            "custom policy lock\n❯ 1. Yes",
            7,
            AgentStatus::UNKNOWN,
            2300,
            false,
        ),
        (
            None,
            "★ Custom",
            "custom policy lock\n❯ 1. Yes",
            7,
            AgentStatus::UNKNOWN,
            2600,
            false,
        ),
    ];

    for (idx, (new_rules, title, screen, rev, st, ms, idle_composer)) in
        steps.into_iter().enumerate()
    {
        if let Some(rules) = new_rules {
            cached.set_rules(rules.clone());
            uncached.set_rules(rules);
        }
        let at = now + Duration::from_millis(ms);
        let c = cached.observe_with_composer(title, screen, rev, &st, at, idle_composer);
        let u = uncached.observe_with_composer(title, screen, rev, &st, at, idle_composer);
        assert_eq!(c, u, "step={idx}");
    }
}
