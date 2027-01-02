//! Legacy PTY binding → structured session context continuity, driven through real bot RPCs with
//! fake `agy`/`claude` binaries and a temporary state directory.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::agent_history::ChatItem;
use krill_proto::bots::{
    BOTS_REUSE_HOME_CAPABILITY, BOTS_STRUCTURED_CAPABILITY, BotConfig, BotRpcRequest,
    BotRpcResponse, BotSessionKind, CreateBotParams, MemorySnapshot,
};

use crate::bots::journal::{
    CommitRolloverParams, DIVIDER_HARNESS_SWITCH, EpisodeTriggerReason, JournalSessionRecord,
};
use crate::bots::{BotsManager, now_ms, runtime};
use crate::registry::Registry;
use crate::session::lock;

const NATIVE_ID: &str = "52355dfe-0000-4000-8000-0000000000a1";
const OTHER_NATIVE_ID: &str = "52355dfe-0000-4000-8000-0000000000b2";
const LEGACY: SessionId = SessionId(42_914);

/// Speaks both ACP (`agy`) and Claude stream-json, appending every stdin frame to `<self>.log`.
/// `session/load` succeeds only while `<self>.resumable` exists.
const FAKE_AGENT: &str = r#"#!/usr/bin/env python3
import json, os, sys
me = os.path.abspath(sys.argv[0])
def out(v):
    print(json.dumps(v), flush=True)
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    with open(me + ".log", "a") as f:
        f.write(line + "\n")
    msg = json.loads(line)
    kind = msg.get("type")
    if kind == "control_request":
        out({"type": "control_response", "response": {"subtype": "success", "request_id": msg.get("request_id"), "response": {"models": [], "capabilities": []}}})
        continue
    if kind == "user":
        out({"type": "assistant", "message": {"id": "m1", "content": [{"type": "text", "text": "fake reply"}]}})
        out({"type": "result", "subtype": "success", "is_error": False})
        continue
    m, rid = msg.get("method", ""), msg.get("id")
    if rid is None:
        continue
    if m == "initialize":
        res = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}
    elif m == "session/load" and os.path.exists(me + ".resumable"):
        res = {}
    elif m == "session/new":
        res = {"sessionId": "fresh-native-session"}
    elif m == "session/prompt":
        res = {"stopReason": "end_turn"}
    else:
        out({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "unsupported"}})
        continue
    out({"jsonrpc": "2.0", "id": rid, "result": res})
"#;

struct Rig {
    state: PathBuf,
    reg: Arc<Registry>,
    mgr: Arc<BotsManager>,
    bot: BotConfig,
}

impl Rig {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let state = std::env::temp_dir().join(format!(
            "krilld-native-import-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(state.join("agent-launches")).unwrap();
        for name in ["agy", "claude"] {
            let bin = state.join(name);
            fs::write(&bin, FAKE_AGENT).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let reg = Arc::new(Registry::new(None, Some(&state)));
        reg.bind_self_arc();
        let mgr = Arc::clone(reg.bots().unwrap());
        for name in ["agy", "claude"] {
            mgr.set_structured_binary_override_for_test(name, Some(state.join(name)));
        }
        let BotRpcResponse::Bot(bot) = mgr.handle_rpc(
            &reg,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Legacy Home".to_owned(),
                agent_id: "agy".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: Some(Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        Self {
            state,
            reg,
            mgr,
            bot: *bot,
        }
    }

    fn transcript(&self, native_id: &str) -> PathBuf {
        self.state
            .join("brain")
            .join(native_id)
            .join(".system_generated/logs/transcript_full.jsonl")
    }

    fn write_transcript(&self, native_id: &str, turns: &[(&str, &str)]) {
        let path = self.transcript(native_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut body = String::new();
        for (idx, (source, text)) in turns.iter().enumerate() {
            let (kind, content) = if *source == "user" {
                (
                    ("USER_EXPLICIT", "USER_INPUT"),
                    format!("<USER_REQUEST>{text}</USER_REQUEST>"),
                )
            } else {
                (("MODEL", "PLANNER_RESPONSE"), (*text).to_owned())
            };
            body.push_str(
                &serde_json::json!({
                    "step_index": idx, "source": kind.0, "type": kind.1,
                    "status": "DONE", "content": content,
                })
                .to_string(),
            );
            body.push('\n');
        }
        fs::write(path, body).unwrap();
    }

    /// Binds a pre-journal PTY Home the way an older release left it on disk.
    fn bind_legacy(&self, sid: SessionId, native_id: &str) {
        fs::write(
            self.state.join(format!("agent-launches/{}.json", sid.0)),
            serde_json::json!({
                "profile": "agy", "permission": "yolo", "session_id": native_id,
                "transcript_path": self.transcript(native_id),
                "cwd": self.state.to_string_lossy().as_bytes(),
                "hibernation_blocked": false,
            })
            .to_string(),
        )
        .unwrap();
        lock(self.mgr.runtime.sessions_for_test()).insert(
            sid,
            runtime::BotSessionBinding {
                bot_id: self.bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 0,
                label: "Legacy Home".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: now_ms(),
                owner_turn_pending: false,
                last_prompt: Some("earlier prompt".to_owned()),
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
    }

    fn switch(&self, agent: &str) {
        let res = self.mgr.handle_rpc(
            &self.reg,
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id: self.bot.id.clone(),
                session_id: LEGACY,
                target_agent_id: agent.to_owned(),
                model: None,
                effort: None,
                permission_mode: None,
            },
        );
        assert!(matches!(res, BotRpcResponse::BotChatState(_)), "{res:?}");
    }

    fn start(&self, capabilities: &[&str]) -> SessionId {
        match self.mgr.handle_rpc(
            &self.reg,
            BotRpcRequest::WithCapabilities {
                capabilities: capabilities.iter().map(|c| (*c).into()).collect(),
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: self.bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        ) {
            BotRpcResponse::SessionStarted { session_id, .. } => session_id,
            other => panic!("expected SessionStarted, got {other:?}"),
        }
    }

    /// Sends `text` and returns the raw prompt frame the fake `agent` received for it.
    fn prompt(&self, sid: SessionId, agent: &str, text: &str) -> String {
        let res = self.mgr.handle_rpc(
            &self.reg,
            BotRpcRequest::SendBotChatPrompt {
                bot_id: self.bot.id.clone(),
                session_id: sid,
                prompt: text.to_owned(),
            },
        );
        assert!(matches!(res, BotRpcResponse::Ok), "{res:?}");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = self.log(agent);
            if let Some(line) = log.lines().rev().find(|l| l.contains(text)) {
                return line.to_owned();
            }
            assert!(Instant::now() < deadline, "prompt never arrived: {log}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn log(&self, agent: &str) -> String {
        fs::read_to_string(self.state.join(format!("{agent}.log"))).unwrap_or_default()
    }

    fn rec(&self, sid: SessionId) -> JournalSessionRecord {
        self.mgr.journal().get_session(sid).unwrap().unwrap()
    }

    fn items(&self, sid: SessionId) -> Vec<ChatItem> {
        self.mgr
            .journal()
            .poll_items(sid, 0)
            .unwrap()
            .unwrap()
            .items
    }

    fn texts(&self, sid: SessionId) -> Vec<String> {
        self.items(sid).into_iter().map(|i| i.text).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.mgr.shutdown();
        fs::remove_dir_all(&self.state).ok();
    }
}

const HISTORY: &[(&str, &str)] = &[
    ("user", "배포 이름은 파란고래로 정하자"),
    ("model", "네, 배포 이름은 파란고래입니다"),
];

fn count(texts: &[String], needle: &str) -> usize {
    texts.iter().filter(|t| t.contains(needle)).count()
}

#[test]
fn legacy_pty_home_switched_to_another_provider_keeps_its_conversation() {
    let rig = Rig::new("switch");
    rig.write_transcript(NATIVE_ID, HISTORY);
    rig.write_transcript(OTHER_NATIVE_ID, &[("user", "다른 봇의 비밀 대화")]);
    rig.bind_legacy(LEGACY, NATIVE_ID);

    rig.switch("claude");

    let texts = rig.texts(LEGACY);
    assert_eq!(texts.len(), 3, "two turns then the divider: {texts:?}");
    assert!(texts[0].contains("파란고래로 정하자"), "{texts:?}");
    assert!(texts[1].contains("파란고래입니다"), "{texts:?}");
    assert_eq!(rig.items(LEGACY)[2].tool_name, DIVIDER_HARNESS_SWITCH);

    let wire = rig.prompt(LEGACY, "claude", "이름이 뭐였지?");
    assert!(wire.contains("파란고래"), "context missing: {wire}");
    assert!(!wire.contains("다른 봇의 비밀 대화"), "{wire}");
    assert!(!rig.rec(LEGACY).provider_handoff.unwrap().context_required);
}

#[test]
fn importing_twice_never_duplicates_rows_and_picks_up_later_turns() {
    let rig = Rig::new("twice");
    rig.write_transcript(NATIVE_ID, HISTORY);
    rig.bind_legacy(LEGACY, NATIVE_ID);
    rig.mgr
        .ensure_journal_session_for_binding(&rig.reg, &rig.bot, LEGACY, now_ms())
        .unwrap();
    // The PTY kept running after the row was created (e.g. a switch staged behind a busy turn).
    let mut longer = HISTORY.to_vec();
    longer.push(("user", "승격 뒤에 온 말"));
    rig.write_transcript(NATIVE_ID, &longer);

    rig.switch("claude");
    rig.switch("agy");
    rig.switch("claude");

    let texts = rig.texts(LEGACY);
    assert_eq!(count(&texts, "파란고래로 정하자"), 1, "{texts:?}");
    assert_eq!(count(&texts, "승격 뒤에 온 말"), 1, "{texts:?}");
}

#[test]
fn restarting_with_the_same_provider_resumes_the_native_conversation() {
    let rig = Rig::new("resume");
    fs::write(rig.state.join("agy.resumable"), "").unwrap();
    rig.write_transcript(NATIVE_ID, HISTORY);
    rig.bind_legacy(LEGACY, NATIVE_ID);
    let sid = rig.start(&[BOTS_STRUCTURED_CAPABILITY, BOTS_REUSE_HOME_CAPABILITY]);
    assert_eq!(sid, LEGACY, "Home reuse keeps the legacy session id");
    let res = rig.mgr.handle_rpc(
        &rig.reg,
        BotRpcRequest::RestartBotSession {
            bot_id: rig.bot.id.clone(),
            session_id: Some(LEGACY),
        },
    );
    assert!(
        matches!(&res, BotRpcResponse::SessionStarted { session_id, .. } if *session_id == LEGACY),
        "{res:?}"
    );

    let wire = rig.prompt(LEGACY, "agy", "이어서 하자");
    let log = rig.log("agy");
    assert!(
        log.lines()
            .any(|l| l.contains("session/load") && l.contains(NATIVE_ID)),
        "native resume must come first: {log}"
    );
    assert!(!log.contains("session/new"), "{log}");
    assert!(!wire.contains("파란고래"), "resume must not resend: {wire}");
}

#[test]
fn failed_native_resume_falls_back_to_the_journal_context() {
    let rig = Rig::new("resume-miss");
    rig.write_transcript(NATIVE_ID, HISTORY);
    rig.bind_legacy(LEGACY, NATIVE_ID);
    rig.start(&[BOTS_STRUCTURED_CAPABILITY, BOTS_REUSE_HOME_CAPABILITY]);

    let first = rig.prompt(LEGACY, "agy", "첫 질문");
    assert!(rig.log("agy").contains("session/new"));
    assert!(first.contains("파란고래"), "context missing: {first}");
}

#[test]
fn unreadable_history_leaves_a_visible_divider() {
    let rig = Rig::new("unreadable");
    rig.write_transcript(NATIVE_ID, HISTORY);
    fs::write(rig.transcript(NATIVE_ID), "broken\n").unwrap();
    rig.bind_legacy(LEGACY, NATIVE_ID);

    rig.switch("claude");

    let items = rig.items(LEGACY);
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(items.iter().all(|i| i.tool_name == DIVIDER_HARNESS_SWITCH));
    assert_eq!(items[0].text, super::UNREADABLE_LABEL);
}

#[test]
fn imported_history_masks_credentials_but_keeps_paths() {
    let rig = Rig::new("secrets");
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let said = format!("토큰은 {token} 이고 폴더는 /Users/someone/work 야");
    rig.write_transcript(NATIVE_ID, &[("user", &said)]);
    rig.bind_legacy(LEGACY, NATIVE_ID);

    rig.switch("claude");

    let texts = rig.texts(LEGACY);
    assert_eq!(count(&texts, &token), 0, "{texts:?}");
    assert_eq!(count(&texts, "/Users/someone/work"), 1, "{texts:?}");
}

#[test]
fn clear_and_new_chat_stay_empty() {
    let rig = Rig::new("clear");
    rig.write_transcript(NATIVE_ID, HISTORY);
    rig.bind_legacy(LEGACY, NATIVE_ID);

    let fresh = rig.start(&[BOTS_STRUCTURED_CAPABILITY]);
    assert_ne!(fresh, LEGACY, "a new chat never adopts the legacy Home");
    assert!(rig.texts(fresh).is_empty());

    let res = rig.mgr.handle_rpc(
        &rig.reg,
        BotRpcRequest::ClearBotChat {
            bot_id: rig.bot.id.clone(),
            session_id: LEGACY,
        },
    );
    assert!(matches!(res, BotRpcResponse::BotChatState(_)), "{res:?}");
    assert_eq!(rig.texts(LEGACY), ["Context cleared"]);
    rig.switch("claude");
    assert_eq!(count(&rig.texts(LEGACY), "파란고래"), 0);
    let wire = rig.prompt(LEGACY, "claude", "새로 시작");
    assert!(!wire.contains("파란고래"), "{wire}");

    let reset = rig.mgr.handle_rpc(
        &rig.reg,
        BotRpcRequest::ResetBotChat {
            bot_id: rig.bot.id.clone(),
            session_id: None,
        },
    );
    assert!(matches!(reset, BotRpcResponse::Ok), "{reset:?}");
    let home = rig.start(&[BOTS_STRUCTURED_CAPABILITY, BOTS_REUSE_HOME_CAPABILITY]);
    assert_ne!(home, LEGACY);
    assert!(rig.texts(home).is_empty());
}

#[test]
fn restart_right_after_a_rollover_does_not_bring_the_old_conversation_back() {
    let rig = Rig::new("rollover");
    fs::write(rig.state.join("agy.resumable"), "").unwrap();
    rig.write_transcript(NATIVE_ID, HISTORY);
    rig.bind_legacy(LEGACY, NATIVE_ID);
    rig.start(&[BOTS_STRUCTURED_CAPABILITY, BOTS_REUSE_HOME_CAPABILITY]);
    let before = rig.rec(LEGACY);
    assert!(!before.provider_handles.is_empty());
    rig.mgr
        .journal()
        .commit_rollover(
            &CommitRolloverParams {
                session_id: LEGACY,
                expected_runtime_fence: before.runtime_fence,
                exclude_from_seq: None,
                trigger_reason: EpisodeTriggerReason::ContextLimit,
                summary_text: "summary".to_owned(),
                divider_title: "Rolled over".to_owned(),
                context_usage_pct: None,
            },
            now_ms(),
        )
        .unwrap();

    let res = rig.mgr.handle_rpc(
        &rig.reg,
        BotRpcRequest::RestartBotSession {
            bot_id: rig.bot.id.clone(),
            session_id: Some(LEGACY),
        },
    );

    assert!(
        matches!(res, BotRpcResponse::SessionStarted { .. }),
        "{res:?}"
    );
    let after = rig.rec(LEGACY);
    assert!(after.provider_handles.is_empty(), "{after:?}");
    assert!(after.provider_handoff.is_none(), "{after:?}");
}
