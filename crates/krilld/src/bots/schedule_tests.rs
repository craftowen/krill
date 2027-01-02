//! Scheduled runs on the structured (zero-PTY) engine, driven by a fake `claude` over stdio.
//! No `krill-holder` is connected here, so any PTY spawn attempt fails the run.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::time::Instant;

use krill_proto::bots::{BotScheduleConfig, BotScheduleUpcoming, CreateBotParams};

use super::*;

/// Logs its argv and every user prompt, then acts on the prompt's first word.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, sys

here = os.path.dirname(os.path.abspath(__file__))
def log(name, text):
    with open(os.path.join(here, name), "a") as f:
        f.write(text + "\n")
def out(v):
    sys.stdout.write(json.dumps(v) + "\n")
    sys.stdout.flush()

if "--version" in sys.argv[1:]:
    print("2.1.299 (Claude Code)")
    sys.exit(0)
log("argv.log", " ".join(a for a in sys.argv[1:] if "\n" not in a))

for raw in sys.stdin:
    if not raw.strip():
        continue
    msg = json.loads(raw)
    if msg.get("type") == "control_request":
        body = {"capabilities": [], "models": []} if msg["request"]["subtype"] == "initialize" else {}
        out({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": body}})
    elif msg.get("type") == "user":
        text = msg["message"]["content"][0]["text"]
        log("prompts.log", text)
        word = text.split()[0]
        if word == "HANG":
            continue
        if word == "CRASH":
            sys.exit(3)
        if word == "FAIL":
            out({"type": "result", "subtype": "error_during_execution", "is_error": True, "errors": ["fake turn failure"]})
            continue
        reply = "Nothing new.\n[[KRILL_QUIET]]" if word == "QUIET" else "Report: " + text
        out({"type": "assistant", "message": {"id": "msg-" + msg["uuid"], "content": [{"type": "text", "text": reply}]}})
        out({"type": "result", "subtype": "success", "is_error": False})
"#;

pub(super) struct Fixture {
    pub state: PathBuf,
    pub reg: Arc<Registry>,
}

impl Fixture {
    fn new(label: &str) -> Self {
        Self::with_fake(label, FAKE_CLAUDE)
    }

    /// `script` stands in for the `claude` binary.
    pub fn with_fake(label: &str, script: &str) -> Self {
        let state = std::env::temp_dir().join(format!(
            "krilld-sched-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::remove_dir_all(&state).ok();
        fs::create_dir_all(state.join("fake")).unwrap();
        let bin = state.join("fake/claude");
        fs::write(&bin, script).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let reg = Self::boot(&state);
        Self { state, reg }
    }

    fn boot(state: &Path) -> Arc<Registry> {
        let reg = Arc::new(Registry::new(None, Some(state)));
        reg.bind_self_arc();
        reg.bots()
            .unwrap()
            .set_structured_binary_override_for_test("claude", Some(state.join("fake/claude")));
        reg
    }

    /// Stops the daemon side and boots a new one on the same state directory.
    pub fn restart(&mut self) {
        self.mgr().shutdown();
        self.reg = Self::boot(&self.state);
        self.mgr().boot_recover(&self.reg);
    }

    pub fn mgr(&self) -> &Arc<BotsManager> {
        self.reg.bots().unwrap()
    }

    fn bot_with(&self, scheds: Vec<BotScheduleConfig>) -> BotConfig {
        let bot = self.bot(krill_proto::agent::Permission::Yolo);
        self.update(&bot.id, Some(scheds), None);
        self.mgr().store().get_bot(&bot.id).unwrap().unwrap()
    }

    pub fn bot(&self, permission: krill_proto::agent::Permission) -> BotConfig {
        self.mgr()
            .store()
            .create_bot(
                CreateBotParams {
                    name: "Sched Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: Some(permission),
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap()
    }

    fn update(
        &self,
        bot_id: &BotId,
        schedules: Option<Vec<BotScheduleConfig>>,
        paused: Option<bool>,
    ) {
        let resp = self.mgr().handle_rpc(
            &self.reg,
            BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: bot_id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused,
                first_run_completed: None,
                notifications: None,
                schedules,
                look_around: None,
                memory_tidy: None,
                mcp_tools: None,
                can_orchestrate_bots: None,
            })),
        );
        assert!(matches!(resp, BotRpcResponse::Bot(_)), "{resp:?}");
    }

    fn prompts(&self) -> Vec<String> {
        fs::read_to_string(self.state.join("fake/prompts.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn last_argv(&self) -> String {
        fs::read_to_string(self.state.join("fake/argv.log"))
            .unwrap_or_default()
            .lines()
            .last()
            .unwrap_or_default()
            .to_owned()
    }

    fn upcoming(&self, bot: &BotConfig, sched_id: &str) -> BotScheduleUpcoming {
        let BotRpcResponse::Upcoming(up) = self.mgr().handle_rpc(
            &self.reg,
            BotRpcRequest::GetBotUpcoming {
                bot_id: bot.id.clone(),
            },
        ) else {
            panic!("expected Upcoming");
        };
        up.schedules.into_iter().find(|s| s.id == sched_id).unwrap()
    }

    fn stored(&self, bot: &BotConfig, sched_id: &str) -> BotScheduleConfig {
        let bot = self.mgr().store().get_bot(&bot.id).unwrap().unwrap();
        bot.schedules
            .into_iter()
            .find(|s| s.id == sched_id)
            .unwrap()
    }

    fn open_sessions(&self, bot: &BotConfig) -> Vec<journal::JournalSessionRecord> {
        self.mgr()
            .journal()
            .list_bot_sessions(Some(&bot.id), false)
            .unwrap()
    }

    fn run_now(&self, bot: &BotConfig, sched_id: &str) -> BotRpcResponse {
        self.mgr().handle_rpc(
            &self.reg,
            BotRpcRequest::RunScheduleNow {
                bot_id: bot.id.clone(),
                schedule_id: sched_id.to_owned(),
            },
        )
    }

    /// Fires the scheduler tick for epoch `minute` and waits for its launch threads to finish.
    pub fn tick(&self, minute: u64) {
        self.mgr().tick_periodic(
            &self.reg,
            UNIX_EPOCH + Duration::from_secs(minute.saturating_mul(60)),
        );
        wait("schedule launch", || {
            lock(&self.mgr().in_flight_schedules).is_empty()
        });
    }

    fn wait_idle(&self, sid: SessionId) {
        wait("turn end", || !self.mgr().runtime().turn_running(sid));
    }

    /// The live PTY conversation a pre-update daemon left behind for `sched`.
    fn insert_pty_session(
        &self,
        bot: &BotConfig,
        sid: SessionId,
        prompt: &str,
        running: bool,
    ) -> std::os::unix::net::UnixStream {
        let peer = self
            .reg
            .insert_dummy_session_for_test(sid, self.state.clone())
            .unwrap();
        peer.set_nonblocking(true).unwrap();
        lock(self.mgr().runtime.sessions_for_test()).insert(
            sid,
            runtime::BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Schedule,
                memory_snapshot: krill_proto::bots::MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: std::process::id(),
                label: "Sched Bot".to_owned(),
                label_source: runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: now_ms(),
                owner_turn_pending: running,
                last_prompt: Some(prompt.to_owned()),
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        peer
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.mgr().shutdown();
        fs::remove_dir_all(&self.state).ok();
    }
}

pub(super) fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn sched(id: &str, prompt: &str) -> BotScheduleConfig {
    BotScheduleConfig {
        id: id.to_owned(),
        name: id.to_owned(),
        cron: "* * * * *".to_owned(),
        prompt: prompt.to_owned(),
        enabled: true,
        timezone: None,
        once: false,
        run_at_ms: None,
        last_fired_ms: None,
    }
}

pub(super) fn this_minute() -> u64 {
    now_ms() / 60_000
}

#[test]
fn schedule_runs_structured_and_continues_across_idle_stop_and_restart() {
    let mut fx = Fixture::new("continue");
    let bot = fx.bot_with(vec![sched("daily", "report please")]);
    let minute = this_minute();

    fx.tick(minute);
    let open = fx.open_sessions(&bot);
    assert_eq!(open.len(), 1, "one fired schedule opens one session");
    let sid = open[0].session_id;
    assert_eq!(open[0].kind, BotSessionKind::Schedule);
    assert_eq!(open[0].engine_mode, BotEngineMode::Structured);
    fx.wait_idle(sid);
    assert_eq!(fx.prompts().len(), 1);
    assert!(fx.stored(&bot, "daily").last_fired_ms.is_some());
    assert_eq!(fx.upcoming(&bot, "daily").last_error, None);

    // The same minute never fires twice; the next one is the same conversation's next turn.
    fx.tick(minute);
    assert_eq!(fx.prompts().len(), 1);
    fx.tick(minute + 1);
    fx.wait_idle(sid);
    assert_eq!(fx.prompts().len(), 2);

    // Give the fake's conversation a transcript so waking it resumes rather than starts over.
    let native_id = fx.open_sessions(&bot)[0]
        .provider_handles
        .last()
        .expect("native handle")
        .native_id
        .clone();
    let account = fx.state.join("claude-home");
    fs::create_dir_all(account.join("projects/p")).unwrap();
    fs::write(
        account.join(format!("projects/p/{native_id}.jsonl")),
        "{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n",
    )
    .unwrap();
    fx.mgr()
        .journal()
        .update_session_options(
            sid,
            FieldPatch::Unchanged,
            FieldPatch::Unchanged,
            None,
            FieldPatch::Set(account.to_string_lossy().into_owned()),
            now_ms(),
        )
        .unwrap();

    // Idle stop: no child process left, the next firing wakes the same session.
    fx.mgr()
        .set_idle_stop_override_for_test(IdleStopTestOverride::After(Duration::ZERO));
    assert_eq!(
        fx.mgr().maybe_evict_idle_structured_sessions(now_ms()),
        vec![sid]
    );
    fx.mgr()
        .set_idle_stop_override_for_test(IdleStopTestOverride::Never);
    fx.tick(minute + 2);
    fx.wait_idle(sid);
    assert_eq!(fx.prompts().len(), 3);
    assert!(
        fx.last_argv().contains(&format!("--resume {native_id}")),
        "{}",
        fx.last_argv()
    );

    // krilld restart: a claimed minute stays claimed and the conversation carries on.
    fx.restart();
    fx.tick(minute + 2);
    assert_eq!(fx.prompts().len(), 3);
    fx.tick(minute + 3);
    fx.wait_idle(sid);
    assert_eq!(fx.prompts().len(), 4);
    let open = fx.open_sessions(&bot);
    assert_eq!(open.len(), 1, "no second session after a restart");
    assert_eq!(open[0].session_id, sid);
}

#[test]
fn schedule_overlap_pause_and_once_hold_on_structured() {
    let fx = Fixture::new("overlap");
    let mut once = sched("once", "one shot");
    once.cron = String::new();
    once.once = true;
    once.run_at_ms = Some(1_000);
    let bot = fx.bot_with(vec![sched("slow", "HANG forever")]);
    let minute = this_minute();

    // Still on its last turn: the next minute is skipped, and Run now says so.
    fx.tick(minute);
    assert!(fx.upcoming(&bot, "slow").running);
    fx.tick(minute + 1);
    assert_eq!(fx.prompts().len(), 1);
    assert_eq!(fx.open_sessions(&bot).len(), 1);
    match fx.run_now(&bot, "slow") {
        BotRpcResponse::Error(msg) => assert!(msg.contains("already running"), "{msg}"),
        other => panic!("expected already running, got {other:?}"),
    }

    // A one-shot fires once and turns itself off.
    fx.update(&bot.id, Some(vec![once]), None);
    fx.tick(minute + 2);
    assert!(!fx.stored(&bot, "once").enabled);
    fx.tick(minute + 3);
    assert_eq!(
        fx.prompts().iter().filter(|p| *p == "one shot").count(),
        1,
        "{:?}",
        fx.prompts()
    );

    // Paused: refused with a stored reason, nothing opened or sent.
    let before = (fx.prompts().len(), fx.open_sessions(&bot).len());
    fx.update(&bot.id, None, Some(true));
    assert!(matches!(
        fx.run_now(&bot, "once"),
        BotRpcResponse::SessionRefused(_)
    ));
    assert!(fx.upcoming(&bot, "once").last_refusal.is_some());
    assert_eq!(before, (fx.prompts().len(), fx.open_sessions(&bot).len()));
}

#[test]
fn schedule_turn_errors_are_recorded_and_cleared_by_the_next_run() {
    let fx = Fixture::new("errors");
    let bot = fx.bot_with(vec![sched("fail", "FAIL now"), sched("crash", "CRASH now")]);
    let minute = this_minute();

    fx.tick(minute);
    wait("turn failure on the schedule", || {
        fx.upcoming(&bot, "fail")
            .last_error
            .is_some_and(|e| e.contains("fake turn failure"))
    });
    wait("agent exit on the schedule", || {
        fx.upcoming(&bot, "crash").last_error.is_some()
    });
    assert!(!fx.upcoming(&bot, "crash").running);

    let sessions = fx.open_sessions(&bot).len();
    fx.update(
        &bot.id,
        Some(vec![sched("fail", "fine now"), sched("crash", "fine now")]),
        None,
    );
    fx.tick(minute + 1);
    wait("both schedules idle", || {
        !fx.upcoming(&bot, "fail").running && !fx.upcoming(&bot, "crash").running
    });
    assert_eq!(fx.upcoming(&bot, "fail").last_error, None);
    assert_eq!(fx.upcoming(&bot, "crash").last_error, None);
    assert_eq!(
        fx.open_sessions(&bot).len(),
        sessions,
        "a failed turn keeps its conversation"
    );
}

#[test]
fn failed_schedule_delivery_leaves_no_session_and_does_not_refire() {
    let fx = Fixture::new("undelivered");
    let bot = fx.bot_with(vec![sched("daily", "report please")]);
    let minute = this_minute();
    let real = fx.state.join("fake/claude");
    fx.mgr()
        .set_structured_binary_override_for_test("claude", Some(fx.state.join("missing")));

    fx.tick(minute);
    assert!(fx.open_sessions(&bot).is_empty(), "no empty session stays");
    assert!(lock(&fx.mgr().active_cron_sessions).is_empty());
    assert!(fx.upcoming(&bot, "daily").last_error.is_some());
    assert_eq!(fx.stored(&bot, "daily").last_fired_ms, None);

    // The failed minute stays spent; the next one starts clean.
    fx.mgr()
        .set_structured_binary_override_for_test("claude", Some(real));
    fx.tick(minute);
    assert!(fx.prompts().is_empty());
    fx.tick(minute + 1);
    let open = fx.open_sessions(&bot);
    assert_eq!(open.len(), 1);
    fx.wait_idle(open[0].session_id);
    assert_eq!(fx.prompts().len(), 1);
    assert_eq!(fx.upcoming(&bot, "daily").last_error, None);

    // A known conversation that cannot wake keeps its session and reports the failure.
    fx.mgr()
        .structured()
        .stop_session(open[0].session_id, Duration::from_secs(2));
    fx.mgr()
        .set_structured_binary_override_for_test("claude", Some(fx.state.join("missing")));
    fx.tick(minute + 2);
    assert_eq!(fx.open_sessions(&bot).len(), 1);
    assert!(fx.upcoming(&bot, "daily").last_error.is_some());
    assert_eq!(fx.prompts().len(), 1);

    // Without a structured engine the PTY fallback still defers the minute until a holder is back.
    fx.mgr().structured_bin_overrides.lock().unwrap().clear();
    fx.mgr().clear_active_cron_sessions_for_bot(&bot.id);
    let sched = fx.stored(&bot, "daily");
    let err = fx
        .mgr()
        .run_schedule(&fx.reg, &bot.id, &sched, Some(minute + 3))
        .unwrap_err();
    assert!(err.message().contains("krill-holder"), "{}", err.message());
    assert!(
        fx.mgr()
            .scheduler_state
            .try_claim_cron_minute(&bot.id, "daily", minute + 3)
            .unwrap(),
        "a deferred minute is not claimed"
    );
}

#[test]
fn schedule_left_on_a_pty_by_an_older_daemon_is_finished_then_replaced() {
    use std::io::Read as _;

    let fx = Fixture::new("legacy-pty");
    let bot = fx.bot_with(vec![sched("daily", "report please")]);
    let minute = this_minute();
    let pty = SessionId(9_301);
    let mut peer = fx.insert_pty_session(&bot, pty, "report please", true);
    fx.mgr().adopt_schedule_sessions(&fx.reg);

    // Its turn is still running: no second run beside it.
    assert!(fx.upcoming(&bot, "daily").running);
    fx.tick(minute);
    assert!(fx.prompts().is_empty());

    // Done: the next firing moves to a structured session and leaves the PTY alone.
    lock(fx.mgr().runtime.sessions_for_test())
        .get_mut(&pty)
        .unwrap()
        .owner_turn_pending = false;
    fx.tick(minute + 1);
    let sid = lock(&fx.mgr().active_cron_sessions)[&(bot.id.clone(), "daily".to_owned())];
    assert_ne!(sid, pty);
    fx.wait_idle(sid);
    assert_eq!(fx.prompts().len(), 1);
    assert!(fx.reg.is_bot_session_live(pty), "the old PTY stays alive");
    let mut buf = [0_u8; 64];
    assert_eq!(
        peer.read(&mut buf).unwrap_err().kind(),
        io::ErrorKind::WouldBlock,
        "nothing is typed into the old PTY"
    );

    // A conversation the owner moved to a terminal keeps getting its turns there.
    let own = SessionId(9_302);
    let _own_peer = fx.insert_pty_session(&bot, own, "report please", false);
    let mgr = fx.mgr();
    mgr.ensure_journal_session_for_binding(&fx.reg, &bot, own, now_ms())
        .unwrap();
    assert!(!mgr.is_pty_takeover(own));
    mgr.journal()
        .update_session_lifecycle(
            own,
            Some(BotEngineMode::Pty),
            BotSessionLifecycle::PtyTakeover,
            FieldPatch::Unchanged,
            now_ms(),
        )
        .unwrap();
    lock(&mgr.active_cron_sessions).insert((bot.id.clone(), "daily".to_owned()), own);
    fx.tick(minute + 2);
    assert_eq!(fx.prompts().len(), 1);
    assert_eq!(
        lock(&mgr.active_cron_sessions).get(&(bot.id.clone(), "daily".to_owned())),
        Some(&own)
    );
}

#[test]
fn schedule_replies_push_unless_quiet() {
    use crate::mobile::push::test_support::{
        decrypt_aes128gcm_for_test, generate_test_subscriber_keys, spawn_mock_push_server,
    };
    use crate::mobile::push::{PushCategory, PushNotification, WebPushService};

    let fx = Fixture::new("push");
    let push = Arc::new(WebPushService::new_for_test(Some(&fx.state), true));
    fx.reg.init_web_push_for_test(Arc::clone(&push));
    let bot = fx.bot_with(vec![sched("daily", "QUIET check")]);
    let (ua_priv, ua_pub, auth, keys) = generate_test_subscriber_keys();
    let (url, captured, server) = spawn_mock_push_server(vec![201]);
    push.subscribe("dev", &format!("{url}/push/dev"), &keys, None)
        .unwrap();
    let minute = this_minute();

    fx.tick(minute);
    let sid = fx.open_sessions(&bot)[0].session_id;
    fx.wait_idle(sid);
    fx.update(&bot.id, Some(vec![sched("daily", "loud check")]), None);
    fx.tick(minute + 1);
    wait("the loud reply's push", || server.is_finished());
    server.join().unwrap();

    // The one request the server saw is the loud reply, so the quiet one never pushed.
    let reqs = captured.lock().unwrap().clone();
    let plain = decrypt_aes128gcm_for_test(&reqs[0].body, ua_priv, &ua_pub, &auth);
    let sent: PushNotification = serde_json::from_slice(&plain).unwrap();
    assert_eq!(sent.category, PushCategory::BotReply);
    assert_eq!(sent.body, "Report: loud check");
    assert_eq!(sent.session_id, Some(sid.0));
    push.shutdown();
}
