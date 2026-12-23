use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::TestAppContext;

use super::*;
use crate::shell::tests::{open, state_path};

#[gpui::test]
fn close_does_not_wait_for_creation_lock_and_keeps_late_cleanup(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("close-contended-create"));
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let creation = view.update(cx, |shell, _| {
        let recorded = requests.clone();
        shell.close_call = Some(Arc::new(move |request| {
            recorded.lock().unwrap().push(request.clone());
            Ok(Reply::Closed)
        }));
        let pane = shell.layout.active_tab().focused;
        let live = Live::new(Task::ready(()));
        Creation::publish(&live.creation, krill_proto::SessionId(112));
        let creation = live.creation.clone();
        shell.live.insert(pane, live);
        creation
    });
    let (started, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let owner = std::thread::spawn(move || {
        let _guard = creation.lock().unwrap();
        started.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(2)).ok();
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    let began = Instant::now();
    view.update(cx, |shell, cx| {
        let pane = shell.layout.active_tab().focused;
        shell.do_close_pane(pane, cx);
        shell.change(true, cx, Layout::new_tab);
    });
    let elapsed = began.elapsed();
    release.send(()).ok();
    owner.join().unwrap();
    assert!(
        elapsed < Duration::from_secs(1),
        "UI waited for creation lock: {elapsed:?}"
    );
    cx.run_until_parked();
    assert_eq!(
        *requests.lock().unwrap(),
        vec![Request::Close {
            session: krill_proto::SessionId(112)
        }]
    );
}

/// APP-RUNTIME-001: 발행된 세션 ID는 명시적으로 닫기 전까지 읽을 수 있고, 닫힌 뒤에는 돌려주지 않는다.
#[test]
fn published_id_is_readable_until_explicit_close() {
    let creation = std::sync::Mutex::new(Creation::default());
    assert_eq!(Creation::published(&creation), None);
    assert!(Creation::publish(&creation, krill_proto::SessionId(5)));
    assert_eq!(
        Creation::published(&creation),
        Some(krill_proto::SessionId(5))
    );
    assert_eq!(
        creation.lock().unwrap().close(),
        Some(krill_proto::SessionId(5))
    );
    assert_eq!(Creation::published(&creation), None);
    assert!(!Creation::publish(&creation, krill_proto::SessionId(6)));
}

/// DAEMON-5: Closing a tab/pane bound to a live bot session (whether secondary chat via
/// `do_close_pane` or Home Chat via layout removal) must detach without sending `Request::Close`
/// to the daemon (which would kill the bot session and erase its runtime binding), while closing
/// a regular non-bot session still sends `Request::Close`.
#[gpui::test]
fn daemon5_closing_bot_bound_tab_detaches_without_sending_request_close(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotConfig, BotId, BotSessionKind, BotSessionSummary};

    let (view, cx) = open(cx, state_path("daemon5-close-bot-detach"));
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let bot_home_sid = krill_proto::SessionId(210);
    let bot_chat_sid = krill_proto::SessionId(212);
    let regular_sid = krill_proto::SessionId(211);

    let (home_pane, chat_pane, regular_pane) = view.update(cx, |shell, cx| {
        let recorded = requests.clone();
        shell.close_call = Some(Arc::new(move |request| {
            recorded.lock().unwrap().push(request.clone());
            Ok(Reply::Closed)
        }));
        let cfg = BotConfig::new(
            BotId::new("bot-close-test").unwrap(),
            "Bot Close",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let home_summary = BotSessionSummary {
            session_id: bot_home_sid,
            bot_id: cfg.id.clone(),
            link_id: None,
            pid: 4200,
            live: true,
            working: false,
            label: "Bot Close".into(),
            created_at_ms: 1_700_000_000_001,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let chat_summary = BotSessionSummary {
            session_id: bot_chat_sid,
            bot_id: cfg.id.clone(),
            link_id: None,
            pid: 4201,
            live: true,
            working: false,
            label: "Secondary".into(),
            created_at_ms: 1_700_000_000_002,
            kind: BotSessionKind::Chat,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let row = krill_bots_ui::bots::rpc::sidebar_snapshot(
            &[cfg],
            &[],
            &[],
            &[home_summary, chat_summary],
        )
        .bots
        .remove(0);
        shell.apply_sidebar_state(0, vec![row], Vec::new(), cx);

        let home_pane = shell.layout.active_tab().focused;
        shell.layout.set_session(home_pane, bot_home_sid);
        let live_home = Live::new(Task::ready(()));
        Creation::publish(&live_home.creation, bot_home_sid);
        shell.live.insert(home_pane, live_home);

        shell.layout.new_tab();
        let chat_pane = shell.layout.active_tab().focused;
        shell.layout.set_session(chat_pane, bot_chat_sid);
        let live_chat = Live::new(Task::ready(()));
        Creation::publish(&live_chat.creation, bot_chat_sid);
        shell.live.insert(chat_pane, live_chat);

        shell.layout.new_tab();
        let regular_pane = shell.layout.active_tab().focused;
        shell.layout.set_session(regular_pane, regular_sid);
        let live_reg = Live::new(Task::ready(()));
        Creation::publish(&live_reg.creation, regular_sid);
        shell.live.insert(regular_pane, live_reg);

        // Keep a fourth tab open so closing doesn't close the window.
        shell.layout.new_tab();

        // 1. Close the secondary bot chat via `do_close_pane`: pane closes, NO Request::Close.
        shell.do_close_pane(chat_pane, cx);
        // 2. Remove the bot Home pane via layout change (e.g. split/workspace close):
        //    pane closes, NO Request::Close.
        shell.change(true, cx, |l| {
            l.activate(0);
            l.focus(home_pane);
            l.close_pane();
        });
        (home_pane, chat_pane, regular_pane)
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(!shell.layout.pane_exists(chat_pane));
        assert!(!shell.layout.pane_exists(home_pane));
        assert!(
            !shell
                .workspace_closing
                .contains(&(krill_app_core::hosts::HostId::Local, bot_home_sid)),
            "bot Home session must not enter workspace_closing on close"
        );
        assert!(
            !shell
                .workspace_closing
                .contains(&(krill_app_core::hosts::HostId::Local, bot_chat_sid)),
            "bot Chat session must not enter workspace_closing on close"
        );
    });
    assert!(
        requests.lock().unwrap().is_empty(),
        "closing bot-bound tabs must NOT send Request::Close, got {:?}",
        *requests.lock().unwrap()
    );

    // 3. Close the regular tab -> must still send Request::Close.
    view.update(cx, |shell, cx| {
        shell.do_close_pane(regular_pane, cx);
    });
    cx.run_until_parked();
    let close_requests: Vec<_> = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| matches!(r, Request::Close { .. }))
        .cloned()
        .collect();
    assert_eq!(
        close_requests,
        vec![Request::Close {
            session: regular_sid
        }]
    );
}
