//! Polling must not depend on terminal redraws or hide transport failures.
#![cfg(unix)]
use super::*;
use crate::shell::tests::{open, state_path};
use std::sync::atomic::{AtomicUsize, Ordering};

#[gpui::test]
fn chat_retries_without_terminal_output_and_recovers_from_poll_failure(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("chat-idle-retry"));
    let calls = Arc::new(AtomicUsize::new(0));
    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(992));
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        let recorded = calls.clone();
        shell.chat.poll_call = Some(Arc::new(move |request| {
            let Request::AgentHistory(Action::ChatPoll { offset, .. }) = request else {
                panic!("expected ChatPoll");
            };
            let call = recorded.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            // The first retry still has no hook binding. A later transcript flush
            // becomes visible with no PTY frames, user clicks, or tab changes.
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "codex".into(),
                    session_id: "idle-conversation".into(),
                    transcript_path: "/external/rollout.jsonl".into(),
                    bound: call >= 2,
                    next_offset: if call >= 2 { 64 } else { 0 },
                    items: if call == 2 {
                        assert_eq!(*offset, 0);
                        vec![ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "Loaded after flush".into(),
                            ..Default::default()
                        }]
                    } else {
                        Vec::new()
                    },
                    ..Default::default()
                },
            )))
        }));
        shell.toggle_chat_view(cx);
    });
    cx.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(cx.debug_bounds("chat-poll-error").is_some());
    for _ in 0..2 {
        cx.executor().advance_clock(Duration::from_millis(800));
        cx.run_until_parked();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(cx.debug_bounds("chat-poll-error").is_none());
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(992))];
        assert!(log.bound);
        assert_eq!(log.offset, 64);
        assert_eq!(log.items[0].text, "Loaded after flush");
    });
    view.update(cx, super::super::Shell::toggle_chat_view);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    view.read_with(cx, |shell, _| assert!(shell.chat.poll_timer.is_none()));
}

#[gpui::test]
fn chat_switch_moves_focus_and_feed_click_keeps_input_out_of_terminal(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::Focusable as _;
    let (view, cx) = open(cx, state_path("chat-toggle-focus"));
    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(994));
        cx.notify();
    });
    cx.run_until_parked();
    crate::shell::tests::pick_overflow(cx, "down enter");
    cx.update(|window, cx| {
        view.read_with(cx, |shell, cx| {
            assert!(shell.is_active_chat_view());
            assert!(
                shell.chat.inputs[&local_key(SessionId(994))]
                    .0
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
    });
    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let feed = overlay.origin + gpui::point(gpui::px(40.0), gpui::px(80.0));
    cx.simulate_click(feed, gpui::Modifiers::default());
    cx.simulate_keystrokes("h e l l o");
    cx.run_until_parked();
    view.read_with(cx, |shell, cx| {
        assert_eq!(
            shell.chat.inputs[&local_key(SessionId(994))]
                .0
                .read(cx)
                .value()
                .as_ref(),
            "hello"
        );
    });
    let term = cx.debug_bounds("chat-switch-terminal").unwrap().center();
    cx.simulate_click(term, gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.read_with(cx, |shell, _| {
            assert!(!shell.is_active_chat_view());
            assert!(shell.focus.is_focused(window));
        });
    });
    crate::shell::tests::pick_overflow(cx, "down enter");
    cx.simulate_keystrokes("space a g a i n");
    view.read_with(cx, |shell, cx| {
        assert_eq!(
            shell.chat.inputs[&local_key(SessionId(994))]
                .0
                .read(cx)
                .value()
                .as_ref(),
            "hello again"
        );
    });
}

#[gpui::test]
fn chat_opens_on_the_newest_rows_and_adds_older_ones_above(cx: &mut gpui::TestAppContext) {
    let (view, cx) = open(cx, state_path("chat-tail-first"));
    let page = |texts: &[&str], start: u64, has_earlier: bool, next_offset: u64| {
        // Same shape as the daemon's `chat_page_value`, including its per-item `at`.
        let mut data = serde_json::to_value(ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "tail".into(),
            transcript_path: "/external/tail.jsonl".into(),
            bound: true,
            next_offset,
            items: texts
                .iter()
                .map(|text| ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: (*text).to_owned(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })
        .unwrap();
        for item in data["items"].as_array_mut().unwrap() {
            item["at"] = "2026-11-01T00:00:00Z".into();
        }
        data["page_start"] = start.into();
        data["has_earlier"] = has_earlier.into();
        serde_json::json!({"ok":true,"data":data}).to_string()
    };
    let polled_from = Arc::new(std::sync::Mutex::new(Vec::new()));
    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(993));
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        let recorded = polled_from.clone();
        let wf_recorded = polled_from.clone();
        shell.chat.poll_call = Some(Arc::new(move |request| {
            let Request::AgentHistory(Action::ChatPoll { offset, .. }) = request else {
                panic!("expected ChatPoll");
            };
            recorded.lock().unwrap().push(*offset);
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "tail".into(),
                    transcript_path: "/external/tail.jsonl".into(),
                    bound: true,
                    next_offset: *offset,
                    ..Default::default()
                },
            )))
        }));
        shell.chat.workflow_call = Some(Arc::new(move |raw| {
            let request: serde_json::Value = serde_json::from_str(raw).unwrap();
            if request["action"] != "chat_poll" {
                return Ok(r#"{"ok":true,"data":{}}"#.to_owned());
            }
            if request["latest"] == true {
                return Ok(match request["end_offset"].as_u64() {
                    None => page(&["newest"], 900, true, 1_000),
                    Some(900) => page(&["older"], 0, false, 900),
                    other => panic!("unexpected boundary {other:?}"),
                });
            }
            let offset = request["offset"].as_u64().unwrap();
            wf_recorded.lock().unwrap().push(offset);
            Ok(page(&[], offset, false, offset))
        }));
        shell.toggle_chat_view(cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(993))];
        let texts: Vec<_> = log.items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(texts, ["older", "newest"]);
        assert_eq!(
            log.offset, 1_000,
            "the live poll resumes after the tail page"
        );
        assert_eq!(log.earlier, None);
    });
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(
        *polled_from.lock().unwrap(),
        [1_000],
        "never read from byte 0"
    );
}

#[gpui::test]
fn prepended_rows_keep_the_rows_on_screen_in_place(cx: &mut gpui::TestAppContext) {
    let make_items = |n: usize| -> Vec<Arc<ChatItem>> {
        (0..n)
            .map(|i| {
                Arc::new(ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: format!("msg {i}"),
                    ..Default::default()
                })
            })
            .collect()
    };
    let initial = Arc::new(work_run::DisplayFeed::project(1_000, &make_items(100)));
    let state = gpui::ListState::new(initial.len(), gpui::ListAlignment::Bottom, gpui::px(0.));
    state.scroll_to(gpui::ListOffset {
        item_ix: 40,
        offset_in_item: gpui::px(0.),
    });
    let mut list = ChatList {
        host: local_key(SessionId(1)).0,
        scroll_obs: ChatList::test_scroll_obs(&initial),
        feed: initial,
        layout_revision: 0,
        epoch: 1,
        binding_epoch: 0,
        pending_len: 0,
        pending_rev: 0,
        state: state.clone(),
        live_header: std::rc::Rc::default(),
    };
    let prepended = Arc::new(work_run::DisplayFeed::project(990, &make_items(110)));
    cx.update(|_| {
        list.sync(&prepended, 0, 0, 0, 1, 0);
    });
    assert_eq!(state.logical_scroll_top().item_ix, 50);
    assert_eq!(state.item_count(), 110);
}

#[gpui::test]
fn chat_poll_reads_composer_meta_from_the_transcript(cx: &mut gpui::TestAppContext) {
    let dir = std::env::temp_dir().join(format!("krill-chat-meta-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("session.jsonl");
    std::fs::write(
        &transcript,
        "{\"message\":{\"model\":\"claude-meta-test\",\"usage\":{\"input_tokens\":1}}}\n",
    )
    .unwrap();
    let transcript = transcript.to_string_lossy().into_owned();
    let (view, cx) = open(cx, state_path("chat-poll-meta"));
    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(993));
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.poll_call = Some(Arc::new(move |_| {
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "meta-session".into(),
                    transcript_path: transcript.clone(),
                    bound: true,
                    next_offset: 64,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "hi".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )))
        }));
        shell.toggle_chat_view(cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(993))];
        assert_eq!(log.meta.model.as_deref(), Some("claude-meta-test"));
    });
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn parse_transcript_record_extracts_pi_model_and_thinking_level() {
    let mut meta = ComposerMeta::default();
    parse_transcript_record(
        &serde_json::json!({
            "type": "model_change",
            "provider": "opengateway",
            "modelId": "deepseek/deepseek-v4.1-flash-ultrafast"
        }),
        &mut meta,
    );
    parse_transcript_record(
        &serde_json::json!({
            "type": "thinking_level_change",
            "thinkingLevel": "medium"
        }),
        &mut meta,
    );
    assert_eq!(
        meta.model.as_deref(),
        Some("deepseek/deepseek-v4.1-flash-ultrafast")
    );
    assert_eq!(meta.effort.as_deref(), Some("medium"));

    parse_transcript_record(
        &serde_json::json!({
            "type": "message",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "thinkingLevel": "high"
            }
        }),
        &mut meta,
    );
    assert_eq!(meta.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(meta.effort.as_deref(), Some("high"));
}

#[gpui::test]
fn work_run_list_sync_preserves_anchor_across_boundary_prepend_head_drain_and_tail_growth(
    cx: &mut gpui::TestAppContext,
) {
    let item = |kind: ChatItemKind, text: &str| ChatItem {
        kind,
        text: text.to_owned(),
        ..Default::default()
    };
    let mut log = SessionChatLog {
        base_index: 1_000,
        epoch: 1,
        items: vec![
            Arc::new(item(ChatItemKind::ToolCall, "read a.rs")),
            Arc::new(item(ChatItemKind::ToolResult, "contents a")),
            Arc::new(item(ChatItemKind::Assistant, "answer 1")),
            Arc::new(item(ChatItemKind::User, "anchor user message")),
            Arc::new(item(ChatItemKind::Assistant, "answer 2\ndetail")),
            Arc::new(item(ChatItemKind::ToolCall, "read b.rs")),
        ],
        ..Default::default()
    };
    let feed = log.display_feed();
    assert_eq!(feed.len(), 5);
    log.toggle_run(feed.rows()[0].span());
    assert!(log.is_run_expanded(feed.rows()[0].span()));
    log.toggle_run(feed.rows()[4].span());
    assert!(log.is_run_expanded(feed.rows()[4].span()));

    let state = gpui::ListState::new(feed.len(), gpui::ListAlignment::Bottom, gpui::px(0.));
    state.scroll_to(gpui::ListOffset {
        item_ix: 2,
        offset_in_item: gpui::px(0.),
    });
    let mut list = ChatList {
        host: local_key(SessionId(1)).0,
        scroll_obs: ChatList::test_scroll_obs(&feed),
        feed,
        layout_revision: log.layout_revision,
        epoch: log.epoch,
        binding_epoch: log.binding_epoch,
        pending_len: 0,
        pending_rev: 0,
        state: state.clone(),
        live_header: std::rc::Rc::default(),
    };
    assert!(list.near_top(log.base_index, 4));
    assert!(!list.near_top(log.base_index, 3));

    log.append_and_trim(
        vec![
            item(ChatItemKind::ToolResult, "contents b"),
            item(ChatItemKind::Reasoning, "checking"),
            item(ChatItemKind::ToolCall, "read c.rs"),
        ],
        1_000,
    );
    log.revision = log.revision.wrapping_add(1);
    let tail_grown = log.display_feed();
    assert_eq!(tail_grown.len(), 5);
    cx.update(|_| {
        list.sync(
            &tail_grown,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert_eq!(state.item_count(), 5);
    assert_eq!(state.logical_scroll_top().item_ix, 2);

    log.prepend_earlier(
        vec![
            item(ChatItemKind::User, "older question"),
            item(ChatItemKind::ToolCall, "earlier tool merged into front run"),
        ],
        None,
    );
    let merged = log.display_feed();
    assert_eq!(merged.len(), 6);
    assert_eq!(merged.rows()[1].span().range(), 999..1_002);
    assert!(log.is_run_expanded(merged.rows()[1].span()));
    cx.update(|_| {
        list.sync(
            &merged,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert_eq!(state.item_count(), 6);
    assert_eq!(state.logical_scroll_top().item_ix, 3);

    log.append_and_trim(vec![item(ChatItemKind::Assistant, "final answer")], 9);
    log.revision = log.revision.wrapping_add(1);
    let drained = log.display_feed();
    assert_eq!(log.base_index, 1_001);
    assert_eq!(drained.rows()[0].span().range(), 1_001..1_002);
    assert!(
        log.is_run_expanded(drained.rows()[0].span()),
        "partially drained front WorkRun must keep its expanded state"
    );
    cx.update(|_| {
        list.sync(
            &drained,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert_eq!(state.logical_scroll_top().item_ix, 2);
    let Some(work_run::DisplayRow::Item {
        abs_idx,
        item: row_item,
    }) = drained.get(state.logical_scroll_top().item_ix)
    else {
        panic!("expected anchor row to remain DisplayRow::Item");
    };
    assert_eq!(*abs_idx, 1_003);
    assert_eq!(row_item.text, "anchor user message");

    log.append_and_trim(vec![item(ChatItemKind::Assistant, "later answer")], 4);
    let tail_drained = log.display_feed();
    assert_eq!(log.base_index, 1_007);
    assert_eq!(tail_drained.rows()[0].span().range(), 1_007..1_009);
    assert!(
        log.is_run_expanded(tail_drained.rows()[0].span()),
        "run expanded before tail growth keeps its open state after draining past its initial span"
    );
}

#[gpui::test]
fn load_earlier_chat_preserves_cursor_on_transient_error_and_retries(
    cx: &mut gpui::TestAppContext,
) {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail_flag = Arc::clone(&fail);
    let (view, cx) = open(cx, state_path("chat-earlier-retry"));
    let pane = view.read_with(cx, |s, _| s.layout.focused().unwrap());
    view.update(cx, |shell, cx| {
        shell.layout.set_session(pane, SessionId(994));
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.workflow_call = Some(Arc::new(move |req| {
            let v: serde_json::Value = serde_json::from_str(req).unwrap();
            if v.get("action").and_then(|a| a.as_str()) == Some("chat_poll")
                && v.get("latest").and_then(serde_json::Value::as_bool) == Some(true)
            {
                let is_before = v
                    .get("end_offset")
                    .and_then(serde_json::Value::as_u64)
                    .is_some();
                if is_before && fail_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(std::io::Error::other("transient network error"));
                }
                let mut data = serde_json::to_value(ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "tail".into(),
                    transcript_path: "/tmp/retry.jsonl".into(),
                    bound: true,
                    next_offset: 1_000,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: if is_before { "older ok" } else { "newest" }.into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .unwrap();
                data["page_start"] = if is_before { 0 } else { 500 }.into();
                data["has_earlier"] = (!is_before).into();
                return Ok(serde_json::json!({"ok":true,"data":data}).to_string());
            }
            Ok(serde_json::json!({"ok":true,"data":{}}).to_string())
        }));
        shell.toggle_chat_view(cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(994))];
        assert_eq!(
            log.earlier,
            Some(500),
            "transient failure must preserve earlier cursor"
        );
        assert_eq!(log.items.len(), 1);
    });

    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    cx.executor().advance_clock(Duration::from_secs(3));
    view.update(cx, |shell, cx| {
        shell.poll_session_chat(pane, SessionId(994), cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(994))];
        assert_eq!(log.earlier, None);
        assert_eq!(log.items.len(), 2);
        assert_eq!(log.items[0].text, "older ok");
    });
}

#[gpui::test]
fn active_chat_poll_interval_adapts_to_session_state(cx: &mut gpui::TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus};

    struct StateSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StateSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (view, cx) = open(cx, state_path("chat-poll-interval"));
    let pane = view.read_with(cx, |s, _| s.layout.focused().unwrap());
    let sid = SessionId(995);
    view.update(cx, |shell, _| {
        shell.layout.set_session(pane, sid);
    });
    view.read_with(cx, |shell, cx| {
        assert_eq!(
            shell.active_chat_poll_interval(cx),
            Duration::from_millis(800)
        );
    });

    for (state, expected_ms) in [
        (AgentState::Unknown, 800),
        (AgentState::Working, 250),
        (AgentState::Done, 1500),
        (AgentState::Waiting, 1500),
    ] {
        let snap = krill_app_core::sidebar::Snapshot {
            sessions: vec![krill_app_core::sidebar::Session {
                id: sid,
                status: AgentStatus {
                    state,
                    agent: "claude".into(),
                    ..AgentStatus::UNKNOWN
                },
                worktree: None,
                cwd: None,
                account: None,
            }],
            trees: BTreeMap::new(),
        };
        view.update(cx, |shell, cx| {
            shell.sidebar.update(cx, |sidebar, cx| {
                sidebar.connect_source(Arc::new(StateSource(snap)), cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |shell, cx| {
            assert_eq!(
                shell.active_chat_poll_interval(cx),
                Duration::from_millis(expected_ms),
                "unexpected interval for {state:?}"
            );
        });
    }

    view.update(cx, |shell, cx| {
        let key = (shell.layout.host(pane).clone(), sid);
        shell.chat.poll_failed.insert(key);
        assert_eq!(
            shell.active_chat_poll_interval(cx),
            Duration::from_millis(800)
        );
    });
}

#[gpui::test]
fn split_unfocused_chat_pane_keeps_polling_while_other_pane_focused(cx: &mut gpui::TestAppContext) {
    let (view, cx) = open(cx, state_path("chat-split-poll"));
    let polled_sessions = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&polled_sessions);
    let (chat_pane, term_pane) = view.update(cx, |shell, cx| {
        let chat_pane = shell.layout.focused().unwrap();
        shell.layout.set_session(chat_pane, SessionId(996));
        shell.layout.set_chat_view(chat_pane, true);
        shell.layout.split(krill_app_core::layout::Axis::Horizontal);
        let term_pane = shell.layout.focused().unwrap();
        shell.layout.set_session(term_pane, SessionId(997));
        shell.layout.set_chat_view(term_pane, false);
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.poll_call = Some(Arc::new(move |request| {
            let Request::AgentHistory(Action::ChatPoll { session, .. }) = request else {
                panic!("expected ChatPoll");
            };
            recorded.lock().unwrap().push(*session);
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: format!("split-{}", session.0),
                    transcript_path: "/fake/split.jsonl".into(),
                    bound: true,
                    next_offset: 32,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "streamed while unfocused".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )))
        }));
        shell.poll_visible_chats(cx);
        (chat_pane, term_pane)
    });
    cx.run_until_parked();
    assert_ne!(chat_pane, term_pane);
    assert_eq!(
        view.read_with(cx, |s, _| s.layout.focused()),
        Some(term_pane)
    );
    view.read_with(cx, |shell, _| {
        assert!(
            shell.chat.poll_timer.is_some(),
            "poll timer must stay active while an unfocused split Chat pane is visible"
        );
        let log = &shell.chat.logs[&local_key(SessionId(996))];
        assert_eq!(log.items[0].text, "streamed while unfocused");
    });
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
    assert!(
        polled_sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|&&sid| sid == SessionId(996))
            .count()
            >= 2,
        "unfocused split Chat pane must keep polling on timer ticks"
    );
}

#[gpui::test]
fn incremental_chat_poll_uses_json_with_at_and_falls_back_to_postcard(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("chat-incremental-json-at"));
    let fail_workflow = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_wf_ref = Arc::clone(&fail_workflow);
    let postcard_calls = Arc::new(AtomicUsize::new(0));
    let postcard_ref = Arc::clone(&postcard_calls);
    let make_json = |text: &str, at: &str, start: u64, next_offset: u64, latest: bool| {
        let mut data = serde_json::to_value(ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "inc-session".into(),
            transcript_path: "/external/inc.jsonl".into(),
            bound: true,
            next_offset,
            items: vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: text.to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        data["items"][0]["at"] = at.into();
        if latest {
            data["page_start"] = start.into();
            data["has_earlier"] = false.into();
        }
        serde_json::json!({"ok":true,"data":data}).to_string()
    };
    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(998));
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.poll_call = Some(Arc::new(move |request| {
            let Request::AgentHistory(Action::ChatPoll { offset, .. }) = request else {
                panic!("expected ChatPoll");
            };
            postcard_ref.fetch_add(1, Ordering::SeqCst);
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "inc-session".into(),
                    transcript_path: "/external/inc.jsonl".into(),
                    bound: true,
                    next_offset: *offset + 100,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "fallback postcard".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )))
        }));
        shell.chat.workflow_call = Some(Arc::new(move |raw| {
            let req: serde_json::Value = serde_json::from_str(raw).unwrap();
            if req["action"] != "chat_poll" {
                return Ok(r#"{"ok":true,"data":{}}"#.to_owned());
            }
            if req["latest"] == true {
                return Ok(make_json("seed", "2026-11-01T00:00:00Z", 0, 100, true));
            }
            if fail_wf_ref.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("workflow unavailable"));
            }
            let offset = req["offset"].as_u64().unwrap();
            assert_eq!(offset, 100);
            Ok(make_json(
                "incremental json",
                "2026-11-01T00:02:00Z",
                100,
                200,
                false,
            ))
        }));
        shell.toggle_chat_view(cx);
    });
    cx.run_until_parked();
    // Seeded via JSON tail poll.
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(998))];
        assert!(log.seeded);
        assert_eq!(log.items.len(), 1);
        assert_eq!(log.items[0].at, "2026-11-01T00:00:00Z");
    });
    assert_eq!(postcard_calls.load(Ordering::SeqCst), 0);

    // Next incremental poll uses JSON chat_poll and preserves `at`.
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(
        postcard_calls.load(Ordering::SeqCst),
        0,
        "seeded incremental poll should use JSON workflow chat_poll first"
    );
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(998))];
        assert_eq!(log.items.len(), 2);
        assert_eq!(log.items[1].text, "incremental json");
        assert_eq!(log.items[1].at, "2026-11-01T00:02:00Z");
        assert_eq!(log.offset, 200);
    });

    // When workflow_call fails, incremental poll falls back to postcard Action::ChatPoll.
    fail_workflow.store(true, Ordering::SeqCst);
    cx.executor().advance_clock(Duration::from_millis(800));
    cx.run_until_parked();
    assert_eq!(postcard_calls.load(Ordering::SeqCst), 1);
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SessionId(998))];
        assert_eq!(log.items.len(), 3);
        assert_eq!(log.items[2].text, "fallback postcard");
        assert_eq!(log.offset, 300);
    });
}

#[gpui::test]
fn apply_chat_tail_rebases_answered_and_submissions_to_chat_base_origin(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("chat-tail-rebase-answered"));
    let sid = SessionId(999);
    let key = local_key(sid);
    view.update(cx, |shell, _| {
        let page = ChatPage {
            start: 500,
            has_earlier: true,
            cleared_at_ms: None,
            snapshot: ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "tail-ans".into(),
                transcript_path: "/external/tail-ans.jsonl".into(),
                bound: true,
                next_offset: 900,
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::Question,
                        tool_id: "tool-q1".into(),
                        text: "Proceed?".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::ToolResult,
                        tool_id: "tool-q1".into(),
                        text: "Yes".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        };
        shell.apply_chat_tail(
            sid,
            krill_app_core::hosts::HostId::Local,
            page,
            None,
            krill_proto::control::AgentState::Done,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&key];
        assert_eq!(log.base_index, CHAT_BASE_ORIGIN);
        let expected_key = format!("tool-q1:{CHAT_BASE_ORIGIN}");
        assert!(
            log.answered.contains(&expected_key),
            "answered must be rebased to CHAT_BASE_ORIGIN, got {:?}",
            log.answered
        );
        assert!(!log.answered.contains("tool-q1:0"));
        assert!(matches!(
            log.submissions.get(&expected_key),
            Some(Submission::Confirmed)
        ));
        assert!(!log.submissions.contains_key("tool-q1:0"));
    });
}

#[gpui::test]
fn poll_failure_records_reason_updates_on_change_and_clears_on_recovery(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("chat-poll-failure-diagnostics"));
    let phase = Arc::new(AtomicUsize::new(0));
    let wf_phase = Arc::clone(&phase);
    let pc_phase = Arc::clone(&phase);
    let sid = SessionId(991);
    let key = local_key(sid);

    let pane = view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, sid);
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.workflow_call = Some(Arc::new(move |_| match wf_phase.load(Ordering::SeqCst) {
            0 => Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "tunnel closed",
            )),
            1 => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "read timed out",
            )),
            _ => Ok(serde_json::json!({
                "ok": true,
                "data": {
                    "agent": "agy",
                    "session_id": "rec-41932",
                    "transcript_path": "/fake/41932.jsonl",
                    "bound": true,
                    "next_offset": 128,
                    "page_start": 0,
                    "has_earlier": false,
                    "items": [{
                        "kind": "assistant",
                        "text": "recovered reply"
                    }]
                }
            })
            .to_string()),
        }));
        shell.chat.poll_call = Some(Arc::new(move |_| match pc_phase.load(Ordering::SeqCst) {
            0 => Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "tunnel closed",
            )),
            1 => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "read timed out",
            )),
            _ => Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "rec-41932".into(),
                    transcript_path: "/fake/41932.jsonl".into(),
                    bound: true,
                    next_offset: 128,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "recovered reply".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ))),
        }));
        shell.toggle_chat_view(cx);
        pane
    });
    cx.run_until_parked();

    view.read_with(cx, |shell, _| {
        assert!(shell.chat.poll_failed.contains(&key));
        let reason = shell
            .chat
            .poll_failure_reasons
            .get(&key)
            .expect("poll_failure_reasons must record first failure reason");
        assert!(
            reason.contains("UnexpectedEof"),
            "unexpected first reason: {reason}"
        );
    });

    // Change error kind and re-poll -> recorded reason updates.
    phase.store(1, Ordering::SeqCst);
    view.update(cx, |shell, cx| {
        shell.poll_session_chat(pane, sid, cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(shell.chat.poll_failed.contains(&key));
        let reason = shell
            .chat
            .poll_failure_reasons
            .get(&key)
            .expect("poll_failure_reasons must update on reason change");
        assert!(
            reason.contains("TimedOut"),
            "unexpected updated reason: {reason}"
        );
    });

    // Recover -> poll_failed and poll_failure_reasons both clear and items appear.
    phase.store(2, Ordering::SeqCst);
    view.update(cx, |shell, cx| {
        shell.poll_session_chat(pane, sid, cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(!shell.chat.poll_failed.contains(&key));
        assert!(!shell.chat.poll_failure_reasons.contains_key(&key));
        let log = &shell.chat.logs[&key];
        assert_eq!(log.items.last().unwrap().text, "recovered reply");
    });
}

#[gpui::test]
fn apply_chat_poll_does_not_set_unread_from_for_quiet_only_assistant_items(
    cx: &mut gpui::TestAppContext,
) {
    let view = cx.new(|cx| Shell::new(None, cx));
    let sid = SessionId(998);
    let key = local_key(sid);
    let make_snap = |offset: u64, items: Vec<ChatItem>| ChatPollSnapshot {
        agent: "claude".into(),
        session_id: "quiet-unread-sid".into(),
        transcript_path: "/fake/quiet-unread.jsonl".into(),
        bound: true,
        next_offset: offset,
        items,
        ..Default::default()
    };

    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, sid);
        // Initial bind with visible conversation.
        shell.apply_chat_poll_for_host(
            sid,
            key.0.clone(),
            make_snap(
                100,
                vec![
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "check status".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "initial reply".into(),
                        ..Default::default()
                    },
                ],
            ),
            None,
        );
        // Simulate scrolled-up chat list (not following tail).
        let feed = shell.chat.logs.get_mut(&key).unwrap().display_feed();
        let state = gpui::ListState::new(feed.len(), gpui::ListAlignment::Bottom, gpui::px(0.));
        state.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: gpui::px(0.),
        });
        assert!(!state.is_following_tail());
        shell.chat.lists.insert(
            (pane, sid),
            ChatList {
                host: key.0.clone(),
                scroll_obs: ChatList::test_scroll_obs(&feed),
                feed,
                layout_revision: 0,
                epoch: 1,
                binding_epoch: 0,
                pending_len: 0,
                pending_rev: 0,
                state,
                live_header: std::rc::Rc::default(),
            },
        );

        // Polling ONLY pure quiet assistant item(s) must NOT set unread_from.
        shell.apply_chat_poll_for_host(
            sid,
            key.0.clone(),
            make_snap(
                200,
                vec![
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "[[KRILL_QUIET]]".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "  [[KRILL_QUIET]]\n[[KRILL_QUIET]]  ".into(),
                        ..Default::default()
                    },
                ],
            ),
            None,
        );
        assert_eq!(
            shell.chat.logs[&key].unread_from, None,
            "quiet-only poll must not trigger unread divider"
        );

        // Polling quiet followed by visible assistant item sets unread_from to the visible item.
        shell.apply_chat_poll_for_host(
            sid,
            key.0.clone(),
            make_snap(
                300,
                vec![
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "[[KRILL_QUIET]]".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "Visible update.\n[[KRILL_QUIET]]".into(),
                        ..Default::default()
                    },
                ],
            ),
            None,
        );
        let log = shell.chat.logs.get_mut(&key).unwrap();
        assert_eq!(log.unread_from, Some(5));
        let feed = log.display_feed();
        assert!(matches!(
            feed.get(2),
            Some(work_run::DisplayRow::UnreadDivider { first_abs_idx: 5 })
        ));
        let Some(work_run::DisplayRow::Item { abs_idx: 5, item }) = feed.get(3) else {
            panic!("expected stripped visible assistant item after unread divider");
        };
        assert_eq!(item.text, "Visible update.");
        cx.notify();
    });
}

#[gpui::test]
fn b2_chat_list_sync_keeps_reader_anchor_across_straddling_fold_notes_and_turn_collapse(
    cx: &mut gpui::TestAppContext,
) {
    let item = |kind: ChatItemKind, text: &str| ChatItem {
        kind,
        text: text.to_owned(),
        ..Default::default()
    };
    let mut log = SessionChatLog {
        base_index: 1_000,
        epoch: 1,
        items: vec![
            Arc::new(item(ChatItemKind::ToolCall, "read a.rs")),
            Arc::new(item(ChatItemKind::ToolResult, "contents a")),
            Arc::new(item(ChatItemKind::Assistant, "straddling answer")),
            Arc::new(item(ChatItemKind::User, "second user prompt")),
            Arc::new(item(ChatItemKind::Assistant, "anchor reply")),
        ],
        ..Default::default()
    };
    log.set_turn_fold(Some((false, true)));
    let initial = log.display_feed();
    let anchor_ix = initial
        .rows()
        .iter()
        .position(|r| matches!(r, work_run::DisplayRow::Item { abs_idx: 1_004, .. }))
        .expect("anchor reply must be in initial feed");
    let state = gpui::ListState::new(initial.len(), gpui::ListAlignment::Bottom, gpui::px(320.));
    state.set_follow_mode(gpui::FollowMode::Tail);
    state.scroll_to(gpui::ListOffset {
        item_ix: anchor_ix,
        offset_in_item: gpui::px(12.),
    });
    assert!(!state.is_following_tail());

    let mut list = ChatList {
        host: local_key(SessionId(1)).0,
        scroll_obs: ChatList::test_scroll_obs(&initial),
        feed: initial,
        layout_revision: log.layout_revision,
        epoch: log.epoch,
        binding_epoch: log.binding_epoch,
        pending_len: 0,
        pending_rev: 0,
        state: state.clone(),
        live_header: std::rc::Rc::default(),
    };

    // (a) Prepending the older User prompt causes `fold_turns` to fold the straddling
    // work run (1000..1002) behind a TurnBar; reader must stay anchored on abs_idx 1004.
    log.prepend_earlier(vec![item(ChatItemKind::User, "first user prompt")], None);
    let after_prepend = log.display_feed();
    cx.update(|_| {
        list.sync(
            &after_prepend,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert!(!state.is_following_tail());
    let top = state.logical_scroll_top();
    assert!(
        matches!(
            after_prepend.get(top.item_ix),
            Some(work_run::DisplayRow::Item { abs_idx: 1_004, .. })
        ),
        "straddling prepend fold must keep reader anchored on abs_idx 1004, got {:?} at ix {}",
        after_prepend.get(top.item_ix),
        top.item_ix
    );
    assert_eq!(top.offset_in_item, gpui::px(12.));

    // (b) Inserting bot ItemNotes above the anchored row shifts its index without jumping viewport.
    let note = |at_ms: u64, title: &str| {
        Arc::new(work_run::ItemNote {
            at_ms,
            actor: work_run::NoteActor::Bot,
            action: work_run::NoteAction::Added,
            item_uid: Some(format!("uid-{at_ms}")),
            number: None,
            card: false,
            title: title.to_owned(),
            status: krill_proto::bots::BotItemStatus::Planned,
            detail: String::new(),
        })
    };
    assert!(log.set_item_notes(
        vec![note(1_000, "note 1"), note(1_500, "note 2")],
        vec![
            work_run::TurnStamp::time_only(3_000),
            work_run::TurnStamp::time_only(2_000),
        ],
    ));
    let after_notes = log.display_feed();
    let expected_notes_ix = after_notes
        .rows()
        .iter()
        .position(|r| matches!(r, work_run::DisplayRow::Item { abs_idx: 1_004, .. }))
        .unwrap();
    assert!(expected_notes_ix > top.item_ix);
    cx.update(|_| {
        list.sync(
            &after_notes,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert!(!state.is_following_tail());
    let top_after_notes = state.logical_scroll_top();
    assert_eq!(top_after_notes.item_ix, expected_notes_ix);
    assert_eq!(top_after_notes.offset_in_item, gpui::px(12.));

    // (c) Expanding and then collapsing an earlier turn above the viewport preserves anchor.
    assert!(log.toggle_turn(999));
    let after_expand = log.display_feed();
    cx.update(|_| {
        list.sync(
            &after_expand,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    let top_expanded = state.logical_scroll_top();
    assert!(matches!(
        after_expand.get(top_expanded.item_ix),
        Some(work_run::DisplayRow::Item { abs_idx: 1_004, .. })
    ));
    assert_eq!(top_expanded.offset_in_item, gpui::px(12.));

    assert!(log.toggle_turn(999));
    let after_collapse = log.display_feed();
    cx.update(|_| {
        list.sync(
            &after_collapse,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    let top_collapsed = state.logical_scroll_top();
    assert!(!state.is_following_tail());
    assert!(matches!(
        after_collapse.get(top_collapsed.item_ix),
        Some(work_run::DisplayRow::Item { abs_idx: 1_004, .. })
    ));
    assert_eq!(top_collapsed.offset_in_item, gpui::px(12.));
}

struct FixedHeightListHarness(gpui::ListState);

impl gpui::Render for FixedHeightListHarness {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::list(self.0.clone(), |_, _, _| {
            gpui::div().h(gpui::px(50.)).w_full().into_any_element()
        })
        .w_full()
        .h_full()
    }
}

#[gpui::test]
fn b3_tail_rev_tick_and_tail_append_do_not_remeasure_existing_rows_or_shift_scroll(
    cx: &mut gpui::TestAppContext,
) {
    let win = cx.add_empty_window();
    let mut log = SessionChatLog {
        base_index: 1_000,
        epoch: 1,
        items: (0..20)
            .map(|i| {
                Arc::new(ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: format!("msg {i}"),
                    ..Default::default()
                })
            })
            .collect(),
        ..Default::default()
    };
    let feed = log.display_feed();
    let state = gpui::ListState::new(feed.len() + 1, gpui::ListAlignment::Bottom, gpui::px(320.));
    state.set_follow_mode(gpui::FollowMode::Tail);
    state.scroll_to(gpui::ListOffset {
        item_ix: 5,
        offset_in_item: gpui::px(17.),
    });

    let view = win.update(|_, cx| cx.new(|_| FixedHeightListHarness(state.clone())));
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(400.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(
        state.bounds_for_item(5).is_some(),
        "item 5 must be measured after initial paint"
    );

    let mut list = ChatList {
        host: local_key(SessionId(1)).0,
        scroll_obs: ChatList::test_scroll_obs(&feed),
        feed: Arc::clone(&feed),
        layout_revision: log.layout_revision,
        epoch: log.epoch,
        binding_epoch: log.binding_epoch,
        pending_len: 1,
        pending_rev: 1,
        state: state.clone(),
        live_header: std::rc::Rc::default(),
    };

    // (a) 1s elapsed-time tick / streaming token changes `pending_rev` only.
    // Must remeasure ONLY the tail row (20..21), leaving item 5 measured & unshifted.
    win.update(|_, _| {
        list.sync(
            &feed,
            1,
            2,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert!(
        state.bounds_for_item(5).is_some(),
        "pending_rev tick must not invalidate measured height of existing feed row 5"
    );
    assert_eq!(state.logical_scroll_top().item_ix, 5);
    assert_eq!(state.logical_scroll_top().offset_in_item, gpui::px(17.));
    assert!(!state.is_following_tail());

    // (b) Pure tail append adds a new feed row without bumping `layout_revision`.
    // Must splice only at the tail, keeping row 5 measured & unshifted.
    log.append_and_trim(
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "new tail message".into(),
            ..Default::default()
        }],
        MAX_CHAT_KEPT,
    );
    log.revision = log.revision.wrapping_add(1);
    let next_feed = log.display_feed();
    win.update(|_, _| {
        list.sync(
            &next_feed,
            1,
            3,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    assert!(
        state.bounds_for_item(5).is_some(),
        "pure tail append must not invalidate measured height of existing feed row 5"
    );
    assert_eq!(state.logical_scroll_top().item_ix, 5);
    assert_eq!(state.logical_scroll_top().offset_in_item, gpui::px(17.));
    assert!(!state.is_following_tail());
    assert_eq!(state.item_count(), next_feed.len() + 1);
}

#[gpui::test]
fn b4_same_binding_reset_preserves_scrolled_up_anchor_and_avoids_double_reset(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("b4-same-binding-reset"));
    let sid = SessionId(994);
    let key = local_key(sid);
    let make_items = || -> Vec<ChatItem> {
        (0..12)
            .map(|i| ChatItem {
                kind: ChatItemKind::Assistant,
                text: format!("anchor-msg-{i}"),
                ..Default::default()
            })
            .collect()
    };

    view.update(cx, |shell, _| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, sid);

        // Seed via tail page at CHAT_BASE_ORIGIN.
        shell.apply_chat_tail(
            sid,
            key.0.clone(),
            ChatPage {
                start: 0,
                has_earlier: false,
                cleared_at_ms: None,
                snapshot: ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "sid-same".into(),
                    transcript_path: "/tmp/sid-same.jsonl".into(),
                    bound: true,
                    reset: false,
                    next_offset: 500,
                    items: make_items(),
                    context_usage: None,
                },
            },
            None,
            krill_proto::control::AgentState::Done,
            std::time::Instant::now(),
        );
        let log = shell.chat.logs.get_mut(&key).unwrap();
        assert!(log.seeded);
        assert_eq!(log.base_index, CHAT_BASE_ORIGIN);
        let initial_binding_epoch = log.binding_epoch;
        let initial_epoch = log.epoch;
        let initial_feed = log.display_feed();

        let state = gpui::ListState::new(
            initial_feed.len(),
            gpui::ListAlignment::Bottom,
            CHAT_LIST_OVERDRAW,
        );
        state.set_follow_mode(gpui::FollowMode::Tail);
        state.scroll_to(gpui::ListOffset {
            item_ix: 4,
            offset_in_item: gpui::px(9.),
        });
        assert!(!state.is_following_tail());
        let mut list = ChatList {
            host: key.0.clone(),
            scroll_obs: ChatList::test_scroll_obs(&initial_feed),
            feed: initial_feed,
            layout_revision: log.layout_revision,
            epoch: log.epoch,
            binding_epoch: log.binding_epoch,
            pending_len: 0,
            pending_rev: 0,
            state: state.clone(),
            live_header: std::rc::Rc::default(),
        };

        // Deliver a same-binding `reset: true` snapshot (e.g., OpenCode in-place update or
        // daemon transcript re-read) returning items at base_index 0.
        shell.apply_chat_poll_for_host_with_state(
            sid,
            key.0.clone(),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "sid-same".into(),
                transcript_path: "/tmp/sid-same.jsonl".into(),
                bound: true,
                reset: true,
                next_offset: 520,
                items: make_items(),
                context_usage: None,
            },
            None,
            krill_proto::control::AgentState::Done,
            std::time::Instant::now(),
        );
        let log = shell.chat.logs.get_mut(&key).unwrap();
        assert!(
            log.seeded,
            "bound same-binding reset with items must keep seeded = true so next poll avoids double-reset"
        );
        assert_ne!(log.epoch, initial_epoch);
        assert_eq!(
            log.binding_epoch, initial_binding_epoch,
            "same-binding reset must preserve binding_epoch"
        );
        let reset_feed = log.display_feed();
        list.sync(
            &reset_feed,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
        assert!(
            !state.is_following_tail(),
            "same-binding reset must not force FollowMode::Tail while scrolled up"
        );
        let top = state.logical_scroll_top();
        assert_eq!(top.offset_in_item, gpui::px(9.));
        let Some(work_run::DisplayRow::Item { item, .. }) = reset_feed.get(top.item_ix) else {
            panic!("expected anchored DisplayRow::Item after same-binding reset");
        };
        assert_eq!(item.text, "anchor-msg-4");

        // Cross-binding reset (e.g., new transcript after /clear) MUST bump binding_epoch
        // and re-engage FollowMode::Tail.
        shell.apply_chat_poll_for_host_with_state(
            sid,
            key.0.clone(),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "sid-new".into(),
                transcript_path: "/tmp/sid-new.jsonl".into(),
                bound: true,
                reset: true,
                next_offset: 64,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "brand new session".into(),
                    ..Default::default()
                }],
                context_usage: None,
            },
            None,
            krill_proto::control::AgentState::Done,
            std::time::Instant::now(),
        );
        let log = shell.chat.logs.get_mut(&key).unwrap();
        assert_ne!(log.binding_epoch, initial_binding_epoch);
        let new_feed = log.display_feed();
        list.sync(
            &new_feed,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
        assert!(
            state.is_following_tail(),
            "cross-binding reset must re-engage FollowMode::Tail"
        );
    });
}

#[gpui::test]
fn b5_background_flush_queued_prompt_preserves_scrolled_up_state(cx: &mut gpui::TestAppContext) {
    let (view, cx) = open(cx, state_path("b5-queued-flush-scroll"));
    let sid = SessionId(995);
    let key = local_key(sid);

    view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, sid);
        shell.layout.set_chat_view(pane, true);
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.bot_chat_states.insert(
            key.clone(),
            krill_proto::bots::BotChatStateSnapshot {
                bot_id: krill_proto::bots::BotId::new("bot-b5").unwrap(),
                session_id: sid,
                lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                engine_mode: krill_proto::bots::BotEngineMode::Structured,
                working: false,
                active_agent_id: "claude".into(),
                model: None,
                effort: None,
                permission_mode: krill_proto::agent::Permission::default(),
                staged_switch: None,
                streaming_text: String::new(),
                streaming_reasoning: String::new(),
                streaming_reasoning_translated: None,
                pending_prompt: None,
                runtime_fence: 0,
            },
        );
        shell.chat.workflow_call = Some(Arc::new(|_| Ok(r#"{"ok":true}"#.to_owned())));
        let log = shell.chat.logs.entry(key.clone()).or_default();
        log.bound = true;
        log.seeded = true;
        log.items = (0..40)
            .map(|i| {
                Arc::new(ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: format!("history {i}\nline 2\nline 3\nline 4"),
                    ..Default::default()
                })
            })
            .collect();
        log.queued_prompts.push_back(QueuedChatPrompt {
            id: 42,
            display_text: "queued follow-up".into(),
            submitted_payload: "queued follow-up".into(),
            attachments: Vec::new(),
        });
        let feed = log.display_feed();
        let state =
            gpui::ListState::new(feed.len(), gpui::ListAlignment::Bottom, CHAT_LIST_OVERDRAW);
        state.set_follow_mode(gpui::FollowMode::Tail);
        state.scroll_to(gpui::ListOffset {
            item_ix: 2,
            offset_in_item: gpui::px(6.),
        });
        assert!(!state.is_following_tail());
        shell.chat.lists.insert(
            (pane, sid),
            ChatList {
                host: key.0.clone(),
                scroll_obs: ChatList::test_scroll_obs(&feed),
                feed,
                layout_revision: log.layout_revision,
                epoch: log.epoch,
                binding_epoch: log.binding_epoch,
                pending_len: 0,
                pending_rev: 0,
                state,
                live_header: std::rc::Rc::default(),
            },
        );

        shell.flush_queued_chat_prompt_if_ready(&key, cx);
    });

    view.read_with(cx, |shell, _| {
        let pane = shell.layout.focused().unwrap();
        let log = &shell.chat.logs[&key];
        assert!(
            log.queued_prompts.is_empty(),
            "idle session must flush queued prompt into pending_prompts"
        );
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_some_and(|p| p.iter().any(|entry| entry.id == 42)),
            "flushed prompt must be recorded in pending_prompts"
        );
        let list = &shell.chat.lists[&(pane, sid)];
        assert!(
            !list.state.is_following_tail(),
            "background queued-prompt auto-flush must NOT force FollowMode::Tail while scrolled up"
        );
        assert_eq!(list.state.logical_scroll_top().item_ix, 2);
        assert_eq!(list.state.logical_scroll_top().offset_in_item, gpui::px(6.));
    });
}

#[gpui::test]
fn b1_gpui_list_width_change_and_unmeasured_trailing_scroll_down_does_not_teleport(
    cx: &mut gpui::TestAppContext,
) {
    let win = cx.add_empty_window();

    // 50 items × 50px = 2500px total, 200px viewport, small 16px overdraw.
    let state = gpui::ListState::new(50, gpui::ListAlignment::Bottom, gpui::px(16.));

    let view = win.update(|_, cx| cx.new(|_| FixedHeightListHarness(state.clone())));
    state.set_follow_mode(gpui::FollowMode::Tail);

    // Initial paint at bottom measures only the tail; middle items remain unmeasured.
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(state.is_following_tail());

    // Jump to item 10 (simulating minimap/find/PageUp jump) and paint.
    state.scroll_to(gpui::ListOffset {
        item_ix: 10,
        offset_in_item: gpui::px(0.),
    });
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(!state.is_following_tail());
    assert_eq!(state.logical_scroll_top().item_ix, 10);

    // Resize list width (e.g. toggling minimap/sidebar or resizing split pane).
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(236.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(!state.is_following_tail());
    assert_eq!(state.logical_scroll_top().item_ix, 10);

    // Single downward wheel tick (-120px) must advance incrementally, never jump to item 50.
    win.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(gpui::px(100.), gpui::px(100.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-120.))),
        ..Default::default()
    });
    assert!(
        !state.is_following_tail(),
        "downward scroll with unmeasured trailing items must not re-engage follow_tail"
    );
    let after_tick = state.logical_scroll_top();
    assert_eq!(
        after_tick.item_ix, 12,
        "120px downward scroll across 50px items should advance from 10 to 12, got {after_tick:?}"
    );
    assert_eq!(after_tick.offset_in_item, gpui::px(20.));

    // Even a large downward flick while trailing items remain unmeasured must stop
    // at the first unmeasured item rather than teleporting to the bottom.
    win.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(gpui::px(100.), gpui::px(100.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-1000.))),
        ..Default::default()
    });
    assert!(!state.is_following_tail());
    let after_flick = state.logical_scroll_top();
    assert!(
        after_flick.item_ix < 20,
        "large downward scroll must stop at the measured boundary, got {after_flick:?}"
    );

    // Next paint measures incrementally, consumes the full -1000px downward delta
    // without dropping momentum or jumping to the bottom (item 46), and stays paused.
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(236.), gpui::px(200.)),
        |_, _| view.into_any_element(),
    );
    assert!(!state.is_following_tail());
    let after_paint = state.logical_scroll_top();
    assert_eq!(
        after_paint.item_ix, 32,
        "12@20px (620px) + 1000px should land at 1620px = item 32@20px, got {after_paint:?}"
    );
    assert_eq!(after_paint.offset_in_item, gpui::px(20.));
}

#[gpui::test]
fn b1_gpui_list_layout_items_does_not_reengage_follow_tail_with_unmeasured_trailing_items(
    cx: &mut gpui::TestAppContext,
) {
    let win = cx.add_empty_window();

    let state = gpui::ListState::new(50, gpui::ListAlignment::Bottom, gpui::px(0.));

    let view = win.update(|_, cx| cx.new(|_| FixedHeightListHarness(state.clone())));
    state.set_follow_mode(gpui::FollowMode::Tail);

    // Paint at bottom, then jump to item 10 leaving items 14..46 unmeasured (size_hint: None).
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    state.scroll_to(gpui::ListOffset {
        item_ix: 10,
        offset_in_item: gpui::px(0.),
    });
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(!state.is_following_tail());

    // Growing viewport height (e.g. composer shrink / turn status line hiding) must NOT
    // falsely re-engage follow_tail while unmeasured trailing items exist below.
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(260.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(
        !state.is_following_tail(),
        "layout_items must not re-engage follow_tail while trailing items remain unmeasured"
    );
    assert_eq!(state.logical_scroll_top().item_ix, 10);

    // Also verify when scrolled near bottom and new unmeasured items are appended at tail.
    state.scroll_to(gpui::ListOffset {
        item_ix: 45,
        offset_in_item: gpui::px(0.),
    });
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(!state.is_following_tail());
    state.splice(50..50, 10);
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(240.)),
        |_, _| view.into_any_element(),
    );
    assert!(
        !state.is_following_tail(),
        "appending unmeasured tail items must not cause layout_items to re-engage follow_tail"
    );
}

#[gpui::test]
fn chat_list_scroll_handler_notifies_only_on_visual_transitions(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    let (shell_view, shell_cx) = open(cx, state_path("chat-scroll-handler-filter"));
    let owner = shell_view.downgrade();
    let shell_notifies = Rc::new(Cell::new(0usize));
    let shell_notifies_obs = Rc::clone(&shell_notifies);
    shell_cx.update(|_, cx| {
        cx.observe(&shell_view, move |_, _| {
            shell_notifies_obs.set(shell_notifies_obs.get().saturating_add(1));
        })
        .detach();
    });
    shell_cx.run_until_parked();

    // 80 assistant items (no minimap since < 4 user turns), base_index 1_000.
    // Scrolling in the middle keeps (following_tail=false, near_top=false, active_minimap_turn=None)
    // constant across dozens of trackpad scroll events.
    let items: Vec<Arc<ChatItem>> = (0..80)
        .map(|i| {
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: format!("scroll-msg-{i}"),
                ..Default::default()
            })
        })
        .collect();
    let feed = Arc::new(work_run::DisplayFeed::project(1_000, &items));
    let list = ChatList::new(
        local_key(SessionId(1)).0,
        SessionId(1),
        &feed,
        0,
        0,
        0,
        1,
        0,
        owner,
    );
    list.set_base_index(1_000);

    // Mount the list in a separate test window so Shell::notify() re-renders do not replace its hitboxes.
    let win = cx.add_empty_window();
    let harness = win.update(|_, cx| cx.new(|_| FixedHeightListHarness(list.state.clone())));
    win.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| harness.clone().into_any_element(),
    );
    win.run_until_parked();

    let notifies_before = shell_notifies.get();
    // First upward scroll transitions following_tail: true -> false (1 notify).
    win.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(gpui::px(100.), gpui::px(100.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(20.))),
        ..Default::default()
    });
    // Next 20 small upward ticks stay in the middle (not following tail, not near top).
    for _ in 0..20 {
        win.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(15.))),
            ..Default::default()
        });
    }
    win.run_until_parked();

    let (events, notifies) = {
        let obs = list.scroll_obs.borrow();
        (obs.scroll_events, obs.notifies)
    };
    let shell_notify_delta = shell_notifies.get() - notifies_before;
    assert!(
        events >= 20,
        "expected >=20 scroll wheel events to hit handler, got {events}"
    );
    assert_eq!(
        notifies, 1,
        "21 scroll events with only 1 following_tail transition must emit exactly 1 notify (was {events})"
    );
    assert_eq!(
        shell_notify_delta, 1,
        "Shell observer must wake exactly once across 21 scroll events (got {shell_notify_delta})"
    );
}

#[test]
fn parse_chat_page_and_snapshot_tolerate_bot_decision_answer_and_unknown_kinds() {
    let raw = serde_json::json!({
        "ok": true,
        "data": {
            "agent": "agy",
            "session_id": "bot-9-session",
            "transcript_path": "/tmp/bot-9.jsonl",
            "next_offset": 25_821_414u64,
            "reset": false,
            "bound": true,
            "page_start": 25_300_000u64,
            "has_earlier": true,
            "items": [
                {
                    "kind": "bot_decision_answer",
                    "item_num": "59",
                    "title": "Korean thinking translation",
                    "text": "Approve",
                    "at": "2026-12-27T11:29:41Z"
                },
                {
                    "kind": "bot_decision_answer",
                    "item_num": 60,
                    "title": "",
                    "decision": "Defer to next sprint",
                    "at": "2026-12-27T11:30:00Z"
                },
                {
                    "kind": "future_widget",
                    "text": "Future widget body",
                    "at": "2026-12-27T11:31:00Z"
                },
                {
                    "kind": "future_title_only_card",
                    "title": "Fallback title text"
                }
            ]
        }
    })
    .to_string();

    let page = parse_chat_page(&raw)
        .expect("parse_chat_page must tolerate bot_decision_answer and unknown kinds");
    assert_eq!(page.start, 25_300_000);
    assert!(page.has_earlier);
    assert_eq!(page.snapshot.items.len(), 4);
    assert_eq!(page.snapshot.items[0].kind, ChatItemKind::User);
    assert_eq!(
        page.snapshot.items[0].text,
        "#59 Korean thinking translation: Approve"
    );
    assert_eq!(page.snapshot.items[0].at, "2026-12-27T11:29:41Z");
    assert_eq!(page.snapshot.items[1].kind, ChatItemKind::User);
    assert_eq!(page.snapshot.items[1].text, "#60: Defer to next sprint");
    assert_eq!(page.snapshot.items[2].kind, ChatItemKind::User);
    assert_eq!(page.snapshot.items[2].text, "Future widget body");
    assert_eq!(page.snapshot.items[3].kind, ChatItemKind::User);
    assert_eq!(page.snapshot.items[3].text, "Fallback title text");

    let (snap, _) = parse_chat_snapshot(&raw)
        .expect("parse_chat_snapshot must tolerate bot_decision_answer and unknown kinds");
    assert_eq!(snap.items.len(), 4);
    assert_eq!(snap.items[0].kind, ChatItemKind::User);
    assert_eq!(snap.items[2].kind, ChatItemKind::User);
}

#[gpui::test]
fn poll_session_chat_never_falls_back_to_offset_zero_on_json_parse_error(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("chat-no-offset-zero-fallback"));
    let sid = SessionId(996);
    let key = local_key(sid);
    let binary_calls = Arc::new(AtomicUsize::new(0));
    let binary_calls_cb = Arc::clone(&binary_calls);
    let phase = Arc::new(AtomicUsize::new(0));
    let wf_phase = Arc::clone(&phase);

    let pane = view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, sid);
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.poll_call = Some(Arc::new(move |request| {
            let Request::AgentHistory(Action::ChatPoll { offset, .. }) = request else {
                panic!("expected ChatPoll");
            };
            binary_calls_cb.fetch_add(1, Ordering::SeqCst);
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "legacy".into(),
                    transcript_path: "/tmp/legacy.jsonl".into(),
                    bound: true,
                    next_offset: *offset + 10,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "from-binary".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )))
        }));
        shell.chat.workflow_call = Some(Arc::new(move |raw| {
            let req: serde_json::Value = serde_json::from_str(raw).unwrap();
            if req["action"] != "chat_poll" {
                return Ok(r#"{"ok":true,"data":{}}"#.to_owned());
            }
            match wf_phase.load(Ordering::SeqCst) {
                // Phase 0: malformed JSON during initial seed -> MUST NOT fall back to offset 0!
                0 => Ok(r#"{"ok":true,"data":{"items":[{"kind":123}]}}"#.to_owned()),
                // Phase 1: valid seed at offset 1000
                1 => Ok(serde_json::json!({
                    "ok": true,
                    "data": {
                        "agent": "claude",
                        "session_id": "s-1",
                        "transcript_path": "/tmp/s-1.jsonl",
                        "bound": true,
                        "reset": false,
                        "next_offset": 1000,
                        "page_start": 500,
                        "has_earlier": false,
                        "items": [{"kind": "assistant", "text": "seeded-ok"}]
                    }
                })
                .to_string()),
                // Phase 2: malformed JSON on incremental poll -> MUST preserve items & offset 1000!
                _ => Ok(r#"{"ok":true,"data":{"items":"corrupt"}}"#.to_owned()),
            }
        }));
        shell.toggle_chat_view(cx);
        pane
    });
    cx.run_until_parked();

    assert_eq!(
        binary_calls.load(Ordering::SeqCst),
        0,
        "seed JSON parse error must NEVER fall back to binary Action::ChatPoll {{ offset: 0 }}"
    );
    view.read_with(cx, |shell, _| {
        assert!(shell.chat.poll_failed.contains(&key));
        assert!(
            shell
                .chat
                .poll_failure_reasons
                .get(&key)
                .is_some_and(|r| r.contains("InvalidData") || r.contains("parse_failed"))
        );
    });

    // Recover with valid seed at offset 1000.
    phase.store(1, Ordering::SeqCst);
    view.update(cx, |shell, cx| shell.poll_session_chat(pane, sid, cx));
    cx.run_until_parked();
    assert_eq!(binary_calls.load(Ordering::SeqCst), 0);
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&key];
        assert!(log.seeded);
        assert_eq!(log.offset, 1000);
        assert_eq!(log.items.len(), 1);
        assert_eq!(log.items[0].text, "seeded-ok");
    });

    // Corrupt incremental poll -> still zero binary fallback, items and offset=1000 preserved!
    phase.store(2, Ordering::SeqCst);
    view.update(cx, |shell, cx| shell.poll_session_chat(pane, sid, cx));
    cx.run_until_parked();
    assert_eq!(
        binary_calls.load(Ordering::SeqCst),
        0,
        "incremental JSON parse error must NEVER fall back to binary Action::ChatPoll"
    );
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&key];
        assert_eq!(log.offset, 1000);
        assert_eq!(log.items.len(), 1);
        assert_eq!(log.items[0].text, "seeded-ok");
        assert!(shell.chat.poll_failed.contains(&key));
    });
}

#[gpui::test]
fn load_earlier_chat_backs_off_and_stops_after_max_retries_until_manual_reset(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = open(cx, state_path("chat-earlier-max-retries"));
    let sid = SessionId(997);
    let key = local_key(sid);
    let earlier_calls = Arc::new(AtomicUsize::new(0));
    let earlier_calls_cb = Arc::clone(&earlier_calls);
    let should_fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let should_fail_cb = Arc::clone(&should_fail);

    let pane = view.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, sid);
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.chat.workflow_call = Some(Arc::new(move |req| {
            let v: serde_json::Value = serde_json::from_str(req).unwrap();
            if v.get("action").and_then(|a| a.as_str()) != Some("chat_poll") {
                return Ok(r#"{"ok":true,"data":{}}"#.to_owned());
            }
            if v.get("latest").and_then(serde_json::Value::as_bool) == Some(true) {
                let is_before = v
                    .get("end_offset")
                    .and_then(serde_json::Value::as_u64)
                    .is_some();
                if is_before {
                    earlier_calls_cb.fetch_add(1, Ordering::SeqCst);
                    if should_fail_cb.load(Ordering::SeqCst) {
                        return Ok(r#"{"ok":true,"data":{"items":[{"kind":123}]}}"#.to_owned());
                    }
                }
                return Ok(serde_json::json!({
                    "ok": true,
                    "data": {
                        "agent": "claude",
                        "session_id": "tail-cap",
                        "transcript_path": "/tmp/cap.jsonl",
                        "bound": true,
                        "reset": false,
                        "next_offset": 1000,
                        "page_start": if is_before { 0 } else { 500 },
                        "has_earlier": !is_before,
                        "items": [{
                            "kind": "assistant",
                            "text": if is_before { "older-recovered" } else { "newest" }
                        }]
                    }
                })
                .to_string());
            }
            Ok(serde_json::json!({
                "ok": true,
                "data": {
                    "agent": "claude",
                    "session_id": "tail-cap",
                    "transcript_path": "/tmp/cap.jsonl",
                    "bound": true,
                    "reset": false,
                    "next_offset": 1000,
                    "items": []
                }
            })
            .to_string())
        }));
        shell.toggle_chat_view(cx);
        pane
    });
    cx.run_until_parked();

    // Attempt 1 failed -> scheduled 2s backoff.
    assert_eq!(earlier_calls.load(Ordering::SeqCst), 1);

    // 1s later: still cooling down.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(earlier_calls.load(Ordering::SeqCst), 1);

    // +1s (2s total): attempt 2 fires and fails -> schedules 4s backoff.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(earlier_calls.load(Ordering::SeqCst), 2);

    // +3s: still cooling down (exponential 4s backoff, not fixed 2s!).
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert_eq!(earlier_calls.load(Ordering::SeqCst), 2);

    // +1s (4s since attempt 2): attempt 3 fires and exhausts MAX_EARLIER_RETRIES (3).
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(earlier_calls.load(Ordering::SeqCst), 3);

    // Advance 60s and poke both poll + near-top triggers -> ZERO further retries!
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    view.update(cx, |shell, cx| {
        shell.poll_session_chat(pane, sid, cx);
        shell.trigger_load_earlier_if_near_top(pane, &key, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        earlier_calls.load(Ordering::SeqCst),
        3,
        "load_earlier_chat must stop automatically after MAX_EARLIER_RETRIES"
    );
    view.read_with(cx, |shell, _| {
        assert!(!shell.chat.earlier_retry_after.contains_key(&key));
        assert!(!shell.chat.earlier_tasks.contains_key(&key));
    });

    // Manual scroll/retry resets the failure cap and succeeds cleanly.
    should_fail.store(false, Ordering::SeqCst);
    view.update(cx, |shell, cx| {
        shell.reset_earlier_chat_retries(&key);
        shell.trigger_load_earlier_if_near_top(pane, &key, cx);
    });
    cx.run_until_parked();
    assert_eq!(earlier_calls.load(Ordering::SeqCst), 4);
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&key];
        assert_eq!(log.earlier, None);
        assert_eq!(log.items.len(), 2);
        assert_eq!(log.items[0].text, "older-recovered");
    });
}

#[gpui::test]
fn working_elapsed_ticks_skip_redundant_notify_and_recompute_chat_find(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::control::AgentState;

    let (view, cx) = open(cx, state_path("chat-elapsed-tick-find"));
    let sid = SessionId(990);
    let key = local_key(sid);
    let host = key.0.clone();
    let t0 = std::time::Instant::now();

    let empty_snap = |next_offset: u64| ChatPollSnapshot {
        agent: "claude".into(),
        session_id: "tick-session".into(),
        transcript_path: "/tmp/tick.jsonl".into(),
        bound: true,
        next_offset,
        items: Vec::new(),
        ..Default::default()
    };

    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            shell.layout.set_session(pane, sid);
            shell.layout.set_chat_view(pane, true);
            let initial_changed = shell.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                ChatPollSnapshot {
                    items: vec![ChatItem {
                        kind: ChatItemKind::User,
                        text: "check needle".into(),
                        ..Default::default()
                    }],
                    ..empty_snap(100)
                },
                None,
                AgentState::Working,
                t0,
            );
            assert!(initial_changed);
            shell.toggle_chat_find(window, cx);
            shell.chat.finds.get_mut(&key).unwrap().query = "needle".into();
            shell.recompute_chat_find(&key);
            let base_recomputes = shell.chat.finds[&key].recompute_count;
            assert_eq!(shell.chat.finds[&key].matches.len(), 1);

            // 250ms, 500ms, 750ms ticks within the same elapsed second -> NO notify, NO find recompute!
            for ms in [250, 500, 750] {
                let changed = shell.apply_chat_poll_for_host_with_state(
                    sid,
                    host.clone(),
                    empty_snap(100),
                    None,
                    AgentState::Working,
                    t0 + Duration::from_millis(ms),
                );
                assert!(
                    !changed,
                    "sub-second tick at +{ms}ms must not trigger unconditional cx.notify()"
                );
                assert_eq!(
                    shell.chat.finds[&key].recompute_count, base_recomputes,
                    "sub-second tick at +{ms}ms must not call recompute_chat_find"
                );
            }

            // +1000ms: displayed elapsed second advances (0s -> 1s) -> lightweight notify, STILL no find recompute!
            let sec_tick = shell.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                empty_snap(100),
                None,
                AgentState::Working,
                t0 + Duration::from_millis(1000),
            );
            assert!(
                sec_tick,
                "1s elapsed increment must trigger lightweight UI notify"
            );
            assert_eq!(
                shell.chat.finds[&key].recompute_count, base_recomputes,
                "pure elapsed-second tick must NOT rerun recompute_chat_find"
            );

            // +1250ms: still in second 1 -> no notify, no find recompute!
            let same_sec = shell.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                empty_snap(100),
                None,
                AgentState::Working,
                t0 + Duration::from_millis(1250),
            );
            assert!(!same_sec);
            assert_eq!(shell.chat.finds[&key].recompute_count, base_recomputes);

            // New item arrives -> notify AND recompute_chat_find updates matches!
            let item_added = shell.apply_chat_poll_for_host_with_state(
                sid,
                host.clone(),
                ChatPollSnapshot {
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "second needle match".into(),
                        ..Default::default()
                    }],
                    ..empty_snap(200)
                },
                None,
                AgentState::Working,
                t0 + Duration::from_millis(1500),
            );
            assert!(item_added);
            assert_eq!(shell.chat.finds[&key].recompute_count, base_recomputes + 1);
            assert_eq!(shell.chat.finds[&key].matches.len(), 2);
        });
    });
}

#[test]
fn fold_live_hysteresis_suppresses_transient_working_done_flicker() {
    let mut log = SessionChatLog::default();
    let t0 = std::time::Instant::now();

    let (changed, wake) = log.set_turn_fold_with_hysteresis(true, true, true, t0);
    assert!(changed);
    assert_eq!(wake, None);
    assert!(log.turn_fold.as_ref().is_some_and(|f| f.live));

    // Transient drop to Done holds live=true during the 2s grace window.
    let (changed, wake) =
        log.set_turn_fold_with_hysteresis(false, true, true, t0 + Duration::from_millis(500));
    assert!(!changed);
    assert_eq!(wake, Some(FOLD_LIVE_HYSTERESIS));
    assert!(log.turn_fold.as_ref().is_some_and(|f| f.live));

    // Still inside grace window at +1.5s -> stays live=true without toggling.
    let (changed, wake) =
        log.set_turn_fold_with_hysteresis(false, true, true, t0 + Duration::from_millis(1500));
    assert!(!changed);
    assert!(wake.is_some());
    assert!(log.turn_fold.as_ref().is_some_and(|f| f.live));

    // Returning to Working before grace expires cancels grace with zero collapse/expand churn.
    let (changed, wake) =
        log.set_turn_fold_with_hysteresis(true, true, true, t0 + Duration::from_millis(1800));
    assert!(!changed);
    assert_eq!(wake, None);
    assert!(log.turn_fold.as_ref().is_some_and(|f| f.live));

    // Sustained Done past the 2s grace window cleanly collapses to live=false.
    let (changed, wake) =
        log.set_turn_fold_with_hysteresis(false, true, true, t0 + Duration::from_secs(2));
    assert!(!changed);
    assert!(wake.is_some());
    let (changed, wake) =
        log.set_turn_fold_with_hysteresis(false, true, true, t0 + Duration::from_secs(4));
    assert!(changed);
    assert_eq!(wake, None);
    assert!(log.turn_fold.as_ref().is_some_and(|f| !f.live));

    // Explicit completion (allow_hysteresis = false) transitions immediately without waiting.
    let _ = log.set_turn_fold_with_hysteresis(true, true, true, t0 + Duration::from_secs(5));
    let (changed, wake) =
        log.set_turn_fold_with_hysteresis(false, true, false, t0 + Duration::from_secs(5));
    assert!(changed);
    assert_eq!(wake, None);
    assert!(log.turn_fold.as_ref().is_some_and(|f| !f.live));
}

#[gpui::test]
fn flush_chat_focus_does_not_steal_focus_when_modal_side_panel_or_bot_search_active(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::Focusable as _;

    let (view, cx) = open(cx, state_path("chat-focus-steal-guard"));
    let sid = SessionId(989);
    let key = local_key(sid);

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            shell.layout.set_session(pane, sid);
            shell.layout.set_chat_view(pane, true);
            let composer = shell.ensure_chat_input(key.clone(), window, cx);
            let side_focus = shell.side_panel_focus.clone();

            // 1. Side panel focused -> flush_chat_focus must NOT steal focus into chat composer.
            window.focus(&side_focus, cx);
            shell.chat.focus_pending = Some(ChatFocus::Composer(key.clone()));
            shell.flush_chat_focus(window, cx);
            assert!(
                !composer.read(cx).focus_handle(cx).is_focused(window),
                "flush_chat_focus must not steal focus while side panel is focused"
            );
            assert!(shell.chat.focus_pending.is_some());

            // 2. Bot search active -> flush_chat_focus must NOT steal focus.
            window.focus(&shell.focus, cx);
            let search_input = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
            let search_sub = cx.subscribe(
                &search_input,
                |_, _, _: &gpui_component::input::InputEvent, _| {},
            );
            shell.bot_ui.search = Some((search_input.clone(), search_sub));
            search_input.update(cx, |st, cx| st.focus(window, cx));
            shell.chat.focus_pending = Some(ChatFocus::Composer(key.clone()));
            shell.flush_chat_focus(window, cx);
            assert!(
                search_input.read(cx).focus_handle(cx).is_focused(window),
                "flush_chat_focus must not steal focus while bot search is open"
            );
            shell.bot_ui.search = None;

            // 3. Workspace focus blocker (`confirm_close_tab`) active -> must NOT steal focus.
            let blocker_input = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
            blocker_input.update(cx, |st, cx| st.focus(window, cx));
            shell.confirm_close_tab = Some(pane);
            assert!(shell.has_workspace_focus_blocker());
            shell.chat.focus_pending = Some(ChatFocus::Composer(key.clone()));
            shell.flush_chat_focus(window, cx);
            assert!(
                !composer.read(cx).focus_handle(cx).is_focused(window),
                "flush_chat_focus must not steal focus while workspace focus blocker is open"
            );
            shell.confirm_close_tab = None;

            // 4. Page modal open -> must NOT steal focus.
            shell.open_settings(
                krill_app_core::settings::AdminTab::Appearance,
                Some(window),
                cx,
            );
            assert!(shell.page_open());
            shell.chat.focus_pending = Some(ChatFocus::Composer(key.clone()));
            shell.flush_chat_focus(window, cx);
            assert!(
                !composer.read(cx).focus_handle(cx).is_focused(window),
                "flush_chat_focus must not steal focus while settings page modal is open"
            );
            shell.close_settings(Some(window), cx);
            assert!(!shell.page_open());

            // 5. Once blockers clear, flush_chat_focus focuses composer normally.
            window.focus(&shell.focus, cx);
            shell.flush_chat_focus(window, cx);
            assert!(
                composer.read(cx).focus_handle(cx).is_focused(window),
                "flush_chat_focus should focus composer once blockers close"
            );
            assert!(shell.chat.focus_pending.is_none());
        });
    });
}

#[gpui::test]
fn b6_dirty_row_layout_toggle_and_pivot_anchor_preserve_screen_y(cx: &mut gpui::TestAppContext) {
    let item = |kind: ChatItemKind, text: &str| ChatItem {
        kind,
        text: text.to_owned(),
        ..Default::default()
    };
    let mut log = SessionChatLog {
        base_index: 1_000,
        epoch: 1,
        items: vec![
            Arc::new(item(ChatItemKind::ToolCall, "read a.rs")),
            Arc::new(item(ChatItemKind::ToolResult, "contents a")),
            Arc::new(item(ChatItemKind::Assistant, "straddling answer")),
            Arc::new(item(ChatItemKind::User, "second user prompt")),
            Arc::new(item(ChatItemKind::Assistant, "pivot reply")),
            Arc::new(item(ChatItemKind::Assistant, "below pivot")),
        ],
        ..Default::default()
    };
    log.set_turn_fold(Some((false, true)));
    let initial = log.display_feed();
    let base_layout_rev = log.layout_revision;

    // Single-row toggles only mark that raw row dirty instead of bumping full `layout_revision`.
    log.toggle_user_message(1_003);
    assert_eq!(log.layout_revision, base_layout_rev);
    assert!(log.dirty_layout_rows.contains(&1_003));
    log.toggle_notice(1_004);
    assert_eq!(log.layout_revision, base_layout_rev);
    assert!(log.dirty_layout_rows.contains(&1_004));
    log.dirty_layout_rows.clear();

    // Lay out the real list so bounds_for_item/viewport_bounds are populated for pivot capture.
    let window_cx = cx.add_empty_window();
    let state = gpui::ListState::new(
        initial.len(),
        gpui::ListAlignment::Bottom,
        CHAT_LIST_OVERDRAW,
    );
    state.set_follow_mode(gpui::FollowMode::Tail);
    let view = window_cx.update(|_, cx| cx.new(|_| FixedHeightListHarness(state.clone())));
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(300.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );

    // Scroll up so the straddling row (1000..1002) sits at the top and pivot (1004) is visible.
    state.scroll_to(gpui::ListOffset {
        item_ix: 0,
        offset_in_item: gpui::px(10.),
    });
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(300.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    let pivot_old_ix = initial
        .rows()
        .iter()
        .position(|r| matches!(r, work_run::DisplayRow::Item { abs_idx: 1_004, .. }))
        .expect("pivot row must exist");
    let pivot_y_before = state
        .bounds_for_item(pivot_old_ix)
        .expect("pivot row must be visible")
        .top();

    let mut list = ChatList {
        host: local_key(SessionId(1)).0,
        scroll_obs: ChatList::test_scroll_obs(&initial),
        feed: initial,
        layout_revision: log.layout_revision,
        epoch: log.epoch,
        binding_epoch: log.binding_epoch,
        pending_len: 0,
        pending_rev: 0,
        state: state.clone(),
        live_header: std::rc::Rc::default(),
    };

    // Prepending an older User prompt folds 1000..1002 into a TurnBar (changing the old top row).
    // The visible pivot (abs_idx 1004) must remain pinned at the exact same screen Y.
    log.prepend_earlier(vec![item(ChatItemKind::User, "first user prompt")], None);
    let after_prepend = log.display_feed();
    window_cx.update(|_, cx| {
        let _ = cx;
        list.sync(
            &after_prepend,
            0,
            0,
            log.layout_revision,
            log.epoch,
            log.binding_epoch,
        );
    });
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(300.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    let pivot_new_ix = after_prepend
        .rows()
        .iter()
        .position(|r| matches!(r, work_run::DisplayRow::Item { abs_idx: 1_004, .. }))
        .expect("pivot row must still exist after prepend");
    let pivot_y_after = state
        .bounds_for_item(pivot_new_ix)
        .expect("pivot row must remain visible")
        .top();
    assert_eq!(pivot_y_after, pivot_y_before);
    assert!(!state.is_following_tail());
}

#[gpui::test]
fn b7_chat_list_large_scroll_up_over_200_rows_does_not_jump(cx: &mut gpui::TestAppContext) {
    const N: usize = 200;
    struct ChatVarView(gpui::ListState);
    impl gpui::Render for ChatVarView {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::list(self.0.clone(), |ix, _, _| {
                let h = 45. + f32::from(u16::try_from((ix * 67) % 455).unwrap_or(0));
                gpui::div().h(gpui::px(h)).w_full().into_any_element()
            })
            .w_full()
            .h_full()
        }
    }

    let window_cx = cx.add_empty_window();
    let state = gpui::ListState::new(N, gpui::ListAlignment::Bottom, CHAT_LIST_OVERDRAW);
    state.set_follow_mode(gpui::FollowMode::Tail);

    let view = window_cx.update(|_, cx| cx.new(|_| ChatVarView(state.clone())));
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(400.), gpui::px(700.)),
        |_, _| view.clone().into_any_element(),
    );

    let heights: Vec<f32> = (0..N)
        .map(|ix| 45. + f32::from(u16::try_from((ix * 67) % 455).unwrap_or(0)))
        .collect();
    let total_height: f32 = heights.iter().sum();
    let abs_y = |off: gpui::ListOffset| -> f32 {
        heights.iter().take(off.item_ix).sum::<f32>() + f32::from(off.offset_in_item)
    };
    // While following tail on a bottom-aligned list, `logical_scroll_top()` returns
    // the end sentinel (`item_ix == N`), so the rendered viewport top is `total_height - 700`.
    assert!(state.is_following_tail());
    let mut prev = total_height - 700.;
    for _ in 0..6 {
        window_cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(150.), gpui::px(350.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(1_200.))),
            ..Default::default()
        });
        window_cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(400.), gpui::px(700.)),
            |_, _| view.clone().into_any_element(),
        );
        let cur = abs_y(state.logical_scroll_top());
        let expected = (prev - 1_200.).max(0.);
        assert!(
            (cur - expected).abs() <= 1.0,
            "expected continuous 1200px upward step: prev={prev}, cur={cur}, expected={expected}"
        );
        prev = cur;
    }
    assert!(!state.is_following_tail());

    // Scrolling back down across all remaining distance re-engages FollowMode::Tail.
    for _ in 0..8 {
        window_cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(150.), gpui::px(350.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-1_200.))),
            ..Default::default()
        });
        window_cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(400.), gpui::px(700.)),
            |_, _| view.clone().into_any_element(),
        );
    }
    assert!(state.is_following_tail());
}

#[gpui::test]
fn b8_gpui_list_scroll_handler_shrink_and_screen_offset_anchor_invariants(
    cx: &mut gpui::TestAppContext,
) {
    struct SimpleView(gpui::ListState, std::rc::Rc<std::cell::Cell<f32>>);
    impl gpui::Render for SimpleView {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let last_h = self.1.get();
            gpui::list(self.0.clone(), move |ix, _, _| {
                let h = if ix >= 38 { last_h } else { 50. };
                gpui::div().h(gpui::px(h)).w_full().into_any_element()
            })
            .w_full()
            .h_full()
        }
    }

    let window_cx = cx.add_empty_window();
    let last_h = std::rc::Rc::new(std::cell::Cell::new(300.));
    let state = gpui::ListState::new(40, gpui::ListAlignment::Bottom, gpui::px(100.));
    state.set_follow_mode(gpui::FollowMode::Tail);
    let seen_starts: std::rc::Rc<std::cell::RefCell<Vec<usize>>> = std::rc::Rc::default();
    let seen_cb = seen_starts.clone();
    state.set_scroll_handler(move |ev, _, _| {
        seen_cb.borrow_mut().push(ev.visible_range.start);
    });

    let view = window_cx.update(|_, cx| cx.new(|_| SimpleView(state.clone(), last_h.clone())));
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );

    // Two same-frame upward wheel events (each 100px) accumulate incrementally:
    // event 1 moves 39@100 -> 39@0 (visible_range.start = 39);
    // event 2 hits unmeasured item 38, queues pending_scroll_delta = 100px, and
    // the next draw measures item 38 and lands at exact 38@200px.
    for _ in 0..2 {
        window_cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(100.))),
            ..Default::default()
        });
    }
    assert_eq!(*seen_starts.borrow(), vec![39, 39]);
    assert!(!state.is_following_tail());

    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert_eq!(state.logical_scroll_top().item_ix, 38);
    assert_eq!(state.logical_scroll_top().offset_in_item, gpui::px(200.));

    // Now that item 38 is measured, scrolling up twice inside one frame reports
    // the updated visible_range.start immediately (not stale pre-scroll offset).
    seen_starts.borrow_mut().clear();
    for _ in 0..2 {
        window_cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(120.))),
            ..Default::default()
        });
    }
    let starts = seen_starts.borrow().clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0], 38);
    assert!(
        state.logical_scroll_top().offset_in_item < gpui::px(200.),
        "same-frame wheel events must accumulate incrementally"
    );

    // Shrinking trailing items while scrolled far enough above the bottom keeps the
    // explicit non-negative anchor and must not pull the reader to the bottom on append.
    state.scroll_to(gpui::ListOffset {
        item_ix: 20,
        offset_in_item: gpui::px(10.),
    });
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    last_h.set(40.);
    state.remeasure_items(38..40);
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    let top_after_shrink = state.logical_scroll_top();
    assert_eq!(top_after_shrink.item_ix, 20);
    assert_eq!(top_after_shrink.offset_in_item, gpui::px(10.));
    assert!(!state.is_following_tail());

    // Appending tail items while paused must not pull the reader to the bottom.
    state.splice(40..40, 3);
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert_eq!(state.logical_scroll_top().item_ix, 20);
    assert!(!state.is_following_tail());

    // Shrinking items below the scroll top when near the bottom still keeps a
    // non-negative anchor (never negative offset_in_item).
    state.scroll_to(gpui::ListOffset {
        item_ix: 38,
        offset_in_item: gpui::px(0.),
    });
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.clone().into_any_element(),
    );
    assert!(state.logical_scroll_top().offset_in_item >= gpui::px(0.));

    // Exact screen-offset anchoring across unmeasured leading rows.
    state.scroll_to_item_at_screen_offset(10, gpui::px(90.));
    window_cx.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(200.), gpui::px(200.)),
        |_, _| view.into_any_element(),
    );
    let bounds = state
        .bounds_for_item(10)
        .expect("anchored item must be visible");
    assert!((f32::from(bounds.top()) - 90.0).abs() <= 0.5);
}
