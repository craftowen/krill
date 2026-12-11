use std::sync::Arc;
#[cfg(unix)]
use std::time::Instant;

use krill_proto::agent::rules::ScreenRules;
use krill_proto::control::{AgentState, AgentStatus, Confidence, Source};

use super::*;
#[cfg(unix)]
use crate::status::detect::EvalCounts;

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

/// 플랫폼 공통: `RulesCache`는 같은 규칙에 동일 `Arc`를 재사용하고, 교체 시 새 `Arc`를 발급한다.
/// `resolve_idle_composer`는 `(revision, canonical_agent)` 단위로 캐시하고 활성 상태 이탈 시 비운다.
#[test]
fn rules_cache_and_idle_composer_cache_invalidate_on_all_key_changes() {
    let mut rules_cache = RulesCache::default();
    let r1 = rules_cache.current(ScreenRules::default());
    let r2 = rules_cache.current(ScreenRules::default());
    assert!(Arc::ptr_eq(&r1, &r2));

    let modified = ScreenRules {
        done_glyph: '★',
        ..ScreenRules::default()
    };
    let r3 = rules_cache.current(modified.clone());
    assert!(!Arc::ptr_eq(&r2, &r3));
    let r4 = rules_cache.current(modified);
    assert!(Arc::ptr_eq(&r3, &r4));

    let mut composer_cache = None;
    let mut calls = 0usize;

    // Done 상태에서는 호출하지 않는다.
    let done = status(AgentState::Done, Some(Source::Hook), "claude", 1);
    assert!(!resolve_idle_composer(
        &mut composer_cache,
        1,
        &done,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 0);

    // Waiting 진입 -> 1회 계산, 같은 revision·에이전트 반복 -> 0회 추가.
    let wait_claude = status(AgentState::Waiting, Some(Source::Hook), "claude", 2);
    assert!(resolve_idle_composer(
        &mut composer_cache,
        1,
        &wait_claude,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 1);
    assert!(resolve_idle_composer(
        &mut composer_cache,
        1,
        &wait_claude,
        |_| {
            calls += 1;
            false
        }
    ));
    assert_eq!(calls, 1);

    // 에이전트 변경 -> 재계산, 같은 정규 ID 별칭(`agy` vs `antigravity`) -> 캐시 유지.
    let wait_agy = status(AgentState::Waiting, Some(Source::Hook), "agy", 2);
    assert!(!resolve_idle_composer(
        &mut composer_cache,
        1,
        &wait_agy,
        |_| {
            calls += 1;
            false
        }
    ));
    assert_eq!(calls, 2);
    let wait_antigravity = status(AgentState::Waiting, Some(Source::Hook), "antigravity", 2);
    assert!(!resolve_idle_composer(
        &mut composer_cache,
        1,
        &wait_antigravity,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 2);

    // revision 변경 -> 재계산.
    assert!(resolve_idle_composer(
        &mut composer_cache,
        2,
        &wait_agy,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 3);

    // Waiting 이탈(Done) -> 캐시 비우고 false 반환.
    assert!(!resolve_idle_composer(
        &mut composer_cache,
        2,
        &done,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 3);

    // Blocked 진입(같은 revision) -> 비워졌으므로 다시 계산.
    let blocked_agy = status(AgentState::Blocked, Some(Source::Screen), "agy", 3);
    assert!(resolve_idle_composer(
        &mut composer_cache,
        2,
        &blocked_agy,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 4);

    // Blocked 이탈 -> false 반환.
    assert!(!resolve_idle_composer(
        &mut composer_cache,
        2,
        &done,
        |_| {
            calls += 1;
            true
        }
    ));
    assert_eq!(calls, 4);
}

/// 통과 기준 A (Monitor + 실제 Session/Tap 계층): `idle_sessions_do_not_restringify_unchanged_evidence`와
/// 같은 방식으로 실제 세션 20개를 200틱(4,000 세션-틱) 유휴 감시하는 동안
/// 화면 판정, `is_idle_composer`, 규칙 교체가 모두 0회다. resize로 revision이 오르면 즉시 재계산한다.
#[cfg(unix)]
#[test]
fn idle_sessions_do_not_reevaluate_unchanged_screens_or_idle_composer() {
    use std::path::PathBuf;

    use krill_proto::holder::WinSize;

    use crate::appearance::Appearance;
    use crate::session::Session;

    let look = Arc::new(Appearance::load(PathBuf::new()));
    let statuses = [
        status(AgentState::Unknown, None, "", 0),
        status(AgentState::Done, Some(Source::Hook), "claude", 10),
        status(AgentState::Waiting, Some(Source::Hook), "claude", 20),
        status(AgentState::Blocked, Some(Source::Screen), "agy", 30),
        status(AgentState::Working, Some(Source::Hook), "codex", 40),
    ];

    let mut sessions = Vec::new();
    for id in 0..20u64 {
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let session = Session::start(
            SessionId(id),
            pty.controller,
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&look),
            None,
        )
        .unwrap();
        let st = statuses[usize::try_from(id).unwrap() % statuses.len()].clone();
        sessions.push((session, pty.user, Tracked::default(), st));
    }

    let mut rules_cache = RulesCache::default();
    let now = Instant::now();

    // 1틱 워밍업: 초기 revision 적재 및 규칙 Arc 공유.
    let rules = rules_cache.current(ScreenRules::default());
    for (session, _, tracked, st) in &mut sessions {
        let tap = session.tap();
        let _ = tracked.observe_session(&tap, &rules, st, now);
        tracked.detector.reset_eval_counts();
        tracked.idle_composer_evals = 0;
    }

    // 200틱 동안 화면이 그대로면 모든 세션의 화면 판정·빈 입력줄 검사·규칙 교체가 0회다.
    for tick in 1..=200u32 {
        let rules = rules_cache.current(ScreenRules::default());
        let at = now + POLL * tick;
        for (session, _, tracked, st) in &mut sessions {
            let tap = session.tap();
            let _ = tracked.observe_session(&tap, &rules, st, at);
        }
    }

    let mut total_evals = EvalCounts::default();
    let mut total_composer = 0usize;
    for (_, _, tracked, _) in &sessions {
        let c = tracked.detector.eval_counts();
        total_evals.screen_evals += c.screen_evals;
        total_evals.pending_question += c.pending_question;
        total_evals.auth_login += c.auth_login;
        total_evals.menu_hit += c.menu_hit;
        total_evals.title_state += c.title_state;
        total_evals.is_prompt += c.is_prompt;
        total_evals.active_work += c.active_work;
        total_evals.agy_interrupted += c.agy_interrupted;
        total_evals.rules_swaps += c.rules_swaps;
        total_composer += tracked.idle_composer_evals;
    }
    assert_eq!(
        total_evals,
        EvalCounts::default(),
        "idle sessions must not re-run screen judgments"
    );
    assert_eq!(
        total_composer, 0,
        "idle sessions must not re-run is_idle_composer"
    );

    // resize로 revision이 오르면 모든 세션이 화면 판정을 다시 계산하고,
    // Waiting|Blocked|Working 12세션은 is_idle_composer도 다시 계산한다.
    let rules = rules_cache.current(ScreenRules::default());
    for (session, _, tracked, st) in &mut sessions {
        let tap = session.tap();
        tap.resize(WinSize {
            cols: 100,
            rows: 30,
        })
        .unwrap();
        let _ = tracked.observe_session(&tap, &rules, st, now + POLL * 201);
    }

    let resized_screen_evals: usize = sessions
        .iter()
        .map(|(_, _, t, _)| t.detector.eval_counts().screen_evals)
        .sum();
    let resized_composer_evals: usize = sessions
        .iter()
        .map(|(_, _, t, _)| t.idle_composer_evals)
        .sum();
    assert_eq!(resized_screen_evals, 20);
    assert_eq!(resized_composer_evals, 12);

    for (session, user, _, _) in sessions {
        drop(user);
        session.wait().unwrap();
    }
}

/// 통과 기준 B (Monitor + 실제 Session/Tap 계층):
/// 규칙 교체, 에이전트 변경, Waiting/Blocked 진입·이탈, revision 변경 시
/// `Tracked::observe_session`이 정확히 필요한 판정만 다시 계산한다.
#[cfg(unix)]
#[test]
fn monitor_observe_session_invalidates_on_rules_agent_waiting_blocked_and_revision() {
    use std::path::PathBuf;

    use krill_proto::holder::WinSize;

    use crate::appearance::Appearance;
    use crate::session::Session;

    let look = Arc::new(Appearance::load(PathBuf::new()));
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let session = Session::start(
        SessionId(901),
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&look),
        None,
    )
    .unwrap();
    let tap = session.tap();
    let mut tracked = Tracked::default();
    let mut rules_cache = RulesCache::default();
    let now = Instant::now();

    let done = status(AgentState::Done, Some(Source::Hook), "claude", 1);
    let wait_claude = status(AgentState::Waiting, Some(Source::Hook), "claude", 2);
    let wait_codex = status(AgentState::Waiting, Some(Source::Hook), "codex", 2);
    let blocked_agy = status(AgentState::Blocked, Some(Source::Screen), "agy", 3);

    // 워밍업(Done): screen_evals=1, idle_composer_evals=0.
    let rules = rules_cache.current(ScreenRules::default());
    let _ = tracked.observe_session(&tap, &rules, &done, now);
    tracked.detector.reset_eval_counts();
    tracked.idle_composer_evals = 0;

    // 1. 같은 조건 반복 -> 0회.
    let rules = rules_cache.current(ScreenRules::default());
    let _ = tracked.observe_session(&tap, &rules, &done, now + POLL);
    assert_eq!(tracked.detector.eval_counts().screen_evals, 0);
    assert_eq!(tracked.detector.eval_counts().rules_swaps, 0);
    assert_eq!(tracked.idle_composer_evals, 0);

    // 2. 규칙 교체(MK-091) -> rules_swaps=1, screen_evals=1.
    let mut next_rules = ScreenRules::default();
    next_rules.blocked_phrases.push("mk091 swapped".to_owned());
    let swapped = rules_cache.current(next_rules.clone());
    let _ = tracked.observe_session(&tap, &swapped, &done, now + POLL * 2);
    assert_eq!(tracked.detector.eval_counts().rules_swaps, 1);
    assert_eq!(tracked.detector.eval_counts().screen_evals, 1);
    let same_swapped = rules_cache.current(next_rules);
    let _ = tracked.observe_session(&tap, &same_swapped, &done, now + POLL * 3);
    assert_eq!(tracked.detector.eval_counts().rules_swaps, 1);
    assert_eq!(tracked.detector.eval_counts().screen_evals, 1);

    // 3. Waiting 진입 -> idle_composer 재계산(1회), 유지 -> 0회 추가.
    let _ = tracked.observe_session(&tap, &same_swapped, &wait_claude, now + POLL * 4);
    assert_eq!(tracked.idle_composer_evals, 1);
    let _ = tracked.observe_session(&tap, &same_swapped, &wait_claude, now + POLL * 5);
    assert_eq!(tracked.idle_composer_evals, 1);

    // 4. 에이전트 변경(claude -> codex) -> idle_composer 재계산(2회).
    let _ = tracked.observe_session(&tap, &same_swapped, &wait_codex, now + POLL * 6);
    assert_eq!(tracked.idle_composer_evals, 2);

    // 5. Waiting 이탈(Done) -> idle_composer 캐시 비움, 호출 없음.
    let _ = tracked.observe_session(&tap, &same_swapped, &done, now + POLL * 7);
    assert_eq!(tracked.idle_composer_evals, 2);

    // 6. Blocked 진입 -> idle_composer 재계산(3회), 유지 -> 0회 추가.
    let _ = tracked.observe_session(&tap, &same_swapped, &blocked_agy, now + POLL * 8);
    assert_eq!(tracked.idle_composer_evals, 3);
    let _ = tracked.observe_session(&tap, &same_swapped, &blocked_agy, now + POLL * 9);
    assert_eq!(tracked.idle_composer_evals, 3);

    // 7. revision 변경(resize) -> screen_evals와 idle_composer_evals 모두 재계산.
    tap.resize(WinSize {
        cols: 100,
        rows: 30,
    })
    .unwrap();
    let _ = tracked.observe_session(&tap, &same_swapped, &blocked_agy, now + POLL * 10);
    assert_eq!(tracked.detector.eval_counts().screen_evals, 2);
    assert_eq!(tracked.idle_composer_evals, 4);

    // 8. Blocked 이탈 -> 추가 idle_composer 호출 없음.
    let _ = tracked.observe_session(&tap, &same_swapped, &done, now + POLL * 11);
    assert_eq!(tracked.idle_composer_evals, 4);

    drop(pty.user);
    session.wait().unwrap();
}

#[test]
fn foreground_and_wrapper_probe_caches_skip_idle_10hz_syscalls_and_invalidate_on_change() {
    let now = Instant::now();
    let mut fg_cache = None;
    let mut probes = 0usize;

    // 1. Initial probe runs once.
    let res = resolve_foreground_probe(&mut fg_cache, Some(100), 1, false, now, || {
        probes += 1;
        (Some(100), Some(999))
    });
    assert_eq!(res, (Some(100), Some(999)));
    assert_eq!(probes, 1);

    // 2. Nine subsequent 100ms idle ticks with unchanged raw/rev perform 0 probes.
    for step in 1..10u32 {
        let cached = resolve_foreground_probe(
            &mut fg_cache,
            Some(100),
            1,
            false,
            now + POLL * step,
            || {
                probes += 1;
                (Some(100), Some(999))
            },
        );
        assert_eq!(cached, (Some(100), Some(999)));
    }
    assert_eq!(probes, 1);

    // 3. Screen revision change invalidates immediately.
    let _ = resolve_foreground_probe(&mut fg_cache, Some(100), 2, false, now + POLL * 2, || {
        probes += 1;
        (Some(200), Some(1000))
    });
    assert_eq!(probes, 2);

    // 4. Raw foreground PID change invalidates immediately.
    let _ = resolve_foreground_probe(&mut fg_cache, Some(200), 2, false, now + POLL * 3, || {
        probes += 1;
        (Some(200), Some(1000))
    });
    assert_eq!(probes, 3);

    // 5. Expiry at PROCESS_POLL re-probes even when raw/rev are unchanged.
    let _ = resolve_foreground_probe(
        &mut fg_cache,
        Some(200),
        2,
        false,
        now + POLL * 3 + PROCESS_POLL,
        || {
            probes += 1;
            (Some(200), Some(1000))
        },
    );
    assert_eq!(probes, 4);

    #[cfg(unix)]
    {
        let mut wrapper_cache = None;
        assert!(should_probe_wrapper_args(&mut wrapper_cache, 1, now));
        assert!(!should_probe_wrapper_args(
            &mut wrapper_cache,
            1,
            now + POLL * 5
        ));
        assert!(should_probe_wrapper_args(
            &mut wrapper_cache,
            2,
            now + POLL * 6
        ));
        assert!(should_probe_wrapper_args(
            &mut wrapper_cache,
            2,
            now + POLL * 6 + PROCESS_POLL
        ));
    }
}
