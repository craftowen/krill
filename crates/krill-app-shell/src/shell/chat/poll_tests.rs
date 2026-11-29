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
        feed: initial,
        revision: 0,
        epoch: 1,
        pending_len: 0,
        pending_rev: 0,
        state: state.clone(),
    };
    let prepended = Arc::new(work_run::DisplayFeed::project(990, &make_items(110)));
    cx.update(|_| {
        list.sync(&prepended, 0, 0, 1, 1);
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
        feed,
        revision: log.revision,
        epoch: log.epoch,
        pending_len: 0,
        pending_rev: 0,
        state: state.clone(),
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
        list.sync(&tail_grown, 0, 0, log.revision, log.epoch);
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
        list.sync(&merged, 0, 0, log.revision, log.epoch);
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
        list.sync(&drained, 0, 0, log.revision, log.epoch);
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
                feed,
                revision: 0,
                epoch: 1,
                pending_len: 0,
                pending_rev: 0,
                state,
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
