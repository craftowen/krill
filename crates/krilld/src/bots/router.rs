//! Decides where an owner message goes while the bot is already working: into a running work,
//! behind it, into its own parallel session, or onto the Home queue.
//!
//! [`RuleRouter`] answers at once from the wording. When it cannot tell, the message waits on the
//! Home queue and [`CliRouter`] gets a few seconds to find a better place for it. No answer, a late
//! answer and a wrong answer all leave the message on that queue, so nothing is lost.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::bots::title_gen;
use wording::Wording;
pub(crate) use wording::resolve_brief;

mod wording;

/// How long [`CliRouter`] may think. Past this its answer is ignored. Claude and agy take 2 to 6
/// seconds; the message is on the Home queue meanwhile, so a wider margin delays nothing.
pub(crate) const JUDGE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(12)
};
const MAX_JUDGE_STDOUT_BYTES: usize = 8 * 1024;

/// Where one owner message goes. `item_id: None` is the turn running in Home itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnRoute {
    /// Changes, extends, asks about or stops a running work. `stop` is a plain order to end it.
    SteerActive { item_id: Option<String>, stop: bool },
    /// Needs the result of a running work, or writes where it is writing.
    QueueAfter { item_id: Option<String> },
    /// Stands on its own.
    SpawnParallel {
        title: String,
        resolved_brief: String,
        write_intent: bool,
    },
    /// Unclear. Waits for Home like any other message.
    DirectHomeQueue,
}

/// One work in progress that a new message could be about.
#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveWork {
    /// `None` is the turn running in Home.
    pub item_id: Option<String>,
    /// Item number shown to the owner, `0` for Home.
    pub number: u64,
    /// The messages this work was given.
    pub about: String,
    pub writes: bool,
    pub cwd: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RouteRequest {
    pub message: String,
    /// Folder a new parallel session would work in.
    pub cwd: String,
    /// `true` when the bot has a configured code workspace; `false` when it only shares its
    /// bot home directory (`bots/bot-N`).
    pub has_workspace: bool,
    /// Home first when it is running, then parallel works, oldest first.
    pub active: Vec<ActiveWork>,
    /// Recent Home messages, oldest first. `true` marks the owner's.
    pub recent: Vec<(bool, String)>,
}

impl RouteRequest {
    /// What the conversation is about, for a message that never names it.
    pub(crate) fn topic(&self) -> Option<String> {
        wording::topic(&self.recent)
    }
}

pub(crate) trait TurnRouter: Send + Sync {
    /// `None` when this router cannot tell.
    fn route(&self, req: &RouteRequest) -> Option<TurnRoute>;
}

// ---------- rules ----------

/// The one work a message is about, `None` when several fit equally well.
fn best_match<'a>(message: &Wording, works: &[&'a ActiveWork]) -> Option<&'a ActiveWork> {
    if let [only] = works {
        return Some(only);
    }
    let mut scored: Vec<(usize, &ActiveWork)> =
        works.iter().map(|w| (message.overlap(w), *w)).collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    match scored.as_slice() {
        [(first, work), (second, _), ..] if first > second => Some(work),
        _ => None,
    }
}

/// `true` unless the message only asks for an answer.
pub(crate) fn may_write(message: &str) -> bool {
    let said = Wording::new(message);
    !said.asks() || said.writes()
}

/// `true` when a message makes a work that only answered so far change files.
pub(crate) fn orders_write(message: &str) -> bool {
    let said = Wording::new(message);
    said.writes() || said.orders_follow_on()
}

/// `true` when the message asks to modify local workspace files/code.
pub(crate) fn write_intent(message: &str) -> bool {
    Wording::new(message).writes()
}

/// Two folders share files when one contains the other.
fn shares_folder(a: &str, b: &str) -> bool {
    let (a, b) = (Path::new(a), Path::new(b));
    a.starts_with(b) || b.starts_with(a)
}

/// Keeps two works from writing the same folder at once: the later one waits.
/// Non-code bots only share their bot home directory (`bots/bot-N`), so independent requests run
/// in parallel unless the message explicitly edits bot-home config/memory files.
pub(crate) fn serialize_writes(route: TurnRoute, req: &RouteRequest) -> TurnRoute {
    if let TurnRoute::SpawnParallel {
        write_intent: true, ..
    } = route
        && let Some(writer) = req
            .active
            .iter()
            .rev()
            .find(|w| w.writes && shares_folder(&w.cwd, &req.cwd))
    {
        if !req.has_workspace && !Wording::new(&req.message).edits_bot_home_files() {
            return route;
        }
        return TurnRoute::QueueAfter {
            item_id: writer.item_id.clone(),
        };
    }
    route
}

/// Decides from the wording alone, in microseconds.
pub(crate) struct RuleRouter;

impl TurnRouter for RuleRouter {
    fn route(&self, req: &RouteRequest) -> Option<TurnRoute> {
        let said = Wording::new(&req.message);
        let named = req
            .active
            .iter()
            .find(|w| w.number > 0 && numbers(&req.message).any(|n| n == w.number));
        let every: Vec<&ActiveWork> = req.active.iter().collect();
        let home = req.active.iter().find(|w| w.item_id.is_none());
        let about = named.or_else(|| best_match(&said, &every));
        let steer = |work: &ActiveWork, stop| {
            Some(TurnRoute::SteerActive {
                item_id: work.item_id.clone(),
                stop,
            })
        };
        let after = |work: &ActiveWork| {
            Some(TurnRoute::QueueAfter {
                item_id: work.item_id.clone(),
            })
        };
        let last_writer = || req.active.iter().rev().find(|w| w.writes);

        // "#7 그만해" while #7 is not running: Home looks it up, and nothing else stops for it.
        if named.is_none() && req.message.trim_start().starts_with('#') {
            return Some(TurnRoute::DirectHomeQueue);
        }
        if let Some(plain) = said.stops(&req.active) {
            return about.or(home).and_then(|work| steer(work, plain));
        }
        if said.waits_for_the_end() {
            return about.or(home).or(every.last().copied()).and_then(after);
        }
        if let Some(plain) = said.asks_for_progress(&req.active) {
            // A free Home answers from the items at once; a work only reports when it ends.
            if home.is_none() {
                return Some(TurnRoute::DirectHomeQueue);
            }
            let work = about.or(home).filter(|_| plain || named.is_some());
            return work.and_then(|work| steer(work, false));
        }
        if named.is_none() && said.only_replies() {
            return Some(TurnRoute::DirectHomeQueue);
        }
        let fits = about.filter(|work| named.is_some() || said.overlap(work) > 0);
        // Without a shared word it may just as well be about what a free Home said last.
        let likely = about.filter(|_| home.is_some()).or(fits);
        if said.extends() {
            return likely.and_then(|work| steer(work, false));
        }
        let (asks, writes) = (said.asks(), said.writes());
        let external_action = said.requests_external_action();
        if said.corrects() {
            // "누진세 빼고 계산해줘" corrects the electricity work but asks nothing of the others.
            if let Some(work) = if asks { fits } else { likely } {
                return steer(work, false);
            }
            if !asks {
                return None;
            }
        }
        if said.changes() && !asks {
            return match fits {
                Some(work) => steer(work, false),
                None => last_writer().and_then(after),
            };
        }
        let points_back = said.points_back();
        if !asks && (said.orders_follow_on() || (writes && points_back)) {
            return named
                .or(fits.filter(|work| work.writes))
                .or_else(last_writer)
                .or(home)
                .and_then(after);
        }
        if let Some(work) = named {
            return steer(work, false);
        }
        if (asks || writes || external_action) && !said.names_nothing() && !said.picks_from_a_list()
        {
            let topic = req.topic();
            if points_back && topic.is_none() {
                return None;
            }
            let (title, resolved_brief) = resolve_brief(&req.message, topic.as_deref());
            return Some(TurnRoute::SpawnParallel {
                title,
                resolved_brief,
                write_intent: writes,
            });
        }
        None
    }
}

/// The "#12"s in a message.
fn numbers(message: &str) -> impl Iterator<Item = u64> + '_ {
    message.split('#').skip(1).filter_map(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// `true` when the message opens with "#`number`", like a reply to that item.
pub(crate) fn is_addressed_to(message: &str, number: u64) -> bool {
    message.trim_start().starts_with('#') && numbers(message).next() == Some(number)
}

// ---------- model judgement ----------

/// Asks the bot's own CLI, once, without tools or session history.
pub(crate) struct CliRouter {
    pub agent_id: String,
}

#[derive(Deserialize)]
struct Verdict {
    route: String,
    #[serde(default)]
    work: Option<usize>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    brief: String,
    #[serde(default)]
    writes: bool,
}

impl TurnRouter for CliRouter {
    fn route(&self, req: &RouteRequest) -> Option<TurnRoute> {
        if cfg!(test)
            || krill_log::is_test_process()
            || std::env::var_os("KRILL_TEST_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")
        {
            return None;
        }
        let _slot = title_gen::try_acquire_title_gen_slot()?;
        let cli = krill_proto::agent::canonical_id(self.agent_id.trim());
        let program: PathBuf = title_gen::resolve_cli_binary(cli)?;
        let prompt = judge_prompt(req);
        let (mut args, pipe_stdin) = title_gen::build_cli_invocation(cli, &program, &prompt);
        if args.is_empty() {
            return None;
        }
        match cli {
            // The owner's hooks and plugins would take seconds to start and could change the answer.
            "claude" => args.extend(["--model", "haiku", "--safe-mode"].map(str::to_owned)),
            // Or every unclear message would add a conversation to the owner's history.
            "codex" => args.push("--ephemeral".to_owned()),
            _ => {}
        }
        let cwd = title_gen::isolated_temp_dir("krill-route").ok()?;
        let raw = title_gen::run_oneshot_cli(
            &program,
            &args,
            pipe_stdin.then_some(prompt.as_str()),
            &cwd,
            JUDGE_TIMEOUT,
            MAX_JUDGE_STDOUT_BYTES,
        )
        .ok()?;
        parse_verdict(&raw, req)
    }
}

fn judge_prompt(req: &RouteRequest) -> String {
    let clip = |text: &str| {
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        title_gen::truncate_title_to_limit(&line, 240)
    };
    let works: Vec<String> = req
        .active
        .iter()
        .enumerate()
        .map(|(index, work)| format!("{index}. {}", clip(&work.about)))
        .collect();
    let recent: Vec<String> = req
        .recent
        .iter()
        .map(|(owner, text)| {
            let who = if *owner { "person" } else { "assistant" };
            format!("{who}: {}", clip(text))
        })
        .collect();
    format!(
        "A person sent a new chat message while their assistant is still working. \
Decide where the message goes and answer with one JSON object, nothing else:\n\
{{\"route\":\"steer|queue|parallel|home\",\"work\":0,\"title\":\"\",\"brief\":\"\",\"writes\":false}}\n\
- steer: it corrects, extends or stops running work number `work`.\n\
- queue: it needs the result of running work number `work`, or edits the same files.\n\
- parallel: it stands on its own. `brief` is the message rewritten so it makes sense alone, in the \
person's language. `title` is at most 40 characters. `writes` is true only when it modifies local files or code in the workspace (false for external actions like cloud accounts, servers, email, calendar, browser, or media).\n\
- home: anything else, or when unsure.\n\n\
Running work:\n{}\n\nRecent chat:\n{}\n\nNew message:\n{}\n\n\
This is a routing decision only. Do not answer the message, use tools or run commands.",
        works.join("\n"),
        recent.join("\n"),
        title_gen::truncate_title_to_limit(req.message.trim(), title_gen::MAX_FIRST_PROMPT_CHARS),
    )
}

fn parse_verdict(raw: &str, req: &RouteRequest) -> Option<TurnRoute> {
    let json = raw.get(raw.find('{')?..=raw.rfind('}')?)?;
    let verdict: Verdict = serde_json::from_str(json).ok()?;
    let work = verdict.work.and_then(|index| req.active.get(index));
    match verdict.route.as_str() {
        "steer" => work.map(|work| TurnRoute::SteerActive {
            item_id: work.item_id.clone(),
            stop: Wording::new(&req.message).stops(&req.active) == Some(true),
        }),
        "queue" => work.map(|work| TurnRoute::QueueAfter {
            item_id: work.item_id.clone(),
        }),
        "parallel" => {
            let (own_title, own_brief) = resolve_brief(&req.message, req.topic().as_deref());
            let or = |given: &str, own: String| {
                let given = given.trim();
                if given.is_empty() {
                    own
                } else {
                    given.to_owned()
                }
            };
            Some(TurnRoute::SpawnParallel {
                title: or(&verdict.title, own_title),
                resolved_brief: or(&verdict.brief, own_brief),
                write_intent: verdict.writes || Wording::new(&req.message).writes(),
            })
        }
        _ => Some(TurnRoute::DirectHomeQueue),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESEARCH: &str = "그러면 QB2로 돌릴 수 있는 가장 좋은 모델들 기준으로는?";
    const POWER: &str = "월 전기세는 얼마나 나올까? 사무실 전기로. 누진세 없다고 치면?\n\n월 유지비로 얼마나 쓸 수 있나.";
    const BUY: &str = "그리고 바로 구매도 가능한지도 확인해봐.";

    fn work(item: Option<&str>, number: u64, about: &str) -> ActiveWork {
        ActiveWork {
            item_id: item.map(str::to_owned),
            number,
            about: about.to_owned(),
            writes: may_write(about),
            cwd: "/repo".to_owned(),
        }
    }

    fn request(message: &str, active: Vec<ActiveWork>) -> RouteRequest {
        RouteRequest {
            message: message.to_owned(),
            cwd: "/repo".to_owned(),
            has_workspace: true,
            active,
            recent: vec![
                (true, "로컬 모델 돌릴 장비 추천해줘".to_owned()),
                (false, "RTX 5090과 QB2가 후보입니다.".to_owned()),
                (true, RESEARCH.to_owned()),
            ],
        }
    }

    fn rule(message: &str, active: Vec<ActiveWork>) -> Option<TurnRoute> {
        let req = request(message, active);
        RuleRouter.route(&req).map(|r| serialize_writes(r, &req))
    }

    fn home(about: &str) -> Vec<ActiveWork> {
        vec![work(None, 0, about)]
    }

    #[expect(clippy::unnecessary_wraps, reason = "compared with a router's answer")]
    fn steer(item: Option<&str>, stop: bool) -> Option<TurnRoute> {
        Some(TurnRoute::SteerActive {
            item_id: item.map(str::to_owned),
            stop,
        })
    }

    #[expect(clippy::unnecessary_wraps, reason = "compared with a router's answer")]
    fn after(item: Option<&str>) -> Option<TurnRoute> {
        Some(TurnRoute::QueueAfter {
            item_id: item.map(str::to_owned),
        })
    }

    fn spawned(route: Option<TurnRoute>) -> (String, String, bool) {
        match route {
            Some(TurnRoute::SpawnParallel {
                title,
                resolved_brief,
                write_intent,
            }) => (title, resolved_brief, write_intent),
            other => panic!("expected SpawnParallel, got {other:?}"),
        }
    }

    #[test]
    fn independent_questions_spawn_with_their_subject_filled_in() {
        let (title, brief, writes) = spawned(rule(POWER, home(RESEARCH)));
        assert_eq!(title, "월 전기세는 얼마나 나올까?");
        assert!(brief.starts_with("QB2: 월 전기세는") && brief.ends_with("쓸 수 있나."));
        assert!(!writes);

        let (title, brief, _) = spawned(rule(BUY, home(RESEARCH)));
        assert_eq!(title, "바로 구매도 가능한지도 확인해봐.");
        assert_eq!(brief, format!("QB2: {BUY}"));

        let (title, brief, _) = spawned(rule("그거 월 전기세 얼마야?", home(RESEARCH)));
        assert_eq!(title, "QB2 월 전기세 얼마야?");
        assert_eq!(brief, title);
        let (_, brief, _) = spawned(rule("RTX 5090은 얼마야?", home(RESEARCH)));
        assert_eq!(
            brief, "RTX 5090은 얼마야?",
            "a named subject stays as written"
        );
        let (_, brief, _) = spawned(rule("How much power does it draw?", home(RESEARCH)));
        assert_eq!(brief, "QB2: How much power does it draw?");
        spawned(rule("이건희 회장은 언제 태어났어?", home(RESEARCH)));
    }

    #[test]
    fn corrections_reach_the_work_they_are_about() {
        assert_eq!(
            rule("Qwen 말고 DeepSeek도 넣어줘", home(RESEARCH)),
            steer(None, false)
        );
        assert_eq!(
            rule("include also DeepSeek", home(RESEARCH)),
            steer(None, false)
        );

        let busy = || {
            vec![
                work(None, 0, RESEARCH),
                work(Some("i12"), 12, POWER),
                work(Some("i13"), 13, BUY),
            ]
        };
        assert_eq!(
            rule("누진세 빼고 계산해줘", busy()),
            steer(Some("i12"), false)
        );
        assert_eq!(rule("#13 중고도 봐줘", busy()), steer(Some("i13"), false));
        assert_eq!(rule("#13 그만해", busy()), steer(Some("i13"), true));
        assert_eq!(rule("#13 파일로 저장해줘", busy()), after(Some("i13")));
        assert_eq!(rule("그거 빼줘", busy()), None, "three candidates, no clue");
        for unknown in ["#7 그만해", "#7 어디까지 됐어?"] {
            assert_eq!(rule(unknown, busy()), Some(TurnRoute::DirectHomeQueue));
        }
        // Beside a free Home it takes a shared word: it may be about what Home said last.
        let power = || vec![work(Some("i12"), 12, POWER)];
        assert_eq!(rule("Qwen 말고 DeepSeek도 넣어줘", power()), None);
        assert_eq!(
            rule("전기세는 100W 기준도 추가해줘", power()),
            steer(Some("i12"), false)
        );

        assert!(is_addressed_to("#5 아직이야?", 5));
        assert!(!is_addressed_to("#51 아직이야?", 5));
        assert!(!is_addressed_to("PR #5 리뷰해줘", 5));
    }

    #[test]
    fn progress_questions_reach_the_running_work() {
        for message in [
            "어디까지 됐어?",
            "얼마나 걸려?",
            "지금 얼마나 남았어?",
            "진행 상황 알려줘",
            "다 됐어?",
            "다 끝났어?",
            "아직도 하고 있어?",
            "QB2 조사 언제 끝나?",
            "How long will it take?",
            "are you done?",
        ] {
            assert_eq!(
                rule(message, home(RESEARCH)),
                steer(None, false),
                "{message}"
            );
        }
        // Something no running work is about: the wording alone does not settle it.
        for message in ["배송은 얼마나 걸려?", "How long is delivery?"] {
            assert_eq!(rule(message, home(RESEARCH)), None, "{message}");
        }
        let beside_free_home = vec![work(Some("i12"), 12, POWER)];
        assert_eq!(
            rule("어디까지 됐어?", beside_free_home),
            Some(TurnRoute::DirectHomeQueue)
        );
    }

    #[test]
    fn only_a_plain_order_to_stop_interrupts() {
        for message in [
            "멈춰",
            "그만",
            "그거 취소해",
            "QB2 조사 중단해줘",
            "취소 부탁해",
            "stop",
            "please cancel that",
        ] {
            assert_eq!(
                rule(message, home(RESEARCH)),
                steer(None, true),
                "{message}"
            );
        }
        for message in [
            "예약 취소해줘",
            "취소 수수료가 얼마야?",
            "그만큼 싸다고?",
            "중단된 작업 목록 알려줘",
            "add a cancel button",
            "How do I stop the server?",
            "stop the server",
        ] {
            assert!(
                !matches!(
                    rule(message, home(RESEARCH)),
                    Some(TurnRoute::SteerActive { stop: true, .. })
                ),
                "{message}"
            );
        }
        // More than a stop still has to be read by the work, so it joins instead.
        for message in [
            "그만하고 지금까지 결과만 알려줘",
            "stop and tell me what you have",
        ] {
            assert_eq!(
                rule(message, home(RESEARCH)),
                steer(None, false),
                "{message}"
            );
        }
    }

    #[test]
    fn dependent_and_conflicting_writes_wait() {
        let fixing = "로그인 버그 고쳐줘";
        assert_eq!(rule("방금 수정한 거 커밋해", home(fixing)), after(None));
        assert_eq!(rule("커밋/푸시해", home(fixing)), after(None));
        assert_eq!(rule("commit and push", home(fixing)), after(None));
        assert_eq!(rule("끝났으면 커밋해", home(fixing)), after(None));
        assert_eq!(rule("다 됐으면 푸시해", home(fixing)), after(None));
        assert_eq!(rule("다 끝나면 알려줘", home(RESEARCH)), after(None));
        assert_eq!(
            rule("when you're done, run the tests", home(RESEARCH)),
            after(None)
        );

        let lanes = || vec![work(None, 0, RESEARCH), work(Some("i7"), 7, fixing)];
        assert_eq!(rule("방금 수정한 거 커밋해", lanes()), after(Some("i7")));
        // Two writers in one folder never overlap; a second folder is free.
        assert_eq!(rule("README 새로 작성해줘", lanes()), after(Some("i7")));
        assert_eq!(rule("결제 버튼 색 바꿔줘", lanes()), after(Some("i7")));
        let mut elsewhere = request("README 새로 작성해줘", lanes());
        elsewhere.cwd = "/other".to_owned();
        let route = RuleRouter.route(&elsewhere).unwrap();
        assert!(spawned(Some(serialize_writes(route, &elsewhere))).2);
        // A question about deploying is not a deploy.
        spawned(rule("배포는 어떻게 해?", home(fixing)));
    }

    #[test]
    fn unclear_messages_stay_with_home() {
        for message in ["ㅇㅇ", "1번으로 해줘", "ok", "계속해"] {
            assert_eq!(
                rule(message, home(RESEARCH)),
                Some(TurnRoute::DirectHomeQueue),
                "{message}"
            );
        }
        // Worth a second look, but nothing that could be answered without the conversation.
        for message in [
            "나는 두 번째 안이 더 마음에 드는 것 같아",
            "짧게 요약해줘",
            "explain it again",
            "2번 안은 전력이 얼마야?",
            "DeepSeek 추가해줘",
        ] {
            assert_eq!(rule(message, home(RESEARCH)), None, "{message}");
        }
        let mut no_topic = request("그거 원인이 뭐였어?", home("로그인 버그 고쳐줘"));
        no_topic.recent = vec![(true, "로그인 버그 고쳐줘".to_owned())];
        assert_eq!(
            RuleRouter.route(&no_topic),
            None,
            "nothing to resolve the pointer with"
        );
    }

    #[test]
    fn a_pointer_next_to_an_attachment_means_the_attachment() {
        let photo = "'/tmp/krill/IMG_1.png' 이거 얼마야?";
        let (title, brief, _) = spawned(rule(photo, home(RESEARCH)));
        assert_eq!(title, "이거 얼마야?");
        assert_eq!(brief, photo);
    }

    #[test]
    fn a_model_verdict_is_checked_before_it_is_used() {
        let req = request("두 번째 안으로 정리해서 보고서까지", home(RESEARCH));
        let parse = |raw: &str| parse_verdict(raw, &req);
        assert_eq!(
            parse("```json\n{\"route\":\"steer\",\"work\":0}\n```"),
            steer(None, false)
        );
        assert_eq!(parse("{\"route\":\"queue\",\"work\":0}"), after(None));
        assert_eq!(
            parse("{\"route\":\"steer\",\"work\":9}"),
            None,
            "no such work"
        );
        assert_eq!(
            parse("{\"route\":\"home\"}"),
            Some(TurnRoute::DirectHomeQueue)
        );
        assert_eq!(parse("I think it is parallel"), None);
        let (title, brief, _) = spawned(parse("{\"route\":\"parallel\",\"title\":\"보고서\"}"));
        assert_eq!(title, "보고서");
        assert!(
            brief.contains(&req.message),
            "a missing brief falls back to the message"
        );
        assert!(judge_prompt(&req).contains("0. 그러면 QB2로"));
    }

    #[test]
    fn read_only_questions_about_implementation_do_not_serialize_behind_a_writer() {
        let busy_writer = || vec![work(None, 0, "로그인 버그 고쳐줘")];

        for question in [
            "프라이어 아직 구현 안 된 거 뭐 있을까?",
            "아직 작성 안 된 문서 뭐 있어?",
            "구현 안 된 기능 목록 알려줘",
            "리팩터링 안 된 파일 뭐 있어?",
            "구현 현황 알려줘",
            "구현 여부 확인해줘",
            "구현 상태가 어때?",
            "구현 목록 알려줘",
            "구현할 거 뭐 있어?",
            "작성자 누구야?",
            "구현 자료 찾아줘",
            "구현 부서 어디야?",
            "구현 시점 언제야?",
            "구현 주제 뭐야?",
            "작성 까다로워?",
            "what's not implemented yet?",
            "what is not implemented yet?",
            "which fixes are left?",
            "is build broken?",
            "is the build failing?",
            "what is left to implement?",
            "how do I fix this?",
            "can you check the build?",
        ] {
            let said = Wording::new(question);
            assert!(
                !said.writes(),
                "read-only query misclassified as write: {question}"
            );
            assert!(
                !may_write(question),
                "may_write must be false for read-only query: {question}"
            );
            let (_, _, write_intent) = spawned(rule(question, busy_writer()));
            assert!(
                !write_intent,
                "SpawnParallel write_intent must be false for: {question}"
            );
        }

        for write_request in [
            "로그인 기능 구현해줘",
            "프라이어 로그인 구현해 줄 수 있어?",
            "문서 작성해줘",
            "라우터 리팩터링해줘",
            "라우터 리팩터해줘",
            "구현되게 수정해줘",
            "구현하자",
            "구현 부탁해",
            "로그인 구현 진행해줘",
            "코드 작성 부탁해",
            "구현 시작해줘",
            "구현 주세요",
            "구현 주라",
            "구현 진행해",
            "구현 진행 부탁해",
            "implement X",
            "fix Y",
            "can you fix Z?",
            "could you please implement login?",
            "create a file",
            "build the guide",
        ] {
            let said = Wording::new(write_request);
            assert!(
                said.writes(),
                "write request missed by writes(): {write_request}"
            );
            assert!(
                may_write(write_request),
                "may_write must be true for write request: {write_request}"
            );
            assert_eq!(
                rule(write_request, busy_writer()),
                after(None),
                "same-folder write should wait behind busy writer: {write_request}"
            );
        }

        // Progress-style queries about an unrelated noun must stay non-write as well.
        for status_query in ["구현 진행 상황 알려줘", "구현 진행하는 중이야?"] {
            let said = Wording::new(status_query);
            assert!(
                !said.writes(),
                "status query misclassified as write: {status_query}"
            );
            assert!(
                !may_write(status_query),
                "may_write must be false for status query: {status_query}"
            );
            assert_ne!(rule(status_query, busy_writer()), after(None));
        }

        // CliRouter must also not force write_intent=true on read-only queries.
        let req = request("프라이어 아직 구현 안 된 거 뭐 있을까?", busy_writer());
        let parsed = parse_verdict(
            "{\"route\":\"parallel\",\"title\":\"미구현 항목\",\"writes\":false}",
            &req,
        );
        let (_, _, write_intent) = spawned(parsed);
        assert!(!write_intent);
    }

    #[test]
    fn non_code_bot_and_external_actions_spawn_parallel_while_code_edits_serialize() {
        const CHUNCHEON: &str =
            "그러면 춘천 24GB로 바꿔보자. 유료 과금 되는지. 만들어서 이전해보자";
        const WIFE_Q: &str = "와이프 계정도 만들어주려고 하거든? 새로 가입하는 거 해보자 aside u1프로필에 family1@example.com 이거 있거든? 이거 와이프 계정으로 서버 생성해봐.";
        const WIFE_NO_Q: &str = "와이프 계정도 만들어주려고 하거든 새로 가입하는 거 해보자 aside u1프로필에 family1@example.com 이거 있거든 이거 와이프 계정으로 서버 생성해봐.";

        // (1) Non-code bot external account/server creation case (with and without `?`) must spawn parallel.
        for msg in [WIFE_Q, WIFE_NO_Q] {
            let req = RouteRequest {
                message: msg.to_owned(),
                cwd: "/bots/bot-14".to_owned(),
                has_workspace: false,
                active: vec![ActiveWork {
                    item_id: None,
                    number: 0,
                    about: CHUNCHEON.to_owned(),
                    writes: may_write(CHUNCHEON),
                    cwd: "/bots/bot-14".to_owned(),
                }],
                recent: vec![(true, CHUNCHEON.to_owned())],
            };
            let route = RuleRouter.route(&req).map(|r| serialize_writes(r, &req));
            let (_, _, write_intent) = spawned(route);
            assert!(
                !write_intent,
                "external action must not set write_intent: {msg}"
            );
        }

        // (2) Non-code bot must not serialize two unrelated tasks solely because they share
        // `bots/bot-N`, but must still serialize explicit bot-home file edits.
        let non_code_writer = vec![ActiveWork {
            item_id: None,
            number: 0,
            about: "로컬 스크립트 만들어줘".to_owned(),
            writes: true,
            cwd: "/bots/bot-14".to_owned(),
        }];
        let req_unrelated = RouteRequest {
            message: "새 보고서 파일 만들어줘".to_owned(),
            cwd: "/bots/bot-14".to_owned(),
            has_workspace: false,
            active: non_code_writer.clone(),
            recent: vec![],
        };
        let (_, _, wi) = spawned(
            RuleRouter
                .route(&req_unrelated)
                .map(|r| serialize_writes(r, &req_unrelated)),
        );
        assert!(wi, "write_intent stays true for local file creation");

        for home_edit in [
            "SOUL.md 수정해줘",
            "MEMORY.md 업데이트해줘",
            "소울 수정해줘",
        ] {
            let req_home = RouteRequest {
                message: home_edit.to_owned(),
                cwd: "/bots/bot-14".to_owned(),
                has_workspace: false,
                active: non_code_writer.clone(),
                recent: vec![],
            };
            let route = RuleRouter
                .route(&req_home)
                .map(|r| serialize_writes(r, &req_home));
            assert_eq!(
                route,
                after(None),
                "bot home file edit must serialize: {home_edit}"
            );
        }

        // (3) Code workspace bot: real code/file edits MUST still serialize behind a writer.
        let code_writer = || vec![work(None, 0, "로그인 API 만들어줘")];
        for code_edit in [
            "로그인 API 만들어줘",
            "버그 고쳐줘",
            "config.rs 수정해줘",
            "테스트 추가해줘",
            "패키지 설치해줘",
            "이메일 검증 로직 수정해줘",
            "서버 설정 파일 config.toml 수정해줘",
            "이미지 업로드 컴포넌트 만들어줘",
            "계정 생성 API 만들어줘",
        ] {
            let said = Wording::new(code_edit);
            assert!(
                said.writes() || may_write(code_edit),
                "code edit missed: {code_edit}"
            );
            if code_edit != "테스트 추가해줘" {
                assert!(said.writes(), "code edit must set writes=true: {code_edit}");
            }
            assert_eq!(
                rule(code_edit, code_writer()),
                after(None),
                "code edit must wait behind active writer: {code_edit}"
            );
        }

        // (4) Code workspace bot: pure external actions spawn parallel with write_intent=false.
        for external in [
            WIFE_Q,
            WIFE_NO_Q,
            "오라클 서버 하나 만들어줘",
            "gmail에서 메일 삭제해줘",
            "구글 캘린더 일정 삭제해줘",
            "영상 만들어줘",
            "Create an Oracle cloud instance",
        ] {
            assert!(
                !Wording::new(external).writes(),
                "pure external action misclassified as local write: {external}"
            );
            let (_, _, write_intent) = spawned(rule(external, code_writer()));
            assert!(
                !write_intent,
                "pure external action must have write_intent=false: {external}"
            );
        }

        // (5) CliRouter returning writes=false must NOT be overridden to true for external actions.
        let ext_req = request(WIFE_NO_Q, code_writer());
        let parsed = parse_verdict(
            "{\"route\":\"parallel\",\"title\":\"와이프 계정 서버 생성\",\"writes\":false}",
            &ext_req,
        );
        let (_, _, write_intent) = spawned(parsed);
        assert!(!write_intent);
    }
}
