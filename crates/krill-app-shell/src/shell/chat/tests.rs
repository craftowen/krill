use super::*;
use gpui::TestAppContext;
use krill_proto::agent_history::ChatQuestionOption;

#[gpui::test]
fn desktop_hybrid_chat_toggle_and_incremental_poll_render(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (shell, cx) = cx.add_window_view(|_, cx| Shell::new(None, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());

    shell.update(cx, |this, cx| {
        let pane = this.layout.focused().unwrap();
        this.layout.set_session(pane, SessionId(9));
        this.toggle_chat_view(cx);
        this.apply_chat_poll(
            SessionId(9),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "sid-9".into(),
                transcript_path: "/tmp/sid-9.jsonl".into(),
                next_offset: 512,
                reset: false,
                bound: true,
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "안녕".into(),
                        ..ChatItem::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Question,
                        title: "Mode".into(),
                        text: "Choose one".into(),
                        options: vec![ChatQuestionOption {
                            label: "Fast".into(),
                            description: String::new(),
                        }],
                        ..ChatItem::default()
                    },
                ],
                context_usage: None,
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("desktop-chat-overlay")
        .expect("overlay should be rendered");
    assert!(bounds.size.width > gpui::px(200.0));
    assert!(bounds.size.height > gpui::px(100.0));
    assert!(cx.debug_bounds("desktop-chat-send").is_some());

    shell.update(cx, |this, cx| {
        assert!(this.is_active_chat_view());
        assert_eq!(this.chat.logs[&local_key(SessionId(9))].items.len(), 2);
        this.toggle_chat_view(cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
}

#[cfg(unix)]
#[gpui::test]
fn long_chat_renders_viewport_rows_and_shares_message_text(cx: &mut TestAppContext) {
    use crate::shell::tests::{open, state_path};
    let (shell, cx) = open(cx, state_path("virtual-chat"));
    let pane = shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(444));
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            SessionId(444),
            ChatPollSnapshot {
                bound: true,
                reset: true,
                items: (0..250)
                    .map(|index| ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: format!("message {index}\n{}", "long answer\n".repeat(16)),
                        ..ChatItem::default()
                    })
                    .collect(),
                ..ChatPollSnapshot::default()
            },
        );
        let messages = shell.chat.logs[&local_key(SessionId(444))].items.clone();
        assert!(Arc::ptr_eq(
            &messages[0],
            &shell.chat.logs[&local_key(SessionId(444))].items[0]
        ));
        cx.notify();
        pane
    });
    cx.run_until_parked();
    // The GPUI test selector API requires static strings; these two
    // fixture-only selectors live for the test process.
    let first = Box::leak(format!("chat-item-{}-0", pane.get()).into_boxed_str());
    let last = Box::leak(format!("chat-item-{}-249", pane.get()).into_boxed_str());
    assert!(cx.debug_bounds(first).is_none());
    assert!(cx.debug_bounds(last).is_some());
    assert!(cx.debug_bounds("desktop-chat-send").is_some());
}

#[test]
fn base_index_preserves_answer_key_after_250_item_drain() {
    let mut log = SessionChatLog::default();
    let items: Vec<ChatItem> = (0..260)
        .map(|i| ChatItem {
            kind: ChatItemKind::Question,
            tool_id: format!("tool-{i}"),
            ..ChatItem::default()
        })
        .collect();
    log.items.extend(items.into_iter().map(Arc::new));
    let excess = log.items.len() - 250;
    log.items.drain(0..excess);
    log.base_index = log.base_index.saturating_add(excess);

    // Item originally at index 200 is now at relative index 190,
    // and base_index (10) + 190 == 200 preserves the original answer_key.
    let rel_idx = 190;
    let abs_idx = log.base_index + rel_idx;
    assert_eq!(abs_idx, 200);
    assert_eq!(log.items[rel_idx].tool_id, "tool-200");
}

#[test]
fn detect_question_cursor_and_bidirectional_steps() {
    let make_row = |s: &str| -> Vec<Cell> {
        s.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };
    let rows = vec![make_row("  Fast"), make_row("❯ Safe"), make_row("  Custom")];
    let options = vec!["Fast".to_owned(), "Safe".to_owned(), "Custom".to_owned()];
    assert_eq!(detect_question_cursor_index(&rows, &options), Some(1));

    let mut cursor = 1;
    let mut steps = Vec::new();
    step_cursor(&mut steps, &mut cursor, 0);
    assert_eq!(cursor, 0);
    assert_eq!(steps, vec![b"\x1b[A".to_vec()]);
}
#[cfg(unix)]
#[gpui::test]
fn slow_chat_poll_is_coalesced_and_rejects_changed_host(cx: &mut gpui::TestAppContext) {
    use crate::shell::tests::{open, state_path};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let (view, cx) = open(cx, state_path("async-chat-poll"));
    let calls = Arc::new(AtomicUsize::new(0));
    let (release, gate) = tokio::sync::oneshot::channel();
    view.update(cx, |shell, cx| {
        let pane = shell.layout.active_tab().focused;
        shell.layout.set_session(pane, SessionId(321));
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        shell.layout.set_chat_view(pane, true);
        let recorded = calls.clone();
        shell.chat.poll_call = Some(Arc::new(move |_| {
            recorded.fetch_add(1, Ordering::SeqCst);
            Ok(Reply::AgentHistory(Response::ChatPolled(
                ChatPollSnapshot {
                    next_offset: 7,
                    bound: true,
                    ..Default::default()
                },
            )))
        }));
        shell.chat.next_poll_io = Some(gate);
        for _ in 0..20 {
            shell.poll_active_chat(cx);
        }
    });
    cx.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    view.update(cx, |shell, cx| {
        for _ in 0..20 {
            shell.poll_active_chat(cx);
        }
        let pane = shell.layout.active_tab().focused;
        shell.layout.set_host(
            pane,
            krill_app_core::hosts::HostId::Remote("changed".into()),
        );
    });
    release.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    view.read_with(cx, |shell, _| {
        assert!(shell.chat.poll_tasks.is_empty());
        assert!(!shell.chat.logs.contains_key(&local_key(SessionId(321))));
    });
}

#[gpui::test]
fn chat_card_copy_and_code_block_copy_write_clean_clipboard(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (shell, cx) = cx.add_window_view(|_, cx| Shell::new(None, cx));
    cx.run_until_parked();
    shell.update(cx, |this, cx| {
        let pane = this.layout.focused().unwrap();
        this.layout.set_session(pane, SessionId(42));
        this.toggle_chat_view(cx);
        this.apply_chat_poll(
            SessionId(42),
            ChatPollSnapshot {
                agent: "claude".into(),
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "실행하세요:\n```sh\npython3 -c 'print(123)'\n```".into(),
                    ..ChatItem::default()
                }],
                ..ChatPollSnapshot::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-copy-code").is_none());
    let item_btn = cx
        .debug_bounds("chat-copy-item")
        .expect("item copy button should render");
    cx.simulate_click(item_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("실행하세요:\n```sh\npython3 -c 'print(123)'\n```")
    );

    let expand_btn = cx
        .debug_bounds("chat-reply-expand")
        .expect("code expand button should render");
    cx.simulate_click(expand_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let code_btn = cx
        .debug_bounds("chat-copy-code")
        .expect("code copy button should render");
    cx.simulate_click(code_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("python3 -c 'print(123)'")
    );
}

#[gpui::test]
fn desktop_chat_choice_survives_update_restart(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (shell, cx) = cx.add_window_view(|_, cx| Shell::new(None, cx));
    cx.run_until_parked();
    let path = std::env::temp_dir().join(format!("krill-chat-restart-{}.bin", std::process::id()));
    shell.update(cx, |this, cx| {
        let pane = this.layout.focused().unwrap();
        this.layout.set_session(pane, SessionId(9241));
        this.toggle_chat_view(cx);
        assert!(this.is_session_chat_view(SessionId(9241), cx));
        this.layout.save(&path).unwrap();
        // A new app process retains only the persisted layout and the same daemon session.
        this.chat = ChatState::default();
        this.layout = krill_app_core::layout::Layout::load(&path).unwrap();
        assert_eq!(this.layout.session(pane), Some(SessionId(9241)));
        assert!(
            this.is_session_chat_view(SessionId(9241), cx),
            "update restart replaced the saved Chat view with Terminal"
        );
        this.apply_chat_poll(
            SessionId(9241),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "existing-conversation".into(),
                transcript_path: "fixture.jsonl".into(),
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "existing conversation".into(),
                    ..ChatItem::default()
                }],
                ..ChatPollSnapshot::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_some());
    assert!(
        cx.debug_bounds("desktop-chat-send").is_some(),
        "restart lost the Chat composer"
    );
    shell.update(cx, |this, cx| {
        assert_eq!(
            this.chat.logs[&local_key(SessionId(9241))].items[0].text,
            "existing conversation"
        );
        this.toggle_chat_view(cx);
        assert!(!this.is_session_chat_view(SessionId(9241), cx));
        this.layout.save(&path).unwrap();
        this.chat = ChatState::default();
        this.layout = krill_app_core::layout::Layout::load(&path).unwrap();
        assert!(!this.is_session_chat_view(SessionId(9241), cx));
    });
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn chat_view_choice_does_not_leak_to_same_session_number_on_another_host(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (shell, cx) = cx.add_window_view(|_, cx| Shell::new(None, cx));
    cx.run_until_parked();
    shell.update(cx, |this, cx| {
        let local = this.layout.focused().unwrap();
        this.layout.set_session(local, SessionId(9242));
        this.layout.new_tab();
        let remote = this.layout.focused().unwrap();
        this.layout.set_host(
            remote,
            krill_app_core::hosts::HostId::Remote("windows-pc".into()),
        );
        this.layout.set_session(remote, SessionId(9242));
        this.toggle_chat_view(cx);
        assert!(this.is_pane_chat_view(remote, cx));
        assert!(
            !this.is_pane_chat_view(local, cx),
            "remote Chat choice changed local Terminal"
        );
        this.layout.activate(0);
        assert!(!this.is_session_chat_view(SessionId(9242), cx));
        this.layout.activate(1);
        assert!(this.is_session_chat_view(SessionId(9242), cx));
    });
}

#[test]
fn composer_meta_reads_the_statusline_record_from_any_profile_scope() {
    let dir = std::env::temp_dir().join(format!("krill-chat-meta-{}", std::process::id()));
    let scope = dir.join("session-context/profile-scope");
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(
        scope.join("sid.json"),
        r#"{"model":"claude-opus-5-5","effort":"high","percent":14.0}"#,
    )
    .unwrap();
    let transcript = dir.join("sid.jsonl");
    std::fs::write(
        &transcript,
        concat!(
            r#"{"message":{"model":"older","usage":{"input_tokens":900000}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let meta = observe_composer_meta(Some(&dir), "sid", transcript.to_str().unwrap());
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(meta.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(meta.effort.as_deref(), Some("high"));
    assert_eq!(meta.context_percent, Some(14));
}

#[cfg(unix)]
#[gpui::test]
fn closing_chat_pane_drops_its_chat_state(cx: &mut TestAppContext) {
    use crate::shell::tests::{open, state_path};
    let (shell, cx) = open(cx, state_path("chat-close-prune"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(445));
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            SessionId(445),
            ChatPollSnapshot {
                bound: true,
                reset: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "hello".into(),
                    ..ChatItem::default()
                }],
                ..ChatPollSnapshot::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    let key = local_key(SessionId(445));
    shell.update(cx, |shell, _| {
        assert!(shell.chat.logs.contains_key(&key));
        assert!(shell.chat.inputs.contains_key(&key));
    });
    shell.update(cx, |shell, cx| shell.request_close_tab(1, cx));
    cx.run_until_parked();
    shell.update(cx, |shell, _| {
        assert_eq!(shell.layout.tabs().len(), 1);
        assert!(
            !shell.chat.logs.contains_key(&key),
            "closed pane keeps chat log"
        );
        assert!(
            !shell.chat.inputs.contains_key(&key),
            "closed pane keeps composer"
        );
    });
}

#[test]
fn work_run_pairs_by_tool_id_falls_back_fifo_and_isolates_orphan_results() {
    let single = work_run::RawSpan::single(5);
    assert_eq!(single.start(), 5);
    assert_eq!(single.end(), 6);
    assert_eq!(single.range(), 5..6);

    let items: Vec<Arc<ChatItem>> = vec![
        ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_id: "call-read".into(),
            tool_name: "Read".into(),
            file_path: "crates/krill-app/src/lib.rs".into(),
            text: "crates/krill-app/src/lib.rs".into(),
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_id: "call-bash".into(),
            tool_name: "Bash".into(),
            title: "Run check".into(),
            text: "cargo check --locked".into(),
            is_error: true,
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Grep".into(),
            title: "Search symbols".into(),
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolResult,
            text: "3 matches".into(),
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: "call-bash".into(),
            text: "exit code 1".into(),
            is_error: true,
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: "call-read".into(),
            text: "pub mod ui;\n".into(),
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: "unmatched-id".into(),
            file_path: "crates/krill-app/src/orphan.rs".into(),
            text: "orphan payload".into(),
            ..ChatItem::default()
        },
    ]
    .into_iter()
    .map(Arc::new)
    .collect();

    let feed = work_run::DisplayFeed::project(100, &items);
    assert_eq!(feed.len(), 1);
    assert_eq!(feed.rows()[0].span().range(), 100..107);
    let Some(work_run::DisplayRow::WorkRun(run)) = feed.get(0) else {
        panic!("expected a single WorkRun row");
    };
    assert_eq!(run.counts.tool_calls, 3);
    assert_eq!(run.counts.read, 1);
    assert_eq!(run.counts.command, 1);
    assert_eq!(run.counts.search, 1);
    assert_eq!(run.counts.errors, 1);
    assert_eq!(run.latest_detail, "crates/krill-app/src/orphan.rs");
    assert_eq!(run.steps.len(), 4);

    assert_eq!(run.steps[0].primary_abs_idx(), 100);
    assert_eq!(run.steps[0].file_path(), "crates/krill-app/src/lib.rs");
    assert_eq!(
        run.steps[0].badge(),
        (ui::BadgeTone::Neutral, ctext::STEP_READ.get())
    );
    let read_sections = run.steps[0].body_sections();
    assert_eq!(read_sections.len(), 1);
    assert_eq!(read_sections[0].abs_idx, 105);
    assert_eq!(read_sections[0].label, Some(ctext::STEP_OUTPUT.get()));
    assert_eq!(read_sections[0].text, "pub mod ui;\n");

    assert_eq!(run.steps[1].primary_abs_idx(), 101);
    assert!(run.steps[1].is_error());
    assert_eq!(
        run.steps[1].badge(),
        (ui::BadgeTone::Destructive, ctext::TOOL_ERROR.get())
    );
    let bash_sections = run.steps[1].body_sections();
    assert_eq!(bash_sections.len(), 2);
    assert_eq!(bash_sections[0].label, Some(ctext::STEP_INPUT.get()));
    assert_eq!(bash_sections[1].label, Some(ctext::TOOL_ERROR.get()));

    assert_eq!(run.steps[2].primary_abs_idx(), 102);
    assert_eq!(run.steps[2].headline(), "Search symbols");
    assert_eq!(run.steps[2].copy_text(), "3 matches");

    assert_eq!(run.steps[3].primary_abs_idx(), 106);
    assert!(matches!(
        run.steps[3],
        work_run::WorkStep::Tool(work_run::ToolPair::OrphanResult {
            result_abs_idx: 106,
            ..
        })
    ));
}

#[test]
fn display_feed_keeps_solo_reasoning_groups_multi_reasoning_and_invalidates_cache() {
    let mut log = SessionChatLog {
        base_index: 50,
        ..SessionChatLog::default()
    };
    log.append_and_trim(
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "question".into(),
                ..ChatItem::default()
            },
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "single thought\ndetail".into(),
                ..ChatItem::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "answer".into(),
                ..ChatItem::default()
            },
        ],
        MAX_CHAT_KEPT,
    );
    let first = log.display_feed();
    let second = log.display_feed();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.len(), 3);
    assert!(matches!(
        first.get(1),
        Some(work_run::DisplayRow::Item { abs_idx: 51, .. })
    ));

    log.append_and_trim(
        vec![
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "first step\nmore".into(),
                ..ChatItem::default()
            },
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "second step".into(),
                ..ChatItem::default()
            },
        ],
        MAX_CHAT_KEPT,
    );
    let updated = log.display_feed();
    assert!(!Arc::ptr_eq(&first, &updated));
    assert_eq!(updated.len(), 4);
    let Some(work_run::DisplayRow::WorkRun(run)) = updated.get(3) else {
        panic!("two consecutive reasoning items must collapse into a WorkRun");
    };
    assert_eq!(run.span.range(), 53..55);
    assert_eq!(
        run.summary_label(),
        ctext::RUN_REASONING.format(&[("n", "2")])
    );
    assert_eq!(run.latest_detail, "second step");

    log.prepend_earlier(
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "older".into(),
            ..ChatItem::default()
        }],
        None,
    );
    let after_prepend = log.display_feed();
    assert!(!Arc::ptr_eq(&updated, &after_prepend));
    assert_eq!(
        after_prepend.rows()[0].span(),
        work_run::RawSpan::single(49)
    );

    log.reset_transcript();
    assert!(log.display_feed().is_empty());
}

#[test]
fn work_run_segmentation_folds_short_pre_tool_note_and_resets_at_turn_boundaries() {
    let make = |kind: ChatItemKind, text: &str| {
        Arc::new(ChatItem {
            kind,
            text: text.to_owned(),
            ..Default::default()
        })
    };
    let mut call = ChatItem {
        kind: ChatItemKind::ToolCall,
        tool_id: "c1".into(),
        tool_name: "Read".into(),
        file_path: "Cargo.toml".into(),
        ..Default::default()
    };
    call.title = "Cargo.toml".into();

    let items = vec![
        make(ChatItemKind::Assistant, "Let me inspect."),
        Arc::new(call.clone()),
        make(ChatItemKind::ToolResult, "[package]\nname = \"krill\""),
        make(ChatItemKind::Assistant, "Done."),
    ];
    let feed = work_run::DisplayFeed::project(10, &items);
    assert_eq!(feed.len(), 2);
    let Some(work_run::DisplayRow::WorkRun(run)) = feed.get(0) else {
        panic!("pre-tool note + tool must merge into WorkRun");
    };
    assert_eq!(run.span.range(), 10..13);
    assert!(matches!(
        run.steps[0],
        work_run::WorkStep::Note { abs_idx: 10, .. }
    ));
    assert!(matches!(run.steps[1], work_run::WorkStep::Tool(_)));
    let Some(work_run::DisplayRow::Item { abs_idx: 13, item }) = feed.get(1) else {
        panic!("final short answer must stay standalone Assistant item");
    };
    assert_eq!(item.text, "Done.");

    // Multi-line prose, >160 chars, and prose preceding User turn boundary must not fold.
    let long_prose = "x".repeat(work_run::MAX_PREAMBLE_CHARS + 1);
    let boundary_items = vec![
        make(ChatItemKind::Assistant, "before boundary"),
        make(ChatItemKind::User, "follow up"),
        make(ChatItemKind::Assistant, "line 1\nline 2"),
        Arc::new(call.clone()),
        make(ChatItemKind::Assistant, &long_prose),
        Arc::new(call),
    ];
    let boundary_feed = work_run::DisplayFeed::project(0, &boundary_items);
    assert_eq!(boundary_feed.len(), 6);
    assert!(matches!(
        boundary_feed.get(0),
        Some(work_run::DisplayRow::Item { abs_idx: 0, .. })
    ));
    assert!(matches!(
        boundary_feed.get(2),
        Some(work_run::DisplayRow::Item { abs_idx: 2, .. })
    ));
    assert!(matches!(
        boundary_feed.get(4),
        Some(work_run::DisplayRow::Item { abs_idx: 4, .. })
    ));
}

#[test]
fn work_run_timing_tracks_live_working_run_without_fake_historical_timestamps() {
    use krill_proto::control::AgentState;
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let call = Arc::new(ChatItem {
        kind: ChatItemKind::ToolCall,
        tool_id: "c1".into(),
        tool_name: "Read".into(),
        file_path: "src/lib.rs".into(),
        ..Default::default()
    });
    let result = Arc::new(ChatItem {
        kind: ChatItemKind::ToolResult,
        tool_id: "c1".into(),
        text: "pub fn ok() {}".into(),
        ..Default::default()
    });

    // Historical run first seen while Waiting must have no fabricated elapsed timestamp.
    let settled_feed = work_run::DisplayFeed::project(50, &[Arc::clone(&call), result]);
    let mut timing = work_run::WorkRunTimingState::default();
    timing.sync(&settled_feed, AgentState::Waiting, t0);
    assert_eq!(timing.elapsed_secs(50, t0 + Duration::from_secs(30)), None);

    // Live trailing WorkRun starts counting while Working, latches when Waiting, and survives drain.
    let live_feed = work_run::DisplayFeed::project(60, &[call]);
    timing.sync(&live_feed, AgentState::Working, t0);
    assert_eq!(
        timing.elapsed_secs(60, t0 + Duration::from_secs(65)),
        Some(65)
    );
    timing.sync(
        &live_feed,
        AgentState::Waiting,
        t0 + Duration::from_secs(65),
    );
    assert_eq!(
        timing.elapsed_secs(60, t0 + Duration::from_secs(120)),
        Some(65)
    );
    timing.migrate_head_drain(Some(60), 61);
    assert_eq!(
        timing.elapsed_secs(61, t0 + Duration::from_secs(120)),
        Some(65)
    );

    assert_eq!(
        work_run::format_elapsed_secs_in(0, krill_app_core::i18n::Language::En),
        "0s"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(59, krill_app_core::i18n::Language::En),
        "59s"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(60, krill_app_core::i18n::Language::En),
        "1m"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(65, krill_app_core::i18n::Language::En),
        "1m 5s"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(3600, krill_app_core::i18n::Language::En),
        "1h"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(3660, krill_app_core::i18n::Language::En),
        "1h 1m"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(0, krill_app_core::i18n::Language::Ko),
        "0초"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(59, krill_app_core::i18n::Language::Ko),
        "59초"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(60, krill_app_core::i18n::Language::Ko),
        "1분"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(65, krill_app_core::i18n::Language::Ko),
        "1분 5초"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(3600, krill_app_core::i18n::Language::Ko),
        "1시간"
    );
    assert_eq!(
        work_run::format_elapsed_secs_in(3660, krill_app_core::i18n::Language::Ko),
        "1시간 1분"
    );
    assert_eq!(
        work_run::format_elapsed_secs(65),
        work_run::format_elapsed_secs_in(65, krill_app_core::i18n::language())
    );
}

#[test]
fn work_run_summary_sentence_progress_and_tool_verbs() {
    let items = vec![
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_id: "c1".into(),
            tool_name: "Read".into(),
            file_path: "a.rs".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: "c1".into(),
            text: "fn a() {}".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_id: "c2".into(),
            tool_name: "Bash".into(),
            title: "cargo test".into(),
            is_error: true,
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: "c2".into(),
            is_error: true,
            text: "exit 1".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_id: "c3".into(),
            tool_name: "Edit".into(),
            file_path: "b.rs".into(),
            ..Default::default()
        }),
    ];
    let feed = work_run::DisplayFeed::project(0, &items);
    let Some(work_run::DisplayRow::WorkRun(run)) = feed.get(0) else {
        panic!("expected WorkRun");
    };
    assert_eq!(run.total_tools(), 3);
    assert_eq!(run.completed_tools(), 2);
    assert_eq!(run.progress_label(true).as_deref(), Some("2/3"));
    assert_eq!(run.progress_label(false), None);
    assert_eq!(
        run.failed_count_label(),
        Some(ctext::RUN_FAILED_N.format(&[("n", "1")]))
    );
    assert_eq!(run.active_detail(), "b.rs");
    assert_eq!(run.steps[0].verb(false), ctext::VERB_READ_DONE.get());
    assert_eq!(run.steps[1].verb(false), ctext::VERB_RUN_FAIL.get());
    assert_eq!(run.steps[2].verb(true), ctext::VERB_EDIT_LIVE.get());
    assert_eq!(run.steps[2].verb(false), ctext::VERB_EDIT_DONE.get());
    assert!(
        run.header_label(true).contains(
            &ctext::RUN_EDIT_LIVE_ONE
                .format(&[("n", "1")])
                .to_ascii_lowercase()
        )
    );

    // A live turn between calls is not "reading" the file it already read.
    let title = |items: &[Arc<ChatItem>]| {
        let feed = work_run::DisplayFeed::project(0, items);
        let Some(work_run::DisplayRow::WorkRun(run)) = feed.get(0) else {
            panic!("expected WorkRun");
        };
        run.header_label(true)
    };
    assert_eq!(
        title(&items[..2]),
        ctext::RUN_READ_ONE.format(&[("n", "1")])
    );
    // Calls sent together all count as under way.
    let together = title(&[items[0].clone(), items[4].clone()]);
    for clause in [ctext::RUN_READ_LIVE_ONE, ctext::RUN_EDIT_LIVE_ONE] {
        let clause = clause.format(&[("n", "1")]).to_ascii_lowercase();
        assert!(
            together.to_ascii_lowercase().contains(&clause),
            "{together}: {clause}"
        );
    }
}

#[test]
fn user_prompt_fold_threshold_and_chat_log_wrap_state() {
    assert!(!is_user_prompt_foldable(&"a".repeat(600)));
    assert!(is_user_prompt_foldable(&"a".repeat(601)));
    assert!(!is_user_prompt_foldable("1\n2\n3\n4\n5\n6\n7\n8"));
    assert!(is_user_prompt_foldable("1\n2\n3\n4\n5\n6\n7\n8\n9"));

    let mut log = SessionChatLog::default();
    log.toggle_user_message(5);
    log.toggle_code_wrap(6, 1);
    assert!(log.is_user_message_expanded(5));
    assert!(log.is_code_wrapped(6, 1));

    let items: Vec<ChatItem> = (0..10)
        .map(|i| ChatItem {
            kind: ChatItemKind::User,
            text: format!("msg {i}"),
            ..Default::default()
        })
        .collect();
    log.append_and_trim(items, 4);
    // base_index becomes 6 after trimming 0..6
    assert!(!log.is_user_message_expanded(5));
    assert!(log.is_code_wrapped(6, 1));

    log.reset_transcript();
    assert!(!log.is_code_wrapped(6, 1));
}

#[test]
fn composer_primary_action_respects_sending_working_cooldown_and_draft_state() {
    use krill_proto::control::AgentState;

    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::InFlight,
            draft_empty: true,
            stop_cooling_down: false,
        }),
        ComposerPrimaryAction::Sending,
    );
    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::InFlight,
            draft_empty: false,
            stop_cooling_down: false,
        }),
        ComposerPrimaryAction::Sending,
    );

    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::ReviewRequired,
            draft_empty: false,
            stop_cooling_down: false,
        }),
        ComposerPrimaryAction::Stop {
            cooling_down: false,
        },
    );

    // Working + ready with empty draft shows Stop; with draft shows both Send and Stop.
    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::Ready,
            draft_empty: true,
            stop_cooling_down: false,
        }),
        ComposerPrimaryAction::Stop {
            cooling_down: false,
        },
    );
    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::Ready,
            draft_empty: false,
            stop_cooling_down: false,
        }),
        ComposerPrimaryAction::SendAndStop {
            send_enabled: true,
            stop_cooling_down: false,
        },
    );

    // Cooling-down Working with a draft keeps Stop disabled while keeping Send enabled.
    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::Ready,
            draft_empty: false,
            stop_cooling_down: true,
        }),
        ComposerPrimaryAction::SendAndStop {
            send_enabled: true,
            stop_cooling_down: true,
        },
    );
    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Working,
            submission: ComposerSubmissionState::Ready,
            draft_empty: true,
            stop_cooling_down: true,
        }),
        ComposerPrimaryAction::Stop { cooling_down: true },
    );

    for state in [
        AgentState::Waiting,
        AgentState::Blocked,
        AgentState::Done,
        AgentState::Unknown,
    ] {
        assert_eq!(
            composer_primary_action(ComposerPrimaryInput {
                agent_state: state,
                submission: ComposerSubmissionState::Ready,
                draft_empty: true,
                stop_cooling_down: false,
            }),
            ComposerPrimaryAction::Send { enabled: false },
        );
        assert_eq!(
            composer_primary_action(ComposerPrimaryInput {
                agent_state: state,
                submission: ComposerSubmissionState::Ready,
                draft_empty: false,
                stop_cooling_down: false,
            }),
            ComposerPrimaryAction::Send { enabled: true },
        );
        assert_eq!(
            composer_primary_action(ComposerPrimaryInput {
                agent_state: state,
                submission: ComposerSubmissionState::ReviewRequired,
                draft_empty: false,
                stop_cooling_down: false,
            }),
            ComposerPrimaryAction::Send { enabled: false },
        );
        assert_eq!(
            composer_primary_action(ComposerPrimaryInput {
                agent_state: state,
                submission: ComposerSubmissionState::Blocked,
                draft_empty: false,
                stop_cooling_down: false,
            }),
            ComposerPrimaryAction::Send { enabled: false },
        );
    }

    // CHAT-8: Exited sessions always keep Send disabled even when a draft is present.
    assert_eq!(
        composer_primary_action(ComposerPrimaryInput {
            agent_state: AgentState::Exited,
            submission: ComposerSubmissionState::Ready,
            draft_empty: false,
            stop_cooling_down: false,
        }),
        ComposerPrimaryAction::Send { enabled: false },
    );
}

#[test]
fn work_run_unified_diff_summary_and_unread_divider_projection() {
    assert!(work_run::is_unified_diff(
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n"
    ));
    assert!(!work_run::is_unified_diff("just plain explanation text"));

    let items = vec![
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "fix lib".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Edit".into(),
            file_path: "src/lib.rs".into(),
            text: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Updated src/lib.rs".into(),
            ..Default::default()
        }),
    ];

    let feed = work_run::DisplayFeed::project_with_unread(10, &items, Some(11));
    assert_eq!(feed.rows().len(), 4);
    assert!(matches!(
        feed.rows().get(1),
        Some(work_run::DisplayRow::UnreadDivider { first_abs_idx: 11 })
    ));
    let Some(work_run::DisplayRow::WorkRun(run)) = feed.rows().get(2) else {
        panic!("expected work run row after unread divider");
    };
    assert_eq!(run.changed_files, 1);
    assert_eq!(run.diff_added, 1);
    assert_eq!(run.diff_deleted, 1);
    let summary = run
        .diff_summary_label()
        .expect("diff summary should be formatted");
    assert!(summary.contains('1'));
    assert!(summary.contains("+1"));
    assert!(summary.contains("-1"));
}

/// Bot chats: a launch preamble turn is not drawn, and item changes sit between the turns sent
/// around them (Orca's bot item note rows).
#[test]
fn bot_chat_hides_preamble_turn_and_interleaves_item_notes_by_turn_time() {
    use krill_proto::bots::BotItemStatus;
    let user = |text: &str| {
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: text.into(),
            ..Default::default()
        })
    };
    let reply = |text: &str| {
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: text.into(),
            ..Default::default()
        })
    };
    let preamble = "You are Shop, a bot that runs in Krill. Your home is the current folder.\n\n- Coordinate with other bots using `krill bot send --to <name>` when a task belongs to another bot or needs input from one.";
    let items = vec![
        user(preamble),
        reply("ready"),
        user("first"),
        reply("one"),
        user("second"),
        reply("two"),
    ];
    let note = |at_ms: u64, title: &str| {
        Arc::new(work_run::ItemNote {
            at_ms,
            actor: work_run::NoteActor::Bot,
            action: work_run::NoteAction::Status(BotItemStatus::Working),
            item_uid: Some(format!("uid-{title}")),
            number: None,
            card: false,
            title: title.into(),
            status: BotItemStatus::Working,
            detail: String::new(),
        })
    };
    // Turns: "first" at 100, "second" at 200 (newest first).
    let notes = [note(150, "between"), note(250, "after"), note(50, "before")];
    let feed =
        work_run::DisplayFeed::project_with_notes(0, &items, None, &notes, &[200, 100], None);
    let shape: Vec<String> = feed
        .rows()
        .iter()
        .map(|row| match row {
            work_run::DisplayRow::Item { item, .. } => item.text.clone(),
            work_run::DisplayRow::ItemNote { note, .. } => format!("note:{}", note.title),
            _ => "other".into(),
        })
        .collect();
    assert_eq!(
        shape,
        [
            "ready",
            "note:before",
            "first",
            "one",
            "note:between",
            "second",
            "two",
            "note:after"
        ]
    );
}

#[test]
fn bot_item_notes_do_not_jump_or_vanish_when_prompt_submitted() {
    use krill_proto::bots::BotItemStatus;
    let user = |text: &str, at: &str| {
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: text.into(),
            at: at.into(),
            ..Default::default()
        })
    };
    let reply = |text: &str, at: &str| {
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: text.into(),
            at: at.into(),
            ..Default::default()
        })
    };
    let note = |at_ms: u64, title: &str| {
        Arc::new(work_run::ItemNote {
            at_ms,
            actor: work_run::NoteActor::Bot,
            action: work_run::NoteAction::Status(BotItemStatus::Done),
            item_uid: Some(format!("uid-{title}")),
            number: None,
            card: false,
            title: title.into(),
            status: BotItemStatus::Done,
            detail: String::new(),
        })
    };
    // Without the time dividers: this is about the order of what was said.
    let shape_of = |feed: &work_run::DisplayFeed| -> Vec<String> {
        feed.rows()
            .iter()
            .filter(|row| !matches!(row, work_run::DisplayRow::TimeDivider { .. }))
            .map(|row| match row {
                work_run::DisplayRow::Item { item, .. } => item.text.clone(),
                work_run::DisplayRow::ItemNote { note, .. } => format!("note:{}", note.title),
                _ => "other".into(),
            })
            .collect()
    };

    // Real timestamps mirroring bot-5: Turn 1 (12:52:50Z), Turn 2 (14:42:54Z),
    // Item notes at 20:04:48.458Z (05:04 KST), Turn 3 submitted at 22:51:49Z.
    let t1_ms = 1_795_438_370_876_u64;
    let t2_ms = 1_795_444_974_785_u64;
    let note_ms = 1_795_464_288_458_u64;
    let t3_ms = 1_795_474_309_176_u64;

    let notes = [note(note_ms, "done")];
    let stamp = |at_ms: u64, text: &str| work_run::TurnStamp {
        at_ms,
        text: text.into(),
    };
    let empty_obs = std::collections::BTreeMap::new();

    // Case 1: SessionPromptHistory ALREADY recorded Turn 3 before ChatPoll loaded User #3.
    // Even without item.at, text-matching prevents note from disappearing above Turn 2!
    let items_before_u3 = vec![
        user("swarm sweep", ""),
        reply("working", ""),
        user("status report", ""),
        reply("all done", ""),
    ];
    let turns_with_t3 = [
        stamp(t3_ms, "check screenshot"),
        stamp(t2_ms, "status report"),
        stamp(t1_ms, "swarm sweep"),
    ];
    let feed_ahead = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_before_u3,
        None,
        &notes,
        &turns_with_t3,
        &empty_obs,
        None,
    );
    assert_eq!(
        shape_of(&feed_ahead),
        [
            "swarm sweep",
            "working",
            "status report",
            "all done",
            "note:done"
        ],
        "ahead-of-transcript prompt history must not pull Turn 2's notes up above Turn 2"
    );

    // Case 2: ChatPoll loaded incremental User #3 (empty item.at, observed at t3_ms) BEFORE
    // SessionPromptHistory reloaded Turn 3 (still only [t2, t1]).
    // Note must stay right above User #3, NEVER jump below User #3!
    let items_with_u3 = vec![
        user("swarm sweep", "2026-11-23T12:52:50Z"),
        reply("working", "2026-11-23T12:53:00Z"),
        user("status report", "2026-11-23T14:42:54Z"),
        reply("all done", "2026-11-23T20:04:40Z"),
        user("check screenshot", ""),
    ];
    let mut obs_u3 = std::collections::BTreeMap::new();
    obs_u3.insert(4, t3_ms);
    let turns_stale = [stamp(t2_ms, "status report"), stamp(t1_ms, "swarm sweep")];
    let feed_behind = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_with_u3,
        None,
        &notes,
        &turns_stale,
        &obs_u3,
        None,
    );
    let expected_with_u3 = [
        "swarm sweep",
        "working",
        "status report",
        "all done",
        "note:done",
        "check screenshot",
    ];
    assert_eq!(
        shape_of(&feed_behind),
        expected_with_u3,
        "stale prompt history must not push Turn 2's notes below newly polled User #3"
    );

    // Case 3: Both transcript and prompt history synced -> identical placement.
    let feed_synced = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_with_u3,
        None,
        &notes,
        &turns_with_t3,
        &obs_u3,
        None,
    );
    assert_eq!(shape_of(&feed_synced), expected_with_u3);

    // Case 4: Prompt history empty (e.g. >5 turns or post-account-switch) -> item.at anchors notes.
    let items_all_timed = vec![
        user("swarm sweep", "2026-11-23T12:52:50Z"),
        reply("working", "2026-11-23T12:53:00Z"),
        user("status report", "2026-11-23T14:42:54Z"),
        reply("all done", "2026-11-23T20:04:40Z"),
        user("check screenshot", "2026-11-23T22:51:48Z"),
    ];
    let feed_at_only = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_all_timed,
        None,
        &notes,
        &[],
        &empty_obs,
        None,
    );
    assert_eq!(shape_of(&feed_at_only), expected_with_u3);

    // Case 5: Image-attached prompt where `take_leading_image_paths` lifted the path into
    // `item.file_path` (including Windows/non-POSIX paths not stripped by `clean_user_prompt`
    // and truncated at `MAX_PROMPT_DISPLAY_CHARS` with `…`) still matches its turn stamp cleanly.
    let img_path =
        r"C:\Users\owen\AppData\Local\Temp\krill-paste\file-cdd938d5975cf5c9ba612ce775b382c0.png";
    let long_korean = "첨부한 이미지 봐봐라. 빨간박스 부분에 전환 누르면 해당 채팅 탭 사라진다. 어디로 가는지 모르겠어. 전환 눌러도 현재 페이지에서 계정만 전환되어야하는데 사라지면 어떻게 다시 찾냐.. UX고려해서 수정해라. 모든 프로바이더 다 점검해라. 프로필 전환이 그냥 같은 창 안에서 전환되면 좋겠는데. 그게 어려운 일이야? 추가로 계정이 바뀌어도 현재 채팅 내용이 유지되어야 한다.";
    let raw_img_prompt = format!("'{img_path}' {long_korean}");
    let truncated_stamp_text = krill_proto::git::clean_prompt_display(
        &raw_img_prompt,
        krill_proto::git::MAX_PROMPT_DISPLAY_CHARS,
    )
    .expect("clean prompt display");
    assert!(truncated_stamp_text.ends_with('…'));
    let img_user = Arc::new(ChatItem {
        kind: ChatItemKind::User,
        text: long_korean.into(),
        file_path: img_path.into(),
        ..Default::default()
    });
    let items_with_img = vec![user("status report", ""), reply("all done", ""), img_user];
    let turns_with_img = [
        stamp(t3_ms, &truncated_stamp_text),
        stamp(t2_ms, "status report"),
    ];
    let feed_img = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_with_img,
        None,
        &notes,
        &turns_with_img,
        &empty_obs,
        None,
    );
    assert_eq!(
        shape_of(&feed_img),
        ["status report", "all done", "note:done", long_korean],
        "image-attached prompt whose leading path was moved into file_path must still match its turn stamp"
    );

    // Case 6: Identical repeated prompt text ("진행해" submitted twice) while the second submit
    // is already in SessionPromptHistory ahead of ChatPoll must NOT bind the earlier turn to the
    // newer timestamp and yank Turn 1's note above Turn 1.
    let items_dup_before = vec![user("진행해", ""), reply("done turn 1", "")];
    let mut obs_dup = std::collections::BTreeMap::new();
    obs_dup.insert(0, t2_ms);
    let turns_dup_ahead = [stamp(t3_ms, "진행해"), stamp(t2_ms, "진행해")];
    let feed_dup = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_dup_before,
        None,
        &notes,
        &turns_dup_ahead,
        &obs_dup,
        None,
    );
    assert_eq!(
        shape_of(&feed_dup),
        ["진행해", "done turn 1", "note:done"],
        "ahead-of-transcript duplicate-text prompt must not steal the earlier turn's timestamp"
    );

    // Case 7: When incremental ChatPoll arrives slightly after a bot note written during the new
    // turn (observed_now_ms > turn_note_ms > submit_ms), matching SessionPromptHistory submit time
    // anchors User #3 BEFORE its own turn's note instead of keeping the late poll arrival time.
    let turn3_note_ms = t3_ms + 300;
    let late_poll_ms = t3_ms + 800;
    let mut obs_late = std::collections::BTreeMap::new();
    obs_late.insert(4, late_poll_ms);
    let notes_both = [note(note_ms, "done"), note(turn3_note_ms, "turn3-started")];
    let feed_late_poll = work_run::DisplayFeed::project_with_turn_stamps(
        0,
        &items_with_u3,
        None,
        &notes_both,
        &turns_with_t3,
        &obs_late,
        None,
    );
    assert_eq!(
        shape_of(&feed_late_poll),
        [
            "swarm sweep",
            "working",
            "status report",
            "all done",
            "note:done",
            "check screenshot",
            "note:turn3-started"
        ],
        "exact prompt submit timestamp must win over late incremental poll arrival time"
    );
}

#[test]
fn chat_page_parses_timestamps_and_remote_autocomplete_items_validate_paths() {
    let page_json = serde_json::json!({
        "ok": true,
        "data": {
            "agent": "claude",
            "session_id": "sid-ts",
            "transcript_path": "/tmp/ts.jsonl",
            "next_offset": 256,
            "reset": false,
            "bound": true,
            "page_start": 0,
            "has_earlier": false,
            "items": [{
                "kind": "assistant",
                "text": "hello",
                "at": "2026-11-21T12:34:56+09:00"
            }]
        }
    });
    let page = parse_chat_page(&page_json.to_string()).expect("chat page should parse");
    assert_eq!(page.snapshot.items.len(), 1);
    assert_eq!(page.snapshot.items[0].at, "2026-11-21T12:34:56+09:00");
    // The message time reads the offset (Orca formats it in the viewer's zone): 03:34:56Z.
    assert_eq!(
        krill_proto::time::parse_reset_epoch(&page.snapshot.items[0].at),
        Some(1_795_232_096)
    );

    let slash_json = serde_json::json!({
        "ok": true,
        "data": {
            "items": [
                {"name": "review", "description": "Code review", "kind": "skill"},
                {"name": "/compact", "description": "Compact context", "kind": "command", "scope": "Built-in"}
            ]
        }
    });
    let slash =
        catalog::parse_remote_slash_items(&slash_json.to_string(), "rev").expect("slash items");
    assert_eq!(slash.len(), 1);
    assert_eq!(slash[0].label, "/review");
    assert_eq!(slash[0].source, catalog::AutocompleteSource::Skill);

    let mention_json = serde_json::json!({
        "ok": true,
        "data": {
            "items": [
                {"path": "src/main.rs"},
                {"path": "docs/read me.md"},
                {"path": "../secret.txt"},
                {"path": "/etc/passwd"},
                {"path": "win\\bad.rs"}
            ]
        }
    });
    let mentions =
        catalog::parse_remote_mention_items(&mention_json.to_string(), "").expect("mention items");
    assert_eq!(mentions.len(), 2);
    assert_eq!(mentions[0].insert_text, "@src/main.rs ");
    assert_eq!(mentions[1].insert_text, "@\"docs/read me.md\" ");
}

#[test]
fn composer_meta_cache_and_composer_status_json_parse_rate_limit_and_live_prompt() {
    let dir = std::env::temp_dir().join(format!(
        "krill-composer-cache-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let ctx_dir = dir.join("session-context/default");
    std::fs::create_dir_all(&ctx_dir).unwrap();
    let transcript = dir.join("chat.jsonl");
    std::fs::write(
        &transcript,
        r#"{"type":"assistant","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":1000}}}"#,
    )
    .unwrap();
    let path_str = transcript.to_str().unwrap();

    let first = observe_composer_meta(Some(&dir), "sid-cache", path_str);
    let second = observe_composer_meta(Some(&dir), "sid-cache", path_str);
    assert_eq!(first.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(second.model, first.model);

    // Statusline session-context file overrides cached transcript values.
    std::fs::write(
        ctx_dir.join("sid-cache.json"),
        r#"{"model":"claude-opus-5-5","effort":"high","percent":42.5}"#,
    )
    .unwrap();
    let overridden = observe_composer_meta(Some(&dir), "sid-cache", path_str);
    assert_eq!(overridden.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(overridden.effort.as_deref(), Some("high"));
    assert_eq!(overridden.context_percent, Some(43));

    std::fs::remove_dir_all(&dir).ok();

    let mut meta = ComposerMeta::default();
    let status_json = serde_json::json!({
        "ok": true,
        "data": {
            "agent": "claude",
            "model": "claude-opus-5-5",
            "rate_limited": true,
            "live_prompt": {
                "kind": "yes_no",
                "prompt": "Continue deploy?"
            }
        }
    });
    let agent = apply_composer_status_json(&status_json.to_string(), &mut meta);
    assert_eq!(agent.as_deref(), Some("claude"));
    assert!(meta.rate_limited);
    assert!(matches!(
        meta.live_prompt,
        Some(krill_proto::screen::prompt::PromptKind::YesNo { ref prompt })
            if prompt == "Continue deploy?"
    ));
}

#[test]
fn long_clipboard_text_paste_saves_private_txt_attachment_and_quotes_cleanly() {
    let long = "line\n".repeat(7000);
    assert!(long.len() >= 32 * 1024);
    let item = gpui::ClipboardItem::new_string(long);
    let classified = classify_chat_clipboard_item(&item);
    let ChatClipboardContent::Attachments(atts) = classified else {
        panic!("expected long paste >= 32 KiB to become a file attachment");
    };
    assert_eq!(atts.len(), 1);
    let path = &atts[0].path;
    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("txt"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    std::fs::remove_file(path).ok();

    assert_eq!(
        format_chat_quote("hello\n\nworld\x1b[31m!").as_deref(),
        Some("> hello\n>\n> world!\n\n")
    );
    assert_eq!(format_chat_quote("   "), None);
}

/// Every key of a typed sentence reaches the composer: none is taken by a chat shortcut
/// (a PR screenshot once showed "Who. re. ou?", which turned out to be the synthetic typing tool
/// under the Korean input method, not the composer).
#[cfg(unix)]
#[gpui::test]
fn composer_keeps_every_typed_key(cx: &mut TestAppContext) {
    use crate::shell::tests::{open, state_path};
    let (shell, cx) = open(cx, state_path("chat-typed-keys"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(446));
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            SessionId(446),
            ChatPollSnapshot {
                bound: true,
                reset: true,
                ..ChatPollSnapshot::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    let key = local_key(SessionId(446));
    let input = shell.update(cx, |shell, _| {
        shell.chat.inputs.get(&key).unwrap().0.clone()
    });
    cx.update(|window, cx| input.update(cx, |state, cx| state.focus(window, cx)));
    cx.run_until_parked();
    let sentence = "Hi! Who are you? Answer in one short sentence.";
    cx.simulate_input(sentence);
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(input.read(cx).value().as_ref(), sentence));
}

#[test]
fn delivered_mail_renders_as_sender_notice_not_owner_bubble() {
    use work_run::{DisplayFeed, DisplayRow, NoticeKind, parse_inbound_notice};
    let pointer = "[Krill orchestration] Unread mail. From: 'worker-a' (worker_done), 'it'\\''s' (question). Read with: krill orchestration check --to 'coordinator' --run 'r1' --unread --json";
    let notice = parse_inbound_notice(pointer).unwrap();
    assert_eq!(notice.kind, NoticeKind::Message);
    assert_eq!(notice.from, ["worker-a", "it's"]);
    let legacy = parse_inbound_notice("[Krill orchestration] Unread mail. Read with: krill orchestration check --to 'c' --unread --json").unwrap();
    assert_eq!((legacy.kind, legacy.from.len()), (NoticeKind::Update, 1));

    let mail =
        parse_inbound_notice("[Krill bot mail from Scout] Subject: Daily digest\nThree new PRs.")
            .unwrap();
    assert_eq!(mail.from, ["Scout"]);
    assert_eq!(mail.detail, "Daily digest\nThree new PRs.");

    let ext = parse_inbound_notice("[Krill external message via slack | channel: C1 | from: Owen (U1)]\n<<<\nhi >> there\n>>>\nAttachments:\n- /tmp/a.png\n").unwrap();
    assert_eq!(ext.from, ["Owen (slack)"]);
    assert_eq!(ext.detail, "hi >> there\nAttachments:\n- /tmp/a.png");
    assert!(parse_inbound_notice("please check [Krill orchestration] Unread mail.").is_none());

    let items: Vec<Arc<ChatItem>> = [pointer, "real question"]
        .into_iter()
        .map(|text| {
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: text.into(),
                ..ChatItem::default()
            })
        })
        .collect();
    let feed = DisplayFeed::project(0, &items);
    assert!(matches!(
        feed.get(0),
        Some(DisplayRow::Notice { abs_idx: 0, .. })
    ));
    assert!(matches!(
        feed.get(1),
        Some(DisplayRow::Item { abs_idx: 1, .. })
    ));
}

/// Bot chats fold each settled turn behind its answer under a "Worked for" line (Orca's turn
/// fold); the running turn and an opened one keep their work in view.
#[test]
fn bot_chat_folds_settled_turns_behind_their_answer() {
    let at = |kind: ChatItemKind, text: &str, at: &str| {
        Arc::new(ChatItem {
            kind,
            text: text.into(),
            at: at.into(),
            ..Default::default()
        })
    };
    let items = vec![
        at(ChatItemKind::User, "fix it", "2026-11-22T01:00:00Z"),
        at(ChatItemKind::Assistant, "looking", "2026-11-22T01:00:02Z"),
        at(ChatItemKind::ToolCall, "Read a.rs", "2026-11-22T01:00:05Z"),
        at(ChatItemKind::ToolResult, "ok", "2026-11-22T01:00:06Z"),
        at(ChatItemKind::Assistant, "fixed", "2026-11-22T01:00:16Z"),
        at(ChatItemKind::User, "thanks", "2026-11-22T01:01:00Z"),
        at(ChatItemKind::ToolCall, "Read b.rs", "2026-11-22T01:01:01Z"),
    ];
    let shape = |fold: &work_run::TurnFold| -> Vec<String> {
        work_run::DisplayFeed::project_with_notes(0, &items, None, &[], &[], Some(fold))
            .rows()
            .iter()
            .map(|row| match row {
                work_run::DisplayRow::Item { item, .. } => item.text.clone(),
                work_run::DisplayRow::WorkRun(_) => "run".into(),
                work_run::DisplayRow::TurnBar {
                    worked_secs,
                    folds,
                    expanded,
                    ..
                } => match worked_secs {
                    Some(secs) => format!("bar:{secs}:{folds}:{expanded}"),
                    None => format!("bar:live:{folds}:{expanded}"),
                },
                _ => "other".into(),
            })
            .collect()
    };
    let live = work_run::TurnFold {
        live: true,
        fold_settled: true,
        expanded: std::collections::BTreeSet::default(),
    };
    assert_eq!(
        shape(&live),
        [
            "fix it",
            "bar:16:true:false",
            "fixed",
            "thanks",
            "bar:live:false:false",
            "run"
        ]
    );
    let non_bot_live = work_run::TurnFold {
        live: true,
        fold_settled: false,
        expanded: std::collections::BTreeSet::default(),
    };
    assert_eq!(
        shape(&non_bot_live),
        [
            "fix it",
            "run",
            "fixed",
            "thanks",
            "bar:live:false:false",
            "run"
        ]
    );
    let opened = work_run::TurnFold {
        live: false,
        fold_settled: true,
        expanded: [0].into_iter().collect(),
    };
    assert_eq!(
        shape(&opened),
        [
            "fix it",
            "bar:16:true:true",
            // "looking" is the run's own preamble line.
            "run",
            "fixed",
            "thanks",
            "run"
        ]
    );
    assert_eq!(work_run::format_turn_duration(16), "16초");
    assert_eq!(work_run::format_turn_duration(125), "2분 5초");
    assert_eq!(work_run::format_turn_duration(3_725), "1시간 2분");
}

/// Orca's memory note summary: counts while one or two kinds changed, a total past that.
#[test]
fn memory_receipt_summary_reads_like_orca() {
    let receipt = |added: usize, removed: usize, other_changes: bool| work_run::MemoryReceipt {
        added: vec!["a".into(); added],
        removed: vec!["r".into(); removed],
        other_changes,
    };
    assert_eq!(
        receipt(1, 0, false).summary(),
        "메모리 업데이트됨 · 1개 추가"
    );
    assert_eq!(
        receipt(1, 2, false).summary(),
        "메모리 업데이트됨 · 1개 추가, 2개 제거"
    );
    assert_eq!(
        receipt(1, 1, true).summary(),
        "메모리 업데이트됨 · 3개 변경"
    );
    assert_eq!(receipt(0, 0, false).summary(), "메모리 업데이트됨");
}

#[test]
fn strip_image_token_spans_markers_and_payload_whitespace_separation() {
    use gpui_component::input::{InlineToken, InputContent};

    let image_att = |path: &str| DraftAttachment {
        path: std::path::PathBuf::from(path),
        preview_path: None,
        display_name: std::path::Path::new(path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        byte_len: 42,
        is_image: true,
    };
    let img1 = image_att("/tmp/a.png");
    let img2 = image_att("/tmp/b.png");
    let spaced = image_att("/Users/owen/my shot.png");
    let tok =
        |path: &str, label: &str| InlineToken::new(format!("{IMAGE_TOKEN_PREFIX}{path}"), label);

    // Leading token directly before text (`[Image #1]이거 봐`).
    let c = InputContent::new("[Image #1]이거 봐")
        .with_token(0..10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(strip_image_token_spans(c.text(), c.tokens()), "이거 봐");
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&img1))
            .as_deref(),
        Some("/tmp/a.png 이거 봐")
    );

    // Leading token with space (`[Image #1] 이거 봐`) does not double spaces.
    let c = InputContent::new("[Image #1] 이거 봐")
        .with_token(0..10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(strip_image_token_spans(c.text(), c.tokens()), "이거 봐");
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&img1))
            .as_deref(),
        Some("/tmp/a.png 이거 봐")
    );

    // Quoted path with spaces still gets trailing space before adjacent text.
    let c = InputContent::new("[Image #1]이거 봐")
        .with_token(0..10, tok("/Users/owen/my shot.png", "[Image #1]"))
        .unwrap();
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&spaced))
            .as_deref(),
        Some("'/Users/owen/my shot.png' 이거 봐")
    );

    // Adjacent inline tokens (`[Image #1][Image #2]비교`).
    let c = InputContent::new("[Image #1][Image #2]비교")
        .with_token(0..10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap()
        .with_token(10..20, tok("/tmp/b.png", "[Image #2]"))
        .unwrap();
    assert_eq!(strip_image_token_spans(c.text(), c.tokens()), "비교");
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), &[img1.clone(), img2.clone()])
            .as_deref(),
        Some("/tmp/a.png /tmp/b.png 비교")
    );

    // Mid-text inline token with and without spaces (`앞 [Image #1] 뒤`, `앞[Image #1]뒤`).
    let prefix_len = "앞 ".len();
    let c = InputContent::new("앞 [Image #1] 뒤")
        .with_token(prefix_len..prefix_len + 10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(strip_image_token_spans(c.text(), c.tokens()), "앞 뒤");
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&img1))
            .as_deref(),
        Some("앞 /tmp/a.png 뒤")
    );

    let tight_len = "앞".len();
    let c = InputContent::new("앞[Image #1]뒤")
        .with_token(tight_len..tight_len + 10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(strip_image_token_spans(c.text(), c.tokens()), "앞 뒤");
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&img1))
            .as_deref(),
        Some("앞 /tmp/a.png 뒤")
    );

    // Image-only prompt (`[Image #1]`).
    let c = InputContent::new("[Image #1]")
        .with_token(0..10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(strip_image_token_spans(c.text(), c.tokens()), "");
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&img1))
            .as_deref(),
        Some("/tmp/a.png")
    );

    // Removed image token produces neither a path nor extra spaces.
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), &[]),
        None
    );
    let c = InputContent::new("앞[Image #1]뒤")
        .with_token(tight_len..tight_len + 10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), &[]).as_deref(),
        Some("앞뒤")
    );
    let c = InputContent::new("[Image #1][Image #2]이거 봐")
        .with_token(0..10, tok("/tmp/a.png", "[Image #1]"))
        .unwrap()
        .with_token(10..20, tok("/tmp/b.png", "[Image #2]"))
        .unwrap();
    assert_eq!(
        build_chat_payload_with_tokens(c.text(), c.tokens(), std::slice::from_ref(&img1))
            .as_deref(),
        Some("/tmp/a.png 이거 봐")
    );

    // Literal non-token `[Image #1]` and non-image tokens are preserved by `strip_image_token_spans`.
    assert_eq!(
        strip_image_token_spans("[Image #1] 이거 봐", &[]),
        "[Image #1] 이거 봐"
    );
    let mention = InlineToken::new("mention:src/main.rs", "@src/main.rs");
    let c = InputContent::new("@src/main.rs [Image #1] 봐")
        .with_token(0..12, mention)
        .unwrap()
        .with_token(13..23, tok("/tmp/a.png", "[Image #1]"))
        .unwrap();
    assert_eq!(
        strip_image_token_spans(c.text(), c.tokens()),
        "@src/main.rs 봐"
    );

    // `strip_chat_image_markers` removes case-insensitive `[Image #<digits>]` anywhere.
    assert_eq!(strip_chat_image_markers("[Image #1] 이거 봐"), "이거 봐");
    assert_eq!(strip_chat_image_markers("[Image #1]이거 봐"), "이거 봐");
    assert_eq!(strip_chat_image_markers("앞 [image #12] 뒤"), "앞 뒤");
    assert_eq!(strip_chat_image_markers("앞[IMAGE #3]뒤"), "앞 뒤");
    assert_eq!(strip_chat_image_markers("[Image #1][Image #2]"), "");
    assert_eq!(
        strip_chat_image_markers("keep [Image #] [Image #1a] [Image #1"),
        "keep [Image #] [Image #1a] [Image #1"
    );
}

#[test]
fn upload_chat_attachments_with_maps_remote_path_and_registers_preview() {
    let img = DraftAttachment {
        path: std::path::PathBuf::from("/local/shot.png"),
        preview_path: None,
        display_name: "shot.png".into(),
        byte_len: 128,
        is_image: true,
    };
    let doc = DraftAttachment {
        path: std::path::PathBuf::from("/local/notes.txt"),
        preview_path: None,
        display_name: "notes.txt".into(),
        byte_len: 64,
        is_image: false,
    };
    let uploaded = upload_chat_attachments_with(vec![img.clone(), doc.clone()], |path| {
        let name = path.file_name()?.to_str()?;
        Some(format!("/var/folders/remote/krill-paste.test/{name}"))
    })
    .expect("all uploads succeeded");
    assert_eq!(uploaded.len(), 2);
    assert_eq!(
        uploaded[0].path,
        std::path::PathBuf::from("/var/folders/remote/krill-paste.test/shot.png")
    );
    assert_eq!(
        uploaded[0].preview_path.as_deref(),
        Some(std::path::Path::new("/local/shot.png"))
    );
    assert_eq!(
        uploaded[0].preview_path(),
        std::path::Path::new("/local/shot.png")
    );
    assert_eq!(
        uploaded[1].path,
        std::path::PathBuf::from("/var/folders/remote/krill-paste.test/notes.txt")
    );
    assert_eq!(uploaded[1].preview_path, None);

    // Partial upload failure aborts the whole batch without leaking local paths.
    let failed = upload_chat_attachments_with(vec![img.clone(), doc], |path| {
        if path.ends_with("shot.png") {
            Some("/tmp/remote/shot.png".to_owned())
        } else {
            None
        }
    });
    assert!(failed.is_none());

    // Control characters in remote path are rejected.
    let invalid =
        upload_chat_attachments_with(vec![img], |_| Some("/tmp/bad\npath.png".to_owned()));
    assert!(invalid.is_none());

    // ChatImages remote preview registry resolves exact and macOS `/private/` aliases.
    let mut images = images::ChatImages::default();
    images.register_remote_preview(
        std::path::PathBuf::from("/var/folders/remote/krill-paste.test/shot.png"),
        std::path::PathBuf::from("/local/shot.png"),
    );
    assert_eq!(
        images.resolve_remote_preview(std::path::Path::new(
            "/var/folders/remote/krill-paste.test/shot.png"
        )),
        Some(std::path::Path::new("/local/shot.png"))
    );
    assert_eq!(
        images.resolve_remote_preview(std::path::Path::new(
            "/private/var/folders/remote/krill-paste.test/shot.png"
        )),
        Some(std::path::Path::new("/local/shot.png"))
    );
    assert_eq!(
        images.resolve_remote_preview(std::path::Path::new("/remote/unknown.png")),
        None
    );
}

#[test]
fn wave2b_context_cleared_cards_question_batch_and_bash_dedup() {
    use work_run::{
        BotChatCard, DisplayFeed, DisplayRow, is_context_cleared_marker, parse_bot_chat_card,
        parse_shell_approval_detail,
    };

    // Context cleared divider marker.
    assert!(is_context_cleared_marker("/clear"));
    assert!(is_context_cleared_marker("[Context cleared]"));
    assert!(is_context_cleared_marker("[Krill context cleared]"));
    assert!(!is_context_cleared_marker("please clear the cache"));

    // All 7 Orca offer/setup cards parse from structured markers.
    assert!(matches!(
        parse_bot_chat_card("[Krill card: connector-offer | c1 | Slack | Connect Slack | Read channels]"),
        Some(BotChatCard::ConnectorOffer { service, .. }) if service == "Slack"
    ));
    assert!(matches!(
        parse_bot_chat_card("[Krill card: google-offer | g1 | Connect Google | Calendar & Gmail]"),
        Some(BotChatCard::GoogleOffer { .. })
    ));
    assert!(matches!(
        parse_bot_chat_card("[Krill card: tool-added | t1 | linear_query | Added to tools]"),
        Some(BotChatCard::ToolAdded { tool_name, .. }) if tool_name == "linear_query"
    ));
    assert!(matches!(
        parse_bot_chat_card("[Krill card: webhook-setup | w1 | GitHub PRs | https://hooks.example/gh | Incoming events]"),
        Some(BotChatCard::WebhookSetup { url, .. }) if url == "https://hooks.example/gh"
    ));
    assert!(matches!(
        parse_bot_chat_card("[Krill card: import-plan | ip1 | GitHub | OpsBot | 3 schedules]"),
        Some(BotChatCard::ImportPlan { bot_name, .. }) if bot_name == "OpsBot"
    ));
    assert!(matches!(
        parse_bot_chat_card("[Krill card: import-done | id1 | OpsBot | Imported 3 schedules]"),
        Some(BotChatCard::ImportDone { bot_name, .. }) if bot_name == "OpsBot"
    ));
    assert!(matches!(
        parse_bot_chat_card("[Krill card: sign-in-offer | s1 | Antigravity | Sign in to continue]"),
        Some(BotChatCard::SignInOffer { provider, .. }) if provider == "Antigravity"
    ));

    // `#47117`: Bash approval dedups description already present in prompt text.
    let raw_json = r#"{"command":"git status --short","description":"Check git status"}"#;
    let deduped = parse_shell_approval_detail(raw_json, "Bash", "Check git status").unwrap();
    assert_eq!(deduped.command, "git status --short");
    assert!(deduped.other_arguments.is_none());
    let kept = parse_shell_approval_detail(raw_json, "Bash", "Run command?").unwrap();
    assert_eq!(kept.command, "git status --short");
    assert!(
        kept.other_arguments
            .as_deref()
            .is_some_and(|s| s.contains("Check git status"))
    );

    // Consecutive questions group into QuestionBatch; single question stays DisplayRow::Item.
    let items: Vec<Arc<ChatItem>> = vec![
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "/clear".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::Question,
            text: "First?".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::Question,
            text: "Second?".into(),
            ..Default::default()
        }),
    ];
    let feed = DisplayFeed::project(0, &items);
    assert!(matches!(
        feed.get(0),
        Some(DisplayRow::ContextCleared { abs_idx: 0 })
    ));
    assert!(matches!(
        feed.get(1),
        Some(DisplayRow::QuestionBatch { items }) if items.len() == 2
    ));

    let single = vec![Arc::new(ChatItem {
        kind: ChatItemKind::Question,
        text: "Only one?".into(),
        ..Default::default()
    })];
    let single_feed = DisplayFeed::project(0, &single);
    assert!(matches!(
        single_feed.get(0),
        Some(DisplayRow::Item { abs_idx: 0, .. })
    ));

    // CLI version & hostname helpers.
    assert_eq!(parse_cli_version("1.5.16\n").as_deref(), Some("1.5.16"));
    assert_eq!(
        parse_cli_version("antigravity cli v2.0.1-beta").as_deref(),
        Some("2.0.1-beta")
    );
    assert!(
        local_machine_hostname()
            .as_deref()
            .is_some_and(|h| !h.trim().is_empty())
    );
}

#[test]
fn worker_dock_counts_only_actively_working_workers_and_maps_exited_to_stopped() {
    use krill_proto::control::AgentState;
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
        Run, RunStatus,
    };
    use std::collections::{BTreeSet, HashMap};

    let now_ms = 1_800_000_000_000u64;
    let mk_dispatch = |id: &str, name: &str, sid: u64, status: DispatchStatus| Dispatch {
        id: id.into(),
        run_id: "run-1".into(),
        task_id: None,
        worker_name: name.into(),
        agent: "claude".into(),
        session_id: Some(sid),
        depth: 1,
        cwd: "/tmp/repo".into(),
        prompt: "work".into(),
        status,
        summary: None,
        archived_output: None,
        started_at_ms: now_ms - 60_000,
        ended_at_ms: (status != DispatchStatus::Active).then_some(now_ms - 10_000),
        release_state: DispatchReleaseState::Active,
        session_origin: DispatchSessionOrigin::Created,
        model: None,
        effort: None,
        retry_of: None,
        request_id: None,
    };
    let store = OrchestrationStore {
        runs: vec![Run {
            id: "run-1".into(),
            title: "Run 1".into(),
            coordinator_session_id: Some(100),
            status: RunStatus::Active,
            created_at_ms: now_ms - 120_000,
            updated_at_ms: now_ms - 10_000,
        }],
        dispatches: vec![
            mk_dispatch("d-work-1", "w-work-1", 201, DispatchStatus::Active),
            mk_dispatch("d-work-2", "w-work-2", 202, DispatchStatus::Active),
            mk_dispatch("d-wait", "w-wait", 203, DispatchStatus::Active),
            mk_dispatch("d-idle", "w-idle", 204, DispatchStatus::Active),
            mk_dispatch("d-exited", "w-exited", 205, DispatchStatus::Active),
            mk_dispatch("d-vanished", "w-vanished", 206, DispatchStatus::Active),
            mk_dispatch("d-done", "w-done", 207, DispatchStatus::Succeeded),
        ],
        ..OrchestrationStore::default()
    };
    let mut sessions = HashMap::new();
    sessions.insert(
        SessionId(201),
        worker_dock::SessionObservation {
            state: AgentState::Working,
            exited: false,
            since_ms: now_ms - 5_000,
        },
    );
    sessions.insert(
        SessionId(202),
        worker_dock::SessionObservation {
            state: AgentState::Working,
            exited: false,
            since_ms: now_ms - 4_000,
        },
    );
    sessions.insert(
        SessionId(203),
        worker_dock::SessionObservation {
            state: AgentState::Waiting,
            exited: false,
            since_ms: now_ms - 3_000,
        },
    );
    sessions.insert(
        SessionId(204),
        worker_dock::SessionObservation {
            state: AgentState::Done,
            exited: false,
            since_ms: now_ms - 2_000,
        },
    );
    sessions.insert(
        SessionId(205),
        worker_dock::SessionObservation {
            state: AgentState::Exited,
            exited: true,
            since_ms: now_ms - 1_000,
        },
    );
    // Session 206 intentionally absent (cut off / vanished).

    let snap = worker_dock::build_worker_dock_snapshot(
        &store,
        SessionId(100),
        &sessions,
        &BTreeSet::new(),
        &BTreeSet::new(),
        now_ms,
    );
    assert_eq!(
        snap.active_count, 2,
        "only actively Working workers count toward active_count"
    );
    assert_eq!(snap.needs_you_count, 1);
    assert_eq!(snap.failed_count, 2);
    assert_eq!(snap.rows.len(), 6, "Succeeded dispatch is omitted");
    assert_eq!(snap.rows[0].dispatch_id, "d-wait", "NeedsYou leads");
    let exited_row = snap
        .rows
        .iter()
        .find(|r| r.dispatch_id == "d-exited")
        .expect("exited worker present");
    let vanished_row = snap
        .rows
        .iter()
        .find(|r| r.dispatch_id == "d-vanished")
        .expect("vanished worker present");
    assert_eq!(exited_row.state, worker_dock::WorkerDockState::Stopped);
    assert_eq!(vanished_row.state, worker_dock::WorkerDockState::Stopped);
    assert!(exited_row.clearable);
    assert!(
        !exited_row
            .state
            .label()
            .to_ascii_lowercase()
            .contains("unavailable")
    );
}

#[test]
fn worker_dock_retains_at_most_four_recent_unacknowledged_failures_within_four_hours() {
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, MessageType,
        OrchMessage, OrchestrationStore, Run, RunStatus,
    };
    use std::collections::{BTreeSet, HashMap};

    let now_ms = 1_800_000_000_000u64;
    let mk_fail = |id: &str, name: &str, ended_offset_ms: u64, status: DispatchStatus| Dispatch {
        id: id.into(),
        run_id: "run-f".into(),
        task_id: None,
        worker_name: name.into(),
        agent: "codex".into(),
        session_id: None,
        depth: 1,
        cwd: "/tmp/repo".into(),
        prompt: "work".into(),
        status,
        summary: None,
        archived_output: None,
        started_at_ms: now_ms - ended_offset_ms - 10_000,
        ended_at_ms: Some(now_ms - ended_offset_ms),
        release_state: DispatchReleaseState::Active,
        session_origin: DispatchSessionOrigin::Created,
        model: None,
        effort: None,
        retry_of: None,
        request_id: None,
    };
    let mut retried = mk_fail(
        "f-retried-old",
        "worker-retry",
        15_000,
        DispatchStatus::Failed,
    );
    retried.task_id = Some("task-r".into());
    let mut retry_attempt = mk_fail(
        "f-retry-new",
        "worker-retry",
        5_000,
        DispatchStatus::Succeeded,
    );
    retry_attempt.task_id = Some("task-r".into());
    retry_attempt.retry_of = Some("f-retried-old".into());

    let store = OrchestrationStore {
        runs: vec![Run {
            id: "run-f".into(),
            title: "Failures".into(),
            coordinator_session_id: Some(50),
            status: RunStatus::Active,
            created_at_ms: now_ms - 20_000_000,
            updated_at_ms: now_ms,
        }],
        dispatches: vec![
            mk_fail("f-1", "w1", 60_000, DispatchStatus::Failed),
            mk_fail("f-2", "w2", 50_000, DispatchStatus::Stopped),
            mk_fail("f-3", "w3", 40_000, DispatchStatus::Failed),
            mk_fail("f-4", "w4", 30_000, DispatchStatus::Abandoned),
            mk_fail("f-5", "w5", 20_000, DispatchStatus::Failed),
            mk_fail(
                "f-expired",
                "w-old",
                worker_dock::FAILURE_RETENTION_MS + 1_000,
                DispatchStatus::Failed,
            ),
            mk_fail("f-owner-stop", "w-owner", 10_000, DispatchStatus::Stopped),
            mk_fail("f-acked", "w-acked", 10_000, DispatchStatus::Failed),
            retried,
            retry_attempt,
        ],
        messages: vec![OrchMessage {
            id: "m-ack".into(),
            run_id: Some("run-f".into()),
            task_id: None,
            dispatch_id: Some("f-acked".into()),
            from: "w-acked".into(),
            to: "coordinator".into(),
            msg_type: MessageType::WorkerDone,
            summary: "failed".into(),
            body: String::new(),
            reply_to: None,
            acked: true,
            created_at_ms: now_ms - 5_000,
        }],
        ..OrchestrationStore::default()
    };
    let mut owner_stopped = BTreeSet::new();
    owner_stopped.insert("f-owner-stop".to_owned());

    let snap = worker_dock::build_worker_dock_snapshot(
        &store,
        SessionId(50),
        &HashMap::new(),
        &BTreeSet::new(),
        &owner_stopped,
        now_ms,
    );
    assert_eq!(snap.active_count, 0);
    assert_eq!(
        snap.rows.len(),
        worker_dock::MAX_RECENT_FAILURES,
        "capped at 4 newest failures"
    );
    let ids: Vec<&str> = snap.rows.iter().map(|r| r.dispatch_id.as_str()).collect();
    assert_eq!(ids, vec!["f-5", "f-4", "f-3", "f-2"]);

    // Clearing one removes it and lets the 5th eligible failure surface only if not cleared.
    let mut cleared = BTreeSet::new();
    cleared.insert("f-5".to_owned());
    let after_clear = worker_dock::build_worker_dock_snapshot(
        &store,
        SessionId(50),
        &HashMap::new(),
        &cleared,
        &owner_stopped,
        now_ms,
    );
    let after_ids: Vec<&str> = after_clear
        .rows
        .iter()
        .map(|r| r.dispatch_id.as_str())
        .collect();
    assert_eq!(after_ids, vec!["f-4", "f-3", "f-2", "f-1"]);
}

#[test]
fn temporary_worker_banner_and_bot_chat_lineage_rules() {
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
        Run, RunStatus,
    };
    use std::collections::BTreeSet;

    let now_ms = 1_800_000_000_000u64;
    let store = OrchestrationStore {
        runs: vec![
            Run {
                id: "run-bot".into(),
                title: "Bot run".into(),
                coordinator_session_id: Some(10),
                status: RunStatus::Active,
                created_at_ms: now_ms - 100_000,
                updated_at_ms: now_ms,
            },
            Run {
                id: "run-sub".into(),
                title: "Sub run".into(),
                coordinator_session_id: Some(20),
                status: RunStatus::Active,
                created_at_ms: now_ms - 50_000,
                updated_at_ms: now_ms,
            },
            Run {
                id: "run-plain".into(),
                title: "Plain run".into(),
                coordinator_session_id: Some(99),
                status: RunStatus::Active,
                created_at_ms: now_ms - 50_000,
                updated_at_ms: now_ms,
            },
        ],
        dispatches: vec![
            Dispatch {
                id: "d-running".into(),
                run_id: "run-bot".into(),
                task_id: None,
                worker_name: "w-1".into(),
                agent: "claude".into(),
                session_id: Some(20),
                depth: 1,
                cwd: "/tmp".into(),
                prompt: "p".into(),
                status: DispatchStatus::Active,
                summary: None,
                archived_output: None,
                started_at_ms: now_ms - 40_000,
                ended_at_ms: None,
                release_state: DispatchReleaseState::Active,
                session_origin: DispatchSessionOrigin::Created,
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            },
            Dispatch {
                id: "d-settled".into(),
                run_id: "run-sub".into(),
                task_id: None,
                worker_name: "w-sub".into(),
                agent: "codex".into(),
                session_id: Some(30),
                depth: 2,
                cwd: "/tmp".into(),
                prompt: "p".into(),
                status: DispatchStatus::Succeeded,
                summary: None,
                archived_output: None,
                started_at_ms: now_ms - 40_000,
                ended_at_ms: Some(now_ms - 25_000),
                release_state: DispatchReleaseState::Active,
                session_origin: DispatchSessionOrigin::Created,
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            },
            Dispatch {
                id: "d-borrowed".into(),
                run_id: "run-bot".into(),
                task_id: None,
                worker_name: "w-borrowed".into(),
                agent: "claude".into(),
                session_id: Some(40),
                depth: 1,
                cwd: "/tmp".into(),
                prompt: "p".into(),
                status: DispatchStatus::Active,
                summary: None,
                archived_output: None,
                started_at_ms: now_ms - 40_000,
                ended_at_ms: None,
                release_state: DispatchReleaseState::Active,
                session_origin: DispatchSessionOrigin::Borrowed,
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            },
            Dispatch {
                id: "d-plain".into(),
                run_id: "run-plain".into(),
                task_id: None,
                worker_name: "w-plain".into(),
                agent: "claude".into(),
                session_id: Some(50),
                depth: 1,
                cwd: "/tmp".into(),
                prompt: "p".into(),
                status: DispatchStatus::Active,
                summary: None,
                archived_output: None,
                started_at_ms: now_ms - 40_000,
                ended_at_ms: None,
                release_state: DispatchReleaseState::Active,
                session_origin: DispatchSessionOrigin::Created,
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            },
        ],
        ..OrchestrationStore::default()
    };

    let kept = BTreeSet::new();
    let running =
        worker_dock::temporary_worker_banner_for_session(&store, SessionId(20), &kept, now_ms)
            .expect("running created worker shows banner");
    assert_eq!(running.phase, worker_dock::TemporaryWorkerPhase::Running);

    let settled =
        worker_dock::temporary_worker_banner_for_session(&store, SessionId(30), &kept, now_ms)
            .expect("settled created worker shows countdown banner");
    assert_eq!(
        settled.phase,
        worker_dock::TemporaryWorkerPhase::Settled {
            remaining_ms: 95_000
        }
    );
    assert_eq!(worker_dock::format_worker_countdown(95_000), "1:35");
    assert_eq!(worker_dock::format_worker_countdown(0), "0:00");

    assert!(
        worker_dock::temporary_worker_banner_for_session(&store, SessionId(40), &kept, now_ms)
            .is_none(),
        "borrowed sessions never show temporary worker banner"
    );

    let mut kept_after = BTreeSet::new();
    kept_after.insert("d-settled".to_owned());
    assert!(
        worker_dock::temporary_worker_banner_for_session(
            &store,
            SessionId(30),
            &kept_after,
            now_ms
        )
        .is_none(),
        "Keep open hides the banner"
    );

    // Lineage: session 10 is a bot chat -> both direct worker (20) and nested sub-worker (30)
    // default to chat view; borrowed (40) and non-bot worker (50) do not.
    let is_bot = |sid: SessionId| sid == SessionId(10);
    assert!(worker_dock::is_bot_chat_worker_lineage(
        &store,
        SessionId(20),
        is_bot
    ));
    assert!(worker_dock::is_bot_chat_worker_lineage(
        &store,
        SessionId(30),
        is_bot
    ));
    assert!(!worker_dock::is_bot_chat_worker_lineage(
        &store,
        SessionId(40),
        is_bot
    ));
    assert!(!worker_dock::is_bot_chat_worker_lineage(
        &store,
        SessionId(50),
        is_bot
    ));
}

#[test]
fn side_chat_pill_parsing_and_support_rules() {
    let btw = side_chat::parse_leading_side_chat_command("/btw what does the fork keep?")
        .expect("parses /btw");
    assert_eq!(btw.prefix, side_chat::SideChatPrefix::btw());
    assert_eq!(btw.rest, "what does the fork keep?");
    assert_eq!(
        btw.prefix.compose(btw.rest),
        "/btw what does the fork keep?"
    );

    let side = side_chat::parse_leading_side_chat_command("/SIDE quick check")
        .expect("case-insensitive /side");
    assert_eq!(side.prefix.command, "/SIDE");
    assert_eq!(side.rest, "quick check");
    assert_eq!(side.prefix.compose(side.rest), "/SIDE quick check");

    assert!(side_chat::parse_leading_side_chat_command("/btw").is_none());
    assert!(side_chat::parse_leading_side_chat_command("/side").is_none());
    assert!(side_chat::parse_leading_side_chat_command("hello /btw world").is_none());
    assert!(side_chat::supports_side_chat("claude", false));
    assert!(side_chat::supports_side_chat("codex", false));
    assert!(!side_chat::supports_side_chat("claude", true));
    assert!(!side_chat::supports_side_chat("zsh", false));
}

#[test]
fn cross_message_lightbox_collection_and_bounds_stepping() {
    #[cfg(windows)]
    let (a, b, diag, c) = (
        r"C:\tmp\a.png",
        r"C:\tmp\b.png",
        r"C:\tmp\diag.png",
        r"C:\tmp\c.png",
    );
    #[cfg(not(windows))]
    let (a, b, diag, c) = ("/tmp/a.png", "/tmp/b.png", "/tmp/diag.png", "/tmp/c.png");
    let items = vec![
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "[Image #1] [Image #2] first".into(),
            file_path: format!("{a}\n{b}"),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: format!(
                "Local ![diag]({diag}) and remote ![gh](https://github.com/user-attachments/assets/1234)"
            ),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "second".into(),
            file_path: c.into(),
            ..Default::default()
        }),
    ];
    let gallery = images::collect_chat_lightbox_images(10, &items, false, |_| None);
    let paths: Vec<&std::path::Path> = gallery.iter().map(|g| g.path.as_path()).collect();
    assert_eq!(
        paths,
        vec![
            std::path::Path::new(a),
            std::path::Path::new(b),
            std::path::Path::new(diag),
            std::path::Path::new(c),
        ]
    );
    assert_eq!(images::step_image_index(0, 4, -1), None);
    assert_eq!(images::step_image_index(0, 4, 1), Some(1));
    assert_eq!(images::step_image_index(2, 4, 1), Some(3));
    assert_eq!(images::step_image_index(3, 4, 1), None);
    assert_eq!(images::step_image_index(0, 1, 1), None);
}

#[test]
fn selection_quote_formatting_and_reusable_composer_hook() {
    struct MockCommentBox {
        draft: String,
        focused: bool,
        accepts: bool,
    }
    impl selection_quote::SelectionQuoteTarget for MockCommentBox {
        fn accepts_quote(&self) -> bool {
            self.accepts
        }
        fn current_draft(&self) -> String {
            self.draft.clone()
        }
        fn set_draft_and_focus(&mut self, next: String) {
            self.draft = next;
            self.focused = true;
        }
    }

    assert_eq!(
        selection_quote::format_selection_quote("first line\n\nsecond line"),
        Some("> first line\n>\n> second line\n\n".to_owned())
    );
    assert_eq!(selection_quote::format_selection_quote("   \n  "), None);
    assert_eq!(
        selection_quote::append_selection_quote("", "hello"),
        Some("> hello\n\n".to_owned())
    );
    assert_eq!(
        selection_quote::append_selection_quote("already typed", "hello\nworld"),
        Some("already typed\n\n> hello\n> world\n\n".to_owned())
    );
    assert_eq!(
        selection_quote::append_selection_quote("already typed\n", "hello"),
        Some("already typed\n\n> hello\n\n".to_owned())
    );
    assert_eq!(
        selection_quote::append_selection_quote("already typed\n\n", "hello"),
        Some("already typed\n\n> hello\n\n".to_owned())
    );

    let mut box_ok = MockCommentBox {
        draft: "Context:".into(),
        focused: false,
        accepts: true,
    };
    assert!(selection_quote::quote_selection_for_composer(
        &mut box_ok,
        "Run checks\nThen rebase."
    ));
    assert!(box_ok.focused);
    assert_eq!(box_ok.draft, "Context:\n\n> Run checks\n> Then rebase.\n\n");

    let mut box_closed = MockCommentBox {
        draft: "Keep me".into(),
        focused: false,
        accepts: false,
    };
    assert!(!selection_quote::quote_selection_for_composer(
        &mut box_closed,
        "Ignored"
    ));
    assert_eq!(box_closed.draft, "Keep me");
    assert!(!box_closed.focused);
}

#[test]
fn perf_bench_chat_hot_paths() {
    let theme = gpui_component::highlighter::HighlightTheme::default_dark();
    let rust_code = r"use std::collections::HashMap;
use std::sync::Arc;

pub struct CacheEntry<V> {
    pub key: String,
    pub value: Arc<V>,
    pub updated_at_ms: u64,
}

pub fn lookup_or_insert<V>(
    map: &mut HashMap<String, CacheEntry<V>>,
    key: &str,
    now_ms: u64,
    build: impl FnOnce() -> V,
) -> Arc<V> {
    if let Some(entry) = map.get(key) {
        if now_ms.saturating_sub(entry.updated_at_ms) < 60_000 {
            return Arc::clone(&entry.value);
        }
    }
    let val = Arc::new(build());
    map.insert(
        key.to_owned(),
        CacheEntry {
            key: key.to_owned(),
            value: Arc::clone(&val),
            updated_at_ms: now_ms,
        },
    );
    val
}
";
    let json_code = r#"{
  "ok": true,
  "data": {
    "page_start": 4096,
    "has_earlier": true,
    "next_offset": 65536,
    "agent": "claude",
    "items": [
      { "kind": "user", "text": "Optimize desktop rendering", "at": "2026-11-26T09:00:00Z" },
      { "kind": "assistant", "text": "Profiling hot render loops now.", "at": "2026-11-26T09:00:02Z" }
    ]
  }
}"#;
    // 부하로 2ms 파싱 제한을 넘기면 강조 결과가 비므로, 캐시 동작만 보도록 이 테스트에서는 제한을 끈다.
    code_view::set_parse_timeout_for_test(std::time::Duration::MAX);
    // Warmup 1st frame (Tree-sitter grammar compilation + first parse), then measure steady-state 200 frames.
    let _ = code_view::highlight_code_runs_cached("rust", rust_code, &theme);
    let _ = code_view::highlight_code_runs_cached("json", json_code, &theme);
    let t_hl = std::time::Instant::now();
    let mut hl_count = 0usize;
    for _ in 0..200 {
        hl_count += code_view::highlight_code_runs_cached("rust", rust_code, &theme).len();
        hl_count += code_view::highlight_code_runs_cached("json", json_code, &theme).len();
    }
    let hl_elapsed = t_hl.elapsed();
    assert!(hl_count > 0);

    let msg = format!(
        "Here is the optimization analysis and updated code:\n\n```rust\n{rust_code}```\n\nAnd the wire response:\n\n```json\n{json_code}\n```\n\nFinally run `cargo nextest run -p krill-app-shell` to verify."
    );
    let t_seg = std::time::Instant::now();
    let mut seg_count = 0usize;
    for _ in 0..2000 {
        seg_count += body::parse_chat_segments_cached(&msg).len();
    }
    let seg_elapsed = t_seg.elapsed();
    assert_eq!(seg_count, 2000 * 5);

    // 128-item chat_poll JSON page payload
    let mut json_items = Vec::new();
    for i in 0..128 {
        let kind = if i % 2 == 0 { "user" } else { "assistant" };
        json_items.push(serde_json::json!({
            "kind": kind,
            "title": "",
            "text": format!("Message #{i}: Detailed explanation of render pipeline caching, IPC pooling, and frame stability across workspaces."),
            "tool_id": "",
            "file_path": "",
            "detail": "",
            "at": "2026-11-26T09:10:00Z",
            "options": [],
            "multi_select": false,
            "is_error": false,
        }));
    }
    let raw_page = serde_json::json!({
        "ok": true,
        "data": {
            "page_start": 1024,
            "has_earlier": true,
            "agent": "claude",
            "session_id": "sess-123",
            "transcript_path": "/tmp/transcript.jsonl",
            "next_offset": 98765,
            "reset": false,
            "bound": true,
            "items": json_items,
        }
    })
    .to_string();
    let t_json = std::time::Instant::now();
    let mut parsed_items = 0usize;
    for _ in 0..200 {
        let page = parse_chat_page(&raw_page).unwrap();
        parsed_items += page.snapshot.items.len();
    }
    let json_elapsed = t_json.elapsed();
    assert_eq!(parsed_items, 200 * 128);

    // 400-item DisplayFeed per-frame scan benchmark (40 user turns, assistant replies, questions)
    let mut feed_items = Vec::with_capacity(400);
    for i in 0..400 {
        let kind = if i % 10 == 0 {
            ChatItemKind::User
        } else {
            ChatItemKind::Assistant
        };
        feed_items.push(Arc::new(ChatItem {
            kind,
            text: format!(
                "Turn {i} with multiple   spaces and\nnewlines describing a detailed desktop optimization task for Krill GPUI rendering loop."
            ),
            ..ChatItem::default()
        }));
    }
    let display_feed = work_run::DisplayFeed::project(0, &feed_items);
    let t_scan = std::time::Instant::now();
    let mut turn_total = 0usize;
    for _ in 0..500 {
        let user_turns = display_feed.user_turns();
        let latest = display_feed.latest_assistant_abs_idx();
        assert!(latest.is_some());
        turn_total += user_turns.len();
    }
    let scan_elapsed = t_scan.elapsed();
    assert_eq!(turn_total, 500 * 40);
    assert_eq!(display_feed.user_turns()[0].2.len(), 48);
    assert!(display_feed.question_other_keys().is_empty());

    // Highlight cache must differentiate light vs dark themes cleanly.
    let light_theme = gpui_component::highlighter::HighlightTheme::default_light();
    let dark_runs = code_view::highlight_code_runs_cached("rust", rust_code, &theme);
    let light_runs = code_view::highlight_code_runs_cached("rust", rust_code, &light_theme);
    assert!(!dark_runs.is_empty());
    assert!(!light_runs.is_empty());
    assert_ne!(dark_runs.as_ref(), light_runs.as_ref());

    eprintln!(
        "[BENCH] chat_hot_paths: highlight x200={:.3} ms | parse_segments x2000={:.3} ms | parse_chat_page(128 items) x200={:.3} ms | feed_scan(400 rows) x500={:.3} ms",
        hl_elapsed.as_secs_f64() * 1000.0,
        seg_elapsed.as_secs_f64() * 1000.0,
        json_elapsed.as_secs_f64() * 1000.0,
        scan_elapsed.as_secs_f64() * 1000.0,
    );
}

#[gpui::test]
fn noop_chat_poll_reports_no_change(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (shell, cx) = cx.add_window_view(|_, cx| Shell::new(None, cx));
    cx.run_until_parked();

    let now = std::time::Instant::now();
    shell.update(cx, |this, _| {
        let initial_changed = this.apply_chat_poll_for_host_with_state(
            SessionId(42),
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "sid-42".into(),
                transcript_path: "/tmp/sid-42.jsonl".into(),
                next_offset: 256,
                reset: false,
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "Ready".into(),
                    ..ChatItem::default()
                }],
                context_usage: None,
            },
            None,
            krill_proto::control::AgentState::Unknown,
            now,
        );
        assert!(initial_changed, "initial bind with items must notify");

        let noop_changed = this.apply_chat_poll_for_host_with_state(
            SessionId(42),
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "sid-42".into(),
                transcript_path: "/tmp/sid-42.jsonl".into(),
                next_offset: 256,
                reset: false,
                bound: true,
                items: Vec::new(),
                context_usage: None,
            },
            None,
            krill_proto::control::AgentState::Unknown,
            now,
        );
        assert!(
            !noop_changed,
            "unchanged idle poll with empty items must not trigger redundant cx.notify()"
        );
    });
}

#[test]
fn live_phase_follows_orca_priority_stopping_tool_replying_thinking_result() {
    let quiet = work_run::LiveStream::default();
    let thinking = work_run::LiveStream {
        thinking: true,
        ..quiet
    };
    let user_only = work_run::DisplayFeed::project(
        0,
        &[Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "fix pipito".into(),
            ..Default::default()
        })],
    );
    assert_eq!(
        work_run::live_phase(&user_only, quiet, true, false),
        None,
        "the elapsed time already says it is working"
    );
    assert_eq!(
        work_run::live_phase(&user_only, thinking, true, true).as_deref(),
        Some(ctext::STOPPING.get())
    );

    let running_tool = work_run::DisplayFeed::project(
        0,
        &[
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "fix pipito".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "t1".into(),
                tool_name: "run_command".into(),
                title: "cargo test".into(),
                ..Default::default()
            }),
        ],
    );
    // Thoughts krilld still holds from before the call do not hide what is running now.
    let phase = work_run::live_phase(&running_tool, thinking, true, false).unwrap();
    assert!(
        phase.contains("cargo test"),
        "expected running tool detail, got {phase:?}"
    );
    assert_eq!(
        work_run::live_phase(&running_tool, thinking, false, false).as_deref(),
        Some(ctext::WORK_TOOL.get()),
        "the simple view names the kind of work, not the command"
    );

    let between_steps = work_run::DisplayFeed::project(
        0,
        &[
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "fix pipito".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "Checking status.rs PostInvocation mapping".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "t1".into(),
                tool_name: "read_file".into(),
                file_path: "crates/krilld/src/status.rs".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "t1".into(),
                text: "ok".into(),
                ..Default::default()
            }),
        ],
    );
    let phase = |stream| work_run::live_phase(&between_steps, stream, false, false);
    assert_eq!(phase(quiet).as_deref(), Some(ctext::WORK_RESULT.get()));
    assert_eq!(
        phase(thinking).as_deref(),
        Some(ctext::STREAMING_THINKING.get())
    );
    assert_eq!(
        phase(work_run::LiveStream {
            replying: true,
            thinking: true,
        })
        .as_deref(),
        Some(ctext::STREAMING_REPLYING.get())
    );

    let mut timing = work_run::WorkRunTimingState::default();
    let t0 = std::time::Instant::now();
    timing.sync(&user_only, krill_proto::control::AgentState::Working, t0);
    assert!(timing.is_active());
    assert_eq!(
        timing.turn_elapsed_secs(t0 + Duration::from_secs(14)),
        Some(14)
    );
    timing.sync(
        &user_only,
        krill_proto::control::AgentState::Done,
        t0 + Duration::from_secs(15),
    );
    assert!(!timing.is_active());
    assert_eq!(timing.turn_elapsed_secs(t0 + Duration::from_secs(16)), None);
}

#[test]
fn p0_1_chat_interrupt_sequence_uses_esc_for_tui_agents_and_ctrl_c_only_for_shells() {
    for agent in [
        "claude",
        "openclaude",
        "codex",
        "opencode",
        "pi",
        "omp",
        "cursor",
        "CLAUDE",
        " Codex ",
    ] {
        assert_eq!(
            chat_interrupt_sequence(agent),
            b"\x1b",
            "interactive TUI agent {agent} must always receive Esc (never Ctrl-C)"
        );
    }
    for agent in ["agy", "antigravity", "gemini"] {
        assert_eq!(
            chat_interrupt_sequence(agent),
            krill_proto::agent::interrupt_sequence(agent),
            "desktop chat_interrupt_sequence must delegate {agent} cleanly to krill_proto"
        );
    }
    for shell_name in ["", "zsh", "bash", "fish", "unknown-cli"] {
        assert_eq!(
            chat_interrupt_sequence(shell_name),
            b"\x03",
            "raw shell/unknown session {shell_name:?} should receive Ctrl-C"
        );
    }
}

#[test]
fn p0_3_localize_composer_notice_maps_backend_reasons_without_english_leaks() {
    let cases = [
        (
            "Wait for Claude to finish the current turn.",
            true,
            ctext::PICKER_WAIT.get(),
        ),
        (
            "Still loading models...",
            false,
            ctext::PICKER_LOADING.get(),
        ),
        (
            "claude CLI not found in PATH",
            false,
            ctext::PICKER_CLI_NOT_FOUND.get(),
        ),
        (
            "Requires codex >= 0.164.0",
            false,
            ctext::PICKER_CLI_TOO_OLD.get(),
        ),
        (
            "Agent did not return its model list",
            false,
            ctext::PICKER_LIST_FAILED.get(),
        ),
        (
            "Model switching is unavailable on Windows",
            false,
            ctext::PICKER_WINDOWS_UNAVAILABLE.get(),
        ),
        (
            "Confirm in Term to finish switching",
            true,
            ctext::PICKER_CONFIRM_IN_TERM.get(),
        ),
        (
            "Model change was not confirmed",
            true,
            ctext::PICKER_NOT_CONFIRMED.get(),
        ),
        (
            "This session does not expose model switching",
            false,
            ctext::PICKER_SESSION_UNAVAILABLE.get(),
        ),
        (
            "Some unexpected daemon failure string",
            false,
            ctext::PICKER_UNAVAILABLE.get(),
        ),
    ];
    for (raw, supported, expected) in cases {
        let got = composer::localize_composer_notice(Some(raw), supported)
            .expect("error/unavailable must produce localized notice");
        assert_eq!(got.as_ref(), expected, "raw={raw}");
    }
    assert!(composer::localize_composer_notice(None, true).is_none());
    assert_eq!(
        composer::localize_composer_notice(None, false).as_deref(),
        Some(ctext::PICKER_UNAVAILABLE.get())
    );
}

#[test]
fn p0_3_resolved_efforts_and_effort_text_cover_per_model_and_extended_variants() {
    assert_eq!(composer::effort_text(" Auto "), ctext::EFFORT_AUTO.get());
    assert_eq!(
        composer::effort_text("DEFAULT"),
        ctext::EFFORT_DEFAULT.get()
    );
    assert_eq!(composer::effort_text("x-high"), ctext::EFFORT_XHIGH.get());
    assert_eq!(
        composer::effort_text("extra-high"),
        ctext::EFFORT_XHIGH.get()
    );

    // Standalone agy model with empty efforts must return empty (no effort chip).
    let agy_meta = ComposerMeta {
        supported: true,
        effort_supported: true,
        current_model_id: Some("gemini-2.5-flash".into()),
        models: vec![
            ComposerModelItem {
                id: "gemini-2.5-flash".into(),
                label: "Gemini 2.5 Flash".into(),
                efforts: vec![],
                default_effort: None,
            },
            ComposerModelItem {
                id: "gemini-4-carbon".into(),
                label: "Gemini 4 Carbon".into(),
                efforts: vec!["high".into(), "low".into()],
                default_effort: Some("high".into()),
            },
        ],
        ..Default::default()
    };
    assert!(
        composer::resolved_efforts_for_model("agy", Some(&agy_meta), Some("gemini-2.5-flash"))
            .is_empty()
    );
    assert_eq!(
        composer::resolved_efforts_for_model("agy", Some(&agy_meta), Some("gemini-4-carbon")),
        vec!["low", "high"]
    );

    // Unsupported effort clears choices even if model has efforts.
    let no_effort_meta = ComposerMeta {
        effort_supported: false,
        ..agy_meta
    };
    assert!(
        composer::resolved_efforts_for_model("agy", Some(&no_effort_meta), Some("gemini-4-carbon"))
            .is_empty()
    );
    // Unknown empty agent must NOT default to Claude's choices.
    assert!(composer::resolved_efforts_for_model("", None, None).is_empty());
}

#[test]
fn chat_35_oversized_fence_skips_highlight_and_uses_segment_cache() {
    let huge = "let x = 1;\n".repeat(7_000); // > 64 KiB
    assert!(huge.len() > 64 * 1024);
    let theme = gpui_component::highlighter::HighlightTheme::default_dark();
    let highlights = super::code_view::highlight_code_runs_cached("rust", &huge, &theme);
    assert!(
        highlights.is_empty(),
        "oversized code block must fall back to plain monospace without running syntax highlight"
    );
    let fenced = format!("intro\n```rust\n{huge}```\noutro");
    let first = super::body::parse_chat_segments_cached(&fenced);
    let second = super::body::parse_chat_segments_cached(&fenced);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
}

#[test]
fn bot_31_markdown_local_image_paths_handles_spaces_angle_brackets_and_file_urls() {
    let dir = std::env::temp_dir().join(format!("krill-img-paths-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img1 = dir.join("my photo.png");
    let img2 = dir.join("shot 2.png");
    std::fs::write(&img1, b"png").unwrap();
    std::fs::write(&img2, b"png").unwrap();
    let encoded_url = format!("file://{}", img1.to_string_lossy().replace(' ', "%20"));
    let md = format!(
        "![one]({encoded_url})\n![two](<{}> \"cap\")\n![three]({} \"title\")",
        img1.display(),
        img2.display()
    );
    let found = super::images::markdown_local_image_paths(&md);
    assert!(found.contains(&img1), "expected {img1:?} in {found:?}");
    assert!(found.contains(&img2), "expected {img2:?} in {found:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn chat_08_worker_dock_unknown_state_is_starting_then_idle_never_working() {
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
        Run, RunStatus,
    };
    let mut store = OrchestrationStore::default();
    let now_ms: u64 = 1_000_000;
    store.runs.push(Run {
        id: "run-1".into(),
        title: "Test".into(),
        coordinator_session_id: Some(1),
        status: RunStatus::Active,
        created_at_ms: now_ms - 60_000,
        updated_at_ms: now_ms,
    });
    store.dispatches.push(Dispatch {
        id: "disp-start".into(),
        run_id: "run-1".into(),
        task_id: None,
        worker_name: "starter".into(),
        agent: "claude".into(),
        session_id: Some(9),
        depth: 1,
        cwd: "/tmp".into(),
        prompt: "booting".into(),
        status: DispatchStatus::Active,
        summary: None,
        archived_output: None,
        started_at_ms: now_ms - 5_000,
        ended_at_ms: None,
        release_state: DispatchReleaseState::Active,
        session_origin: DispatchSessionOrigin::Created,
        model: None,
        effort: None,
        retry_of: None,
        request_id: None,
    });
    store.dispatches.push(Dispatch {
        id: "disp-stale".into(),
        run_id: "run-1".into(),
        task_id: None,
        worker_name: "unbound".into(),
        agent: "codex".into(),
        session_id: None,
        depth: 1,
        cwd: "/tmp".into(),
        prompt: "unbound".into(),
        status: DispatchStatus::Active,
        summary: None,
        archived_output: None,
        started_at_ms: now_ms - 30_000,
        ended_at_ms: None,
        release_state: DispatchReleaseState::Active,
        session_origin: DispatchSessionOrigin::Created,
        model: None,
        effort: None,
        retry_of: None,
        request_id: None,
    });
    let mut sessions = std::collections::HashMap::new();
    sessions.insert(
        SessionId(9),
        super::worker_dock::SessionObservation {
            state: krill_proto::control::AgentState::Unknown,
            since_ms: now_ms - 5_000,
            exited: false,
        },
    );
    let empty_set = std::collections::BTreeSet::new();
    let snap = super::worker_dock::build_worker_dock_snapshot(
        &store,
        SessionId(1),
        &sessions,
        &empty_set,
        &empty_set,
        now_ms,
    );
    assert_eq!(
        snap.active_count, 0,
        "Unknown/unbound must not inflate Working count"
    );
    let start_row = snap
        .rows
        .iter()
        .find(|r| r.dispatch_id == "disp-start")
        .unwrap();
    let stale_row = snap
        .rows
        .iter()
        .find(|r| r.dispatch_id == "disp-stale")
        .unwrap();
    assert_eq!(
        start_row.state,
        super::worker_dock::WorkerDockState::Starting
    );
    assert_eq!(stale_row.state, super::worker_dock::WorkerDockState::Idle);
}

#[test]
fn display_feed_work_run_and_quote_fallback_hide_and_strip_quiet_marker() {
    let make = |kind: ChatItemKind, text: &str| {
        Arc::new(ChatItem {
            kind,
            text: text.into(),
            ..Default::default()
        })
    };
    let tool_call = |id: &str, file: &str| {
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_id: id.into(),
            tool_name: "Read".into(),
            title: file.into(),
            file_path: file.into(),
            ..Default::default()
        })
    };
    let tool_result = |id: &str, out: &str| {
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: id.into(),
            text: out.into(),
            ..Default::default()
        })
    };

    // 1. Pure quiet Assistant items are completely hidden and never become latest_assistant_abs_idx.
    let only_quiet = vec![make(ChatItemKind::Assistant, "  [[KRILL_QUIET]] \n")];
    let empty_feed = work_run::DisplayFeed::project(0, &only_quiet);
    assert!(empty_feed.is_empty());
    assert_eq!(empty_feed.latest_assistant_abs_idx(), None);

    // 2. Trailing quiet is stripped on Assistant; User prompts and mid-sentence mentions stay intact.
    let mixed = vec![
        make(ChatItemKind::User, "Why [[KRILL_QUIET]]"),
        make(ChatItemKind::Assistant, "First answer."),
        make(ChatItemKind::Assistant, "[[KRILL_QUIET]]\n[[KRILL_QUIET]]"),
        make(ChatItemKind::Assistant, "All clear.\n[[KRILL_QUIET]]  "),
        make(ChatItemKind::Assistant, "[[KRILL_QUIET]]"),
    ];
    let mixed_feed = work_run::DisplayFeed::project(10, &mixed);
    assert_eq!(mixed_feed.len(), 3);
    assert_eq!(mixed_feed.latest_assistant_abs_idx(), Some(13));
    let Some(work_run::DisplayRow::Item { abs_idx: 10, item }) = mixed_feed.get(0) else {
        panic!("expected user prompt row");
    };
    assert_eq!(item.text, "Why [[KRILL_QUIET]]");
    let Some(work_run::DisplayRow::Item { abs_idx: 13, item }) = mixed_feed.get(2) else {
        panic!("expected stripped assistant row at abs_idx 13");
    };
    assert_eq!(item.text, "All clear.");

    // Mid-sentence / backtick-wrapped mention is preserved verbatim.
    let mention = vec![make(
        ChatItemKind::Assistant,
        "End with `[[KRILL_QUIET]]` when silent.",
    )];
    let mention_feed = work_run::DisplayFeed::project(0, &mention);
    assert_eq!(mention_feed.len(), 1);
    let Some(work_run::DisplayRow::Item { item, .. }) = mention_feed.get(0) else {
        panic!("expected standalone assistant row");
    };
    assert_eq!(item.text, "End with `[[KRILL_QUIET]]` when silent.");

    // 3. WorkRun folding: pure quiet never folds as a Note and never breaks surrounding work steps,
    //    while foldable preambles strip trailing [[KRILL_QUIET]].
    let work_items = vec![
        make(ChatItemKind::Assistant, "[[KRILL_QUIET]]"),
        make(ChatItemKind::Assistant, "Checking repo.\n[[KRILL_QUIET]]"),
        make(ChatItemKind::Assistant, "[[KRILL_QUIET]]"),
        tool_call("c1", "Cargo.toml"),
        tool_result("c1", "[package]"),
        make(ChatItemKind::Assistant, "  [[KRILL_QUIET]]  "),
        tool_call("c2", "README.md"),
        tool_result("c2", "# Krill"),
        make(ChatItemKind::Assistant, "[[KRILL_QUIET]]"),
    ];
    assert!(!work_run::is_foldable_preamble(&work_items[0]));
    assert!(work_run::is_foldable_preamble(&work_items[1]));
    let foldable = work_run::compute_foldable_notes(&work_items);
    assert_eq!(
        foldable,
        vec![false, true, false, false, false, false, false, false, false]
    );
    let work_feed = work_run::DisplayFeed::project(20, &work_items);
    assert_eq!(
        work_feed.len(),
        1,
        "surrounding work steps must stay in one WorkRun"
    );
    assert_eq!(work_feed.latest_assistant_abs_idx(), None);
    let Some(work_run::DisplayRow::WorkRun(run)) = work_feed.get(0) else {
        panic!("expected single WorkRun");
    };
    assert_eq!(run.span.range(), 21..28);
    assert_eq!(
        run.steps.len(),
        3,
        "1 stripped Note + 2 paired tools, zero quiet Notes"
    );
    let work_run::WorkStep::Note { abs_idx: 21, item } = &run.steps[0] else {
        panic!("expected stripped Note at abs_idx 21");
    };
    assert_eq!(item.text, "Checking repo.");
    assert!(matches!(run.steps[1], work_run::WorkStep::Tool(_)));
    assert!(matches!(run.steps[2], work_run::WorkStep::Tool(_)));

    // 4. quote_fallback_text skips pure quiet and strips trailing quiet marker.
    assert_eq!(super::quote_fallback_text(&only_quiet), None);
    assert_eq!(
        super::quote_fallback_text(&mixed).as_deref(),
        Some("All clear.")
    );
    let user_then_quiet = vec![
        make(ChatItemKind::User, "Ping [[KRILL_QUIET]]"),
        make(ChatItemKind::Assistant, "[[KRILL_QUIET]]"),
    ];
    assert_eq!(
        super::quote_fallback_text(&user_then_quiet).as_deref(),
        Some("Ping [[KRILL_QUIET]]")
    );
    assert_eq!(
        super::quote_fallback_text(&mention).as_deref(),
        Some("End with `[[KRILL_QUIET]]` when silent.")
    );
}

#[test]
fn bot_chat_display_helpers_unwrap_soul_onboarding_kickoff() {
    let purpose = "KR PR 리뷰와 테스트 요약 담당";
    let kickoff = krill_proto::bots::soul_onboarding_kickoff("리뷰봇", purpose);
    let preamble_and_kickoff = format!(
        "You are 리뷰봇, a bot that runs in Krill.\n\nExplain a feature when it comes up.\n\n---\n\n{kickoff}"
    );

    for raw in [&kickoff, &preamble_and_kickoff] {
        let mut log = SessionChatLog::default();
        log.append_and_trim(
            vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: raw.clone(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "초안을 저장했어요.".into(),
                    ..Default::default()
                },
            ],
            10,
        );
        assert_eq!(log.request_before(1), Some(purpose));

        let user_only = vec![Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: raw.clone(),
            ..Default::default()
        })];
        assert_eq!(
            super::quote_fallback_text(&user_only).as_deref(),
            Some(purpose)
        );
        assert_eq!(super::view::user_action_raw_text(raw), purpose);
    }
}

#[test]
fn chat_payload_quoting_respects_windows_and_posix_drop_policies() {
    use gpui_component::input::{InlineToken, InputContent};
    use krill_term::paste::{DropPolicy, ShellFamily};
    use std::path::PathBuf;

    let att = |path: &str, display_name: &str, byte_len: u64, is_image: bool| DraftAttachment {
        path: PathBuf::from(path),
        preview_path: None,
        display_name: display_name.into(),
        byte_len,
        is_image,
    };

    let win_codex = DropPolicy {
        shell: ShellFamily::PowerShell,
        image_attachments: true,
        windows_images: true,
    };
    let win_pdf = att(r"C:\Users\owen\보고서.pdf", "보고서.pdf", 1200, false);
    let win_hwp = att(r"C:\Users\owen\한글 문서.hwp", "한글 문서.hwp", 2400, false);
    let win_hwpx = att(r"C:\Users\owen\공고문.hwpx", "공고문.hwpx", 3600, false);
    let win_percent = att(r"C:\Users\owen\매출 100%.pdf", "매출 100%.pdf", 400, false);
    let win_img = att(r"C:\Users\owen\it's a.png", "it's a.png", 512, true);

    let win_payload = super::build_submitted_chat_payload_with_policy(
        "요약해줘",
        &[win_pdf, win_hwp, win_hwpx, win_percent],
        win_codex,
    )
    .expect("Windows payload must build");
    assert_eq!(
        win_payload,
        "\"C:\\Users\\owen\\보고서.pdf\" \"C:\\Users\\owen\\한글 문서.hwp\" \"C:\\Users\\owen\\공고문.hwpx\" \"C:\\Users\\owen\\매출 100%.pdf\" 요약해줘"
    );

    let token_text = "봐줘 [Image #1] 확인";
    let token_start = token_text.find("[Image #1]").unwrap();
    let content = InputContent::new(token_text)
        .with_token(
            token_start..(token_start + "[Image #1]".len()),
            InlineToken::new(
                format!("{IMAGE_TOKEN_PREFIX}{}", r"C:\Users\owen\it's a.png"),
                "[Image #1]",
            ),
        )
        .unwrap();
    let win_inline = super::build_chat_payload_with_tokens_for_policy(
        content.text(),
        content.tokens(),
        &[win_img],
        win_codex,
    )
    .expect("Windows inline image payload must build");
    assert_eq!(win_inline, "봐줘 \"C:\\Users\\owen\\it's a.png\" 확인");

    let posix_codex = DropPolicy {
        shell: ShellFamily::Posix,
        image_attachments: true,
        windows_images: false,
    };
    let posix_pdf = att("/tmp/보고서.pdf", "보고서.pdf", 1200, false);
    let posix_hwp = att("/tmp/한글 문서.hwp", "한글 문서.hwp", 2400, false);
    let posix_payload = super::build_submitted_chat_payload_with_policy(
        "읽어줘",
        &[posix_pdf.clone(), posix_hwp.clone()],
        posix_codex,
    )
    .expect("POSIX payload must build");
    assert_eq!(
        posix_payload,
        "'/tmp/보고서.pdf' '/tmp/한글 문서.hwp' 읽어줘"
    );
    let posix_attach_only = super::build_submitted_chat_payload_with_policy(
        "   ",
        &[posix_pdf, posix_hwp],
        posix_codex,
    )
    .expect("POSIX attachment-only payload must build");
    assert_eq!(posix_attach_only, "'/tmp/보고서.pdf' '/tmp/한글 문서.hwp'");
}

#[test]
fn classify_chat_clipboard_rejects_finder_folder_without_attaching_icon_tiff() {
    let base = std::env::temp_dir().join(format!(
        "krill-chat-clipboard-finder-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let folder = base.join("한글패키지.pages");
    std::fs::create_dir_all(&folder).unwrap();
    let pdf_file = base.join("보고서.pdf");
    let hwp_file = base.join("한글문서.hwp");
    std::fs::write(&pdf_file, b"%PDF-1.7\n").unwrap();
    std::fs::write(&hwp_file, b"HWP").unwrap();

    let icon_tiff = gpui::Image::from_bytes(gpui::ImageFormat::Tiff, vec![0x49, 0x49, 0x2A, 0x00]);
    let screenshot_png =
        gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![0x89, 0x50, 0x4E, 0x47]);

    // 1. Existing directory/package copied in Finder with accompanying icon TIFF must NOT attach icon.
    let folder_item = gpui::ClipboardItem {
        entries: vec![
            gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                [folder.clone()].into_iter().collect(),
            )),
            gpui::ClipboardEntry::String(gpui::ClipboardString::new("한글패키지.pages".into())),
            gpui::ClipboardEntry::Image(icon_tiff.clone()),
        ],
    };
    assert!(
        matches!(
            super::classify_chat_clipboard_item(&folder_item),
            super::ChatClipboardContent::None
        ),
        "existing non-regular folder/package must not fall through to Finder icon TIFF"
    );

    // 2. Existing regular PDF & HWP copied in Finder with accompanying icon TIFF must attach files.
    let docs_item = gpui::ClipboardItem {
        entries: vec![
            gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                [pdf_file.clone(), hwp_file.clone()].into_iter().collect(),
            )),
            gpui::ClipboardEntry::String(gpui::ClipboardString::new(
                "보고서.pdf\n한글문서.hwp".into(),
            )),
            gpui::ClipboardEntry::Image(icon_tiff),
        ],
    };
    match super::classify_chat_clipboard_item(&docs_item) {
        super::ChatClipboardContent::Attachments(atts) => {
            assert_eq!(atts.len(), 2);
            assert_eq!(atts[0].display_name, "보고서.pdf");
            assert!(!atts[0].is_image);
            assert_eq!(atts[1].display_name, "한글문서.hwp");
            assert!(!atts[1].is_image);
        }
        _ => panic!("expected document attachments for Finder-copied PDF and HWP"),
    }

    // 3. Dead non-existent screenshot temp path with real PNG image still falls back to image (OWE-927).
    let dead_screenshot = gpui::ClipboardItem {
        entries: vec![
            gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                [base.join("deleted-screenshot.png")].into_iter().collect(),
            )),
            gpui::ClipboardEntry::String(gpui::ClipboardString::new(
                "deleted-screenshot.png".into(),
            )),
            gpui::ClipboardEntry::Image(screenshot_png),
        ],
    };
    match super::classify_chat_clipboard_item(&dead_screenshot) {
        super::ChatClipboardContent::Attachments(atts) => {
            assert_eq!(atts.len(), 1);
            assert!(
                atts[0].is_image,
                "dead screenshot path must fall back to saved clipboard image"
            );
            std::fs::remove_file(&atts[0].path).ok();
        }
        _ => panic!("dead screenshot path must still fall back to clipboard image attachment"),
    }

    std::fs::remove_dir_all(&base).ok();
}

#[test]
fn context_usage_badge_and_prompt_cache_ttl_countdown_math() {
    use krill_proto::agent_history::ContextUsageSnapshot;

    // Compact token formatting.
    assert_eq!(composer::format_compact_tokens(450), "450");
    assert_eq!(composer::format_compact_tokens(1_500), "1.5k");
    assert_eq!(composer::format_compact_tokens(84_000), "84k");
    assert_eq!(composer::format_compact_tokens(200_000), "200k");
    assert_eq!(composer::format_compact_tokens(1_000_000), "1M");
    assert_eq!(composer::format_compact_tokens(1_250_000), "1.3M");

    // Detailed badge label & tooltip breakdown from ContextUsageSnapshot.
    let usage = ContextUsageSnapshot {
        input_tokens: 1_200,
        cache_creation_input_tokens: 4_800,
        cache_read_input_tokens: 78_000,
        output_tokens: 450,
        context_window_tokens: 200_000,
        model: "claude-sonnet-4-5".into(),
        captured_at_ms: 1_760_000_000_000,
    };
    let (pct, badge, tip) = composer::format_context_badge_label(Some(&usage), None).unwrap();
    assert_eq!(pct, 42);
    assert_eq!(badge, "42% · 84k/200k");
    assert!(tip.contains("84k"));
    assert!(tip.contains("200k"));
    assert!(tip.contains("78k"));
    assert!(tip.contains("4.8k"));
    assert!(tip.contains("450"));

    // Fallback percentage when detailed usage is absent.
    let (fb_pct, fb_badge, _) = composer::format_context_badge_label(None, Some(67)).unwrap();
    assert_eq!(fb_pct, 67);
    assert_eq!(fb_badge, "67%");
    assert!(composer::format_context_badge_label(None, None).is_none());

    // Prompt cache TTL countdown math (5 min = 300_000 ms).
    let t0 = 1_760_000_000_000_u64;
    let ttl = 300_000_u64;
    assert_eq!(composer::prompt_cache_remaining_ms(0, t0, ttl), None);
    assert_eq!(composer::prompt_cache_remaining_ms(t0, t0, 0), None);
    assert_eq!(composer::prompt_cache_remaining_ms(t0 + 1, t0, ttl), None);
    assert_eq!(
        composer::prompt_cache_remaining_ms(t0, t0 + 1_000, ttl),
        Some(299_000)
    );
    assert_eq!(composer::format_prompt_cache_countdown(299_000), "4:59");
    assert_eq!(composer::format_prompt_cache_countdown(59_001), "1:00");
    assert_eq!(composer::format_prompt_cache_countdown(500), "0:01");
    assert_eq!(composer::prompt_cache_remaining_ms(t0, t0 + ttl, ttl), None);

    // Turn index mapping across multi-turn SessionChatLog.
    let log = SessionChatLog {
        items: vec![
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "q0".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "a0".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "q1".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "a1".into(),
                ..Default::default()
            }),
        ],
        ..Default::default()
    };
    assert_eq!(log.turn_index_for_abs_idx(0), Some(0));
    assert_eq!(log.turn_index_for_abs_idx(1), Some(0));
    assert_eq!(log.turn_index_for_abs_idx(2), Some(1));
    assert_eq!(log.turn_index_for_abs_idx(3), Some(1));
    assert_eq!(log.turn_index_for_abs_idx(4), None);
}

#[cfg(unix)]
#[gpui::test]
fn p01_p02_g01_g3_reconcile_pasted_unbracketed_assistant_eviction_remote_skew_and_bot_notes(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::bots::{BotItem, BotItemActor, BotItemEvent, BotItemEventKind, BotItemStatus};
    use krill_proto::control::AgentState;

    let (shell, cx) = crate::shell::tests::open(
        cx,
        crate::shell::tests::state_path("p01-p02-g01-g3-reconcile"),
    );
    let remote_host = krill_app_core::hosts::HostId::Remote("audit-remote-unloaded".into());
    let key = (remote_host.clone(), SessionId(901));

    // G-01: Unloaded remote host not present in `remote_hosts()` must be treated as offline.
    shell.read_with(cx, |s, cx| {
        assert!(
            s.is_remote_host_offline(&remote_host, cx),
            "G-01: unloaded remote host must be treated as offline to prevent bogus POLL_FAILED"
        );
        assert!(!s.is_remote_host_offline(&krill_app_core::hosts::HostId::Local, cx));
    });

    // P0-1 + G3:
    // 1. `<pasted_content id="6900">` multiline prompt reconciles cleanly with `Submitted` status.
    // 2. Unbracketed `" | "` flattened multiline prompt reconciles cleanly against `"\n"` draft.
    // 3. `Submitted` prompt whose text was rewritten is evicted once an `Assistant` reply arrives.
    // 4. Rebased remote host prompt with >60s clock skew reconciles via same-host `origin_at_ms`.
    // 5. Intermediate `!snap.bound` reset preserves `pending_epochs`.
    shell.update(cx, |s, _| {
        let now = std::time::Instant::now();
        // Seed initial bound transcript with a remote clock 90 seconds behind local clock.
        let remote_base_ms = 1_700_000_000_000_u64;
        let local_skewed_ms = remote_base_ms + 90_000;
        s.apply_chat_poll_for_host_with_state(
            key.1,
            remote_host.clone(),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "sid-r".into(),
                transcript_path: "/remote/sid-r.jsonl".into(),
                next_offset: 10,
                reset: false,
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "earlier".into(),
                    at: remote_base_ms.to_string(),
                    ..Default::default()
                }],
                context_usage: None,
            },
            None,
            AgentState::Done,
            now,
        );
        let epoch = s.chat.logs[&key].epoch;
        let origin_item = s.chat.logs[&key].base_index + s.chat.logs[&key].items.len();

        // Push 3 Submitted pending entries: pasted multiline, unbracketed multiline, rewritten text.
        s.chat.pending_prompts.insert(
            key.clone(),
            vec![
                PendingChatPrompt {
                    id: 1,
                    origin_item,
                    submitted_payload: "ㅇㅇ.\n신규 거래처 세팅 메뉴 지워.".into(),
                    display_text: "ㅇㅇ.\n신규 거래처 세팅 메뉴 지워.".into(),
                    attachments: Vec::new(),
                    status: PendingStatus::Submitted,
                    submitted_at_ms: local_skewed_ms,
                },
                PendingChatPrompt {
                    id: 2,
                    origin_item,
                    submitted_payload: "line a\nline b".into(),
                    display_text: "line a\nline b".into(),
                    attachments: Vec::new(),
                    status: PendingStatus::Submitted,
                    submitted_at_ms: local_skewed_ms,
                },
                PendingChatPrompt {
                    id: 3,
                    origin_item,
                    submitted_payload: "rewritten by provider".into(),
                    display_text: "rewritten by provider".into(),
                    attachments: Vec::new(),
                    status: PendingStatus::Submitted,
                    submitted_at_ms: local_skewed_ms,
                },
            ],
        );
        for id in [1, 2, 3] {
            s.chat.pending_epochs.insert((key.clone(), id), epoch);
            s.record_pending_origin_meta(&key, id, false);
        }

        // Intermediate `!snap.bound` reset poll must NOT orphan `pending_epochs`.
        s.apply_chat_poll_for_host_with_state(
            key.1,
            remote_host.clone(),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: String::new(),
                transcript_path: String::new(),
                next_offset: 0,
                reset: true,
                bound: false,
                items: Vec::new(),
                context_usage: None,
            },
            None,
            AgentState::Working,
            now,
        );
        let post_unbound_epoch = s.chat.logs[&key].epoch;
        assert_eq!(
            s.chat.pending_epochs.get(&(key.clone(), 1)),
            Some(&post_unbound_epoch),
            "intermediate !snap.bound reset must preserve pending_epochs"
        );

        // Next bound poll delivers `<pasted_content>` wrapped prompt #1, flattened `" | "` prompt #2,
        // and an Assistant reply (evicting rewritten prompt #3) — all at remote_base_ms + 5000
        // (still 85 seconds behind `local_skewed_ms`!).
        let remote_reply_ms = remote_base_ms + 5_000;
        s.apply_chat_poll_for_host_with_state(
            key.1,
            remote_host.clone(),
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "sid-r".into(),
                transcript_path: "/remote/sid-r.jsonl".into(),
                next_offset: 99,
                reset: false,
                bound: true,
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "earlier".into(),
                        at: remote_base_ms.to_string(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "\n\n<pasted_content id=\"6900\">\nㅇㅇ.\n신규 거래처 세팅 메뉴 지워.\n</pasted_content id=\"6900\">\n".into(),
                        at: remote_reply_ms.to_string(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "line a | line b".into(),
                        at: (remote_reply_ms + 100).to_string(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "운영에 올렸습니다".into(),
                        at: (remote_reply_ms + 200).to_string(),
                        ..Default::default()
                    },
                ],
                context_usage: None,
            },
            None,
            AgentState::Done,
            now,
        );
        assert!(
            !s.chat.pending_prompts.contains_key(&key),
            "P0-1/G3: all 3 pending entries (pasted, unbracketed, rewritten+replied) must reconcile/evict despite 90s remote clock skew, left: {:?}",
            s.chat.pending_prompts.get(&key)
        );
    });

    // P0-2: `bot_notes` must preserve each event's status at the time of the event (not final Done).
    let item = BotItem {
        uid: "uid-hist-1".into(),
        number: 1,
        owner_bot_id: krill_proto::bots::BotId::new("bot-1").unwrap(),
        title: "히스토리 테스트".into(),
        description: None,
        done_means: None,
        status: BotItemStatus::Done,
        close_note: None,
        links: Vec::new(),
        events: vec![
            BotItemEvent {
                id: 1,
                item_uid: "uid-hist-1".into(),
                kind: BotItemEventKind::Made,
                actor: BotItemActor::Bot {
                    bot_id: krill_proto::bots::BotId::new("bot-1").unwrap(),
                    session_id: Some(SessionId(1)),
                },
                text: String::new(),
                decisions: Vec::new(),
                created_at_ms: 1000,
            },
            BotItemEvent {
                id: 2,
                item_uid: "uid-hist-1".into(),
                kind: BotItemEventKind::Status,
                actor: BotItemActor::Bot {
                    bot_id: krill_proto::bots::BotId::new("bot-1").unwrap(),
                    session_id: Some(SessionId(1)),
                },
                text: "planned -> working".into(),
                decisions: Vec::new(),
                created_at_ms: 2000,
            },
            BotItemEvent {
                id: 3,
                item_uid: "uid-hist-1".into(),
                kind: BotItemEventKind::Status,
                actor: BotItemActor::Bot {
                    bot_id: krill_proto::bots::BotId::new("bot-1").unwrap(),
                    session_id: Some(SessionId(1)),
                },
                text: "working -> done".into(),
                decisions: Vec::new(),
                created_at_ms: 3000,
            },
        ],
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 4000,
        created_at_ms: 1000,
        updated_at_ms: 4000,
        closed_at_ms: Some(3000),
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let notes = bot_notes(&[item]);
    assert_eq!(notes.len(), 3);
    assert_eq!(notes[0].note.item_uid.as_deref(), Some("uid-hist-1"));
    assert_eq!(notes[0].note.status, BotItemStatus::Planned);
    assert_eq!(notes[1].note.status, BotItemStatus::Working);
    assert_eq!(notes[2].note.status, BotItemStatus::Done);
}

#[test]
fn compact_replies_keep_all_answer_parts_and_rebase_disclosures() {
    let mut log = SessionChatLog::default();
    let rows = [
        (ChatItemKind::User, "보고해줘"),
        (ChatItemKind::ToolCall, "read"),
        (ChatItemKind::Assistant, "요약"),
        (ChatItemKind::Assistant, "상세"),
    ];
    log.append_and_trim(
        rows.into_iter()
            .map(|(kind, text)| ChatItem {
                kind,
                text: text.into(),
                ..Default::default()
            })
            .collect(),
        10,
    );
    log.set_turn_fold(Some((false, true)));
    assert_eq!(log.request_before(3), Some("보고해줘"));
    let feed = log.display_feed();
    // Without a duration a turn bar would only repeat the run's own "Activity" line.
    assert!(
        !feed
            .rows()
            .iter()
            .any(|row| matches!(row, work_run::DisplayRow::TurnBar { .. }))
    );
    assert!(matches!(feed.rows()[1], work_run::DisplayRow::WorkRun(_)));
    assert_eq!(feed.rows().iter().filter(|row|matches!(row,work_run::DisplayRow::Item{item,..} if item.kind == ChatItemKind::Assistant)).count(),2);
    log.expanded_replies.insert(2);
    log.more_actions = Some(3);
    log.rebase_by(6);
    assert!(log.expanded_replies.contains(&8));
    assert_eq!(log.more_actions, Some(9));
    log.reset_transcript();
    assert!(log.expanded_replies.is_empty());
    assert!(log.more_actions.is_none());
}

#[test]
fn simple_live_activity_does_not_echo_commands_or_paths() {
    let feed = work_run::DisplayFeed::project(
        0,
        &[Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Bash".into(),
            text: "cat /private/work".into(),
            ..Default::default()
        })],
    );
    let work_run::DisplayRow::WorkRun(run) = &feed.rows()[0] else {
        panic!("expected a work run")
    };
    assert_eq!(run.plain_activity(), ctext::WORK_TOOL.get());
    assert!(run.running_tool_label().unwrap().contains("/private/work"));
}

#[test]
fn structured_hairline_dividers_classify_and_stay_out_of_work_runs() {
    let clear_item = ChatItem {
        kind: ChatItemKind::Assistant,
        tool_name: work_run::DIVIDER_TOOL_CONTEXT_CLEAR.into(),
        title: String::new(),
        text: String::new(),
        ..Default::default()
    };
    let switch_item = ChatItem {
        kind: ChatItemKind::Assistant,
        tool_name: work_run::DIVIDER_TOOL_HARNESS_SWITCH.into(),
        title: "Switched to Codex".into(),
        text: "ignored fallback".into(),
        ..Default::default()
    };
    let switch_fallback_item = ChatItem {
        kind: ChatItemKind::ToolResult,
        tool_name: work_run::DIVIDER_TOOL_HARNESS_SWITCH.into(),
        title: String::new(),
        text: "Claude to Codex".into(),
        ..Default::default()
    };
    let rollover_item = ChatItem {
        kind: ChatItemKind::Assistant,
        tool_name: work_run::DIVIDER_TOOL_CONTEXT_ROLLOVER.into(),
        title: "Rolled over".into(),
        text: "Context hit 90%; summarized earlier turns.".into(),
        ..Default::default()
    };
    let rollover_fallback_item = ChatItem {
        kind: ChatItemKind::Assistant,
        tool_name: work_run::DIVIDER_TOOL_CONTEXT_ROLLOVER.into(),
        title: String::new(),
        text: "Auto summary note".into(),
        ..Default::default()
    };
    let rollover_empty_item = ChatItem {
        kind: ChatItemKind::Assistant,
        tool_name: work_run::DIVIDER_TOOL_CONTEXT_ROLLOVER.into(),
        title: String::new(),
        text: String::new(),
        ..Default::default()
    };
    let normal_tool = ChatItem {
        kind: ChatItemKind::ToolCall,
        tool_name: "Bash".into(),
        tool_id: "t-1".into(),
        text: "ls".into(),
        ..Default::default()
    };

    assert_eq!(
        work_run::divider_kind(&clear_item),
        Some(work_run::DividerKind::ContextClear)
    );
    assert_eq!(
        work_run::divider_kind(&switch_item),
        Some(work_run::DividerKind::HarnessSwitch)
    );
    assert_eq!(
        work_run::divider_kind(&rollover_item),
        Some(work_run::DividerKind::ContextRollover)
    );
    assert_eq!(work_run::divider_kind(&normal_tool), None);
    assert!(work_run::is_divider_item(&clear_item));
    assert!(work_run::is_divider_item(&switch_item));
    assert!(work_run::is_divider_item(&rollover_item));
    assert!(!work_run::is_divider_item(&normal_tool));
    assert_eq!(
        work_run::divider_label(&clear_item, work_run::DividerKind::ContextClear).as_ref(),
        ctext::CONTEXT_CLEARED.get()
    );
    assert_eq!(
        work_run::divider_label(&switch_item, work_run::DividerKind::HarnessSwitch).as_ref(),
        "Switched to Codex"
    );
    assert_eq!(
        work_run::divider_label(&switch_fallback_item, work_run::DividerKind::HarnessSwitch)
            .as_ref(),
        "Claude to Codex"
    );
    let unreadable_item = ChatItem {
        title: "Earlier conversation could not be read and was not carried over".into(),
        ..switch_item.clone()
    };
    assert_eq!(
        work_run::divider_label(&unreadable_item, work_run::DividerKind::HarnessSwitch).as_ref(),
        krill_app_core::i18n::catalog::daemon_notice::BOT_HISTORY_UNREADABLE.get()
    );
    assert_eq!(
        work_run::divider_rollover_details(&rollover_item),
        (
            "Rolled over".into(),
            Some("Context hit 90%; summarized earlier turns.".into())
        )
    );
    assert_eq!(
        work_run::divider_rollover_details(&rollover_fallback_item),
        (
            krill_bots_ui::bots::i18n::DIVIDER_CONTEXT_ROLLOVER
                .get()
                .into(),
            Some("Auto summary note".into())
        )
    );
    assert_eq!(
        work_run::divider_rollover_details(&rollover_empty_item),
        (
            krill_bots_ui::bots::i18n::DIVIDER_CONTEXT_ROLLOVER
                .get()
                .into(),
            None
        )
    );

    // Dividers must split adjacent tool calls so they NEVER fold into a WorkRun or render as assistant bubbles.
    let items: Vec<Arc<ChatItem>> = vec![
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "Start task".into(),
            ..Default::default()
        }),
        Arc::new(normal_tool),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: "t-1".into(),
            text: "ok".into(),
            ..Default::default()
        }),
        Arc::new(clear_item),
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Read".into(),
            tool_id: "t-2".into(),
            text: "README.md".into(),
            ..Default::default()
        }),
        Arc::new(switch_item),
        Arc::new(rollover_item),
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Continued seamlessly".into(),
            ..Default::default()
        }),
    ];
    let feed = work_run::DisplayFeed::project(0, &items);
    let rows = feed.rows();
    assert!(
        rows.iter()
            .any(|r| matches!(r, work_run::DisplayRow::ContextCleared { abs_idx: 3 })),
        "context clear divider must be projected as DisplayRow::ContextCleared: {rows:?}"
    );
    let harness_row = rows
        .iter()
        .find(|r| {
            matches!(
                r,
                work_run::DisplayRow::HarnessSwitch { abs_idx: 5, label }
                    if label.as_ref() == "Switched to Codex"
            )
        })
        .expect("harness switch divider must be projected as DisplayRow::HarnessSwitch");
    assert!(
        !display_row_matches_query(harness_row, "codex"),
        "hairline dividers must not pollute Ctrl+F turn search hits"
    );
    let rollover_row = rows
        .iter()
        .find(|r| {
            matches!(
                r,
                work_run::DisplayRow::ContextRollover { abs_idx: 6, label, summary }
                    if label.as_ref() == "Rolled over"
                        && summary.as_deref() == Some("Context hit 90%; summarized earlier turns.")
            )
        })
        .expect("context rollover divider must be projected as DisplayRow::ContextRollover");
    assert!(
        !display_row_matches_query(rollover_row, "summarized"),
        "rollover dividers must not pollute Ctrl+F turn search hits"
    );

    // Neither divider index (3, 5, or 6) may appear inside any WorkRun or normal Item bubble.
    for row in rows {
        match row {
            work_run::DisplayRow::WorkRun(run) => {
                assert!(
                    !run.span.range().contains(&3)
                        && !run.span.range().contains(&5)
                        && !run.span.range().contains(&6),
                    "divider must never fold into WorkRun span {:?}",
                    run.span
                );
            }
            work_run::DisplayRow::Item { abs_idx, .. } => {
                assert_ne!(*abs_idx, 3, "context clear divider must not render as Item");
                assert_ne!(
                    *abs_idx, 5,
                    "harness switch divider must not render as Item"
                );
                assert_ne!(
                    *abs_idx, 6,
                    "context rollover divider must not render as Item"
                );
            }
            _ => {}
        }
    }
}

#[test]
fn work_run_prefers_translated_reasoning_and_respects_show_original() {
    // 1. `display_reasoning_text` defaults to non-empty translation and falls back cleanly.
    assert_eq!(
        work_run::display_reasoning_text("Checking files", Some("파일 확인 중"), false),
        ("파일 확인 중", true)
    );
    assert_eq!(
        work_run::display_reasoning_text("Checking files", Some("파일 확인 중"), true),
        ("Checking files", false)
    );
    assert_eq!(
        work_run::display_reasoning_text("Checking files", Some("   "), false),
        ("Checking files", false)
    );
    assert_eq!(
        work_run::display_reasoning_text("Checking files", None, false),
        ("Checking files", false)
    );

    // 2. `WorkRun` thought headline and step headline/body/copy use `translated_text`.
    let items = vec![
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: "코드 검토해줘".into(),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::Reasoning,
            text: "Inspecting Cargo.toml\nChecking dependencies".into(),
            translated_text: Some("Cargo.toml 확인 중\n의존성 점검 중".into()),
            ..Default::default()
        }),
        Arc::new(ChatItem {
            kind: ChatItemKind::Reasoning,
            text: "Reviewing settings module".into(),
            translated_text: Some("설정 모듈을 검토하고 있습니다".into()),
            ..Default::default()
        }),
    ];
    let feed = work_run::DisplayFeed::project(0, &items);
    let run = feed
        .rows()
        .iter()
        .find_map(|r| match r {
            work_run::DisplayRow::WorkRun(run) => Some(run),
            _ => None,
        })
        .expect("two consecutive reasoning items must group into a WorkRun");
    assert_eq!(run.active_detail(), "설정 모듈을 검토하고 있습니다");
    assert_eq!(
        run.active_detail_with(|abs_idx| abs_idx == 2),
        "Reviewing settings module"
    );
    assert_eq!(run.steps[0].headline(), "Cargo.toml 확인 중");
    assert_eq!(run.steps[0].headline_for(true), "Inspecting Cargo.toml");
    assert_eq!(
        run.steps[0].copy_text(),
        "Cargo.toml 확인 중\n의존성 점검 중"
    );
    assert_eq!(
        run.steps[0].copy_text_for(true),
        "Inspecting Cargo.toml\nChecking dependencies"
    );
}

#[test]
fn stream_preview_drops_what_the_transcript_already_holds() {
    let item = |kind, text: &str| {
        Arc::new(ChatItem {
            kind,
            text: text.into(),
            ..Default::default()
        })
    };
    let turn = [
        item(ChatItemKind::Assistant, "네"),
        item(ChatItemKind::User, "코드 봐줘"),
        item(ChatItemKind::Reasoning, "Reading the layout."),
        item(
            ChatItemKind::Assistant,
            "먼저 구조를 보겠습니다.\n\n- 화면\n- 데몬",
        ),
    ];
    let reply = |stream| work_run::uncommitted_stream(stream, &turn, ChatItemKind::Assistant);
    assert_eq!(reply("먼저 구조를 보겠습니다.\n- 화면\n- 데몬"), "");
    assert_eq!(
        reply("먼저 구조를 보겠습니다.\n\n- 화면\n- 데몬\n\n이제 고칩니다"),
        "이제 고칩니다"
    );
    // The log can be ahead of the last state snapshot.
    assert_eq!(reply("먼저 구조를"), "");
    // Only this turn's items count: the turn before also said "네".
    assert_eq!(reply("네, 확인했습니다"), "네, 확인했습니다");
    let thought =
        |stream| work_run::uncommitted_stream(stream, &turn, ChatItemKind::Reasoning).to_owned();
    assert_eq!(thought("Reading the layout."), "");
    assert_eq!(
        thought("Reading the layout.\nComparing files."),
        "Comparing files."
    );

    assert!(work_run::is_live_thought(
        &turn[2],
        "Reading the layout.\nComparing files."
    ));
    assert!(!work_run::is_live_thought(&turn[2], "Comparing files."));
    assert!(!work_run::is_live_thought(
        &turn[3],
        "먼저 구조를 보겠습니다."
    ));
}

#[test]
fn mail_that_starts_a_turn_gets_the_live_header_under_it() {
    let item = |kind, text: &str| {
        Arc::new(ChatItem {
            kind,
            text: text.into(),
            at: "2026-12-03T10:00:00Z".into(),
            ..Default::default()
        })
    };
    let items = [
        item(ChatItemKind::User, "시작해"),
        item(ChatItemKind::Assistant, "시작했습니다"),
        item(
            ChatItemKind::User,
            "[Krill bot mail from peer-bot] Subject: ping\ndone",
        ),
        item(ChatItemKind::Assistant, "보고를 확인합니다"),
    ];
    for skip in [0, 2] {
        let mut log = SessionChatLog::default();
        log.append_and_trim(items[skip..].iter().map(|i| (**i).clone()).collect(), 10);
        log.set_turn_fold(Some((true, true)));
        let feed = log.display_feed();
        let live: Vec<usize> = feed
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, row)| row.is_live_turn_bar())
            .map(|(ix, _)| ix)
            .collect();
        assert_eq!(live.len(), 1, "exactly one live header (skip {skip})");
        assert!(matches!(
            feed.rows()[live[0] - 1],
            work_run::DisplayRow::Notice { .. }
        ));
    }
}

#[test]
fn sent_reply_reads_back_into_its_target_and_the_words_typed() {
    use selection_quote::{ActiveReplyTarget, typed_words};
    let long = "첫 줄입니다\n\n둘째 줄은 조금 더 길게 써서 배너 한 줄에 다 들어가지 않습니다";
    for (message, label) in [
        ("짧은 말", None),
        (long, None),
        ("Token refresh needs retry policy", Some("#41".to_owned())),
        ("> 인용으로 시작하는 말", None),
    ] {
        let target = ActiveReplyTarget::from_message(message, label).unwrap();
        for words in ["세 번 다시 시도해", "> 인용\n본문\n\n마지막 줄"] {
            let sent = target.compose(words);
            let (read, typed) = ActiveReplyTarget::split(&sent).unwrap();
            assert_eq!(typed, words);
            assert_eq!(read.banner_text(), target.banner_text());
            assert_eq!(
                read.compose(typed),
                sent,
                "editing a queued reply sends it back unchanged"
            );
        }
    }
    assert_eq!(
        typed_words("> [Reply: Old words]\n\nTry again"),
        "Try again"
    );
    assert_eq!(typed_words("[답글: 폰에서 쓴 답]\n다시 해"), "다시 해");
    // A reply that was only a picture has nothing under its header once the path is lifted out.
    let (reply, typed) = ActiveReplyTarget::split("> [답글: 화면]").unwrap();
    assert_eq!((reply.banner_text().as_str(), typed), ("화면", ""));
    for plain in [
        "그냥 한 말",
        "> 인용만 한 말\n\n본문",
        "[메모: 답글 아님]\n본문",
    ] {
        assert_eq!(typed_words(plain), plain);
    }
}

#[test]
fn attached_image_paths_leave_the_prompt_words() {
    use std::path::PathBuf;
    let shot = "/var/folders/ab/T/krill-paste/clipboard-1f2e.png";
    let lift = |text: &str| images::lift_attached_images(text);
    assert_eq!(
        lift(&format!("{shot} 이거 봐줘")),
        Some((vec![PathBuf::from(shot)], "이거 봐줘".into()))
    );
    assert_eq!(
        lift(&format!("왼쪽은 '{shot}' 이고 맞지?")),
        Some((vec![PathBuf::from(shot)], "왼쪽은 이고 맞지?".into()))
    );
    // Behind a reply quote the path is not at the front, so krilld leaves it in the text.
    let (paths, words) = lift(&format!("> [답글: 화면]\n\n{shot} 여기")).unwrap();
    assert_eq!(paths, [PathBuf::from(shot)]);
    assert_eq!(words, "> [답글: 화면]\n\n여기");
    // A path the user wrote about stays: it is part of the sentence.
    assert_eq!(lift("아이콘은 /Users/me/icon.png 를 써줘"), None);
    assert_eq!(lift("krill-paste 폴더는 언제 비워져?"), None);

    let feed = work_run::DisplayFeed::project(
        0,
        &[Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: format!("이거 {shot}"),
            file_path: "/tmp/first.png".into(),
            ..Default::default()
        })],
    );
    let work_run::DisplayRow::Item { item, .. } = &feed.rows()[0] else {
        panic!("expected the prompt row")
    };
    assert_eq!(item.text, "이거");
    assert_eq!(
        images::item_image_paths(item),
        [PathBuf::from("/tmp/first.png"), PathBuf::from(shot)]
    );
}
