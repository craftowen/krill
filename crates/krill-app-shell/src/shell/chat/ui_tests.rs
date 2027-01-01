//! Interaction and geometry regressions for the native transcript.
#![cfg(unix)]
use super::*;
use crate::shell::tests::{open, state_path};
use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext, point, px, size};

pub(super) const SESSION: SessionId = SessionId(771);

pub(super) fn snapshot(items: Vec<ChatItem>) -> ChatPollSnapshot {
    ChatPollSnapshot {
        agent: "claude".into(),
        bound: true,
        items,
        session_id: "chat-ui-test".into(),
        transcript_path: "/fake/chat-ui.jsonl".into(),
        ..Default::default()
    }
}

pub(super) fn fixture<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    items: Vec<ChatItem>,
) -> (Entity<Shell>, &'a mut VisualTestContext) {
    let (shell, cx) = open(cx, state_path(name));
    shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(SESSION, snapshot(items));
        cx.notify();
    });
    cx.run_until_parked();
    (shell, cx)
}

fn selector(
    shell: &Entity<Shell>,
    cx: &VisualTestContext,
    prefix: &str,
    index: usize,
) -> &'static str {
    let pane = shell.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    Box::leak(format!("{prefix}-{}-{index}", pane.get()).into_boxed_str())
}

fn scroll(cx: &mut VisualTestContext, delta: f32) {
    let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: feed.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(delta))),
        modifiers: gpui::Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    cx.run_until_parked();
}

#[gpui::test]
fn chat_tail_follow_detaches_on_reader_scroll_and_jump_resumes_without_layout_shift(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(
        cx,
        "chat-tail",
        (0..80)
            .map(|index| ChatItem {
                kind: ChatItemKind::Assistant,
                text: format!("message {index}\n{}", "content\n".repeat(6)),
                ..Default::default()
            })
            .collect(),
    );
    cx.simulate_resize(size(px(640.), px(650.)));
    cx.run_until_parked();
    let first = selector(&shell, cx, "chat-item", 0);
    let tail = selector(&shell, cx, "chat-item", 79);
    assert!(cx.debug_bounds(first).is_none());
    assert!(cx.debug_bounds(tail).is_some());
    assert!(cx.debug_bounds("chat-jump-latest").is_none());
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    // Variable-height virtualization measures older rows as they enter the
    // viewport; use a real sequence of reader wheel gestures.
    for _ in 0..4 {
        scroll(cx, 900.);
    }
    assert!(cx.debug_bounds("chat-jump-latest").is_some());
    let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
    assert!(
        cx.debug_bounds(tail)
            .is_none_or(|bounds| bounds.top() >= feed.bottom() || bounds.bottom() <= feed.top()),
        "tail must be outside the viewport: {:?}, feed {feed:?}",
        cx.debug_bounds(tail)
    );
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "new tail".into(),
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let new_tail = selector(&shell, cx, "chat-item", 80);
    assert!(
        cx.debug_bounds(new_tail)
            .is_none_or(|bounds| bounds.top() >= feed.bottom() || bounds.bottom() <= feed.top()),
        "append must preserve the reader's position: {:?}",
        cx.debug_bounds(new_tail)
    );
    assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);
    let jump = cx.debug_bounds("chat-jump-latest").unwrap();
    cx.simulate_click(jump.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds(new_tail).is_some());
    assert!(cx.debug_bounds("chat-jump-latest").is_none());
    assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "following again\n".repeat(8),
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let following_tail = selector(&shell, cx, "chat-item", 81);
    assert!(cx.debug_bounds(following_tail).is_some());
}

#[gpui::test]
fn chat_disclosure_survives_unmount_and_resets_with_transcript_binding(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-disclosure",
        vec![ChatItem {
            kind: ChatItemKind::Reasoning,
            text: "short summary\nprivate detail".into(),
            ..Default::default()
        }],
    );
    let body = "chat-message-body";
    assert!(cx.debug_bounds(body).is_none());
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    let disclosure = cx.debug_bounds("chat-disclosure").unwrap();
    cx.simulate_click(disclosure.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds(body).is_some());
    assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);
    let term = cx.debug_bounds("chat-switch-terminal").unwrap();
    cx.simulate_click(term.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(body).is_some(),
        "disclosure must survive view unmount"
    );
    shell.update(cx, |shell, cx| {
        let mut changed = snapshot(vec![ChatItem {
            kind: ChatItemKind::ToolResult,
            text: "different transcript".into(),
            ..Default::default()
        }]);
        changed.session_id = "new-binding".into();
        shell.apply_chat_poll(SESSION, changed);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(body).is_none(),
        "a new binding must start folded"
    );
}

#[gpui::test]
fn chat_narrow_code_and_composer_actions_stay_inside_the_pane(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-narrow",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            title: "long title ".repeat(10),
            text: format!(
                "설명\n```rust\nlet long_value = \"{}\";\n```",
                "long_token_".repeat(25)
            ),
            file_path: "/a/very/long/path/to/a-source-file.rs".into(),
            ..Default::default()
        }],
    );
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-code-content").is_none());
    let expand = cx.debug_bounds("chat-reply-expand").unwrap();
    cx.simulate_click(expand.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let code = cx.debug_bounds("chat-code-content").unwrap();
    assert!(code.size.width > px(100.));
    assert!(code.left() >= overlay.left() && code.right() <= overlay.right());
    for target in [
        "desktop-chat-send",
        "chat-switch-terminal",
        "chat-copy-code",
        "chat-copy-item",
    ] {
        let bounds = cx.debug_bounds(target).unwrap();
        assert!(
            bounds.left() >= overlay.left() && bounds.right() <= overlay.right(),
            "{target}: {bounds:?} outside {overlay:?}"
        );
    }
    let copy = cx.debug_bounds("chat-copy-code").unwrap();
    cx.simulate_click(copy.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().unwrap(),
        format!("let long_value = \"{}\";", "long_token_".repeat(25))
    );
    let user = ChatItem {
        kind: ChatItemKind::User,
        text: "사용자 메시지".into(),
        ..Default::default()
    };
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(SESSION, snapshot(vec![user]));
        cx.notify();
    });
    cx.run_until_parked();
    let user_bounds = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 1))
        .unwrap();
    assert!(user_bounds.size.width < overlay.size.width);
    assert!(user_bounds.right() <= overlay.right());
}

#[gpui::test]
fn chat_empty_state_send_is_disabled_and_drafts_survive_term_switch(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-empty-draft", vec![]);
    assert!(cx.debug_bounds("chat-empty").is_some());
    let send = cx.debug_bounds("desktop-chat-send").unwrap();
    cx.simulate_click(send.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-prompt-error").is_none());
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("draft\n한글", window, cx));
            input
        })
    });
    let term = cx.debug_bounds("chat-switch-terminal").unwrap();
    cx.simulate_click(term.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();
    assert_eq!(input.read_with(cx, |state, _| state.value()), "draft\n한글");
    cx.update(|window, cx| {
        assert!(input.focus_handle(cx).is_focused(window));
    });
    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(shell.read(cx).focus.is_focused(window));
    });
}

#[gpui::test]
fn chat_wide_reading_column_matches_composer_and_stays_centered(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-reading-column",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "## Readable answer\n\n- first step\n- **second step**".into(),
            ..Default::default()
        }],
    );
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    let message = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    assert!(message.size.width < overlay.size.width / 2.);
    assert_eq!(message.size.width, composer.size.width);
    assert_eq!(message.left(), composer.left());
    assert!((message.center().x - overlay.center().x).abs() <= px(1.));
}

#[gpui::test]
fn chat_narrow_question_options_wrap_descriptions_below_left_aligned_titles(
    cx: &mut TestAppContext,
) {
    let (_shell, cx) = fixture(cx, "chat-question-wrap", vec![ChatItem {
        kind: ChatItemKind::Question, text: "선택해 주세요".into(),
        options: vec![krill_proto::agent_history::ChatQuestionOption {
            label: "긴 제목과 선택지 이름".into(),
            description: "화면이 좁아도 이 설명은 제목 아래에 여러 줄로 표시되어 내용을 끝까지 읽을 수 있어야 합니다.".into(),
        }], ..Default::default()
    }]);
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();
    let pane = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let option = cx.debug_bounds("chat-question-option").unwrap();
    let description = cx.debug_bounds("chat-option-description").unwrap();
    assert!(option.left() >= pane.left() && option.right() <= pane.right());
    assert!(
        description.size.height > px(20.),
        "description should wrap: {description:?}"
    );
    assert!(description.left() > option.left() && description.right() < option.right());
    assert!(option.size.height >= description.size.height + px(20.));
}

#[gpui::test]
fn chat_reader_anchor_survives_term_and_tab_remount_until_explicit_latest(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-reader-remount",
        (0..100)
            .map(|index| ChatItem {
                kind: ChatItemKind::Assistant,
                text: format!("message {index}\n\n{}", "Readable message body. ".repeat(8)),
                ..Default::default()
            })
            .collect(),
    );
    cx.simulate_resize(size(px(640.), px(650.)));
    cx.run_until_parked();
    for _ in 0..4 {
        scroll(cx, 900.);
    }
    let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
    let (anchor, bounds) = (1..99)
        .find_map(|index| {
            let selector = selector(&shell, cx, "chat-item", index);
            let bounds = cx.debug_bounds(selector)?;
            (bounds.top() >= feed.top() + px(12.) && bounds.bottom() <= feed.bottom() - px(12.))
                .then_some((selector, bounds))
        })
        .expect("reader must have a complete middle message in the actual viewport");
    assert!(cx.debug_bounds("chat-jump-latest").is_some());

    let terminal = cx.debug_bounds("chat-switch-terminal").unwrap();
    cx.simulate_click(terminal.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
    // Render an extra frame without Chat, so no frame-local keyed state can
    // accidentally satisfy the remount persistence contract.
    shell.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds(anchor),
        Some(bounds),
        "Term roundtrip must preserve the visible reader anchor exactly"
    );
    assert!(
        cx.debug_bounds("chat-jump-latest").is_some(),
        "Term roundtrip must preserve detached follow intent"
    );

    shell.update(cx, |shell, cx| {
        shell.layout.new_tab();
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SessionId(772));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
    shell.update(cx, |shell, cx| {
        shell.layout.activate(0);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds(anchor),
        Some(bounds),
        "tab remount must preserve the same viewport anchor"
    );
    assert!(cx.debug_bounds("chat-jump-latest").is_some());

    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "appended while reading".into(),
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds(anchor),
        Some(bounds),
        "append after remount must preserve exact reader bounds"
    );
    assert!(cx.debug_bounds("chat-jump-latest").is_some());
    let jump = cx.debug_bounds("chat-jump-latest").unwrap();
    cx.simulate_click(jump.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-jump-latest").is_none());
    let last = selector(&shell, cx, "chat-item", 100);
    let last_bounds = cx
        .debug_bounds(last)
        .expect("latest output should be rendered after explicit jump");
    assert!(last_bounds.top() < feed.bottom() && last_bounds.bottom() > feed.top());
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "follow after explicit latest".into(),
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let next = selector(&shell, cx, "chat-item", 101);
    let next_bounds = cx
        .debug_bounds(next)
        .expect("following should resume after explicit jump");
    assert!(next_bounds.top() < feed.bottom() && next_bounds.bottom() > feed.top());
    assert!(cx.debug_bounds("chat-jump-latest").is_none());

    // Duplicate views of one session own independent scroll engines. Hidden
    // tabs remain live, whereas closed/reassigned panes release their cache.
    let first_pane = shell.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    let second_pane = shell.update(cx, |shell, cx| {
        shell.layout.split(krill_app_core::layout::Axis::Horizontal);
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        cx.notify();
        pane
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        assert_eq!(shell.chat.lists.len(), 2);
        let first = &shell.chat.lists[&(first_pane, SESSION)].state;
        first.set_follow_mode(gpui::FollowMode::Normal);
        assert!(!first.is_following_tail());
        assert!(
            shell.chat.lists[&(second_pane, SESSION)]
                .state
                .is_following_tail(),
            "same-session panes must not share their scroll/follow engine"
        );
        shell.layout.activate(1);
        cx.notify();
    });
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert_eq!(
            shell.chat.lists.len(),
            2,
            "hidden tabs must retain both pane caches"
        );
        assert!(shell.chat.lists.contains_key(&(first_pane, SESSION)));
        assert!(shell.chat.lists.contains_key(&(second_pane, SESSION)));
    });
    shell.update(cx, |shell, cx| {
        shell.layout.close_tab(0);
        cx.notify();
    });
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert!(shell.chat.lists.is_empty(), "closed panes must be pruned");
    });

    let replacement = shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        cx.notify();
        pane
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        shell.chat.lists[&(replacement, SESSION)]
            .state
            .set_follow_mode(gpui::FollowMode::Normal);
        shell.layout.set_host(
            replacement,
            krill_app_core::hosts::HostId::Remote("replacement".into()),
        );
        cx.notify();
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        assert!(
            !shell.chat.lists.contains_key(&(replacement, SESSION)),
            "the previous host's list and log do not carry over"
        );
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "replacement host".into(),
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        let list = &shell.chat.lists[&(replacement, SESSION)];
        assert_eq!(
            list.host,
            krill_app_core::hosts::HostId::Remote("replacement".into())
        );
        assert!(
            list.state.is_following_tail(),
            "a new host must start at Tail"
        );
        list.state.set_follow_mode(gpui::FollowMode::Normal);
        let mut reset = snapshot(vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "replacement binding".into(),
            ..Default::default()
        }]);
        reset.reset = true;
        reset.session_id = "replacement-binding".into();
        shell.apply_chat_poll(SESSION, reset);
        cx.notify();
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        assert!(
            shell.chat.lists[&(replacement, SESSION)]
                .state
                .is_following_tail(),
            "binding/epoch reset must start at Tail"
        );
        shell.layout.set_session(replacement, SessionId(773));
        cx.notify();
    });
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert!(
            shell.chat.lists.is_empty(),
            "reassigned panes must be pruned"
        );
    });
}

/// 세션 ID는 데몬마다 따로 세므로 로컬과 원격의 같은 번호가 로그, 초안, 전송 칸을 공유하면 안 된다.
#[gpui::test]
fn same_session_number_on_two_hosts_keeps_logs_drafts_and_target_apart(cx: &mut TestAppContext) {
    let (shell, cx) = open(cx, state_path("chat-two-hosts"));
    let remote_host = krill_app_core::hosts::HostId::Remote("windows-pc".into());
    let remote_key = (remote_host.clone(), SESSION);
    let item = |text: &str| ChatItem {
        kind: ChatItemKind::Assistant,
        text: text.into(),
        ..Default::default()
    };
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let local = shell.layout.focused().unwrap();
            shell.layout.set_session(local, SESSION);
            shell.layout.split(krill_app_core::layout::Axis::Horizontal);
            let remote = shell.layout.focused().unwrap();
            shell.layout.set_host(remote, remote_host.clone());
            shell.layout.set_session(remote, SESSION);

            let local_host = krill_app_core::hosts::HostId::Local;
            shell.apply_chat_poll_for_host(
                SESSION,
                local_host,
                snapshot(vec![item("local")]),
                None,
            );
            shell.apply_chat_poll_for_host(
                SESSION,
                remote_host,
                snapshot(vec![item("remote")]),
                None,
            );
            let local_log = &shell.chat.logs[&local_key(SESSION)];
            assert_eq!(local_log.items.len(), 1);
            assert_eq!(local_log.items[0].text, "local");
            assert_eq!(shell.chat.logs[&remote_key].items[0].text, "remote");

            let local_input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            let remote_input = shell.ensure_chat_input(remote_key.clone(), window, cx);
            assert_ne!(local_input.entity_id(), remote_input.entity_id());

            shell.layout.focus(local);
            assert_eq!(shell.chat_pane(&remote_key), Some(remote));
            assert_eq!(shell.chat_pane(&local_key(SESSION)), Some(local));
        });
    });
}

#[gpui::test]
fn chat_orca_composer_controls_and_quick_menu_work_and_fit_narrow_pane(cx: &mut TestAppContext) {
    let items = vec![
        ChatItem {
            kind: ChatItemKind::User,
            text: "Inspect composer".into(),
            ..Default::default()
        },
        ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Read".into(),
            title: "Read composer.rs".into(),
            text: "crates/krill-app/src/shell/chat/composer.rs".into(),
            ..Default::default()
        },
        ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Composer is ready.".into(),
            ..Default::default()
        },
    ];
    let (shell, cx) = fixture(cx, "chat-orca-composer", items);
    cx.simulate_resize(size(px(320.), px(680.)));
    let workflow_requests: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        std::sync::Arc::default();
    let recorded = std::sync::Arc::clone(&workflow_requests);
    shell.update(cx, |shell, cx| {
        shell.chat.workflow_call = Some(std::sync::Arc::new(move |raw| {
            let req: serde_json::Value = serde_json::from_str(raw).unwrap();
            recorded.lock().unwrap().push(req.clone());
            let action = req.get("action").and_then(serde_json::Value::as_str).unwrap_or("");
            let resp = match action {
                "chat_composer" => serde_json::json!({
                    "ok": true,
                    "data": {
                        "agent": "claude",
                        "model": "claude-sonnet-4-6",
                        "model_label": "Sonnet 4.6",
                        "effort": "high",
                        "context": { "used": 84_000, "limit": 200_000, "percent": 42.0 },
                        "supported": true,
                        "effort_supported": true,
                        "efforts": ["low", "medium", "high", "xhigh", "max"],
                        "models": [
                            { "id": "default", "label": "Default (recommended)", "efforts": ["low", "medium", "high", "xhigh", "max"] },
                            { "id": "opus", "label": "Opus", "efforts": ["low", "medium", "high", "xhigh", "max"] },
                            { "id": "sonnet", "label": "Sonnet", "efforts": ["low", "medium", "high", "xhigh", "max"] }
                        ]
                    }
                }),
                "composer_models" => serde_json::json!({
                    "ok": true,
                    "data": {
                        "agent": "claude",
                        "supported": true,
                        "current": "sonnet",
                        "items": [
                            { "id": "default", "label": "Default (recommended)", "efforts": ["low", "medium", "high", "xhigh", "max"] },
                            { "id": "opus", "label": "Opus", "efforts": ["low", "medium", "high", "xhigh", "max"] },
                            { "id": "sonnet", "label": "Sonnet", "efforts": ["low", "medium", "high", "xhigh", "max"] }
                        ]
                    }
                }),
                "set_model" => {
                    let model = req.get("model").and_then(serde_json::Value::as_str).unwrap_or("opus");
                    serde_json::json!({
                        "ok": true,
                        "data": {
                            "applied": true,
                            "supported": true,
                            "model": model,
                            "label": "Opus 4.7"
                        }
                    })
                }
                "set_effort" => {
                    let effort = req.get("effort").and_then(serde_json::Value::as_str).unwrap_or("max");
                    serde_json::json!({
                        "ok": true,
                        "data": {
                            "applied": true,
                            "supported": true,
                            "effort": effort
                        }
                    })
                }
                _ => serde_json::json!({ "ok": false, "error": "unknown" }),
            };
            Ok(resp.to_string())
        }));
        shell.refresh_chat_composer(&local_key(SESSION), false, cx);
        cx.notify();
    });
    cx.run_until_parked();

    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    for selector in [
        "desktop-chat-composer",
        "chat-composer-plus",
        "chat-composer-model",
        "chat-composer-effort",
        "desktop-chat-send",
    ] {
        let target = cx.debug_bounds(selector).expect(selector);
        assert!(
            target.left() >= overlay.left() && target.right() <= overlay.right(),
            "{selector} overflowed pane horizontally: {target:?} outside {overlay:?}"
        );
    }

    assert!(cx.debug_bounds("chat-quick-model").is_none());
    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-quick-model").is_some());
    let compact = cx.debug_bounds("chat-quick-compact").unwrap();
    cx.simulate_click(compact.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-quick-model").is_none());
    shell.read_with(cx, |shell, cx| {
        let (input, _) = &shell.chat.inputs[&local_key(SESSION)];
        assert_eq!(input.read(cx).value().as_ref(), "/compact ");
    });

    assert!(cx.debug_bounds("chat-model-picker").is_none());
    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let picker = cx.debug_bounds("chat-model-picker").unwrap();
    assert!(
        picker.left() >= overlay.left() && picker.right() <= overlay.right(),
        "chat-model-picker overflowed pane horizontally: {picker:?} outside {overlay:?}"
    );
    assert!(cx.debug_bounds("chat-model-search").is_some());
    assert!(cx.debug_bounds("chat-model-picker-reason").is_none());
    // Plan A Pillar 4: clicking a model keeps popover open so effort can be adjusted right below.
    let opus_opt = cx.debug_bounds("chat-model-option-opus").unwrap();
    cx.simulate_click(opus_opt.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    shell.read_with(cx, |shell, _| {
        assert_eq!(
            shell.chat.logs[&local_key(SESSION)]
                .meta
                .current_model_id
                .as_deref(),
            Some("opus")
        );
    });

    // Clicking an effort inside the open popover applies immediately and closes it.
    let max_opt = cx.debug_bounds("chat-effort-option-max").unwrap();
    cx.simulate_click(max_opt.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_none());

    // Plan A Pillar 3: clicking the standalone effort chip opens only the 1-row effort popover.
    let effort_btn = cx.debug_bounds("chat-composer-effort").unwrap();
    cx.simulate_click(effort_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-effort-picker").is_some());
    assert!(cx.debug_bounds("chat-model-picker").is_none());
    let high_opt = cx.debug_bounds("chat-effort-option-high").unwrap();
    cx.simulate_click(high_opt.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-effort-picker").is_none());
    let actions: Vec<String> = workflow_requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|v| {
            v.get("action")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert!(actions.contains(&"chat_composer".to_owned()));
    assert!(actions.contains(&"composer_models".to_owned()));
    assert!(actions.contains(&"set_model".to_owned()));
    assert!(actions.contains(&"set_effort".to_owned()));

    let copy_btn = cx.debug_bounds("chat-copy-item").unwrap();
    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert!(shell.chat.copied_item.is_some());
    });
}

#[test]
fn composer_meta_observation_extracts_codex_and_claude_records() {
    let mut codex_meta = ComposerMeta::default();
    let turn_ctx = serde_json::json!({
        "type": "turn_context",
        "payload": {
            "model": "gpt-5.4",
            "reasoning_effort": "high"
        }
    });
    let token_cnt = serde_json::json!({
        "payload": {
            "info": {
                "last_token_usage": { "total_tokens": 64_000 },
                "model_context_window": 128_000
            }
        }
    });
    parse_transcript_record(&turn_ctx, &mut codex_meta);
    parse_transcript_record(&token_cnt, &mut codex_meta);
    assert_eq!(codex_meta.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(codex_meta.effort.as_deref(), Some("high"));
    assert_eq!(codex_meta.context_percent, Some(50));

    let mut claude_meta = ComposerMeta::default();
    let claude_msg = serde_json::json!({
        "message": {
            "model": "claude-opus-4-7",
            "usage": {
                "input_tokens": 30_000,
                "output_tokens": 10_000,
                "cache_read_input_tokens": 20_000
            }
        }
    });
    parse_transcript_record(&claude_msg, &mut claude_meta);
    assert_eq!(claude_meta.model.as_deref(), Some("claude-opus-4-7"));
    assert_eq!(
        claude_meta.context_percent, None,
        "the context window is unknown here; a 1M model must not read as full"
    );
}

#[gpui::test]
fn chat_work_run_collapses_by_default_expands_steps_without_moving_composer_and_survives_remount(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(
        cx,
        "chat-work-run-disclosure",
        vec![
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "Running verification\nChecking warnings".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "call-bash".into(),
                tool_name: "Bash".into(),
                title: "Run cargo check".into(),
                text: "cargo check -p krill-app --locked".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "call-bash".into(),
                text: "Finished check".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "Inspecting crate root\nChecking exports".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "call-read".into(),
                tool_name: "Read".into(),
                file_path: "crates/krill-app/src/lib.rs".into(),
                text: "crates/krill-app/src/lib.rs".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "call-read".into(),
                text: "pub mod ui;\n".into(),
                ..Default::default()
            },
        ],
    );

    let run_row = selector(&shell, cx, "chat-item", 0);
    assert!(cx.debug_bounds(run_row).is_some());
    assert!(
        cx.debug_bounds(selector(&shell, cx, "chat-item", 1))
            .is_none()
    );
    assert!(cx.debug_bounds("chat-work-run-toggle").is_some());
    assert!(cx.debug_bounds("chat-disclosure").is_none());
    assert!(cx.debug_bounds("chat-message-body").is_none());

    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    let toggle = cx.debug_bounds("chat-work-run-toggle").unwrap();
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);
    assert!(cx.debug_bounds("chat-disclosure").is_some());
    assert!(cx.debug_bounds("chat-message-body").is_none());

    let step_toggle = cx.debug_bounds("chat-disclosure").unwrap();
    cx.simulate_click(step_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-message-body").is_some());
    assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);

    let copy_btn = cx.debug_bounds("chat-copy-item").unwrap();
    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("pub mod ui;\n")
    );
    assert!(
        cx.debug_bounds("chat-message-body").is_some(),
        "copy button inside step header must not collapse the step"
    );

    let term = cx.debug_bounds("chat-switch-terminal").unwrap();
    cx.simulate_click(term.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());

    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-disclosure").is_some());
    assert!(cx.debug_bounds("chat-message-body").is_some());
}

#[gpui::test]
fn chat_solo_reasoning_promotes_cleanly_and_requests_keep_raw_abs_idx_after_work_run(
    cx: &mut TestAppContext,
) {
    struct Memory(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(
        cx,
        "chat-solo-promote-and-requests",
        vec![ChatItem {
            kind: ChatItemKind::Reasoning,
            text: "Planning safe rollout\nChecking preconditions".into(),
            ..Default::default()
        }],
    );

    assert!(cx.debug_bounds("chat-work-run-toggle").is_none());
    assert!(cx.debug_bounds("chat-message-body").is_none());
    let solo_disclosure = cx.debug_bounds("chat-disclosure").unwrap();
    cx.simulate_click(solo_disclosure.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-message-body").is_some());

    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![
                ChatItem {
                    kind: ChatItemKind::ToolCall,
                    tool_id: "call-1".into(),
                    tool_name: "Read".into(),
                    file_path: "deploy.sh".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::ToolResult,
                    tool_id: "call-1".into(),
                    text: "#!/bin/sh\n".into(),
                    ..Default::default()
                },
            ]),
        );
        cx.notify();
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-work-run-toggle").is_some());
    assert!(cx.debug_bounds("chat-message-body").is_none());
    let run_toggle = cx.debug_bounds("chat-work-run-toggle").unwrap();
    cx.simulate_click(run_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-message-body").is_some(),
        "step expanded while solo Reasoning must stay expanded when promoted into WorkRun"
    );

    let sent: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::default();
    let captured = Arc::clone(&sent);
    shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        shell.attach_test(pane, SESSION, ours, cx);
        shell.live.get_mut(&pane).unwrap().sock = Some(theirs);
        shell.live.get_mut(&pane).unwrap().target = Some(krill_app_core::hosts::HostTarget::local(
            krill_proto::daemon::Paths {
                socket: "/fake/socket".into(),
                holder: "/fake/holder".into(),
                krilld: "/fake/krilld".into(),
            },
        ));
        shell.paths = None;
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(
                Arc::new(Memory(krill_app_core::sidebar::Snapshot {
                    sessions: vec![krill_app_core::sidebar::Session {
                        id: SESSION,
                        status: krill_proto::control::AgentStatus {
                            state: krill_proto::control::AgentState::Waiting,
                            agent: "claude".into(),
                            ..krill_proto::control::AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: None,
                    }],
                    trees: BTreeMap::new(),
                })),
                cx,
            );
        });
        shell.chat.send_input = Some(Box::new(move |bytes| {
            captured.lock().unwrap().push(bytes);
            true
        }));
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![
                ChatItem {
                    kind: ChatItemKind::Question,
                    tool_id: "q-1".into(),
                    title: "Target".into(),
                    text: "Select environment".into(),
                    options: vec![krill_proto::agent_history::ChatQuestionOption {
                        label: "Staging".into(),
                        description: String::new(),
                    }],
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Permission,
                    tool_id: "perm-1".into(),
                    text: "deploy production".into(),
                    ..Default::default()
                },
            ]),
        );
        let ops = vec![
            krill_proto::screen::Op::Reset {
                cols: 100,
                lines: 6,
            },
            krill_proto::screen::Op::Line {
                line: 0,
                cells: "Allow deploy production? (y/n)"
                    .chars()
                    .map(|ch| Cell {
                        ch,
                        ..Default::default()
                    })
                    .collect(),
            },
        ];
        for frame in krill_proto::screen::encode_update(
            krill_proto::screen::Revision(1),
            krill_proto::screen::Seq(0),
            ops,
        )
        .unwrap()
        {
            let (kind, body) = krill_proto::ipc::read_frame(&mut frame.as_slice())
                .unwrap()
                .unwrap();
            shell.on_frame(pane, kind, &body, cx);
        }
        cx.notify();
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds(selector(&shell, cx, "chat-item", 3))
            .is_some()
    );
    assert!(
        cx.debug_bounds(selector(&shell, cx, "chat-item", 4))
            .is_some()
    );

    let approve = cx
        .debug_bounds("chat-permission-approve")
        .expect("permission approve button must render outside WorkRun");
    cx.simulate_click(approve.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(*sent.lock().unwrap(), vec![b"y\r".to_vec()]);
}

#[gpui::test]
fn chat_narrow_320px_work_run_stays_inside_pane_collapsed_and_expanded(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-work-run-narrow-320",
        vec![
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "c1".into(),
                tool_name: "Edit".into(),
                title: "Update deeply nested layout component with long description".into(),
                file_path: "/very/long/workspace/path/crates/krill-app/src/shell/chat/view.rs"
                    .into(),
                text: "diff --git a/view.rs b/view.rs".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "c1".into(),
                is_error: true,
                text: format!(
                    "error summary\n```rust\nlet wide = \"{}\";\n```",
                    "very_long_identifier_segment_".repeat(16)
                ),
                ..Default::default()
            },
        ],
    );
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();

    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let run_card = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    let run_toggle = cx.debug_bounds("chat-work-run-toggle").unwrap();
    assert!(run_card.left() >= overlay.left() && run_card.right() <= overlay.right());
    assert!(run_toggle.left() >= overlay.left() && run_toggle.right() <= overlay.right());
    assert!(
        run_toggle.size.height < px(56.),
        "collapsed 320px header must truncate on one line instead of vertical-wrapping: {run_toggle:?}"
    );

    cx.simulate_click(run_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    let step_disclosure = cx.debug_bounds("chat-disclosure").unwrap();
    let open_file = cx.debug_bounds("chat-open-file").unwrap();
    let copy_item = cx.debug_bounds("chat-copy-item").unwrap();
    for (name, bounds) in [
        ("step_disclosure", step_disclosure),
        ("open_file", open_file),
        ("copy_item", copy_item),
    ] {
        assert!(
            bounds.left() >= overlay.left() && bounds.right() <= overlay.right(),
            "{name} overflowed 320px pane: {bounds:?} outside {overlay:?}"
        );
    }

    cx.simulate_click(step_disclosure.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    let expanded_card = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    let code = cx.debug_bounds("chat-code-content").unwrap();
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    for (name, bounds) in [
        ("expanded_card", expanded_card),
        ("code", code),
        ("composer", composer),
    ] {
        assert!(
            bounds.left() >= overlay.left() && bounds.right() <= overlay.right(),
            "{name} overflowed 320px pane when expanded: {bounds:?} outside {overlay:?}"
        );
    }
}

#[gpui::test]
fn chat_composer_popovers_close_on_second_trigger_click_and_escape_and_expose_plus_a11y(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;

    let (shell, cx) = fixture(
        cx,
        "chat-composer-popover-toggle",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    cx.simulate_resize(size(px(640.), px(680.)));
    cx.run_until_parked();

    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_mouse_move(plus.center(), None, gpui::Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("tooltip:chat-composer-plus").is_some(),
        "closed quick-commands button must show hover tooltip"
    );

    // Open quick menu via +, confirm tooltip hides while open, and confirm 2nd click closes it.
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-quick-model").is_some());
    cx.simulate_mouse_move(plus.center(), None, gpui::Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("tooltip:chat-composer-plus").is_none(),
        "open quick menu must suppress trigger tooltip"
    );

    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-quick-model").is_none(),
        "clicking + while quick menu is open must close it without reopening"
    );

    // Reopen quick menu: IME Escape keeps it open, unmarked Escape closes it.
    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-quick-model").is_some());
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let (input, _) = &shell.chat.inputs[&local_key(SESSION)];
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
            });
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-quick-model").is_some(),
        "IME Escape cancellation must not dismiss quick menu"
    );
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let (input, _) = &shell.chat.inputs[&local_key(SESSION)];
            input.update(cx, |state, cx| state.unmark_text(window, cx));
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-quick-model").is_none());

    // Model picker: 1st click opens, 2nd click on trigger closes, Escape closes.
    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());

    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-model-picker").is_none(),
        "clicking model button while picker is open must close it without reopening"
    );

    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_none());
}

#[gpui::test]
fn chat_code_block_copy_feedback_conditional_header_and_line_wrap(cx: &mut TestAppContext) {
    let code_body = format!("let value = \"{}\";", "segment_token_".repeat(12));
    let (shell, cx) = fixture(
        cx,
        "chat-code-header-wrap",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: format!("Here:\n```rs\n{code_body}\n```"),
            ..Default::default()
        }],
    );
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-code-content").is_none());
    let expand = cx.debug_bounds("chat-reply-expand").unwrap();
    cx.simulate_click(expand.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let header = cx.debug_bounds("chat-code-header").unwrap();
    assert!(header.size.height <= px(34.));
    assert!(header.left() >= overlay.left() && header.right() <= overlay.right());

    let copy_before = cx.debug_bounds("chat-copy-code").unwrap();
    let wrap_btn = cx.debug_bounds("chat-wrap-code").unwrap();
    assert!(wrap_btn.left() >= overlay.left() && wrap_btn.right() <= overlay.right());

    cx.simulate_click(copy_before.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.chat.copied_code.is_some()));
    assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), code_body);
    let copy_during = cx.debug_bounds("chat-copy-code").unwrap();
    assert_eq!(
        copy_during.size.width, copy_before.size.width,
        "reserved copy/copied width must prevent layout shift"
    );

    cx.executor().advance_clock(Duration::from_millis(1600));
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| s.chat.copied_code.is_none()),
        "1.5s timer must reset Copied feedback"
    );

    let wrap_btn = cx.debug_bounds("chat-wrap-code").unwrap();
    cx.simulate_click(wrap_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| {
        s.chat.logs[&local_key(SESSION)].is_code_wrapped(0, 0)
    }));
    let content = cx.debug_bounds("chat-code-content").unwrap();
    assert!(content.left() >= overlay.left() && content.right() <= overlay.right());

    // Language-less fence omits header bar and keeps corner actions inside bounds.
    shell.update(cx, |shell, cx| {
        let mut next = snapshot(vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: format!("```\n{code_body}\n```"),
            ..Default::default()
        }]);
        next.reset = true;
        shell.apply_chat_poll(SESSION, next);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-code-header").is_none(),
        "unfenced/no-lang block must omit top header bar"
    );
    assert!(
        shell.read_with(cx, |s, _| {
            !s.chat.logs[&local_key(SESSION)].is_code_wrapped(0, 0)
        }),
        "wrap state must clear on transcript reset"
    );
    for target in ["chat-wrap-code", "chat-copy-code", "chat-code-content"] {
        let b = cx.debug_bounds(target).unwrap();
        assert!(b.left() >= overlay.left() && b.right() <= overlay.right());
    }
}

#[gpui::test]
fn chat_user_bubble_intrinsic_width_long_fold_and_assistant_footer(cx: &mut TestAppContext) {
    let short_user = ChatItem {
        kind: ChatItemKind::User,
        text: "안녕".into(),
        ..Default::default()
    };
    let (shell, cx) = fixture(cx, "chat-user-bubble", vec![short_user]);
    cx.simulate_resize(size(px(800.), px(680.)));
    cx.run_until_parked();

    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    let bubble = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    assert!(
        bubble.size.width < composer.size.width * 0.5,
        "short user bubble must size to content rather than reading column: bubble={bubble:?}, composer={composer:?}"
    );
    assert!(
        bubble.right() >= composer.right() - px(4.),
        "short user bubble must right-align inside reading column: bubble={bubble:?}, composer={composer:?}"
    );

    // Long prompt folds to <= 176px height + toggle, and expands on click.
    let long_prompt = (1..=14)
        .map(|i| format!("Prompt detail line {i} explaining requirements clearly"))
        .collect::<Vec<_>>()
        .join("\n");
    shell.update(cx, |shell, cx| {
        let mut next = snapshot(vec![ChatItem {
            kind: ChatItemKind::User,
            text: long_prompt,
            ..Default::default()
        }]);
        next.reset = true;
        shell.apply_chat_poll(SESSION, next);
        cx.notify();
    });
    cx.run_until_parked();

    let folded_bubble = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    let fold_btn = cx.debug_bounds("chat-user-fold").unwrap();
    cx.simulate_click(fold_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let expanded_bubble = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    assert!(
        expanded_bubble.size.height > folded_bubble.size.height,
        "expanding folded user prompt must reveal full content: before={folded_bubble:?}, after={expanded_bubble:?}"
    );

    // Borderless assistant message renders footer copy + file + scroll-to-top without hover.
    shell.update(cx, |shell, cx| {
        let mut next = snapshot(vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "First paragraph.\n\nSecond paragraph.".into(),
            file_path: "crates/krill-app/src/shell/chat/view.rs".into(),
            ..Default::default()
        }]);
        next.reset = true;
        shell.apply_chat_poll(SESSION, next);
        cx.notify();
    });
    cx.run_until_parked();
    let assistant_row = cx
        .debug_bounds(selector(&shell, cx, "chat-item", 0))
        .unwrap();
    assert_eq!(assistant_row.left(), composer.left());
    assert_eq!(assistant_row.size.width, composer.size.width);
    assert!(cx.debug_bounds("chat-copy-item").is_some());
    assert!(cx.debug_bounds("chat-open-file").is_some());
    assert!(cx.debug_bounds("chat-scroll-top").is_some());
}

#[gpui::test]
fn chat_borderless_work_run_guide_line_and_preamble_note(cx: &mut TestAppContext) {
    let (_shell, cx) = fixture(
        cx,
        "chat-work-run-orca",
        vec![
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Let me check Cargo.toml first.".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "r1".into(),
                tool_name: "Read".into(),
                file_path: "Cargo.toml".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "r1".into(),
                text: "[workspace]".into(),
                ..Default::default()
            },
        ],
    );
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();

    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let toggle = cx.debug_bounds("chat-work-run-toggle").unwrap();
    assert!(toggle.size.height < px(56.));
    assert!(toggle.left() >= overlay.left() && toggle.right() <= overlay.right());
    assert!(cx.debug_bounds("chat-work-note").is_none());

    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    for target in [
        "chat-work-note",
        "chat-disclosure",
        "chat-open-file",
        "chat-copy-item",
    ] {
        let b = cx.debug_bounds(target).unwrap();
        assert!(
            b.left() >= overlay.left() && b.right() <= overlay.right(),
            "{target} out of 320px bounds: {b:?}"
        );
    }
}

#[gpui::test]
fn chat_top_right_term_pill_context_menu_turn_status_and_empty_state(cx: &mut TestAppContext) {
    struct Memory(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = open(cx, state_path("chat-chrome-overhaul"));
    shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: false,
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();

    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let switch_pill = cx.debug_bounds("chat-switch-terminal").unwrap();
    assert!(switch_pill.left() >= overlay.left() && switch_pill.right() <= overlay.right());
    assert!(
        switch_pill.top() < overlay.center().y && switch_pill.right() > overlay.center().x,
        "Term pill must float at top-right: {switch_pill:?} vs {overlay:?}"
    );
    assert!(cx.debug_bounds("chat-empty").is_some());
    assert!(
        cx.debug_bounds("chat-turn-status").is_none(),
        "live turn status line must stay hidden when idle and no live status text exists"
    );

    // Working sidebar session shows live turn status line directly above composer.
    shell.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(
                Arc::new(Memory(krill_app_core::sidebar::Snapshot {
                    sessions: vec![krill_app_core::sidebar::Session {
                        id: SESSION,
                        status: krill_proto::control::AgentStatus {
                            state: krill_proto::control::AgentState::Working,
                            agent: "claude".into(),
                            ..krill_proto::control::AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: None,
                    }],
                    trees: BTreeMap::new(),
                })),
                cx,
            );
        });
        cx.notify();
    });
    cx.run_until_parked();
    let status_line = cx.debug_bounds("chat-turn-status").unwrap();
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    assert!(status_line.bottom() <= composer.top() + px(1.));

    // Right-click on chat overlay opens context menu with Continue with Terminal Agent.
    let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
    cx.simulate_mouse_down(
        feed.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    cx.simulate_mouse_up(
        feed.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    cx.run_until_parked();
    let menu_switch = cx.debug_bounds("chat-context-switch-terminal").unwrap();
    cx.simulate_click(menu_switch.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("desktop-chat-overlay").is_none(),
        "context menu item must switch pane back to Terminal"
    );

    // Top-right Term pill also switches back to Terminal.
    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();
    let switch_pill = cx.debug_bounds("chat-switch-terminal").unwrap();
    cx.simulate_click(switch_pill.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
}

#[gpui::test]
fn chat_overlay_split_right_button_splits_and_closes_pane(cx: &mut TestAppContext) {
    let (shell, cx) = open(cx, state_path("chat-overlay-split"));
    let pane = shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: false,
                ..Default::default()
            },
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();

    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let split_sel: &'static str =
        Box::leak(format!("chat-split-right-{}", pane.get()).into_boxed_str());
    let close_sel: &'static str =
        Box::leak(format!("chat-pane-close-{}", pane.get()).into_boxed_str());
    let split_btn = cx.debug_bounds(split_sel).expect("chat split-right button");
    assert!(
        split_btn.left() >= overlay.left() && split_btn.right() <= overlay.right(),
        "chat split button must sit inside overlay: {split_btn:?} vs {overlay:?}"
    );
    assert!(
        cx.debug_bounds(close_sel).is_none(),
        "single chat pane hides close button"
    );

    cx.simulate_click(split_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let visible_count = shell.read_with(cx, |shell, _| shell.layout.visible().len());
    assert_eq!(visible_count, 2);
    assert!(
        cx.debug_bounds(close_sel).is_none(),
        "unfocused split chat pane auto-hides close button until hovered"
    );
    let top_sel: &'static str =
        Box::leak(format!("chat-top-controls-{}", pane.get()).into_boxed_str());
    let top_bounds = cx
        .debug_bounds(top_sel)
        .expect("split chat pane mounts top controls");
    cx.simulate_mouse_move(
        point(top_bounds.right() - px(8.), top_bounds.center().y),
        None,
        gpui::Modifiers::default(),
    );
    cx.run_until_parked();
    let down_sel: &'static str =
        Box::leak(format!("chat-split-down-{}", pane.get()).into_boxed_str());
    assert!(
        cx.debug_bounds(down_sel).is_some(),
        "hovering split chat top controls reveals split-down"
    );
    let close_btn = cx
        .debug_bounds(close_sel)
        .expect("hovering split chat top controls reveals close button");
    cx.simulate_click(close_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let visible_count = shell.read_with(cx, |shell, _| shell.layout.visible().len());
    assert_eq!(visible_count, 1);
}

fn attach_live_test_pane(
    shell: &mut Shell,
    pane: super::super::PaneId,
    session: SessionId,
    cx: &mut Context<Shell>,
) {
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    shell.attach_test(pane, session, ours, cx);
    let live = shell.live.get_mut(&pane).unwrap();
    live.sock = Some(theirs);
    live.target = Some(krill_app_core::hosts::HostTarget::local(
        krill_proto::daemon::Paths {
            socket: "/fake/socket".into(),
            holder: "/fake/holder".into(),
            krilld: "/fake/krilld".into(),
        },
    ));
}

struct TestTempDir(std::path::PathBuf);

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("krill-{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[gpui::test]
fn chat_pending_card_renders_orca_intrinsic_bubble_confirms_fifo_and_rebases_across_chat_tail(
    cx: &mut gpui::TestAppContext,
) {
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let (shell, cx) = fixture(
        cx,
        "chat-pending-orca-fifo",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "How can I help?".into(),
            ..Default::default()
        }],
    );
    cx.simulate_resize(size(px(800.), px(680.)));
    cx.run_until_parked();

    // Orca `NativeChatComposerField`: circular 28x28 Send button (`size-7`).
    let send_btn = cx.debug_bounds("desktop-chat-send").unwrap();
    assert!((send_btn.size.width - px(28.)).abs() <= px(1.));
    assert!((send_btn.size.height - px(28.)).abs() <= px(1.));

    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            let recorded = sent.clone();
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.ensure_chat_input(local_key(SESSION), window, cx)
        })
    });
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| state.set_value("hello", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();

    assert!(input.read_with(cx, |s, _| s.value().is_empty()));
    let pending_bounds = cx
        .debug_bounds("chat-pending-card")
        .expect("optimistic prompt bubble must render on submit");
    assert!(
        pending_bounds.size.width < composer.size.width * 0.5,
        "Orca pending bubble must wrap short prompts to intrinsic width, got {:?} vs composer {:?}",
        pending_bounds.size.width,
        composer.size.width
    );
    assert!(
        pending_bounds.right() >= composer.right() - px(4.),
        "pending bubble must align flush with the right edge of the composer"
    );

    // Queue a second optimistic prompt and confirm FIFO with a transcript poll + CHAT_BASE_ORIGIN rebase.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| state.set_value("second", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.chat.pending_prompts[&local_key(SESSION)].len()),
        2
    );

    shell.update(cx, |shell, _| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::User,
                text: "hello".into(),
                ..Default::default()
            }]),
        );
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        let pending = &s.chat.pending_prompts[&local_key(SESSION)];
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].display_text, "second");
        assert!(pending[0].origin_item < super::CHAT_BASE_ORIGIN);
    });

    // Confirm remaining "second", then verify CHAT_BASE_ORIGIN rebase across apply_chat_tail on bind.
    shell.update(cx, |shell, _| {
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::User,
                text: "second".into(),
                ..Default::default()
            }]),
        );
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat
                .pending_prompts
                .get(&local_key(SESSION))
                .is_none_or(Vec::is_empty)
        );
    });

    shell.update(cx, |shell, _| {
        shell.chat.logs.remove(&local_key(SESSION));
    });
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| state.set_value("rebased", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.chat.pending_prompts[&local_key(SESSION)][0].origin_item,
            0
        );
    });

    shell.update(cx, |shell, _| {
        shell.apply_chat_tail(
            SESSION,
            local_key(SESSION).0,
            super::ChatPage {
                snapshot: krill_proto::agent_history::ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    reset: false,
                    session_id: "chat-ui-tail".into(),
                    transcript_path: "/fake/chat-ui-tail.jsonl".into(),
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "older".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                start: 20,
                has_earlier: true,
                cleared_at_ms: None,
            },
            None,
            krill_proto::control::AgentState::Done,
            std::time::Instant::now(),
        );
    });
    shell.read_with(cx, |s, _| {
        let pending = &s.chat.pending_prompts[&local_key(SESSION)];
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].origin_item, super::CHAT_BASE_ORIGIN);
    });
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            krill_proto::agent_history::ChatPollSnapshot {
                agent: "claude".into(),
                bound: true,
                reset: false,
                session_id: "chat-ui-tail".into(),
                transcript_path: "/fake/chat-ui-tail.jsonl".into(),
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "rebased".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat
                .pending_prompts
                .get(&local_key(SESSION))
                .is_none_or(Vec::is_empty)
        );
    });
    assert!(cx.debug_bounds("chat-pending-card").is_none());
}

#[gpui::test]
fn chat_unconfirmed_prompt_restores_empty_composer_or_keeps_review_card_when_new_draft_exists(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, cx) = fixture(
        cx,
        "chat-pending-restore-or-review",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    let send_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));

    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            let ok = send_ok.clone();
            let recorded = sent.clone();
            shell.chat.send_input = Some(Box::new(move |bytes| {
                if ok.load(std::sync::atomic::Ordering::SeqCst) {
                    recorded.lock().unwrap().push(bytes);
                    true
                } else {
                    false
                }
            }));
            shell.ensure_chat_input(local_key(SESSION), window, cx)
        })
    });

    // Case 1: failed send with empty composer restores prompt text back into composer.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.set_value("restore me", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(input.read_with(cx, |s, _| s.value()), "restore me");
    assert!(cx.debug_bounds("chat-pending-card").is_none());

    // Case 2: failed send while user has already typed a new draft enters ReviewRequired card.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let pending_id = 42;
            shell.chat.pending_prompts.insert(
                local_key(SESSION),
                vec![super::PendingChatPrompt {
                    id: pending_id,
                    origin_item: 0,
                    submitted_payload: "failed prompt".into(),
                    display_text: "failed prompt".into(),
                    attachments: Vec::new(),
                    status: super::PendingStatus::Sending,
                    submitted_at_ms: 0,
                }],
            );
            input.update(cx, |state, cx| state.set_value("still typing", window, cx));
            shell.transition_pending_to_review_required(
                super::PendingReview {
                    key: &local_key(SESSION),
                    pending_id,
                    immediate_send_failure: true,
                },
                Some(window),
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert_eq!(input.read_with(cx, |s, _| s.value()), "still typing");
    assert!(cx.debug_bounds("chat-pending-card").is_some());
    let copy_btn = cx.debug_bounds("chat-pending-copy").unwrap();
    let retry_btn = cx.debug_bounds("chat-pending-retry").unwrap();

    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("failed prompt")
    );

    send_ok.store(true, std::sync::atomic::Ordering::SeqCst);
    cx.simulate_click(retry_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(input.read_with(cx, |s, _| s.value()), "still typing");
    assert!(
        !sent.lock().unwrap().is_empty(),
        "clicking Retry must re-dispatch failed pending prompt"
    );
}

#[gpui::test]
fn chat_autocomplete_supports_file_and_slash_selection_ime_guard_working_priority_and_320px_bounds(
    cx: &mut gpui::TestAppContext,
) {
    struct MetaMemory(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for MetaMemory {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let workspace = TestTempDir::new("chat-ac-ws");
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();
    std::fs::create_dir_all(workspace.path().join(".git")).unwrap();
    std::fs::create_dir_all(workspace.path().join("target/debug")).unwrap();
    std::fs::create_dir_all(workspace.path().join("node_modules/pkg")).unwrap();
    std::fs::write(workspace.path().join("README.md"), "# krill\n").unwrap();
    std::fs::write(workspace.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(workspace.path().join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(workspace.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(workspace.path().join("target/debug/krill"), "").unwrap();
    std::fs::write(workspace.path().join("node_modules/pkg/index.js"), "").unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-ac-and-composer",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let ws_path = workspace.path().to_path_buf();
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            let recorded = sent.clone();
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            let log = shell.chat.logs.entry(local_key(SESSION)).or_default();
            log.agent = "codex".into();
            log.meta = ComposerMeta {
                model: Some("gpt-5.4".into()),
                current_model_id: Some("gpt-5.4".into()),
                models: vec![ComposerModelItem {
                    id: "gpt-5.4".into(),
                    label: "GPT-5.4".into(),
                    efforts: vec![
                        "max".into(),
                        "high".into(),
                        "low".into(),
                        "xhigh".into(),
                        "medium".into(),
                    ],
                    default_effort: Some("medium".into()),
                }],
                effort: Some("medium".into()),
                supported: true,
                effort_supported: true,
                ..Default::default()
            };
            shell.sidebar.update(cx, |sidebar, cx| {
                sidebar.connect_source(
                    std::sync::Arc::new(MetaMemory(krill_app_core::sidebar::Snapshot {
                        sessions: vec![krill_app_core::sidebar::Session {
                            id: SESSION,
                            status: krill_proto::control::AgentStatus {
                                state: krill_proto::control::AgentState::Done,
                                agent: "codex".into(),
                                ..krill_proto::control::AgentStatus::UNKNOWN
                            },
                            worktree: Some(ws_path.clone()),
                            cwd: Some(ws_path),
                            account: None,
                        }],
                        trees: std::collections::BTreeMap::new(),
                    })),
                    cx,
                );
            });
            shell.ensure_chat_input(local_key(SESSION), window, cx)
        })
    });
    cx.run_until_parked();

    let send_btn = cx.debug_bounds("desktop-chat-send").unwrap();

    // Effort picker must sort choices lowest-to-highest regardless of backend order.
    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let opt_low = cx.debug_bounds("chat-effort-option-low").unwrap();
    let opt_med = cx.debug_bounds("chat-effort-option-medium").unwrap();
    let opt_high = cx.debug_bounds("chat-effort-option-high").unwrap();
    let opt_xhigh = cx.debug_bounds("chat-effort-option-xhigh").unwrap();
    let opt_max = cx.debug_bounds("chat-effort-option-max").unwrap();
    assert!(opt_low.left() < opt_med.left());
    assert!(opt_med.left() < opt_high.left());
    assert!(opt_high.left() < opt_xhigh.left());
    assert!(opt_xhigh.left() < opt_max.left());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Narrow 320px window: autocomplete `@` popover opens, excludes hidden/build dirs, and fits within bounds.
    cx.simulate_resize(size(px(320.), px(680.)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_value("", window, cx);
                gpui::EntityInputHandler::replace_text_in_range(state, None, "@", window, cx);
            });
            shell.sync_chat_autocomplete(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();

    let popover = cx
        .debug_bounds("chat-autocomplete-popover")
        .expect("@ query must open autocomplete popover");
    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    assert!(popover.left() >= overlay.left());
    assert!(popover.right() <= overlay.right());
    assert!(popover.bottom() <= composer.top() + px(2.));
    shell.read_with(cx, |s, _| {
        let items = &s.chat.autocomplete[&local_key(SESSION)].items;
        assert!(items.iter().any(|it| it.insert_text == "@README.md "));
        assert!(items.iter().any(|it| it.insert_text == "@src/main.rs "));
        assert!(!items.iter().any(|it| it.insert_text.contains(".git")
            || it.insert_text.contains(".env")
            || it.insert_text.contains("target/")
            || it.insert_text.contains("node_modules/")));
    });

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(input.read_with(cx, |s, _| s.value().starts_with('@')));
    assert!(
        sent.lock().unwrap().is_empty(),
        "Enter accepting autocomplete must not send prompt"
    );

    // IME composition must keep autocomplete closed.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                gpui::EntityInputHandler::replace_and_mark_text_in_range(
                    state, None, "@ㅎ", None, window, cx,
                );
            });
            shell.sync_chat_autocomplete(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-autocomplete-popover").is_none());

    // Slash command discovery opens on `/`.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                gpui::EntityInputHandler::replace_text_in_range(state, None, "/comp", window, cx);
            });
            shell.sync_chat_autocomplete(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-autocomplete-popover").is_some());
    assert!(cx.debug_bounds("chat-autocomplete-option-0").is_some());

    // Option A Stop: Working switches Send -> Stop at identical 32px circular dimensions even with draft.
    shell.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(
                std::sync::Arc::new(MetaMemory(krill_app_core::sidebar::Snapshot {
                    sessions: vec![krill_app_core::sidebar::Session {
                        id: SESSION,
                        status: krill_proto::control::AgentStatus {
                            state: krill_proto::control::AgentState::Working,
                            agent: "codex".into(),
                            since_unix_ns: 999,
                            ..krill_proto::control::AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: None,
                    }],
                    trees: std::collections::BTreeMap::new(),
                })),
                cx,
            );
        });
    });
    cx.run_until_parked();

    let stop_btn = cx
        .debug_bounds("desktop-chat-stop")
        .expect("Working session with draft text must show Stop alongside Send");
    assert!(
        cx.debug_bounds("desktop-chat-send").is_some(),
        "Working session with draft text must also keep Send visible"
    );
    assert_eq!(stop_btn.size, send_btn.size);
    // Orca `NativeChatComposerField`: circular 28x28 Stop button (`size-7`).
    assert!((stop_btn.size.width - px(28.)).abs() <= px(1.));
    cx.simulate_click(stop_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(*sent.lock().unwrap(), vec![b"\x1b".to_vec()]);
    assert_eq!(input.read_with(cx, |s, _| s.value()), "/comp");
}

#[gpui::test]
fn chat_attachments_stage_from_drop_and_paste_remove_individually_and_submit_shell_escaped_payload(
    cx: &mut gpui::TestAppContext,
) {
    let dir = TestTempDir::new("chat-attach");
    let first = dir.path().join("hello world.txt");
    let second = dir.path().join("spec'1.md");
    std::fs::write(&first, "alpha").unwrap();
    std::fs::write(&second, "beta").unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-attachments-flow",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            let recorded = sent.clone();
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.ensure_chat_input(local_key(SESSION), window, cx)
        })
    });

    // `+` popup exposes `chat-quick-attach`.
    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-quick-attach").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Stage one file via overlay drop and another via clipboard image paste.
    let drop_paths = gpui::ExternalPaths(vec![first.clone()].into());
    // Minimal 1x1 PNG bytes for clipboard image paste staging test.
    let png = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ],
    );
    cx.write_to_clipboard(gpui::ClipboardItem::new_image(&png));
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.attach_dropped_paths_to_chat(&local_key(SESSION), &drop_paths, window, cx);
            shell.intercept_chat_clipboard_paste(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();

    // Files stay chips; the pasted image becomes a numbered thumbnail with its `Image #1` pill.
    assert!(cx.debug_bounds("chat-attachment-chips").is_some());
    assert!(cx.debug_bounds("chat-attachment-chip-0").is_some());
    assert!(cx.debug_bounds("chat-attachment-chip-1").is_none());
    assert!(cx.debug_bounds("chat-attachment-image-0").is_some());
    assert!(cx.debug_bounds("chat-attachment-image-pill-1").is_some());

    // Remove the dropped file (slot 0), then stage `spec'1.md` and remove the image (now slot 0).
    let remove0 = cx.debug_bounds("chat-attachment-remove-0").unwrap();
    cx.simulate_click(remove0.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-attachment-chips").is_none());
    assert!(cx.debug_bounds("chat-attachment-image-0").is_some());

    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.attach_dropped_paths_to_chat(
                &local_key(SESSION),
                &gpui::ExternalPaths(vec![second.clone()].into()),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let remove_img = cx.debug_bounds("chat-attachment-remove-0").unwrap();
    cx.simulate_click(remove_img.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-attachment-image-0").is_none());
    assert!(cx.debug_bounds("chat-attachment-image-pills").is_none());
    assert!(cx.debug_bounds("chat-attachment-chip-0").is_some());
    assert!(cx.debug_bounds("chat-attachment-chip-1").is_none());

    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.set_value("please inspect", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();

    let payload = String::from_utf8_lossy(sent.lock().unwrap().last().unwrap()).into_owned();
    assert!(
        payload.contains("'\\''"),
        "shell-escaped attachment payload must quote single quotes safely, got {payload:?}"
    );
    assert!(payload.contains("please inspect"));
}

#[gpui::test]
fn chat_images_show_as_numbered_thumbnails_and_open_in_a_viewer_that_esc_closes(
    cx: &mut gpui::TestAppContext,
) {
    let dir = TestTempDir::new("chat-images");
    let write_png = |name: &str, w: u32, h: u32| {
        let path = dir.path().join(name);
        image::RgbaImage::from_pixel(w, h, image::Rgba([200, 40, 40, 255]))
            .save(&path)
            .unwrap();
        path
    };
    let sent_a = write_png("sent-a.png", 400, 200);
    let sent_b = write_png("sent-b.png", 30, 90);
    let draft = write_png("draft.png", 64, 64);

    let (shell, cx) = fixture(
        cx,
        "chat-images-flow",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "[Image #3] [Image #4] 이거 봐".into(),
                file_path: format!("{}\n{}", sent_a.display(), sent_b.display()),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "봤습니다.".into(),
                ..Default::default()
            },
        ],
    );
    cx.run_until_parked();

    // The sent prompt draws both images as 80 px tiles numbered like its `[Image #n]` text,
    // and no file link for them.
    let tiles = [
        cx.debug_bounds("chat-message-image-0").unwrap(),
        cx.debug_bounds("chat-message-image-1").unwrap(),
    ];
    assert!(cx.debug_bounds("chat-message-image-2").is_none());
    assert!((tiles[0].size.width - px(80.)).abs() <= px(1.));
    assert!(cx.debug_bounds("chat-open-file").is_none());
    shell.read_with(cx, |shell, _| {
        assert!(matches!(
            shell.chat.images.thumbs_for_test(&sent_a),
            Some(super::images::Loaded::Ready(_))
        ));
    });

    cx.simulate_click(tiles[1].center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_some());
    assert!(cx.debug_bounds("chat-image-viewer-picture").is_some());
    shell.read_with(cx, |shell, _| {
        let viewer = shell.chat.images.viewer.as_ref().unwrap();
        assert_eq!(viewer.index, 1);
        assert_eq!(viewer.numbers, vec![3, 4]);
    });
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.chat.images.viewer.as_ref().unwrap().index, 0);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_none());

    // A drafted image: a 56 px thumbnail with its `#1` badge and remove button, an `Image #1`
    // pill, and a click opens the viewer; the close button shuts it.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.attach_dropped_paths_to_chat(
                &local_key(SESSION),
                &gpui::ExternalPaths(vec![draft.clone()].into()),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let thumb = cx.debug_bounds("chat-attachment-image-0").unwrap();
    assert!((thumb.size.width - px(56.)).abs() <= px(1.));
    assert!(cx.debug_bounds("chat-attachment-image-pill-1").is_some());
    assert!(cx.debug_bounds("chat-attachment-remove-0").is_some());
    cx.simulate_click(thumb.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_some());
    assert!(cx.debug_bounds("chat-image-viewer-next").is_none());
    let close = cx.debug_bounds("chat-image-viewer-close").unwrap();
    cx.simulate_click(close.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_none());
    shell.read_with(cx, |shell, _| assert!(shell.chat.images.viewer.is_none()));
}

#[test]
fn image_numbers_follow_the_prompt_markers_or_count_from_one() {
    use super::images::image_numbers;
    assert_eq!(image_numbers("[Image #3] [Image #4] 봐", 2), vec![3, 4]);
    assert_eq!(image_numbers("[Image #2] 하나만", 2), vec![1, 2]);
    assert_eq!(image_numbers("표기 없음", 3), vec![1, 2, 3]);
    assert_eq!(image_numbers("[Image #1] [Image #1]", 1), vec![1]);
}

#[gpui::test]
fn chat_selection_copy_find_shortcuts_reasoning_copy_effort_and_discoverability(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, cx) = open(cx, state_path("chat-ux-phase1a"));
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                agent: "claude".into(),
                bound: true,
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "alpha user question".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Reasoning,
                        text: "thinking about alpha".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text:
                            "First rust block:\n```rs\nfn hello() {}\n```\nFindable Needle phrase"
                                .into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let log = shell.chat.logs.get_mut(&local_key(SESSION)).unwrap();
        log.meta = ComposerMeta {
            model: Some("haiku".into()),
            current_model_id: Some("haiku".into()),
            supported: true,
            effort_supported: false,
            ..Default::default()
        };
        cx.notify();
    });
    cx.run_until_parked();

    // 1. effort_supported: false hides effort options in model picker.
    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    assert!(
        cx.debug_bounds("chat-effort-option-low").is_none(),
        "effort options must be hidden when effort_supported is false"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 2. Expand Solo Reasoning card -> Copy button writes reasoning text to clipboard.
    let disclosure = cx.debug_bounds("chat-disclosure").unwrap();
    cx.simulate_click(disclosure.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let copy_btn = cx.debug_bounds("chat-reasoning-copy").unwrap();
    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        copied.contains("thinking about alpha"),
        "expected reasoning copy on clipboard, got {copied:?}"
    );

    // 3. Cmd+F opens Chat Find Bar, matches row, and Esc dismisses.
    let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
    cx.simulate_click(feed.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-find-bar").is_some());
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let find = &shell.chat.finds[&local_key(SESSION)];
            find.input.update(cx, |state, cx| {
                state.focus(window, cx);
                gpui::EntityInputHandler::replace_text_in_range(state, None, "Needle", window, cx);
            });
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        let find = &s.chat.finds[&local_key(SESSION)];
        assert_eq!(find.matches.len(), 1);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-find-bar").is_none());

    // 4. SelectAll (Cmd+A) + Copy (Cmd+C) copies chat text, Cmd+K clears chat (A-12), Cmd+Shift+J toggles view.
    cx.simulate_keystrokes("cmd-a cmd-c");
    cx.run_until_parked();
    let selected_clip = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        selected_clip.contains("Needle") || selected_clip.contains("alpha"),
        "Cmd+A + Cmd+C in Chat View must copy selected chat text, got {selected_clip:?}"
    );
    cx.simulate_keystrokes("cmd-k");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat.logs[&local_key(SESSION)].items.is_empty(),
            "Cmd+K in Chat View must execute chat clear (A-12)"
        );
    });
    cx.simulate_keystrokes("cmd-shift-j");
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
    cx.simulate_keystrokes("cmd-shift-j");
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_some());
}

pub(super) fn set_phase2b_session_state(
    view: &Entity<Shell>,
    cx: &mut VisualTestContext,
    state: krill_proto::control::AgentState,
    since_unix_ns: u64,
) {
    struct StateSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StateSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let snap = krill_app_core::sidebar::Snapshot {
        sessions: vec![krill_app_core::sidebar::Session {
            id: SESSION,
            status: krill_proto::control::AgentStatus {
                state,
                agent: "claude".into(),
                since_unix_ns,
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: std::collections::BTreeMap::new(),
    };
    view.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(std::sync::Arc::new(StateSource(snap)), cx);
        });
    });
    cx.run_until_parked();
}

fn inject_phase2b_screen(
    shell: &mut Shell,
    pane: super::super::PaneId,
    text: &str,
    cx: &mut gpui::Context<Shell>,
) {
    let mut ops = vec![krill_proto::screen::Op::Reset {
        cols: 100,
        lines: 12,
    }];
    for (line, row_text) in text.lines().enumerate() {
        ops.push(krill_proto::screen::Op::Line {
            line: u16::try_from(line).unwrap(),
            cells: row_text
                .chars()
                .map(|ch| krill_proto::screen::Cell {
                    ch,
                    ..Default::default()
                })
                .collect(),
        });
    }
    for frame in krill_proto::screen::encode_update(
        krill_proto::screen::Revision(1),
        krill_proto::screen::Seq(0),
        ops,
    )
    .unwrap()
    {
        let (kind, body) = krill_proto::ipc::read_frame(&mut frame.as_slice())
            .unwrap()
            .unwrap();
        shell.on_frame(pane, kind, &body, cx);
    }
}

#[gpui::test]
fn chat_phase2b_queue_steer_stop_cooldown_and_banners_work_end_to_end(cx: &mut TestAppContext) {
    use krill_proto::control::AgentState;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let (shell, cx) = open(cx, state_path("chat-phase2b-queue-stop"));
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = sent.clone();
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.sidebar_collapsed = true;
            shell.panel_collapsed = true;
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            shell.layout.set_session(pane, SESSION);
            shell.layout.set_chat_view(pane, true);
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.apply_chat_poll(SESSION, snapshot(Vec::new()));
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("queued task", window, cx));
            input
        })
    });
    cx.run_until_parked();

    set_phase2b_session_state(&shell, cx, AgentState::Working, 100);
    assert!(cx.debug_bounds("desktop-chat-stop").is_some());
    assert!(
        cx.debug_bounds("desktop-chat-send").is_some(),
        "Working with non-empty draft keeps Send visible beside Stop"
    );
    let queue_btn = cx
        .debug_bounds("chat-composer-queue")
        .expect("Queue button appears when Working and draft is non-empty");
    assert!(cx.debug_bounds("chat-composer-steer").is_some());

    // Clicking Queue stages the prompt locally without interrupting the running turn.
    cx.simulate_click(queue_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(input.read_with(cx, |s, _| s.value().is_empty()));
    assert!(
        cx.debug_bounds("desktop-chat-send").is_none(),
        "Working with empty draft shows only Stop"
    );
    assert!(cx.debug_bounds("chat-queued-strip").is_some());
    assert!(cx.debug_bounds("chat-queued-item").is_some());
    assert!(sent.lock().unwrap().is_empty());

    // Stop button sets 2s cooldown that clears on GPUI clock advance.
    let stop_btn = cx.debug_bounds("desktop-chat-stop").unwrap();
    cx.simulate_click(stop_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert!(s.is_chat_stop_cooldown(&local_key(SESSION), cx));
    });
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert!(!s.is_chat_stop_cooldown(&local_key(SESSION), cx));
    });

    // Returning to Done flushes the queued prompt.
    set_phase2b_session_state(&shell, cx, AgentState::Done, 200);
    shell.update(cx, |s, cx| {
        s.flush_queued_chat_prompt_if_ready(&local_key(SESSION), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-queued-strip").is_none());
    let dispatched = String::from_utf8_lossy(
        sent.lock()
            .unwrap()
            .last()
            .expect("queued prompt should flush on Idle"),
    )
    .into_owned();
    assert!(dispatched.contains("queued task"));

    // S-08: While Working again, clicking Send (`desktop-chat-send`) uses `Auto` (same as Enter)
    // and stages cleanly in `chat-queued-strip` instead of injecting mid-turn into the busy PTY.
    sent.lock().unwrap().clear();
    set_phase2b_session_state(&shell, cx, AgentState::Working, 300);
    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.set_value("queued via click", window, cx);
        });
    });
    cx.run_until_parked();
    let send_btn = cx
        .debug_bounds("desktop-chat-send")
        .expect("Send button stays clickable while Working with a draft");
    cx.simulate_click(send_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(input.read_with(cx, |s, _| s.value().is_empty()));
    assert!(
        cx.debug_bounds("chat-queued-strip").is_some(),
        "S-08: clicking Send while Working must queue cleanly like Enter"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "S-08: clicking Send while Working must not inject raw bytes mid-turn"
    );
    shell.update(cx, |s, cx| {
        if let Some(log) = s.chat.logs.get_mut(&local_key(SESSION)) {
            log.queued_prompts.clear();
        }
        cx.notify();
    });
    cx.run_until_parked();

    // While Working again, Steer sends immediately without queuing into chat-queued-strip.
    sent.lock().unwrap().clear();
    set_phase2b_session_state(&shell, cx, AgentState::Working, 301);
    cx.update(|window, cx| {
        input.update(cx, |state, cx| state.set_value("urgent steer", window, cx));
    });
    cx.run_until_parked();
    let steer_btn = cx.debug_bounds("chat-composer-steer").unwrap();
    cx.simulate_click(steer_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(input.read_with(cx, |s, _| s.value().is_empty()));
    assert!(cx.debug_bounds("chat-queued-strip").is_none());
    let all_sent = sent.lock().unwrap();
    assert!(!all_sent.is_empty());
    assert!(
        all_sent
            .iter()
            .any(|bytes| String::from_utf8_lossy(bytes).contains("urgent steer"))
    );
    drop(all_sent);

    // Rate-limit banner stays hidden while Working, then opens Settings -> Accounts once stopped.
    shell.update(cx, |s, cx| {
        if let Some(log) = s.chat.logs.get_mut(&local_key(SESSION)) {
            log.meta.rate_limited = true;
        }
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-rate-limit-banner").is_none());
    set_phase2b_session_state(&shell, cx, AgentState::Done, 302);
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-rate-limit-banner").is_some());
    let switch_btn = cx.debug_bounds("chat-switch-account").unwrap();
    cx.simulate_click(switch_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| shell.read(cx).settings().is_some()));
    assert!(cx.debug_bounds("admin-center").is_some());
}

#[gpui::test]
fn chat_phase2b_diffs_timestamps_unread_divider_and_prompt_cards(cx: &mut TestAppContext) {
    use krill_proto::agent_history::ChatQuestionOption;
    use std::sync::{Arc, Mutex};

    let (shell, cx) = fixture(
        cx,
        "chat-phase2b-cards",
        (0..40)
            .map(|i| ChatItem {
                kind: ChatItemKind::Assistant,
                text: format!("older message {i}\n{}", "content\n".repeat(6)),
                at: "2026-11-21T09:15:00+09:00".into(),
                ..Default::default()
            })
            .collect(),
    );
    cx.simulate_resize(size(px(640.), px(650.)));
    cx.run_until_parked();
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = sent.clone();
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Waiting, 100);
    let pane = shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        attach_live_test_pane(shell, pane, SESSION, cx);
        shell.chat.send_input = Some(Box::new(move |bytes| {
            recorded.lock().unwrap().push(bytes);
            true
        }));
        inject_phase2b_screen(
            shell,
            pane,
            "Would you like to proceed?\n❯ 1. Yes, bypass\n  2. No, keep planning",
            cx,
        );
        pane
    });
    cx.run_until_parked();

    // Scroll up away from tail so incoming messages produce an inline UnreadDivider.
    for _ in 0..3 {
        scroll(cx, 700.);
    }
    assert!(cx.debug_bounds("chat-jump-latest").is_some());
    shell.update(cx, |shell, cx| {
        let mut snap = snapshot(vec![
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_name: "Edit".into(),
                file_path: "src/app.rs".into(),
                text: "--- a/src/app.rs\n+++ b/src/app.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Permission,
                tool_id: "perm-plan-1".into(),
                tool_name: "ExitPlanMode".into(),
                text: "Would you like to proceed?".into(),
                at: "2026-11-21T09:16:00+09:00".into(),
                ..Default::default()
            },
        ]);
        snap.next_offset = 512;
        shell.apply_chat_poll(SESSION, snap);
        cx.notify();
    });
    cx.run_until_parked();

    for _ in 0..4 {
        scroll(cx, -700.);
    }
    assert!(cx.debug_bounds("chat-unread-divider").is_some());
    assert!(cx.debug_bounds("chat-work-run-diff-summary").is_some());
    assert!(cx.debug_bounds("chat-message-time").is_some());
    assert!(cx.debug_bounds("chat-plan-approval-badge").is_some());
    assert!(cx.debug_bounds("chat-permission-choice-0").is_some());
    let reject_btn = cx
        .debug_bounds("chat-permission-choice-1")
        .expect("numbered permission option 2 should render");
    cx.simulate_click(reject_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!sent.lock().unwrap().is_empty());

    // Question card with an "Other" option mounts the custom text input + submit button.
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Waiting, 101);
    shell.update(cx, |shell, cx| {
        inject_phase2b_screen(
            shell,
            pane,
            "Pick an approach\n❯ 1. Fast\n  2. Other\nType something.",
            cx,
        );
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Question,
                tool_id: "q-other-1".into(),
                title: "Approach".into(),
                text: "Pick an approach".into(),
                options: vec![
                    ChatQuestionOption {
                        label: "Fast".into(),
                        description: String::new(),
                    },
                    ChatQuestionOption {
                        label: "Other".into(),
                        description: String::new(),
                    },
                ],
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let other_submit = cx
        .debug_bounds("chat-question-other-submit")
        .expect("Question with Other option should render custom Other input and submit button");
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            if let Some(other_input) = s.chat.question_other_inputs.values().next().cloned() {
                other_input.update(cx, |state, cx| {
                    state.set_value("custom plan", window, cx);
                });
            }
        });
    });
    cx.run_until_parked();
    sent.lock().unwrap().clear();
    cx.simulate_click(other_submit.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!sent.lock().unwrap().is_empty());
}

#[gpui::test]
fn phase3b_minimap_quote_history_long_paste_reuse_and_conditional_fork(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::control::AgentState;

    let (shell, cx) = open(cx, state_path("chat-phase3b"));
    let key = local_key(SESSION);
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        if let Some(live) = s.live.get_mut(&pane) {
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            live.pane.link(
                SESSION,
                1,
                krill_app_core::pane::Writer::spawn(ours).unwrap(),
                krill_proto::input::FEAT_INPUT | krill_proto::control::FEAT_SESSION_FORK,
                krill_proto::input::Now::get(),
            );
            live.sock = Some(theirs);
        }
        s.layout.set_session(pane, SESSION);
        s.layout.set_chat_view(pane, true);
        pane
    });

    let make_user = |text: &str| ChatItem {
        kind: ChatItemKind::User,
        text: text.into(),
        ..Default::default()
    };

    // 3 user turns: minimap remains hidden; fork hidden when agent is not claude/codex.
    let mut snap = ChatPollSnapshot {
        agent: "opencode".into(),
        session_id: "s-3b".into(),
        transcript_path: "/tmp/3b.jsonl".into(),
        bound: true,
        next_offset: 30,
        items: vec![
            make_user("turn one"),
            make_user("turn two"),
            make_user("turn three"),
        ],
        ..Default::default()
    };
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(SESSION, snap.clone());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-turn-minimap").is_none());
    assert!(cx.debug_bounds("chat-fork-item").is_none());
    assert!(cx.debug_bounds("chat-quote-item").is_some());
    assert!(cx.debug_bounds("chat-reuse-item").is_some());

    // 4th user turn: minimap rail appears; claude agent reveals Fork on its latest response
    // (Orca's "Fork from this response").
    snap.agent = "claude".into();
    snap.next_offset = 40;
    snap.items = vec![
        make_user("turn four prompt preview"),
        ChatItem {
            kind: ChatItemKind::Assistant,
            text: "four".into(),
            ..Default::default()
        },
    ];
    set_phase2b_session_state(&shell, cx, AgentState::Done, 400);
    shell.update(cx, |s, cx| {
        let log = s.chat.logs.entry(key.clone()).or_default();
        log.agent = "claude".into();
        s.apply_chat_poll(SESSION, snap);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-turn-minimap").is_some());
    assert!(cx.debug_bounds("chat-minimap-turn-4").is_some());
    assert!(cx.debug_bounds("chat-outline").is_some());
    assert!(cx.debug_bounds("chat-fork-item").is_none());
    let more_bounds = cx.debug_bounds("chat-reply-actions").unwrap();
    cx.simulate_click(more_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-fork-item").is_some());
    let reuse_bounds = cx.debug_bounds("chat-reuse-item").unwrap();
    cx.simulate_click(reuse_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        let (input, _) = s.chat.inputs.get(&key).expect("reuse creates input");
        assert!(!input.read(cx).value().trim().is_empty());
    });
    cx.simulate_resize(size(px(720.), px(220.)));
    cx.run_until_parked();
    shell.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        let epoch = s.chat.logs[&key].epoch;
        let first = std::sync::Arc::clone(&s.chat.logs[&key].items[0]);
        s.jump_to_question(pane, &key, epoch, &first, cx);
        assert!(!s.chat.lists[&(pane, SESSION)].state.is_following_tail());
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        let pane = s.layout.focused().unwrap();
        assert_eq!(
            s.chat.lists[&(pane, SESSION)]
                .state
                .logical_scroll_top()
                .item_ix,
            0
        );
    });
    cx.simulate_resize(size(px(900.), px(700.)));
    cx.run_until_parked();

    // Quote inserts `> `-prefixed lines and focuses composer.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.chat.inputs.get(&key).unwrap().0.clone();
            input.update(cx, |st, cx| st.set_value(String::new(), window, cx));
            s.quote_text_into_chat_composer(&key, "line A\nline B", window, cx);
            let value = s.chat.inputs[&key].0.read(cx).value().to_string();
            assert_eq!(value, "> line A\n> line B\n\n");

            // Prompt history cycling preserves WIP draft on Down past newest.
            s.record_chat_prompt_history(&key, "first sent");
            s.record_chat_prompt_history(&key, "second sent");
            s.chat.inputs[&key]
                .0
                .update(cx, |st, cx| st.set_value("draft wip", window, cx));
            assert!(s.step_chat_prompt_history(&key, -1, window, cx));
            assert_eq!(
                s.chat.inputs[&key].0.read(cx).value().as_ref(),
                "second sent"
            );
            assert!(s.step_chat_prompt_history(&key, -1, window, cx));
            assert_eq!(
                s.chat.inputs[&key].0.read(cx).value().as_ref(),
                "first sent"
            );
            assert!(s.step_chat_prompt_history(&key, 1, window, cx));
            assert_eq!(
                s.chat.inputs[&key].0.read(cx).value().as_ref(),
                "second sent"
            );
            assert!(s.step_chat_prompt_history(&key, 1, window, cx));
            assert_eq!(s.chat.inputs[&key].0.read(cx).value().as_ref(), "draft wip");
        });
    });

    // >= 32 KiB text paste creates a .txt attachment instead of pasting inline.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("A".repeat(33 * 1024)));
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.intercept_chat_clipboard_paste(&key, window, cx);
        });
    });
    cx.run_until_parked();
    let attached_paths: Vec<std::path::PathBuf> = shell.read_with(cx, |s, _| {
        s.chat
            .draft_attachments
            .get(&key)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.path)
            .collect()
    });
    assert_eq!(attached_paths.len(), 1);
    assert_eq!(
        attached_paths[0].extension().and_then(|e| e.to_str()),
        Some("txt")
    );
    for p in attached_paths {
        std::fs::remove_file(p).ok();
    }
    let _ = pane;
}

type SentBytes = std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>;

const RL_NOW: u64 = 1_900_000_000;
const RL_RESET: u64 = RL_NOW + 60;

/// A rate-limited chat on account `main` whose weekly window resets in a minute.
fn rate_limited_fixture<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    with_alternative: bool,
    auto_continue_setting: bool,
) -> (Entity<Shell>, &'a mut VisualTestContext, SentBytes) {
    rate_limited_fixture_at(
        cx,
        state_path(name),
        with_alternative,
        auto_continue_setting,
    )
}

fn rate_limited_fixture_at(
    cx: &mut TestAppContext,
    layout_path: std::path::PathBuf,
    with_alternative: bool,
    auto_continue_setting: bool,
) -> (Entity<Shell>, &mut VisualTestContext, SentBytes) {
    use krill_proto::usage::{
        AccountInfo, AccountsSnapshot, FEAT_PROVIDER_DETAILS, FEAT_SESSION_ACCOUNT_SWITCH,
        FEAT_USAGE, ProviderKind, Snapshot, Window,
    };
    struct StateSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StateSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let (shell, cx) = open(cx, layout_path);
    // Settings default is now `true`; explicitly apply `auto_continue_setting` so fixtures test both.
    cx.update(|_, cx| {
        krill_app_core::settings::edit(cx, move |s| {
            s.chat_auto_continue_after_rate_limit = auto_continue_setting;
        });
    });
    cx.run_until_parked();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let recorded = sent.clone();
    let account = |id: &str, seven_day: Option<Window>| AccountInfo {
        id: id.into(),
        provider: ProviderKind::Claude,
        label: id.into(),
        email: None,
        profile_dir: format!("/synthetic/{id}"),
        active: id == "main",
        host_default: false,
        stale: false,
        usage: Snapshot {
            five_hour: None,
            seven_day,
        },
    };
    let mut accounts = vec![account(
        "main",
        Some(Window {
            percent: 100,
            resets_at: Some(RL_RESET.to_string()),
        }),
    )];
    if with_alternative {
        accounts.push(account("other", None));
    }
    let snap = AccountsSnapshot {
        accounts,
        ..AccountsSnapshot::default()
    };
    let sessions = krill_app_core::sidebar::Snapshot {
        sessions: vec![krill_app_core::sidebar::Session {
            id: SESSION,
            status: krill_proto::control::AgentStatus {
                state: krill_proto::control::AgentState::Done,
                agent: "claude".into(),
                since_unix_ns: 1,
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: Some(krill_proto::control::SessionAccount {
                session: SESSION,
                account_id: "main".into(),
                label: "main".into(),
            }),
        }],
        trees: std::collections::BTreeMap::new(),
    };
    shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        let pane = shell.layout.focused().unwrap();
        attach_live_test_pane(shell, pane, SESSION, cx);
        shell.layout.set_session(pane, SESSION);
        shell.layout.set_chat_view(pane, true);
        shell.chat.now_override = Some(RL_NOW);
        shell.chat.send_input = Some(Box::new(move |bytes| {
            recorded.lock().unwrap().push(bytes);
            true
        }));
        shell.apply_chat_poll(SESSION, snapshot(Vec::new()));
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(std::sync::Arc::new(StateSource(sessions)), cx);
        });
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_session_account_features(
                krill_app_core::hosts::HostId::Local,
                FEAT_USAGE | FEAT_SESSION_ACCOUNT_SWITCH | FEAT_PROVIDER_DETAILS,
                cx,
            );
        });
        shell.apply_accounts_snapshot_for_host(krill_app_core::hosts::HostId::Local, snap, cx);
        if let Some(log) = shell.chat.logs.get_mut(&local_key(SESSION)) {
            log.meta.rate_limited = true;
        }
        cx.notify();
    });
    cx.run_until_parked();
    (shell, cx, sent)
}

fn sent_text(sent: &std::sync::Mutex<Vec<Vec<u8>>>) -> String {
    sent.lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

#[gpui::test]
fn rate_limit_banner_names_weekly_limit_and_switches_inline_without_settings(
    cx: &mut TestAppContext,
) {
    use std::cell::RefCell;
    use std::rc::Rc;
    let (shell, cx, _) = rate_limited_fixture(cx, "chat-rate-limit-inline", true, false);
    let clock = super::rate_limit::reset_clock(RL_RESET).unwrap();
    shell.read_with(cx, |s, cx| {
        let info = s.chat_limit_info(&local_key(SESSION), cx);
        assert_eq!(
            super::rate_limit::banner_words(info, "claude", false),
            (
                ctext::LIMIT_TITLE_WEEKLY.format(&[("agent", "Claude")]),
                ctext::LIMIT_CAN_CONTINUE_AT.format(&[("time", &clock)])
            )
        );
    });
    assert!(cx.debug_bounds("chat-rate-limit-text").is_some());
    assert!(cx.debug_bounds("chat-auto-continue-arm").is_some());

    let switched = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let sidebar = shell.read(cx).sidebar.clone();
        let switched = switched.clone();
        cx.subscribe(
            &sidebar,
            move |_, e: &krill_app_core::sidebar::SwitchSessionAccount, _| {
                switched.borrow_mut().push(e.clone());
            },
        )
        .detach();
    });
    let switch_btn = cx.debug_bounds("chat-switch-account").unwrap();
    cx.simulate_click(switch_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| shell.read(cx).settings().is_none()));
    assert_eq!(
        *switched.borrow(),
        vec![krill_app_core::sidebar::SwitchSessionAccount {
            host: krill_app_core::hosts::HostId::Local,
            session: SESSION,
            provider: krill_proto::usage::ProviderKind::Claude,
            account_id: "other".into(),
        }]
    );
}

#[gpui::test]
fn rate_limit_banner_without_alternatives_opens_account_settings(cx: &mut TestAppContext) {
    let (shell, cx, _) = rate_limited_fixture(cx, "chat-rate-limit-add-account", false, false);
    let switch_btn = cx.debug_bounds("chat-switch-account").unwrap();
    cx.simulate_click(switch_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| shell.read(cx).settings().is_some()));
    assert!(cx.debug_bounds("admin-center").is_some());
}

#[gpui::test]
fn auto_continue_arms_from_setting_cancels_and_sends_once_after_reset(cx: &mut TestAppContext) {
    use std::time::Duration;
    let (shell, cx, sent) = rate_limited_fixture(cx, "chat-auto-continue", false, true);
    let key = local_key(SESSION);
    // Setting on: the next composer sync schedules it and the banner offers Cancel.
    shell.update(cx, |s, cx| s.sync_auto_continue(&key, cx));
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.chat.auto_continue.contains_key(&key)));
    assert!(cx.debug_bounds("chat-auto-continue-scheduled").is_some());
    let cancel = cx.debug_bounds("chat-auto-continue-cancel").unwrap();
    assert!(cx.debug_bounds("chat-auto-continue-arm").is_none());

    // Cancel drops it and the same cycle is not re-armed automatically.
    cx.simulate_click(cancel.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.update(cx, |s, cx| s.sync_auto_continue(&key, cx));
    assert!(shell.read_with(cx, |s, _| !s.chat.auto_continue.contains_key(&key)));
    assert!(cx.debug_bounds("chat-auto-continue-arm").is_some());

    // A hand-sent prompt cancels a manual schedule too.
    let arm = cx.debug_bounds("chat-auto-continue-arm").unwrap();
    cx.simulate_click(arm.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.chat.auto_continue.contains_key(&key)));
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("by hand", window, cx));
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| !s.chat.auto_continue.contains_key(&key)));
    assert!(sent_text(&sent).contains("by hand"));
    assert!(
        cx.debug_bounds("chat-rate-limit-banner").is_none(),
        "manual prompt submit clears stale rate_limited banner immediately"
    );

    // Hit the limit again, re-arm by hand, and verify the reset sends the continue prompt once.
    sent.lock().unwrap().clear();
    shell.update(cx, |s, cx| {
        if let Some(log) = s.chat.logs.get_mut(&key) {
            log.meta.rate_limited = true;
        }
        cx.notify();
    });
    cx.run_until_parked();
    let arm = cx.debug_bounds("chat-auto-continue-arm").unwrap();
    cx.simulate_click(arm.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.update(cx, |s, _| s.chat.now_override = Some(RL_RESET + 5));
    cx.executor().advance_clock(Duration::from_secs(65));
    cx.run_until_parked();
    let prompt = ctext::AUTO_CONTINUE_PROMPT.get();
    assert_eq!(sent_text(&sent).matches(prompt).count(), 1);
    assert!(shell.read_with(cx, |s, _| !s.chat.auto_continue.contains_key(&key)));
    cx.executor().advance_clock(Duration::from_secs(120));
    cx.run_until_parked();
    shell.update(cx, |s, cx| s.sync_auto_continue(&key, cx));
    assert_eq!(sent_text(&sent).matches(prompt).count(), 1);
}

#[gpui::test]
fn auto_continue_continues_early_on_account_switch_with_fresh_headroom(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountInfo, AccountsSnapshot, ProviderKind, Snapshot, Window};
    struct StateSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StateSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx, sent) = rate_limited_fixture(cx, "chat-auto-continue-switch", true, true);
    let key = local_key(SESSION);
    // Initial rate limit on account `main` arms the timer for RL_RESET (60s away).
    shell.update(cx, |s, cx| s.sync_auto_continue(&key, cx));
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.chat.auto_continue.contains_key(&key)));
    assert!(sent_text(&sent).is_empty());

    // Simulate switching the session to `other` (which has fresh headroom) BEFORE RL_RESET!
    let switched_sessions = krill_app_core::sidebar::Snapshot {
        sessions: vec![krill_app_core::sidebar::Session {
            id: SESSION,
            status: krill_proto::control::AgentStatus {
                state: krill_proto::control::AgentState::Done,
                agent: "claude".into(),
                since_unix_ns: 2,
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: Some(krill_proto::control::SessionAccount {
                session: SESSION,
                account_id: "other".into(),
                label: "other".into(),
            }),
        }],
        trees: std::collections::BTreeMap::new(),
    };
    let fresh_snap = AccountsSnapshot {
        accounts: vec![
            AccountInfo {
                id: "main".into(),
                provider: ProviderKind::Claude,
                label: "main".into(),
                email: None,
                profile_dir: "/synthetic/main".into(),
                active: false,
                host_default: false,
                stale: false,
                usage: Snapshot {
                    five_hour: None,
                    seven_day: Some(Window {
                        percent: 100,
                        resets_at: Some(RL_RESET.to_string()),
                    }),
                },
            },
            AccountInfo {
                id: "other".into(),
                provider: ProviderKind::Claude,
                label: "other".into(),
                email: None,
                profile_dir: "/synthetic/other".into(),
                active: true,
                host_default: false,
                stale: false,
                usage: Snapshot {
                    five_hour: Some(Window {
                        percent: 15,
                        resets_at: Some((RL_RESET + 3_600).to_string()),
                    }),
                    seven_day: None,
                },
            },
        ],
        ..AccountsSnapshot::default()
    };
    shell.update(cx, |s, cx| {
        s.on_chat_account_switch_requested(&key, "other", cx);
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(std::sync::Arc::new(StateSource(switched_sessions)), cx);
        });
    });
    cx.run_until_parked();
    shell.update(cx, |s, cx| {
        s.apply_accounts_snapshot_for_host(krill_app_core::hosts::HostId::Local, fresh_snap, cx);
    });
    cx.run_until_parked();

    // Immediately continued early without waiting for RL_RESET, and only once.
    let prompt = ctext::AUTO_CONTINUE_PROMPT.get();
    assert_eq!(sent_text(&sent).matches(prompt).count(), 1);
    assert!(shell.read_with(cx, |s, _| !s.chat.auto_continue.contains_key(&key)));

    // Re-syncing does not double-send.
    shell.update(cx, |s, cx| s.sync_auto_continue(&key, cx));
    cx.run_until_parked();
    assert_eq!(sent_text(&sent).matches(prompt).count(), 1);
}

#[gpui::test]
fn auto_continue_survives_restart_once_and_respects_explicit_false(cx: &mut TestAppContext) {
    let layout_path = state_path("chat-auto-continue-restart");
    let state_dir = layout_path.parent().expect("state dir").to_path_buf();
    // First run: record a pending cut on `main` resetting at RL_RESET.
    {
        let (shell, cx, sent) = rate_limited_fixture_at(cx, layout_path.clone(), false, true);
        let key = local_key(SESSION);
        shell.update(cx, |s, cx| s.sync_auto_continue(&key, cx));
        cx.run_until_parked();
        assert!(sent_text(&sent).is_empty());
        assert!(state_dir.join("chat-rate-limit-recovery.json").is_file());
    }

    // Second run with setting explicitly OFF (`false`): even after reset elapsed, must NOT send.
    {
        let (shell, cx, sent) = rate_limited_fixture_at(cx, layout_path.clone(), false, false);
        let key = local_key(SESSION);
        shell.update(cx, |s, cx| {
            s.chat.now_override = Some(RL_RESET + 10);
            s.sync_auto_continue(&key, cx);
        });
        cx.run_until_parked();
        assert!(sent_text(&sent).is_empty());
    }

    // Third run with setting ON (`true`) after reset elapsed: continues ONCE and persists `Continued`.
    {
        let (shell, cx, sent) = rate_limited_fixture_at(cx, layout_path.clone(), false, true);
        let key = local_key(SESSION);
        shell.update(cx, |s, cx| {
            s.chat.now_override = Some(RL_RESET + 10);
            s.sync_auto_continue(&key, cx);
        });
        cx.run_until_parked();
        let prompt = ctext::AUTO_CONTINUE_PROMPT.get();
        assert_eq!(sent_text(&sent).matches(prompt).count(), 1);
    }

    // Fourth run (another restart): already persisted as `Continued`, must NEVER double-send!
    {
        let (shell, cx, sent) = rate_limited_fixture_at(cx, layout_path, false, true);
        let key = local_key(SESSION);
        shell.update(cx, |s, cx| {
            s.chat.now_override = Some(RL_RESET + 30);
            s.sync_auto_continue(&key, cx);
        });
        cx.run_until_parked();
        assert!(sent_text(&sent).is_empty());
    }
}

pub(super) fn bot_for(session: SessionId, paused: bool) -> krill_bots_ui::bots::SidebarBot {
    let id = krill_proto::bots::BotId::new("orca-like").unwrap();
    let mut cfg =
        krill_proto::bots::BotConfig::new(id.clone(), "Shop", "claude", 1_700_000_000_000).unwrap();
    cfg.paused = paused;
    cfg.schedules = vec![krill_proto::bots::BotScheduleConfig {
        id: "s1".into(),
        name: "Morning triage".into(),
        cron: "0 9 * * *".into(),
        prompt: "Triage new issues.".into(),
        enabled: true,
        timezone: None,
        once: false,
        run_at_ms: None,
        last_fired_ms: None,
    }];
    let summary = krill_proto::bots::BotSessionSummary {
        session_id: session,
        bot_id: id,
        link_id: None,
        pid: 1,
        live: true,
        working: false,
        label: String::new(),
        created_at_ms: 0,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(
        &[cfg],
        &[],
        &[],
        std::slice::from_ref(&summary),
    )
    .bots
    .remove(0);
    row.sessions = vec![summary];
    row
}

/// Orca's bot chat rows: the Home pill, the paused banner and its Resume, a settled turn folded
/// behind "Worked for" that opens on press, a connector sender tag over the words alone, a
/// schedule's turn as "Scheduled · name" with its instructions, and a memory receipt.
#[gpui::test]
fn bot_chat_draws_orca_rows_and_they_open_on_press(cx: &mut TestAppContext) {
    let at = |kind: ChatItemKind, text: &str, at: &str| ChatItem {
        kind,
        text: text.into(),
        at: at.into(),
        ..Default::default()
    };
    let slack = format!(
        "[Krill external message via slack | channel: C1 | from: Sam Lee (U1)]\n{}",
        krill_proto::bots::fence_quoted_text("배포 언제?")
    );
    let (shell, cx) = fixture(
        cx,
        "chat-bot-orca-rows",
        vec![
            at(ChatItemKind::User, "fix it", "2026-11-22T01:00:00Z"),
            at(ChatItemKind::Assistant, "looking", "2026-11-22T01:00:02Z"),
            at(ChatItemKind::ToolCall, "Read a.rs", "2026-11-22T01:00:05Z"),
            at(ChatItemKind::ToolResult, "ok", "2026-11-22T01:00:06Z"),
            at(ChatItemKind::Assistant, "fixed", "2026-11-22T01:00:16Z"),
            at(ChatItemKind::User, &slack, "2026-11-22T01:01:00Z"),
            at(ChatItemKind::Assistant, "tonight", "2026-11-22T01:01:04Z"),
            at(
                ChatItemKind::User,
                "Triage new issues.",
                "2026-11-22T02:00:00Z",
            ),
            at(
                ChatItemKind::Assistant,
                "nothing urgent",
                "2026-11-22T02:00:09Z",
            ),
        ],
    );
    shell.update(cx, |s, cx| {
        s.sidebar_bots = vec![bot_for(SESSION, true)];
        let bot = s.sidebar_bots[0].id.clone();
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot),
            (
                std::time::Instant::now(),
                memory_notes(&[krill_proto::bots::BotMemoryHistoryEntry {
                    entry_id: format!("turn-s{}-1-1", SESSION.0),
                    bot_id: krill_proto::bots::BotId::new("orca-like").unwrap(),
                    timestamp_ms: 1_795_314_062_000,
                    actor: "bot:orca-like".into(),
                    action: "turn".into(),
                    added: vec!["Ships at 6pm".into()],
                    removed: Vec::new(),
                    before_content: String::new(),
                    after_content: String::new(),
                    undoable: true,
                    undone: false,
                }]),
            ),
        );
        cx.notify();
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-bot-home-banner").is_some());
    assert!(cx.debug_bounds("chat-bot-paused-banner").is_some());
    assert!(cx.debug_bounds("chat-bot-paused-resume").is_some());
    // The first turn folds its work behind "16s 작업 완료"; its answer stays.
    assert!(cx.debug_bounds("chat-work-run-toggle").is_none());
    let bar = cx.debug_bounds("chat-turn-bar-0").unwrap();
    cx.simulate_click(bar.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-work-run-toggle").is_some());
    // A connector's message is #189's source card, not an owner bubble.
    assert!(cx.debug_bounds("chat-asker-tag").is_none());
    // The schedule's turn, then its instructions on press.
    let run = cx.debug_bounds("chat-scheduled-run").unwrap();
    assert!(cx.debug_bounds("chat-scheduled-copy").is_none());
    cx.simulate_click(run.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-scheduled-copy").is_some());
    // The memory receipt opens to its Open memory link.
    let memory = cx.debug_bounds("chat-memory-note").unwrap();
    assert!(cx.debug_bounds("chat-memory-open").is_none());
    cx.simulate_click(memory.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-memory-open").is_some());
    // Orca's message rows: Copy and the time, as icons.
    assert!(cx.debug_bounds("chat-copy-item").is_some());
    assert!(cx.debug_bounds("chat-message-time").is_some());
}

/// The image viewer zooms in and out, fits again, and copies the picture as PNG.
#[gpui::test]
fn chat_image_viewer_zooms_fits_and_copies_png(cx: &mut TestAppContext) {
    let dir = state_path("chat-viewer-zoom");
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("pic.png");
    image::RgbaImage::from_pixel(40, 30, image::Rgba([10, 20, 30, 255]))
        .save(&png)
        .unwrap();
    let (shell, cx) = fixture(cx, "chat-viewer-zoom-ui", vec![]);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_chat_image_viewer(vec![png.clone()], vec![1], 0, window, cx);
        });
    });
    cx.run_until_parked();
    let fit = cx.debug_bounds("chat-image-viewer-fit").unwrap();
    let zoom_in = cx.debug_bounds("chat-image-viewer-zoom-in").unwrap();
    cx.simulate_click(zoom_in.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let zoom = shell.read_with(cx, |s, _| s.chat.images.viewer.as_ref().unwrap().zoom);
    assert!((zoom - 1.25).abs() < 0.001, "{zoom}");
    cx.simulate_click(fit.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let zoom = shell.read_with(cx, |s, _| s.chat.images.viewer.as_ref().unwrap().zoom);
    assert!((zoom - 1.).abs() < f32::EPSILON);
    let copy = cx.debug_bounds("chat-image-viewer-copy").unwrap();
    cx.simulate_click(copy.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let copied = cx.update(|_, cx| cx.read_from_clipboard());
    assert!(
        copied.is_some_and(|item| item.entries().iter().any(|e| matches!(
            e,
            gpui::ClipboardEntry::Image(img) if img.bytes.starts_with(b"\x89PNG")
        ))),
        "the picture is on the clipboard as PNG"
    );
}

/// Orca's create offer card: "New bot", its name and purpose, Not now and Create bot while open;
/// answered, only its status (and Open once created).
#[gpui::test]
fn bot_create_offer_card_offers_create_and_not_now_until_answered(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-bot-offer",
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "help".into(),
            ..Default::default()
        }],
    );
    let offer = |dismissed: bool| krill_proto::bots::BotOffer {
        offer_id: "offer-1".into(),
        bot_id: krill_proto::bots::BotId::new("orca-like").unwrap(),
        session_id: Some(SESSION.0),
        name: "Ledger".into(),
        purpose: "Keeps the spend sheet.".into(),
        offered_at_ms: 1,
        created: None,
        dismissed,
    };
    let show = |shell: &Entity<Shell>, cx: &mut VisualTestContext, dismissed: bool| {
        shell.update(cx, |s, cx| {
            s.sidebar_bots = vec![bot_for(SESSION, false)];
            let bot = s.sidebar_bots[0].id.clone();
            s.chat.bot_notes.insert(
                (krill_app_core::hosts::HostId::Local, bot),
                (
                    std::time::Instant::now(),
                    offer_notes(vec![offer(dismissed)]),
                ),
            );
            cx.notify();
        });
        cx.run_until_parked();
    };
    show(&shell, cx, false);
    assert!(cx.debug_bounds("chat-create-offer").is_some());
    assert!(cx.debug_bounds("chat-offer-create").is_some());
    assert!(cx.debug_bounds("chat-offer-not-now").is_some());
    show(&shell, cx, true);
    assert!(cx.debug_bounds("chat-create-offer").is_some());
    assert!(cx.debug_bounds("chat-offer-create").is_none());
}

#[gpui::test]
fn memory_note_toggle_bumps_log_revision_for_list_remeasure(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-memory-revision",
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "remember".into(),
            at: "2026-11-22T01:00:00Z".into(),
            ..Default::default()
        }],
    );
    shell.update(cx, |s, cx| {
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        let bot = s.sidebar_bots[0].id.clone();
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot),
            (
                std::time::Instant::now(),
                memory_notes(&[krill_proto::bots::BotMemoryHistoryEntry {
                    entry_id: format!("turn-s{}-1-1", SESSION.0),
                    bot_id: krill_proto::bots::BotId::new("orca-like").unwrap(),
                    timestamp_ms: 1_795_314_062_000,
                    actor: "bot:orca-like".into(),
                    action: "turn".into(),
                    added: vec!["Prefers dark mode".into()],
                    removed: Vec::new(),
                    before_content: String::new(),
                    after_content: String::new(),
                    undoable: true,
                    undone: false,
                }]),
            ),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let before = shell.read_with(cx, |s, _| s.chat.logs[&local_key(SESSION)].revision);
    let memory = cx.debug_bounds("chat-memory-note").unwrap();
    cx.simulate_click(memory.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let after = shell.read_with(cx, |s, _| s.chat.logs[&local_key(SESSION)].revision);
    assert_ne!(
        before, after,
        "toggling open_memory_notes must increment log.revision so ChatList::sync remeasures"
    );
}

#[gpui::test]
fn image_viewer_blocks_workspace_shortcuts_and_cmd_w_closes_viewer_first(cx: &mut TestAppContext) {
    let dir = state_path("chat-viewer-cmd-w");
    std::fs::create_dir_all(&dir).unwrap();
    let png_a = dir.join("a.png");
    let png_b = dir.join("b.png");
    image::RgbaImage::from_pixel(20, 20, image::Rgba([10, 20, 30, 255]))
        .save(&png_a)
        .unwrap();
    image::RgbaImage::from_pixel(20, 20, image::Rgba([40, 50, 60, 255]))
        .save(&png_b)
        .unwrap();
    let (shell, cx) = fixture(cx, "chat-viewer-overlay", vec![]);
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_chat_image_viewer(
                vec![png_a.clone(), png_b.clone()],
                vec![1, 2],
                0,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.has_blocking_overlay()));

    // Copy PNG sets copied_at and clears after 1500ms; stepping clears immediately.
    let copy_btn = cx.debug_bounds("chat-image-viewer-copy").unwrap();
    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(1600));
    cx.run_until_parked();

    // SplitRight and ToggleChatView are blocked while the viewer is open.
    cx.dispatch_action(crate::shell::SplitRight);
    cx.dispatch_action(crate::shell::ToggleChatView);
    cx.run_until_parked();
    assert_eq!(shell.read_with(cx, |s, _| s.layout.visible().len()), 1);
    assert!(shell.read_with(cx, |s, cx| s.is_pane_chat_view(pane, cx)));

    // ClosePane (Cmd+W) closes the image viewer instead of closing the pane behind it.
    cx.dispatch_action(crate::shell::ClosePane);
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| !s.has_chat_image_viewer()));
    assert!(shell.read_with(cx, |s, _| s.layout.pane_exists(pane)));
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn bot_offer_create_guard_and_host_switch_preserve_open_bot_chat(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotConfig, BotId, BotOffer, BotRpcRequest, BotRpcResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (shell, cx) = fixture(
        cx,
        "chat-bot-offer-host-guard",
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "hi".into(),
            ..Default::default()
        }],
    );
    let create_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&create_calls);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::CreateBot(params) => {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            let id = BotId::new("ledger").unwrap();
            let cfg = BotConfig::new(id, &params.name, &params.agent_id, 1).unwrap();
            Ok(BotRpcResponse::Bot(Box::new(cfg)))
        }
        _ => Ok(BotRpcResponse::Ok),
    });
    let offer = BotOffer {
        offer_id: "offer-dup".into(),
        bot_id: BotId::new("orca-like").unwrap(),
        session_id: Some(SESSION.0),
        name: "Ledger".into(),
        purpose: "Tracks budget.".into(),
        offered_at_ms: 1,
        created: None,
        dismissed: false,
    };
    shell.update(cx, |s, cx| {
        s.bot_rpc_override = Some(rpc);
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        let bot_id = s.sidebar_bots[0].id.clone();
        s.chat.bot_souls.insert(
            (krill_app_core::hosts::HostId::Local, bot_id),
            "Local soul".into(),
        );
        s.sync_bot_item_notes(&local_key(SESSION), cx);
        // Double click create_offered_bot synchronously must fire only once.
        s.create_offered_bot(&local_key(SESSION), &offer, cx);
        s.create_offered_bot(&local_key(SESSION), &offer, cx);
        assert!(s.chat.creating_offers.contains("offer-dup"));
        // Switching launch_host to remote keeps the open local bot chat metadata intact.
        s.launch_host = krill_app_core::hosts::HostId::Remote("other".into());
        s.sidebar_bots.clear();
        assert!(s.chat_bot(&local_key(SESSION)).is_some());
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(
        create_calls.load(Ordering::SeqCst),
        1,
        "creating_offers must block duplicate CreateBot RPCs"
    );
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.creating_offers.contains("offer-dup"));
    });
}

#[gpui::test]
fn chat_error_banners_dismiss_on_click_and_input_change(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-error-dismiss", vec![]);
    let key = local_key(SESSION);
    let input = cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            s.chat.prompt_failed.insert(key.clone());
            s.chat.multiline_blocked.insert(key.clone());
            cx.notify();
            input
        })
    });
    cx.run_until_parked();
    let dismiss_prompt = cx.debug_bounds("chat-prompt-error-dismiss").unwrap();
    let dismiss_multiline = cx.debug_bounds("chat-multiline-error-dismiss").unwrap();
    cx.simulate_click(dismiss_prompt.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| !s.chat.prompt_failed.contains(&key)));
    cx.simulate_click(dismiss_multiline.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| !s.chat.multiline_blocked.contains(&key)));

    // Typing (InputEvent::Change) also clears both flags.
    cx.update(|window, cx| {
        shell.update(cx, |s, _cx| {
            s.chat.prompt_failed.insert(key.clone());
            s.chat.multiline_blocked.insert(key.clone());
        });
        input.update(cx, |st, cx| st.focus(window, cx));
    });
    cx.simulate_input("edited");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.prompt_failed.contains(&key));
        assert!(!s.chat.multiline_blocked.contains(&key));
    });
}

/// An error used to run from edge to edge over the composer's column, and a long reason pushed its
/// close button off the pane.
#[gpui::test]
fn chat_errors_line_up_with_the_composer_and_keep_their_close_button(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-error-column", vec![]);
    let key = local_key(SESSION);
    shell.update(cx, |s, cx| {
        s.chat.poll_failed.insert(key.clone());
        s.chat.prompt_failed.insert(key.clone());
        s.chat
            .prompt_error_messages
            .insert(key.clone(), "the agent did not answer in time ".repeat(8));
        s.chat.multiline_blocked.insert(key.clone());
        s.chat.prompt_review.insert(key.clone());
        cx.notify();
    });
    for width in [1200., 380.] {
        cx.simulate_resize(size(px(width), px(900.)));
        cx.run_until_parked();
        let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
        for strip in [
            "chat-poll-error",
            "chat-prompt-error",
            "chat-multiline-error",
            "chat-prompt-review",
        ] {
            let bounds = cx.debug_bounds(strip).unwrap();
            assert_eq!(
                (bounds.left(), bounds.right()),
                (composer.left(), composer.right()),
                "{strip} at {width}px"
            );
        }
        for (strip, close) in [
            ("chat-prompt-error", "chat-prompt-error-dismiss"),
            ("chat-multiline-error", "chat-multiline-error-dismiss"),
        ] {
            let (strip, close) = (
                cx.debug_bounds(strip).unwrap(),
                cx.debug_bounds(close).unwrap(),
            );
            assert!(
                strip.contains(&close.center()) && close.right() <= strip.right(),
                "{close:?} left {strip:?} at {width}px"
            );
        }
    }
}

/// The hover-only buttons keep their width while they are hidden: a time after them floated alone
/// in the middle of the row.
#[gpui::test]
fn reply_time_sits_beside_the_buttons_that_show(cx: &mut TestAppContext) {
    let (_, cx) = fixture(
        cx,
        "chat-reply-time",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "done".into(),
            at: "2026-11-21T09:16:00+09:00".into(),
            ..Default::default()
        }],
    );
    let shown = cx.debug_bounds("chat-reply-actions").unwrap();
    let time = cx.debug_bounds("chat-message-time").unwrap();
    assert!(cx.debug_bounds("chat-retry-item").is_none());
    cx.simulate_mouse_move(time.center(), None, gpui::Modifiers::default());
    cx.run_until_parked();
    let hidden = cx.debug_bounds("chat-retry-item").unwrap();
    assert!(
        shown.right() <= time.left() && time.right() <= hidden.left(),
        "{shown:?} {time:?} {hidden:?}"
    );
    assert_eq!(cx.debug_bounds("chat-message-time"), Some(time));
}

#[gpui::test]
fn prune_chat_sessions_drops_cooldown_history_tokens_and_other_inputs(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-prune-leaks", vec![]);
    let stale_key = local_key(SessionId(9999));
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.chat.stop_cooldown.insert(
                stale_key.clone(),
                super::StopCooldown {
                    turn_since: 42,
                    until: std::time::Instant::now() + std::time::Duration::from_secs(2),
                },
            );
            s.chat
                .sent_history
                .insert(stale_key.clone(), vec!["old".into()]);
            s.chat.history_cursor.insert(stale_key.clone(), 0);
            s.chat
                .history_saved_draft
                .insert(stale_key.clone(), "saved".into());
            s.chat
                .image_tokens
                .entry(stale_key.clone())
                .or_default()
                .insert(std::path::PathBuf::from("/tmp/a.png"));
            s.ensure_question_other_input(&stale_key, "tool:1", window, cx);
            s.prune_chat_sessions();
            assert!(!s.chat.stop_cooldown.contains_key(&stale_key));
            assert!(!s.chat.sent_history.contains_key(&stale_key));
            assert!(!s.chat.history_cursor.contains_key(&stale_key));
            assert!(!s.chat.history_saved_draft.contains_key(&stale_key));
            assert!(!s.chat.image_tokens.contains_key(&stale_key));
            assert!(
                !s.chat
                    .question_other_inputs
                    .contains_key(&(stale_key.clone(), "tool:1".into()))
            );
        });
    });
}

#[gpui::test]
fn remote_bot_without_workspace_footer_does_not_overwrite_clipboard_and_efforts_localize(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        composer::effort_text("minimal"),
        ctext::EFFORT_MINIMAL.get()
    );
    assert_eq!(composer::effort_text("ultra"), ctext::EFFORT_ULTRA.get());
    assert_eq!(
        composer::effort_text("very_high"),
        ctext::EFFORT_XHIGH.get()
    );
    assert_eq!(
        composer::effort_text("very-high"),
        ctext::EFFORT_XHIGH.get()
    );
    assert_eq!(composer::effort_text("none"), ctext::EFFORT_NONE.get());
    assert_eq!(composer::effort_text("off"), ctext::EFFORT_OFF.get());

    let (shell, cx) = fixture(cx, "chat-remote-no-workspace", vec![]);
    let remote = krill_app_core::hosts::HostId::Remote("box".into());
    shell.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.launch_host = remote.clone();
        s.layout.set_host(pane, remote.clone());
        let mut bot = bot_for(SESSION, false);
        bot.host = remote.clone();
        bot.workspace = None;
        s.sidebar_bots = vec![bot];
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep-me".into()));
        cx.notify();
    });
    cx.run_until_parked();
    let folder = cx.debug_bounds("chat-composer-folder").unwrap();
    cx.simulate_click(folder.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let clip = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(
        clip.as_deref(),
        Some("keep-me"),
        "clicking static folder label for remote bot without workspace must not overwrite clipboard"
    );
    assert!(shell.read_with(cx, |s, _| s.notice.is_none()));

    // With a folder to copy, the click says that it replaced the clipboard.
    shell.update(cx, |s, cx| {
        s.sidebar_bots[0].workspace = Some("/srv/box".into());
        cx.notify();
    });
    cx.run_until_parked();
    let folder = cx.debug_bounds("chat-composer-folder").unwrap();
    cx.simulate_click(folder.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let clip = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(clip.as_deref(), Some("/srv/box"));
    assert_eq!(
        shell.read_with(cx, |s, _| s.notice.clone()).as_deref(),
        Some(krill_app_core::i18n::catalog::bots::SV_PATH_COPIED.get())
    );

    // A long name is shortened on a narrow pane, not cut off at its edge.
    cx.simulate_resize(size(px(380.), px(720.)));
    let long = "weekly-storefront-report-assistant-for-the-whole-sales-team";
    for folder in [None, Some(format!("/srv/{long}"))] {
        shell.update(cx, |s, cx| {
            s.sidebar_bots[0].name = long.into();
            s.sidebar_bots[0].workspace = folder;
            cx.notify();
        });
        cx.run_until_parked();
        let chip = cx.debug_bounds("chat-composer-folder").unwrap();
        let row = cx.debug_bounds("chat-composer-workspace").unwrap();
        assert!(chip.right() <= row.right(), "{chip:?} in {row:?}");
    }
}

/// Commits 1–4 (`6edf9f05`, `c9e22e23`, `dcde358a`, `028100ad`):
/// - Consecutive activity rows (agent messages, item notes) get even 4px spacing while leaving
///   16px before regular messages.
/// - Item note chips use full available width beyond 256px before truncating, and stay readable
///   (>= 96px) even with a long comment/detail on the same row.
/// - Agent message rows show a plain first-line preview and an always-visible chevron that opens
///   the full details box on click.
#[gpui::test]
fn chat_activity_rows_even_spacing_wide_chips_and_expandable_agent_message(
    cx: &mut TestAppContext,
) {
    let long_title = "Investigate intermittent webhook delivery retries across regional queues";
    let (shell, cx) = fixture(
        cx,
        "chat-activity-sync-2b",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "[Krill bot mail from Release Bot] Subject: Nightly check\nAll **tests** passed on `src/**/*.rs`.\nDetails on line two.".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Acknowledged, continuing the deploy.".into(),
                ..Default::default()
            },
        ],
    );
    shell.update(cx, |s, cx| {
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        let bot_id = s.sidebar_bots[0].id.clone();
        let started = BotNote {
            session: Some(SESSION),
            note: Arc::new(work_run::ItemNote {
                at_ms: 1_000,
                actor: work_run::NoteActor::Bot,
                action: work_run::NoteAction::Status(krill_proto::bots::BotItemStatus::Working),
                item_uid: Some("uid-started".into()),
                number: None,
                card: false,
                status: krill_proto::bots::BotItemStatus::Working,
                title: long_title.into(),
                detail: String::new(),
            }),
        };
        let commented = BotNote {
            session: Some(SESSION),
            note: Arc::new(work_run::ItemNote {
                at_ms: 2_000,
                actor: work_run::NoteActor::Bot,
                action: work_run::NoteAction::Commented,
                item_uid: Some("uid-commented".into()),
                number: None,
                card: false,
                status: krill_proto::bots::BotItemStatus::Working,
                title: "Refactor authentication middleware pipeline".into(),
                detail: "Long comment detail that should yield space first before crushing the item chip".into(),
            }),
        };
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot_id),
            (std::time::Instant::now(), vec![started, commented]),
        );
        cx.notify();
    });
    cx.run_until_parked();

    // Commit 3 (dcde358a): agent message row shows sender, first-line preview, always-visible
    // chevron, and opens its details box on click.
    assert!(cx.debug_bounds("chat-notice").is_some());
    assert!(cx.debug_bounds("chat-notice-sender").is_some());
    assert!(cx.debug_bounds("chat-notice-preview").is_some());
    let chevron = cx
        .debug_bounds("chat-notice-chevron")
        .expect("always-visible chevron on multi-line agent message");
    assert!(chevron.size.width > gpui::px(0.));
    assert!(cx.debug_bounds("chat-notice-details").is_none());

    let toggle = cx
        .debug_bounds("chat-notice-toggle")
        .expect("notice toggle row");
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-notice-details").is_some(),
        "clicking agent message row expands details box"
    );

    // Commits 2 & 4 (c9e22e23, 028100ad): item chip uses width beyond 256px when room permits,
    // and stays >= 96px readable even with a long comment next to it.
    let chip = cx
        .debug_bounds("chat-item-note-chip")
        .expect("item note chip rendered");
    assert!(
        chip.size.width >= gpui::px(96.),
        "item pill must stay readable (>= 96px), got {:?}",
        chip.size.width
    );
}

#[gpui::test]
fn chat_inline_image_token_submit_reconciles_without_duplicate_or_timeout(cx: &mut TestAppContext) {
    use krill_proto::input::Delivery;
    use krill_proto::term_modes::Modes;

    let dir = TestTempDir::new("chat-inline-image-reconcile");
    let png = dir.path().join("shot.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 120, 220, 255]))
        .save(&png)
        .unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-inline-image-reconcile",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let recorded = sent.clone();
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    let key = local_key(SESSION);
    let polled_items = std::sync::Arc::new(std::sync::Mutex::new(Vec::<ChatItem>::new()));
    let poll_source = polled_items.clone();

    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            attach_live_test_pane(shell, pane, SESSION, cx);
            shell.paths = Some(krill_proto::daemon::Paths {
                socket: "/fake/socket".into(),
                holder: "/fake/holder".into(),
                krilld: "/fake/krilld".into(),
            });
            shell.on_frame(
                pane,
                krill_proto::term_modes::TERM_MODES,
                &postcard::to_stdvec(&Modes {
                    flags: Modes::BRACKETED_PASTE,
                    kitty: 0,
                })
                .unwrap(),
                cx,
            );
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            shell.chat.poll_call = Some(std::sync::Arc::new(move |_| {
                let items = std::mem::take(&mut *poll_source.lock().unwrap());
                Ok(krill_proto::control::Reply::AgentHistory(
                    krill_proto::agent_history::Response::ChatPolled(ChatPollSnapshot {
                        agent: "claude".into(),
                        bound: true,
                        items,
                        session_id: "chat-ui-test".into(),
                        transcript_path: "/fake/chat-ui.jsonl".into(),
                        ..Default::default()
                    }),
                ))
            }));
            shell.attach_dropped_paths_to_chat(
                &key,
                &gpui::ExternalPaths(vec![png.clone()].into()),
                window,
                cx,
            );
            shell.ensure_chat_input(key.clone(), window, cx)
        })
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-attachment-image-pill-1").is_some());
    assert_eq!(input.read_with(cx, |s, _| s.tokens().len()), 1);

    // Type directly after `[Image #1]` with no space (`[Image #1]이거 봐`) and submit.
    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            gpui::EntityInputHandler::replace_text_in_range(state, None, "이거 봐", window, cx);
        });
        shell.update(cx, |shell, cx| {
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();

    let first_payload = sent_text(&sent);
    assert!(
        first_payload.contains(&format!("{} 이거 봐", png.display()))
            || first_payload.contains(&format!("'{}' 이거 봐", png.display())),
        "submitted payload must separate image path from text, got {first_payload:?}"
    );
    shell.read_with(cx, |s, _| {
        let pending = &s.chat.pending_prompts[&key];
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].display_text, "이거 봐",
            "pending display_text must strip inline image token span"
        );
    });
    assert!(cx.debug_bounds("chat-pending-card").is_some());

    // Poll back the krilld-stripped user item (`item.text = "이거 봐"`, `item.file_path = png`).
    polled_items.lock().unwrap().push(ChatItem {
        kind: ChatItemKind::User,
        text: "이거 봐".into(),
        file_path: png.display().to_string(),
        ..Default::default()
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_secs(16));
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("chat-pending-card").is_none(),
        "reconciled prompt must not leave a duplicate pending card"
    );
    shell.read_with(cx, |s, cx| {
        assert!(s.chat.pending_prompts.get(&key).is_none_or(Vec::is_empty));
        assert!(
            !s.chat.prompt_review.contains(&key),
            "reconciled inline image prompt must not time out into PROMPT_REVIEW"
        );
        assert!(
            s.chat.draft_attachments.get(&key).is_none_or(Vec::is_empty),
            "reconciled prompt must not restore draft attachments"
        );
        assert!(
            input.read(cx).value().is_empty(),
            "composer must stay empty without false draft restore, got {:?}",
            input.read(cx).value()
        );
        assert!(
            s.chat.logs[&key]
                .items
                .iter()
                .any(|item| item.kind == ChatItemKind::User && item.text == "이거 봐"),
            "polled user item must be present in transcript"
        );
    });

    // Image-only submit (`[Image #1]`) reconciles when krilld strips the path into `file_path`.
    sent.lock().unwrap().clear();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.attach_dropped_paths_to_chat(
                &key,
                &gpui::ExternalPaths(vec![png.clone()].into()),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.pending_prompts[&key][0].display_text, "");
    });
    polled_items.lock().unwrap().push(ChatItem {
        kind: ChatItemKind::User,
        text: String::new(),
        file_path: png.display().to_string(),
        ..Default::default()
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_secs(16));
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert!(s.chat.pending_prompts.get(&key).is_none_or(Vec::is_empty));
        assert!(!s.chat.prompt_review.contains(&key));
        assert!(s.chat.draft_attachments.get(&key).is_none_or(Vec::is_empty));
        assert!(input.read(cx).value().is_empty());
    });
}

#[gpui::test]
fn chat_failed_submit_with_image_restores_draft_without_duplicate_image_marker(
    cx: &mut TestAppContext,
) {
    let dir = TestTempDir::new("chat-failed-image-restore");
    let png = dir.path().join("shot.png");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([40, 180, 90, 255]))
        .save(&png)
        .unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-failed-image-restore",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    let key = local_key(SESSION);
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            attach_live_test_pane(shell, pane, SESSION, cx);
            shell.chat.send_input = Some(Box::new(|_| false));
            shell.attach_dropped_paths_to_chat(
                &key,
                &gpui::ExternalPaths(vec![png.clone()].into()),
                window,
                cx,
            );
            shell.ensure_chat_input(key.clone(), window, cx)
        })
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            gpui::EntityInputHandler::replace_text_in_range(state, None, "이거 봐", window, cx);
        });
        shell.update(cx, |shell, cx| {
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-attachment-image-pill-1").is_some());
    assert!(cx.debug_bounds("chat-pending-card").is_none());
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.chat.draft_attachments[&key].len(), 1);
        let state = input.read(cx);
        assert_eq!(state.tokens().len(), 1);
        assert_eq!(
            state.value().matches("[Image #1]").count(),
            1,
            "restored draft must not duplicate raw [Image #1] text, got {:?}",
            state.value()
        );
        assert_eq!(
            strip_image_token_spans(&state.value(), state.tokens()),
            "이거 봐"
        );
    });
}

#[gpui::test]
fn remote_chat_attachments_refuse_local_fallback_and_render_uploaded_preview(
    cx: &mut TestAppContext,
) {
    let dir = TestTempDir::new("chat-remote-attach");
    let local_png = dir.path().join("remote-shot.png");
    image::RgbaImage::from_pixel(24, 24, image::Rgba([220, 60, 40, 255]))
        .save(&local_png)
        .unwrap();
    let png_bytes = std::fs::read(&local_png).unwrap();

    let (shell, cx) = open(cx, state_path("chat-remote-attach-ui"));
    let remote_host = krill_app_core::hosts::HostId::Remote("mac-mini".into());
    let remote_session = SessionId(901);
    let remote_key = (remote_host.clone(), remote_session);
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());

    shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        shell.layout.set_host(pane, remote_host.clone());
        shell.layout.set_session(pane, remote_session);
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll_for_host(
            remote_session,
            remote_host.clone(),
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Remote ready.".into(),
                ..Default::default()
            }]),
            None,
        );
        cx.notify();
    });
    cx.run_until_parked();

    // 1. Disconnected remote refuses clipboard image paste without staging local paths.
    let clip_img = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes);
    cx.write_to_clipboard(gpui::ClipboardItem::new_image(&clip_img));
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.intercept_chat_clipboard_paste(&remote_key, window, cx);
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat
                .draft_attachments
                .get(&remote_key)
                .is_none_or(Vec::is_empty),
            "disconnected remote must never stage local clipboard image paths"
        );
        assert_eq!(
            s.notice.as_deref(),
            Some(ctext::ATTACH_REMOTE_UPLOAD_FAILED.get())
        );
    });

    // 2. Disconnected remote refuses dropped files without staging local paths.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.notice = None;
            shell.attach_dropped_paths_to_chat(
                &remote_key,
                &gpui::ExternalPaths(vec![local_png.clone()].into()),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat
                .draft_attachments
                .get(&remote_key)
                .is_none_or(Vec::is_empty),
            "disconnected remote must never stage local dropped file paths"
        );
        assert_eq!(
            s.notice.as_deref(),
            Some(ctext::ATTACH_REMOTE_UPLOAD_FAILED.get())
        );
    });

    // 3. Plain text paste still works normally on a disconnected remote pane.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("hello remote".into()));
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.notice = None;
            shell.intercept_chat_clipboard_paste(&remote_key, window, cx);
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.notice, None);
        assert_eq!(
            s.chat.inputs[&remote_key].0.read(cx).value().as_ref(),
            "hello remote"
        );
    });

    // 4. Successful remote upload keeps remote path for payload, local preview for thumbnails/viewer,
    //    and renders settled remote user bubbles with local preview while unknown remote paths stay icons.
    let remote_uploaded_path = "/var/folders/remote/krill-paste.test/remote-shot.png";
    let local_att = DraftAttachment::from_path(local_png.clone()).unwrap();
    let uploaded =
        upload_chat_attachments_with(vec![local_att], |_| Some(remote_uploaded_path.to_owned()))
            .unwrap();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let recorded = sent.clone();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            attach_live_test_pane(shell, pane, remote_session, cx);
            if let Some(live) = shell.live.get_mut(&pane) {
                live.target = Some(krill_app_core::hosts::HostTarget::remote(
                    "mac-mini",
                    std::path::PathBuf::from("/fake/remote.sock"),
                ));
            }
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.chat.inputs[&remote_key]
                .0
                .update(cx, |state, cx| state.set_value(String::new(), window, cx));
            shell.stage_chat_attachments(&remote_key, uploaded, cx);
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-attachment-image-pill-1").is_some());
    let composer_thumb = cx.debug_bounds("chat-attachment-image-0").unwrap();
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.chat
                .images
                .resolve_remote_preview(std::path::Path::new(remote_uploaded_path)),
            Some(local_png.as_path())
        );
        assert!(matches!(
            s.chat.images.thumbs_for_test(&local_png),
            Some(super::images::Loaded::Ready(_))
        ));
    });
    cx.simulate_click(composer_thumb.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        let viewer = s.chat.images.viewer.as_ref().unwrap();
        assert_eq!(viewer.paths, vec![local_png.clone()]);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Submit with text: payload uses the REMOTE path, never the local path.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let input = shell.chat.inputs[&remote_key].0.clone();
            input.update(cx, |state, cx| {
                gpui::EntityInputHandler::replace_text_in_range(
                    state,
                    None,
                    "원격 확인",
                    window,
                    cx,
                );
            });
            shell.submit_chat_prompt(&remote_key, window, cx);
        });
    });
    cx.run_until_parked();
    let payload = sent_text(&sent);
    assert!(
        payload.contains(&format!("{remote_uploaded_path} 원격 확인")),
        "remote submit must send uploaded remote path, got {payload:?}"
    );
    assert!(
        !payload.contains(&local_png.display().to_string()),
        "remote submit must not leak local path, got {payload:?}"
    );

    // Poll settled remote user bubble with 1 uploaded image + 1 unknown remote-only image.
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll_for_host(
            remote_session,
            remote_host.clone(),
            snapshot(vec![ChatItem {
                kind: ChatItemKind::User,
                text: "원격 확인".into(),
                file_path: format!("{remote_uploaded_path}\n/remote/only/unknown.png"),
                ..Default::default()
            }]),
            None,
        );
        cx.notify();
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-pending-card").is_none());
    let uploaded_tile = cx.debug_bounds("chat-message-image-0").unwrap();
    let unknown_tile = cx.debug_bounds("chat-message-image-1").unwrap();

    // Unknown remote image stays non-readable and does not open the viewer.
    cx.simulate_click(unknown_tile.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_none());

    // Locally-uploaded remote image opens the viewer using its local preview path.
    cx.simulate_click(uploaded_tile.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_some());
    shell.read_with(cx, |s, _| {
        let viewer = s.chat.images.viewer.as_ref().unwrap();
        assert_eq!(viewer.paths, vec![local_png.clone()]);
        assert_eq!(viewer.numbers, vec![1]);
    });
}

#[gpui::test]
fn wave2b_bot_chat_flush_stage_banner_autohide_side_chat_and_resume_search(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = open(cx, state_path("wave2b-bot-stage"));
    let bot_id = krill_proto::bots::BotId::new("krillbot").unwrap();
    let key = local_key(SESSION);
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Working, 100);
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        s.layout.set_session(pane, SESSION);
        s.layout.set_chat_view(pane, true);
        let cfg =
            krill_proto::bots::BotConfig::new(bot_id.clone(), "크릴봇", "agy", 1_700_000_000_000)
                .unwrap();
        let summary = krill_proto::bots::BotSessionSummary {
            session_id: SESSION,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 1,
            live: true,
            working: false,
            label: String::new(),
            created_at_ms: 0,
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(
            &[cfg],
            &[],
            &[],
            std::slice::from_ref(&summary),
        )
        .bots
        .remove(0);
        row.sessions = vec![summary];
        s.sidebar_bots = vec![row];
        s.chat.bot_souls.insert(
            (krill_app_core::hosts::HostId::Local, bot_id.clone()),
            "CI 모니터링과 이슈 분류를 담당하는 크릴 봇입니다.".into(),
        );
        s.chat.agy_version = Some("1.5.16".into());
        s.chat.agy_version_probe_started = true;
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: false,
                reset: true,
                agent: "agy".into(),
                items: Vec::new(),
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();

    // Flush stage removes outer pane-card-stage border on bot chats.
    assert!(cx.debug_bounds("pane-card-stage").is_none());
    // Unbound first-run persona shows BotFirstScreen steps card and bot home banner.
    assert!(cx.debug_bounds("chat-bot-first-screen").is_some());
    assert!(cx.debug_bounds("chat-bot-home-banner").is_some());
    assert!(cx.debug_bounds("chat-composer-agy-auth").is_some());
    assert!(cx.debug_bounds("chat-composer-permission").is_some());

    // Bound empty persona transitions to BotHowToAsk.
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: true,
                reset: true,
                agent: "agy".into(),
                items: Vec::new(),
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-bot-how-to-ask").is_some());

    // A pane too narrow for it hides the bot home banner (Orca bot-home-banner.css).
    cx.simulate_resize(size(px(320.), px(720.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-bot-home-banner").is_none());

    // Restore wide width and verify ContextCleared divider renders.
    cx.simulate_resize(size(px(1000.), px(720.)));
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: true,
                reset: true,
                agent: "agy".into(),
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "/clear".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-bot-home-banner").is_some());
    assert!(cx.debug_bounds("chat-context-cleared-divider").is_some());

    // `#42129`: typing `/btw` displays the Side chat pill in the composer.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.set_value("/btw quick question", window, cx));
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_some());

    // `#47815`: `/resume <query>` opens immediate session search popover.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.set_value("/resume triage", window, cx));
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-resume-search-popover").is_some());
}

#[gpui::test]
fn wave2b_question_batch_worker_dock_auto_close_and_rate_limit_switch(cx: &mut TestAppContext) {
    let (shell, cx) = open(cx, state_path("wave2b-interactive"));
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let recorded = sent.clone();
    let key = local_key(SESSION);

    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Waiting, 101);
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        s.layout.set_session(pane, SESSION);
        s.layout.set_chat_view(pane, true);
        inject_phase2b_screen(s, pane, "Which runtime?\n❯ 1. Node\n  2. Rust", cx);
        s.chat.send_input = Some(Box::new(move |bytes| {
            recorded.lock().unwrap().push(bytes);
            true
        }));

        // Inject orchestration snapshot with 1 Active + 1 Stopped worker for this chat,
        // and also mark SESSION as a worker dispatch for `#43521` auto-close banner test.
        let now_secs = 1_800_000_000u64;
        let now_ms = now_secs * 1_000;
        s.chat.now_override = Some(now_secs);
        let mut orch = krill_proto::orchestration::OrchestrationStore::default();
        orch.runs.push(krill_proto::orchestration::Run {
            id: "run-1".into(),
            title: "Wave 2B".into(),
            coordinator_session_id: Some(SESSION.0),
            status: krill_proto::orchestration::RunStatus::Active,
            created_at_ms: now_ms - 60_000,
            updated_at_ms: now_ms,
        });
        orch.dispatches.push(krill_proto::orchestration::Dispatch {
            id: "disp-active".into(),
            run_id: "run-1".into(),
            task_id: None,
            worker_name: "researcher".into(),
            agent: "agy".into(),
            session_id: None,
            depth: 1,
            cwd: "/tmp".into(),
            prompt: "Investigate long background task description wrapping cleanly across lines"
                .into(),
            status: krill_proto::orchestration::DispatchStatus::Active,
            summary: None,
            archived_output: None,
            started_at_ms: now_ms - 30_000,
            ended_at_ms: None,
            release_state: krill_proto::orchestration::DispatchReleaseState::Active,
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::Created,
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        });
        orch.dispatches.push(krill_proto::orchestration::Dispatch {
            id: "disp-stopped".into(),
            run_id: "run-1".into(),
            task_id: None,
            worker_name: "linter".into(),
            agent: "codex".into(),
            session_id: Some(902),
            depth: 1,
            cwd: "/tmp".into(),
            prompt: "Run linter".into(),
            status: krill_proto::orchestration::DispatchStatus::Stopped,
            summary: Some("Stopped by user".into()),
            archived_output: None,
            started_at_ms: now_ms - 30_000,
            ended_at_ms: Some(now_ms - 5_000),
            release_state: krill_proto::orchestration::DispatchReleaseState::Active,
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::Created,
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        });
        orch.dispatches.push(krill_proto::orchestration::Dispatch {
            id: "disp-self".into(),
            run_id: "run-parent".into(),
            task_id: None,
            worker_name: "self-worker".into(),
            agent: "agy".into(),
            session_id: Some(SESSION.0),
            depth: 1,
            cwd: "/tmp".into(),
            prompt: "Self temp worker".into(),
            status: krill_proto::orchestration::DispatchStatus::Active,
            summary: None,
            archived_output: None,
            started_at_ms: now_ms - 30_000,
            ended_at_ms: None,
            release_state: krill_proto::orchestration::DispatchReleaseState::Active,
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::Created,
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        });
        s.orch_snapshot = std::sync::Arc::new(orch);

        // Multi-question batch (2 consecutive questions).
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: true,
                reset: true,
                agent: "agy".into(),
                session_id: "s-w2b".into(),
                transcript_path: "/tmp/w2b.jsonl".into(),
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::Question,
                        tool_id: "q-1".into(),
                        title: "Runtime".into(),
                        text: "Which runtime?".into(),
                        options: vec![
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Node".into(),
                                description: String::new(),
                            },
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Rust".into(),
                                description: String::new(),
                            },
                        ],
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Question,
                        tool_id: "q-2".into(),
                        title: "Target".into(),
                        text: "Deploy target?".into(),
                        options: vec![
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Local".into(),
                                description: String::new(),
                            },
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Cloud".into(),
                                description: String::new(),
                            },
                        ],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();

    // `#43521` worker auto-close banner visible and dismisses on Keep open.
    let keep_btn = cx
        .debug_bounds("chat-worker-keep-open")
        .expect("worker auto-close banner visible");
    cx.simulate_click(keep_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-auto-close-banner").is_none());

    // Combined worker dock renders, expands on click, and Clear all hides settled workers.
    let dock_toggle = cx
        .debug_bounds("chat-worker-dock-toggle")
        .expect("worker dock visible");
    cx.simulate_click(dock_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-dock-list").is_some());
    assert!(cx.debug_bounds("chat-worker-dock-row-0").is_some());
    assert!(cx.debug_bounds("chat-worker-dock-row-1").is_some());
    let clear_btn = cx
        .debug_bounds("chat-worker-dock-clear")
        .expect("clear all shown for settled worker");
    cx.simulate_click(clear_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-dock-row-1").is_none());

    // `#46963`/`#47959`/`#42789`: 1-at-a-time question batch + Skip sends answered steps.
    assert!(cx.debug_bounds("chat-question-batch").is_some());
    let opt0 = cx
        .debug_bounds("chat-question-batch-option-0")
        .expect("step 1 option 0");
    cx.simulate_click(opt0.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let skip_btn = cx
        .debug_bounds("chat-question-batch-skip")
        .expect("skip button on step 2");
    cx.simulate_click(skip_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"\r".to_vec()],
        "Skip must submit already-answered step 1 via terminal confirm"
    );

    // `#47079`: rate-limited chat with unknown reset time shows Continue after account switch.
    shell.update(cx, |s, cx| {
        let log = s.chat.logs.entry(key.clone()).or_default();
        log.meta.rate_limited = true;
        log.rate_limit_account_switched = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-rate-limit-banner").is_some());
    assert!(cx.debug_bounds("chat-rate-limit-continue").is_some());
}

#[gpui::test]
fn s2_16_18_19_20_wave2b_permission_host_cards_steer_queue_and_lifecycle(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::agent::Permission;
    use krill_proto::bots::{BotConfig, BotId, BotMcpToolConfig, BotRpcRequest, BotRpcResponse};

    let (shell, cx) = open(cx, state_path("wave2b-swarm-fixes"));
    let remote = HostId::Remote("remote-box".into());
    let bot_id = BotId::new("ops-bot").unwrap();

    // S2-16: set_bot_permission sends UpdateBot to the pane's host (not launch_host) & notifies on error.
    let local_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let remote_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let local_hits_c = local_hits.clone();
    let remote_hits_c = remote_hits.clone();
    let local_rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |_| {
        local_hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(BotRpcResponse::Ok)
    });
    let remote_err_rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| {
        if matches!(req, BotRpcRequest::UpdateBot(_)) {
            remote_hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err("remote permission denied".into());
        }
        Ok(BotRpcResponse::Ok)
    });
    shell.update(cx, |s, cx| {
        s.launch_host = HostId::Local;
        s.bot_rpc_overrides.insert(HostId::Local, local_rpc);
        s.bot_rpc_overrides.insert(remote.clone(), remote_err_rpc);
        s.set_bot_permission(remote.clone(), bot_id.clone(), Permission::Yolo, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        local_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "S2-16: UpdateBot must not be routed to Local launch_host"
    );
    assert_eq!(
        remote_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "S2-16: UpdateBot must be routed to the pane's remote host"
    );
    assert_eq!(
        shell.read_with(cx, |s, _| s.notice.clone()).as_deref(),
        Some("remote permission denied")
    );

    // S2-18: Interactive cards scope resolution by (ChatKey, abs_idx), Connect/ImportPlan do not
    // fake resolution, and ToolAdded Remove calls GetBot + UpdateBot via real RPC.
    let removed_tools = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let removed_tools_c = removed_tools.clone();
    let tool_rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new({
        let bot_id = bot_id.clone();
        move |req| match req {
            BotRpcRequest::GetBot { .. } => {
                let mut cfg = BotConfig::new(bot_id.clone(), "Ops", "agy", 1).unwrap();
                cfg.mcp_tools.push(BotMcpToolConfig {
                    id: "linear_query".into(),
                    name: "linear_query".into(),
                    endpoint_url: None,
                    command: Vec::new(),
                    auth_kind: krill_proto::bots::BotMcpAuthKind::None,
                    header_names: Vec::new(),
                    secret_ref: None,
                    enabled: true,
                });
                Ok(BotRpcResponse::Bot(Box::new(cfg)))
            }
            BotRpcRequest::UpdateBot(params) => {
                if let Some(tools) = &params.mcp_tools {
                    *removed_tools_c.lock().unwrap() = tools.iter().map(|t| t.id.clone()).collect();
                }
                let cfg = BotConfig::new(bot_id.clone(), "Ops", "agy", 2).unwrap();
                Ok(BotRpcResponse::Bot(Box::new(cfg)))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });
    let key = local_key(SESSION);
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_overrides.clear();
        s.bot_rpc_override = Some(tool_rpc);
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        s.layout.set_session(pane, SESSION);
        s.layout.set_chat_view(pane, true);
        let cfg = BotConfig::new(bot_id.clone(), "Ops", "agy", 1).unwrap();
        let summary = krill_proto::bots::BotSessionSummary {
            session_id: SESSION,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 1,
            live: true,
            working: false,
            label: String::new(),
            created_at_ms: 0,
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(
            &[cfg],
            &[],
            &[],
            std::slice::from_ref(&summary),
        )
        .bots
        .remove(0);
        row.sessions = vec![summary];
        s.sidebar_bots = vec![row];
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: true,
                reset: true,
                agent: "agy".into(),
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "[Krill card: connector-offer | same-id | Slack | Connect Slack | Read channels]"
                            .into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "[Krill card: connector-offer | same-id | Slack | Connect Slack 2 | Read channels]"
                            .into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "[Krill card: tool-added | t1 | linear_query | Added to tools]".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();

    // Clicking Connect opens Connectors tab WITHOUT writing a fake Connected resolution.
    let conn_btn = cx
        .debug_bounds("chat-connector-offer-connect")
        .expect("connector offer connect button");
    cx.simulate_click(conn_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(!s.panel_collapsed);
        assert_eq!(
            s.bot_ui.panel.tab,
            crate::shell::bot_panel::BotPanelTab::Connectors
        );
        assert!(
            s.chat.resolved_bot_cards.is_empty(),
            "Connect must not mark card Connected before OAuth finishes"
        );
    });

    // Dismissing card at abs_idx 0 must NOT dismiss card at abs_idx 1 even with identical card_id.
    shell.update(cx, |s, cx| {
        s.chat
            .resolved_bot_cards
            .insert((key.clone(), 0), super::BotCardResolution::Dismissed);
        cx.notify();
    });
    assert!(
        !shell.read_with(cx, |s, _| s
            .chat
            .resolved_bot_cards
            .contains_key(&(key.clone(), 1))),
        "same static card_id at different abs_idx must remain independent"
    );

    // Clicking Remove on ToolAdded invokes GetBot + UpdateBot and only then marks (key, 2) Removed.
    shell.update(cx, |s, cx| {
        s.remove_bot_tool_from_card(key.clone(), 2, bot_id.clone(), "linear_query", cx);
    });
    cx.run_until_parked();
    assert!(removed_tools.lock().unwrap().is_empty());
    assert_eq!(
        shell.read_with(cx, |s, _| s
            .chat
            .resolved_bot_cards
            .get(&(key.clone(), 2))
            .copied()),
        Some(super::BotCardResolution::Removed)
    );

    // S2-19: steer_queued_chat_prompt preserves queued message & attachments when PTY multiline
    // paste blocks (non-bot PTY path), while Bot RPC sessions bypass PTY bracketed-paste gating.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let saved_rpc = s.bot_rpc_override.take();
            let log = s.chat.logs.entry(key.clone()).or_default();
            log.queued_prompts.push_back(super::QueuedChatPrompt {
                id: 77,
                display_text: "line1\nline2".into(),
                submitted_payload: "line1\nline2".into(),
                attachments: vec![super::DraftAttachment {
                    display_name: "spec.txt".into(),
                    path: std::path::PathBuf::from("/tmp/spec.txt"),
                    preview_path: None,
                    byte_len: 12,
                    is_image: false,
                }],
            });
            s.steer_queued_chat_prompt(&key, 77, window, cx);
            assert!(
                s.chat.multiline_blocked.contains(&key),
                "multiline prompt without bracketed paste must trigger paste confirmation"
            );
            let q = s
                .chat
                .logs
                .get(&key)
                .and_then(|l| l.queued_prompts.front())
                .expect("S2-19: queued prompt must NOT be deleted when multiline paste blocks");
            assert_eq!(q.id, 77);
            assert_eq!(q.attachments.len(), 1);
            s.bot_rpc_override = saved_rpc;
        });
    });

    // S2-20: rebind_chat_session migrates all Wave 2B maps & resets rate-limit flags; prune drops closed state.
    let rebind_to = SessionId(555);
    let stale_key = local_key(SessionId(8888));
    cx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.new_tab_after(0);
            let stale_pane = s.layout.focused().unwrap();
            s.layout.close_tab(1);
            s.layout.focus(pane);
            let log = s.chat.logs.entry(key.clone()).or_default();
            log.rate_limited_account = Some("acct-old".into());
            log.rate_limit_account_switched = true;
            s.chat.permission_picker.insert(key.clone());
            s.chat.agy_auth_picker.insert(key.clone());
            s.chat.worker_dock_expanded.insert(key.clone());
            s.chat.worker_keep_open.insert(key.clone());
            s.chat.question_batch_step.insert((key.clone(), 0), 1);
            s.chat.question_batch_answers.insert(
                (key.clone(), 0),
                std::collections::BTreeMap::from([(0, vec![1])]),
            );
            s.chat
                .approval_focus
                .insert((key.clone(), "req:1".into()), cx.focus_handle());
            s.chat
                .approval_auto_focused
                .insert((key.clone(), "req:1".into()));
            s.chat.resume_toast = Some((key.clone(), "ready".into()));
            s.chat.resume_search.insert(key.clone(), "triage".into());
            s.chat
                .side_chat_mode
                .insert(key.clone(), super::side_chat::SideChatPrefix::btw());
            s.chat.editing_queued.insert(key.clone());
            s.chat.queued_focused.insert(key.clone(), 42);
            s.chat.selection_quote = Some(super::selection_quote::ActiveSelectionQuote {
                key: key.clone(),
                text: "quoted".into(),
                _anchor: None,
            });

            s.rebind_chat_session(&HostId::Local, SESSION, rebind_to, &[pane]);
            let new_key = local_key(rebind_to);
            let rebound_log = s.chat.logs.get(&new_key).unwrap();
            assert!(rebound_log.rate_limited_account.is_none());
            assert!(!rebound_log.rate_limit_account_switched);
            assert!(s.chat.permission_picker.contains(&new_key));
            assert!(s.chat.agy_auth_picker.contains(&new_key));
            assert!(s.chat.worker_dock_expanded.contains(&new_key));
            assert!(s.chat.worker_keep_open.contains(&new_key));
            assert_eq!(
                s.chat.side_chat_mode.get(&new_key),
                Some(&super::side_chat::SideChatPrefix::btw())
            );
            assert!(s.chat.editing_queued.contains(&new_key));
            assert_eq!(s.chat.queued_focused.get(&new_key), Some(&42));
            assert_eq!(
                s.chat.selection_quote.as_ref().map(|sq| &sq.key),
                Some(&new_key)
            );
            assert_eq!(
                s.chat.question_batch_step.get(&(new_key.clone(), 0)),
                Some(&1)
            );
            assert!(
                s.chat
                    .question_batch_answers
                    .contains_key(&(new_key.clone(), 0))
            );
            assert!(
                s.chat
                    .approval_focus
                    .contains_key(&(new_key.clone(), "req:1".into()))
            );
            assert!(
                s.chat
                    .approval_auto_focused
                    .contains(&(new_key.clone(), "req:1".into()))
            );
            assert_eq!(s.chat.resume_toast.as_ref().map(|(k, _)| k), Some(&new_key));
            assert_eq!(
                s.chat.resume_search.get(&new_key).map(String::as_str),
                Some("triage")
            );
            assert_eq!(
                s.chat
                    .resolved_bot_cards
                    .get(&(new_key.clone(), 2))
                    .copied(),
                Some(super::BotCardResolution::Removed)
            );

            // Seed stale entries and verify prune_chat_sessions cleans all of them.
            s.chat.pane_widths.insert(stale_pane, px(300.0));
            s.chat.permission_picker.insert(stale_key.clone());
            s.chat.agy_auth_picker.insert(stale_key.clone());
            s.chat.worker_dock_expanded.insert(stale_key.clone());
            s.chat
                .worker_dock_cleared
                .insert((HostId::Local, "gone-dispatch".into()));
            s.chat
                .worker_dock_owner_stopped
                .insert((HostId::Local, "gone-owner-stop".into()));
            s.chat
                .worker_keep_open
                .insert((HostId::Local, SessionId(8888)));
            s.chat
                .worker_banner_kept
                .insert((HostId::Local, "gone-banner".into()));
            s.chat
                .side_chat_mode
                .insert(stale_key.clone(), super::side_chat::SideChatPrefix::btw());
            s.chat.editing_queued.insert(stale_key.clone());
            s.chat.queued_focused.insert(stale_key.clone(), 99);
            s.chat.selection_quote = Some(super::selection_quote::ActiveSelectionQuote {
                key: stale_key.clone(),
                text: "stale".into(),
                _anchor: None,
            });
            s.chat.selection_quote_dismissed = Some("stale".into());
            s.chat.question_batch_step.insert((stale_key.clone(), 0), 1);
            s.chat
                .question_batch_answers
                .insert((stale_key.clone(), 0), std::collections::BTreeMap::new());
            s.chat
                .approval_focus
                .insert((stale_key.clone(), "r".into()), cx.focus_handle());
            s.chat
                .approval_auto_focused
                .insert((stale_key.clone(), "r".into()));
            s.chat.resume_toast = Some((stale_key.clone(), "stale".into()));
            s.chat.resume_search.insert(stale_key.clone(), "old".into());
            s.chat
                .resolved_bot_cards
                .insert((stale_key.clone(), 0), super::BotCardResolution::Dismissed);

            s.prune_chat_sessions();
            assert!(!s.chat.pane_widths.contains_key(&stale_pane));
            assert!(!s.chat.permission_picker.contains(&stale_key));
            assert!(!s.chat.agy_auth_picker.contains(&stale_key));
            assert!(!s.chat.worker_dock_expanded.contains(&stale_key));
            assert!(
                !s.chat
                    .worker_dock_cleared
                    .contains(&(HostId::Local, "gone-dispatch".into()))
            );
            assert!(
                !s.chat
                    .worker_dock_owner_stopped
                    .contains(&(HostId::Local, "gone-owner-stop".into()))
            );
            assert!(
                !s.chat
                    .worker_keep_open
                    .contains(&(HostId::Local, SessionId(8888)))
            );
            assert!(
                !s.chat
                    .worker_banner_kept
                    .contains(&(HostId::Local, "gone-banner".into()))
            );
            assert!(!s.chat.side_chat_mode.contains_key(&stale_key));
            assert!(!s.chat.editing_queued.contains(&stale_key));
            assert!(!s.chat.queued_focused.contains_key(&stale_key));
            assert!(s.chat.selection_quote.is_none());
            assert!(s.chat.selection_quote_dismissed.is_none());
            assert!(
                !s.chat
                    .question_batch_step
                    .contains_key(&(stale_key.clone(), 0))
            );
            assert!(
                !s.chat
                    .question_batch_answers
                    .contains_key(&(stale_key.clone(), 0))
            );
            assert!(
                !s.chat
                    .approval_focus
                    .contains_key(&(stale_key.clone(), "r".into()))
            );
            assert!(
                !s.chat
                    .approval_auto_focused
                    .contains(&(stale_key.clone(), "r".into()))
            );
            assert!(s.chat.resume_toast.is_none());
            assert!(!s.chat.resume_search.contains_key(&stale_key));
            assert!(
                !s.chat
                    .resolved_bot_cards
                    .contains_key(&(stale_key.clone(), 0))
            );
        });
    });
}

#[gpui::test]
fn s2_17_question_batch_cleans_empty_multi_submits_all_steps_and_guards_stale(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = open(cx, state_path("wave2b-qbatch-s2-17"));
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let recorded = sent.clone();
    let key = local_key(SESSION);

    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Waiting, 102);
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        s.layout.set_session(pane, SESSION);
        s.layout.set_chat_view(pane, true);
        inject_phase2b_screen(s, pane, "Features?\n❯ [ ] Lint\n  [ ] Test", cx);
        s.chat.send_input = Some(Box::new(move |bytes| {
            recorded.lock().unwrap().push(bytes);
            true
        }));
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                bound: true,
                reset: true,
                agent: "agy".into(),
                session_id: "s-q17".into(),
                transcript_path: "/tmp/q17.jsonl".into(),
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::Question,
                        tool_id: "q-1".into(),
                        title: "Features".into(),
                        text: "Features?".into(),
                        multi_select: true,
                        options: vec![
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Lint".into(),
                                description: String::new(),
                            },
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Test".into(),
                                description: String::new(),
                            },
                        ],
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Question,
                        tool_id: "q-2".into(),
                        title: "Target".into(),
                        text: "Deploy target?".into(),
                        options: vec![
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Local".into(),
                                description: String::new(),
                            },
                            krill_proto::agent_history::ChatQuestionOption {
                                label: "Cloud".into(),
                                description: String::new(),
                            },
                        ],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();

    // Toggling a multi-select option on then off must remove the empty entry cleanly.
    let opt0 = cx
        .debug_bounds("chat-question-batch-option-0")
        .expect("step 1 multi option 0");
    cx.simulate_click(opt0.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s
            .chat
            .question_batch_answers
            .get(&(key.clone(), 0))
            .and_then(|m| m.get(&0))
            .cloned()),
        Some(vec![0])
    );
    cx.simulate_click(opt0.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| !s
            .chat
            .question_batch_answers
            .contains_key(&(key.clone(), 0))),
        "unchecking last multi-select option must clean up empty vector"
    );

    // Select step 1 option 0, advance to step 2, select option 1, and submit batch ->
    // step 1 sends first, then after screen transitions to step 2, step 2 sends as well.
    cx.simulate_click(opt0.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let next_btn = cx
        .debug_bounds("chat-question-batch-confirm")
        .expect("next button");
    cx.simulate_click(next_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let step2_opt1 = cx
        .debug_bounds("chat-question-batch-option-1")
        .expect("step 2 option 1");
    cx.simulate_click(step2_opt1.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let submit_btn = cx
        .debug_bounds("chat-question-batch-confirm")
        .expect("submit button on step 2");
    cx.simulate_click(submit_btn.center(), gpui::Modifiers::default());
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(120));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b" ".to_vec(), b"\r".to_vec()],
        "step 1 must be submitted first while step 1 prompt is on screen"
    );
    // Advance TUI screen to step 2; batch task must deliver step 2's answer too.
    shell.update(cx, |s, cx| {
        inject_phase2b_screen(s, pane, "Deploy target?\n❯ 1. Local\n  2. Cloud", cx);
        cx.notify();
    });
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            b" ".to_vec(),
            b"\r".to_vec(),
            b"\x1b[B".to_vec(),
            b"\r".to_vec(),
        ],
        "S2-17: batch submission must sequentially deliver step 2 after screen advances"
    );

    // Non-current (historical) batch must ignore option clicks.
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Done, 103);
    shell.update(cx, |s, cx| {
        s.chat.question_batch_answers.clear();
        s.chat.question_batch_step.clear();
        cx.notify();
    });
    cx.run_until_parked();
    let stale_opt = cx
        .debug_bounds("chat-question-batch-option-0")
        .expect("historical option renders");
    cx.simulate_click(stale_opt.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| s.chat.question_batch_answers.is_empty()),
        "S2-17: non-current question batch must not accept option clicks"
    );
}

#[gpui::test]
fn chat_worker_dock_renders_above_composer_counts_active_only_and_clears_failures(
    cx: &mut TestAppContext,
) {
    use krill_proto::control::AgentState;
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
        Run, RunStatus,
    };

    struct MultiSessionSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for MultiSessionSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(cx, "chat-worker-dock-ui", vec![]);
    let now_secs = 1_800_000_000u64;
    let now_ms = now_secs * 1000;
    let worker_working = SessionId(901);
    let worker_waiting = SessionId(902);
    let worker_exited = SessionId(903);

    shell.update(cx, |s, cx| {
        s.chat.now_override = Some(now_secs);
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        let snap = krill_app_core::sidebar::Snapshot {
            sessions: vec![
                krill_app_core::sidebar::Session {
                    id: SESSION,
                    status: krill_proto::control::AgentStatus {
                        state: AgentState::Done,
                        agent: "claude".into(),
                        since_unix_ns: now_secs * 1_000_000_000,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                },
                krill_app_core::sidebar::Session {
                    id: worker_working,
                    status: krill_proto::control::AgentStatus {
                        state: AgentState::Working,
                        agent: "claude".into(),
                        since_unix_ns: now_secs * 1_000_000_000,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                },
                krill_app_core::sidebar::Session {
                    id: worker_waiting,
                    status: krill_proto::control::AgentStatus {
                        state: AgentState::Waiting,
                        agent: "codex".into(),
                        since_unix_ns: now_secs * 1_000_000_000,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                },
                krill_app_core::sidebar::Session {
                    id: worker_exited,
                    status: krill_proto::control::AgentStatus {
                        state: AgentState::Exited,
                        agent: "claude".into(),
                        since_unix_ns: now_secs * 1_000_000_000,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                },
            ],
            trees: std::collections::BTreeMap::new(),
        };
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(MultiSessionSource(snap)), cx);
        });
        let mk = |id: &str, name: &str, sid: Option<u64>, status: DispatchStatus| Dispatch {
            id: id.into(),
            run_id: "run-dock".into(),
            task_id: None,
            worker_name: name.into(),
            agent: "claude".into(),
            session_id: sid,
            depth: 1,
            cwd: "/tmp/repo".into(),
            prompt: "task".into(),
            status,
            summary: None,
            archived_output: None,
            started_at_ms: now_ms - 60_000,
            ended_at_ms: (status != DispatchStatus::Active).then_some(now_ms - 5_000),
            release_state: DispatchReleaseState::Active,
            session_origin: DispatchSessionOrigin::Created,
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        };
        s.orch_snapshot = Arc::new(OrchestrationStore {
            runs: vec![Run {
                id: "run-dock".into(),
                title: "Dock".into(),
                coordinator_session_id: Some(SESSION.0),
                status: RunStatus::Active,
                created_at_ms: now_ms - 120_000,
                updated_at_ms: now_ms,
            }],
            dispatches: vec![
                mk(
                    "d-w1",
                    "worker-1",
                    Some(worker_working.0),
                    DispatchStatus::Active,
                ),
                mk(
                    "d-w2",
                    "worker-2",
                    Some(worker_waiting.0),
                    DispatchStatus::Active,
                ),
                mk(
                    "d-ex",
                    "worker-cut",
                    Some(worker_exited.0),
                    DispatchStatus::Active,
                ),
                mk("d-f1", "worker-f1", None, DispatchStatus::Failed),
                mk("d-f2", "worker-f2", None, DispatchStatus::Failed),
            ],
            ..OrchestrationStore::default()
        });
        cx.notify();
    });
    cx.run_until_parked();

    let dock = cx
        .debug_bounds("chat-worker-dock")
        .expect("worker dock renders above composer");
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    assert!(
        dock.bottom() <= composer.top(),
        "worker dock {dock:?} must sit above composer {composer:?}"
    );
    assert!(cx.debug_bounds("chat-worker-dock-list").is_none());

    // Active-only count is 1 (only worker-1 is actively Working).
    shell.read_with(cx, |s, cx| {
        let snap = s.worker_dock_snapshot(&local_key(SESSION), cx);
        assert_eq!(snap.active_count, 1);
        assert_eq!(snap.needs_you_count, 1);
        assert_eq!(snap.failed_count, 3);
    });

    // Expand dock and verify rows, per-row Clear, and Clear all.
    let toggle = cx.debug_bounds("chat-worker-dock-toggle").unwrap();
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-dock-list").is_some());
    assert!(cx.debug_bounds("chat-worker-dock-clear").is_some());
    assert!(cx.debug_bounds("chat-worker-dock-row-d-w1").is_some());
    assert!(cx.debug_bounds("chat-worker-dock-row-d-ex").is_some());

    let clear_f1 = cx.debug_bounds("chat-worker-dock-clear-d-f1").unwrap();
    cx.simulate_click(clear_f1.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-dock-row-d-f1").is_none());
    assert!(cx.debug_bounds("chat-worker-dock-row-d-f2").is_some());

    let clear_all = cx.debug_bounds("chat-worker-dock-clear").unwrap();
    cx.simulate_click(clear_all.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-dock-row-d-f2").is_none());
    assert!(cx.debug_bounds("chat-worker-dock-row-d-ex").is_none());
    assert!(cx.debug_bounds("chat-worker-dock-clear").is_none());
    assert!(cx.debug_bounds("chat-worker-dock-row-d-w1").is_some());

    // Clicking a bot-spawned worker opens it and defaults to Chat view.
    let row_w1 = cx.debug_bounds("chat-worker-dock-row-d-w1").unwrap();
    cx.simulate_click(row_w1.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        assert_eq!(s.layout.session(pane), Some(worker_working));
        assert_eq!(s.layout.chat_view(pane), None);
        assert!(
            s.is_pane_chat_view(pane, cx),
            "bot-spawned worker defaults to Chat view"
        );
    });

    // Explicitly switching to Terminal overrides the bot-spawned worker Chat default.
    let term_btn = cx.debug_bounds("chat-switch-terminal").unwrap();
    cx.simulate_click(term_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        assert_eq!(s.layout.chat_view(pane), Some(false));
        assert!(!s.is_pane_chat_view(pane, cx));
    });
}

#[gpui::test]
fn temporary_chat_worker_banner_renders_countdown_and_keep_open_removes_it(
    cx: &mut TestAppContext,
) {
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
        Run, RunStatus,
    };

    let (shell, cx) = fixture(cx, "chat-temp-worker-banner-ui", vec![]);
    let now_secs = 1_800_000_000u64;
    let now_ms = now_secs * 1000;
    let make_store = |status: DispatchStatus, ended_at_ms: Option<u64>| {
        Arc::new(OrchestrationStore {
            runs: vec![Run {
                id: "run-temp".into(),
                title: "Temp".into(),
                coordinator_session_id: Some(500),
                status: RunStatus::Active,
                created_at_ms: now_ms - 60_000,
                updated_at_ms: now_ms,
            }],
            dispatches: vec![Dispatch {
                id: "disp-temp".into(),
                run_id: "run-temp".into(),
                task_id: None,
                worker_name: "worker-alpha".into(),
                agent: "claude".into(),
                session_id: Some(SESSION.0),
                depth: 1,
                cwd: "/tmp/repo".into(),
                prompt: "work".into(),
                status,
                summary: None,
                archived_output: None,
                started_at_ms: now_ms - 60_000,
                ended_at_ms,
                release_state: DispatchReleaseState::Active,
                session_origin: DispatchSessionOrigin::Created,
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            }],
            ..OrchestrationStore::default()
        })
    };

    // Active temporary worker renders banner above feed.
    shell.update(cx, |s, cx| {
        s.chat.now_override = Some(now_secs);
        s.orch_snapshot = make_store(DispatchStatus::Active, None);
        cx.notify();
    });
    cx.run_until_parked();
    let banner = cx
        .debug_bounds("chat-worker-auto-close-banner")
        .expect("running temp worker banner visible");
    let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
    assert!(banner.bottom() <= feed.top());
    assert!(cx.debug_bounds("chat-worker-keep-open").is_some());

    // Settled worker shows live 2-minute countdown banner.
    shell.update(cx, |s, cx| {
        s.orch_snapshot = make_store(DispatchStatus::Succeeded, Some(now_ms - 30_000));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-auto-close-banner").is_some());
    shell.read_with(cx, |s, _| {
        let kept: std::collections::BTreeSet<String> = s
            .chat
            .worker_banner_kept
            .iter()
            .filter(|(h, _)| h == &krill_app_core::hosts::HostId::Local)
            .map(|(_, id)| id.clone())
            .collect();
        let state = worker_dock::temporary_worker_banner_for_session(
            &s.orch_snapshot,
            SESSION,
            &kept,
            s.chat_now_epoch_ms(),
        )
        .unwrap();
        assert_eq!(
            state.phase,
            worker_dock::TemporaryWorkerPhase::Settled {
                remaining_ms: 90_000
            }
        );
    });

    // Clicking `Keep open` hides the banner immediately and retains the dispatch.
    let keep = cx.debug_bounds("chat-worker-keep-open").unwrap();
    cx.simulate_click(keep.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-worker-auto-close-banner").is_none());
    shell.read_with(cx, |s, _| {
        assert!(s.chat.worker_keep_open.contains(&local_key(SESSION)));
        assert!(
            s.chat
                .worker_banner_kept
                .contains(&(krill_app_core::hosts::HostId::Local, "disp-temp".into()))
        );
        assert_eq!(
            s.orch_snapshot.dispatches[0].release_state,
            DispatchReleaseState::Retained
        );
    });
}

#[gpui::test]
fn side_chat_pill_activates_dismisses_and_preserves_command_on_submit(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-side-pill-ui", vec![]);
    let key = local_key(SESSION);
    let sent: SentBytes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sent_clone = sent.clone();

    let input = cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                sent_clone.lock().unwrap().push(bytes);
                true
            }));
            s.ensure_chat_input(key.clone(), window, cx)
        })
    });
    cx.run_until_parked();

    // Typing `/btw ` via text input activates the muted Side chat pill and empties input.
    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            gpui::EntityInputHandler::replace_text_in_range(state, None, "/btw ", window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_some());
    assert_eq!(input.read_with(cx, |s, _| s.value().to_string()), "");

    // Pressing Backspace at offset 0 turns the pill back into `/btw`.
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_none());
    assert_eq!(input.read_with(cx, |s, _| s.value().to_string()), "/btw");

    // Typing `/side keep this` activates the pill; clicking it dismisses back to normal draft.
    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            gpui::EntityInputHandler::replace_text_in_range(
                state,
                None,
                "/side keep this",
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_some());
    assert_eq!(
        input.read_with(cx, |s, _| s.value().to_string()),
        "keep this"
    );
    let pill = cx.debug_bounds("chat-side-chat-pill").unwrap();
    cx.simulate_click(pill.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_none());
    assert_eq!(
        input.read_with(cx, |s, _| s.value().to_string()),
        "keep this"
    );

    // Submitting with active `/btw ` pill preserves `/btw <question>` in the wire payload.
    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            gpui::EntityInputHandler::replace_text_in_range(
                state,
                None,
                "/btw what does the fork keep?",
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_some());
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-side-chat-pill").is_none());
    let payload = sent
        .lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect::<String>();
    assert!(
        payload.contains("/btw what does the fork keep?"),
        "expected /btw prefix preserved in sent payload, got {payload:?}"
    );
}

#[gpui::test]
fn queued_messages_keep_steer_visible_and_support_edit_delete_and_steer(cx: &mut TestAppContext) {
    use krill_proto::control::AgentState;

    let (shell, cx) = fixture(cx, "chat-queued-actions-ui", vec![]);
    let key = local_key(SESSION);
    let sent: SentBytes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sent_clone = sent.clone();

    let input = cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                sent_clone.lock().unwrap().push(bytes);
                true
            }));
            s.ensure_chat_input(key.clone(), window, cx)
        })
    });
    set_phase2b_session_state(&shell, cx, AgentState::Working, 100);

    // Queue two editable prompts + one attachment-only prompt while Working.
    for text in ["first queued task", "second queued task"] {
        cx.update(|window, cx| {
            input.update(cx, |state, cx| state.set_value(text, window, cx));
            shell.update(cx, |s, cx| s.submit_chat_prompt(&key, window, cx));
        });
        cx.run_until_parked();
    }
    shell.update(cx, |s, cx| {
        s.chat
            .logs
            .entry(key.clone())
            .or_default()
            .queued_prompts
            .push_back(QueuedChatPrompt {
                id: 9999,
                display_text: String::new(),
                submitted_payload: "/tmp/only.png".into(),
                attachments: vec![DraftAttachment {
                    path: std::path::PathBuf::from("/tmp/only.png"),
                    preview_path: None,
                    display_name: "only.png".into(),
                    byte_len: 12,
                    is_image: true,
                }],
            });
        s.chat.pending_revision = s.chat.pending_revision.wrapping_add(1);
        cx.notify();
    });
    cx.run_until_parked();

    let (id1, id2, id3) = shell.read_with(cx, |s, _| {
        let q = &s.chat.logs[&key].queued_prompts;
        assert_eq!(q.len(), 3);
        (q[0].id, q[1].id, q[2].id)
    });

    // Steer is visible on queued rows at rest; focusing row 2 does not shift Steer bounds.
    let steer_before = cx
        .debug_bounds("chat-queued-steer")
        .expect("Steer visible at rest");
    shell.update(cx, |s, cx| s.focus_queued_chat_prompt(&key, id2, cx));
    cx.run_until_parked();
    let steer_after = cx.debug_bounds("chat-queued-steer").unwrap();
    assert_eq!(
        steer_before, steer_after,
        "revealing Edit/Delete on focus must not shift Steer"
    );

    // Edit loads the second queued prompt back into the composer and removes it from the queue.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.edit_queued_chat_prompt(&key, id2, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        input.read_with(cx, |s, _| s.value().to_string()),
        "second queued task"
    );
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.logs[&key].queued_prompts.len(), 2);
        assert_eq!(s.chat.logs[&key].queued_prompts[0].id, id1);
        assert_eq!(s.chat.logs[&key].queued_prompts[1].id, id3);
    });

    // Attachment-only queued prompt cannot be edited into text, and Delete removes it cleanly.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.edit_queued_chat_prompt(&key, id3, window, cx));
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.logs[&key].queued_prompts.len(), 2);
    });
    shell.update(cx, |s, cx| s.remove_queued_chat_prompt(&key, id3, cx));
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.logs[&key].queued_prompts.len(), 1);
    });

    // Steer on the remaining queued row sends it immediately and clears the queue.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.steer_queued_chat_prompt(&key, id1, window, cx);
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(s.chat.logs[&key].queued_prompts.is_empty());
    });
    let all_sent: String = sent
        .lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect();
    assert!(
        all_sent.contains("first queued task"),
        "expected steered queued prompt in sent bytes, got {all_sent:?}"
    );
}

#[gpui::test]
fn cross_message_image_lightbox_steps_across_messages_with_counter(cx: &mut TestAppContext) {
    let dir = state_path("chat-cross-msg-lightbox");
    std::fs::create_dir_all(&dir).unwrap();
    let png_a = dir.join("a.png");
    let png_b = dir.join("b.png");
    let png_c = dir.join("c.png");
    for (p, color) in [
        (&png_a, [20, 40, 60, 255]),
        (&png_b, [60, 80, 100, 255]),
        (&png_c, [100, 120, 140, 255]),
    ] {
        image::RgbaImage::from_pixel(16, 16, image::Rgba(color))
            .save(p)
            .unwrap();
    }

    let (shell, cx) = fixture(
        cx,
        "chat-cross-msg-lightbox-ui",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "[Image #1] [Image #2] first".into(),
                file_path: format!("{}\n{}", png_a.display(), png_b.display()),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Looks good.".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::User,
                text: "[Image #1] second".into(),
                file_path: png_c.display().to_string(),
                ..Default::default()
            },
        ],
    );

    // Click image 0 in message 0 (first image overall) -> captures all 3 images across messages.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let base = s.chat.logs[&local_key(SESSION)].base_index;
            s.open_chat_message_image_viewer(
                &local_key(SESSION),
                base,
                0,
                vec![png_a.clone(), png_b.clone()],
                vec![1, 2],
                0,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-image-viewer").is_some());
    assert!(cx.debug_bounds("chat-image-viewer-counter").is_some());
    shell.read_with(cx, |s, _| {
        let v = s.chat.images.viewer.as_ref().unwrap();
        assert_eq!(v.paths, vec![png_a.clone(), png_b.clone(), png_c.clone()]);
        assert_eq!(v.index, 0);
    });

    // Step across message boundary via Right arrow and Next button; bounds clamp cleanly.
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.images.viewer.as_ref().unwrap().index, 1);
    });
    let next = cx.debug_bounds("chat-image-viewer-next").unwrap();
    cx.simulate_click(next.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.images.viewer.as_ref().unwrap().index, 2);
    });
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.chat.images.viewer.as_ref().unwrap().index,
            2,
            "clamped at last image"
        );
    });
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.images.viewer.as_ref().unwrap().index, 1);
    });
    let prev = cx.debug_bounds("chat-image-viewer-previous").unwrap();
    cx.simulate_click(prev.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.images.viewer.as_ref().unwrap().index, 0);
    });
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.chat.images.viewer.as_ref().unwrap().index,
            0,
            "clamped at first image"
        );
    });
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn selection_quote_floating_add_to_chat_appends_after_existing_draft(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-selection-add-to-chat-ui",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "First reply line\nSecond reply line".into(),
            ..Default::default()
        }],
    );
    let key = local_key(SESSION);

    // Pre-fill composer draft and move focus out of composer so reply selection is active.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("Existing note", window, cx);
            });
            window.focus(&s.focus, cx);
            s.chat.selection_quote = Some(selection_quote::ActiveSelectionQuote {
                key: key.clone(),
                text: "First reply line\nSecond reply line".into(),
                _anchor: None,
            });
            cx.notify();
        });
    });
    cx.run_until_parked();

    let add_btn = cx
        .debug_bounds("chat-selection-add-to-chat")
        .expect("floating Add to chat button visible on selection");
    cx.simulate_click(add_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-selection-add-to-chat").is_none());
    shell.read_with(cx, |s, cx| {
        let val = s.chat.inputs[&key].0.read(cx).value().to_string();
        assert_eq!(
            val,
            "Existing note\n\n> First reply line\n> Second reply line\n\n"
        );
    });

    // Dismissing selection quote clears the floating button without modifying the draft.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            window.focus(&s.focus, cx);
            s.chat.selection_quote = Some(selection_quote::ActiveSelectionQuote {
                key: key.clone(),
                text: "Dismiss me".into(),
                _anchor: None,
            });
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-selection-add-to-chat").is_some());
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            assert!(s.dismiss_chat_selection_quote(&key, window, cx));
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-selection-add-to-chat").is_none());
    shell.read_with(cx, |s, cx| {
        let val = s.chat.inputs[&key].0.read(cx).value().to_string();
        assert_eq!(
            val,
            "Existing note\n\n> First reply line\n> Second reply line\n\n"
        );
    });
}

#[gpui::test]
fn sync_chat_image_tokens_retries_after_ime_and_avoids_duplicate_pill_on_reattach(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(cx, "chat-ub06-image-tokens", vec![]);
    let key = local_key(SESSION);
    let img_path = std::path::PathBuf::from("/tmp/krill-ub06-shot.png");
    let make_att = || DraftAttachment {
        path: img_path.clone(),
        preview_path: None,
        display_name: "krill-ub06-shot.png".into(),
        byte_len: 128,
        is_image: true,
    };

    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            // Enter active IME composition (Korean syllable preedit).
            input.update(cx, |state, cx| {
                gpui::EntityInputHandler::replace_and_mark_text_in_range(
                    state, None, "한", None, window, cx,
                );
            });
            shell.stage_chat_attachments(&key, vec![make_att()], cx);
            shell.sync_chat_image_tokens(&key, &input, window, cx);
            assert!(
                input.read(cx).tokens().is_empty(),
                "token insert must fail cleanly while IME composition is active"
            );
            assert!(
                shell
                    .chat
                    .image_tokens
                    .get(&key)
                    .is_none_or(|placed| !placed.contains(&img_path)),
                "failed IME insert must not mark image as placed"
            );

            // End IME composition; next sync retries and places the pill once.
            input.update(cx, |state, cx| {
                gpui::EntityInputHandler::unmark_text(state, window, cx);
            });
            shell.sync_chat_image_tokens(&key, &input, window, cx);
            assert_eq!(input.read(cx).tokens().len(), 1);
            assert!(shell.chat.image_tokens[&key].contains(&img_path));

            // Remove attachment (leaving stale token in TextareaState), then re-attach same path.
            shell.remove_chat_attachment(&key, 0, cx);
            shell.sync_chat_image_tokens(&key, &input, window, cx);
            shell.stage_chat_attachments(&key, vec![make_att()], cx);
            shell.sync_chat_image_tokens(&key, &input, window, cx);
            input
        })
    });

    shell.read_with(cx, |shell, app_cx| {
        let state = input.read(app_cx);
        assert_eq!(
            state.tokens().len(),
            1,
            "re-attaching a removed image must update the existing token instead of duplicating pills"
        );
        let atts = &shell.chat.draft_attachments[&key];
        let payload =
            build_chat_payload_with_tokens(state.value().as_ref(), state.tokens(), atts).unwrap();
        assert_eq!(
            payload.matches("/tmp/krill-ub06-shot.png").count(),
            1,
            "re-attached image must expand once in submitted payload, got {payload:?}"
        );
    });
}

#[gpui::test]
fn last_feed_row_stays_live_when_pending_prompt_is_queued(cx: &mut TestAppContext) {
    struct StateSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StateSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(
        cx,
        "chat-ub07-last-row-pending",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Streaming answer...".into(),
            ..Default::default()
        }],
    );
    let key = local_key(SESSION);
    let snap = krill_app_core::sidebar::Snapshot {
        sessions: vec![krill_app_core::sidebar::Session {
            id: SESSION,
            status: krill_proto::control::AgentStatus {
                state: krill_proto::control::AgentState::Working,
                agent: "claude".into(),
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: std::collections::BTreeMap::new(),
    };
    shell.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sb, cx| {
            sb.connect_source(std::sync::Arc::new(StateSource(snap)), cx);
        });
        shell
            .chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id: 1,
                origin_item: 1,
                submitted_payload: "queued follow-up".into(),
                display_text: "queued follow-up".into(),
                attachments: Vec::new(),
                status: PendingStatus::Queued,
                submitted_at_ms: 0,
            });
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-scroll-top").is_none(),
        "streaming last assistant row must remain is_last_row (footer suppressed) even with queued pending prompt"
    );
}

#[gpui::test]
fn cross_host_paused_resume_and_split_item_note_focus_behave_cleanly(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{
        BotItem, BotItemActor, BotItemEvent, BotItemEventKind, BotItemStatus, BotRpcRequest,
        BotRpcResponse,
    };

    let (shell, cx) = fixture(
        cx,
        "chat-ub09-cross-host-and-split-focus",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "Track release".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Added item.".into(),
                ..Default::default()
            },
        ],
    );
    cx.simulate_resize(size(px(1200.), px(800.)));

    // Part 1: cross-host paused resume sends RPC to remote host and updates cached_bots.
    let remote = HostId::Remote("iroh:studio".into());
    let local_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let remote_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let local_hits_ref = std::sync::Arc::clone(&local_hits);
    let remote_hits_ref = std::sync::Arc::clone(&remote_hits);
    let remote_key = (remote.clone(), SessionId(888));
    let mut paused_remote_bot = bot_for(SessionId(888), true);
    paused_remote_bot.host = remote.clone();
    let bot_id = paused_remote_bot.id.clone();

    let item = BotItem {
        uid: "item-split-1".into(),
        number: 1,
        owner_bot_id: bot_id.clone(),
        title: "Ship release".into(),
        description: None,
        done_means: None,
        status: BotItemStatus::NeedsYou,
        close_note: None,
        links: Vec::new(),
        events: vec![BotItemEvent {
            id: 1,
            item_uid: "item-split-1".into(),
            actor: BotItemActor::Bot {
                bot_id: bot_id.clone(),
                session_id: Some(SESSION),
            },
            kind: BotItemEventKind::Made,
            text: "Made".into(),
            decisions: Vec::new(),
            created_at_ms: 1_700_000_000_500,
        }],
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_000_500,
        created_at_ms: 1_700_000_000_500,
        updated_at_ms: 1_700_000_000_500,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let items_for_rpc = vec![item];

    let (bot_pane, other_pane) = shell.update(cx, |shell, cx| {
        let bot_pane = shell.layout.focused().unwrap();
        shell.bot_rpc_override = Some(std::sync::Arc::new(move |req| match req {
            BotRpcRequest::UpdateBot(_) => {
                local_hits_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(items_for_rpc.clone())),
            _ => Ok(BotRpcResponse::Ok),
        }));
        shell.bot_rpc_overrides.insert(
            remote.clone(),
            std::sync::Arc::new(move |req| {
                if let BotRpcRequest::UpdateBot(params) = req
                    && params.paused == Some(false)
                {
                    remote_hits_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                Ok(BotRpcResponse::Ok)
            }),
        );
        shell
            .chat
            .cached_bots
            .insert(remote_key.clone(), paused_remote_bot);
        shell.set_bot_paused_on(&remote, bot_id.clone(), false, cx);

        // Part 2: split view where bot pane is unfocused and right panel is collapsed.
        shell.sidebar_bots = vec![bot_for(SESSION, false)];
        shell.panel_collapsed = true;
        shell.layout.split(krill_app_core::layout::Axis::Horizontal);
        let other_pane = shell.layout.focused().unwrap();
        shell.layout.set_session(other_pane, SessionId(772));
        shell.layout.set_chat_view(other_pane, false);
        cx.notify();
        (bot_pane, other_pane)
    });
    cx.run_until_parked();

    assert_eq!(
        remote_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "resume on remote bot chat must target remote host RPC"
    );
    assert_eq!(
        local_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "resume on remote bot chat must not target local host RPC"
    );
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.cached_bots[&remote_key].paused);
        assert_eq!(s.layout.focused(), Some(other_pane));
    });

    let chip = cx
        .debug_bounds("chat-item-note-chip")
        .expect("item note chip in unfocused split bot pane");
    cx.simulate_click(chip.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.layout.focused(),
            Some(bot_pane),
            "clicking ItemNote chip in split view must focus its bot pane"
        );
        assert!(!s.panel_collapsed);
    });
}

#[gpui::test]
fn chat_find_recomputes_on_turn_fold_toggle_turn_and_item_notes_and_draft_applies_collapsed(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(
        cx,
        "chat-ub37-ub42-find-and-draft",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "Run check".into(),
                at: "2026-11-22T01:00:00Z".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolCall,
                title: "bash".into(),
                text: "needle-tool-cmd".into(),
                at: "2026-11-22T01:00:05Z".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "All green.".into(),
                at: "2026-11-22T01:00:16Z".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);
    let b = bot_for(SESSION, false);
    let bot_id = b.id.clone();

    // UB-42: pending draft inserts into composer even while right panel is collapsed.
    shell.update(cx, |shell, cx| {
        shell.panel_collapsed = true;
        shell.sidebar_bots = vec![b];
        shell.bot_ui.panel.pending_draft = Some((
            krill_app_core::hosts::HostId::Local,
            bot_id,
            "Draft while collapsed".into(),
        ));
        cx.notify();
    });
    cx.run_until_parked();
    shell.read_with(cx, |shell, app_cx| {
        assert!(shell.bot_ui.panel.pending_draft.is_none());
        assert_eq!(
            shell.chat.inputs[&key].0.read(app_cx).value().as_ref(),
            "Draft while collapsed"
        );
    });

    // UB-37: open chat find searching for the folded tool call; expanding the turn updates matches.
    cx.simulate_resize(size(px(1200.), px(800.)));
    let find_input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.toggle_chat_find(window, cx);
            shell.chat.finds[&key].input.clone()
        })
    });
    cx.update(|window, cx| {
        find_input.update(cx, |s, cx| s.insert("needle-tool-cmd", window, cx));
    });
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.chat.finds[&key].query, "needle-tool-cmd");
        assert!(
            shell.chat.finds[&key].matches.is_empty(),
            "folded turn hides tool call from display_feed"
        );
    });

    let bar = cx
        .debug_bounds("chat-turn-bar-0")
        .expect("collapsed bot turn bar");
    // Click the left side of the turn bar (clear of the top-right floating Find bar).
    cx.simulate_click(
        gpui::point(bar.origin.x + px(24.), bar.center().y),
        gpui::Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-work-run-toggle").is_some(),
        "clicking collapsed bot turn bar must expand the folded work run"
    );
    shell.read_with(cx, |shell, _| {
        assert_eq!(
            shell.chat.finds[&key].matches.len(),
            1,
            "toggling turn expansion must recompute chat find matches"
        );
    });
}

#[cfg(unix)]
#[gpui::test]
fn remote_chat_image_stages_via_remote_fs_and_recovers_after_transient_error(
    cx: &mut TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!(
        "krill-remote-chat-img-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let staged_png = dir.join("staged-preview.png");
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([0x22, 0x88, 0xee, 0xff]));
    image::DynamicImage::ImageRgba8(img)
        .save_with_format(&staged_png, image::ImageFormat::Png)
        .unwrap();

    let remote_host = krill_app_core::hosts::HostId::Remote("macmini-peer".into());
    let remote_path = std::path::PathBuf::from("/remote/tmp/krill-paste/clipboard-test.png");
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts_ref = Arc::clone(&attempts);
    let staged_ref = staged_png.clone();

    let (shell, cx) = open(cx, state_path("chat-remote-image-stage"));
    shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        shell.layout.set_host(pane, remote_host.clone());
        shell.layout.set_session(pane, SESSION);
        shell.host_targets.insert(
            remote_host.clone(),
            krill_app_core::hosts::HostTarget::local(krill_proto::daemon::Paths {
                socket: "/unused/remote.sock".into(),
                holder: "/unused/holder".into(),
                krilld: "/unused/krilld".into(),
            }),
        );
        shell.chat.images.remote_fetcher = Some(Arc::new(move |_target, host, path| {
            assert_eq!(
                *host,
                krill_app_core::hosts::HostId::Remote("macmini-peer".into())
            );
            assert_eq!(
                path,
                std::path::Path::new("/remote/tmp/krill-paste/clipboard-test.png")
            );
            let n = attempts_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 0 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "transient tunnel reset",
                ))
            } else {
                Ok(staged_ref.clone())
            }
        }));
        shell.apply_chat_poll_for_host(
            SESSION,
            remote_host.clone(),
            snapshot(vec![ChatItem {
                kind: ChatItemKind::User,
                text: "[Image #1] pi does not respond".into(),
                file_path: remote_path.to_string_lossy().into_owned(),
                ..Default::default()
            }]),
            None,
        );
        shell.toggle_chat_view(cx);
        cx.notify();
    });
    cx.run_until_parked();

    // First attempt failed transiently; clearing transient failures (e.g. on poll recovery)
    // immediately retries staging and decodes the thumbnail into Loaded::Ready.
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    shell.update(cx, |shell, cx| {
        shell
            .chat
            .images
            .clear_transient_remote_failures(&remote_host);
        cx.notify();
    });
    cx.run_until_parked();

    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
    shell.read_with(cx, |shell, _| {
        assert_eq!(
            shell.chat.images.resolve_remote_preview(&remote_path),
            Some(staged_png.as_path())
        );
        assert!(
            matches!(
                shell.chat.images.thumbs_for_test(&staged_png),
                Some(super::images::Loaded::Ready(_))
            ),
            "staged remote image thumbnail must decode to Loaded::Ready"
        );
    });
    assert!(
        cx.debug_bounds("chat-message-image-0").is_some(),
        "#1 remote image tile must render in the message"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn chat_live_working_shows_its_state_on_the_turn_bar_above_the_work(cx: &mut TestAppContext) {
    let at = |kind: ChatItemKind, text: &str, ts: &str| ChatItem {
        kind,
        text: text.into(),
        at: ts.into(),
        ..Default::default()
    };
    let (shell, cx) = fixture(
        cx,
        "chat-live-working-orca",
        vec![
            at(
                ChatItemKind::User,
                "피피토 연동도 제대로 인식 안 되는 것 같은데 해결해라",
                "2026-11-24T13:00:00Z",
            ),
            at(
                ChatItemKind::Reasoning,
                "Checking Pipito hook normalization and working status.",
                "2026-11-24T13:00:02Z",
            ),
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_id: "t1".into(),
                tool_name: "read_file".into(),
                file_path: "crates/krilld/src/status.rs".into(),
                at: "2026-11-24T13:00:03Z".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "t1".into(),
                text: "ok".into(),
                at: "2026-11-24T13:00:04Z".into(),
                ..Default::default()
            },
        ],
    );

    assert!(cx.debug_bounds("chat-turn-status").is_none());
    assert!(cx.debug_bounds("desktop-chat-stop").is_none());
    assert!(cx.debug_bounds("chat-turn-bar-0").is_none());

    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Working, 100);
    let turn_bar = cx
        .debug_bounds("chat-turn-bar-0")
        .expect("live turn bar must render under user message while working");
    let status = cx
        .debug_bounds("chat-turn-status")
        .expect("the live turn bar says the state");
    let work_run = cx
        .debug_bounds("chat-work-run-toggle")
        .expect("live work run must stay unfolded while working");
    assert!(
        turn_bar.contains(&status.center()),
        "the state is part of the turn bar: {status:?} vs {turn_bar:?}"
    );
    assert!(
        turn_bar.bottom() <= work_run.top() + px(4.),
        "live turn bar must sit above work run: {turn_bar:?} vs {work_run:?}"
    );
    assert!(
        cx.debug_bounds("desktop-chat-stop").is_some(),
        "Stop button must be visible while working"
    );
    // The session's own mark on its tab spins as well, chat or no chat.
    let show_chat = |cx: &mut VisualTestContext, on: bool| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_chat_view(pane, on);
            cx.notify();
        });
        cx.run_until_parked();
    };
    let spinning = active_spinners(cx);
    show_chat(cx, false);
    assert_eq!(
        spinning,
        active_spinners(cx) + 1,
        "in the chat only the turn bar spins"
    );
    show_chat(cx, true);

    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Done, 200);
    assert!(cx.debug_bounds("chat-turn-status").is_none());
    assert!(cx.debug_bounds("desktop-chat-stop").is_none());
    assert!(cx.debug_bounds("chat-turn-bar-0").is_none());
    assert_eq!(active_spinners(cx), 0, "a settled turn is still");
}

/// Spinners turning in the window right now. The clock drops the ones no frame drew at its next
/// tick, so let a few pass first.
pub(super) fn active_spinners(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    for _ in 0..4 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(70));
        cx.run_until_parked();
    }
    cx.update(|window, cx| krill_app_core::ui::status::active_spinner_count(window, cx))
}

/// A window on one structured bot chat in the middle of a turn, as krilld reports it.
fn structured_turn<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    sid: SessionId,
    items: &[ChatItem],
    stream: impl FnOnce(&mut krill_proto::bots::BotChatStateSnapshot),
) -> (gpui::Entity<Shell>, &'a mut VisualTestContext) {
    use krill_proto::bots::{BotEngineMode, BotRpcRequest, BotRpcResponse, BotSessionLifecycle};

    let bot = structured_bot_for(sid, BotEngineMode::Structured, BotSessionLifecycle::Live, 0);
    let mut snap = structured_state_snap(bot.id.clone(), sid, BotSessionLifecycle::Live);
    snap.working = true;
    stream(&mut snap);
    let rpc_snap = snap.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::GetBotChatState { .. } => {
            Ok(BotRpcResponse::BotChatState(Box::new(rpc_snap.clone())))
        }
        _ => Ok(BotRpcResponse::Ok),
    });
    let (shell, cx) = open(cx, state_path(name));
    cx.simulate_resize(size(px(900.), px(720.)));
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_chat_poll(sid, snapshot(items.to_vec()));
        s.apply_bot_chat_state(&local_key(sid), snap, cx);
        cx.notify();
    });
    cx.run_until_parked();
    (shell, cx)
}

/// The transcript as the next poll reads it.
pub(super) fn poll_items(
    shell: &gpui::Entity<Shell>,
    cx: &mut VisualTestContext,
    sid: SessionId,
    items: &[ChatItem],
) {
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(
            sid,
            ChatPollSnapshot {
                reset: true,
                ..snapshot(items.to_vec())
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
}

/// A cleared or rolled-over chat starts a new transcript. The model is the bot's, so its chips
/// must not flash the agent's bare name until the next refresh.
#[gpui::test]
fn bot_model_chips_stay_put_when_the_transcript_restarts(cx: &mut TestAppContext) {
    let sid = SessionId(948);
    let said = ChatItem {
        kind: ChatItemKind::Assistant,
        text: "done".into(),
        ..Default::default()
    };
    let (shell, cx) = structured_turn(
        cx,
        "bot-model-chips",
        sid,
        std::slice::from_ref(&said),
        |snap| snap.working = false,
    );
    // This model has no effort levels, so an effort chip would be the fallback's.
    let chips = |cx: &mut VisualTestContext| {
        ["chat-composer-model", "chat-composer-effort"].map(|chip| cx.debug_bounds(chip))
    };
    shell.update(cx, |s, _| {
        let log = s.chat.logs.get_mut(&local_key(sid)).unwrap();
        log.meta.context_percent = Some(80);
    });
    let before = chips(cx);
    assert!(before[0].is_some() && before[1].is_none(), "{before:?}");
    poll_items(&shell, cx, sid, &[said]);
    assert_eq!(chips(cx), before);
    shell.read_with(cx, |s, _| {
        let meta = &s.chat.logs[&local_key(sid)].meta;
        assert_eq!(
            meta.context_percent, None,
            "the old transcript's context went with it"
        );
    });
}

/// The bot's name sits between two groups of buttons. A long name, a task count or a narrow
/// window must never slide the buttons over it: the context badge and the status drop out, then
/// the name shortens.
#[gpui::test]
fn bot_header_keeps_its_name_clear_of_the_buttons(cx: &mut TestAppContext) {
    let sid = SessionId(949);
    let (shell, cx) = structured_turn(cx, "bot-header-room", sid, &[], |snap| snap.working = false);
    let prev_lang = krill_app_core::i18n::language();
    for lang in [
        krill_app_core::i18n::Language::En,
        krill_app_core::i18n::Language::Ko,
    ] {
        cx.update(|_, cx| krill_app_core::i18n::set_language(lang, cx));
        let mut shown = |name: &str, (open, need_you): (usize, usize), width: f32| {
            shell.update(cx, |s, cx| {
                let bot = &mut s.sidebar_bots[0];
                bot.name = name.into();
                bot.items_open = open;
                bot.items_need_you = need_you;
                let log = s.chat.logs.get_mut(&local_key(sid)).unwrap();
                log.meta.context_percent = Some(42);
                cx.notify();
            });
            cx.simulate_resize(size(px(width), px(720.)));
            cx.run_until_parked();
            let [sidebar, mode, banner, tasks, panel] = [
                "toggle-sidebar",
                "chat-detail-mode",
                "chat-bot-home-banner",
                "bot-header-tasks-btn",
                "toggle-panel",
            ]
            .map(|id| cx.debug_bounds(id).expect(id));
            let case = format!("{lang:?} {name:?} {open}/{need_you} at {width}px");
            assert!(mode.right() <= banner.left(), "{case}: {mode:?} {banner:?}");
            assert!(
                banner.right() <= tasks.left(),
                "{case}: {banner:?} {tasks:?}"
            );
            assert!(
                sidebar.left() >= krill_app_core::ui::TRAFFIC_LIGHT_PAD
                    && panel.right() <= px(width),
                "{case}: {sidebar:?} {panel:?}"
            );
            ["bot-header-status", "bot-header-context"].map(|id| {
                let part = cx.debug_bounds(id).expect(id);
                // What does not fit wraps below the name, out of sight.
                let on = part.top() < banner.bottom();
                assert!(!on || part.right() <= tasks.left(), "{case}: {id} {part:?}");
                on
            })
        };
        assert_eq!(shown("Shop", (0, 0), 1200.), [true, true]);
        let crowded = [1200., 760., 640., 560., 480., 400.]
            .map(|width| shown("Weekly storefront report assistant", (12, 3), width));
        assert!(crowded.iter().all(|[status, context]| *status || !context));
        assert_eq!(crowded[0], [true, true]);
        assert_eq!(crowded[5], [false, false]);

        // Even cut down to its avatar, the pill says whose it is.
        let pill = cx.debug_bounds("chat-bot-home-banner").unwrap();
        cx.simulate_mouse_move(pill.center(), None, gpui::Modifiers::default());
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        let expected_tip = match lang {
            krill_app_core::i18n::Language::En => {
                "tooltip-text:chat-bot-home-banner:Open Weekly storefront report assistant's page"
            }
            krill_app_core::i18n::Language::Ko => {
                "tooltip-text:chat-bot-home-banner:Weekly storefront report assistant 페이지 열기"
            }
        };
        assert!(
            cx.debug_bounds(expected_tip).is_some(),
            "{lang:?}: {expected_tip}"
        );
        cx.simulate_mouse_move(point(px(0.), px(0.)), None, gpui::Modifiers::default());
        cx.run_until_parked();
    }
    cx.update(|_, cx| krill_app_core::i18n::set_language(prev_lang, cx));
}

/// The reported pile-up: one live turn showed "Working for 11s", "Activity", "Preparing the
/// reply" and "Thinking" as four lines with three spinners.
#[gpui::test]
fn live_bot_turn_spins_once_and_says_its_state_on_one_line(cx: &mut TestAppContext) {
    use crate::shell::bot_panel::BotPanelTab;

    let sid = SessionId(942);
    let item = |kind, text: &str| ChatItem {
        kind,
        text: text.into(),
        ..Default::default()
    };
    let read = |kind| ChatItem {
        kind,
        tool_id: "t1".into(),
        tool_name: "read_file".into(),
        file_path: "crates/krilld/src/status.rs".into(),
        ..Default::default()
    };
    let mut items = vec![
        item(ChatItemKind::User, "코드 봐줘"),
        item(ChatItemKind::Assistant, "먼저 구조를 보겠습니다."),
        read(ChatItemKind::ToolCall),
        read(ChatItemKind::ToolResult),
        item(ChatItemKind::Reasoning, "Reading the layout."),
    ];
    let (shell, cx) = structured_turn(cx, "chat-live-single-spinner", sid, &items, |snap| {
        // krilld keeps the turn's whole stream until the turn ends, committed parts included.
        snap.streaming_text = "먼저 구조를 보겠습니다.".to_owned();
        snap.streaming_reasoning = "Reading the layout.\nComparing the two files.".to_owned();
        snap.streaming_reasoning_translated =
            Some("구조를 읽고 있습니다.\n두 파일을 비교합니다.".to_owned());
    });
    let key = local_key(sid);

    let one_line = |cx: &mut VisualTestContext, when: &str| {
        assert_eq!(active_spinners(cx), 1, "one spinner {when}");
        let bar = cx.debug_bounds("chat-turn-bar-0").expect("live turn bar");
        let status = cx.debug_bounds("chat-turn-status").expect("live status");
        assert!(
            bar.contains(&status.center()),
            "the turn bar says the state {when}"
        );
        assert!(
            cx.debug_bounds("chat-streaming-text").is_none(),
            "a committed reply must not show again as live text {when}"
        );
    };
    let phase = |cx: &mut VisualTestContext| {
        shell.update(cx, |s, _| {
            let log = s.chat.logs.get_mut(&key).unwrap();
            let feed = log.display_feed();
            let stream = work_run::LiveStream {
                replying: false,
                thinking: true,
            };
            work_run::live_phase(&feed, stream, false, false).unwrap()
        })
    };

    // Between steps: the work so far, and the thoughts being streamed, one row each.
    one_line(cx, "while thinking");
    assert_eq!(phase(cx), ctext::STREAMING_THINKING.get());
    assert!(cx.debug_bounds("chat-work-run-toggle").is_some());

    // The workroom drawer beside the chat names the same turn without a second spinner.
    let drawer = |cx: &mut VisualTestContext, tab: Option<BotPanelTab>| {
        shell.update(cx, |s, cx| {
            s.panel_collapsed = tab.is_none();
            s.bot_ui.panel.tab = tab.unwrap_or(BotPanelTab::Home);
            cx.notify();
        });
        cx.run_until_parked();
    };
    drawer(cx, Some(BotPanelTab::Home));
    assert!(cx.debug_bounds("bot-panel").is_some());
    one_line(cx, "beside the bot's items");
    drawer(cx, Some(BotPanelTab::Chats));
    assert!(cx.debug_bounds("bot-panel-chat-942").is_some());
    one_line(cx, "beside the bot's chats");
    drawer(cx, None);

    let toggle = cx
        .debug_bounds("chat-streaming-reasoning-toggle")
        .expect("streamed thoughts keep their row");
    assert!(cx.debug_bounds("chat-streaming-reasoning-body").is_none());
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-translated-badge")
            .is_some()
    );

    // Opening the thoughts (PR #481) adds no second spinner.
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-streaming-reasoning-body").is_some());
    one_line(cx, "with the thoughts open");

    // A tool running on top of kept thoughts: its open row does not spin either.
    items.push(ChatItem {
        kind: ChatItemKind::ToolCall,
        tool_id: "t2".into(),
        tool_name: "run_command".into(),
        title: "cargo test".into(),
        ..Default::default()
    });
    poll_items(&shell, cx, sid, &items);
    one_line(cx, "while a tool runs");
    assert_eq!(phase(cx), ctext::WORK_TOOL.get());
    let run = cx.debug_bounds("chat-work-run-toggle").unwrap();
    cx.simulate_click(run.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    one_line(cx, "with the work open");
}

/// The live preview used to show raw Markdown that reflowed into the answer when it settled.
#[gpui::test]
fn streamed_answer_stays_put_when_it_settles(cx: &mut TestAppContext) {
    let sid = SessionId(943);
    let answer = "## 결과\n\n- **하나**를 고쳤습니다\n- 둘을 확인했습니다\n\n```rust\nfn main() {}\n```\n\n끝났습니다.";
    let mut items = vec![ChatItem {
        kind: ChatItemKind::User,
        text: "정리해줘".into(),
        ..Default::default()
    }];
    let (shell, cx) = structured_turn(cx, "chat-stream-settles", sid, &items, |snap| {
        snap.streaming_text = answer.to_owned();
    });
    let live = cx
        .debug_bounds("chat-streaming-text")
        .expect("the answer shows while it is written");
    assert!(cx.debug_bounds("chat-code-content").is_some());

    items.push(ChatItem {
        kind: ChatItemKind::Assistant,
        text: answer.into(),
        ..Default::default()
    });
    poll_items(&shell, cx, sid, &items);
    assert!(
        cx.debug_bounds("chat-streaming-text").is_none(),
        "the settled answer replaces its preview"
    );
    assert_eq!(
        cx.debug_bounds("chat-message-body")
            .expect("settled answer"),
        live,
        "settling must not move or resize the answer"
    );
}

#[gpui::test]
fn live_status_docks_above_the_composer_only_while_its_header_is_out_of_view(
    cx: &mut TestAppContext,
) {
    let mut items = vec![ChatItem {
        kind: ChatItemKind::User,
        text: "길게 설명해줘".into(),
        ..Default::default()
    }];
    items.extend((0..40).map(|n| ChatItem {
        kind: ChatItemKind::Assistant,
        text: format!("설명 {n}\n\n둘째 문단입니다."),
        ..Default::default()
    }));
    let (_shell, cx) = structured_turn(cx, "chat-live-status-dock", SessionId(944), &items, |_| {});

    let docked = |cx: &mut VisualTestContext| {
        let feed = cx.debug_bounds("desktop-chat-feed").unwrap();
        let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
        let status = cx.debug_bounds("chat-turn-status").expect("live status");
        assert!(status.bottom() <= composer.top() + px(1.));
        status.top() + px(1.) >= feed.bottom()
    };
    assert!(
        docked(cx),
        "following the tail of a long turn, the state stays readable above the composer"
    );
    assert_eq!(active_spinners(cx), 1);

    // Rows above the tail have no height until they are laid out, so each turn of the wheel
    // reaches only as far as the overdraw.
    for _ in 0..20 {
        scroll(cx, 100_000.);
    }
    assert!(!docked(cx), "with the header in view nothing repeats it");
    assert_eq!(active_spinners(cx), 1);

    scroll(cx, -100_000.);
    assert!(docked(cx));
    assert_eq!(active_spinners(cx), 1);
}

#[gpui::test]
fn turn_waiting_on_the_user_neither_spins_nor_reads_as_done(cx: &mut TestAppContext) {
    let at = |kind: ChatItemKind, text: &str, ts: &str| ChatItem {
        kind,
        text: text.into(),
        at: ts.into(),
        ..Default::default()
    };
    let (shell, cx) = fixture(
        cx,
        "chat-waiting-turn",
        vec![
            at(ChatItemKind::User, "배포해줘", "2026-11-24T13:00:00Z"),
            at(
                ChatItemKind::Assistant,
                "권한이 필요합니다.",
                "2026-11-24T13:00:09Z",
            ),
        ],
    );
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Waiting, 100);
    assert_eq!(active_spinners(cx), 0);
    assert!(cx.debug_bounds("chat-turn-status").is_some());
    shell.update(cx, |s, _| {
        let feed = s
            .chat
            .logs
            .get_mut(&local_key(SESSION))
            .unwrap()
            .display_feed();
        assert!(
            feed.rows()
                .iter()
                .any(work_run::DisplayRow::is_live_turn_bar),
            "an open question must not fold as finished work"
        );
    });

    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Done, 200);
    cx.executor().advance_clock(super::FOLD_LIVE_HYSTERESIS);
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-turn-status").is_none());
    assert!(cx.debug_bounds("chat-turn-bar-0").is_some());
}

#[gpui::test]
fn removing_attached_image_leaves_send_disabled_and_hides_queue_steer(cx: &mut TestAppContext) {
    use krill_proto::control::AgentState;
    let dir = TestTempDir::new("chat-removed-image-empty");
    let img_path = dir.path().join("shot.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([200, 40, 40, 255]))
        .save(&img_path)
        .unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-removed-image-empty",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Ready.".into(),
            ..Default::default()
        }],
    );
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            let recorded = sent.clone();
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            let _ = shell.ensure_chat_input(local_key(SESSION), window, cx);
            shell.attach_dropped_paths_to_chat(
                &local_key(SESSION),
                &gpui::ExternalPaths(vec![img_path.clone()].into()),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();

    // Remove the attached image (leaving only the dead removed-image inline token in TextareaState).
    let remove_btn = cx.debug_bounds("chat-attachment-remove-0").unwrap();
    cx.simulate_click(remove_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    // While idle: clicking Send must be a disabled no-op (zero bytes sent).
    if let Some(send_btn) = cx.debug_bounds("desktop-chat-send") {
        cx.simulate_click(send_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
    assert!(sent.lock().unwrap().is_empty());

    // While working: Queue and Steer must be hidden because draft is effectively empty after stripping removed image tokens.
    set_phase2b_session_state(&shell, cx, AgentState::Working, 500);
    assert!(
        cx.debug_bounds("chat-composer-queue").is_none(),
        "UI-12: Queue must be hidden when only a removed-image token remains"
    );
    assert!(
        cx.debug_bounds("chat-composer-steer").is_none(),
        "UI-12: Steer must be hidden when only a removed-image token remains"
    );
}

#[gpui::test]
fn chat_markdown_file_links_after_korean_text_and_inline_code_click_and_open(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::agent_history::{ChatItem, ChatItemKind};

    struct LinkClickHarness {
        source: SharedString,
        clicked: Arc<Mutex<Vec<String>>>,
    }
    impl gpui::Render for LinkClickHarness {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let clicked = self.clicked.clone();
            gpui::div()
                .w(gpui::px(760.))
                .h(gpui::px(420.))
                .child(gpui_component::TextSelectionLayer)
                .child(
                    gpui_component::text::TextView::markdown(
                        "korean-file-links",
                        self.source.clone(),
                    )
                    .scrollable(false)
                    .selectable(true)
                    .on_link_click(move |url, _, _, _| {
                        clicked.lock().unwrap().push(url.to_string());
                    }),
                )
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "krill-chat-md-links-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let outputs = dir
        .join("Application Support")
        .join("dev.krill.app")
        .join("bots")
        .join("bot-7")
        .join("outputs");
    std::fs::create_dir_all(&outputs).unwrap();
    let gallery = outputs.join("yunjadong-profile-gallery.html");
    let png1 = outputs.join("01c-balanced-lowkey-depth.png");
    let png2 = outputs.join("verify-before-after.png");
    let png3 = outputs.join("verify-html-final.png");
    let rs_file = outputs.join("view.rs");
    std::fs::write(&gallery, b"<html><body>gallery</body></html>").unwrap();
    std::fs::write(&png1, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(&png2, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(&png3, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(
        &rs_file,
        "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11\nline12\n",
    )
    .unwrap();

    let enc = |p: &std::path::Path| {
        gpui::http_client::Url::from_file_path(p)
            .expect("temp path converts to file:// URL")
            .to_string()
    };
    let gallery_url = enc(&gallery);
    let png1_url = enc(&png1);
    let png2_url = enc(&png2);
    let png3_url = enc(&png3);
    let rs_url = format!("{}#L12-L20", enc(&rs_file));

    // Exact structure from the owner's bug report screenshot: Korean text + inline code + multiple file:// links.
    let markdown = format!(
        "## 결과 파일 및 검증\n\n\
         - 최종 사용 PNG (`1122x1402`, 1.5MB): [01c-balanced-lowkey-depth.png]({png1_url})\n\
         - 업데이트된 갤러리: [yunjadong-profile-gallery.html]({gallery_url}) (새로고침하면 바로 보정된 `#01c`가 4번째 카드에 배치됩니다)\n\
         - 전후 비교 및 최종 렌더링 캡처 검증 완료: [verify-before-after.png]({png2_url}), [verify-html-final.png]({png3_url})\n\
         - 소스 확인: [view.rs]({rs_url})\n"
    );

    // 1. Verify GPUI TextView::markdown hit-testing fires on_link_click for links preceded by Korean text & inline code.
    let clicked_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = clicked_urls.clone();
    let (_harness, vcx) = cx.add_window_view({
        let markdown = markdown.clone();
        move |_, cx| {
            gpui_component::init(cx);
            LinkClickHarness {
                source: SharedString::from(markdown),
                clicked: captured,
            }
        }
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    // Scan across the rendered list rows to click every link (including after Korean text, after inline code, and second link on line).
    for y in (20_u16..260).step_by(8) {
        for x in (40_u16..720).step_by(28) {
            let pos = gpui::point(gpui::px(f32::from(x)), gpui::px(f32::from(y)));
            vcx.simulate_mouse_down(pos, gpui::MouseButton::Left, gpui::Modifiers::default());
            vcx.simulate_mouse_up(pos, gpui::MouseButton::Left, gpui::Modifiers::default());
        }
    }
    let fired = clicked_urls.lock().unwrap().clone();
    for expected in [&png1_url, &gallery_url, &png2_url, &png3_url, &rs_url] {
        assert!(
            fired.iter().any(|u| u == expected),
            "expected link {expected} to fire on_link_click after Korean/inline-code text, fired={fired:?}"
        );
    }

    // 2. Verify real clicks inside Shell's rendered desktop-chat-feed open .html/.png via system
    //    opener, .rs#L12-L20 in Krill editor tab, and reject dangerous/disallowed links.
    let (shell, cx) = fixture(
        cx,
        "chat-md-links-shell",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: markdown.clone(),
            ..Default::default()
        }],
    );
    // Click across the actual rendered assistant message body inside Shell's gpui::list chat feed!
    let body_bounds = cx
        .debug_bounds("chat-message-body")
        .expect("assistant chat-message-body must render");
    let mut y = f32::from(body_bounds.top()) + 8.0;
    while y < f32::from(body_bounds.bottom()) {
        let mut x = f32::from(body_bounds.left()) + 20.0;
        while x < f32::from(body_bounds.right()) {
            let pos = gpui::point(gpui::px(x), gpui::px(y));
            cx.simulate_mouse_down(pos, gpui::MouseButton::Left, gpui::Modifiers::default());
            cx.simulate_mouse_up(pos, gpui::MouseButton::Left, gpui::Modifiers::default());
            x += 36.0;
        }
        y += 10.0;
    }
    cx.run_until_parked();
    shell.read_with(cx, |shell, _| {
        assert!(
            shell.chat.opened_system_paths.contains(&gallery),
            "clicking gallery .html link in Shell chat feed must invoke system opener, got: {:?}",
            shell.chat.opened_system_paths
        );
        assert!(
            shell.chat.opened_system_paths.contains(&png1),
            "clicking png1 link in Shell chat feed must invoke system opener, got: {:?}",
            shell.chat.opened_system_paths
        );
        assert!(
            shell.chat.opened_system_paths.contains(&png2),
            "clicking png2 link in Shell chat feed must invoke system opener, got: {:?}",
            shell.chat.opened_system_paths
        );
        assert!(
            shell.chat.opened_system_paths.contains(&png3),
            "clicking second link on same line (png3) in Shell chat feed must invoke system opener, got: {:?}",
            shell.chat.opened_system_paths
        );
        assert_eq!(
            shell.layout.focused().and_then(|p| shell.layout.file(p)),
            Some(rs_file.as_path()),
            "clicking Rust file://#L12-L20 link in Shell chat feed must focus the opened editor tab"
        );
    });
    // Also verify dangerous executable (.command) reveals rather than executing, and javascript: is blocked.
    let evil_cmd = outputs.join("evil.command");
    std::fs::write(&evil_cmd, b"#!/bin/sh\n").unwrap();
    let evil_url = enc(&evil_cmd);
    cx.update(|_, cx| {
        shell.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            let left_click = gpui::ClickEvent::Keyboard(gpui::KeyboardClickEvent::default());
            assert!(shell.open_chat_markdown_link(
                Some(pane),
                krill_app_core::hosts::HostId::Local,
                Some(&outputs),
                &evil_url,
                &left_click,
                cx,
            ));
            assert!(shell.chat.revealed_paths.contains(&evil_cmd));
            assert!(!shell.chat.opened_system_paths.contains(&evil_cmd));
            assert!(!shell.open_chat_markdown_link(
                Some(pane),
                krill_app_core::hosts::HostId::Local,
                Some(&outputs),
                "javascript:alert(1)",
                &left_click,
                cx,
            ));
        });
    });

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn chat_markdown_preserves_single_tilde_ranges_and_parses_double_tilde_strikethrough(
    cx: &mut TestAppContext,
) {
    let source = concat!(
        "8~10주 / 2~3명 / 3,600만~4,500만 원\n\n",
        "| A | B |\n",
        "| --- | --- |\n",
        "| 10~12주 / 3명 / 4,800만~6,000만 원 | 8~10주 / 1~2명 / 2,400만~3,000만 원 |\n\n",
        "정상 ~~취소선~~ 텍스트"
    );
    let state = cx.new(|cx| {
        gpui_component::init(cx);
        gpui_component::text::TextViewState::markdown(source, cx)
    });
    cx.run_until_parked();
    let rendered = state.read_with(cx, |state, _| state.rendered_text().as_str().to_string());
    assert!(
        rendered.contains("8~10주 / 2~3명 / 3,600만~4,500만 원"),
        "expected paragraph single-tilde ranges preserved, got: {rendered:?}"
    );
    assert!(
        rendered.contains("10~12주 / 3명 / 4,800만~6,000만 원"),
        "expected first table cell single-tilde ranges preserved, got: {rendered:?}"
    );
    assert!(
        rendered.contains("8~10주 / 1~2명 / 2,400만~3,000만 원"),
        "expected second table cell single-tilde ranges preserved, got: {rendered:?}"
    );
    assert!(
        rendered.contains("정상 취소선 텍스트") && !rendered.contains("~~취소선~~"),
        "expected double-tilde strikethrough delimiters consumed, got: {rendered:?}"
    );
}

#[gpui::test]
fn p0_3_plan_a_claude_sequential_apply_search_filter_rollback_and_hidden_effort_chip(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(cx, "chat-plan-a-claude-seq", vec![]);
    let requests: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        std::sync::Arc::default();
    let fail_next = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let recorded = std::sync::Arc::clone(&requests);
    let fail_flag = std::sync::Arc::clone(&fail_next);

    shell.update(cx, |shell, cx| {
        shell.sidebar_collapsed = true;
        shell.panel_collapsed = true;
        shell.chat.workflow_call = Some(std::sync::Arc::new(move |raw| {
            let req: serde_json::Value = serde_json::from_str(raw).unwrap();
            recorded.lock().unwrap().push(req.clone());
            let action = req.get("action").and_then(serde_json::Value::as_str).unwrap_or("");
            let resp = match action {
                "chat_composer" | "composer_models" => serde_json::json!({
                    "ok": true,
                    "data": {
                        "agent": "claude",
                        "model": "claude-sonnet-4-6",
                        "model_label": "Sonnet 4.6",
                        "effort": "medium",
                        "supported": true,
                        "effort_supported": true,
                        "reason": "Native composer picker is ready.",
                        "efforts": ["low", "medium", "high", "max"],
                        "items": [
                            { "id": "opus", "label": "Opus 4.7", "efforts": ["low", "medium", "high", "max"] },
                            { "id": "sonnet", "label": "Sonnet 4.6", "efforts": ["low", "medium", "high", "max"] },
                            { "id": "haiku", "label": "Haiku 4.5", "efforts": ["low", "medium"] }
                        ],
                        "models": [
                            { "id": "opus", "label": "Opus 4.7", "efforts": ["low", "medium", "high", "max"] },
                            { "id": "sonnet", "label": "Sonnet 4.6", "efforts": ["low", "medium", "high", "max"] },
                            { "id": "haiku", "label": "Haiku 4.5", "efforts": ["low", "medium"] }
                        ]
                    }
                }),
                "set_model" => {
                    if fail_flag.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        serde_json::json!({
                            "ok": true,
                            "data": {
                                "applied": false,
                                "supported": true,
                                "reason": "Model change was not confirmed"
                            }
                        })
                    } else {
                        let model = req.get("model").and_then(serde_json::Value::as_str).unwrap_or("opus");
                        serde_json::json!({
                            "ok": true,
                            "data": {
                                "applied": true,
                                "supported": true,
                                "model": model,
                                "label": "Opus 4.7"
                            }
                        })
                    }
                }
                "set_effort" => {
                    let effort = req.get("effort").and_then(serde_json::Value::as_str).unwrap_or("high");
                    serde_json::json!({
                        "ok": true,
                        "data": {
                            "applied": true,
                            "supported": true,
                            "effort": effort
                        }
                    })
                }
                _ => serde_json::json!({ "ok": false, "error": "unknown" }),
            };
            Ok(resp.to_string())
        }));
        shell.refresh_chat_composer(&local_key(SESSION), false, cx);
        cx.notify();
    });
    cx.run_until_parked();

    // 2-chip split rendered, and opening model picker shows NO normal-state reason banner.
    assert!(cx.debug_bounds("chat-composer-model").is_some());
    assert!(cx.debug_bounds("chat-composer-effort").is_some());
    let model_btn = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    assert!(cx.debug_bounds("chat-model-search").is_some());
    assert!(
        cx.debug_bounds("chat-model-picker-reason").is_none(),
        "supported normal state must never render chat-model-picker-reason"
    );

    // Live search filters models immediately.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let search = s.chat.composer_popover[&local_key(SESSION)]
                .search_input
                .clone()
                .unwrap();
            search.update(cx, |st, cx| st.set_value("haiku", window, cx));
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-option-haiku").is_some());
    assert!(cx.debug_bounds("chat-model-option-opus").is_none());

    // Clear search and select Opus -> Claude must send effort: null and keep popover open.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let search = s.chat.composer_popover[&local_key(SESSION)]
                .search_input
                .clone()
                .unwrap();
            search.update(cx, |st, cx| st.set_value("", window, cx));
        });
    });
    cx.run_until_parked();
    let opus = cx.debug_bounds("chat-model-option-opus").unwrap();
    cx.simulate_click(opus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    {
        let reqs = requests.lock().unwrap();
        let set_model_req = reqs
            .iter()
            .rfind(|v| v.get("action").and_then(|a| a.as_str()) == Some("set_model"))
            .unwrap();
        assert!(
            set_model_req
                .get("effort")
                .is_none_or(serde_json::Value::is_null),
            "Claude set_model must always send effort: null, got {set_model_req}"
        );
    }

    // Failed set_model rolls back cleanly and displays localized apply_error banner.
    fail_next.store(true, std::sync::atomic::Ordering::SeqCst);
    let sonnet = cx.debug_bounds("chat-model-option-sonnet").unwrap();
    cx.simulate_click(sonnet.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker-reason").is_some());
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.chat.logs[&local_key(SESSION)]
                .meta
                .current_model_id
                .as_deref(),
            Some("opus"),
            "failed set_model must roll back to previous confirmed model"
        );
    });

    // When effort_supported == false, standalone effort chip is hidden.
    shell.update(cx, |s, cx| {
        s.close_all_composer_popovers(&local_key(SESSION));
        let meta = &mut s.chat.logs.get_mut(&local_key(SESSION)).unwrap().meta;
        meta.effort_supported = false;
        meta.efforts.clear();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-composer-effort").is_none());
}

#[gpui::test]
fn p0_1_and_p0_4_esc_shortcut_pending_dismiss_and_offline_poll_banner_suppress(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(cx, "chat-esc-dismiss-offline", vec![]);
    let sent: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>> = std::sync::Arc::default();
    let recorded = std::sync::Arc::clone(&sent);
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            s.apply_chat_poll(
                SESSION,
                krill_proto::agent_history::ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    ..Default::default()
                },
            );
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.focus(window, cx));
            // Seed a ReviewRequired pending prompt to verify CHAT-26 dismiss button.
            s.chat
                .pending_prompts
                .entry(key.clone())
                .or_default()
                .push(super::PendingChatPrompt {
                    id: 77,
                    origin_item: 0,
                    display_text: "stuck prompt".into(),
                    attachments: Vec::new(),
                    submitted_payload: "stuck prompt".into(),
                    submitted_at_ms: 0,
                    status: super::PendingStatus::ReviewRequired,
                });
            s.chat.prompt_review.insert(key.clone());
            cx.notify();
        });
    });
    cx.run_until_parked();

    // CHAT-26: Dismiss removes ReviewRequired card and clears prompt_review.
    let dismiss = cx
        .debug_bounds("chat-pending-dismiss")
        .expect("ReviewRequired card must show dismiss button");
    cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.pending_prompts.contains_key(&key));
        assert!(!s.chat.prompt_review.contains(&key));
    });

    // BOT-03: Esc closes open quick menu first, then Esc while Working sends b"\x1b".
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Working, 777);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.focus(window, cx));
            s.chat.quick_menu.insert(key.clone());
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.quick_menu.contains(&key));
    });
    assert!(
        sent.lock().unwrap().is_empty(),
        "first Esc must dismiss open popover without interrupting"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"\x1b".to_vec()],
        "second Esc while Working with no open overlays must send b\"\\x1b\""
    );
}

fn make_bot_activity_notes(session: SessionId, base_ms: u64, tag: &str) -> Vec<BotNote> {
    use krill_proto::bots::{
        BotId, BotItem, BotItemActor, BotItemEvent, BotItemEventKind, BotItemStatus,
        BotMemoryHistoryEntry, BotOffer,
    };
    let bot_id = BotId::new("orca-like").unwrap();
    let item = BotItem {
        uid: format!("item-{tag}"),
        number: 1,
        owner_bot_id: bot_id.clone(),
        title: format!("Task {tag}"),
        description: None,
        done_means: None,
        status: BotItemStatus::Done,
        close_note: None,
        links: Vec::new(),
        events: vec![
            BotItemEvent {
                id: 1,
                item_uid: format!("item-{tag}"),
                kind: BotItemEventKind::Made,
                actor: BotItemActor::Bot {
                    bot_id: bot_id.clone(),
                    session_id: Some(session),
                },
                text: String::new(),
                decisions: Vec::new(),
                created_at_ms: base_ms,
            },
            BotItemEvent {
                id: 2,
                item_uid: format!("item-{tag}"),
                kind: BotItemEventKind::Status,
                actor: BotItemActor::Bot {
                    bot_id: bot_id.clone(),
                    session_id: Some(session),
                },
                text: "in_progress -> done".into(),
                decisions: Vec::new(),
                created_at_ms: base_ms + 10,
            },
        ],
        snoozed_until_ms: None,
        version: 2,
        last_activity_at_ms: base_ms + 10,
        created_at_ms: base_ms,
        updated_at_ms: base_ms + 10,
        closed_at_ms: Some(base_ms + 10),
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let mut notes = bot_notes(&[item]);
    notes.extend(memory_notes(&[BotMemoryHistoryEntry {
        entry_id: format!("turn-s{}-{tag}", session.0),
        bot_id: bot_id.clone(),
        timestamp_ms: base_ms + 20,
        actor: "bot:orca-like".into(),
        action: "turn".into(),
        added: vec![format!("Fact {tag}")],
        removed: Vec::new(),
        before_content: String::new(),
        after_content: String::new(),
        undoable: true,
        undone: false,
    }]));
    notes.extend(offer_notes(vec![BotOffer {
        offer_id: format!("offer-{tag}"),
        bot_id,
        session_id: Some(session.0),
        name: format!("Helper {tag}"),
        purpose: format!("Handles {tag}"),
        offered_at_ms: base_ms + 30,
        created: None,
        dismissed: false,
    }]));
    notes.sort_by_key(|n| n.note.at_ms);
    notes
}

#[gpui::test]
fn bot_chat_clear_hides_pre_clear_item_memory_offer_notes_and_shows_post_clear_notes(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Delivery;

    let (shell, cx) = fixture(
        cx,
        "bot-chat-clear-notes-and-post-clear",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "before clear".into(),
                at: "2026-11-22T01:00:00Z".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "done before clear".into(),
                at: "2026-11-22T01:00:05Z".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let clear_secs = now_secs + 60;
    let clear_ms: u64 = clear_secs * 1_000;
    let pre_base: u64 = now_secs.saturating_sub(60) * 1_000;
    let post_base: u64 = (clear_secs + 60) * 1_000;
    let pre_memory_ms = pre_base + 20;

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.paths = Some(krill_proto::daemon::Paths {
                socket: "/unused".into(),
                holder: "/unused".into(),
                krilld: "/unused".into(),
            });
            s.sidebar_bots = vec![bot_for(SESSION, false)];
            let bot_id = s.sidebar_bots[0].id.clone();
            s.chat.bot_notes.insert(
                (krill_app_core::hosts::HostId::Local, bot_id),
                (
                    std::time::Instant::now(),
                    make_bot_activity_notes(SESSION, pre_base, "pre"),
                ),
            );
            s.chat
                .open_memory_notes
                .insert((key.clone(), pre_memory_ms));
            s.chat.now_override = Some(clear_ms / 1_000);
            s.chat.prompt_delivery = Some(Delivery::Applied);
            s.chat.workflow_call = Some(Arc::new(move |req: &str| {
                if req.contains("\"chat_clear\"") {
                    Ok(serde_json::json!({
                        "ok": true,
                        "data": { "cleared": true, "cleared_at_ms": clear_ms }
                    })
                    .to_string())
                } else {
                    Ok(serde_json::json!({
                        "ok": true,
                        "data": {
                            "agent": "claude",
                            "session_id": "",
                            "transcript_path": "",
                            "next_offset": 0,
                            "reset": false,
                            "bound": false,
                            "items": [],
                            "page_start": 0,
                            "has_earlier": false,
                            "cleared_at_ms": clear_ms
                        }
                    })
                    .to_string())
                }
            }));
            s.sidebar.update(cx, |sb, cx| {
                sb.record_local_prompt(SESSION, "pre-clear prompt", cx);
            });
            let _ = s.ensure_chat_input(key.clone(), window, cx);
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Before `/clear`, all pre-clear activity notes (item, memory receipt, offer card) and turns are visible.
    shell.read_with(cx, |s, _| {
        let log = &s.chat.logs[&key];
        assert_eq!(
            log.item_notes.0.len(),
            4,
            "expected 2 item + 1 memory + 1 offer note"
        );
        assert!(
            !log.item_notes.1.is_empty(),
            "expected pre-clear prompt history turn before /clear"
        );
    });
    assert!(cx.debug_bounds("chat-memory-note").is_some());
    assert!(cx.debug_bounds("chat-create-offer").is_some());

    // Submit `/clear`.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("/clear", window, cx));
            s.submit_chat_prompt(&key, window, cx);
        });
    });

    // Immediately after `/clear` (0ms), items, item_notes, DisplayFeed, and open_memory_notes clear.
    shell.update(cx, |s, cx| {
        let log = s.chat.logs.get_mut(&key).unwrap();
        assert!(log.items.is_empty());
        assert!(log.item_notes.0.is_empty());
        assert!(log.item_notes.1.is_empty());
        assert!(log.display_feed().is_empty());
        assert!(
            !s.chat
                .open_memory_notes
                .contains(&(key.clone(), pre_memory_ms)),
            "stale expanded memory note state must be removed on /clear"
        );
        // Re-running sync_bot_item_notes must NOT repopulate pre-clear notes or turns.
        s.sync_bot_item_notes(&key, cx);
        let log = s.chat.logs.get_mut(&key).unwrap();
        assert!(
            log.item_notes.0.is_empty(),
            "sync_bot_item_notes must not resurrect pre-clear item/memory/offer notes"
        );
        assert!(
            log.display_feed().is_empty(),
            "DisplayFeed must stay empty after sync_bot_item_notes"
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-memory-note").is_none());
    assert!(cx.debug_bounds("chat-create-offer").is_none());

    // Notes created AFTER `cleared_at_ms` appear normally while pre-clear notes stay hidden.
    shell.update(cx, |s, cx| {
        let bot_id = s.sidebar_bots[0].id.clone();
        let mut all_notes = make_bot_activity_notes(SESSION, pre_base, "pre");
        all_notes.extend(make_bot_activity_notes(SESSION, post_base, "post"));
        all_notes.sort_by_key(|n| n.note.at_ms);
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot_id),
            (std::time::Instant::now(), all_notes),
        );
        s.sync_bot_item_notes(&key, cx);
        cx.notify();
    });
    cx.run_until_parked();
    shell.update(cx, |s, _| {
        let log = s.chat.logs.get_mut(&key).unwrap();
        assert_eq!(
            log.item_notes.0.len(),
            4,
            "only post-clear item/memory/offer notes should appear"
        );
        assert!(
            log.item_notes.0.iter().all(|n| n.at_ms > clear_ms),
            "no pre-clear note may leak after /clear"
        );
        assert!(!log.display_feed().is_empty());
    });
    assert!(cx.debug_bounds("chat-memory-note").is_some());
    assert!(cx.debug_bounds("chat-create-offer").is_some());
}

#[gpui::test]
fn bot_chat_poll_cleared_at_ms_hides_pre_clear_notes_even_when_items_empty(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(cx, "bot-chat-poll-cleared-at-ms", vec![]);
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    let key = local_key(SESSION);
    let pre_base: u64 = 1_700_000_100_000;
    let first_clear_ms: u64 = 1_700_000_200_000;
    let mid_base: u64 = 1_700_000_250_000;
    let second_clear_ms: u64 = 1_700_000_300_000;
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let phase_ref = Arc::clone(&phase);

    shell.update(cx, |s, cx| {
        s.paths = Some(krill_proto::daemon::Paths {
            socket: "/unused".into(),
            holder: "/unused".into(),
            krilld: "/unused".into(),
        });
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        let bot_id = s.sidebar_bots[0].id.clone();
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot_id),
            (
                std::time::Instant::now(),
                make_bot_activity_notes(SESSION, pre_base, "pre"),
            ),
        );
        // Simulate fresh app restart where `log` is unseeded and `cleared_cutoffs` is empty.
        let log = s.chat.logs.get_mut(&key).unwrap();
        log.seeded = false;
        log.offset = 0;
        log.bound = false;
        s.chat.workflow_call = Some(Arc::new(move |req: &str| {
            let v: serde_json::Value = serde_json::from_str(req).unwrap();
            let is_latest = v.get("latest").and_then(serde_json::Value::as_bool) == Some(true);
            let cleared_ms = if phase_ref.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                first_clear_ms
            } else {
                second_clear_ms
            };
            let mut data = serde_json::json!({
                "agent": "claude",
                "session_id": "",
                "transcript_path": "",
                "next_offset": 0,
                "reset": false,
                "bound": false,
                "items": [],
                "cleared_at_ms": cleared_ms
            });
            if is_latest {
                data["page_start"] = 0.into();
                data["has_earlier"] = false.into();
            }
            Ok(serde_json::json!({"ok": true, "data": data}).to_string())
        }));
        s.sync_bot_item_notes(&key, cx);
        cx.notify();
    });
    cx.run_until_parked();

    // 1. Tail poll (`latest: true`) with empty items + `cleared_at_ms` hides pre-clear notes.
    shell.update(cx, |s, cx| {
        s.poll_session_chat(pane, SESSION, cx);
    });
    cx.run_until_parked();
    shell.update(cx, |s, _| {
        assert_eq!(s.effective_chat_clear_cutoff(&key), Some(first_clear_ms));
        let log = s.chat.logs.get_mut(&key).unwrap();
        assert!(log.seeded);
        assert!(
            log.item_notes.0.is_empty(),
            "tail poll cleared_at_ms must hide pre-clear bot notes"
        );
        assert!(log.display_feed().is_empty());
    });
    assert!(cx.debug_bounds("chat-memory-note").is_none());
    assert!(cx.debug_bounds("chat-create-offer").is_none());

    // 2. New notes arrive after first clear; then mobile/terminal triggers a second `/clear`,
    //    observed via incremental `chat_poll` with `items: []` and `reset: false`.
    shell.update(cx, |s, cx| {
        let bot_id = s.sidebar_bots[0].id.clone();
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot_id),
            (
                std::time::Instant::now(),
                make_bot_activity_notes(SESSION, mid_base, "mid"),
            ),
        );
        s.sync_bot_item_notes(&key, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-memory-note").is_some());

    phase.store(1, std::sync::atomic::Ordering::SeqCst);
    shell.update(cx, |s, cx| {
        s.poll_session_chat(pane, SESSION, cx);
    });
    cx.run_until_parked();
    shell.update(cx, |s, _| {
        assert_eq!(s.effective_chat_clear_cutoff(&key), Some(second_clear_ms));
        let log = s.chat.logs.get_mut(&key).unwrap();
        assert!(
            log.item_notes.0.is_empty(),
            "incremental poll cleared_at_ms must hide pre-clear notes even when snap.items is empty"
        );
        assert!(log.display_feed().is_empty());
    });
    assert!(cx.debug_bounds("chat-memory-note").is_none());
    assert!(cx.debug_bounds("chat-create-offer").is_none());
}

#[gpui::test]
fn bot_chat_clear_handles_remote_clock_skew_and_failed_clear_rpc(cx: &mut TestAppContext) {
    use krill_proto::input::Delivery;

    let (shell, cx) = fixture(cx, "bot-chat-clear-clock-skew", vec![]);
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    let key = local_key(SESSION);

    // Case A: Remote clock is AHEAD of local clock (local=100_000ms, remote note at 109_500ms).
    // Optimistic cutoff must hide the currently visible note at 0ms even before chat_clear returns.
    let local_behind_secs: u64 = 100;
    let remote_ahead_note_ms: u64 = 109_500;
    let remote_ahead_server_clear_ms: u64 = 110_000;
    let clear_mode = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let clear_mode_ref = Arc::clone(&clear_mode);

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.paths = Some(krill_proto::daemon::Paths {
                socket: "/unused".into(),
                holder: "/unused".into(),
                krilld: "/unused".into(),
            });
            s.sidebar_bots = vec![bot_for(SESSION, false)];
            let bot_id = s.sidebar_bots[0].id.clone();
            s.chat.bot_notes.insert(
                (krill_app_core::hosts::HostId::Local, bot_id),
                (
                    std::time::Instant::now(),
                    make_bot_activity_notes(SESSION, remote_ahead_note_ms, "ahead"),
                ),
            );
            s.chat.now_override = Some(local_behind_secs);
            s.chat.prompt_delivery = Some(Delivery::Applied);
            s.chat.workflow_call = Some(Arc::new(move |req: &str| {
                let mode = clear_mode_ref.load(std::sync::atomic::Ordering::SeqCst);
                if req.contains("\"chat_clear\"") {
                    match mode {
                        0 => Ok(serde_json::json!({
                            "ok": true,
                            "data": { "cleared": true, "cleared_at_ms": remote_ahead_server_clear_ms }
                        })
                        .to_string()),
                        1 => Ok(serde_json::json!({
                            "ok": true,
                            "data": { "cleared": true, "cleared_at_ms": 200_500u64 }
                        })
                        .to_string()),
                        _ => Err(std::io::Error::other("daemon unavailable")),
                    }
                } else {
                    // Simulate stale server cleared_at_ms=200_500 arriving in chat_poll after
                    // a later optimistic clear whose RPC failed.
                    let stale_ms = if mode >= 2 {
                        200_500u64
                    } else {
                        remote_ahead_server_clear_ms
                    };
                    Ok(serde_json::json!({
                        "ok": true,
                        "data": {
                            "agent": "claude",
                            "session_id": "",
                            "transcript_path": "",
                            "next_offset": 0,
                            "reset": false,
                            "bound": false,
                            "items": [],
                            "cleared_at_ms": stale_ms
                        }
                    })
                    .to_string())
                }
            }));
            s.sync_bot_item_notes(&key, cx);
            assert_eq!(s.chat.logs[&key].item_notes.0.len(), 4);

            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("/clear", window, cx));
            s.submit_chat_prompt(&key, window, cx);

            // At 0ms (before chat_clear resolves), optimistic cutoff >= max visible note at_ms.
            assert_eq!(
                s.effective_chat_clear_cutoff(&key),
                Some(remote_ahead_note_ms + 30)
            );
            s.sync_bot_item_notes(&key, cx);
            assert!(
                s.chat.logs[&key].item_notes.0.is_empty(),
                "optimistic cutoff must hide remote-ahead notes immediately at 0ms"
            );
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.effective_chat_clear_cutoff(&key),
            Some(remote_ahead_server_clear_ms)
        );
    });

    // Case B: Local clock is AHEAD of remote clock (local=210_000, remote server_ms=200_500).
    // Authoritative `server_ms` from `chat_clear` replaces optimistic `210_000` so a post-clear
    // remote note at `201_000` appears immediately!
    clear_mode.store(1, std::sync::atomic::Ordering::SeqCst);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let bot_id = s.sidebar_bots[0].id.clone();
            s.chat.bot_notes.insert(
                (krill_app_core::hosts::HostId::Local, bot_id),
                (
                    std::time::Instant::now(),
                    make_bot_activity_notes(SESSION, 200_000, "behind-pre"),
                ),
            );
            s.chat.now_override = Some(210);
            s.sync_bot_item_notes(&key, cx);
            assert_eq!(s.chat.logs[&key].item_notes.0.len(), 4);

            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("/clear", window, cx));
            s.submit_chat_prompt(&key, window, cx);
            assert_eq!(s.effective_chat_clear_cutoff(&key), Some(210_000));
        });
    });
    cx.run_until_parked();
    shell.update(cx, |s, cx| {
        assert_eq!(
            s.effective_chat_clear_cutoff(&key),
            Some(200_500),
            "authoritative server_ms must replace local-ahead optimistic cutoff"
        );
        let bot_id = s.sidebar_bots[0].id.clone();
        s.chat.bot_notes.insert(
            (krill_app_core::hosts::HostId::Local, bot_id),
            (
                std::time::Instant::now(),
                make_bot_activity_notes(SESSION, 201_000, "behind-post"),
            ),
        );
        s.sync_bot_item_notes(&key, cx);
        assert_eq!(
            s.chat.logs[&key].item_notes.0.len(),
            4,
            "post-clear remote notes with timestamp < local clock but > server_ms must appear"
        );
    });

    // Case C: Subsequent `/clear` whose `chat_clear` RPC fails retains optimistic cutoff (220_000),
    // and a later `chat_poll` returning the stale `200_500` must NOT undo the optimistic clear.
    clear_mode.store(2, std::sync::atomic::Ordering::SeqCst);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.chat.now_override = Some(220);
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("/clear", window, cx));
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    shell.update(cx, |s, cx| {
        assert_eq!(s.effective_chat_clear_cutoff(&key), Some(220_000));
        s.chat.logs.get_mut(&key).unwrap().seeded = true;
        s.poll_session_chat(pane, SESSION, cx);
    });
    cx.run_until_parked();
    shell.update(cx, |s, cx| {
        assert_eq!(
            s.effective_chat_clear_cutoff(&key),
            Some(220_000),
            "stale server cleared_at_ms in chat_poll must never undo a newer optimistic clear"
        );
        s.sync_bot_item_notes(&key, cx);
        assert!(
            s.chat.logs[&key].item_notes.0.is_empty(),
            "notes hidden by failed-RPC optimistic clear must stay hidden"
        );
    });
}

/// SHELL-1: Pressing Enter while a descendant button (Copy / Deny) inside a Permission card has
/// focus must activate that button (never silently approve), while Enter on `approval_focus`
/// itself still approves (`y\r`).
#[gpui::test]
fn permission_card_enter_on_deny_denies_while_enter_on_card_approves(cx: &mut TestAppContext) {
    use krill_proto::screen::Cell;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    struct Memory(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(cx, "chat-shell1-permission-enter-deny", vec![]);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let captured = Arc::clone(&sent);
    let key = local_key(SESSION);

    shell.update(cx, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
        attach_live_test_pane(shell, pane, SESSION, cx);
        let sidebar = shell.sidebar.clone();
        sidebar.update(cx, |sb, cx| {
            sb.connect_source(
                Arc::new(Memory(krill_app_core::sidebar::Snapshot {
                    sessions: vec![krill_app_core::sidebar::Session {
                        id: SESSION,
                        status: krill_proto::control::AgentStatus {
                            state: krill_proto::control::AgentState::Waiting,
                            agent: "claude".into(),
                            ..krill_proto::control::AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: None,
                    }],
                    trees: BTreeMap::new(),
                })),
                cx,
            );
        });
        shell.chat.send_input = Some(Box::new(move |bytes| {
            captured.lock().unwrap().push(bytes);
            true
        }));
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Permission,
                tool_id: "perm-enter-1".into(),
                text: "deploy production".into(),
                ..Default::default()
            }]),
        );
        let ops = vec![
            krill_proto::screen::Op::Reset {
                cols: 100,
                lines: 4,
            },
            krill_proto::screen::Op::Line {
                line: 0,
                cells: "Allow deploy production? (y/n)"
                    .chars()
                    .map(|ch| Cell {
                        ch,
                        ..Default::default()
                    })
                    .collect(),
            },
        ];
        for frame in krill_proto::screen::encode_update(
            krill_proto::screen::Revision(1),
            krill_proto::screen::Seq(0),
            ops,
        )
        .unwrap()
        {
            let (kind, body) = krill_proto::ipc::read_frame(&mut frame.as_slice())
                .unwrap()
                .unwrap();
            shell.on_frame(pane, kind, &body, cx);
        }
        cx.notify();
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-permission-deny").is_some());
    // Focus the permission card handle (`approval_focus`), then Tab across Copy -> Approve -> Deny.
    let approval_handle = shell.read_with(cx, |s, _| {
        s.chat
            .approval_focus
            .iter()
            .find(|((k, _), _)| k == &key)
            .map(|(_, h)| h.clone())
            .expect("permission card must register approval_focus")
    });
    cx.update(|window, cx| {
        window.activate_window();
        window.focus(&approval_handle, cx);
    });
    cx.run_until_parked();

    let press_enter = |cx: &mut VisualTestContext| {
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
    };

    // Tab 1 lands on Copy button -> Enter must NOT approve (must only copy).
    cx.update(gpui::Window::focus_next);
    cx.run_until_parked();
    cx.update(|window, _| {
        assert!(
            !approval_handle.is_focused(window),
            "focus_next must advance focus from approval_focus onto a child button"
        );
    });
    press_enter(cx);
    assert!(
        sent.lock().unwrap().is_empty(),
        "Enter on Copy button inside Permission card must not approve tool call"
    );

    // Tab 2 -> Approve, Tab 3 -> Deny. Pressing Enter on Deny must send `n\r` (NOT `y\r`).
    cx.update(gpui::Window::focus_next);
    cx.run_until_parked();
    cx.update(gpui::Window::focus_next);
    cx.run_until_parked();
    press_enter(cx);
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"n\r".to_vec()],
        "Enter on focused Deny button must send n\\r, not y\\r"
    );

    // Second permission card: focusing `approval_focus` itself and pressing Enter still sends `y\r`.
    sent.lock().unwrap().clear();
    shell.update(cx, |shell, cx| {
        shell.chat.prompt_tasks.remove(&key);
        shell.apply_chat_poll(
            SESSION,
            snapshot(vec![
                ChatItem {
                    kind: ChatItemKind::Permission,
                    tool_id: "perm-enter-1".into(),
                    text: "deploy production".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Permission,
                    tool_id: "perm-enter-2".into(),
                    text: "deploy production".into(),
                    ..Default::default()
                },
            ]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let second_handle = shell.read_with(cx, |s, _| {
        s.chat
            .approval_focus
            .iter()
            .find(|((k, req_key), _)| k == &key && req_key.contains("perm-enter-2"))
            .map(|(_, h)| h.clone())
            .expect("second permission card must register approval_focus")
    });
    cx.update(|window, cx| window.focus(&second_handle, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"y\r".to_vec()],
        "Enter directly on approval_focus must still send y\\r"
    );
}

/// SHELL-3: Pressing Escape when the `@file`/`/slash` autocomplete popover is in empty ("No
/// results") or loading state must dismiss the popover without interrupting a Working agent turn.
#[gpui::test]
fn escape_dismisses_empty_and_loading_autocomplete_without_interrupting_working_turn(
    cx: &mut TestAppContext,
) {
    use std::sync::{Arc, Mutex};

    let (shell, cx) = fixture(cx, "chat-shell3-escape-empty-loading-ac", vec![]);
    let key = local_key(SESSION);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let captured = Arc::clone(&sent);

    set_phase2b_session_state(
        &shell,
        cx,
        krill_proto::control::AgentState::Working,
        SESSION.0,
    );
    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                captured.lock().unwrap().push(bytes);
                true
            }));
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("/zzzz_nonexistent", window, cx);
            });
            let ac = s.chat.autocomplete.entry(key.clone()).or_default();
            ac.trigger = Some(super::catalog::AutocompleteTrigger {
                kind: super::catalog::AutocompleteKind::Slash,
                query: "zzzz_nonexistent".into(),
                replace_range: 0..17,
            });
            ac.items.clear();
            ac.loading = false;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-autocomplete-popover").is_some(),
        "empty ('No results') autocomplete popover must render"
    );

    // 1. Escape closes empty autocomplete popover and does NOT interrupt Working turn.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-autocomplete-popover").is_none(),
        "Escape must dismiss empty autocomplete popover"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "Escape on empty autocomplete popover must not interrupt working agent"
    );

    // 2. Loading autocomplete popover: Escape closes it without interrupting Working turn.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("@src", window, cx);
            });
            let ac = s.chat.autocomplete.entry(key.clone()).or_default();
            ac.dismissed = None;
            ac.trigger = Some(super::catalog::AutocompleteTrigger {
                kind: super::catalog::AutocompleteKind::File,
                query: "src".into(),
                replace_range: 0..4,
            });
            ac.items.clear();
            ac.loading = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-autocomplete-popover").is_some(),
        "loading autocomplete popover must render"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-autocomplete-popover").is_none(),
        "Escape must dismiss loading autocomplete popover"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "Escape on loading autocomplete popover must not interrupt working agent"
    );

    // 3. Subsequent Escape with no open popover interrupts the Working turn.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(*sent.lock().unwrap(), vec![b"\x1b".to_vec()]);
}

/// SHELL-4: Editing a recalled prompt resets `history_cursor` and preserves user edits across
/// Up/Down, and pressing Up on line 2 of a recalled multiline prompt does not step history.
#[gpui::test]
fn prompt_history_resets_on_edit_and_respects_multiline_cursor_on_up(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-shell4-prompt-history", vec![]);
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.focus(window, cx));
            s.record_chat_prompt_history(&key, "line one\nline two");
            s.record_chat_prompt_history(&key, "second prompt");

            // (a) Recall newest prompt, then edit it via user text insertion (`InputEvent::Change`).
            assert!(s.step_chat_prompt_history(&key, -1, window, cx));
            assert_eq!(input.read(cx).value().as_ref(), "second prompt");
            assert_eq!(s.chat.history_cursor.get(&key), Some(&1));

            input.update(cx, |st, cx| {
                st.set_cursor_position(gpui_component::input::Position::new(0, 13), window, cx);
                gpui::EntityInputHandler::replace_text_in_range(st, None, " edited", window, cx);
            });
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.chat.inputs[&key].0.clone();
            assert_eq!(input.read(cx).value().as_ref(), "second prompt edited");
            assert!(
                !s.chat.history_cursor.contains_key(&key),
                "editing a recalled prompt must reset history_cursor"
            );
            assert!(
                !s.chat.history_saved_draft.contains_key(&key),
                "editing a recalled prompt must clear history_saved_draft"
            );
            // Down must not wipe the edited draft.
            assert!(!s.step_chat_prompt_history(&key, 1, window, cx));
            assert_eq!(input.read(cx).value().as_ref(), "second prompt edited");

            // Up saves the edited draft and Down restores it intact.
            assert!(s.step_chat_prompt_history(&key, -1, window, cx));
            assert_eq!(input.read(cx).value().as_ref(), "second prompt");
            assert!(s.step_chat_prompt_history(&key, 1, window, cx));
            assert_eq!(input.read(cx).value().as_ref(), "second prompt edited");

            // (b) Step back to multiline prompt and move cursor to line 2: Up must NOT step history.
            input.update(cx, |st, cx| st.set_value(String::new(), window, cx));
            s.chat.history_cursor.remove(&key);
            s.chat.history_saved_draft.remove(&key);
            assert!(s.step_chat_prompt_history(&key, -1, window, cx));
            assert!(s.step_chat_prompt_history(&key, -1, window, cx));
            assert_eq!(input.read(cx).value().as_ref(), "line one\nline two");
            assert_eq!(s.chat.history_cursor.get(&key), Some(&0));

            input.update(cx, |st, cx| {
                st.set_cursor_position(gpui_component::input::Position::new(1, 3), window, cx);
            });
            assert!(
                !s.step_chat_prompt_history(&key, -1, window, cx),
                "pressing Up on line 2 of a recalled multiline prompt must not step history"
            );
            assert_eq!(input.read(cx).value().as_ref(), "line one\nline two");
        });
    });
}

/// SHELL-6: Escape from composer or find bar Prev/Next button closes `chat-find-bar` without
/// interrupting a Working agent turn, and a second Escape interrupts the turn.
#[gpui::test]
fn chat_find_bar_escape_from_composer_and_find_button_closes_find_before_interrupting(
    cx: &mut TestAppContext,
) {
    use std::sync::{Arc, Mutex};

    let (shell, cx) = fixture(
        cx,
        "chat-shell6-find-escape-working",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Alpha Needle Beta".into(),
            ..Default::default()
        }],
    );
    let key = local_key(SESSION);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let captured = Arc::clone(&sent);

    set_phase2b_session_state(
        &shell,
        cx,
        krill_proto::control::AgentState::Working,
        SESSION.0,
    );
    shell.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        s.chat.send_input = Some(Box::new(move |bytes| {
            captured.lock().unwrap().push(bytes);
            true
        }));
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    // Case A: Find bar open, focus moved into composer -> 1st Escape closes find bar, 2nd interrupts.
    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-find-bar").is_some());
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.focus(window, cx));
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-find-bar").is_none(),
        "Escape from composer must dismiss open chat-find-bar"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "first Escape closing chat-find-bar must not interrupt Working agent"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"\x1b".to_vec()],
        "second Escape after closing chat-find-bar must interrupt Working agent"
    );

    // Case B: Find bar open with a match, focus on `chat-find-prev` button -> 1st Escape closes find,
    // 2nd Escape interrupts Working agent.
    sent.lock().unwrap().clear();
    shell.update(cx, |s, _| {
        s.chat.stop_cooldown.remove(&key);
    });
    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-find-bar").is_some());
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let find = &s.chat.finds[&key];
            find.input.update(cx, |st, cx| {
                st.focus(window, cx);
                gpui::EntityInputHandler::replace_text_in_range(st, None, "Needle", window, cx);
            });
        });
    });
    cx.run_until_parked();
    // Advance focus from find input onto `chat-find-prev` button.
    cx.update(gpui::Window::focus_next);
    cx.run_until_parked();
    cx.update(|window, cx| {
        let find_input = shell.read(cx).chat.finds[&key].input.clone();
        assert!(
            !find_input.read(cx).focus_handle(cx).is_focused(window),
            "focus must have moved off chat-find input onto chat-find-prev button"
        );
    });

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-find-bar").is_none(),
        "Escape while chat-find-prev button has focus must close chat-find-bar"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "closing chat-find-bar from find button must not interrupt Working agent"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"\x1b".to_vec()],
        "second Escape after closing chat-find-bar from find button must interrupt Working agent"
    );
}

#[gpui::test]
fn question_other_input_click_retains_focus_and_accepts_typed_answer(cx: &mut TestAppContext) {
    use std::sync::{Arc, Mutex};

    let (shell, cx) = open(cx, state_path("chat-question-other-focus"));
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let captured = Arc::clone(&sent);
    set_phase2b_session_state(
        &shell,
        cx,
        krill_proto::control::AgentState::Waiting,
        SESSION.0,
    );

    let (q_pane, other_pane) = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        let q_pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, q_pane, SESSION, cx);
        s.layout.set_session(q_pane, SESSION);
        s.layout.set_chat_view(q_pane, true);
        s.chat.send_input = Some(Box::new(move |bytes| {
            captured.lock().unwrap().push(bytes);
            true
        }));
        inject_phase2b_screen(
            s,
            q_pane,
            "Pick an approach\n❯ 1. Fast\n  2. Other\nType something.",
            cx,
        );
        s.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Question,
                tool_id: "q-other-focus".into(),
                title: "Approach".into(),
                text: "Pick an approach".into(),
                options: vec![
                    krill_proto::agent_history::ChatQuestionOption {
                        label: "Fast".into(),
                        description: String::new(),
                    },
                    krill_proto::agent_history::ChatQuestionOption {
                        label: "Other".into(),
                        description: String::new(),
                    },
                ],
                ..Default::default()
            }]),
        );
        // Split and focus the sibling pane so `q_pane` starts unfocused.
        s.layout.split(krill_app_core::layout::Axis::Horizontal);
        let other_pane = s.layout.focused().unwrap();
        s.layout.focus(other_pane);
        cx.notify();
        (q_pane, other_pane)
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.layout.focused()),
        Some(other_pane)
    );

    // Empty Other submit button is disabled and sends nothing when clicked.
    let submit_bounds = cx
        .debug_bounds("chat-question-other-submit")
        .expect("question Other submit button must render");
    cx.simulate_click(submit_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        sent.lock().unwrap().is_empty(),
        "empty Other submit button must be disabled and send nothing"
    );

    // Clicking the Other input box focuses the pane AND keeps keyboard focus inside `other_input`
    // (not stolen back by `desktop-chat-overlay`).
    let input_bounds = cx
        .debug_bounds("chat-question-other-input")
        .expect("question Other input wrapper must render");
    cx.simulate_click(input_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    cx.update(|window, cx| {
        let s = shell.read(cx);
        assert_eq!(
            s.layout.focused(),
            Some(q_pane),
            "clicking Other input in unfocused split pane must focus that pane"
        );
        let other_input = s
            .chat
            .question_other_inputs
            .values()
            .next()
            .expect("question Other InputState must exist");
        assert!(
            other_input.read(cx).focus_handle(cx).is_focused(window),
            "desktop-chat-overlay must not steal focus away from question Other input"
        );
        assert!(
            s.chat_pane_has_focus(q_pane, window, cx),
            "chat_pane_has_focus must treat focused question Other input as focused pane"
        );
    });

    // Typing directly into the clicked input works without needing a programmatic focus workaround.
    cx.simulate_input("custom plan");
    cx.run_until_parked();
    let typed = shell.read_with(cx, |s, cx| {
        s.chat
            .question_other_inputs
            .values()
            .next()
            .unwrap()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(typed, "custom plan");

    // Clicking the now-enabled submit button sends the custom answer.
    let submit_bounds = cx
        .debug_bounds("chat-question-other-submit")
        .expect("question Other submit button");
    cx.simulate_click(submit_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        !sent.lock().unwrap().is_empty(),
        "submitting non-empty Other answer must send bytes to session"
    );
}

#[gpui::test]
fn model_picker_enter_escape_and_ime_do_not_submit_draft_or_strand_focus(cx: &mut TestAppContext) {
    use std::sync::{Arc, Mutex};

    let (shell, cx) = fixture(cx, "chat-model-picker-keys-ime", Vec::new());
    let key = local_key(SESSION);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let captured = Arc::clone(&sent);

    shell.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, SESSION, cx);
        s.chat.send_input = Some(Box::new(move |bytes| {
            captured.lock().unwrap().push(bytes);
            true
        }));
    });
    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| {
                st.set_value("unfinished draft", window, cx);
                st.focus(window, cx);
            });
        });
    });
    cx.run_until_parked();

    // Open model picker; focus moves into search_input.
    let model_btn = cx
        .debug_bounds("chat-composer-model")
        .expect("model picker trigger button");
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());

    // Type a query that matches 0 models, then press Enter and Cmd+Enter:
    // neither may leak into `inner_card` and submit the unfinished main draft.
    cx.simulate_input("zzz-no-match-xyz");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();

    assert!(
        sent.lock().unwrap().is_empty(),
        "Enter / Cmd+Enter inside model picker search must NOT submit unfinished composer draft"
    );
    shell.read_with(cx, |s, cx| {
        assert!(
            s.chat.pending_prompts.get(&key).is_none_or(Vec::is_empty),
            "pending prompts must stay empty when pressing Enter in model picker"
        );
        let draft = s.chat.inputs[&key].0.read(cx).value().to_string();
        assert_eq!(draft, "unfinished draft");
    });

    // Active IME composition in model picker search must block both Enter and Escape from
    // closing or dismissing the popover.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let search = s
                .chat
                .composer_popover
                .get(&key)
                .and_then(|p| p.search_input.clone())
                .expect("model picker search input must exist");
            search.update(cx, |st, cx| {
                gpui::EntityInputHandler::replace_and_mark_text_in_range(
                    st, None, "한", None, window, cx,
                );
            });
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-model-picker").is_some(),
        "Escape during IME composition in model picker search must NOT dismiss the popover"
    );

    // After IME finishes, Escape closes the model picker AND restores focus to the main composer.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let search = s
                .chat
                .composer_popover
                .get(&key)
                .and_then(|p| p.search_input.clone())
                .unwrap();
            search.update(cx, |st, cx| {
                gpui::EntityInputHandler::unmark_text(st, window, cx);
            });
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("chat-model-picker").is_none(),
        "Escape after IME commit must close model picker"
    );
    cx.update(|window, cx| {
        let input = shell.read(cx).chat.inputs[&key].0.clone();
        assert!(
            input.read(cx).focus_handle(cx).is_focused(window),
            "closing model picker via Escape must restore keyboard focus to main composer"
        );
    });
}

/// CHAT-4: A transient `bound == false, reset == false` poll on the same host must NOT wipe an
/// already-loaded transcript.
#[gpui::test]
fn chat4_transient_unbound_poll_preserves_loaded_transcript(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat4-transient-unbound",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "preserved user".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "preserved answer".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);
    shell.update(cx, |s, _| {
        assert!(s.chat.logs[&key].bound);
        assert_eq!(s.chat.logs[&key].items.len(), 2);
        let prev_epoch = s.chat.logs[&key].epoch;
        s.apply_chat_poll_for_host(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: String::new(),
                transcript_path: String::new(),
                next_offset: 0,
                reset: false,
                bound: false,
                items: Vec::new(),
                context_usage: None,
            },
            None,
        );
        let log = &s.chat.logs[&key];
        assert!(
            log.bound,
            "CHAT-4: transient unbound poll must keep log.bound"
        );
        assert_eq!(log.epoch, prev_epoch, "must not call reset_transcript()");
        assert_eq!(
            log.items.len(),
            2,
            "loaded transcript must stay visible across transient unbound poll"
        );
    });
}

/// CHAT-5: Rebinding a hidden tab's session (`rebind_chat_session`) must preserve chat logs,
/// composer drafts, pending prompts, and scoped `open_memory_notes`.
#[gpui::test]
fn chat5_hidden_tab_rebind_preserves_logs_drafts_pending_and_memory_notes(cx: &mut TestAppContext) {
    use krill_app_core::layout::Layout;

    let (shell, cx) = fixture(
        cx,
        "chat5-hidden-rebind",
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "carried message".into(),
            ..Default::default()
        }],
    );
    let old_sid = SESSION;
    let new_sid = SessionId(9991);
    let old_key = local_key(old_sid);
    let new_key = local_key(new_sid);

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            let input = s.ensure_chat_input(old_key.clone(), window, cx);
            input.update(cx, |st, cx| st.set_value("unsent draft", window, cx));
            s.chat
                .pending_prompts
                .entry(old_key.clone())
                .or_default()
                .push(PendingChatPrompt {
                    id: 11,
                    origin_item: 1,
                    submitted_payload: "in-flight".into(),
                    display_text: "in-flight".into(),
                    attachments: Vec::new(),
                    status: PendingStatus::Queued,
                    submitted_at_ms: 0,
                });
            s.chat.open_memory_notes.insert((old_key.clone(), 42_000));
            // Hide tab 0 by opening tab 1.
            s.change(true, cx, Layout::new_tab);
            let rebound =
                s.layout
                    .rebind_session(&krill_app_core::hosts::HostId::Local, old_sid, new_sid);
            assert!(rebound.contains(&pane));
            s.rebind_chat_session(
                &krill_app_core::hosts::HostId::Local,
                old_sid,
                new_sid,
                &rebound,
            );
            s.on_chat_session_rebound(&krill_app_core::hosts::HostId::Local, old_sid, new_sid, cx);
        });
    });

    shell.read_with(cx, |s, cx| {
        assert!(!s.chat.logs.contains_key(&old_key));
        assert_eq!(s.chat.logs[&new_key].items.len(), 1);
        assert_eq!(
            s.chat.inputs[&new_key].0.read(cx).value().as_ref(),
            "unsent draft"
        );
        assert_eq!(s.chat.pending_prompts[&new_key].len(), 1);
        assert!(
            s.chat
                .open_memory_notes
                .contains(&(new_key.clone(), 42_000))
        );
        assert!(!s.chat.open_memory_notes.contains(&(old_key, 42_000)));
    });
}

/// CHAT-7: Re-entering an existing bot chat tab (`open_session_on`) must queue composer focus
/// (`ChatFocus::Composer`) instead of stealing focus to the hidden terminal `self.focus`.
#[gpui::test]
fn chat7_reentering_existing_bot_chat_focuses_composer_not_terminal(cx: &mut TestAppContext) {
    use krill_app_core::layout::Layout;

    let (shell, cx) = fixture(cx, "chat7-reenter-focus", Vec::new());
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            // Leave the chat tab to another tab.
            s.change(true, cx, Layout::new_tab);
            // Re-enter the existing chat session via `open_session_on`.
            s.open_session_on(krill_app_core::hosts::HostId::Local, SESSION, cx);
            assert!(
                matches!(&s.chat.focus_pending, Some(ChatFocus::Composer(k)) if *k == key),
                "re-entering an existing chat tab must queue ChatFocus::Composer"
            );
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let input = shell.read(cx).chat.inputs.get(&key).map(|(e, _)| e.clone());
        assert!(
            input
                .as_ref()
                .is_some_and(|inp| inp.read(cx).focus_handle(cx).is_focused(window)),
            "Chat composer must receive actual window focus after re-entry"
        );
    });
}

/// CHAT-8: Paused bots and Exited sessions must block `submit_chat_prompt_with_mode` without
/// clearing the composer draft, and an Exited bot session must show a Resume CTA banner.
#[gpui::test]
fn chat8_paused_and_exited_sessions_block_submit_preserve_draft_and_show_exited_banner(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse};
    use std::sync::{Arc, Mutex};

    struct StaticSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StaticSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(
        cx,
        "chat8-paused-exited",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "prior user turn".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "prior assistant turn".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_ref = Arc::clone(&sent);
    let started: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let started_ref = Arc::clone(&started);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        if let BotRpcRequest::StartBotSession { bot_id, .. } = inner {
            started_ref.lock().unwrap().push(bot_id.as_str().to_owned());
            return Ok(BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(9988),
                pid: 7777,
            });
        }
        Ok(BotRpcResponse::Ok)
    });

    // 1. Paused bot blocks submit, retry_assistant_turn, and retry_pending_chat_prompt without
    //    clearing draft, attachments, side_chat_mode, or dispatching.
    let initial_pane = cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                sent_ref.lock().unwrap().push(bytes);
                true
            }));
            s.bot_rpc_override = Some(rpc);
            s.sidebar_bots = vec![bot_for(SESSION, true)];
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.set_value("keep paused draft", window, cx));
            s.chat
                .side_chat_mode
                .insert(key.clone(), side_chat::SideChatPrefix::btw());
            s.chat
                .pending_prompts
                .entry(key.clone())
                .or_default()
                .push(PendingChatPrompt {
                    id: 901,
                    origin_item: 0,
                    submitted_payload: "review me".into(),
                    display_text: "review me".into(),
                    attachments: Vec::new(),
                    status: PendingStatus::ReviewRequired,
                    submitted_at_ms: 0,
                });
            s.submit_chat_prompt(&key, window, cx);
            let base = s.chat.logs[&key].base_index;
            s.retry_assistant_turn(&key, base + 1, window, cx);
            s.retry_pending_chat_prompt(&key, 901, window, cx);
            assert_eq!(
                input.read(cx).value().as_ref(),
                "keep paused draft",
                "paused bot must not clear or submit composer draft on submit/retry"
            );
            assert!(
                s.chat.side_chat_mode.contains_key(&key),
                "blocked retry_assistant_turn must not wipe composer modes"
            );
            assert_eq!(
                s.chat.pending_prompts[&key][0].status,
                PendingStatus::ReviewRequired,
                "blocked retry_pending_chat_prompt must not transition or dispatch"
            );
            assert_eq!(
                s.chat_submit_blocked_reason(&key, cx),
                Some(ChatSubmitBlock::PausedBot)
            );
            assert!(
                s.notice.is_none(),
                "blocked paused submit must rely on the paused banner instead of popping a top-right toast over its Resume CTA"
            );
            s.chat.side_chat_mode.remove(&key);
            s.chat.pending_prompts.remove(&key);
            pane
        })
    });
    assert!(sent.lock().unwrap().is_empty());

    // 2. Exited session WITHOUT Bot RPC still blocks submission and preserves the draft,
    //    while an active (unpaused) exited bot WITH Bot RPC unblocks `SendBotChatPrompt` auto-resume
    //    (`S-02`) AND still renders `chat-bot-exited-banner` whose Resume replaces Home in place
    //    (preserving unsent draft + updating `rebind_bot_session_ui`).
    let saved_rpc = cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let mut b = bot_for(SESSION, false);
            b.sessions[0].live = false;
            s.sidebar_bots = vec![b];
            let snap = krill_app_core::sidebar::Snapshot {
                sessions: vec![krill_app_core::sidebar::Session {
                    id: SESSION,
                    status: krill_proto::control::AgentStatus {
                        state: krill_proto::control::AgentState::Exited,
                        agent: "claude".into(),
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                trees: std::collections::BTreeMap::new(),
            };
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(StaticSource(snap)), cx);
            });
            let rpc_backup = s.bot_rpc_override.take();
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |st, cx| st.set_value("keep exited draft", window, cx));
            s.submit_chat_prompt(&key, window, cx);
            assert_eq!(
                input.read(cx).value().as_ref(),
                "keep exited draft",
                "exited session without Bot RPC must not clear or submit composer draft"
            );
            assert_eq!(
                s.chat_submit_blocked_reason(&key, cx),
                Some(ChatSubmitBlock::ExitedSession)
            );
            // Restore Bot RPC: S-02 unblocks composer for `SendBotChatPrompt` auto-resume.
            s.bot_rpc_override = rpc_backup.clone();
            assert_eq!(
                s.chat_submit_blocked_reason(&key, cx),
                None,
                "S-02: non-paused exited bot with Bot RPC must allow SendBotChatPrompt auto-resume"
            );
            cx.notify();
            rpc_backup
        })
    });
    let _ = saved_rpc;
    cx.run_until_parked();
    assert!(
        !shell.read_with(cx, Shell::has_notifications),
        "no top-right toast should occlude chat-bot-exited-resume"
    );
    assert!(
        cx.debug_bounds("chat-bot-exited-banner").is_some(),
        "exited bot session must render chat-bot-exited-banner"
    );
    let resume_btn = cx
        .debug_bounds("chat-bot-exited-resume")
        .expect("chat-bot-exited-resume CTA must render");
    cx.simulate_click(resume_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(started.lock().unwrap().len(), 1);
    shell.read_with(cx, |s, cx| {
        assert_eq!(
            s.layout.tabs().len(),
            1,
            "CHAT-8: clicking Exited Resume must replace the exited pane in place without opening a duplicate tab"
        );
        assert_eq!(
            s.layout.session(initial_pane),
            Some(SessionId(9988)),
            "exited pane must rebind in place to the resumed session"
        );
        let new_key = local_key(SessionId(9988));
        assert_eq!(
            s.chat.inputs[&new_key].0.read(cx).value().as_ref(),
            "keep exited draft",
            "unsent draft in exited pane must carry over into the resumed session"
        );
        assert!(
            s.sidebar_bots[0]
                .sessions
                .iter()
                .filter(|sess| sess.session_id == SessionId(9988))
                .count()
                == 1,
            "S-02: rebind_bot_session_ui must not duplicate resumed session entries"
        );
    });

    // 3. S-02: Dormant secondary (`BotSessionKind::Chat`) bot session resumes via specific-session
    //    `resume_bot_chat_session_in_pane_on` (never calling `StartBotSession` or hijacking Home).
    let secondary_sid = SessionId(4455);
    let secondary_resumed: Arc<Mutex<Vec<SessionId>>> = Arc::new(Mutex::new(Vec::new()));
    let secondary_resumed_ref = Arc::clone(&secondary_resumed);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let mut b = bot_for(SessionId(9988), false);
            b.sessions.push(krill_proto::bots::BotSessionSummary {
                session_id: secondary_sid,
                bot_id: b.id.clone(),
                link_id: None,
                pid: 0,
                live: false,
                working: false,
                label: "Secondary Task".into(),
                created_at_ms: 2_000,
                kind: krill_proto::bots::BotSessionKind::Chat,
                last_error: None,
                last_message: None,
                last_activity_at_ms: 0,
                engine_mode: krill_proto::bots::BotEngineMode::Pty,
                lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                active_agent_id: None,
                staged_agent_id: None,
            });
            s.sidebar_bots = vec![b];
            s.bot_ui.resume_bot_session_override = Some(Arc::new(move |_host, old| {
                secondary_resumed_ref.lock().unwrap().push(old);
                Ok(SessionId(4466))
            }));
            s.change(true, cx, |l| l.set_session(initial_pane, secondary_sid));
            s.set_pane_chat_view(initial_pane, true, cx);
            attach_live_test_pane(s, initial_pane, secondary_sid, cx);
            let sec_key = local_key(secondary_sid);
            s.chat.logs.entry(sec_key.clone()).or_default();
            let input = s.ensure_chat_input(sec_key, window, cx);
            input.update(cx, |st, cx| st.set_value("secondary draft", window, cx));
            cx.notify();
        });
    });
    cx.run_until_parked();
    let sec_resume_btn = cx
        .debug_bounds("chat-bot-exited-resume")
        .expect("secondary exited chat must render chat-bot-exited-resume");
    cx.simulate_click(sec_resume_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        started.lock().unwrap().len(),
        1,
        "S-02: secondary chat Resume must NOT invoke StartBotSession"
    );
    assert_eq!(
        secondary_resumed.lock().unwrap().as_slice(),
        &[secondary_sid],
        "S-02: secondary chat Resume must resume the exact secondary session ID"
    );
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.layout.session(initial_pane), Some(SessionId(4466)));
        assert_eq!(
            s.chat.inputs[&local_key(SessionId(4466))]
                .0
                .read(cx)
                .value()
                .as_ref(),
            "secondary draft",
            "S-02: secondary chat Resume must preserve draft on rebound session"
        );
    });
}

/// CHAT-9: `apply_chat_tail` keeps `seeded == false` on unbound non-cleared polls, rebases all
/// absolute-index-keyed structures to `CHAT_BASE_ORIGIN` when binding, and preserves
/// `queued_prompts` without duplicating rows on same-binding tail refreshes.
#[gpui::test]
fn chat9_apply_chat_tail_rebases_indices_preserves_queued_and_stays_unseeded_unbound(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(cx, "chat9-tail-rebase", Vec::new());
    let key = local_key(SESSION);
    let now = std::time::Instant::now();

    shell.update(cx, |s, _| {
        let log = s.chat.logs.entry(key.clone()).or_default();
        log.bound = false;
        log.seeded = false;
        log.base_index = 0;
        log.items.clear();

        // 1. Unbound poll with no `cleared_at_ms` must NOT set `seeded = true`.
        s.apply_chat_tail(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPage {
                snapshot: ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: String::new(),
                    transcript_path: String::new(),
                    next_offset: 0,
                    reset: false,
                    bound: false,
                    items: Vec::new(),
                    context_usage: None,
                },
                start: 0,
                has_earlier: false,
                cleared_at_ms: None,
            },
            None,
            krill_proto::control::AgentState::Unknown,
            now,
        );
        assert!(
            !s.chat.logs[&key].seeded,
            "CHAT-9: unbound poll without cleared_at_ms must keep seeded = false"
        );

        // Seed pre-bind index structures at base 0 and a pending prompt.
        let log = s.chat.logs.get_mut(&key).unwrap();
        let epoch = log.epoch;
        log.expanded_runs.insert(1);
        log.expanded_steps.insert(2);
        log.expanded_user_messages.insert(0);
        log.expanded_notices.insert(3);
        log.wrapped_code.insert((1, 0));
        log.consumed_user_indices.insert(0);
        log.observed_user_at_ms.insert(0, 12345);
        log.answered.insert("tool-1:2".into());
        log.submissions
            .insert("tool-1:2".into(), Submission::Confirmed);
        log.multi_selected
            .insert("tool-2:3".into(), [0usize].into_iter().collect());
        log.unread_from = Some(1);
        log.set_turn_fold(Some((false, true)));
        log.toggle_turn(0);
        s.chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id: 55,
                origin_item: 0,
                submitted_payload: "waiting".into(),
                display_text: "waiting".into(),
                attachments: Vec::new(),
                status: PendingStatus::Queued,
                submitted_at_ms: 0,
            });
        s.chat.pending_epochs.insert((key.clone(), 55), epoch);

        // 2. Bound tail poll rebases everything to CHAT_BASE_ORIGIN.
        s.apply_chat_tail(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPage {
                snapshot: ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "sid-9".into(),
                    transcript_path: "/tmp/sid-9.jsonl".into(),
                    next_offset: 100,
                    reset: false,
                    bound: true,
                    items: vec![ChatItem {
                        kind: ChatItemKind::User,
                        text: "hello".into(),
                        ..Default::default()
                    }],
                    context_usage: None,
                },
                start: 50,
                has_earlier: true,
                cleared_at_ms: None,
            },
            None,
            krill_proto::control::AgentState::Waiting,
            now,
        );
        let log = &s.chat.logs[&key];
        assert!(log.seeded);
        assert_eq!(log.base_index, CHAT_BASE_ORIGIN);
        assert!(log.expanded_runs.contains(&(CHAT_BASE_ORIGIN + 1)));
        assert!(log.expanded_steps.contains(&(CHAT_BASE_ORIGIN + 2)));
        assert!(log.expanded_user_messages.contains(&CHAT_BASE_ORIGIN));
        assert!(log.expanded_notices.contains(&(CHAT_BASE_ORIGIN + 3)));
        assert!(log.wrapped_code.contains(&(CHAT_BASE_ORIGIN + 1, 0)));
        assert!(log.consumed_user_indices.contains(&CHAT_BASE_ORIGIN));
        assert_eq!(log.observed_user_at_ms.get(&CHAT_BASE_ORIGIN), Some(&12345));
        assert!(
            log.answered
                .contains(&format!("tool-1:{}", CHAT_BASE_ORIGIN + 2))
        );
        assert!(
            log.submissions
                .contains_key(&format!("tool-1:{}", CHAT_BASE_ORIGIN + 2))
        );
        assert!(
            log.multi_selected
                .contains_key(&format!("tool-2:{}", CHAT_BASE_ORIGIN + 3))
        );
        assert_eq!(log.unread_from, Some(CHAT_BASE_ORIGIN + 1));
        assert!(
            log.turn_fold
                .as_ref()
                .unwrap()
                .expanded
                .contains(&CHAT_BASE_ORIGIN)
        );
        assert_eq!(
            s.chat.pending_prompts[&key][0].origin_item,
            CHAT_BASE_ORIGIN
        );

        // 3. Same-binding tail refresh preserves `queued_prompts` without duplicating items.
        let log = s.chat.logs.get_mut(&key).unwrap();
        log.queued_prompts.push_back(QueuedChatPrompt {
            id: 7,
            display_text: "queued follow-up".into(),
            submitted_payload: "queued follow-up".into(),
            attachments: Vec::new(),
        });
        s.apply_chat_tail(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPage {
                snapshot: ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "sid-9".into(),
                    transcript_path: "/tmp/sid-9.jsonl".into(),
                    next_offset: 100,
                    reset: false,
                    bound: true,
                    items: vec![ChatItem {
                        kind: ChatItemKind::User,
                        text: "hello".into(),
                        ..Default::default()
                    }],
                    context_usage: None,
                },
                start: 50,
                has_earlier: true,
                cleared_at_ms: None,
            },
            None,
            krill_proto::control::AgentState::Waiting,
            now,
        );
        let log = &s.chat.logs[&key];
        assert_eq!(
            log.items.len(),
            1,
            "same-binding tail refresh must not duplicate items"
        );
        assert_eq!(
            log.queued_prompts.len(),
            1,
            "same-binding tail refresh must preserve queued_prompts"
        );
    });
}

/// CHAT-11: `retry_assistant_turn`, `reuse_chat_prompt`, and `execute_chat_clear` must clear
/// leaked `side_chat_mode`, `editing_queued*`, and (on retry) `draft_attachments`/`image_tokens`.
#[gpui::test]
fn chat11_retry_reuse_and_clear_reset_stale_composer_modes_and_attachments(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(
        cx,
        "chat11-clean-modes",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "original prompt".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "bad answer".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            // 1. `reuse_chat_prompt` clears `side_chat_mode` and `editing_queued*`.
            s.chat
                .side_chat_mode
                .insert(key.clone(), side_chat::SideChatPrefix::btw());
            s.chat.editing_queued.insert(key.clone());
            s.chat.editing_queued_pos.insert(key.clone(), 0);
            s.chat
                .editing_queued_saved_draft
                .insert(key.clone(), ("saved".into(), Vec::new()));
            s.reuse_chat_prompt(&key, "reused text", window, cx);
            assert!(!s.chat.side_chat_mode.contains_key(&key));
            assert!(!s.chat.editing_queued.contains(&key));
            assert!(!s.chat.editing_queued_pos.contains_key(&key));
            assert!(!s.chat.editing_queued_saved_draft.contains_key(&key));

            // 2. `retry_assistant_turn` clears modes + draft_attachments + image_tokens.
            s.chat
                .side_chat_mode
                .insert(key.clone(), side_chat::SideChatPrefix::btw());
            s.chat.editing_queued.insert(key.clone());
            s.chat.draft_attachments.insert(
                key.clone(),
                vec![DraftAttachment {
                    path: std::path::PathBuf::from("/tmp/stale.png"),
                    preview_path: None,
                    display_name: "stale.png".into(),
                    byte_len: 12,
                    is_image: true,
                }],
            );
            s.chat
                .image_tokens
                .entry(key.clone())
                .or_default()
                .insert("[Image #1]".into());
            let base = s.chat.logs[&key].base_index;
            s.retry_assistant_turn(&key, base + 1, window, cx);
            assert!(!s.chat.side_chat_mode.contains_key(&key));
            assert!(!s.chat.editing_queued.contains(&key));
            assert!(!s.chat.draft_attachments.contains_key(&key));
            assert!(!s.chat.image_tokens.contains_key(&key));

            // 3. `execute_chat_clear` clears editing_queued* and prompt_error_messages.
            s.chat.editing_queued_pos.insert(key.clone(), 0);
            s.chat
                .editing_queued_saved_draft
                .insert(key.clone(), ("saved".into(), Vec::new()));
            s.chat
                .prompt_error_messages
                .insert(key.clone(), "old error".into());
            s.execute_chat_clear(&key, pane, Some(window), cx);
            assert!(!s.chat.editing_queued_pos.contains_key(&key));
            assert!(!s.chat.editing_queued_saved_draft.contains_key(&key));
            assert!(!s.chat.prompt_error_messages.contains_key(&key));
        });
    });
}

/// CHAT-14 (1:1 Chat): Split panes both in Chat view render with pane-scoped GPUI element IDs
/// without duplicate ID collisions while keeping `.debug_selector(...)` intact.
#[gpui::test]
fn chat14_split_pane_1on1_chat_renders_without_id_collisions(cx: &mut TestAppContext) {
    use krill_app_core::layout::Axis;

    let (shell, cx) = fixture(
        cx,
        "chat14-split-1on1",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "split pane body".into(),
            ..Default::default()
        }],
    );
    let sid2 = SessionId(992);
    shell.update(cx, |s, cx| {
        s.layout.split(Axis::Horizontal);
        let p2 = s.layout.focused().unwrap();
        s.layout.set_session(p2, sid2);
        s.set_pane_chat_view(p2, true, cx);
        s.apply_chat_poll_for_host(
            sid2,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "s2".into(),
                transcript_path: "/tmp/s2.jsonl".into(),
                next_offset: 10,
                reset: false,
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "second pane body".into(),
                    ..Default::default()
                }],
                context_usage: None,
            },
            None,
        );
        s.chat.poll_failed.insert(local_key(SESSION));
        s.chat.poll_failed.insert(local_key(sid2));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-composer").is_some());
    assert!(cx.debug_bounds("chat-poll-error").is_some());
}

/// CHAT-16: Home banner and compact Home pill share the exact `360px` width threshold so no dead
/// zone exists between 280px and 360px.
#[gpui::test]
fn chat16_home_banner_and_pill_share_consistent_width_threshold(cx: &mut TestAppContext) {
    assert_eq!(Shell::HOME_BANNER_MIN_WIDTH, gpui::px(360.));
    let (shell, cx) = fixture(
        cx,
        "chat16-home-banner-width",
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "hi".into(),
            ..Default::default()
        }],
    );
    shell.update(cx, |s, cx| {
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        cx.notify();
    });
    // Narrow window (< 360px pane width) hides banner cleanly without dead zone.
    cx.simulate_resize(gpui::size(gpui::px(320.), gpui::px(600.)));
    cx.run_until_parked();
    shell.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-bot-home-banner").is_none());
}

/// CHAT-17: Chat Find input and Model Picker search input synchronize their placeholder when the
/// locale switches between EN and KO.
#[gpui::test]
fn chat17_chat_find_and_model_picker_sync_placeholders_on_locale_change(cx: &mut TestAppContext) {
    use krill_ui::i18n::{self, Language};

    let (shell, cx) = fixture(
        cx,
        "chat17-locale-placeholders",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "hello world".into(),
            ..Default::default()
        }],
    );
    let key = local_key(SESSION);
    let prev = i18n::language();
    cx.update(|_, cx| i18n::set_language(Language::En, cx));

    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            s.toggle_chat_find(window, cx);
            s.toggle_chat_model_picker(&key, Some(window), cx);
        });
    });
    cx.run_until_parked();

    // Switch locale to Korean and trigger a re-render.
    cx.update(|_, cx| i18n::set_language(Language::Ko, cx));
    shell.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    shell.read_with(cx, |s, cx| {
        let find_ph = s.chat.finds[&key]
            .input
            .read(cx)
            .presentation()
            .placeholder()
            .to_string();
        assert_eq!(
            find_ph,
            ctext::FIND_PLACEHOLDER.get(),
            "Chat Find placeholder must update on locale switch"
        );
        if let Some(pop) = s.chat.composer_popover.get(&key)
            && let Some(search) = pop.search_input.as_ref()
        {
            assert_eq!(
                search.read(cx).presentation().placeholder().as_ref(),
                ctext::PICKER_MODEL_SEARCH_PLACEHOLDER.get(),
                "Model Picker search placeholder must update on locale switch"
            );
        }
    });

    cx.update(|_, cx| i18n::set_language(prev, cx));
}

/// CHAT-19: `open_memory_notes` is scoped by `(ChatKey, at_ms)` so toggling a memory note in one
/// chat never leaks into another chat sharing the same timestamp.
#[gpui::test]
fn chat19_open_memory_notes_are_scoped_per_chat_key(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat19-memory-note-scope", Vec::new());
    let key_a = local_key(SESSION);
    let key_b = local_key(SessionId(995));
    let ts = 1_700_000_123_456u64;

    shell.update(cx, |s, _| {
        s.chat.open_memory_notes.insert((key_a.clone(), ts));
        assert!(s.chat.open_memory_notes.contains(&(key_a.clone(), ts)));
        assert!(
            !s.chat.open_memory_notes.contains(&(key_b.clone(), ts)),
            "memory note expansion must not bleed across sessions with the same timestamp"
        );
        // Resetting session A must clear only session A's open_memory_notes.
        s.chat.open_memory_notes.insert((key_b.clone(), ts));
        s.apply_chat_poll_for_host(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "new-sid".into(),
                transcript_path: "/tmp/new.jsonl".into(),
                next_offset: 0,
                reset: true,
                bound: true,
                items: Vec::new(),
                context_usage: None,
            },
            None,
        );
        assert!(!s.chat.open_memory_notes.contains(&(key_a, ts)));
        assert!(
            s.chat.open_memory_notes.contains(&(key_b, ts)),
            "resetting session A must not clear session B's open memory notes"
        );
    });
}

/// CHAT-20: Headerless fenced code blocks render cleanly with floating wrap/copy controls and
/// right-padding clearance.
#[gpui::test]
fn chat20_headerless_code_block_renders_with_floating_controls(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat20-headerless-code",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "```\nvery_long_first_line_token_that_should_not_hide_behind_copy_button()\n```"
                .into(),
            ..Default::default()
        }],
    );
    let _ = shell;
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-copy-code").is_some(),
        "headerless code block must render floating copy button"
    );
    assert!(
        cx.debug_bounds("chat-wrap-code").is_some(),
        "headerless code block must render floating wrap button"
    );
}

/// CHAT-21: Scheduled run `Copy instructions` writes to clipboard, shows transient `COPIED`
/// feedback via `copied_scheduled`, and clears after 1500ms.
#[gpui::test]
fn chat21_scheduled_run_copy_instructions_sets_copied_feedback_and_resets(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat21-scheduled-copy", Vec::new());
    let key = local_key(SESSION);

    shell.update(cx, |s, cx| {
        s.copy_chat_scheduled_instructions(key.clone(), 0, "run daily digest", cx);
        assert!(
            s.chat
                .copied_scheduled
                .as_ref()
                .is_some_and(|(k, idx)| *k == key && *idx == 0),
            "copy_chat_scheduled_instructions must set transient copied_scheduled state"
        );
    });
    cx.executor().advance_clock(Duration::from_millis(1600));
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat.copied_scheduled.is_none(),
            "copied_scheduled feedback must reset after 1500ms"
        );
    });
}

#[gpui::test]
fn queued_pending_card_renders_dismiss_button_and_dismisses_cleanly(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-queued-dismiss-ui", vec![]);
    let key = local_key(SESSION);

    cx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.chat.pending_prompts.insert(
                key.clone(),
                vec![super::PendingChatPrompt {
                    id: 91,
                    origin_item: 0,
                    submitted_payload: "stuck queued prompt".into(),
                    display_text: "stuck queued prompt".into(),
                    attachments: Vec::new(),
                    status: super::PendingStatus::Queued,
                    submitted_at_ms: 1_796_109_413_000,
                }],
            );
            s.chat.pending_revision = s.chat.pending_revision.wrapping_add(1);
            cx.notify();
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-pending-card").is_some());
    let dismiss_btn = cx
        .debug_bounds("chat-pending-dismiss")
        .expect("queued pending card must expose a dismiss button");
    cx.simulate_click(dismiss_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    assert!(cx.debug_bounds("chat-pending-card").is_none());
    shell.read_with(cx, |s, _| {
        assert!(
            !s.chat.pending_prompts.contains_key(&key),
            "clicking dismiss on queued pending card must clear it cleanly"
        );
    });
}

#[gpui::test]
fn chat_view_file_drop_stops_propagation_and_does_not_double_attach(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(cx, "chat-drop-no-double-upload", vec![]);
    let remote_host = krill_app_core::hosts::HostId::Remote("drop-dedup-remote".into());
    let first_pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    let second_pane = shell.update(cx, |s, cx| {
        s.layout.set_host(first_pane, remote_host.clone());
        s.apply_chat_poll_for_host(SESSION, remote_host.clone(), snapshot(vec![]), None);
        s.layout.split(krill_app_core::layout::Axis::Horizontal);
        let other = s.layout.focused().unwrap();
        assert_ne!(other, first_pane);
        cx.notify();
        other
    });
    cx.run_until_parked();

    assert_eq!(
        shell.read_with(cx, |s, _| s.layout.focused()),
        Some(second_pane),
        "second pane must start focused so drop also verifies focus handoff"
    );

    let before_attach_id = shell.read_with(cx, |s, _| s.chat.next_attach_id);
    let feed = cx
        .debug_bounds("desktop-chat-feed")
        .expect("chat view feed must be mounted");
    let dropped_paths = gpui::ExternalPaths(
        [std::path::PathBuf::from("/tmp/보고서.pdf")]
            .into_iter()
            .collect(),
    );

    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: feed.center(),
        paths: dropped_paths,
    });
    cx.simulate_event(gpui::FileDropEvent::Submit {
        position: feed.center(),
    });
    cx.run_until_parked();

    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.chat.next_attach_id,
            before_attach_id.wrapping_add(1),
            "dropping a file onto Chat View must fire attach_dropped_paths_to_chat once (not bubble to parent pane)"
        );
        assert_eq!(
            s.layout.focused(),
            Some(first_pane),
            "dropping onto an unfocused Chat View pane must focus that pane"
        );
    });
}

#[gpui::test]
fn chat_composer_single_escape_dismisses_selection_quote_without_aborting_working_turn(
    cx: &mut TestAppContext,
) {
    use krill_proto::control::AgentState;
    use std::sync::{Arc, Mutex};

    let (shell, cx) = open(cx, state_path("chat-escape-selection-quote-no-abort"));
    let key = local_key(SESSION);
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&sent);

    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            s.panel_collapsed = true;
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.layout.set_session(pane, SESSION);
            s.layout.set_chat_view(pane, true);
            s.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            s.apply_chat_poll(SESSION, snapshot(Vec::new()));
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.focus(window, cx));
            s.chat.selection_quote = Some(selection_quote::ActiveSelectionQuote {
                key: key.clone(),
                text: "Quoted reply snippet".into(),
                _anchor: None,
            });
            cx.notify();
        });
    });
    cx.run_until_parked();
    set_phase2b_session_state(&shell, cx, AgentState::Working, 100);

    // First Escape while focused in the composer must ONLY dismiss selection_quote, not interrupt.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat.selection_quote.is_none(),
            "first Escape must clear active selection_quote"
        );
    });
    assert!(
        sent.lock().unwrap().is_empty(),
        "first Escape dismissing selection_quote must NOT abort the running agent turn"
    );

    // Second Escape with no selection quote must now interrupt the running agent turn.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !sent.lock().unwrap().is_empty(),
        "second Escape with no selection_quote must interrupt the running agent turn"
    );
}

#[gpui::test]
fn escape_during_voice_dictation_in_chat_composer_cancels_voice_instead_of_aborting_turn(
    cx: &mut TestAppContext,
) {
    use crate::shell::voice::{VoiceComposerTarget, VoiceFinishKind, VoicePhase};
    use krill_proto::control::AgentState;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};
    use std::time::Instant;

    let (shell, cx) = open(cx, state_path("chat-escape-voice-cancels-first"));
    let key = local_key(SESSION);
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&sent);

    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            s.panel_collapsed = true;
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.layout.set_session(pane, SESSION);
            s.layout.set_chat_view(pane, true);
            s.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            s.apply_chat_poll(SESSION, snapshot(Vec::new()));
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.focus(window, cx));
            s.voice.phase = VoicePhase::Starting {
                session_id: 1,
                target: VoiceComposerTarget::Chat(key.clone()),
                started_at: Instant::now(),
                level: krill_ui::platform::audio::AudioLevelHandle::new(),
                aborted: Arc::new(AtomicBool::new(false)),
            };
            cx.notify();
        });
    });
    cx.run_until_parked();
    set_phase2b_session_state(&shell, cx, AgentState::Working, 100);

    // Pressing Escape while composer is focused and voice dictation is active must cancel dictation
    // via root capture_action(Escape) before composer aborts the working agent turn.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            matches!(
                s.voice.phase,
                VoicePhase::Finished {
                    kind: VoiceFinishKind::Cancel,
                    ..
                }
            ),
            "Escape during active voice dictation must cancel voice dictation"
        );
    });
    assert!(
        sent.lock().unwrap().is_empty(),
        "Escape cancelling voice dictation must NOT send an agent interrupt"
    );
}

#[gpui::test]
fn execute_chat_clear_is_blocked_on_exited_session(cx: &mut TestAppContext) {
    struct StaticSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StaticSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(
        cx,
        "chat-clear-blocked-exited",
        vec![ChatItem {
            kind: ChatItemKind::User,
            text: "previous message".into(),
            ..Default::default()
        }],
    );
    let key = local_key(SESSION);
    let sent: Arc<std::sync::Mutex<Vec<Vec<u8>>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sent_ref = Arc::clone(&sent);

    let snap = krill_app_core::sidebar::Snapshot {
        sessions: vec![krill_app_core::sidebar::Session {
            id: SESSION,
            status: krill_proto::control::AgentStatus {
                state: krill_proto::control::AgentState::Exited,
                agent: "agy".into(),
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: std::collections::BTreeMap::new(),
    };

    cx.update(|_window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                sent_ref.lock().unwrap().push(bytes);
                true
            }));
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(StaticSource(snap)), cx);
            });
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.execute_chat_clear(&key, pane, Some(window), cx);

            assert!(
                sent.lock().unwrap().is_empty(),
                "execute_chat_clear must not send `/clear` into a bare shell when AgentState::Exited"
            );
            assert_eq!(
                s.chat.logs[&key].items.len(),
                1,
                "blocked execute_chat_clear must preserve visible chat history"
            );
        });
    });
}

#[gpui::test]
fn pending_card_renders_raw_image_path_chip_and_orders_queued_below_live_activity(
    cx: &mut TestAppContext,
) {
    use krill_proto::control::AgentState;

    let tmp_img =
        std::env::temp_dir().join(format!("krill-chat-pending-img-{}.png", std::process::id()));
    // Minimal 1x1 PNG bytes so thumbnail decode can succeed cleanly.
    let img_buf = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 128, 255, 255]));
    img_buf.save(&tmp_img).unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-pending-raw-img-and-order",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "turn 1".into(),
                at: "2026-12-03T10:00:00Z".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "turn 1 answer".into(),
                at: "2026-12-03T10:00:10Z".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::User,
                text: "turn 2 live".into(),
                at: "2026-12-03T10:01:00Z".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);
    set_phase2b_session_state(&shell, cx, AgentState::Working, 500);
    cx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            let epoch = s.chat.logs[&key].epoch;
            s.chat.pending_prompts.insert(
                key.clone(),
                vec![super::PendingChatPrompt {
                    id: 501,
                    origin_item: 3,
                    submitted_payload: format!("{} follow-up text", tmp_img.display()),
                    display_text: format!("{} follow-up text", tmp_img.display()),
                    attachments: Vec::new(),
                    status: super::PendingStatus::Queued,
                    submitted_at_ms: 1_796_110_000_000,
                }],
            );
            s.chat.pending_epochs.insert((key.clone(), 501), epoch);
            s.chat.pending_revision = s.chat.pending_revision.wrapping_add(1);
            cx.notify();
        });
    });
    cx.run_until_parked();

    // CHAT-1d: Raw pasted image path in `display_text` must render an image tile (`#1`).
    assert!(
        cx.debug_bounds("chat-message-image-0").is_some(),
        "pending card with leading local image path must render an image chip"
    );

    // CHAT-3: Active TurnBar and live activity row must stay contiguous ABOVE the Queued card.
    let live_bounds = cx
        .debug_bounds("chat-turn-status")
        .expect("live status must render");
    let pending_bounds = cx
        .debug_bounds("chat-pending-card")
        .expect("queued pending card must render");
    assert!(
        pending_bounds.origin.y >= live_bounds.origin.y,
        "Queued pending card ({:?}) must render BELOW active live activity ({:?})",
        pending_bounds.origin.y,
        live_bounds.origin.y
    );

    std::fs::remove_file(&tmp_img).ok();
}

#[gpui::test]
fn chat_find_escape_respects_ime_and_close_focuses_composer(cx: &mut TestAppContext) {
    let (shell, cx) = fixture(
        cx,
        "chat-find-ime-escape-and-refocus",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "searchable needle".into(),
            ..Default::default()
        }],
    );
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            s.ensure_chat_input(key.clone(), window, cx);
            s.toggle_chat_find(window, cx);
            let find_input = s.chat.finds[&key].input.clone();
            find_input.update(cx, |st, cx| {
                gpui::EntityInputHandler::replace_and_mark_text_in_range(
                    st, None, "한", None, window, cx,
                );
            });
        });
    });
    cx.run_until_parked();

    // CHAT-14a: Escape during IME composition in Find must NOT close Chat Find.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat.finds.contains_key(&key),
            "Escape during Korean IME composition must not close Chat Find"
        );
    });

    // Clear IME composition and press Escape again: Find closes and focus returns to composer (CHAT-14b).
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let find_input = s.chat.finds[&key].input.clone();
            find_input.update(cx, |st, cx| {
                gpui::EntityInputHandler::unmark_text(st, window, cx);
            });
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = shell.read(cx);
        assert!(
            !s.chat.finds.contains_key(&key),
            "Escape after IME commit must close Chat Find"
        );
        let composer = &s.chat.inputs[&key].0;
        assert!(
            gpui::Focusable::focus_handle(composer.read(cx), cx).is_focused(window),
            "closing Chat Find must return focus to the chat composer"
        );
    });
}

#[gpui::test]
fn chat_composer_context_badge_prompt_cache_timer_and_fork_rewind_controls(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::agent_history::ContextUsageSnapshot;

    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();

    let (shell, cx) = fixture(
        cx,
        "chat-context-cache-fork-rewind",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "First prompt".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "First reply".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::User,
                text: "Second prompt".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Second reply".into(),
                ..Default::default()
            },
        ],
    );
    let key = local_key(SESSION);

    // Apply snapshot with live ContextUsageSnapshot captured 10s ago (preserving fixture binding).
    let usage = ContextUsageSnapshot {
        input_tokens: 1_200,
        cache_creation_input_tokens: 4_800,
        cache_read_input_tokens: 78_000,
        output_tokens: 450,
        context_window_tokens: 200_000,
        model: "claude-sonnet-4-5".into(),
        captured_at_ms: now_ms.saturating_sub(10_000),
    };
    shell.update(cx, |s, cx| {
        let (sid, tp) = s
            .chat
            .logs
            .get(&key)
            .map(|l| l.binding.clone())
            .unwrap_or_default();
        let next_offset = s.chat.logs.get(&key).map_or(64, |l| l.offset);
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: sid,
                transcript_path: tp,
                next_offset,
                reset: false,
                bound: true,
                items: Vec::new(),
                context_usage: Some(usage),
            },
        );
        cx.notify();
    });
    cx.run_until_parked();

    // Low context usage stays out of the way unless the reader requests details.
    assert!(cx.debug_bounds("chat-composer-context").is_none());
    let mode = cx.debug_bounds("chat-detail-mode").unwrap();
    cx.simulate_click(mode.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-composer-context").is_some());
    assert!(cx.debug_bounds("chat-composer-cache-timer").is_none());
    // Both Fork and Rewind action buttons render on chat turns.
    assert!(cx.debug_bounds("chat-fork-item").is_some());
    assert!(cx.debug_bounds("chat-rewind-item").is_some());

    // Enabling prompt_cache_timer_enabled reveals the 5-minute countdown pill.
    cx.update(|_window, cx| {
        krill_app_core::settings::edit(cx, |s| {
            s.prompt_cache_timer_enabled = true;
            s.prompt_cache_ttl_ms = 300_000;
        });
    });
    shell.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-composer-cache-timer").is_some(),
        "prompt cache countdown pill must render when enabled and within TTL"
    );

    // Triggering fork_chat_from_turn and rewind_chat_to_turn dispatches daemon IPC cleanly.
    let recorded: Arc<std::sync::Mutex<Vec<Request>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_ref = Arc::clone(&recorded);
    let orig_pane = shell.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.chat.poll_call = Some(Arc::new(move |req: &Request| {
            recorded_ref.lock().unwrap().push(req.clone());
            match req {
                Request::ForkChatSession { .. } => Ok(Reply::ChatSessionForked {
                    session: SessionId(99),
                    forked_conversation_id: "11111111-2222-4333-8444-555555555555".into(),
                }),
                Request::RewindChatSession { .. } => Ok(Reply::ChatSessionRewound {
                    session: SESSION,
                    retained_turns: 1,
                }),
                _ => Ok(Reply::AgentHistory(Response::ChatPolled(
                    ChatPollSnapshot::default(),
                ))),
            }
        }));
        s.fork_chat_from_turn(pane, 1, cx);
        pane
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.layout.tabs().len(), 2, "fork must open a new tab");
        let focused = s.layout.focused().unwrap();
        assert_eq!(s.layout.session(focused), Some(SessionId(99)));
    });
    assert!(matches!(
        recorded.lock().unwrap().first(),
        Some(Request::ForkChatSession {
            session,
            turn_index: 0,
            ..
        }) if *session == SESSION
    ));

    // Rewind on original pane dispatches RewindChatSession and resets the chat log cleanly.
    shell.update(cx, |s, cx| {
        s.rewind_chat_to_turn(orig_pane, 0, cx);
    });
    cx.run_until_parked();
    assert!(recorded.lock().unwrap().iter().any(|r| matches!(
        r,
        Request::RewindChatSession {
            session,
            turn_index: 0,
            ..
        } if *session == SESSION
    )));
}

#[gpui::test]
fn s06_s09_s10_s12_s19_bot_chat_side_chat_interrupt_reconcile_and_clear_regressions(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse};
    use std::sync::{Arc, Mutex};

    struct StaticSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StaticSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (shell, cx) = fixture(cx, "s06-s09-s10-s12-s19", Vec::new());
    let key = local_key(SESSION);
    let raw_pty_sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let raw_pty_ref = Arc::clone(&raw_pty_sent);
    let bot_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bot_prompts_ref = Arc::clone(&bot_prompts);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        if let BotRpcRequest::SendBotChatPrompt { prompt, .. } = req {
            bot_prompts_ref.lock().unwrap().push(prompt.clone());
        }
        Ok(BotRpcResponse::Ok)
    });

    let pane = cx.update(|_window, cx| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            attach_live_test_pane(s, pane, SESSION, cx);
            s.chat.send_input = Some(Box::new(move |bytes| {
                raw_pty_ref.lock().unwrap().push(bytes);
                true
            }));
            s.bot_rpc_override = Some(rpc);
            s.sidebar_bots = vec![bot_for(SESSION, false)];
            let snap = krill_app_core::sidebar::Snapshot {
                sessions: vec![krill_app_core::sidebar::Session {
                    id: SESSION,
                    status: krill_proto::control::AgentStatus {
                        state: krill_proto::control::AgentState::Working,
                        agent: "claude".into(),
                        since_unix_ns: 100,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                trees: std::collections::BTreeMap::new(),
            };
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(StaticSource(snap)), cx);
            });
            pane
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            // S-06: `/btw` while `Working` on a bot chat must NOT queue or hit `SendBotChatPrompt`.
            let input = s.ensure_chat_input(key.clone(), window, cx);
            s.chat
                .side_chat_mode
                .insert(key.clone(), side_chat::SideChatPrefix::btw());
            input.update(cx, |st, cx| st.set_value("quick side check", window, cx));
            s.submit_chat_prompt(&key, window, cx);
            assert!(
                s.chat.logs[&key].queued_prompts.is_empty(),
                "S-06: /btw during Working must never queue into bot chat"
            );
            assert_eq!(input.read(cx).value().as_ref(), "quick side check");
            assert_eq!(
                s.notice.as_deref(),
                Some(ctext::SIDE_CHAT_UNSUPPORTED_NOTICE.get())
            );
            // Pre-staged `/btw` in queued_prompts must also be rejected on steer/flush.
            s.notice = None;
            s.chat
                .logs
                .entry(key.clone())
                .or_default()
                .queued_prompts
                .push_back(QueuedChatPrompt {
                    id: 777,
                    display_text: "/btw staged".into(),
                    submitted_payload: "/btw staged".into(),
                    attachments: Vec::new(),
                });
            s.steer_queued_chat_prompt(&key, 777, window, cx);
            assert!(s.chat.logs[&key].queued_prompts.is_empty());
            assert_eq!(
                s.notice.as_deref(),
                Some(ctext::SIDE_CHAT_UNSUPPORTED_NOTICE.get())
            );
            // S-09: Bound bot chat with in-flight `prompt_tasks` + `Working` still allows Stop.
            let dummy_task = cx.spawn(async move |_, _| {});
            s.chat.prompt_tasks.insert(key.clone(), dummy_task);
            assert!(
                s.interrupt_chat_turn(&key, cx),
                "S-09: bound bot chat must allow interrupt even while SendBotChatPrompt task is in flight"
            );
            s.chat.prompt_tasks.remove(&key);
            s.chat.stop_cooldown.remove(&key);
            // S-09: When desktop PTY is unlinked and no daemon target exists, surface error banner.
            s.chat.send_input = Some(Box::new(|_| false));
            assert!(!s.interrupt_chat_turn(&key, cx));
            assert!(s.chat.prompt_failed.contains(&key));
            s.chat.prompt_failed.remove(&key);
            s.chat.prompt_error_messages.remove(&key);
        });
    });
    cx.run_until_parked();
    assert!(bot_prompts.lock().unwrap().is_empty());

    // S-12: `/clear` on a LINKED 1:1 bot chat routes through `SendBotChatPrompt` (not raw PTY).
    raw_pty_sent.lock().unwrap().clear();
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let snap = krill_app_core::sidebar::Snapshot {
                sessions: vec![krill_app_core::sidebar::Session {
                    id: SESSION,
                    status: krill_proto::control::AgentStatus {
                        state: krill_proto::control::AgentState::Done,
                        agent: "claude".into(),
                        since_unix_ns: 200,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                trees: std::collections::BTreeMap::new(),
            };
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(StaticSource(snap)), cx);
            });
            s.execute_chat_clear(&key, pane, Some(window), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        bot_prompts.lock().unwrap().as_slice(),
        &["/clear".to_owned()],
        "S-12: /clear on linked bot chat must route via SendBotChatPrompt"
    );
    assert!(
        raw_pty_sent.lock().unwrap().is_empty(),
        "S-12: /clear on bound bot chat must not bypass SendBotChatPrompt with raw PTY writes"
    );

    // S-10 & S-19: Unbound `!log.bound` `Submitted` pending card exposes elapsed time (`S-19`)
    // and evicts cleanly on `Working -> Done` (`S-10`) without staying stuck forever.
    shell.update(cx, |s, cx| {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(2_000, |d| d.as_secs());
        let log = s.chat.logs.entry(key.clone()).or_default();
        log.bound = false;
        s.chat.pending_prompts.insert(
            key.clone(),
            vec![PendingChatPrompt {
                id: 501,
                origin_item: 0,
                submitted_payload: "unbound prompt".into(),
                display_text: "unbound prompt".into(),
                attachments: Vec::new(),
                status: PendingStatus::Submitted,
                submitted_at_ms: now_secs.saturating_sub(15).saturating_mul(1_000),
            }],
        );
        let elapsed = s.live_turn_elapsed_secs(&key, None, cx);
        assert!(
            (14..=17).contains(&elapsed),
            "S-19: live_turn_elapsed_secs must count from PendingStatus::Submitted submitted_at_ms, got {elapsed}"
        );
        s.chat.pending_saw_working.insert((key.clone(), 501));
        s.reconcile_pending_prompts_on_poll_with_state(
            &key,
            Some(krill_proto::control::AgentState::Done),
        );
        assert!(
            s.chat.pending_prompts.get(&key).is_none_or(Vec::is_empty),
            "S-10: unbound Submitted card must evict when turn completes (Working -> Done)"
        );
    });
}

#[gpui::test]
fn report_with_failed_tool_keeps_answer_chart_and_contextual_questions(cx: &mut TestAppContext) {
    let report = "이번 달 손실은 12달러입니다.\n\n|구분|손익|\n|---|---:|\n|거래|−$12.00|\n|보유|−$20.00|\n\n추가 입금은 제외했습니다.";
    let (shell, cx) = fixture(
        cx,
        "chat-report-presentation",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "이번 달 수익은 얼마야?".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_name: "Bash".into(),
                tool_id: "a".into(),
                text: "query".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: "a".into(),
                is_error: true,
                text: "exit code 1".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: report.into(),
                ..Default::default()
            },
        ],
    );
    cx.simulate_resize(size(px(360.), px(860.)));
    cx.run_until_parked();
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    let chart = cx.debug_bounds("chat-comparison").unwrap();
    let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
    assert!(chart.left() >= overlay.left() && chart.right() <= overlay.right());
    assert!(cx.debug_bounds("chat-intermediate-errors").is_some());
    assert!(cx.debug_bounds("chat-reply-failed").is_none());
    assert!(cx.debug_bounds("chat-suggestion-chips").is_some());
    let toggle = cx.debug_bounds("chat-reply-expand").unwrap();
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-comparison").is_none());
    assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);
    let copy = cx.debug_bounds("chat-copy-item").unwrap();
    cx.simulate_click(copy.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), report);
    let chip = cx.debug_bounds("chat-suggestion-chip").unwrap();
    cx.simulate_click(chip.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let draft = shell.read_with(cx, |s, cx| {
        s.chat.inputs[&local_key(SESSION)]
            .0
            .read(cx)
            .value()
            .to_string()
    });
    assert!([ctext::SUGGESTION_CALC.get(), ctext::SUGGESTION_LOSS.get()].contains(&draft.as_str()));
    assert!(cx.debug_bounds("chat-suggestion-chips").is_none());
}

#[gpui::test]
fn chat_simple_view_discloses_only_real_plan_steps_and_keeps_failed_reply(cx: &mut TestAppContext) {
    let (shell,cx) = fixture(cx,"chat-plan-checklist",vec![
        ChatItem{kind:ChatItemKind::User,text:"정리해줘".into(),..Default::default()},
        ChatItem{kind:ChatItemKind::ToolCall,tool_name:"update_plan".into(),
            text:r#"{"plan":[{"step":"자료 수집","status":"completed"},{"step":"정리","status":"in_progress"}]}"#.into(), ..Default::default()}
    ]);
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Working, 100);
    assert!(cx.debug_bounds("chat-work-plan").is_some());
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(
            SESSION,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                is_error: true,
                text: "요청이 중단됐습니다.".into(),
                ..Default::default()
            }]),
        );
        cx.notify();
    });
    set_phase2b_session_state(&shell, cx, krill_proto::control::AgentState::Done, 200);
    assert!(cx.debug_bounds("chat-work-plan").is_none());
    assert!(cx.debug_bounds("chat-reply-failed").is_some());
    assert!(cx.debug_bounds("chat-retry-item").is_some());
    assert!(cx.debug_bounds("chat-suggestion-chips").is_none());
}

#[gpui::test]
fn chat_detail_mode_restores_technical_output_and_explicit_requests_keep_it_visible(
    cx: &mut TestAppContext,
) {
    let items = |request: &str| {
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: request.into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Ready.\n```rust\nfn example() {}\n```".into(),
                ..Default::default()
            },
        ]
    };
    let (shell, cx) = fixture(cx, "chat-display-mode", items("정리해줘"));
    let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
    assert!(cx.debug_bounds("chat-code-content").is_none());
    let mode = cx.debug_bounds("chat-detail-mode").unwrap();
    for visible in [true, false] {
        cx.simulate_click(mode.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("chat-code-content").is_some(), visible);
        assert_eq!(cx.debug_bounds("desktop-chat-composer").unwrap(), composer);
    }
    shell.update(cx, |s, cx| {
        let mut snap = snapshot(items("코드를 보여줘"));
        snap.reset = true;
        s.apply_chat_poll(SESSION, snap);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-code-content").is_some());
    let more = cx.debug_bounds("chat-reply-actions").unwrap();
    cx.simulate_click(more.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.chat.logs[&local_key(SESSION)].more_actions),
        Some(1)
    );
    assert!(cx.debug_bounds("chat-retry-item").is_some());
}

#[gpui::test]
fn chat_prompt_queues_while_composer_apply_in_flight_and_flushes_on_success_and_rollback(
    cx: &mut TestAppContext,
) {
    use krill_proto::control::AgentState;
    use std::sync::{Arc, Mutex};

    let (shell, cx) = open(cx, state_path("chat-composer-apply-serialize"));
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = sent.clone();
    let key = local_key(SESSION);
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.sidebar_collapsed = true;
            shell.panel_collapsed = true;
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            shell.layout.set_session(pane, SESSION);
            shell.layout.set_chat_view(pane, true);
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.apply_chat_poll(SESSION, snapshot(Vec::new()));
            let log = shell.chat.logs.entry(key.clone()).or_default();
            log.agent = "claude".into();
            log.meta = ComposerMeta {
                model: Some("sonnet".into()),
                model_label: Some("Sonnet".into()),
                current_model_id: Some("sonnet".into()),
                effort: Some("medium".into()),
                supported: true,
                effort_supported: true,
                ..Default::default()
            };
            shell.ensure_chat_input(key.clone(), window, cx)
        })
    });
    cx.run_until_parked();
    set_phase2b_session_state(&shell, cx, AgentState::Done, 100);

    // 1. Success path: while `composer_applies.in_flight` is `Some(Model)`, submitting a normal
    // prompt queues it instead of dispatching raw PTY bytes concurrently with `/model ...`.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.chat.composer_applies.insert(
                key.clone(),
                ComposerApplyState {
                    generation: 1,
                    in_flight: Some(ComposerApplyOp::Model),
                    optimistic_model: Some("opus".into()),
                    optimistic_label: Some("Opus".into()),
                    rollback: Some(ComposerRollbackSnapshot {
                        model: Some("sonnet".into()),
                        model_label: Some("Sonnet".into()),
                        current_model_id: Some("sonnet".into()),
                        effort: Some("medium".into()),
                        model_queued: false,
                    }),
                    ..Default::default()
                },
            );
            assert!(shell.chat_composer_apply_in_flight(&key));
            input.update(cx, |state, cx| {
                state.set_value("explain this diff", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();

    assert!(input.read_with(cx, |s, _| s.value().is_empty()));
    assert!(
        sent.lock().unwrap().is_empty(),
        "0 PTY bytes may be sent while set_model is in flight"
    );
    assert!(cx.debug_bounds("chat-queued-strip").is_some());
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.logs[&key].queued_prompts.len(), 1);
        assert_eq!(
            s.chat.logs[&key].queued_prompts[0].display_text,
            "explain this diff"
        );
    });

    // Explicit flush while `in_flight` is still active must remain a no-op.
    shell.update(cx, |s, cx| {
        s.flush_queued_chat_prompt_if_ready(&key, cx);
    });
    cx.run_until_parked();
    assert!(sent.lock().unwrap().is_empty());
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.logs[&key].queued_prompts.len(), 1);
    });

    // Bare `/model` while `in_flight` still opens the model picker instead of queueing.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            input.update(cx, |state, cx| state.set_value("/model", window, cx));
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    assert!(sent.lock().unwrap().is_empty());
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.logs[&key].queued_prompts.len(), 1);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Completing `finish_composer_apply` on success automatically flushes the queued prompt.
    shell.update(cx, |s, cx| {
        s.finish_composer_apply(
            &key,
            1,
            Ok(
                r#"{"ok":true,"data":{"applied":true,"supported":true,"model":"opus","label":"Opus"}}"#
                    .to_owned(),
            ),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-queued-strip").is_none());
    shell.read_with(cx, |s, _| {
        assert!(!s.chat_composer_apply_in_flight(&key));
        assert!(s.chat.logs[&key].queued_prompts.is_empty());
        assert_eq!(s.chat.logs[&key].meta.model.as_deref(), Some("opus"));
    });
    let dispatched_success = sent
        .lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect::<String>();
    assert!(
        dispatched_success.contains("explain this diff"),
        "queued prompt must flush immediately when set_model succeeds: {dispatched_success:?}"
    );

    // 2. Failure / rollback path: queued prompt also flushes cleanly when `set_model` fails.
    sent.lock().unwrap().clear();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.chat.prompt_tasks.remove(&key);
            shell.chat.pending_prompts.remove(&key);
            shell.chat.composer_applies.insert(
                key.clone(),
                ComposerApplyState {
                    generation: 2,
                    in_flight: Some(ComposerApplyOp::Model),
                    optimistic_model: Some("haiku".into()),
                    optimistic_label: Some("Haiku".into()),
                    rollback: Some(ComposerRollbackSnapshot {
                        model: Some("opus".into()),
                        model_label: Some("Opus".into()),
                        current_model_id: Some("opus".into()),
                        effort: Some("medium".into()),
                        model_queued: true,
                    }),
                    ..Default::default()
                },
            );
            input.update(cx, |state, cx| {
                state.set_value("after rollback prompt", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(sent.lock().unwrap().is_empty());
    assert!(cx.debug_bounds("chat-queued-strip").is_some());

    shell.update(cx, |s, cx| {
        s.finish_composer_apply(
            &key,
            2,
            Ok(r#"{"ok":true,"data":{"applied":false,"reason":"model switch failed"}}"#.to_owned()),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-queued-strip").is_none());
    shell.read_with(cx, |s, _| {
        assert!(!s.chat_composer_apply_in_flight(&key));
        assert!(s.chat.logs[&key].queued_prompts.is_empty());
        assert_eq!(s.chat.logs[&key].meta.model.as_deref(), Some("opus"));
        assert!(s.chat.logs[&key].meta.model_queued);
        assert_eq!(
            s.chat.logs[&key].meta.apply_error.as_deref(),
            Some("model switch failed")
        );
    });
    let dispatched_rollback = sent
        .lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect::<String>();
    assert!(
        dispatched_rollback.contains("after rollback prompt"),
        "queued prompt must flush cleanly on set_model rollback: {dispatched_rollback:?}"
    );
}

#[gpui::test]
fn chat_quick_menu_and_autocomplete_preserve_clean_command_spacing(cx: &mut TestAppContext) {
    use crate::shell::chat::catalog::{
        AutocompleteCandidate, AutocompleteKind, AutocompleteSource, AutocompleteTrigger,
    };
    use std::sync::{Arc, Mutex};

    let (shell, cx) = open(cx, state_path("chat-quick-menu-spacing"));
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = sent.clone();
    let key = local_key(SESSION);
    let input = cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.sidebar_collapsed = true;
            shell.panel_collapsed = true;
            let pane = shell.layout.focused().unwrap();
            attach_live_test_pane(shell, pane, SESSION, cx);
            shell.layout.set_session(pane, SESSION);
            shell.layout.set_chat_view(pane, true);
            shell.chat.send_input = Some(Box::new(move |bytes| {
                recorded.lock().unwrap().push(bytes);
                true
            }));
            shell.apply_chat_poll(SESSION, snapshot(Vec::new()));
            let log = shell.chat.logs.entry(key.clone()).or_default();
            log.agent = "claude".into();
            log.meta = ComposerMeta {
                model: Some("sonnet".into()),
                current_model_id: Some("sonnet".into()),
                supported: true,
                ..Default::default()
            };
            shell.ensure_chat_input(key.clone(), window, cx)
        })
    });
    cx.run_until_parked();

    // Quick menu `/review` inserts `/review ` (with trailing space) when composer is empty,
    // so immediately typing arguments produces `/review 이거 봐줘`.
    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let review_btn = cx.debug_bounds("chat-quick-review").unwrap();
    cx.simulate_click(review_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(input.read_with(cx, |s, _| s.value()).as_ref(), "/review ");
    cx.simulate_input("이거 봐줘");
    cx.run_until_parked();
    assert_eq!(
        input.read_with(cx, |s, _| s.value()).as_ref(),
        "/review 이거 봐줘"
    );

    // Quick menu `/model` still opens the model picker without inserting text.
    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let model_btn = cx.debug_bounds("chat-quick-model").unwrap();
    cx.simulate_click(model_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-model-picker").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // `accept_chat_autocomplete` prevents double spaces when a space already follows
    // `replace_range.end`, and prevents gluing before non-whitespace text.
    let cases = [
        (
            "/rev 이거 봐줘",
            AutocompleteKind::Slash,
            "rev",
            0..4,
            "/review",
            "/review ",
            AutocompleteSource::Builtin,
            "/review 이거 봐줘",
        ),
        (
            "/rev/foo",
            AutocompleteKind::Slash,
            "rev",
            0..4,
            "/review",
            "/review",
            AutocompleteSource::Builtin,
            "/review /foo",
        ),
        (
            "check @src/m please",
            AutocompleteKind::File,
            "src/m",
            6..12,
            "@src/main.rs",
            "@src/main.rs ",
            AutocompleteSource::File,
            "check @src/main.rs please",
        ),
        (
            "check @src/mplease",
            AutocompleteKind::File,
            "src/m",
            6..12,
            "@src/main.rs",
            "@src/main.rs",
            AutocompleteSource::File,
            "check @src/main.rs please",
        ),
        (
            "/cl/foo",
            AutocompleteKind::Slash,
            "cl",
            0..3,
            "/clear",
            "/clear ",
            AutocompleteSource::Builtin,
            "/clear /foo",
        ),
    ];

    for (initial, kind, query, range, label, insert_text, source, expected) in cases {
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                input.update(cx, |state, cx| state.set_value(initial, window, cx));
                let ac = s.chat.autocomplete.entry(key.clone()).or_default();
                ac.loading = false;
                ac.trigger = Some(AutocompleteTrigger {
                    kind,
                    query: query.into(),
                    replace_range: range,
                });
                ac.items = vec![AutocompleteCandidate {
                    label: label.into(),
                    detail: String::new(),
                    insert_text: insert_text.into(),
                    source,
                }];
                ac.selected = 0;
                assert!(s.accept_chat_autocomplete(&key, Some(0), false, window, cx));
            });
        });
        cx.run_until_parked();
        assert_eq!(
            input.read_with(cx, |s, _| s.value()).as_ref(),
            expected,
            "autocomplete spacing failed for initial={initial:?}"
        );
    }

    // Quick menu `/clear` still executes directly instead of inserting text.
    sent.lock().unwrap().clear();
    let plus = cx.debug_bounds("chat-composer-plus").unwrap();
    cx.simulate_click(plus.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let clear_btn = cx.debug_bounds("chat-quick-clear").unwrap();
    cx.simulate_click(clear_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(input.read_with(cx, |s, _| s.value().is_empty()));
    let clear_sent = sent
        .lock()
        .unwrap()
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect::<String>();
    assert!(
        clear_sent.contains("/clear"),
        "quick menu /clear must execute directly: {clear_sent:?}"
    );
}

#[test]
fn composer_meta_parses_model_queued_and_set_queued_flags() {
    let mut meta = ComposerMeta::default();
    assert!(!meta.model_queued);

    // `chat_composer` status sets and clears `model_queued`.
    let status_queued = serde_json::json!({
        "ok": true,
        "data": {
            "agent": "claude",
            "model": "opus",
            "supported": true,
            "model_queued": true
        }
    });
    assert_eq!(
        apply_composer_status_json(&status_queued.to_string(), &mut meta).as_deref(),
        Some("claude")
    );
    assert!(meta.model_queued);

    let status_cleared = serde_json::json!({
        "ok": true,
        "data": {
            "agent": "claude",
            "model": "opus",
            "supported": true
        }
    });
    apply_composer_status_json(&status_cleared.to_string(), &mut meta);
    assert!(!meta.model_queued);

    // `composer_models` sets and clears `model_queued`.
    let models_queued = serde_json::json!({
        "ok": true,
        "data": {
            "supported": true,
            "current": "opus",
            "model_queued": true,
            "items": [{"id": "opus", "label": "Opus"}]
        }
    });
    apply_composer_models_json(&models_queued.to_string(), &mut meta);
    assert!(meta.model_queued);

    let models_cleared = serde_json::json!({
        "ok": true,
        "data": {
            "supported": true,
            "current": "opus",
            "items": [{"id": "opus", "label": "Opus"}]
        }
    });
    apply_composer_models_json(&models_cleared.to_string(), &mut meta);
    assert!(!meta.model_queued);

    // `set_model` / `set_effort` reply parses `"queued"` into `meta.model_queued`.
    let set_queued = serde_json::json!({
        "ok": true,
        "data": {
            "applied": true,
            "queued": true,
            "supported": true,
            "model": "sonnet",
            "label": "Sonnet",
            "effort": "high"
        }
    });
    assert!(apply_composer_set_json(&set_queued.to_string(), &mut meta));
    assert!(meta.model_queued);
    assert_eq!(meta.model.as_deref(), Some("sonnet"));
    assert_eq!(meta.effort.as_deref(), Some("high"));

    let set_immediate = serde_json::json!({
        "ok": true,
        "data": {
            "applied": true,
            "supported": true,
            "model": "opus",
            "label": "Opus"
        }
    });
    assert!(apply_composer_set_json(
        &set_immediate.to_string(),
        &mut meta
    ));
    assert!(!meta.model_queued);
    assert_eq!(meta.model.as_deref(), Some("opus"));

    let restart_req = serde_json::json!({
        "ok": true,
        "data": {
            "applied": false,
            "supported": true,
            "restart_required": true,
            "requested_model": "opus",
            "reason": "This running Claude session is still on Opus 5.5. Restart the session to switch to Opus 5.6."
        }
    });
    assert!(!apply_composer_set_json(
        &restart_req.to_string(),
        &mut meta
    ));
    assert!(meta.restart_required);
    assert_eq!(meta.requested_model.as_deref(), Some("opus"));
    assert!(meta.apply_error.is_some());

    // Subsequent successful apply clears restart_required & requested_model.
    assert!(apply_composer_set_json(
        &set_immediate.to_string(),
        &mut meta
    ));
    assert!(!meta.restart_required);
    assert_eq!(meta.requested_model, None);
    assert_eq!(meta.apply_error, None);
}

pub(super) fn structured_bot_for(
    session: SessionId,
    engine_mode: krill_proto::bots::BotEngineMode,
    lifecycle: krill_proto::bots::BotSessionLifecycle,
    pid: u32,
) -> krill_bots_ui::bots::SidebarBot {
    let mut row = bot_for(session, false);
    if let Some(sess) = row.sessions.first_mut() {
        sess.engine_mode = engine_mode;
        sess.lifecycle = lifecycle;
        sess.pid = pid;
        sess.live = lifecycle != krill_proto::bots::BotSessionLifecycle::Closed;
        sess.active_agent_id = Some("claude".to_owned());
    }
    row
}

pub(super) fn structured_state_snap(
    bot_id: krill_proto::bots::BotId,
    session_id: SessionId,
    lifecycle: krill_proto::bots::BotSessionLifecycle,
) -> krill_proto::bots::BotChatStateSnapshot {
    krill_proto::bots::BotChatStateSnapshot {
        bot_id,
        session_id,
        engine_mode: krill_proto::bots::BotEngineMode::Structured,
        lifecycle,
        active_agent_id: "claude".to_owned(),
        model: Some("sonnet".to_owned()),
        effort: Some("high".to_owned()),
        permission_mode: krill_proto::agent::Permission::Yolo,
        working: false,
        staged_switch: None,
        pending_prompt: None,
        streaming_text: String::new(),
        streaming_reasoning: String::new(),
        streaming_reasoning_translated: None,
        runtime_fence: 1,
    }
}

#[gpui::test]
fn structured_bot_at_rest_skips_pty_attach_renders_dividers_and_hides_exited_banner(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotEngineMode, BotRpcRequest, BotRpcResponse, BotSessionLifecycle};

    let sid = SessionId(871);
    let bot = structured_bot_for(
        sid,
        BotEngineMode::Structured,
        BotSessionLifecycle::AtRest,
        0,
    );
    let bot_id = bot.id.clone();
    let rpc_snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::AtRest);
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::GetBotChatState { .. } => {
            Ok(BotRpcResponse::BotChatState(Box::new(rpc_snap.clone())))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let (shell, cx) = open(cx, state_path("chat-structured-at-rest"));
    cx.simulate_resize(size(px(900.), px(720.)));
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        // Even with a live socket path present, `Shell::sync()` must skip PTY attach for AtRest.
        s.paths = Some(
            krill_proto::daemon::Paths::with_state_dir(
                &std::env::temp_dir().join("krill-at-rest-test"),
            )
            .unwrap(),
        );
        s.sync(cx);
        s.apply_chat_poll(
            sid,
            snapshot(vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "Before reset".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    tool_name: work_run::DIVIDER_TOOL_CONTEXT_CLEAR.into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    tool_name: work_run::DIVIDER_TOOL_HARNESS_SWITCH.into(),
                    title: "Switched to Codex".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "Ready at rest".into(),
                    ..Default::default()
                },
            ]),
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();

    let key = local_key(sid);
    shell.read_with(cx, |s, cx| {
        assert!(
            s.should_skip_pty_attach_for_pane(pane, cx),
            "AtRest structured bot pane in Chat View must skip PTY attach"
        );
        assert!(
            !s.live.contains_key(&pane),
            "Shell::sync() must not create a Live PTY attachment for an AtRest bot pane"
        );
        assert!(
            !s.is_chat_session_exited(&key, cx),
            "AtRest pid=0 bot session must never be treated as exited"
        );
        assert_eq!(
            s.chat_submit_blocked_reason(&key, cx),
            None,
            "AtRest bot session with RPC must remain immediately submittable"
        );
        assert!(
            s.is_bot_session_at_rest(&key) && s.is_bot_session_ready(&key),
            "AtRest structured session must report ready"
        );
    });

    assert!(
        cx.debug_bounds("chat-bot-exited-banner").is_none(),
        "AtRest pid=0 bot session must never render exited banner"
    );
    assert!(
        cx.debug_bounds("chat-context-cleared-divider").is_some(),
        "context_clear hairline divider must render"
    );
    assert!(
        cx.debug_bounds("chat-harness-switch-divider").is_some(),
        "harness_switch hairline divider must render"
    );
}

#[gpui::test]
fn context_rollover_divider_renders_and_expands_summary_on_click(cx: &mut TestAppContext) {
    let sid = SessionId(881);
    let bot = structured_bot_for(
        sid,
        krill_proto::bots::BotEngineMode::Structured,
        krill_proto::bots::BotSessionLifecycle::AtRest,
        0,
    );
    let (shell, cx) = fixture(cx, "context-rollover-divider-ui", vec![]);
    cx.simulate_resize(size(px(900.), px(720.)));
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_chat_poll(
            sid,
            snapshot(vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "Earlier turn".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    tool_name: work_run::DIVIDER_TOOL_CONTEXT_ROLLOVER.into(),
                    title: String::new(),
                    text: "Summarized 40 turns to keep responding smoothly.".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "Ready after rollover".into(),
                    ..Default::default()
                },
            ]),
        );
        cx.notify();
    });
    cx.run_until_parked();

    let divider = cx
        .debug_bounds("chat-context-rollover-divider")
        .expect("context_rollover hairline divider must render");
    assert!(
        cx.debug_bounds("chat-context-rollover-summary").is_none(),
        "rollover summary must start collapsed"
    );
    cx.simulate_click(divider.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-context-rollover-summary").is_some(),
        "clicking rollover divider must expand summary/reason text"
    );
    let divider = cx
        .debug_bounds("chat-context-rollover-divider")
        .expect("context_rollover hairline divider must remain rendered when expanded");
    cx.simulate_click(divider.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-context-rollover-summary").is_none(),
        "clicking rollover divider again must collapse summary text"
    );
}

#[gpui::test]
fn bot_chat_reply_banner_sets_target_quotes_on_send_and_clears_banner(cx: &mut TestAppContext) {
    let sid = SESSION;
    let bot = bot_for(sid, false);
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sent_ref = std::sync::Arc::clone(&sent);
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| {
        let inner = match req {
            krill_proto::bots::BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        if let krill_proto::bots::BotRpcRequest::SendBotChatPrompt { prompt, .. } = inner {
            sent_ref.lock().unwrap().push(prompt.clone());
        }
        Ok(krill_proto::bots::BotRpcResponse::Ok)
    });
    let (shell, cx) = fixture(
        cx,
        "bot-chat-reply-banner-ui",
        vec![ChatItem {
            kind: ChatItemKind::Assistant,
            text: "Token refresh needs retry policy".into(),
            ..Default::default()
        }],
    );
    cx.simulate_resize(size(px(900.), px(720.)));
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.sidebar_bots = vec![bot];
        s.bot_rpc_override = Some(rpc);
        let pane = s.layout.focused().unwrap();
        attach_live_test_pane(s, pane, sid, cx);
        cx.notify();
    });
    cx.run_until_parked();

    let key = local_key(sid);
    // Clicking the visible Reply action on the bot message opens the dismissible banner.
    let reply_btn = cx
        .debug_bounds("chat-reply-item")
        .expect("bot assistant message must expose reply action");
    cx.simulate_click(reply_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-reply-banner").is_some(),
        "clicking Reply must show the composer reply banner"
    );

    // Dismissing the banner clears the reply target cleanly.
    let dismiss = cx
        .debug_bounds("chat-reply-banner-dismiss")
        .expect("reply banner must render dismiss button");
    cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-reply-banner").is_none(),
        "clicking dismiss must hide the reply banner"
    );
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.reply_targets.contains_key(&key));
    });

    // Re-attach a task-labeled reply target, type follow-up text, and submit.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            assert!(s.set_chat_reply_target(
                &key,
                "Token refresh needs retry policy",
                Some("#41".into()),
                window,
                cx,
            ));
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("Retry 3 times", window, cx);
            });
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("chat-reply-banner").is_none(),
        "sending must clear the reply banner"
    );
    let card = cx.debug_bounds("chat-pending-card").unwrap();
    let quote = cx
        .debug_bounds("chat-reply-quote")
        .expect("a sent reply shows what it answers as one quiet line");
    assert!(card.contains(&quote.center()));
    shell.read_with(cx, |s, _| {
        assert!(
            !s.chat.reply_targets.contains_key(&key),
            "sending must remove reply_targets entry"
        );
        let pending_text = s
            .chat
            .pending_prompts
            .get(&key)
            .and_then(|v| v.first())
            .map(|p| p.display_text.as_str())
            .unwrap_or_default();
        assert!(
            pending_text.contains("#41")
                && pending_text.contains("Token refresh needs retry policy")
                && pending_text.contains("Retry 3 times"),
            "submitted prompt must include reply quote prefix and follow-up body: {pending_text:?}"
        );
    });
    let tag = krill_bots_ui::bots::i18n::CHAT_REPLY_PREFIX_TAG.get();
    let captured = sent.lock().unwrap();
    let first = captured
        .first()
        .expect("submit_chat_prompt must send SendBotChatPrompt RPC");
    assert!(
        first.contains(&format!("[{tag}: #41")) && first.contains("Retry 3 times"),
        "sent RPC text must include reply quote prefix: {first:?}"
    );
    drop(captured);

    // Must-Fix #3: quote text is capped at 200 chars, and slash commands skip reply quoting.
    let long_src = "가".repeat(260);
    let long_target = selection_quote::ActiveReplyTarget::from_message(&long_src, None).unwrap();
    assert_eq!(long_target.quote.chars().count(), 201);
    assert!(long_target.quote.ends_with('…'));

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            // Clear pending prompt from previous send so slash command submits directly.
            s.chat.prompt_tasks.remove(&key);
            assert!(s.set_chat_reply_target(&key, "Old context", Some("#42".into()), window, cx));
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("/status", window, cx);
            });
            s.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    let captured_after = sent.lock().unwrap();
    if let Some(slash_sent) = captured_after.get(1) {
        assert_eq!(
            slash_sent, "/status",
            "slash command must never carry reply quote prefix"
        );
    }
    drop(captured_after);

    // Regular project chats (not bound to a bot) must not show the Reply button.
    shell.update(cx, |s, cx| {
        s.sidebar_bots.clear();
        s.chat.cached_bots.remove(&key);
        if let Some(log) = s.chat.logs.get_mut(&key) {
            log.bump_layout_revision();
        }
        assert!(s.chat_bot(&key).is_none());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-reply-item").is_none(),
        "regular project chats must not expose the bot Reply button"
    );
}

#[gpui::test]
fn structured_bot_takeover_on_chat_to_term_handles_busy_force_and_keeps_same_session_id(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotEngineMode, BotRpcRequest, BotRpcResponse, BotSessionLifecycle};

    let sid = SessionId(880);
    let bot = structured_bot_for(
        sid,
        BotEngineMode::Structured,
        BotSessionLifecycle::AtRest,
        0,
    );
    let bot_id = bot.id.clone();
    let seen: std::sync::Arc<std::sync::Mutex<Vec<BotRpcRequest>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_rpc = seen.clone();
    let bid_rpc = bot_id.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| {
        seen_rpc.lock().unwrap().push(req.clone());
        match req {
            BotRpcRequest::TakeoverBotTerminal {
                bot_id,
                session_id,
                force,
            } => {
                assert_eq!(bot_id, &bid_rpc);
                assert_eq!(*session_id, sid);
                if *force {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id: bot_id.clone(),
                        session_id: *session_id,
                        pid: 4321,
                    })
                } else {
                    Err(
                        "Cannot switch to terminal while a turn is active (busy); pass force=true to interrupt first."
                            .to_owned(),
                    )
                }
            }
            BotRpcRequest::GetBotChatState { .. } => Ok(BotRpcResponse::BotChatState(Box::new(
                structured_state_snap(bid_rpc.clone(), sid, BotSessionLifecycle::AtRest),
            ))),
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    let (shell, cx) = open(cx, state_path("chat-structured-takeover"));
    cx.simulate_resize(size(px(900.), px(720.)));
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_chat_poll(
            sid,
            snapshot(vec![ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Working on structured turn".into(),
                ..Default::default()
            }]),
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();

    // 1. Toggling Chat -> Term first sends TakeoverBotTerminal { force: false }.
    //    When daemon rejects as busy, stay in Chat View and show inline force confirmation banner.
    shell.update(cx, Shell::toggle_chat_view);
    cx.run_until_parked();

    shell.read_with(cx, |s, cx| {
        assert!(
            s.is_pane_chat_view(pane, cx),
            "pane must stay in Chat View while awaiting busy takeover confirmation"
        );
        assert_eq!(s.layout.session(pane), Some(sid));
    });
    assert!(
        cx.debug_bounds("chat-takeover-busy-banner").is_some(),
        "busy takeover inline confirmation banner must render"
    );
    let force_btn = cx
        .debug_bounds("chat-takeover-force-btn")
        .expect("force takeover button must render");

    // 2. Clicking the force button sends TakeoverBotTerminal { force: true } and switches to Term
    //    attached to the exact same SessionId with zero tab rebind.
    cx.simulate_click(force_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    shell.read_with(cx, |s, cx| {
        assert!(
            !s.is_pane_chat_view(pane, cx),
            "pane must switch to Terminal View after forced takeover succeeds"
        );
        assert_eq!(
            s.layout.session(pane),
            Some(sid),
            "takeover must preserve the exact same SessionId with zero tab rebind"
        );
        assert!(
            !s.should_skip_pty_attach_for_pane(pane, cx),
            "Terminal View after takeover must allow PTY attach"
        );
        let sess = s.sidebar_bots[0]
            .sessions
            .iter()
            .find(|sess| sess.session_id == sid)
            .unwrap();
        assert_eq!(sess.lifecycle, BotSessionLifecycle::PtyTakeover);
        assert_eq!(sess.pid, 4321);
    });
    assert!(cx.debug_bounds("chat-takeover-busy-banner").is_none());

    let recorded = seen.lock().unwrap();
    let takeovers: Vec<bool> = recorded
        .iter()
        .filter_map(|r| match r {
            BotRpcRequest::TakeoverBotTerminal { force, .. } => Some(*force),
            _ => None,
        })
        .collect();
    assert_eq!(
        takeovers,
        vec![false, true],
        "expected force=false followed by force=true TakeoverBotTerminal calls"
    );
}

#[gpui::test]
fn structured_bot_composer_zero_restart_agent_switch_clear_streaming_interrupt_and_prompt(
    cx: &mut TestAppContext,
) {
    use krill_proto::agent_history::ChatQuestionOption;
    use krill_proto::bots::{
        BotEngineMode, BotPendingPromptRequest, BotRpcRequest, BotRpcResponse, BotSessionLifecycle,
        StagedBotSwitch,
    };

    let sid = SessionId(890);
    let bot = structured_bot_for(sid, BotEngineMode::Structured, BotSessionLifecycle::Live, 0);
    let bot_id = bot.id.clone();

    let rpc_log: std::sync::Arc<std::sync::Mutex<Vec<BotRpcRequest>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let wf_log: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

    let rpc_log_bg = rpc_log.clone();
    let bid_bg = bot_id.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| {
        rpc_log_bg.lock().unwrap().push(req.clone());
        match req {
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id,
                session_id,
                target_agent_id,
                ..
            } => {
                let mut snap =
                    structured_state_snap(bot_id.clone(), *session_id, BotSessionLifecycle::Live);
                snap.working = true;
                snap.streaming_reasoning = "Analyzing repository...".to_owned();
                snap.streaming_text = "Preparing answer for you.".to_owned();
                snap.staged_switch = Some(StagedBotSwitch {
                    agent_id: target_agent_id.clone(),
                    model: Some("gpt-5.4".to_owned()),
                    effort: Some("high".to_owned()),
                    permission_mode: None,
                    model_label: Some("GPT-5.4".to_owned()),
                });
                Ok(BotRpcResponse::BotChatState(Box::new(snap)))
            }
            BotRpcRequest::ClearBotChat { bot_id, session_id } => {
                let mut snap =
                    structured_state_snap(bot_id.clone(), *session_id, BotSessionLifecycle::AtRest);
                snap.runtime_fence = 2;
                Ok(BotRpcResponse::BotChatState(Box::new(snap)))
            }
            BotRpcRequest::GetBotChatState { bot_id, session_id } => {
                Ok(BotRpcResponse::BotChatState(Box::new(
                    structured_state_snap(bot_id.clone(), *session_id, BotSessionLifecycle::Live),
                )))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    let wf_log_bg = wf_log.clone();
    let wf_call = std::sync::Arc::new(move |raw: &str| {
        wf_log_bg.lock().unwrap().push(raw.to_owned());
        if raw.contains("\"set_model\"") {
            Ok(serde_json::json!({
                "ok": true,
                "data": {
                    "applied": true,
                    "supported": true,
                    "model": "opus",
                    "label": "Opus"
                }
            })
            .to_string())
        } else {
            Ok(serde_json::json!({
                "ok": true,
                "data": {
                    "supported": true,
                    "current": "sonnet",
                    "items": [
                        {"id": "sonnet", "label": "Sonnet"},
                        {"id": "opus", "label": "Opus"}
                    ]
                }
            })
            .to_string())
        }
    });

    let (shell, cx) = open(cx, state_path("chat-structured-composer"));
    cx.simulate_resize(size(px(960.), px(780.)));
    let key = local_key(sid);
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.chat.workflow_call = Some(wf_call);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_chat_poll(
            sid,
            snapshot(vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "Check status".into(),
                    ..Default::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "Everything is healthy.".into(),
                    ..Default::default()
                },
            ]),
        );
        s.apply_bot_chat_state(
            &key,
            structured_state_snap(bid_bg.clone(), sid, BotSessionLifecycle::Live),
            cx,
        );
        // Simulate restart_required on meta to prove Structured hides restart confirmation while PTY shows it.
        if let Some(log) = s.chat.logs.get_mut(&key) {
            log.meta.restart_required = true;
            log.meta.requested_model = Some("opus".to_owned());
            log.meta.apply_error = Some("Restart required to switch model.".to_owned());
        }
        s.chat.composer_popover.insert(
            key.clone(),
            ModelPickerState {
                mode: ComposerPopoverMode::ModelAndEffort,
                query: String::new(),
                search_input: None,
                _search_sub: None,
                selected_idx: 0,
                list_scroll: gpui::ScrollHandle::new(),
            },
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();

    // 1. Structured mode suppresses RestartBotSession button even if restart_required is set,
    //    and live model selection applies without calling RestartBotSession.
    assert!(
        cx.debug_bounds("chat-model-picker-apply-restart").is_none(),
        "Structured bot session must not display restart confirmation button"
    );
    shell.update(cx, |s, cx| {
        s.select_chat_model(&key, "opus", cx);
    });
    cx.run_until_parked();
    assert!(
        wf_log
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.contains("\"set_model\"") && r.contains("\"opus\"")),
        "structured model selection must send set_model immediately"
    );
    assert!(
        !rpc_log
            .lock()
            .unwrap()
            .iter()
            .any(|r| matches!(r, BotRpcRequest::RestartBotSession { .. })),
        "structured model selection must never invoke RestartBotSession"
    );

    // 2. Legacy PTY mode still surfaces RestartBotSession confirmation when restart_required is true.
    shell.update(cx, |s, cx| {
        s.chat.bot_chat_states.remove(&key);
        if let Some(sess) = s.sidebar_bots[0].sessions.first_mut() {
            sess.engine_mode = BotEngineMode::Pty;
            sess.lifecycle = BotSessionLifecycle::Live;
            sess.pid = 777;
        }
        if let Some(log) = s.chat.logs.get_mut(&key) {
            log.meta.restart_required = true;
            log.meta.requested_model = Some("opus".to_owned());
            log.meta.apply_error = Some("Restart required to switch model.".to_owned());
        }
        s.chat.composer_popover.insert(
            key.clone(),
            ModelPickerState {
                mode: ComposerPopoverMode::ModelAndEffort,
                query: String::new(),
                search_input: None,
                _search_sub: None,
                selected_idx: 0,
                list_scroll: gpui::ScrollHandle::new(),
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-model-picker-apply-restart").is_some(),
        "Legacy PTY bot session must retain RestartBotSession fallback action"
    );

    // Restore Structured mode for agent switcher, staged badge, streaming, interrupt, prompt, /clear.
    shell.update(cx, |s, cx| {
        s.chat.composer_popover.remove(&key);
        if let Some(sess) = s.sidebar_bots[0].sessions.first_mut() {
            sess.engine_mode = BotEngineMode::Structured;
            sess.lifecycle = BotSessionLifecycle::Live;
            sess.pid = 0;
        }
        s.apply_bot_chat_state(
            &key,
            structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live),
            cx,
        );
        cx.notify();
    });
    cx.run_until_parked();

    // 3. Compact in-place Agent Switcher -> SwitchBotSessionAgent -> staged badge + live streaming preview.
    let agent_btn = cx
        .debug_bounds("chat-composer-agent")
        .expect("structured composer must render compact agent switcher chip");
    cx.simulate_click(agent_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-bot-agent-picker").is_some(),
        "agent switcher popover must open"
    );
    let codex_opt = cx
        .debug_bounds("chat-bot-agent-option-codex")
        .expect("codex option must appear in agent switcher");
    cx.simulate_click(codex_opt.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::SwitchBotSessionAgent {
                bot_id: bid,
                session_id,
                target_agent_id,
                ..
            } if *bid == bot_id && *session_id == sid && target_agent_id == "codex"
        )),
        "clicking agent option must send SwitchBotSessionAgent"
    );
    assert!(
        cx.debug_bounds("chat-staged-switch-badge").is_some(),
        "staged_switch during busy turn must render compact staged-switch badge"
    );
    assert!(
        cx.debug_bounds("chat-streaming-preview").is_some(),
        "working structured session with streaming output must render streaming preview"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning").is_some(),
        "streaming_reasoning preview must render"
    );
    assert!(
        cx.debug_bounds("chat-streaming-text").is_some(),
        "streaming_text preview must render"
    );

    // 4. Interrupt action while working calls InterruptBotTurn.
    let interrupted = shell.update(cx, |s, cx| s.interrupt_chat_turn(&key, cx));
    assert!(
        interrupted,
        "interrupt_chat_turn must succeed for working structured bot"
    );
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::InterruptBotTurn {
                bot_id: bid,
                session_id,
            } if *bid == bot_id && *session_id == sid
        )),
        "interrupting working structured turn must invoke InterruptBotTurn"
    );

    // 5. Inline BotPendingPromptRequest card renders and approves via RespondBotStructuredPrompt.
    shell.update(cx, |s, cx| {
        let mut snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        snap.working = true;
        snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "perm-req-42".to_owned(),
            kind: "permission".to_owned(),
            title: "Allow Bash command".to_owned(),
            text: "Run cargo test".to_owned(),
            tool_name: "Bash".to_owned(),
            options: Vec::new(),
            multi_select: false,
        });
        s.apply_bot_chat_state(&key, snap, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-structured-prompt-card").is_some(),
        "pending_prompt must render inline structured prompt card"
    );
    let approve_btn = cx
        .debug_bounds("chat-structured-prompt-approve")
        .expect("permission prompt card must render approve button");
    cx.simulate_click(approve_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::RespondBotStructuredPrompt {
                bot_id: bid,
                session_id,
                request_id,
                approved: true,
                ..
            } if *bid == bot_id && *session_id == sid && request_id == "perm-req-42"
        )),
        "clicking approve must send RespondBotStructuredPrompt with approved=true"
    );

    // A command longer than the window scrolls inside the card: the buttons that answer it and
    // the composer below stay on screen.
    shell.update(cx, |s, cx| {
        let mut snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        snap.working = true;
        snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "perm-req-43".to_owned(),
            kind: "permission".to_owned(),
            title: "Allow Bash command".to_owned(),
            text: "echo one more line\n".repeat(400),
            tool_name: "Bash".to_owned(),
            options: Vec::new(),
            multi_select: false,
        });
        s.apply_bot_chat_state(&key, snap, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let window_height = cx.update(|window, _| window.viewport_size().height);
    for selector in ["chat-structured-prompt-approve", "desktop-chat-composer"] {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert!(
            bounds.top() >= gpui::px(0.) && bounds.bottom() <= window_height,
            "{selector} must stay on screen: {bounds:?} in {window_height:?}"
        );
    }

    // Also verify option-choice prompt card sends selected answer via RespondBotStructuredPrompt.
    shell.update(cx, |s, cx| {
        let mut snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        snap.working = true;
        snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "q-req-7".to_owned(),
            kind: "question".to_owned(),
            title: "Choose deployment target".to_owned(),
            text: "Which environment?".to_owned(),
            tool_name: String::new(),
            options: vec![
                ChatQuestionOption {
                    label: "Staging".to_owned(),
                    description: "Safe preview".to_owned(),
                },
                ChatQuestionOption {
                    label: "Production".to_owned(),
                    description: "Live rollout".to_owned(),
                },
            ],
            multi_select: false,
        });
        s.apply_bot_chat_state(&key, snap, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let opt0 = cx
        .debug_bounds("chat-structured-prompt-option-0")
        .expect("question option button must render");
    let explained = cx
        .debug_bounds("chat-structured-prompt-option-description-0")
        .expect("an option's explanation must be readable before it is picked");
    assert!(
        explained.size.width > gpui::px(0.) && opt0.contains(&explained.center()),
        "the explanation belongs inside its option: {explained:?} in {opt0:?}"
    );
    cx.simulate_click(opt0.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::RespondBotStructuredPrompt {
                bot_id: bid,
                session_id,
                request_id,
                selected_options,
                ..
            } if *bid == bot_id
                && *session_id == sid
                && request_id == "q-req-7"
                && selected_options == &["Staging"]
        )),
        "clicking option button must send RespondBotStructuredPrompt with selected answer"
    );

    // 6. `/clear` calls ClearBotChat without closing the tab or wiping existing history.
    shell.update(cx, |s, cx| {
        s.execute_chat_clear(&key, pane, None, cx);
    });
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::ClearBotChat {
                bot_id: bid,
                session_id,
            } if *bid == bot_id && *session_id == sid
        )),
        "/clear on structured bot must call ClearBotChat"
    );
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.layout.session(pane),
            Some(sid),
            "/clear must keep the same tab and SessionId open"
        );
        assert!(
            s.chat.logs.get(&key).is_some_and(|l| !l.items.is_empty()),
            "/clear must preserve prior transcript history above the divider"
        );
    });
}

#[gpui::test]
fn bot_clear_and_frame_closed_keep_tab_open_clean_pending_and_rollback_on_error(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{
        BotEngineMode, BotPendingPromptRequest, BotRpcRequest, BotRpcResponse, BotSessionLifecycle,
    };
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};

    let sid = SessionId(891);
    let mut bot = structured_bot_for(sid, BotEngineMode::Pty, BotSessionLifecycle::Live, 43075);
    bot.agent_id = "agy".to_owned();
    let bot_id = bot.id.clone();

    let fail_clear = std::sync::Arc::new(AtomicBool::new(false));
    let fail_clear_bg = fail_clear.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::ClearBotChat { bot_id, session_id } => {
            if fail_clear_bg.load(Ordering::SeqCst) {
                return Err("clear rpc failed".to_owned());
            }
            let mut snap =
                structured_state_snap(bot_id.clone(), *session_id, BotSessionLifecycle::AtRest);
            snap.engine_mode = BotEngineMode::Pty;
            snap.active_agent_id = "agy".to_owned();
            snap.runtime_fence = 2;
            Ok(BotRpcResponse::BotChatState(Box::new(snap)))
        }
        BotRpcRequest::GetBotChatState { bot_id, session_id } => {
            if fail_clear_bg.load(Ordering::SeqCst) {
                return Err("daemon busy".to_owned());
            }
            let mut snap =
                structured_state_snap(bot_id.clone(), *session_id, BotSessionLifecycle::Live);
            snap.engine_mode = BotEngineMode::Pty;
            snap.active_agent_id = "agy".to_owned();
            Ok(BotRpcResponse::BotChatState(Box::new(snap)))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let (shell, cx) = open(cx, state_path("bot-clear-frame-closed"));
    let key = local_key(sid);
    let (ours, _peer) = UnixStream::pair().unwrap();
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_bot_pane(pane, true);
        s.layout.set_chat_view(pane, false); // Start in Term View with live PTY attached
        s.attach_test(pane, sid, ours, cx);
        let mut live_snap =
            structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::PtyTakeover);
        live_snap.engine_mode = BotEngineMode::Pty;
        live_snap.active_agent_id = "agy".to_owned();
        live_snap.working = true;
        live_snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "perm-before-clear".to_owned(),
            kind: "permission".to_owned(),
            title: "Confirm".to_owned(),
            text: "Allow?".to_owned(),
            tool_name: "Bash".to_owned(),
            options: Vec::new(),
            multi_select: false,
        });
        s.chat.bot_chat_states.insert(key.clone(), live_snap);
        pane
    });
    cx.run_until_parked();

    // 1. Incoming `Frame::Closed` on a live attached bot tab MUST keep tab open and detach live.
    shell.update(cx, |s, cx| {
        assert!(!s.on_frame(pane, krill_proto::screen::kind::CLOSED, &[0], cx));
        assert!(
            s.layout.pane_exists(pane),
            "Frame::Closed must NEVER close a bot tab"
        );
        assert_eq!(s.layout.session(pane), Some(sid));
        assert!(
            !s.live.contains_key(&pane),
            "Frame::Closed on bot tab must detach stale Live handle"
        );
        assert!(
            !s.workspace_closing.contains(&key),
            "Frame::Closed on bot tab must NEVER insert into workspace_closing"
        );
    });

    // 2. `/clear` RPC error rolls back optimistic AtRest state instead of hiding active prompt.
    let (ours2, _peer2) = UnixStream::pair().unwrap();
    fail_clear.store(true, Ordering::SeqCst);
    shell.update(cx, |s, cx| {
        s.layout.set_chat_view(pane, false);
        s.attach_test(pane, sid, ours2, cx);
        let mut snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        snap.working = true;
        snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "perm-rollback".to_owned(),
            kind: "permission".to_owned(),
            title: "Confirm".to_owned(),
            text: "Keep me on error".to_owned(),
            tool_name: "Bash".to_owned(),
            options: Vec::new(),
            multi_select: false,
        });
        s.chat.bot_chat_states.insert(key.clone(), snap);
        s.execute_chat_clear(&key, pane, None, cx);
        // Proactively detached live and returned to Chat View before RPC completes.
        assert!(!s.live.contains_key(&pane));
        assert_eq!(s.layout.chat_view(pane), Some(true));
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(s.layout.pane_exists(pane));
        assert!(s.notice.is_some());
        let st = s.bot_chat_state(&key).expect("bot state rolled back");
        assert!(
            st.pending_prompt
                .as_ref()
                .is_some_and(|p| p.request_id == "perm-rollback"),
            "ClearBotChat Err must roll back optimistic AtRest state"
        );
    });

    // 3. `/clear` success clears pending/queued/rebased state cleanly and keeps the tab open.
    fail_clear.store(false, Ordering::SeqCst);
    shell.update(cx, |s, cx| {
        s.chat.pending_prompts.insert(
            key.clone(),
            vec![PendingChatPrompt {
                id: 1,
                display_text: "old".into(),
                submitted_payload: "old".into(),
                attachments: Vec::new(),
                status: PendingStatus::Sending,
                origin_item: 0,
                submitted_at_ms: 0,
            }],
        );
        s.chat.pending_epochs.insert((key.clone(), 1), 0);
        s.chat.rebased_pending_prompts.insert((key.clone(), 1));
        s.chat
            .logs
            .entry(key.clone())
            .or_default()
            .queued_prompts
            .push_back(QueuedChatPrompt {
                id: 2,
                display_text: "stale queued".into(),
                submitted_payload: "stale queued".into(),
                attachments: Vec::new(),
            });
        s.execute_chat_clear(&key, pane, None, cx);
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(s.layout.pane_exists(pane));
        assert_eq!(s.layout.session(pane), Some(sid));
        assert!(!s.chat.pending_prompts.contains_key(&key));
        assert!(s.chat.pending_epochs.is_empty());
        assert!(s.chat.rebased_pending_prompts.is_empty());
        assert!(
            s.chat
                .logs
                .get(&key)
                .is_none_or(|l| l.queued_prompts.is_empty()),
            "successful /clear must drop pre-clear queued prompts"
        );
    });
}

#[gpui::test]
fn cold_startup_defers_restored_bot_and_chat_panes_until_list_bots_settles(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotEngineMode, BotSessionLifecycle};

    let sid_marked = SessionId(892);
    let sid_legacy = SessionId(893);
    let (shell, cx) = open(cx, state_path("cold-startup-bot-defer"));
    let (p_marked, p_legacy) = shell.update(cx, |s, cx| {
        let p_marked = s.layout.focused().unwrap();
        s.layout.set_session(p_marked, sid_marked);
        s.layout.set_chat_view(p_marked, true);
        s.layout.set_bot_pane(p_marked, true);

        s.layout.new_tab();
        let p_legacy = s.layout.focused().unwrap();
        s.layout.set_session(p_legacy, sid_legacy);
        s.layout.set_chat_view(p_legacy, true);

        s.bot_ui.loaded = false;
        s.bot_ui.hosts.clear();
        s.mark_restored_chat_panes_for_bot_probe();

        assert!(s.should_defer_cold_bot_attach_for_pane(p_marked, cx));
        assert!(s.should_defer_cold_bot_attach_for_pane(p_legacy, cx));
        (p_marked, p_legacy)
    });

    // Once ListBots settles and identifies `sid_legacy` as an AtRest bot, the marker is stamped,
    // deferral clears, and `should_skip_pty_attach_for_pane` keeps the AtRest bot out of `live`.
    shell.update(cx, |s, cx| {
        let bot = structured_bot_for(
            sid_legacy,
            BotEngineMode::Structured,
            BotSessionLifecycle::AtRest,
            0,
        );
        s.sidebar_bots = vec![bot];
        s.bot_ui.loaded = true;
        s.reconcile_restored_bot_panes_after_probe(cx);
        assert!(
            s.layout.is_bot_pane(p_legacy),
            "ListBots reconcile must stamp persisted bot_pane marker on legacy bot tab"
        );
        assert!(!s.should_defer_cold_bot_attach_for_pane(p_marked, cx));
        assert!(!s.should_defer_cold_bot_attach_for_pane(p_legacy, cx));
        assert!(s.should_skip_pty_attach_for_pane(p_legacy, cx));
        assert!(!s.live.contains_key(&p_legacy));
    });
}

#[gpui::test]
fn opening_at_rest_bot_under_terminal_default_and_takeover_detaches_stale_live(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotEngineMode, BotRpcRequest, BotRpcResponse, BotSessionLifecycle};

    let sid = SessionId(894);
    let bot = structured_bot_for(
        sid,
        BotEngineMode::Structured,
        BotSessionLifecycle::AtRest,
        0,
    );
    let bot_id = bot.id.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::TakeoverBotTerminal {
            bot_id, session_id, ..
        } => Ok(BotRpcResponse::SessionStarted {
            bot_id: bot_id.clone(),
            session_id: *session_id,
            pid: 5511,
        }),
        _ => Ok(BotRpcResponse::Ok),
    });

    let (shell, cx) = open(cx, state_path("at-rest-terminal-default-takeover"));
    cx.update(|_, cx| {
        assert_eq!(
            krill_app_core::settings::default_view_mode(cx),
            krill_app_core::settings::DefaultViewMode::Terminal,
            "default view mode must start as Terminal for this regression test"
        );
    });
    let key = local_key(sid);
    let pane = shell.update(cx, |s, cx| {
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        s.open_bot_session_on(&krill_app_core::hosts::HostId::Local, &bot_id, sid, cx);
        let pane = s.layout.focused().unwrap();
        assert_eq!(
            s.layout.chat_view(pane),
            Some(true),
            "opening AtRest bot under DefaultViewMode::Terminal must set chat_view inside change()"
        );
        assert!(s.layout.is_bot_pane(pane));
        assert!(
            !s.live.contains_key(&pane),
            "opening AtRest bot must not insert bogus Live entry"
        );
        assert!(
            matches!(s.chat.focus_pending, Some(ChatFocus::Composer(ref k)) if k == &key),
            "opening AtRest bot must queue Composer focus instead of stealing focus to terminal"
        );
        // Simulate a stale occupied Live handle before clicking [Term] takeover.
        s.live
            .insert(pane, crate::shell::Live::new(Task::ready(())));
        // Returning to Chat View when should_skip_pty_attach_for_pane is true drops stale Live.
        s.set_pane_chat_view(pane, true, cx);
        assert!(
            !s.live.contains_key(&pane),
            "set_pane_chat_view(true) must drop stale Live handle for AtRest/Structured bot"
        );
        // Re-insert stale Live handle and invoke takeover -> must remove stale Live before sync!
        s.live
            .insert(pane, crate::shell::Live::new(Task::ready(())));
        s.takeover_bot_terminal_for_pane(pane, key.clone(), bot_id.clone(), false, None, cx);
        pane
    });
    cx.run_until_parked();

    shell.read_with(cx, |s, _| {
        assert_eq!(s.layout.chat_view(pane), Some(false));
        assert!(
            !s.live.contains_key(&pane),
            "takeover_bot_terminal_for_pane must remove stale Live before set_pane_chat_view(false)"
        );
    });
}

#[gpui::test]
fn structured_working_state_close_guard_queue_flush_esc_and_freeform_question(
    cx: &mut TestAppContext,
) {
    use krill_proto::agent_history::ChatQuestionOption;
    use krill_proto::bots::{
        BotEngineMode, BotPendingPromptRequest, BotRpcRequest, BotRpcResponse, BotSessionLifecycle,
    };

    let sid = SessionId(895);
    let mut bot = structured_bot_for(sid, BotEngineMode::Structured, BotSessionLifecycle::Live, 0);
    // Its Home would take the follow-up at once.
    bot.sessions[0].kind = krill_proto::bots::BotSessionKind::Chat;
    let bot_id = bot.id.clone();
    let rpc_log: std::sync::Arc<std::sync::Mutex<Vec<BotRpcRequest>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let rpc_log_bg = rpc_log.clone();
    let turn_working = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let turn_working_bg = turn_working.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| {
        rpc_log_bg.lock().unwrap().push(req.clone());
        match req {
            BotRpcRequest::GetBotChatState { bot_id, session_id } => {
                let mut snap =
                    structured_state_snap(bot_id.clone(), *session_id, BotSessionLifecycle::Live);
                snap.working = turn_working_bg.load(std::sync::atomic::Ordering::SeqCst);
                Ok(BotRpcResponse::BotChatState(Box::new(snap)))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    let (shell, cx) = open(cx, state_path("structured-working-freeform-question"));
    cx.simulate_resize(size(px(960.), px(780.)));
    let key = local_key(sid);
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_chat_poll(sid, snapshot(Vec::new()));
        let mut working_snap =
            structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        working_snap.working = true;
        s.apply_bot_chat_state(&key, working_snap, cx);
        // Confirm sidebar PTY session is absent (pure Structured), yet shell recognizes Working.
        assert!(s.sidebar.read(cx).session_on(&key.0, key.1).is_none());
        assert!(
            s.pane_is_running(pane, cx),
            "Cmd+W close guard must treat working structured bot as running"
        );
        assert!(
            !s.prompt_cache_timer_active(&key, cx),
            "cache timer must not tick while structured bot is working"
        );
        // Queue a follow-up prompt and verify flush does NOT fire while Working.
        s.chat
            .logs
            .entry(key.clone())
            .or_default()
            .queued_prompts
            .push_back(QueuedChatPrompt {
                id: 1,
                display_text: "follow up".into(),
                submitted_payload: "follow up".into(),
                attachments: Vec::new(),
            });
        s.flush_queued_chat_prompt_if_ready(&key, cx);
        assert_eq!(
            s.chat.logs.get(&key).map(|l| l.queued_prompts.len()),
            Some(1),
            "flush must not send queued follow-up while structured bot is Working"
        );
        pane
    });
    cx.run_until_parked();

    // Esc outside composer interrupts the working structured turn via InterruptBotTurn.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::InterruptBotTurn { bot_id: bid, session_id }
            if *bid == bot_id && *session_id == sid
        )),
        "Esc outside composer must interrupt working structured bot"
    );

    // Free-form structured `question` (`options.is_empty()`) renders text input + Submit, NOT Approve.
    shell.update(cx, |s, cx| {
        let mut q_snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        q_snap.working = true;
        q_snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "q-freeform-1".to_owned(),
            kind: "question".to_owned(),
            title: "Target branch".to_owned(),
            text: "Which branch should I deploy?".to_owned(),
            tool_name: String::new(),
            options: Vec::new(),
            multi_select: false,
        });
        s.apply_bot_chat_state(&key, q_snap, cx);
        // Queued prompt must also stay held while Waiting on a pending_prompt.
        s.flush_queued_chat_prompt_if_ready(&key, cx);
        assert_eq!(
            s.chat.logs.get(&key).map(|l| l.queued_prompts.len()),
            Some(1),
            "flush must not fire while structured prompt is Waiting"
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-structured-prompt-input").is_some(),
        "free-form structured question must render text input"
    );
    assert!(
        cx.debug_bounds("chat-structured-prompt-approve").is_none(),
        "free-form structured question must NOT render Approve button"
    );
    let q_input = shell.read_with(cx, |s, _| {
        s.chat
            .bot_structured_prompt_inputs
            .get(&(key.clone(), "q-freeform-1".to_owned()))
            .cloned()
            .expect("free-form prompt input state must be created")
    });
    cx.update(|window, cx| {
        q_input.update(cx, |state, cx| {
            state.set_value("release/v0.5.22", window, cx);
        });
    });
    cx.run_until_parked();
    let submit_btn = cx
        .debug_bounds("chat-structured-prompt-submit")
        .expect("free-form question must render Submit button");
    cx.simulate_click(submit_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::RespondBotStructuredPrompt {
                request_id,
                approved: true,
                answer_text,
                ..
            } if request_id == "q-freeform-1" && answer_text.as_deref() == Some("release/v0.5.22")
        )),
        "free-form question Submit must send answer_text via RespondBotStructuredPrompt"
    );

    // Optioned question also exposes custom-answer input + submit.
    shell.update(cx, |s, cx| {
        let mut opt_snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        opt_snap.working = true;
        opt_snap.pending_prompt = Some(BotPendingPromptRequest {
            request_id: "q-opt-custom-2".to_owned(),
            kind: "question".to_owned(),
            title: "Pick region".to_owned(),
            text: "Choose a region or type custom".to_owned(),
            tool_name: String::new(),
            options: vec![ChatQuestionOption {
                label: "us-east-1".to_owned(),
                description: String::new(),
            }],
            multi_select: false,
        });
        s.apply_bot_chat_state(&key, opt_snap, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-structured-prompt-custom-input")
            .is_some()
    );
    let custom_input = shell.read_with(cx, |s, _| {
        s.chat
            .bot_structured_prompt_inputs
            .get(&(key.clone(), "q-opt-custom-2".to_owned()))
            .cloned()
            .expect("custom answer input must exist")
    });
    cx.update(|window, cx| {
        custom_input.update(cx, |state, cx| {
            state.set_value("ap-northeast-2", window, cx);
        });
    });
    cx.run_until_parked();
    let custom_submit = cx
        .debug_bounds("chat-structured-prompt-custom-submit")
        .expect("optioned question custom submit must render");
    cx.simulate_click(custom_submit.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::RespondBotStructuredPrompt {
                request_id,
                approved: true,
                answer_text,
                ..
            } if request_id == "q-opt-custom-2" && answer_text.as_deref() == Some("ap-northeast-2")
        )),
        "optioned question custom submit must send custom answer_text"
    );

    // Transitioning `working: true -> false` in `apply_bot_chat_state` flushes the queued follow-up.
    turn_working.store(false, std::sync::atomic::Ordering::SeqCst);
    shell.update(cx, |s, cx| {
        let mut done_snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        done_snap.working = false;
        done_snap.pending_prompt = None;
        s.apply_bot_chat_state(&key, done_snap, cx);
    });
    cx.run_until_parked();
    assert!(
        rpc_log.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::SendBotChatPrompt { prompt, .. } if prompt == "follow up"
        )),
        "apply_bot_chat_state(finished_turn) must flush queued follow-up prompt"
    );
    let _ = pane;
}

#[gpui::test]
fn sync_bot_composers_preserves_switched_agent_cmd_enter_commits_ime_and_narrow_toolbar_fits(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    use krill_proto::bots::{
        BotEngineMode, BotRpcRequest, BotRpcResponse, BotSessionLifecycle, StagedBotSwitch,
    };

    let sid = SessionId(896);
    let bot = structured_bot_for(sid, BotEngineMode::Structured, BotSessionLifecycle::Live, 0);
    let bot_id = bot.id.clone();
    let rpc_log: std::sync::Arc<std::sync::Mutex<Vec<BotRpcRequest>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let rpc_log_bg = rpc_log.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| {
        rpc_log_bg.lock().unwrap().push(req.clone());
        Ok(BotRpcResponse::Ok)
    });

    let (shell, cx) = open(cx, state_path("switched-agent-ime-narrow-toolbar"));
    cx.simulate_resize(size(px(380.), px(780.)));
    let key = local_key(sid);
    let pane = shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_chat_poll(sid, snapshot(Vec::new()));
        // Session switched in-place to `codex`, while bot config default stays `claude`.
        let mut codex_snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
        codex_snap.active_agent_id = "codex".to_owned();
        codex_snap.working = true;
        codex_snap.staged_switch = Some(StagedBotSwitch {
            agent_id: "claude".to_owned(),
            model: Some("opus".to_owned()),
            effort: Some("high".to_owned()),
            permission_mode: None,
            model_label: Some("Opus 5.5 Extended".to_owned()),
        });
        s.apply_bot_chat_state(&key, codex_snap.clone(), cx);
        // Prime bot_config_fingerprints, then edit an unrelated bot setting (updated_at_ms bump).
        s.sync_open_bot_chat_composers(cx);
        s.sidebar_bots[0].updated_at_ms = s.sidebar_bots[0].updated_at_ms.saturating_add(1000);
        s.sidebar_bots[0].name = "Renamed Bot".to_owned();
        s.sync_open_bot_chat_composers(cx);
        assert_eq!(
            s.chat.logs.get(&key).map(|l| l.agent.as_str()),
            Some("codex"),
            "editing unrelated bot setting must preserve in-place-switched log.agent"
        );
        // Even if log.agent diverged, apply_bot_chat_state with identical snap must reconcile it.
        if let Some(log) = s.chat.logs.get_mut(&key) {
            log.agent = "claude".to_owned();
        }
        s.apply_bot_chat_state(&key, codex_snap, cx);
        assert_eq!(
            s.chat.logs.get(&key).map(|l| l.agent.as_str()),
            Some("codex"),
            "apply_bot_chat_state must reconcile diverged log.agent even on unchanged snapshot"
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();

    // Narrow 380px split pane with staged switch + agent chip + model + effort + Queue/Steer/Stop
    // must keep Stop button within composer bounds (no horizontal clip).
    let composer = cx
        .debug_bounds("desktop-chat-composer")
        .expect("composer must render on 380px pane");
    let stop_btn = cx
        .debug_bounds("desktop-chat-stop")
        .expect("stop button must render while working");
    assert!(
        stop_btn.right() <= composer.right() + px(1.),
        "Stop button must not overflow composer right edge on narrow 380px split pane: stop={stop_btn:?} composer={composer:?}"
    );
    let agent = cx.debug_bounds("chat-composer-agent").unwrap();
    cx.simulate_mouse_move(agent.center(), None, gpui::Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("tooltip:chat-composer-agent").is_some(),
        "an agent chip cut down to its icon must still name the agent"
    );

    // Cmd+Enter (`submit_alternate_chat_prompt`) commits active Korean IME marked text and queues/submits.
    let input = shell.read_with(cx, |s, _| s.chat.inputs[&key].0.clone());
    cx.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.replace_and_mark_text_in_range(None, "한", None, window, cx);
        });
        shell.update(cx, |s, cx| {
            s.submit_alternate_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        let queued = s
            .chat
            .logs
            .get(&key)
            .map_or(0, |l| l.queued_prompts.len());
        let sent = rpc_log
            .lock()
            .unwrap()
            .iter()
            .any(|r| matches!(r, BotRpcRequest::SendBotChatPrompt { prompt, .. } if prompt == "한"));
        assert!(
            queued > 0 || sent,
            "Cmd+Enter during active Korean IME composition must commit marked text and queue/submit"
        );
    });
    let _ = pane;
}

#[gpui::test]
fn chat_composer_omits_voice_mic_when_pipito_not_ready_and_shows_when_ready(
    cx: &mut TestAppContext,
) {
    let (shell, cx) = fixture(cx, "chat-composer-pipito-mic-visibility", Vec::new());

    // By default pipito_ready is false -> composer must NOT render composer-voice-mic.
    assert!(
        cx.debug_bounds("desktop-chat-composer").is_some(),
        "chat composer should render"
    );
    assert!(
        cx.debug_bounds("composer-voice-mic").is_none(),
        "chat composer must omit composer-voice-mic when Pipito is not ready"
    );

    // Flipping pipito_ready to true makes composer-voice-mic appear immediately.
    shell.update(cx, |s, cx| {
        s.voice.pipito_ready = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-voice-mic").is_some(),
        "chat composer must render composer-voice-mic when Pipito is ready"
    );

    // Flipping pipito_ready back to false removes composer-voice-mic cleanly.
    shell.update(cx, |s, cx| {
        s.voice.pipito_ready = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-voice-mic").is_none(),
        "chat composer must remove composer-voice-mic when Pipito stops"
    );
}

#[gpui::test]
fn chat_streaming_reasoning_renders_translation_by_default_and_toggles_original(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotEngineMode, BotRpcRequest, BotRpcResponse, BotSessionLifecycle};

    let sid = SessionId(941);
    let bot = structured_bot_for(sid, BotEngineMode::Structured, BotSessionLifecycle::Live, 0);
    let bot_id = bot.id.clone();
    let mut snap = structured_state_snap(bot_id.clone(), sid, BotSessionLifecycle::Live);
    snap.working = true;
    snap.streaming_reasoning = "Analyzing repository layout...".to_owned();
    snap.streaming_reasoning_translated = Some("저장소 구조를 분석하고 있습니다...".to_owned());

    let rpc_snap = snap.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::GetBotChatState { .. } => {
            Ok(BotRpcResponse::BotChatState(Box::new(rpc_snap.clone())))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let (shell, cx) = open(cx, state_path("chat-streaming-thinking-translate"));
    cx.simulate_resize(size(px(900.), px(720.)));
    let key = local_key(sid);
    shell.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid);
        s.layout.set_chat_view(pane, true);
        s.apply_bot_chat_state(&key, snap.clone(), cx);
        cx.notify();
    });
    cx.run_until_parked();

    // (a) Collapsed by default: header/toggle visible, body hidden, orig toggle hidden.
    assert!(
        cx.debug_bounds("chat-streaming-reasoning").is_some(),
        "live streaming reasoning block must render"
    );
    let expand_toggle = cx
        .debug_bounds("chat-streaming-reasoning-toggle")
        .expect("live streaming reasoning collapse toggle must render");
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-body").is_none(),
        "live streaming reasoning body must be collapsed by default"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-toggle-orig")
            .is_none(),
        "original/translation toggle button must be hidden while collapsed"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-translated-badge")
            .is_some(),
        "translated badge must appear in header when showing translated live reasoning"
    );
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.is_streaming_reasoning_expanded(&key));
        assert!(
            !s.chat.rendered_streaming_reasoning.contains_key(&key),
            "collapsed streaming reasoning must not populate rendered_streaming_reasoning"
        );
        assert!(!s.chat.is_showing_original_thinking_live(&key));
    });

    // (b) Clicking header toggle expands body with Korean translation, badge, and orig button.
    cx.simulate_click(expand_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-body").is_some(),
        "live streaming reasoning body must appear after clicking toggle"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-translated-badge")
            .is_some(),
        "translated badge must appear when showing translated live reasoning"
    );
    shell.read_with(cx, |s, _| {
        assert!(s.chat.is_streaming_reasoning_expanded(&key));
        assert_eq!(
            s.chat
                .rendered_streaming_reasoning
                .get(&key)
                .map(String::as_str),
            Some("저장소 구조를 분석하고 있습니다...")
        );
        assert!(!s.chat.is_showing_original_thinking_live(&key));
    });

    // (c) Clicking orig toggle switches to English, hides badge, keeps expanded; clicking again
    //     returns to Korean translation.
    let toggle_btn = cx
        .debug_bounds("chat-streaming-reasoning-toggle-orig")
        .expect("live streaming reasoning toggle button must render when expanded");
    cx.simulate_click(toggle_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-body").is_some(),
        "toggling original/translation must keep streaming reasoning expanded"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-translated-badge")
            .is_none(),
        "translated badge must hide when showing original live reasoning"
    );
    shell.read_with(cx, |s, _| {
        assert!(s.chat.is_streaming_reasoning_expanded(&key));
        assert_eq!(
            s.chat
                .rendered_streaming_reasoning
                .get(&key)
                .map(String::as_str),
            Some("Analyzing repository layout...")
        );
        assert!(s.chat.is_showing_original_thinking_live(&key));
    });

    let toggle_btn = cx
        .debug_bounds("chat-streaming-reasoning-toggle-orig")
        .expect("toggle button must remain visible when showing original");
    cx.simulate_click(toggle_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-body").is_some(),
        "toggling back to translation must keep streaming reasoning expanded"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-translated-badge")
            .is_some(),
        "translated badge must reappear after toggling back to translation"
    );
    shell.read_with(cx, |s, _| {
        assert!(s.chat.is_streaming_reasoning_expanded(&key));
        assert_eq!(
            s.chat
                .rendered_streaming_reasoning
                .get(&key)
                .map(String::as_str),
            Some("저장소 구조를 분석하고 있습니다...")
        );
        assert!(!s.chat.is_showing_original_thinking_live(&key));
    });

    // (d) Clicking header toggle again collapses back.
    let expand_toggle = cx
        .debug_bounds("chat-streaming-reasoning-toggle")
        .expect("live streaming reasoning collapse toggle must remain visible");
    cx.simulate_click(expand_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-body").is_none(),
        "live streaming reasoning body must hide after collapsing again"
    );
    assert!(
        cx.debug_bounds("chat-streaming-reasoning-toggle-orig")
            .is_none(),
        "orig toggle button must hide after collapsing again"
    );
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.is_streaming_reasoning_expanded(&key));
        assert!(!s.chat.rendered_streaming_reasoning.contains_key(&key));
    });

    // (e) Translation-only update preserves expanded + `:live` override; finishing/clearing turn
    //     resets both expansion state and `:live` original override.
    let expand_toggle = cx
        .debug_bounds("chat-streaming-reasoning-toggle")
        .expect("live streaming reasoning collapse toggle must render");
    cx.simulate_click(expand_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let toggle_btn = cx
        .debug_bounds("chat-streaming-reasoning-toggle-orig")
        .expect("orig toggle button must render when expanded");
    cx.simulate_click(toggle_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(s.chat.is_streaming_reasoning_expanded(&key));
        assert!(s.chat.is_showing_original_thinking_live(&key));
    });

    let mut translation_only_snap = snap.clone();
    translation_only_snap.streaming_reasoning.clear();
    translation_only_snap.streaming_reasoning_translated = Some("번역만 도착한 상태...".to_owned());
    shell.update(cx, |s, cx| {
        s.apply_bot_chat_state(&key, translation_only_snap, cx);
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat.is_streaming_reasoning_expanded(&key),
            "translation-only streaming reasoning must not reset expansion state"
        );
        assert!(
            s.chat.is_showing_original_thinking_live(&key),
            "translation-only streaming reasoning must not reset live original override"
        );
    });

    let mut done_snap = snap;
    done_snap.working = false;
    done_snap.lifecycle = BotSessionLifecycle::AtRest;
    done_snap.streaming_reasoning.clear();
    done_snap.streaming_reasoning_translated = None;
    shell.update(cx, |s, cx| {
        s.apply_bot_chat_state(&key, done_snap, cx);
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            !s.chat.is_showing_original_thinking_live(&key),
            "live original override must clear when turn finishes"
        );
        assert!(
            !s.chat.is_streaming_reasoning_expanded(&key),
            "streaming reasoning expansion state must clear when turn finishes"
        );
    });
}

#[gpui::test]
fn chat_solo_reasoning_and_work_run_toggle_translation_and_copy_displayed_text(
    cx: &mut TestAppContext,
) {
    // 1. Solo Reasoning card with translated_text shows Korean by default, toggles to English,
    //    and `chat-reasoning-copy` copies whichever text is currently displayed.
    let (shell, cx) = fixture(
        cx,
        "chat-solo-reasoning-translate-copy",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "확인해줘".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: "Checking original English reasoning".into(),
                translated_text: Some("원본 영어 생각 과정을 한국어로 확인 중".into()),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "완료했습니다.".into(),
                ..Default::default()
            },
        ],
    );

    assert!(
        cx.debug_bounds("chat-reasoning-translated-badge").is_some(),
        "solo reasoning card must show translated badge by default"
    );
    let disclosure = cx
        .debug_bounds("chat-disclosure")
        .expect("solo reasoning disclosure must render");
    cx.simulate_click(disclosure.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    let copy_btn = cx
        .debug_bounds("chat-reasoning-copy")
        .expect("chat-reasoning-copy must render when expanded");
    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let copied_ko = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(
        copied_ko, "원본 영어 생각 과정을 한국어로 확인 중",
        "chat-reasoning-copy must copy translated text when translation is displayed"
    );

    // Click "원문 보기" -> badge hides and copy button copies original English text.
    let orig_btn = cx
        .debug_bounds("chat-reasoning-toggle-orig")
        .expect("chat-reasoning-toggle-orig must render when translated_text is present");
    cx.simulate_click(orig_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-reasoning-translated-badge").is_none(),
        "translated badge must hide after switching to original"
    );
    let copy_btn = cx
        .debug_bounds("chat-reasoning-copy")
        .expect("chat-reasoning-copy must still render");
    cx.simulate_click(copy_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let copied_en = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(
        copied_en, "Checking original English reasoning",
        "chat-reasoning-copy must copy original text after clicking show original"
    );

    // Click "번역 보기" -> switches back to Korean translation.
    let orig_btn = cx
        .debug_bounds("chat-reasoning-toggle-orig")
        .expect("toggle button must remain clickable to return to translation");
    cx.simulate_click(orig_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-reasoning-translated-badge").is_some(),
        "translated badge must reappear when switching back to translation"
    );

    // 2. WorkRun reasoning step renders translated badge + toggle and copies displayed text.
    let key = local_key(SESSION);
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                agent: "claude".into(),
                bound: true,
                reset: true,
                items: vec![
                    ChatItem {
                        kind: ChatItemKind::User,
                        text: "두 단계 점검해줘".into(),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Reasoning,
                        text: "First English thought".into(),
                        translated_text: Some("첫 번째 한국어 생각".into()),
                        ..Default::default()
                    },
                    ChatItem {
                        kind: ChatItemKind::Reasoning,
                        text: "Second English thought".into(),
                        translated_text: Some("두 번째 한국어 생각".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();

    let work_run_toggle = cx
        .debug_bounds("chat-work-run-toggle")
        .expect("two consecutive reasoning items must render as a WorkRun");
    cx.simulate_click(work_run_toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-work-step-reasoning-translated-badge")
            .is_some(),
        "expanded WorkRun reasoning step must show translated badge by default"
    );
    let step_orig_btn = cx
        .debug_bounds("chat-reasoning-toggle-orig")
        .expect("expanded WorkRun reasoning step must render toggle button");
    cx.simulate_click(step_orig_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert!(
            s.chat.is_showing_original_thinking_item(&key, 1)
                || s.chat.is_showing_original_thinking_item(&key, 2),
            "clicking WorkRun reasoning toggle must record original override"
        );
    });
}

#[gpui::test]
fn orchestration_worker_mail_renders_as_collapsible_system_row_not_user_bubble(
    cx: &mut TestAppContext,
) {
    let wake_prompt = "[Krill orchestration] Unread worker mail for coordinator:\n\
- item #64 (봇 재시작 시 이전 대화 이어받기) | worker_done from fix-v060 | run=run-8488 dispatch=disp-8490 msg=msg-123 | summary: Done fixing\n\
Read with: krill orchestration check --to coordinator --run 'run-8488' --unread --json";
    let (shell, cx) = fixture(
        cx,
        "chat-orch-mail-system-row",
        vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: wake_prompt.into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "확인했습니다.".into(),
                ..Default::default()
            },
        ],
    );
    shell.update(cx, |s, cx| {
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        cx.notify();
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("chat-orch-mail").is_some(),
        "orchestration wake prompt must render as chat-orch-mail system row"
    );
    assert!(cx.debug_bounds("chat-orch-mail-summary").is_some());
    assert!(cx.debug_bounds("chat-orch-mail-chevron").is_some());
    assert!(
        cx.debug_bounds("chat-orch-mail-details").is_none(),
        "orchestration mail row must start collapsed by default"
    );
    assert!(
        cx.debug_bounds("chat-item-0-0").is_none(),
        "orchestration wake prompt must never render as a user bubble"
    );
    assert!(
        cx.debug_bounds("chat-reply-item").is_none()
            || cx
                .debug_bounds("chat-reply-item")
                .zip(cx.debug_bounds("chat-orch-mail"))
                .is_some_and(|(r, o)| r.top() >= o.bottom()),
        "orchestration mail row must not have a reply button"
    );

    let toggle = cx
        .debug_bounds("chat-orch-mail-toggle")
        .expect("orch mail toggle row");
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-orch-mail-details").is_some(),
        "clicking orchestration mail row must expand full raw details"
    );
}

#[gpui::test]
fn rate_limit_banner_matches_composer_column_and_hides_while_working(cx: &mut TestAppContext) {
    let (shell, cx, _) = rate_limited_fixture(cx, "chat-rate-limit-column-working", true, false);
    let key = local_key(SESSION);
    shell.update(cx, |s, cx| {
        let log = s.chat.logs.entry(key.clone()).or_default();
        log.meta.rate_limited = true;
        log.rate_limit_account_switched = true;
        cx.notify();
    });

    for width in [1200., 380.] {
        cx.simulate_resize(size(px(width), px(900.)));
        cx.run_until_parked();
        let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
        let banner = cx.debug_bounds("chat-rate-limit-banner").unwrap();
        assert_eq!(
            (banner.left(), banner.right()),
            (composer.left(), composer.right()),
            "rate-limit banner must align with CHAT_CONTENT_MAX_WIDTH composer at {width}px"
        );
        for btn_sel in [
            "chat-rate-limit-continue",
            "chat-switch-account",
            "chat-rate-limit-more",
        ] {
            let btn = cx.debug_bounds(btn_sel).unwrap();
            assert!(
                banner.contains(&btn.center()) && btn.right() <= banner.right(),
                "{btn_sel} ({btn:?}) must stay inside banner ({banner:?}) at {width}px"
            );
        }
    }

    // While actively Working, stale rate_limited and bot last_error banners must stay hidden.
    let long_err = "previous turn failed with a very long diagnostic message ".repeat(6);
    let mut bot = bot_for(SESSION, false);
    bot.sessions[0].working = true;
    bot.sessions[0].last_error = Some(long_err);
    let bot_id = bot.id.clone();
    let mut working_snap = structured_state_snap(
        bot_id,
        SESSION,
        krill_proto::bots::BotSessionLifecycle::Live,
    );
    working_snap.engine_mode = krill_proto::bots::BotEngineMode::Pty;
    working_snap.active_agent_id = "agy".to_owned();
    working_snap.working = true;
    shell.update(cx, |s, cx| {
        s.apply_sidebar_state(0, vec![bot], Vec::new(), cx);
        s.chat.bot_chat_states.insert(key.clone(), working_snap);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-rate-limit-banner").is_none(),
        "stale rate-limit banner must not show while Working"
    );
    assert!(
        cx.debug_bounds("chat-bot-session-error").is_none(),
        "stale bot session error banner must not show while Working"
    );

    // Once Done (not Working), bot-session-error aligns with composer and keeps close button inside.
    shell.update(cx, |s, cx| {
        if let Some(st) = s.chat.bot_chat_states.get_mut(&key) {
            st.working = false;
        }
        cx.notify();
    });
    for width in [1200., 380.] {
        cx.simulate_resize(size(px(width), px(900.)));
        cx.run_until_parked();
        let composer = cx.debug_bounds("desktop-chat-composer").unwrap();
        let err_banner = cx.debug_bounds("chat-bot-session-error").unwrap();
        let dismiss = cx.debug_bounds("chat-bot-session-error-dismiss").unwrap();
        assert_eq!(
            (err_banner.left(), err_banner.right()),
            (composer.left(), composer.right()),
            "chat-bot-session-error must align with composer at {width}px"
        );
        assert!(
            err_banner.contains(&dismiss.center()) && dismiss.right() <= err_banner.right(),
            "chat-bot-session-error-dismiss ({dismiss:?}) must stay inside {err_banner:?} at {width}px"
        );
    }
}

#[gpui::test]
fn chat_model_picker_shows_loading_then_auto_updates_and_retry_and_no_match_only_for_query(
    cx: &mut TestAppContext,
) {
    use krill_app_core::i18n::{self, Language};

    let (shell, cx) = fixture(cx, "chat-model-picker-loading-ux", Vec::new());
    let key = local_key(SESSION);
    let prev_lang = i18n::language();
    cx.update(|_, cx| i18n::set_language(Language::Ko, cx));

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_bg = std::sync::Arc::clone(&calls);
    let mode = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mode_bg = std::sync::Arc::clone(&mode);

    // mode 0 = still loading (empty items, loading: true)
    // mode 1 = failed (empty items, error reason)
    // mode 2 = loaded (agy models)
    shell.update(cx, |s, _| {
        let log = s.chat.logs.entry(key.clone()).or_default();
        log.agent = "agy".to_owned();
        log.meta = ComposerMeta {
            supported: true,
            models_loading: true,
            ..Default::default()
        };
        s.chat.workflow_call = Some(std::sync::Arc::new(move |req| {
            let v: serde_json::Value = serde_json::from_str(req).unwrap_or_default();
            if v.get("action").and_then(serde_json::Value::as_str) == Some("composer_models") {
                calls_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return match mode_bg.load(std::sync::atomic::Ordering::SeqCst) {
                    0 => Ok(serde_json::json!({
                        "ok": true,
                        "data": {
                            "agent": "agy",
                            "supported": true,
                            "loading": true,
                            "items": [],
                            "reason": "Antigravity models are still loading. Try again in a moment."
                        }
                    })
                    .to_string()),
                    1 => Ok(serde_json::json!({
                        "ok": true,
                        "data": {
                            "agent": "agy",
                            "supported": true,
                            "loading": false,
                            "items": [],
                            "reason": "Antigravity did not return its model list. Try again in a moment."
                        }
                    })
                    .to_string()),
                    _ => Ok(serde_json::json!({
                        "ok": true,
                        "data": {
                            "agent": "agy",
                            "supported": true,
                            "items": [
                                {"id": "gemini-4-argon", "label": "Gemini 4 Argon", "efforts": ["low", "high"]}
                            ]
                        }
                    })
                    .to_string()),
                };
            }
            Ok(serde_json::json!({"ok": true, "data": {"agent": "agy", "supported": true}}).to_string())
        }));
    });

    // 1. Open picker while loading: must show loading row, NOT "일치하는 모델이 없습니다".
    cx.update(|window, cx| {
        window.activate_window();
        shell.update(cx, |s, cx| {
            s.toggle_chat_model_picker(&key, Some(window), cx);
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("chat-model-loading").is_some(),
        "empty loading state must render chat-model-loading"
    );
    assert!(
        cx.debug_bounds("chat-model-no-match").is_none(),
        "empty loading state must NOT render chat-model-no-match"
    );

    // 2. When backend reports failure with empty items, show retry button; clicking Retry fetches models.
    mode.store(1, std::sync::atomic::Ordering::SeqCst);
    shell.update(cx, |s, cx| {
        s.refresh_chat_composer(&key, true, cx);
    });
    cx.run_until_parked();

    let retry_bounds = cx
        .debug_bounds("chat-model-retry")
        .expect("empty failed state must render chat-model-retry button");
    assert!(cx.debug_bounds("chat-model-no-match").is_none());

    let before_retry = calls.load(std::sync::atomic::Ordering::SeqCst);
    mode.store(2, std::sync::atomic::Ordering::SeqCst);
    cx.simulate_click(retry_bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    assert!(
        calls.load(std::sync::atomic::Ordering::SeqCst) > before_retry,
        "clicking retry must trigger a fresh composer_models call"
    );
    assert!(
        cx.debug_bounds("chat-model-option-gemini-4-argon")
            .is_some(),
        "retried models must populate picker live"
    );

    // 3. Only when search query is non-empty and matches 0 items should chat-model-no-match appear.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            if let Some(pop) = s.chat.composer_popover.get_mut(&key) {
                pop.query = "does-not-exist-xyz".to_owned();
                if let Some(ref search) = pop.search_input {
                    search.update(cx, |st, cx| {
                        st.set_value("does-not-exist-xyz", window, cx);
                    });
                }
            }
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-model-no-match").is_some(),
        "non-empty unmatched search query must render chat-model-no-match"
    );

    // 4. `apply_composer_models_json` preserves loading vs error semantics with supported=true.
    let mut meta = ComposerMeta::default();
    apply_composer_models_json(
        &serde_json::json!({
            "ok": true,
            "data": {
                "supported": true,
                "loading": true,
                "items": [],
                "reason": "Antigravity models are still loading. Try again in a moment."
            }
        })
        .to_string(),
        &mut meta,
    );
    assert!(meta.supported);
    assert!(meta.models_loading);
    assert!(meta.models_error.is_none());

    apply_composer_models_json(
        &serde_json::json!({
            "ok": true,
            "data": {
                "supported": true,
                "items": [],
                "reason": "Antigravity did not return its model list. Try again in a moment."
            }
        })
        .to_string(),
        &mut meta,
    );
    assert!(meta.supported);
    assert!(!meta.models_loading);
    assert!(meta.models_error.is_some());

    apply_composer_models_json(
        &serde_json::json!({
            "ok": true,
            "data": {
                "supported": true,
                "items": [{"id": "gemini-4-argon", "label": "Gemini 4 Argon"}]
            }
        })
        .to_string(),
        &mut meta,
    );
    assert!(!meta.models_loading);
    assert!(meta.models_error.is_none());
    assert_eq!(meta.models.len(), 1);

    cx.update(|_, cx| i18n::set_language(prev_lang, cx));
}
