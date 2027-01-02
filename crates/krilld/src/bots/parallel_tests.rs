//! Parallel works end to end: a fake `claude` over stdio, real sessions, items and Home rows.

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use krill_proto::agent::Permission;
use krill_proto::agent_history::{ChatItem, ChatItemKind};
use krill_proto::bots::{
    BotItem, BotItemDecision, BotItemRerouteMode, BotItemRerouteResult, BotItemStatus,
    CHAT_ITEM_ROW_PREFIX,
};

use super::parallel::MAX_PARALLEL_WORKS;
use super::router::{JUDGE_TIMEOUT, RouteRequest, TurnRoute, TurnRouter};
use super::schedule_tests::{Fixture, this_minute, wait};
use super::*;

/// A turn lasts while a line of the `hold` file appears in what the owner said in it. Messages sent
/// meanwhile join it, or cut it off with priority `now`, as claude 2.1.358 does.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, select, sys

here = os.path.dirname(os.path.abspath(__file__))
ASKS = {
    "물어봐": {"subtype": "elicitation", "title": "색상", "message": "어떤 색으로 할까요?", "options": ["빨강", "파랑"]},
    "허락": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "make build"}},
}
def out(v):
    sys.stdout.write(json.dumps(v) + "\n")
    sys.stdout.flush()
def held(words):
    try:
        with open(os.path.join(here, "hold"), encoding="utf-8") as f:
            return any(line.strip() and line.strip() in words for line in f)
    except FileNotFoundError:
        return False
def result(**more):
    out({"type": "result", "subtype": "success", "is_error": False, "user_message_uuid": turn, **more})

if "--version" in sys.argv[1:]:
    print("2.1.358 (Claude Code)")
    sys.exit(0)
with open(os.path.join(here, "launches.log"), "a", encoding="utf-8") as f:
    f.write(json.dumps(sys.argv[1:], ensure_ascii=False) + "\n")

turn, said, asked, buf = "", [], False, b""
while True:
    if select.select([0], [], [], 0.02)[0]:
        chunk = os.read(0, 65536)
        if not chunk:
            break
        buf += chunk
    while b"\n" in buf:
        line, buf = buf.split(b"\n", 1)
        msg = json.loads(line)
        if msg["type"] == "control_request":
            out({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {"capabilities": [], "models": []}}})
            if msg["request"]["subtype"] == "interrupt" and said:
                result(subtype="error_during_execution", is_error=True, errors=["interrupted"])
                said, asked = [], False
        elif msg["type"] == "control_response":
            said.append(json.dumps(msg["response"]["response"], ensure_ascii=False))
            asked = False
        elif msg["type"] == "user":
            text = msg["message"]["content"][0]["text"]
            with open(os.path.join(here, "prompts.log"), "a", encoding="utf-8") as f:
                f.write(json.dumps({"text": text, "joined": bool(said)}, ensure_ascii=False) + "\n")
            if said and msg["priority"] == "now":
                result(result="", terminal_reason="aborted_tools")
                said, asked = [], False
            if not said:
                turn = msg["uuid"]
            said.append(text.rsplit("\n\n", 1)[-1])
            out({"type": "user", "uuid": msg["uuid"], "message": msg["message"]})
    words = "\n".join(said)
    if not said or asked or held(words):
        continue
    ask = next((ask for cue, ask in ASKS.items() if cue in words), None)
    if ask and len(said) == 1:
        asked = True
        out({"type": "control_request", "request_id": "ask-" + turn, "request": ask})
    elif "실패" in words:
        result(subtype="error_during_execution", is_error=True, errors=["fake turn failure"])
        said = []
    else:
        out({"type": "assistant", "message": {"id": "msg-" + turn, "content": [{"type": "text", "text": "답: " + words}]}})
        result()
        said = []
"#;

// The three messages of the reported screenshot.
const RESEARCH: &str = "그러면 QB2로 돌릴 수 있는 가장 좋은 모델들 기준으로는?";
const POWER: &str = "월 전기세는 얼마나 나올까? 사무실 전기로. 누진세 없다고 치면?\n\n월 유지비로 얼마나 쓸 수 있나.";
const BUY: &str = "그리고 바로 구매도 가능한지도 확인해봐.";

struct Chat {
    fx: Fixture,
    bot: BotConfig,
    home: SessionId,
}

/// One prompt as a CLI got it.
struct Sent {
    text: String,
    joined: bool,
}

impl Chat {
    fn open(label: &str) -> Self {
        Self::open_with(label, Permission::Yolo)
    }

    fn open_with(label: &str, permission: Permission) -> Self {
        Self::open_with_options(label, permission, false)
    }

    fn open_with_workspace(label: &str) -> Self {
        Self::open_with_options(label, Permission::Yolo, true)
    }

    fn open_with_options(label: &str, permission: Permission, with_workspace: bool) -> Self {
        let fx = Fixture::with_fake(&format!("parallel-{label}"), FAKE_CLAUDE);
        let mut bot = fx.bot(permission);
        if with_workspace {
            let repo = fx.state.join("repo");
            fs::create_dir_all(&repo).unwrap();
            let repo_str = repo.to_string_lossy().into_owned();
            bot = fx
                .mgr()
                .store()
                .update_bot(
                    krill_proto::bots::UpdateBotParams {
                        bot_id: bot.id.clone(),
                        name: None,
                        description: None,
                        emoji: krill_proto::bots::FieldPatch::Unchanged,
                        avatar: krill_proto::bots::FieldPatch::Unchanged,
                        agent_id: None,
                        model: krill_proto::bots::FieldPatch::Unchanged,
                        effort: krill_proto::bots::FieldPatch::Unchanged,
                        permission_mode: None,
                        workspace: krill_proto::bots::FieldPatch::Set(repo_str),
                        paused: None,
                        first_run_completed: None,
                        notifications: None,
                        schedules: None,
                        look_around: None,
                        memory_tidy: None,
                        mcp_tools: None,
                        can_orchestrate_bots: None,
                    },
                    1_001,
                )
                .unwrap();
        }
        let started = fx.mgr().handle_rpc(
            &fx.reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into(),
                    krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        );
        let BotRpcResponse::SessionStarted { session_id, .. } = started else {
            panic!("Home did not open: {started:?}");
        };
        Self {
            fx,
            bot,
            home: session_id,
        }
    }

    fn rpc(&self, request: BotRpcRequest) -> BotRpcResponse {
        self.fx.mgr().handle_rpc(&self.fx.reg, request)
    }

    fn say(&self, text: &str) {
        let resp = self.rpc(BotRpcRequest::SendBotChatPrompt {
            bot_id: self.bot.id.clone(),
            session_id: self.home,
            prompt: text.to_owned(),
        });
        assert!(matches!(resp, BotRpcResponse::Ok), "{resp:?}");
    }

    /// Keeps turns running whose last paragraph contains one of `words`, and lets the rest end.
    fn hold(&self, words: &[&str]) {
        let dir = self.fx.state.join("fake");
        fs::write(dir.join("hold.tmp"), words.join("\n")).unwrap();
        fs::rename(dir.join("hold.tmp"), dir.join("hold")).unwrap();
    }

    fn running(&self, session_id: SessionId) -> bool {
        self.fx.mgr().is_busy(session_id)
    }

    /// Items by number.
    fn items(&self) -> Vec<BotItem> {
        let mut items = self
            .fx
            .mgr()
            .items
            .list_items(Some(&self.bot.id), None, true, true, now_ms())
            .unwrap();
        items.sort_by_key(|item| item.number);
        items
    }

    fn item(&self, number: u64) -> BotItem {
        let item = self.items().into_iter().find(|i| i.number == number);
        item.unwrap_or_else(|| panic!("no item #{number}"))
    }

    fn status(&self, number: u64) -> BotItemStatus {
        self.item(number).status
    }

    /// Session of the parallel work of item `number`.
    fn lane(&self, number: u64) -> SessionId {
        let lane = self.fx.mgr().lane_for_item(&self.item(number));
        lane.unwrap_or_else(|| panic!("#{number} has no parallel work"))
            .0
    }

    fn running_works(&self) -> usize {
        let lanes = self.fx.mgr().runtime().parallel_lanes(&self.bot.id);
        lanes.iter().filter(|lane| lane.running).count()
    }

    fn comments(&self, number: u64) -> Vec<String> {
        let events = self.item(number).events;
        events.into_iter().map(|event| event.text).collect()
    }

    fn chat(&self, session_id: SessionId) -> Vec<ChatItem> {
        let page = self.fx.mgr().journal().latest_items_page(session_id, None);
        page.unwrap().unwrap().0.items
    }

    /// Texts of the Home rows that reached an item on `path`.
    fn home_rows(&self, path: &str) -> Vec<String> {
        let tool_name = format!("{CHAT_ITEM_ROW_PREFIX}{path}");
        let rows = self.chat(self.home).into_iter();
        rows.filter(|row| row.tool_name == tool_name)
            .map(|row| row.text)
            .collect()
    }

    fn owner_said(&self, session_id: SessionId, text: &str) -> bool {
        self.chat(session_id)
            .iter()
            .any(|row| row.kind == ChatItemKind::User && row.text == text)
    }

    fn prompts(&self) -> Vec<Sent> {
        fs::read_to_string(self.fx.state.join("fake/prompts.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let sent: serde_json::Value = serde_json::from_str(line).unwrap();
                Sent {
                    text: sent["text"].as_str().unwrap().to_owned(),
                    joined: sent["joined"].as_bool().unwrap(),
                }
            })
            .collect()
    }

    /// The prompts whose owner part ends with `words`.
    fn sent(&self, words: &str) -> Vec<Sent> {
        let mut prompts = self.prompts();
        prompts.retain(|sent| sent.text.ends_with(words));
        prompts
    }

    fn wait_sent(&self, words: &str) -> Sent {
        wait(words, || !self.sent(words).is_empty());
        self.sent(words).remove(0)
    }

    fn wait_status(&self, number: u64, status: BotItemStatus) {
        wait(&format!("#{number} to be {status:?}"), || {
            let items = self.items();
            items
                .iter()
                .any(|i| i.number == number && i.status == status)
        });
    }

    fn reroute(
        &self,
        number: u64,
        mode: BotItemRerouteMode,
        target: Option<u64>,
        tap: &str,
    ) -> BotItemRerouteResult {
        let resp = self.rpc(BotRpcRequest::RerouteBotItem {
            item_id: self.item(number).uid,
            mode,
            target_item_id: target.map(|number| self.item(number).uid),
            request_id: Some(tap.to_owned()),
        });
        let BotRpcResponse::BotItemRerouted(result) = resp else {
            panic!("{resp:?}");
        };
        *result
    }

    /// The model of work `number` updates its item, as `krill bot items update` does.
    fn model_sets(
        &self,
        number: u64,
        status: BotItemStatus,
        decisions: Vec<BotItemDecision>,
        waiting_reason: Option<&str>,
    ) {
        let actor = BotItemActor::Bot {
            bot_id: self.bot.id.clone(),
            session_id: Some(self.lane(number)),
        };
        let patch = UpdateBotItemParams {
            item_id: self.item(number).uid,
            title: None,
            description: None,
            done_means: None,
            close_note: None,
            status: Some(status),
            comment: None,
            decisions,
            snoozed_until_ms: FieldPatch::Unchanged,
            waiting_reason: waiting_reason.map(str::to_owned),
        };
        let items = &self.fx.mgr().items;
        items.update_item(&patch, &actor, now_ms()).unwrap();
    }

    fn answer(&self, number: u64, text: Option<&str>, option: Option<u32>) {
        let resp = self.rpc(BotRpcRequest::AnswerBotItem {
            item_id: self.item(number).uid,
            answer_text: text.map(str::to_owned),
            option_index: option,
            decision_id: None,
            request_id: None,
        });
        assert!(!matches!(resp, BotRpcResponse::Error(_)), "{resp:?}");
    }
}

#[test]
fn questions_sent_during_a_long_turn_run_beside_it_at_once() {
    let chat = Chat::open("beside");
    let store = chat.fx.mgr().store();
    store
        .set_soul(&chat.bot.id, "Answer like an engineer.", now_ms())
        .unwrap();
    let fact = "The office pays 200 won per kWh.";
    store.update_memory(&chat.bot.id, fact, true).unwrap();
    chat.hold(&["QB2로 돌릴", "유지비", "구매"]);
    chat.say(RESEARCH);
    chat.say(POWER);
    chat.say(BUY);

    wait("both questions to run", || chat.running_works() == 2);
    let power = chat.wait_sent("쓸 수 있나.");
    let buy = chat.wait_sent("확인해봐.");
    assert!(chat.running(chat.home), "Home still works on message 1");
    let items = chat.items();
    let titles: Vec<&str> = items.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "월 전기세는 얼마나 나올까?",
            "바로 구매도 가능한지도 확인해봐."
        ]
    );
    for item in &items {
        assert_eq!(item.status, BotItemStatus::Working);
        assert!(item.description.as_ref().unwrap().starts_with("QB2: "));
    }
    assert_eq!(chat.home_rows("parallel"), [POWER, BUY]);

    // Each work knows who the bot is and what the chat was about without its whole log.
    let launches = fs::read_to_string(chat.fx.state.join("fake/launches.log")).unwrap();
    let informed = |args: &&str| args.contains("like an engineer") && args.contains(fact);
    assert_eq!(launches.lines().filter(informed).count(), 3, "{launches}");
    assert!(!power.joined && !buy.joined);
    assert!(power.text.starts_with("[Krill: parallel work #1]"));
    assert!(power.text.contains("Request: QB2: 월 전기세는 얼마나"));
    assert!(power.text.contains("Owner: 그러면 QB2로 돌릴 수 있는"));
    assert!(
        chat.owner_said(chat.lane(1), POWER),
        "the seed stays hidden"
    );

    // An answer arrives while Home and the other work go on.
    chat.hold(&["QB2로 돌릴", "구매"]);
    chat.wait_status(1, BotItemStatus::Done);
    let answer = "답: 월 유지비로 얼마나 쓸 수 있나.";
    assert!(chat.comments(1).iter().any(|text| text == answer));
    assert_eq!(
        chat.home_rows("result"),
        [format!("**#1 월 전기세는 얼마나 나올까?**\n\n{answer}")]
    );
    assert!(chat.running(chat.home) && chat.running(chat.lane(2)));
    let row = chat.chat(chat.home).pop().unwrap();
    assert_eq!((row.tool_id, row.is_error), (chat.item(1).uid, false));

    // Home hears about the works before its next turn, and no raw daemon text shows up in it.
    chat.hold(&[]);
    chat.wait_status(2, BotItemStatus::Done);
    wait("Home to finish", || !chat.running(chat.home));
    chat.say("그래서 결론은?");
    let next = chat.wait_sent("그래서 결론은?");
    assert!(next.text.contains("#1 (done)") && next.text.contains("#2 (done)"));
    assert!(
        chat.chat(chat.home)
            .iter()
            .all(|row| !row.text.contains("[Krill"))
    );
}

#[test]
fn a_free_home_answers_by_itself() {
    let chat = Chat::open("free");
    chat.say(RESEARCH);
    wait("Home to finish", || !chat.running(chat.home));
    assert!(chat.items().is_empty());

    // With a work still open but nothing running in Home, a new question need not leave it.
    chat.hold(&["QB2로 돌릴", "구매"]);
    chat.say(RESEARCH);
    chat.say(BUY);
    chat.hold(&["구매"]);
    wait("Home to be free", || !chat.running(chat.home));
    chat.say(POWER);
    chat.wait_sent("쓸 수 있나.");
    assert!(chat.owner_said(chat.home, POWER));
    assert_eq!(chat.home_rows("parallel"), [BUY]);
    assert!(chat.running(chat.lane(1)));
}

#[test]
fn corrections_join_the_turn_they_are_about() {
    let chat = Chat::open("steer");
    chat.hold(&["QB2로 돌릴", "유지비"]);
    chat.say(RESEARCH);
    chat.say("Qwen 말고 DeepSeek도 넣어줘");
    assert!(chat.wait_sent("DeepSeek도 넣어줘").joined);
    assert!(chat.items().is_empty());

    chat.say(POWER);
    wait("the work to run", || chat.running_works() == 1);
    chat.wait_sent("쓸 수 있나.");
    chat.say("누진세 빼고 계산해줘");
    assert!(chat.wait_sent("누진세 빼고 계산해줘").joined);
    assert_eq!(chat.home_rows("steer"), ["누진세 빼고 계산해줘"]);
    assert_eq!(chat.items().len(), 1);

    chat.hold(&[]);
    chat.wait_status(1, BotItemStatus::Done);
    wait("Home to finish", || !chat.running(chat.home));
    let joined = |first: &str, second: &str| format!("답: {first}\n{second}");
    assert!(chat.comments(1).contains(&joined(
        "월 유지비로 얼마나 쓸 수 있나.",
        "누진세 빼고 계산해줘"
    )));
    let both = joined(RESEARCH, "Qwen 말고 DeepSeek도 넣어줘");
    assert!(chat.chat(chat.home).iter().any(|row| row.text == both));
}

#[test]
fn a_write_waits_for_the_work_it_builds_on() {
    let chat = Chat::open_with_workspace("after");
    chat.hold(&["QB2로 돌릴", "로그인", "커밋"]);
    chat.say(RESEARCH);
    chat.say("로그인 버그 고쳐줘");
    chat.say("방금 수정한 거 커밋해");
    // Unrelated, but it would change the same folder at the same time.
    chat.say("README 새로 작성해줘");
    chat.wait_sent("로그인 버그 고쳐줘");
    assert_eq!(chat.items().len(), 1);
    assert_eq!(
        chat.home_rows("queue"),
        ["방금 수정한 거 커밋해", "README 새로 작성해줘"]
    );
    assert_eq!(chat.prompts().len(), 2, "both later writes wait");

    chat.hold(&["QB2로 돌릴", "커밋"]);
    chat.wait_sent("커밋해");
    assert!(
        chat.sent("README 새로 작성해줘").is_empty(),
        "one at a time"
    );
    assert_eq!(chat.status(1), BotItemStatus::Working);

    chat.hold(&["QB2로 돌릴"]);
    chat.wait_sent("README 새로 작성해줘");
    chat.wait_status(1, BotItemStatus::Done);
    assert_eq!(chat.home_rows("result").len(), 3);

    // The same when Home itself is the writer.
    chat.hold(&["결제"]);
    wait("Home to finish", || !chat.running(chat.home));
    chat.say("결제 버그 고쳐줘");
    chat.say("커밋하고 푸시해");
    assert!(chat.sent("커밋하고 푸시해").is_empty());
    chat.hold(&[]);
    assert!(!chat.wait_sent("커밋하고 푸시해").joined);
    assert_eq!(chat.items().len(), 1);
    wait("Home to finish", || !chat.running(chat.home));

    // Or when it only becomes one: by a message that joined its turn, or one that waits behind it.
    for (change, other) in [
        ("로그인 화면도 같이 고쳐줘", "변경 기록 작성해줘"),
        ("끝나면 배포해", "릴리스 노트 작성해줘"),
    ] {
        chat.hold(&["QB2로 돌릴"]);
        chat.say(RESEARCH);
        chat.say(change);
        chat.say(other);
        assert!(chat.sent(other).is_empty());
        chat.hold(&[]);
        assert!(!chat.wait_sent(other).joined);
        assert_eq!(chat.items().len(), 1, "{other} started beside {change}");
        wait("Home to finish", || !chat.running(chat.home));
    }

    // And when a work that only answered so far is told to.
    chat.hold(&["QB2로 돌릴", "얼마야"]);
    chat.say(RESEARCH);
    chat.say("사과 한 상자에 얼마야?");
    chat.say("#2 파일로 저장해줘");
    chat.say("사용 설명서 작성해줘");
    assert_eq!(
        chat.home_rows("queue").split_off(2),
        ["#2 파일로 저장해줘", "사용 설명서 작성해줘"]
    );
    assert_eq!(chat.items().len(), 2);
}

#[test]
fn works_beyond_the_limit_wait_for_a_free_slot() {
    let chat = Chat::open("slots");
    chat.hold(&["QB2로 돌릴", "얼마야"]);
    chat.say(RESEARCH);
    for fruit in ["사과", "바나나", "포도", "딸기", "수박"] {
        chat.say(&format!("{fruit} 한 상자에 얼마야?"));
    }
    wait("the slots to fill", || {
        chat.running_works() == MAX_PARALLEL_WORKS
    });
    assert_eq!(chat.status(5), BotItemStatus::Planned);
    assert!(
        chat.comments(5)
            .iter()
            .any(|text| text.contains("Waiting for a free slot"))
    );
    assert!(chat.sent("수박 한 상자에 얼마야?").is_empty());

    chat.hold(&["QB2로 돌릴", "바나나", "포도", "딸기"]);
    chat.wait_status(1, BotItemStatus::Done);
    chat.wait_status(5, BotItemStatus::Done);
    assert_eq!(chat.running_works(), 3);
}

/// Waits, then answers `route`.
struct Scripted {
    delay: Duration,
    route: Option<TurnRoute>,
    answers: AtomicUsize,
}

impl TurnRouter for Scripted {
    fn route(&self, _: &RouteRequest) -> Option<TurnRoute> {
        std::thread::sleep(self.delay);
        self.answers.fetch_add(1, Ordering::SeqCst);
        self.route.clone()
    }
}

#[test]
fn an_unclear_message_is_safe_whatever_the_router_does() {
    const UNCLEAR: &str = "나는 두 번째 안이 더 마음에 드는 것 같아";
    let spawn = || {
        Some(TurnRoute::SpawnParallel {
            title: "두 번째 안".to_owned(),
            resolved_brief: UNCLEAR.to_owned(),
            write_intent: false,
        })
    };
    let steer_unknown = Some(TurnRoute::SteerActive {
        item_id: Some("gone".to_owned()),
        stop: false,
    });
    let behind_home = Some(TurnRoute::QueueAfter { item_id: None });
    for (label, delay, route, works) in [
        ("late", JUDGE_TIMEOUT * 2, spawn(), 0),
        ("behind", JUDGE_TIMEOUT / 3, behind_home, 0),
        ("silent", Duration::ZERO, None, 0),
        ("mistaken", Duration::ZERO, steer_unknown, 0),
        ("clear", Duration::ZERO, spawn(), 1),
    ] {
        let chat = Chat::open(label);
        let router = Arc::new(Scripted {
            delay,
            route,
            answers: AtomicUsize::new(0),
        });
        *lock(&chat.fx.mgr().turn_router_override) = Some(router.clone());
        chat.hold(&["QB2로 돌릴"]);
        chat.say(RESEARCH);
        chat.say(UNCLEAR);
        chat.say("ㅇㅇ");
        wait("the router", || router.answers.load(Ordering::SeqCst) == 1);
        if works == 1 {
            chat.wait_status(1, BotItemStatus::Done);
            assert!(chat.running(chat.home), "it did not wait for Home");
        }
        chat.hold(&[]);
        chat.wait_sent(UNCLEAR);
        wait("Home to finish", || {
            !chat.running(chat.home) && !chat.fx.mgr().runtime().has_queued_turns(chat.home)
        });
        assert_eq!(chat.sent(UNCLEAR).len(), 1, "{label}: sent exactly once");
        if label == "behind" {
            assert!(
                chat.prompts().pop().unwrap().text.ends_with("ㅇㅇ"),
                "it kept its place"
            );
        }
        assert_eq!(chat.items().len(), works, "{label}");
    }
}

#[test]
fn one_tap_moves_a_misplaced_message() {
    let chat = Chat::open("reroute");
    chat.hold(&["QB2로 돌릴", "유지비", "구매", "누진세"]);
    chat.say(RESEARCH);
    chat.say(POWER);
    chat.say(BUY);
    wait("both works to run", || chat.running_works() == 2);
    chat.wait_sent("쓸 수 있나.");
    chat.wait_sent("확인해봐.");

    // Into another work.
    let merged = chat.reroute(2, BotItemRerouteMode::MergeInto, Some(1), "tap-1");
    assert!(merged.rerouted, "{:?}", merged.reason);
    assert_eq!(merged.target_item_id, Some(chat.item(1).uid));
    assert_eq!(merged.item.status, BotItemStatus::Canceled);
    assert_eq!(merged.item.close_note.as_deref(), Some("Merged into #1"));
    assert!(chat.owner_said(chat.lane(1), BUY));
    wait("the merged work to stop", || !chat.running(chat.lane(2)));
    let again = chat.reroute(2, BotItemRerouteMode::MergeInto, Some(1), "tap-1");
    assert!(!again.rerouted && again.reason.is_some());

    // A message the router added to a work, into one of its own.
    chat.say("누진세 빼고 계산해줘");
    assert!(chat.owner_said(chat.lane(1), "누진세 빼고 계산해줘"));
    let split = chat.reroute(1, BotItemRerouteMode::SplitParallel, None, "tap-2");
    assert!(split.rerouted, "{:?}", split.reason);
    assert_eq!(split.target_item_id, Some(chat.item(3).uid));
    wait("the split work to run", || {
        chat.owner_said(chat.lane(3), "누진세 빼고 계산해줘")
    });
    assert_eq!(chat.status(1), BotItemStatus::Working);
    let again = chat.reroute(1, BotItemRerouteMode::SplitParallel, None, "tap-3");
    assert!(!again.rerouted, "nothing the router added is left");

    // Back into the main chat, whose turn is still running.
    let home = chat.reroute(3, BotItemRerouteMode::MergeInto, None, "tap-4");
    assert!(home.rerouted && home.target_item_id.is_none());
    assert!(chat.owner_said(chat.home, "누진세 빼고 계산해줘"));

    chat.hold(&[]);
    chat.wait_status(1, BotItemStatus::Done);
    wait("Home to finish", || !chat.running(chat.home));
    for number in [2, 3] {
        assert_eq!(chat.status(number), BotItemStatus::Canceled);
    }
    assert_eq!(chat.home_rows("result").len(), 1, "moved works stay quiet");
}

#[test]
fn a_restart_keeps_waiting_messages_and_asks_about_cut_works() {
    let mut chat = Chat::open("restart");
    chat.hold(&["QB2로 돌릴", "얼마야"]);
    chat.say(RESEARCH);
    for fruit in ["사과", "바나나", "포도", "딸기", "수박"] {
        chat.say(&format!("{fruit} 한 상자에 얼마야?"));
    }
    chat.say("다 끝나면 표로 정리해줘");
    wait("the slots to fill", || chat.prompts().len() == 5);

    chat.fx.restart();
    for number in 1..=4 {
        chat.wait_status(number, BotItemStatus::NeedsYou);
        assert!(
            chat.comments(number)
                .iter()
                .any(|text| text == "Krill restarted while this was running")
        );
    }
    assert_eq!(chat.prompts().len(), 5, "a cut turn is not run again");

    chat.hold(&[]);
    chat.fx.tick(this_minute());
    chat.wait_status(5, BotItemStatus::Done);
    chat.wait_sent("표로 정리해줘");

    // The owner's word starts a cut work again, in the same session.
    let session = chat.lane(1);
    chat.answer(1, Some("다시 확인해줘"), None);
    chat.wait_status(1, BotItemStatus::Done);
    assert_eq!(chat.lane(1), session);
}

#[test]
fn replies_go_straight_to_the_work_they_are_about() {
    let chat = Chat::open("reply");
    chat.hold(&["QB2로 돌릴"]);
    chat.say(RESEARCH);
    chat.say(POWER);
    chat.wait_status(1, BotItemStatus::Done);
    let (item, session) = (chat.item(1), chat.lane(1));

    // A phone reply to its answer: no routing, and the finished work picks up again.
    let mgr = chat.fx.mgr();
    let reply = |item_id: &str, chat_id: SessionId, text: &str| {
        mgr.reply_to_lane(
            &chat.fx.reg,
            &chat.bot.id,
            chat_id,
            item_id,
            text,
            Some("[Reply context]\nabout #1"),
        )
        .unwrap()
    };
    assert!(reply(&item.uid, chat.home, "5년 쓰면?"));
    let sent = chat.wait_sent("5년 쓰면?");
    assert!(sent.text.starts_with("[Reply context]"));
    wait("the second answer", || chat.home_rows("result").len() == 2);
    assert_eq!(chat.lane(1), session);
    assert_eq!(chat.home_rows("steer"), ["5년 쓰면?"]);

    // A workroom follow-up.
    let resp = chat.rpc(BotRpcRequest::FollowUpBotItem {
        item_id: item.uid,
        text: "표로 보여줘".to_owned(),
        request_id: None,
    });
    let BotRpcResponse::BotItemFollowUp(followed) = resp else {
        panic!("{resp:?}");
    };
    assert_eq!(followed.routed_to, "worker_session");
    wait("the third answer", || chat.home_rows("result").len() == 3);
    chat.wait_status(1, BotItemStatus::Done);
    assert!(chat.running(chat.home));

    // An item without a work of its own keeps its usual way through Home.
    let resp = chat.rpc(BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
        bot_id: chat.bot.id.clone(),
        title: "손으로 만든 일".to_owned(),
        description: None,
        done_means: None,
        status: None,
        waiting_reason: None,
        links: Vec::new(),
    })));
    let BotRpcResponse::Item(plain) = resp else {
        panic!("{resp:?}");
    };
    assert!(!reply(&plain.uid, chat.home, "이건 어때?"));
}

#[test]
fn a_blocked_work_asks_on_its_item_and_goes_on_with_the_answer() {
    let chat = Chat::open_with("ask", Permission::Manual);
    chat.hold(&["QB2로 돌릴", "어댑터"]);
    chat.say(RESEARCH);

    chat.say("케이스 색은 뭐가 좋은지 물어봐");
    chat.wait_status(1, BotItemStatus::NeedsYou);
    let asked = chat.item(1).events.pop().unwrap().decisions.remove(0);
    assert_eq!(asked.question, "색상\n어떤 색으로 할까요?");
    assert_eq!(asked.options, ["빨강", "파랑"]);
    chat.answer(1, None, Some(1));
    chat.wait_status(1, BotItemStatus::Done);
    let result = chat.home_rows("result").pop().unwrap();
    assert!(
        result.contains(r#""selected_options": ["파랑"]"#),
        "{result}"
    );

    chat.say("빌드가 가능한지 허락 받고 확인해봐");
    chat.wait_status(2, BotItemStatus::NeedsYou);
    let asked = chat.item(2).events.pop().unwrap().decisions.remove(0);
    assert_eq!(asked.options, ["Allow", "Deny"]);
    chat.answer(2, None, Some(1));
    chat.wait_status(2, BotItemStatus::Done);
    let result = chat.home_rows("result").pop().unwrap();
    assert!(result.contains(r#""behavior": "deny""#), "{result}");

    // A failed turn needs the owner too, and says why in both places.
    chat.say("실패 원인이 뭐야?");
    chat.wait_status(3, BotItemStatus::NeedsYou);
    assert!(chat.comments(3).iter().any(|t| t == "fake turn failure"));
    wait("the failure in Home", || {
        chat.home_rows("result").len() == 3
    });
    assert!(chat.chat(chat.home).pop().unwrap().is_error);

    // A question the model put on the item itself stays open after its turn.
    chat.say("어댑터는 몇 와트야?");
    chat.wait_sent("몇 와트야?");
    let ask = BotItemDecision {
        question: "몇 볼트를 쓰세요?".to_owned(),
        options: vec!["110V".to_owned(), "220V".to_owned()],
        recommended: None,
        multi: false,
    };
    chat.model_sets(4, BotItemStatus::NeedsYou, vec![ask], None);
    chat.hold(&["QB2로 돌릴"]);
    wait("its answer", || chat.home_rows("result").len() == 4);
    assert_eq!(chat.status(4), BotItemStatus::NeedsYou);
    chat.answer(4, None, Some(1));
    chat.wait_status(4, BotItemStatus::Done);

    // So does something outside it waits for, also when the owner asks about it meanwhile.
    chat.hold(&["QB2로 돌릴", "어댑터"]);
    chat.say("어댑터 배송은 언제 와?");
    chat.wait_sent("언제 와?");
    chat.model_sets(5, BotItemStatus::Waiting, Vec::new(), Some("the courier"));
    chat.hold(&["QB2로 돌릴"]);
    wait("the first answer", || chat.home_rows("result").len() == 6);
    chat.say("#5 아직이야?");
    wait("the second answer", || chat.home_rows("result").len() == 7);
    assert_eq!(chat.status(5), BotItemStatus::Waiting);
    assert!(chat.running(chat.home));
}

#[test]
fn a_work_with_a_running_worker_stays_open_until_the_worker_reports() {
    use crate::scope::{Peer, Scope};
    use krill_proto::orchestration::{MessageType, OrchAction, SendParams};

    let mut chat = Chat::open("worker");
    chat.hold(&["QB2로 돌릴", "로그인", "배포", "얼마야"]);
    chat.say(RESEARCH);
    chat.say("로그인 버그 고쳐줘");
    chat.wait_sent("로그인 버그 고쳐줘");
    chat.say("사과 한 상자에 얼마야?");
    chat.wait_sent("얼마야?");

    // Its model hands the fix to a worker and ends the turn.
    let dir = chat.fx.reg.state_dir().unwrap();
    let coordinator = Some(chat.lane(1).0);
    let worker = OrchestrationStore::mutate(&dir, |store| {
        let run = store.create_run("login fix", coordinator)?;
        store.start_worker(&run.id, None, "login-fix", "codex", None, "/tmp", "fix it")
    })
    .unwrap();
    chat.hold(&["QB2로 돌릴", "배포", "얼마야"]);
    wait("its answer", || chat.home_rows("result").len() == 1);
    assert_eq!(chat.status(1), BotItemStatus::Working);
    let link = krill_proto::bots::BotItemLink::Dispatch(worker.id.clone());
    assert_eq!(chat.item(1).links, [link]);

    // The worker outlives a restart; only the turn that was cut asks the owner.
    chat.fx.restart();
    chat.wait_status(2, BotItemStatus::NeedsYou);
    assert_eq!(chat.status(1), BotItemStatus::Working);

    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let report = OrchAction::SendMessage(SendParams {
        from: "login-fix".to_owned(),
        to: "coordinator".to_owned(),
        msg_type: MessageType::WorkerDone,
        summary: "login works again".to_owned(),
        body: String::new(),
        run_id: Some(worker.run_id),
        task_id: None,
        dispatch_id: Some(worker.id),
        outcome: Some("succeeded".to_owned()),
        reply_to: None,
    });
    chat.fx.reg.orchestration_for_test(&peer, report).unwrap();
    wait("Home to hear from the worker", || {
        let prompts = chat.prompts();
        prompts
            .iter()
            .any(|sent| sent.text.contains("login works again") && sent.text.contains("#1"))
    });
}

#[test]
fn stopping_a_work_leaves_the_others_alone() {
    let chat = Chat::open("stop");
    chat.hold(&["QB2로 돌릴", "유지비", "구매"]);
    chat.say(RESEARCH);
    chat.say(POWER);
    chat.say(BUY);
    wait("both works to run", || chat.running_works() == 2);
    chat.wait_sent("쓸 수 있나.");
    chat.wait_sent("확인해봐.");

    chat.say("#1 그만해");
    assert_eq!(chat.status(1), BotItemStatus::Canceled);
    wait("work 1 to stop", || !chat.running(chat.lane(1)));
    assert!(chat.running(chat.home) && chat.running(chat.lane(2)));

    // The stop button in its own chat.
    let resp = chat.rpc(BotRpcRequest::InterruptBotTurn {
        bot_id: chat.bot.id.clone(),
        session_id: chat.lane(2),
    });
    assert!(matches!(resp, BotRpcResponse::Ok), "{resp:?}");
    assert_eq!(chat.status(2), BotItemStatus::Canceled);
    wait("work 2 to stop", || !chat.running(chat.lane(2)));
    assert!(chat.home_rows("result").is_empty(), "no failure to report");

    // With nothing else running, a bare "stop" means Home and takes effect at once.
    chat.say("그만");
    chat.wait_sent("그만");
    wait("Home to stop", || !chat.running(chat.home));
}
