//! Composer input and delayed submission regressions.
#![cfg(unix)]
use super::action_tests::{fixture, permission};
use super::*;
use gpui::TestAppContext;
use krill_proto::term_modes::Modes;
const SESSION: SessionId = SessionId(991);

#[gpui::test]
fn chat_single_line_bracketed_paste_submits_separately_and_keeps_draft_until_enter(
    cx: &mut TestAppContext,
) {
    let (view, cx, _, sent) = fixture(cx, "chat-single-line-paste", &permission(), "ready");
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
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
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("한 줄 prompt", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            assert!(input.read(cx).value().is_empty());
            input
        })
    });
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec!["\x1b[200~한 줄 prompt\x1b[201~".as_bytes().to_vec()]
    );
    cx.executor().advance_clock(Duration::from_millis(249));
    cx.run_until_parked();
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "Enter must remain outside the paste suppression window"
    );
    cx.executor().advance_clock(Duration::from_millis(2));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            "\x1b[200~한 줄 prompt\x1b[201~".as_bytes().to_vec(),
            b"\r".to_vec()
        ]
    );
    assert!(input.read_with(cx, |state, _| state.value()).is_empty());
}

#[gpui::test]
fn chat_composer_shift_enter_inserts_newline_enter_sends_one_bracketed_prompt(
    cx: &mut TestAppContext,
) {
    let (view, cx, _, sent) = fixture(
        cx,
        "chat-multiline-keys",
        &permission(),
        "deploy production (y/n)",
    );
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            let modes = krill_proto::term_modes::Modes {
                flags: krill_proto::term_modes::Modes::BRACKETED_PASTE,
                kitty: 0,
            };
            shell.on_frame(
                pane,
                krill_proto::term_modes::TERM_MODES,
                &postcard::to_stdvec(&modes).unwrap(),
                cx,
            );
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.focus(window, cx));
            input
        })
    });
    cx.simulate_input("첫 줄");
    cx.simulate_keystrokes("shift-enter");
    cx.simulate_input("second line");
    cx.run_until_parked();
    assert!(
        sent.lock().unwrap().is_empty(),
        "Shift+Enter must never submit"
    );
    assert_eq!(
        input.read_with(cx, |state, _| state.value()).as_ref(),
        "첫 줄\nsecond line"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec!["\x1b[200~첫 줄\nsecond line\x1b[201~".as_bytes().to_vec()]
    );
    cx.simulate_keystrokes("enter");
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "pending submit must be coalesced"
    );
    cx.executor().advance_clock(Duration::from_millis(249));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 1);
    cx.executor().advance_clock(Duration::from_millis(2));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            "\x1b[200~첫 줄\nsecond line\x1b[201~".as_bytes().to_vec(),
            b"\r".to_vec()
        ]
    );
    assert!(input.read_with(cx, |state, _| state.value()).is_empty());
    cx.simulate_keystrokes("enter");
    assert_eq!(sent.lock().unwrap().len(), 2, "empty Enter must not submit");
}

#[gpui::test]
fn chat_unbracketed_multiline_and_ime_confirmation_preserve_the_draft(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let (view, cx, _, sent) = fixture(
        cx,
        "chat-multiline-refusal",
        &permission(),
        "deploy production (y/n)",
    );
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("one\ntwo", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            assert_eq!(input.read(cx).value(), "one\ntwo");
            input
        })
    });
    cx.run_until_parked();
    assert!(sent.lock().unwrap().is_empty());
    assert!(cx.debug_bounds("chat-multiline-error").is_some());
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            assert_eq!(input.read(cx).value(), "ㅎ");
            assert!(sent.lock().unwrap().is_empty());
            input.update(cx, |state, cx| {
                state.replace_text_in_range(None, "한", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    assert_eq!(*sent.lock().unwrap(), vec!["한\r".as_bytes().to_vec()]);
}

#[gpui::test]
fn chat_delayed_submit_keeps_edited_draft_and_never_retargets_a_new_host(cx: &mut TestAppContext) {
    let (view, cx, _, sent) = fixture(
        cx,
        "chat-multiline-origin",
        &permission(),
        "deploy production (y/n)",
    );
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            let modes = Modes {
                flags: Modes::BRACKETED_PASTE,
                kitty: 0,
            };
            shell.on_frame(
                pane,
                krill_proto::term_modes::TERM_MODES,
                &postcard::to_stdvec(&modes).unwrap(),
                cx,
            );
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("first\nmessage", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("new draft", window, cx));
            input
        })
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(251));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![b"\x1b[200~first\nmessage\x1b[201~".to_vec(), b"\r".to_vec()]
    );
    assert_eq!(input.read_with(cx, |state, _| state.value()), "new draft");
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            input.update(cx, |state, cx| {
                state.set_value("second\nmessage", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            let pane = shell.layout.focused().unwrap();
            shell.layout.set_host(
                pane,
                krill_app_core::hosts::HostId::Remote("replacement".into()),
            );
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(251));
    cx.run_until_parked();
    assert_eq!(
        sent.lock().unwrap().len(),
        3,
        "no delayed Enter may target the replacement host"
    );
    assert_eq!(
        input.read_with(cx, |state, _| state.value()),
        "second\nmessage"
    );
    assert!(view.read_with(cx, |shell, _| {
        shell.chat.prompt_review.contains(&local_key(SESSION))
    }));
}

#[gpui::test]
fn chat_multiline_transport_failure_preserves_draft_and_prevents_blind_replay(
    cx: &mut TestAppContext,
) {
    let (view, cx, _, sent) = fixture(
        cx,
        "chat-multiline-failure",
        &permission(),
        "deploy production (y/n)",
    );
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            let modes = Modes {
                flags: Modes::BRACKETED_PASTE,
                kitty: 0,
            };
            shell.on_frame(
                pane,
                krill_proto::term_modes::TERM_MODES,
                &postcard::to_stdvec(&modes).unwrap(),
                cx,
            );
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("retry\ncarefully", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            shell.chat.send_input = Some(Box::new(|_| false));
            input
        })
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(251));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(
        input.read_with(cx, |state, _| state.value()),
        "retry\ncarefully"
    );
    assert!(cx.debug_bounds("chat-prompt-review").is_some());
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    assert_eq!(sent.lock().unwrap().len(), 1);
    let recovery = cx.debug_bounds("chat-prompt-review-done").unwrap();
    cx.simulate_click(recovery.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!view.read_with(cx, |shell, _| {
        shell.chat.prompt_review.contains(&local_key(SESSION))
    }));
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "recovery must not replay the draft"
    );
    assert_eq!(
        input.read_with(cx, |state, _| state.value()),
        "retry\ncarefully"
    );
}

#[gpui::test]
fn chat_paste_waits_for_pty_ack_and_provider_turn_before_clearing(cx: &mut TestAppContext) {
    use krill_proto::input::Delivery;
    let (view, cx, _, sent) = fixture(cx, "chat-receipt-gate", &permission(), "ready");
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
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
            shell.chat.prompt_delivery = Some(Delivery::Pending);
            shell.chat.prompt_confirmed = Some(false);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("ack gated prompt", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            input
        })
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "a queued paste is not a PTY receipt"
    );
    view.update(cx, |shell, _| {
        shell.chat.prompt_delivery = Some(Delivery::Applied);
    });
    cx.executor().advance_clock(Duration::from_millis(20));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(249));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 1);
    cx.executor().advance_clock(Duration::from_millis(2));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert!(input.read_with(cx, |state, _| state.value().is_empty()));
    view.update(cx, |shell, _| {
        assert_eq!(shell.chat.pending_prompts[&local_key(SESSION)].len(), 1);
        shell.apply_chat_poll(
            SESSION,
            krill_proto::agent_history::ChatPollSnapshot {
                bound: true,
                session_id: "agent-991".into(),
                transcript_path: "/fake/chat.jsonl".into(),
                items: vec![krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::User,
                    text: "ack gated prompt".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        shell.chat.prompt_confirmed = None;
    });
    cx.executor().advance_clock(Duration::from_millis(20));
    cx.run_until_parked();
    assert!(input.read_with(cx, |state, _| state.value()).is_empty());
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&local_key(SESSION))
                .is_none_or(Vec::is_empty)
        );
    });
}

#[gpui::test]
fn chat_first_turn_unbound_to_bound_poll_confirms_and_clears_draft_without_review_warning(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Delivery;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (view, cx, _, sent) = fixture(cx, "chat-first-turn-bind", &permission(), "ready");
    let polls = Arc::new(AtomicUsize::new(0));
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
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
            shell.paths = Some(krill_proto::daemon::Paths {
                socket: "/unused".into(),
                holder: "/unused".into(),
                krilld: "/unused".into(),
            });
            // Start from a fresh unbound session (before Turn 1 creates a transcript).
            shell.chat.logs.remove(&local_key(SESSION));
            shell.apply_chat_poll(
                SESSION,
                krill_proto::agent_history::ChatPollSnapshot {
                    agent: "agy".into(),
                    bound: false,
                    ..Default::default()
                },
            );
            let recorded_polls = polls.clone();
            shell.chat.poll_call = Some(Arc::new(move |_| {
                let n = recorded_polls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(Reply::AgentHistory(Response::ChatPolled(
                        krill_proto::agent_history::ChatPollSnapshot {
                            agent: "agy".into(),
                            bound: false,
                            ..Default::default()
                        },
                    )))
                } else {
                    Ok(Reply::AgentHistory(Response::ChatPolled(
                        krill_proto::agent_history::ChatPollSnapshot {
                            agent: "agy".into(),
                            session_id: "d9f46ca3-075d-4a88-8788-954ef91d444b".into(),
                            transcript_path:
                                "/fake/brain/d9f46ca3/.system_generated/logs/transcript_full.jsonl"
                                    .into(),
                            bound: true,
                            next_offset: 512,
                            items: vec![krill_proto::agent_history::ChatItem {
                                kind: krill_proto::agent_history::ChatItemKind::User,
                                text: "/tmp/image.png\n\n테마 시안좀 5개 더 뽑아줘 다크테마.\n\n대충하지말고 유명 디자인 테마들 참조해서 완성도 있게 해줘".into(),
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                    )))
                }
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value(
                    "/tmp/image.png\n\n테마 시안좀 5개 더 뽑아줘 다크테마.\n\n대충하지말고 유명 디자인 테마들 참조해서 완성도 있게 해줘",
                    window,
                    cx,
                );
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            // An unbound poll lands while PASTE_SUBMIT_DELAY is still waiting.
            shell.apply_chat_poll(
                SESSION,
                krill_proto::agent_history::ChatPollSnapshot {
                    agent: "agy".into(),
                    bound: false,
                    ..Default::default()
                },
            );
            input
        })
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(260));
    cx.run_until_parked();
    for _ in 0..10 {
        cx.executor().advance_clock(Duration::from_millis(25));
        cx.run_until_parked();
    }
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert!(
        input.read_with(cx, |state, _| state.value()).is_empty(),
        "draft must be cleared once Turn 1 binds and confirms the user prompt"
    );
    view.read_with(cx, |shell, _| {
        assert!(
            !shell.chat.prompt_review.contains(&local_key(SESSION)),
            "initial transcript binding must not trigger PROMPT_REVIEW"
        );
    });
}

#[gpui::test]
fn chat_uncertain_paste_never_submits_or_replays_and_preserves_draft(cx: &mut TestAppContext) {
    use krill_proto::input::Delivery;
    let (view, cx, _, sent) = fixture(cx, "chat-receipt-lost", &permission(), "ready");
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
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
            shell.chat.prompt_delivery = Some(Delivery::Pending);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("do not replay", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            input
        })
    });
    cx.run_until_parked();
    view.update(cx, |shell, _| {
        shell.chat.prompt_delivery = Some(Delivery::Uncertain);
    });
    cx.executor().advance_clock(Duration::from_millis(20));
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(
        input.read_with(cx, |state, _| state.value()),
        "do not replay"
    );
    view.read_with(cx, |shell, _| {
        assert!(shell.chat.prompt_review.contains(&local_key(SESSION)));
    });

    view.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            SESSION,
            krill_proto::agent_history::ChatPollSnapshot {
                reset: true,
                bound: false,
                ..Default::default()
            },
        );
        shell.apply_chat_poll(
            SESSION,
            krill_proto::agent_history::ChatPollSnapshot {
                reset: true,
                bound: true,
                items: vec![krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::Assistant,
                    text: "Unrelated recovered history".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        assert!(
            shell.chat.prompt_review.contains(&local_key(SESSION)),
            "polling cannot authorize replay"
        );
        cx.notify();
    });
}

#[gpui::test]
fn tui_opening_slash_command_defers_terminal_switch_until_delivery_applied(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Delivery;

    let (view, cx, _, _) = fixture(cx, "chat-tui-slash-bracketed", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            shell.chat.prompt_delivery = Some(Delivery::Pending);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("/config", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });

    // Bracketed delivery is still Pending after 2ms -> stay in Chat View!
    cx.executor().advance_clock(Duration::from_millis(2));
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |shell, app_cx| shell.is_pane_chat_view(pane, app_cx)),
        "must not flip to Terminal View while slash prompt delivery is Pending"
    );

    // Next receipt tick observes Delivery::Applied -> switches to Terminal View once delay + poll settle.
    view.update(cx, |shell, _| {
        shell.chat.prompt_delivery = Some(Delivery::Applied);
    });
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert!(
        !view.read_with(cx, |shell, app_cx| shell.is_pane_chat_view(pane, app_cx)),
        "must switch to Terminal View once TUI-opening slash command is Applied"
    );

    // Uncertain delivery must NOT switch to Terminal View.
    let (view2, cx2, _, _) = fixture(cx, "chat-tui-slash-uncertain", &permission(), "ready");
    let pane2 = view2.read_with(cx2, |shell, _| shell.layout.focused().unwrap());
    cx2.update(|window, cx| {
        view2.update(cx, |shell, cx| {
            shell.chat.prompt_delivery = Some(Delivery::Uncertain);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("/resume", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx2.executor().advance_clock(Duration::from_millis(2));
    cx2.run_until_parked();
    assert!(
        view2.read_with(cx2, |shell, app_cx| shell.is_pane_chat_view(pane2, app_cx)),
        "Uncertain slash delivery must keep Chat View open"
    );

    // Unbracketed Pending -> Applied transitions to Terminal View once Applied.
    let (view3, cx3, _, _) = fixture(cx, "chat-tui-slash-unbracketed", &permission(), "ready");
    let pane3 = view3.read_with(cx3, |shell, _| shell.layout.focused().unwrap());
    cx3.update(|window, cx| {
        view3.update(cx, |shell, cx| {
            shell.chat.prompt_delivery = Some(Delivery::Pending);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("/config", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx3.executor().advance_clock(Duration::from_millis(2));
    cx3.run_until_parked();
    assert!(
        view3.read_with(cx3, |shell, app_cx| shell.is_pane_chat_view(pane3, app_cx)),
        "unbracketed Pending delivery must stay in Chat View"
    );
    view3.update(cx3, |shell, _| {
        shell.chat.prompt_delivery = Some(Delivery::Applied);
    });
    cx3.executor().advance_clock(Duration::from_millis(30));
    cx3.run_until_parked();
    assert!(
        !view3.read_with(cx3, |shell, app_cx| shell.is_pane_chat_view(pane3, app_cx)),
        "unbracketed slash command switches to Terminal View after Applied settles"
    );
}

#[gpui::test]
fn non_echoed_local_slash_command_confirms_without_prompt_review_and_attachments_clear_review(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::input::Delivery;

    let (view, cx, _, sent) = fixture(cx, "chat-local-slash", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            shell.chat.poll_call = Some(Arc::new(|_| {
                Ok(krill_proto::control::Reply::AgentHistory(
                    krill_proto::agent_history::Response::ChatPolled(
                        krill_proto::agent_history::ChatPollSnapshot {
                            agent: "claude".into(),
                            bound: true,
                            ..Default::default()
                        },
                    ),
                ))
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("/compact", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(60));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 2);
    view.read_with(cx, |shell, app_cx| {
        assert!(
            shell.is_pane_chat_view(pane, app_cx),
            "local non-echoed slash stays in Chat view"
        );
        assert!(
            !shell.chat.prompt_review.contains(&local_key(SESSION)),
            "local non-echoed slash must confirm without PROMPT_REVIEW"
        );
        assert!(
            !shell.chat.pending_prompts.contains_key(&local_key(SESSION)),
            "local non-echoed slash pending prompt must clear after Enter ACK"
        );
    });

    // Staging an attachment clears a prior prompt_review lock.
    let dir = std::env::temp_dir().join(format!("krill-chat-att-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sample = dir.join("note.txt");
    std::fs::write(&sample, b"hello").unwrap();
    let att = crate::shell::chat::DraftAttachment::from_path(sample).unwrap();
    view.update(cx, |shell, cx| {
        shell.chat.prompt_review.insert(local_key(SESSION));
        shell.stage_chat_attachments(&local_key(SESSION), vec![att], cx);
        assert!(!shell.chat.prompt_review.contains(&local_key(SESSION)));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

fn push_agy_screen(
    shell: &mut Shell,
    pane: super::super::PaneId,
    rev: u64,
    lines: &[&str],
    cx: &mut Context<Shell>,
) {
    use krill_proto::screen::{Cell, Flags, Op, Revision, Seq, encode_update};
    let mut ops = vec![Op::Reset {
        cols: 120,
        lines: u16::try_from(lines.len().max(6)).unwrap(),
    }];
    for (line, text) in lines.iter().enumerate() {
        let mut cells = Vec::new();
        for ch in text.chars() {
            let wide = !ch.is_ascii() && ch != '─' && ch != '▸' && ch != '│' && ch != '…';
            let mut flags = Flags::default();
            if wide {
                flags |= Flags::WIDE;
            }
            cells.push(Cell {
                ch,
                flags,
                ..Cell::default()
            });
            if wide {
                cells.push(Cell {
                    ch: ' ',
                    flags: Flags::SPACER,
                    ..Cell::default()
                });
            }
        }
        ops.push(Op::Line {
            line: u16::try_from(line).unwrap(),
            cells,
        });
    }
    for frame in encode_update(Revision(rev), Seq(rev), ops).unwrap() {
        let (kind, body) = krill_proto::ipc::read_frame(&mut frame.as_slice())
            .unwrap()
            .unwrap();
        shell.on_frame(pane, kind, &body, cx);
    }
}

#[gpui::test]
fn agy_mid_turn_steer_confirms_from_queued_screen_sends_alt_m_and_avoids_prompt_review(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Delivery;
    const BORDER: &str = "────────────────────────────────────────────────────────────────";
    const PROMPT: &str = "다 만들고 크릴 아티팩트로 한 눈에 보이게 만들어봐라.";

    let (view, cx, _, sent) = fixture(cx, "chat-agy-midturn-steer", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            push_agy_screen(
                shell,
                pane,
                2,
                &[
                    "⣽  Running command...",
                    BORDER,
                    "> ",
                    BORDER,
                    "Gemini 4 Neon (XHigh) (1.0M) │ 144.2k/1.0M",
                ],
                cx,
            );
            shell.apply_chat_poll(
                SESSION,
                krill_proto::agent_history::ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "agy-conv-1".into(),
                    transcript_path: "/fake/brain/agy-conv-1/.system_generated/logs/transcript_full.jsonl".into(),
                    bound: true,
                    ..Default::default()
                },
            );
            // Simulate a long-running mid-turn tool: transcript poll returns no new user row yet.
            shell.chat.poll_call = Some(Arc::new(|_| {
                Ok(krill_proto::control::Reply::AgentHistory(
                    krill_proto::agent_history::Response::ChatPolled(
                        krill_proto::agent_history::ChatPollSnapshot {
                            agent: "agy".into(),
                            session_id: "agy-conv-1".into(),
                            transcript_path: "/fake/brain/agy-conv-1/.system_generated/logs/transcript_full.jsonl".into(),
                            bound: true,
                            ..Default::default()
                        },
                    ),
                ))
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value(PROMPT, window, cx));
            shell.steer_chat_prompt(&local_key(SESSION), window, cx);
            input
        })
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(20));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            format!("\x1b[200~{PROMPT}\x1b[201~").into_bytes(),
            b"\r".to_vec()
        ]
    );

    // Antigravity clears its composer and displays the queued prompt above the border.
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            push_agy_screen(
                shell,
                pane,
                3,
                &[
                    "⢿  Running command...",
                    "▸ 다 만들고 크릴 아티팩트로 한 눈에 보이게 만들어봐라. (alt+m to send immediately)",
                    BORDER,
                    "> ",
                    BORDER,
                    "Gemini 4 Neon (XHigh) (1.0M) │ 144.2k/1.0M",
                ],
                cx,
            );
        });
    });
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();

    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            format!("\x1b[200~{PROMPT}\x1b[201~").into_bytes(),
            b"\r".to_vec(),
            b"\x1bm".to_vec(),
        ],
        "steer on agy must promote queued prompt via alt+m"
    );
    assert!(
        input.read_with(cx, |state, _| state.value()).is_empty(),
        "draft must stay cleared once agy queues the prompt"
    );
    view.read_with(cx, |shell, _| {
        assert!(
            !shell.chat.prompt_review.contains(&local_key(SESSION)),
            "queued mid-turn agy prompt must not trigger PROMPT_REVIEW"
        );
        assert!(
            !shell.chat.prompt_tasks.contains_key(&local_key(SESSION)),
            "composer must unlock immediately once queued"
        );
        let pending = &shell.chat.pending_prompts[&local_key(SESSION)];
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].status, super::PendingStatus::Queued);
    });

    // Even after exceeding the 15s turn poll timeout, no false PROMPT_REVIEW fires.
    cx.executor().advance_clock(Duration::from_secs(20));
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(!shell.chat.prompt_review.contains(&local_key(SESSION)));
    });

    // Later, when agy dequeues the message and writes USER_EXPLICIT to transcript_full.jsonl,
    // the Queued optimistic bubble reconciles and clears automatically.
    view.update(cx, |shell, _| {
        shell.apply_chat_poll(
            SESSION,
            krill_proto::agent_history::ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "agy-conv-1".into(),
                transcript_path:
                    "/fake/brain/agy-conv-1/.system_generated/logs/transcript_full.jsonl".into(),
                bound: true,
                items: vec![krill_proto::agent_history::ChatItem {
                    kind: krill_proto::agent_history::ChatItemKind::User,
                    text: PROMPT.into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
    });
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&local_key(SESSION))
                .is_none_or(Vec::is_empty),
            "queued pending card must reconcile when transcript records the user turn"
        );
    });
}

#[gpui::test]
fn agy_mid_turn_unsubmitted_draft_in_composer_still_triggers_prompt_review(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Delivery;
    const BORDER: &str = "────────────────────────────────────────────────────────────────";
    const PROMPT: &str = "다 만들고 크릴 아티팩트로 한 눈에 보이게 만들어봐라.";

    let (view, cx, _, sent) = fixture(cx, "chat-agy-unsubmitted-review", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            push_agy_screen(
                shell,
                pane,
                2,
                &[
                    "⣽  Running command...",
                    BORDER,
                    "> 다 만들고 크릴 아티팩트로 한 눈에 보이게 만들어봐라.",
                    BORDER,
                ],
                cx,
            );
            shell.apply_chat_poll(
                SESSION,
                krill_proto::agent_history::ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "agy-conv-2".into(),
                    transcript_path: "/fake/brain/agy-conv-2/.system_generated/logs/transcript_full.jsonl".into(),
                    bound: true,
                    ..Default::default()
                },
            );
            shell.chat.poll_call = Some(Arc::new(|_| {
                Ok(krill_proto::control::Reply::AgentHistory(
                    krill_proto::agent_history::Response::ChatPolled(
                        krill_proto::agent_history::ChatPollSnapshot {
                            agent: "agy".into(),
                            session_id: "agy-conv-2".into(),
                            transcript_path: "/fake/brain/agy-conv-2/.system_generated/logs/transcript_full.jsonl".into(),
                            bound: true,
                            ..Default::default()
                        },
                    ),
                ))
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value(PROMPT, window, cx));
            shell.steer_chat_prompt(&local_key(SESSION), window, cx);
            input
        })
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_secs(16));
    cx.run_until_parked();

    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "alt+m must never be sent when the draft remains unsubmitted in composer"
    );
    assert_eq!(input.read_with(cx, |state, _| state.value()), PROMPT);
    view.read_with(cx, |shell, _| {
        assert!(
            shell.chat.prompt_review.contains(&local_key(SESSION)),
            "unsubmitted draft stuck in composer must still require PROMPT_REVIEW"
        );
    });
}

#[gpui::test]
fn agy_normal_submit_while_busy_confirms_queued_without_sending_alt_m(cx: &mut TestAppContext) {
    use krill_proto::input::Delivery;
    const BORDER: &str = "────────────────────────────────────────────────────────────────";
    const PROMPT: &str = "후속 작업 부탁해";

    let (view, cx, _, sent) = fixture(cx, "chat-agy-normal-queued", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            push_agy_screen(shell, pane, 2, &[BORDER, "> ", BORDER], cx);
            shell.apply_chat_poll(
                SESSION,
                krill_proto::agent_history::ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "agy-conv-3".into(),
                    transcript_path: "/fake/brain/agy-conv-3/.system_generated/logs/transcript_full.jsonl".into(),
                    bound: true,
                    ..Default::default()
                },
            );
            shell.chat.poll_call = Some(Arc::new(|_| {
                Ok(krill_proto::control::Reply::AgentHistory(
                    krill_proto::agent_history::Response::ChatPolled(
                        krill_proto::agent_history::ChatPollSnapshot {
                            agent: "agy".into(),
                            session_id: "agy-conv-3".into(),
                            transcript_path: "/fake/brain/agy-conv-3/.system_generated/logs/transcript_full.jsonl".into(),
                            bound: true,
                            ..Default::default()
                        },
                    ),
                ))
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value(PROMPT, window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(20));
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            push_agy_screen(
                shell,
                pane,
                3,
                &[
                    "▸ 후속 작업 부탁해 (alt+m to send immediately)",
                    BORDER,
                    "> ",
                    BORDER,
                ],
                cx,
            );
        });
    });
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();

    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            format!("\x1b[200~{PROMPT}\x1b[201~").into_bytes(),
            b"\r".to_vec(),
        ],
        "non-steer submit must not send alt+m"
    );
    view.read_with(cx, |shell, _| {
        assert!(!shell.chat.prompt_review.contains(&local_key(SESSION)));
        assert_eq!(
            shell.chat.pending_prompts[&local_key(SESSION)][0].status,
            super::PendingStatus::Queued
        );
    });
}

#[gpui::test]
fn working_state_transition_confirms_prompt_without_transcript_echo(cx: &mut TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus};
    use krill_proto::input::Delivery;

    struct StateSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StateSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let snap = |state: AgentState, since_unix_ns: u64| krill_app_core::sidebar::Snapshot {
        sessions: vec![krill_app_core::sidebar::Session {
            id: SESSION,
            status: AgentStatus {
                state,
                since_unix_ns,
                agent: "agy".into(),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: BTreeMap::new(),
    };

    let (view, cx, _, sent) = fixture(cx, "chat-working-confirm", &permission(), "ready");
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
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
            shell.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(StateSource(snap(AgentState::Done, 100))), cx);
            });
            // Poll returns no user echo at all.
            shell.chat.poll_call = Some(Arc::new(|_| {
                Ok(Reply::AgentHistory(Response::ChatPolled(
                    krill_proto::agent_history::ChatPollSnapshot {
                        agent: "agy".into(),
                        bound: true,
                        ..Default::default()
                    },
                )))
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("turn started without echo", window, cx);
            });
            input
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(40));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 2);

    // Transition session state to Working; prompt must confirm without transcript echo.
    view.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(StateSource(snap(AgentState::Working, 200))), cx);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();
    assert!(input.read_with(cx, |state, _| state.value().is_empty()));
    view.read_with(cx, |shell, _| {
        assert!(!shell.chat.prompt_review.contains(&local_key(SESSION)));
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&local_key(SESSION))
                .is_none_or(Vec::is_empty)
        );
    });
}

#[gpui::test]
fn switching_to_terminal_or_tab_after_delivery_does_not_trigger_prompt_review(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Delivery;

    let (view, cx, _, _) = fixture(cx, "chat-view-switch-no-review", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            shell.chat.poll_call = Some(Arc::new(|_| {
                Ok(Reply::AgentHistory(Response::ChatPolled(
                    krill_proto::agent_history::ChatPollSnapshot {
                        agent: "agy".into(),
                        bound: true,
                        ..Default::default()
                    },
                )))
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("sent before switching to term", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
            input
        })
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(40));
    cx.run_until_parked();
    // User switches to Term while provider has not echoed yet.
    view.update(cx, |shell, cx| {
        shell.set_pane_chat_view(pane, false, cx);
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
    assert!(
        input.read_with(cx, |state, _| state.value().is_empty()),
        "switching to Term must not restore already-sent draft"
    );
    view.read_with(cx, |shell, _| {
        assert!(
            !shell.chat.prompt_review.contains(&local_key(SESSION)),
            "switching to Term must not trigger PROMPT_REVIEW"
        );
        assert!(
            !shell.chat.prompt_tasks.contains_key(&local_key(SESSION)),
            "switching to Term must not leave prompt send locked"
        );
    });
}

#[gpui::test]
fn flush_queued_prompt_preserves_failures_and_handles_bracketed_and_slash(cx: &mut TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus};
    use krill_proto::input::Delivery;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StaticState(AgentState);
    impl krill_app_core::sidebar::Source for StaticState {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(krill_app_core::sidebar::Snapshot {
                sessions: vec![krill_app_core::sidebar::Session {
                    id: SESSION,
                    status: AgentStatus {
                        state: self.0,
                        agent: "claude".into(),
                        ..AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                trees: std::collections::BTreeMap::new(),
            })
        }
    }
    let set_state =
        |view: &gpui::Entity<Shell>, vcx: &mut gpui::VisualTestContext, state: AgentState| {
            view.update(vcx, |shell, cx| {
                shell.sidebar.update(cx, |sidebar, cx| {
                    sidebar.connect_source(Arc::new(StaticState(state)), cx);
                });
            });
            vcx.run_until_parked();
        };

    // 1. Immediate send failure preserves draft and marks prompt_failed instead of dropping.
    let (view, cx, _, _) = fixture(cx, "chat-queue-fail-first", &permission(), "ready");
    set_state(&view, cx, AgentState::Done);
    let input = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            shell
                .chat
                .logs
                .entry(local_key(SESSION))
                .or_default()
                .queued_prompts
                .push_back(QueuedChatPrompt {
                    id: 77,
                    display_text: "queued failure draft".into(),
                    submitted_payload: "queued failure draft".into(),
                    attachments: Vec::new(),
                });
            shell.chat.send_input = Some(Box::new(|_| false));
            shell.flush_queued_chat_prompt_if_ready(&local_key(SESSION), cx);
            input
        })
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, cx| {
        assert!(shell.chat.prompt_failed.contains(&local_key(SESSION)));
        let preserved_in_pending = shell
            .chat
            .pending_prompts
            .get(&local_key(SESSION))
            .is_some_and(|list| {
                list.iter()
                    .any(|p| p.id == 77 && p.status == PendingStatus::ReviewRequired)
            });
        let preserved_in_input = input.read(cx).value().as_ref() == "queued failure draft";
        assert!(
            preserved_in_pending || preserved_in_input,
            "failed queued send must preserve prompt for review instead of dropping it"
        );
    });

    // 2. Bracketed `\r` failure transitions out of PendingStatus::Sending (never wedges).
    let (view2, cx2, _, _) = fixture(cx, "chat-queue-fail-enter", &permission(), "ready");
    set_state(&view2, cx2, AgentState::Done);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    view2.update(cx2, |shell, cx| {
        let pane = shell.layout.focused().unwrap();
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
        shell.chat.prompt_delivery = Some(Delivery::Applied);
        shell.chat.send_input = Some(Box::new(move |_| {
            calls_ref.fetch_add(1, Ordering::SeqCst) == 0
        }));
        shell
            .chat
            .logs
            .entry(local_key(SESSION))
            .or_default()
            .queued_prompts
            .push_back(QueuedChatPrompt {
                id: 88,
                display_text: "queued\nmultiline".into(),
                submitted_payload: "queued\nmultiline".into(),
                attachments: Vec::new(),
            });
        shell.flush_queued_chat_prompt_if_ready(&local_key(SESSION), cx);
    });
    cx2.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(60));
    cx2.run_until_parked();
    view2.read_with(cx2, |shell, _| {
        assert!(
            !shell.chat.prompt_tasks.contains_key(&local_key(SESSION)),
            "bracketed enter failure must clear prompt_tasks"
        );
        let stuck_sending = shell
            .chat
            .pending_prompts
            .get(&local_key(SESSION))
            .is_some_and(|list| list.iter().any(|p| p.status == PendingStatus::Sending));
        assert!(
            !stuck_sending,
            "bracketed enter failure must not wedge queued prompt in Sending"
        );
    });

    // 3. Queued TUI-opening slash command switches pane to terminal.
    let (view3, cx3, _, _) = fixture(cx, "chat-queue-slash-tui", &permission(), "ready");
    set_state(&view3, cx3, AgentState::Done);
    let pane3 = view3.read_with(cx3, |shell, _| shell.layout.focused().unwrap());
    view3.update(cx3, |shell, cx| {
        shell.chat.prompt_delivery = Some(Delivery::Applied);
        shell
            .chat
            .logs
            .entry(local_key(SESSION))
            .or_default()
            .queued_prompts
            .push_back(QueuedChatPrompt {
                id: 99,
                display_text: "/config".into(),
                submitted_payload: "/config".into(),
                attachments: Vec::new(),
            });
        shell.flush_queued_chat_prompt_if_ready(&local_key(SESSION), cx);
    });
    cx3.run_until_parked();
    assert!(
        !view3.read_with(cx3, |shell, app_cx| shell.is_pane_chat_view(pane3, app_cx)),
        "queued TUI-opening slash command must switch pane to terminal"
    );
}

#[gpui::test]
fn unbracketed_turn_watcher_stops_when_transport_becomes_stale(cx: &mut TestAppContext) {
    let (view, cx, _, _) = fixture(
        cx,
        "chat-unbracketed-stale-transport",
        &permission(),
        "ready",
    );
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell.chat.prompt_confirmed = Some(false);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("hello unbracketed", window, cx);
            });
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(!shell.chat.turn_tasks.is_empty());
        assert_eq!(
            shell.chat.pending_prompts[&local_key(SESSION)][0].status,
            PendingStatus::Sending
        );
    });
    // Keep a draft in the composer so failure keeps the pending card in ReviewRequired
    // instead of restoring into an empty composer, then drop the pane's live transport.
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("next draft", window, cx);
            });
            shell.live.remove(&pane);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(
            shell.chat.turn_tasks.is_empty(),
            "stale transport must stop unbracketed turn watcher promptly"
        );
        assert_eq!(
            shell.chat.pending_prompts[&local_key(SESSION)][0].status,
            PendingStatus::ReviewRequired,
            "stale transport must transition pending prompt to ReviewRequired"
        );
    });
}

#[gpui::test]
fn clear_command_resets_chat_calls_daemon_chat_clear_and_sends_provider_clear_command(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};
    use krill_proto::input::Delivery;

    let (view, cx, _, sent) = fixture(cx, "chat-clear-agy", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());
    let workflow_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_calls = workflow_calls.clone();

    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "conv-old-1".into(),
                    transcript_path: "/tmp/old.jsonl".into(),
                    next_offset: 120,
                    reset: false,
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "old question".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "old answer".into(),
                            ..Default::default()
                        },
                    ],
                    context_usage: None,
                },
            );
            shell.chat.workflow_call = Some(Arc::new(move |req: &str| {
                recorded_calls.lock().unwrap().push(req.to_owned());
                if req.contains("\"chat_clear\"") {
                    Ok(r#"{"ok":true,"data":{"cleared":true}}"#.to_owned())
                } else {
                    Ok(r#"{"ok":true,"data":{"agent":"agy","session_id":"","transcript_path":"","next_offset":0,"reset":false,"bound":false,"items":[]}}"#.to_owned())
                }
            }));
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            // Include trailing space and mixed case (as produced by autocomplete or manual typing).
            input.update(cx, |state, cx| state.set_value("/CLEAR ", window, cx));
            shell.submit_chat_prompt(&local_key(SESSION), window, cx);
        });
    });

    // Immediately after submit, local chat log must already be empty and unbound.
    view.read_with(cx, |shell, _| {
        let log = &shell.chat.logs[&local_key(SESSION)];
        assert!(log.items.is_empty(), "local items must clear immediately");
        assert!(!log.bound, "log must unbind on /clear");
        assert_eq!(log.offset, 0);
        assert_eq!(log.binding, (String::new(), String::new()));
    });

    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(80));
    cx.run_until_parked();

    // Daemon `chat_clear` RPC must have been called for this session.
    let calls = workflow_calls.lock().unwrap();
    assert!(
        calls.iter().any(|c| c.contains("\"action\":\"chat_clear\"")
            && c.contains(&format!("\"session\":{}", SESSION.0))),
        "expected daemon chat_clear RPC call, got: {calls:?}"
    );

    // PTY must receive trimmed `/clear` (no trailing space) + `\r`.
    let payloads = sent.lock().unwrap();
    assert_eq!(payloads.len(), 2, "expected paste + Enter: {payloads:?}");
    assert_eq!(
        payloads[0], b"\x1b[200~/clear\x1b[201~",
        "clear command must be trimmed with no trailing space"
    );
    assert_eq!(payloads[1], b"\r");

    // Subsequent unbound poll must keep chat empty; new conversation poll binds cleanly.
    cx.update(|_, cx| {
        view.update(cx, |shell, _| {
            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: String::new(),
                    transcript_path: String::new(),
                    next_offset: 0,
                    reset: false,
                    bound: false,
                    items: Vec::new(),
                    context_usage: None,
                },
            );
            assert!(shell.chat.logs[&local_key(SESSION)].items.is_empty());

            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "conv-new-2".into(),
                    transcript_path: "/tmp/new.jsonl".into(),
                    next_offset: 50,
                    reset: false,
                    bound: true,
                    items: vec![ChatItem {
                        kind: ChatItemKind::User,
                        text: "fresh prompt".into(),
                        ..Default::default()
                    }],
                    context_usage: None,
                },
            );
            let log = &shell.chat.logs[&local_key(SESSION)];
            assert_eq!(log.items.len(), 1);
            assert_eq!(log.items[0].text, "fresh prompt");
            assert_eq!(log.binding.0, "conv-new-2");
        });
    });
}

#[gpui::test]
fn clear_command_translates_to_new_for_codex_and_runs_from_autocomplete_and_quick_menu(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::agent_history::ChatPollSnapshot;
    use krill_proto::input::Delivery;

    let (view, cx, _, sent) = fixture(cx, "chat-clear-codex", &permission(), "ready");
    let pane = view.read_with(cx, |shell, _| shell.layout.focused().unwrap());

    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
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
            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "codex".into(),
                    session_id: "codex-old".into(),
                    transcript_path: "/tmp/codex-old.jsonl".into(),
                    next_offset: 80,
                    reset: false,
                    bound: true,
                    items: Vec::new(),
                    context_usage: None,
                },
            );
            shell.chat.prompt_delivery = Some(Delivery::Applied);
            let input = shell.ensure_chat_input(local_key(SESSION), window, cx);
            input.update(cx, |state, cx| state.set_value("/cl", window, cx));
            // Simulate open slash autocomplete with `/clear` selected.
            let ac = shell
                .chat
                .autocomplete
                .entry(local_key(SESSION))
                .or_default();
            ac.trigger = Some(crate::shell::chat::catalog::AutocompleteTrigger {
                kind: crate::shell::chat::catalog::AutocompleteKind::Slash,
                query: "cl".into(),
                replace_range: 0..3,
            });
            ac.items = vec![crate::shell::chat::catalog::AutocompleteCandidate {
                label: "/clear".into(),
                detail: "Clear conversation".into(),
                insert_text: "/clear ".into(),
                source: crate::shell::chat::catalog::AutocompleteSource::Builtin,
            }];
            ac.selected = 0;

            // Tab (execute_zero_arg = false) completes `/clear` without submitting.
            assert!(shell.accept_chat_autocomplete(&local_key(SESSION), None, false, window, cx));
            assert_eq!(input.read(cx).value().as_ref(), "/clear");
            assert!(
                sent.lock().unwrap().is_empty(),
                "Tab must not submit /clear"
            );

            // Re-open autocomplete while exact `/clear` is typed: direct-submit check must be true.
            let ac = shell
                .chat
                .autocomplete
                .entry(local_key(SESSION))
                .or_default();
            ac.trigger = Some(crate::shell::chat::catalog::AutocompleteTrigger {
                kind: crate::shell::chat::catalog::AutocompleteKind::Slash,
                query: "clear".into(),
                replace_range: 0..6,
            });
            ac.items = vec![crate::shell::chat::catalog::AutocompleteCandidate {
                label: "/clear".into(),
                detail: "Clear conversation".into(),
                insert_text: "/clear ".into(),
                source: crate::shell::chat::catalog::AutocompleteSource::Builtin,
            }];
            assert!(
                shell.chat_autocomplete_should_submit_directly(&local_key(SESSION), &input, cx),
                "exact /clear with popup open must submit on first Enter"
            );

            // Accepting `/clear` with Enter/click (execute_zero_arg = true) submits immediately.
            assert!(shell.accept_chat_autocomplete(&local_key(SESSION), Some(0), true, window, cx));
        });
    });

    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(80));
    cx.run_until_parked();

    let payloads = sent.lock().unwrap();
    assert_eq!(payloads.len(), 2);
    assert_eq!(
        payloads[0], b"\x1b[200~/clear\x1b[201~",
        "codex must receive /clear directly (live codex /new opens a worktree modal)"
    );
    assert_eq!(payloads[1], b"\r");
}

/// CHAT-2: Switching away to another tab while a chat prompt is in flight must keep
/// `PendingChatPrompt` alive (transitioning to `Queued` instead of calling `confirm_pending_prompt`
/// and deleting it), and reconcile cleanly once the transcript item arrives; switching the pane
/// itself to Terminal view still detaches.
#[gpui::test]
fn chat2_hiding_chat_tab_preserves_pending_prompt_while_terminal_switch_detaches(
    cx: &mut TestAppContext,
) {
    use krill_app_core::layout::Layout;

    let (view, cx, _, sent) = fixture(cx, "chat2-hide-tab-pending", &permission(), "ready");
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            // Disable the test shortcut that auto-confirms when `poll_call.is_none()` so the
            // real hidden-tab vs Terminal-switch delivery watch loop runs.
            shell.chat.prompt_confirmed = Some(false);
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
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("keep me across tab switch", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), 1);

    // Immediately switch to a new tab while the delayed Enter is still in flight.
    view.update(cx, |shell, cx| {
        shell.change(true, cx, Layout::new_tab);
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(80));
    cx.run_until_parked();

    view.read_with(cx, |shell, _| {
        let pending = shell
            .chat
            .pending_prompts
            .get(&key)
            .expect("pending prompt must NOT be deleted when tab is temporarily hidden");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].display_text, "keep me across tab switch");
        assert!(
            !shell.chat.prompt_review.contains(&key),
            "hiding a chat tab must not trigger false ReviewRequired"
        );
    });

    // When the user transcript item lands on poll, the preserved pending prompt reconciles cleanly.
    view.update(cx, |shell, _| {
        shell.chat.prompt_confirmed = None;
        let (sid, path, next_offset) = shell.chat.logs.get(&key).map_or_else(
            || ("s-chat2".into(), "/tmp/chat2.jsonl".into(), 120),
            |l| (l.binding.0.clone(), l.binding.1.clone(), l.offset + 120),
        );
        shell.apply_chat_poll_for_host(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: sid,
                transcript_path: path,
                next_offset,
                reset: false,
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "keep me across tab switch".into(),
                    ..Default::default()
                }],
                context_usage: None,
            },
            None,
        );
    });
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "preserved pending prompt must reconcile cleanly once transcript echoes it"
        );
    });

    // Contrast: switching back to the tab and switching the pane to Terminal view detaches.
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell.chat.prompt_confirmed = Some(false);
            shell.change(true, cx, |l| l.activate(0));
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("detached on terminal switch", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
            let pane = shell.layout.focused().unwrap();
            shell.set_pane_chat_view(pane, false, cx);
        });
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(80));
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "switching the pane to Terminal view must detach the pending prompt"
        );
    });
}

/// DAEMON-2 + CHAT-3: Bound bot chat prompts route through `BotRpcRequest::SendBotChatPrompt`
/// (never raw PTY keystrokes when RPC is available), surface `SessionRefused`/`Error` cleanly
/// while restoring the draft, fall back to PTY only for older daemons lacking the RPC, skip RPC
/// for `/clear`, render dismissible `BotSessionSummary.last_error`, and block submission while
/// starting (`!is_linked()`) without losing the draft.
#[gpui::test]
fn daemon2_and_chat3_bot_chat_prompt_rpc_errors_fallback_and_starting_guard(
    cx: &mut TestAppContext,
) {
    use crate::shell::Live;
    use krill_proto::bots::{
        BotConfig, BotId, BotRefusalCode, BotRpcRequest, BotRpcResponse, BotSessionKind,
        BotSessionRefusal, BotSessionSummary,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let (view, cx, _, sent) = fixture(cx, "daemon2-chat3-bot-rpc", &permission(), "ready");
    let key = local_key(SESSION);
    let rpc_prompts: Arc<Mutex<Vec<(String, SessionId, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let mode = Arc::new(AtomicUsize::new(0)); // 0=ok, 1=refused, 2=unsupported-rpc
    let rpc_prompts_ref = Arc::clone(&rpc_prompts);
    let mode_ref = Arc::clone(&mode);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::SendBotChatPrompt {
            bot_id,
            session_id,
            prompt,
        } => {
            rpc_prompts_ref.lock().unwrap().push((
                bot_id.as_str().to_owned(),
                *session_id,
                prompt.clone(),
            ));
            match mode_ref.load(Ordering::SeqCst) {
                0 => Ok(BotRpcResponse::Ok),
                1 => Ok(BotRpcResponse::SessionRefused(Box::new(
                    BotSessionRefusal {
                        code: BotRefusalCode::SpawnFailed,
                        agent: Some("claude".into()),
                        installed_version: None,
                        minimum_version: None,
                        detail: Some("bot session still initializing".into()),
                    },
                ))),
                _ => Ok(BotRpcResponse::Error("bad request".into())),
            }
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let cfg = BotConfig::new(
        BotId::new("krill-bot").unwrap(),
        "Krill Bot",
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    let summary = BotSessionSummary {
        session_id: SESSION,
        bot_id: cfg.id.clone(),
        link_id: None,
        pid: 5100,
        live: true,
        working: false,
        label: "Home".into(),
        created_at_ms: 1_700_000_000_001,
        kind: BotSessionKind::Home,
        last_error: Some("Claude auth expired".into()),
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[summary])
        .bots
        .remove(0);

    // 1. Setup bot session, clear test `send_input` override initially so real RPC routing runs,
    //    and verify `BotSessionSummary.last_error` renders a dismissible notice.
    view.update(cx, |shell, cx| {
        shell.bot_rpc_override = Some(rpc.clone());
        shell.chat.send_input = None;
        shell.apply_sidebar_state(0, vec![row], Vec::new(), cx);
        let pane = shell.layout.focused().unwrap();
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        shell.attach_test(pane, SESSION, ours, cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("chat-bot-session-error").is_some(),
        "BotSessionSummary.last_error must render a visible banner in Chat UI"
    );

    // 2. Starting guard (CHAT-3):
    //    (a) When bot startup is in flight (`bot_ui.opening`), submit blocks without clearing draft.
    //    (b) When no Bot RPC is available and `!live.pane.is_linked()`, submit also blocks without
    //        clearing draft.
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
            let bot_key = (
                krill_app_core::hosts::HostId::Local,
                BotId::new("krill-bot").unwrap(),
            );
            shell.bot_ui.opening.insert(bot_key.clone());
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |s, cx| s.set_value("do not lose me", window, cx));
            shell.submit_chat_prompt(&key, window, cx);
            assert_eq!(
                input.read(cx).value().as_ref(),
                "do not lose me",
                "CHAT-3: bot startup in flight must NOT clear or drop composer draft"
            );
            assert!(
                !shell.chat.prompt_failed.contains(&key),
                "starting guard must not show a false send-failed error"
            );
            shell.bot_ui.opening.remove(&bot_key);

            let saved_rpc = shell.bot_rpc_override.take();
            shell.live.insert(pane, Live::new(Task::ready(())));
            shell.submit_chat_prompt(&key, window, cx);
            assert_eq!(
                input.read(cx).value().as_ref(),
                "do not lose me",
                "CHAT-3: unlinked non-RPC session must NOT clear or drop composer draft"
            );
            shell.bot_rpc_override = saved_rpc;
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            shell.attach_test(pane, SESSION, ours, cx);
            let live = shell.live.get_mut(&pane).unwrap();
            live.sock = Some(theirs);
            live.target = Some(krill_app_core::hosts::HostTarget::local(
                krill_proto::daemon::Paths {
                    socket: "/fake/socket".into(),
                    holder: "/fake/holder".into(),
                    krilld: "/fake/krilld".into(),
                },
            ));
        });
    });

    // 3. Normal bound bot prompt (including multiline with `Modes::default()`, i.e. before
    //    desktop PTY receives `BRACKETED_PASTE`) routes via `SendBotChatPrompt` RPC without
    //    tripping `multiline_blocked`.
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |s, cx| {
                s.set_value("hello bot via rpc\nsecond line", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
            assert!(
                !shell.chat.multiline_blocked.contains(&key),
                "multiline bot prompt routed via SendBotChatPrompt must bypass upfront PTY multiline_blocked"
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        *rpc_prompts.lock().unwrap(),
        vec![(
            "krill-bot".to_owned(),
            SESSION,
            "hello bot via rpc\nsecond line".to_owned()
        )]
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "bound bot prompt delivered via RPC must not double-send raw PTY bytes"
    );

    // 4. `SessionRefused` surfaces exact error message in `prompt_error_messages` and restores draft.
    mode.store(1, Ordering::SeqCst);
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |s, cx| s.set_value("refused draft", window, cx));
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |shell, cx| {
        assert!(
            shell
                .chat
                .prompt_error_messages
                .get(&key)
                .is_some_and(|m| m.contains("bot session still initializing")),
            "SessionRefused detail must surface in prompt_error_messages, got {:?}",
            shell.chat.prompt_error_messages.get(&key)
        );
        assert!(shell.chat.prompt_failed.contains(&key));
        assert_eq!(
            shell.chat.inputs[&key].0.read(cx).value().as_ref(),
            "refused draft",
            "failed SendBotChatPrompt must restore the draft cleanly"
        );
    });

    // 5. Unsupported daemon RPC falls back cleanly to PTY delivery.
    mode.store(2, Ordering::SeqCst);
    let pty_captured = Arc::clone(&sent);
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell.chat.send_input = Some(Box::new(move |bytes| {
                pty_captured.lock().unwrap().push(bytes);
                true
            }));
            let pane = shell.layout.focused().unwrap();
            let pending_id = 777;
            shell
                .chat
                .pending_prompts
                .entry(key.clone())
                .or_default()
                .push(PendingChatPrompt {
                    id: pending_id,
                    origin_item: 0,
                    submitted_payload: "fallback to pty".into(),
                    display_text: "fallback to pty".into(),
                    attachments: Vec::new(),
                    status: PendingStatus::Sending,
                    submitted_at_ms: 0,
                });
            let dispatch = PendingDispatch {
                key: key.clone(),
                pane,
                session: SESSION,
                pending_id,
                submitted_payload: "fallback to pty".into(),
                bytes: b"fallback to pty".to_vec(),
                modes: Modes::default(),
                opens_terminal: false,
                local_slash: false,
                steer: false,
            };
            shell.start_bot_chat_prompt_rpc(
                BotId::new("krill-bot").unwrap(),
                rpc.clone(),
                dispatch,
                Some(&*window),
                cx,
            );
        });
    });
    cx.executor()
        .advance_clock(krill_proto::input::PASTE_SUBMIT_DELAY + Duration::from_millis(80));
    cx.run_until_parked();
    assert!(
        !sent.lock().unwrap().is_empty(),
        "unsupported SendBotChatPrompt error must fall back cleanly to PTY delivery"
    );
}

/// CHAT-6: First transcript bind from an empty unbound log with `snap.reset == true` must be
/// treated as `initial_bind` (no epoch bump, no `ReviewRequired`, pending prompt reconciles).
#[gpui::test]
fn chat6_initial_bind_with_reset_true_preserves_pending_epoch_and_reconciles(
    cx: &mut TestAppContext,
) {
    let (view, cx, _, _) = fixture(cx, "chat6-initial-bind-reset", &permission(), "ready");
    let key = local_key(SESSION);

    view.update(cx, |shell, _| {
        let log = shell.chat.logs.entry(key.clone()).or_default();
        log.bound = false;
        log.items.clear();
        let initial_epoch = log.epoch;
        let id = 888;
        shell
            .chat
            .pending_prompts
            .entry(key.clone())
            .or_default()
            .push(PendingChatPrompt {
                id,
                origin_item: 0,
                submitted_payload: "first message before bind".into(),
                display_text: "first message before bind".into(),
                attachments: Vec::new(),
                status: PendingStatus::Queued,
                submitted_at_ms: 0,
            });
        shell
            .chat
            .pending_epochs
            .insert((key.clone(), id), initial_epoch);

        // First bound poll arrives with `reset: true` (as krilld emits when binding first transcript).
        shell.apply_chat_poll_for_host(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "sid-first".into(),
                transcript_path: "/tmp/first.jsonl".into(),
                next_offset: 64,
                reset: true,
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "first message before bind".into(),
                    ..Default::default()
                }],
                context_usage: None,
            },
            None,
        );
        assert_eq!(
            shell.chat.logs[&key].epoch, initial_epoch,
            "CHAT-6: initial bind with reset=true on empty unbound log must not bump epoch"
        );
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "pending prompt submitted while unbound must reconcile cleanly on first bind"
        );
        assert!(!shell.chat.prompt_review.contains(&key));
    });
}

#[gpui::test]
fn queued_pending_prompt_reconciles_after_transcript_rebind_and_escalates_on_exit(
    cx: &mut TestAppContext,
) {
    use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};
    use krill_proto::control::AgentState;

    const PROMPT: &str = "매일 크릴 오류 확인해서 릴리즈해줘";
    let (view, cx, _, _) = fixture(cx, "chat-queued-rebind", &permission(), "ready");
    let key = local_key(SESSION);

    // 1. Start bound to hijacked worker transcript and enqueue a `PendingStatus::Queued` prompt.
    view.update(cx, |shell, _| {
        shell.apply_chat_poll(
            SESSION,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "worker-conv".into(),
                transcript_path: "/fake/brain/worker-conv/transcript_full.jsonl".into(),
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "worker status".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let epoch = shell.chat.logs[&key].epoch;
        shell.chat.pending_prompts.insert(
            key.clone(),
            vec![super::PendingChatPrompt {
                id: 77,
                origin_item: 5,
                submitted_payload: PROMPT.into(),
                display_text: PROMPT.into(),
                attachments: Vec::new(),
                status: super::PendingStatus::Queued,
                submitted_at_ms: 1_796_109_413_000, // 2026-12-01T07:16:53Z
            }],
        );
        shell.chat.pending_epochs.insert((key.clone(), 77), epoch);
    });

    // 2. Daemon repairs binding to the real parent transcript. An older identical prompt (before
    //    submitted_at_ms) must NOT falsely reconcile, while the post-submission prompt DOES.
    view.update(cx, |shell, _| {
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "parent-conv".into(),
                transcript_path: "/fake/brain/parent-conv/transcript_full.jsonl".into(),
                bound: true,
                reset: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: PROMPT.into(),
                    at: "2026-12-01T05:00:00Z".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            None,
            AgentState::Working,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        assert_eq!(
            shell.chat.pending_prompts.get(&key).map_or(0, Vec::len),
            1,
            "rebased queued prompt must not match an older pre-submission user turn"
        );
    });

    view.update(cx, |shell, _| {
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "parent-conv".into(),
                transcript_path: "/fake/brain/parent-conv/transcript_full.jsonl".into(),
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: PROMPT.into(),
                    at: "2026-12-01T07:16:53Z".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            None,
            AgentState::Done,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "rebased queued prompt must reconcile once matching post-submission turn arrives"
        );
    });

    // 3. Same-binding reset preserves reconciliation, and Exited escalates remaining Queued to ReviewRequired.
    view.update(cx, |shell, _| {
        let epoch = shell.chat.logs[&key].epoch;
        shell.chat.pending_prompts.insert(
            key.clone(),
            vec![super::PendingChatPrompt {
                id: 78,
                origin_item: 2,
                submitted_payload: "dropped on exit".into(),
                display_text: "dropped on exit".into(),
                attachments: Vec::new(),
                status: super::PendingStatus::Queued,
                submitted_at_ms: 1_796_109_500_000,
            }],
        );
        shell.chat.pending_epochs.insert((key.clone(), 78), epoch);
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "parent-conv".into(),
                transcript_path: "/fake/brain/parent-conv/transcript_full.jsonl".into(),
                bound: true,
                reset: true,
                ..Default::default()
            },
            None,
            AgentState::Exited,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        let pending = &shell.chat.pending_prompts[&key];
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].status,
            super::PendingStatus::ReviewRequired,
            "queued prompt must escalate to ReviewRequired once the agent exits"
        );
        assert!(shell.chat.prompt_review.contains(&key));
    });
}

#[test]
fn extract_leading_local_image_paths_handles_raw_quoted_escaped_at_and_heic() {
    let (paths, rest) = super::extract_leading_local_image_paths(
        "/Users/macmini/Downloads/IMG_6269.PNG 이거 보면 모바일에서 버그가 있어",
    );
    assert_eq!(
        paths,
        vec![std::path::PathBuf::from(
            "/Users/macmini/Downloads/IMG_6269.PNG"
        )]
    );
    assert_eq!(rest, "이거 보면 모바일에서 버그가 있어");

    let (paths, rest) = super::extract_leading_local_image_paths(
        "@'/tmp/my shot'\\''s.heic' \"/tmp/second image.webp\" /tmp/third\\ pic.jpg 설명해줘",
    );
    assert_eq!(
        paths,
        vec![
            std::path::PathBuf::from("/tmp/my shot's.heic"),
            std::path::PathBuf::from("/tmp/second image.webp"),
            std::path::PathBuf::from("/tmp/third pic.jpg"),
        ]
    );
    assert_eq!(rest, "설명해줘");

    // Non-image paths or plain prose are left untouched.
    let (paths, rest) = super::extract_leading_local_image_paths("/tmp/notes.txt hello world");
    assert!(paths.is_empty());
    assert_eq!(rest, "/tmp/notes.txt hello world");
}

#[gpui::test]
fn screenshot_p0_raw_image_path_preamble_sending_reset_rebind_and_later_turn_eviction(
    cx: &mut TestAppContext,
) {
    use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};
    use krill_proto::control::AgentState;

    let (view, cx, _, _sent) = fixture(cx, "chat-screenshot-p0-reconcile", &permission(), "ready");
    let key = local_key(SESSION);

    // 1. Raw pasted image path in `display_text` with `attachments: []` reconciles against
    // `krilld`-stripped `file_path` + launch-preamble-wrapped `item.text` (CHAT-1a).
    view.update(cx, |shell, _| {
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "conv-1".into(),
                transcript_path: "/fake/brain/conv-1/transcript_full.jsonl".into(),
                bound: true,
                ..Default::default()
            },
            None,
            AgentState::Done,
            std::time::Instant::now(),
        );
        let epoch = shell.chat.logs[&key].epoch;
        shell.chat.pending_prompts.insert(
            key.clone(),
            vec![super::PendingChatPrompt {
                id: 101,
                origin_item: 0,
                submitted_payload: "/Users/macmini/Downloads/IMG_6269.PNG 이거 보면 모바일 버그"
                    .into(),
                display_text: "/Users/macmini/Downloads/IMG_6269.PNG 이거 보면 모바일 버그".into(),
                attachments: Vec::new(),
                status: super::PendingStatus::Queued,
                submitted_at_ms: 1_796_109_000_000,
            }],
        );
        shell.chat.pending_epochs.insert((key.clone(), 101), epoch);
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "conv-1".into(),
                transcript_path: "/fake/brain/conv-1/transcript_full.jsonl".into(),
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "You are a Krill bot. Read SOUL.md.\n---\n이거 보면 모바일 버그".into(),
                    file_path: "/Users/macmini/Downloads/IMG_6269.PNG".into(),
                    at: "2026-12-03T10:00:00Z".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            None,
            AgentState::Working,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "raw pasted image path prompt must reconcile against krilld-stripped + preamble User item"
        );
    });

    // 2. `PendingStatus::Sending` across a transcript `reset` migrates `pending_epochs` so it
    // is NOT orphaned once it transitions to `Queued` (CHAT-1c).
    view.update(cx, |shell, _| {
        let epoch = shell.chat.logs[&key].epoch;
        shell.chat.pending_prompts.insert(
            key.clone(),
            vec![super::PendingChatPrompt {
                id: 102,
                origin_item: 5,
                submitted_payload: "in-flight across reset".into(),
                display_text: "in-flight across reset".into(),
                attachments: Vec::new(),
                status: super::PendingStatus::Sending,
                submitted_at_ms: 1_796_109_100_000,
            }],
        );
        shell.chat.pending_epochs.insert((key.clone(), 102), epoch);
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "conv-2".into(),
                transcript_path: "/fake/brain/conv-2/transcript_full.jsonl".into(),
                bound: true,
                reset: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "in-flight across reset".into(),
                    at: "2026-12-03T10:01:41Z".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            None,
            AgentState::Working,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "PendingStatus::Sending must migrate epoch on reset and reconcile immediately"
        );
    });

    // 3. Stale unmatched `PendingStatus::Queued` entry is evicted once a strictly newer User turn
    // appears in the transcript (CHAT-1b).
    view.update(cx, |shell, _| {
        let epoch = shell.chat.logs[&key].epoch;
        shell.chat.pending_prompts.insert(
            key.clone(),
            vec![super::PendingChatPrompt {
                id: 103,
                origin_item: 0,
                submitted_payload: "rewritten old prompt".into(),
                display_text: "rewritten old prompt".into(),
                attachments: Vec::new(),
                status: super::PendingStatus::Queued,
                submitted_at_ms: 1_796_109_000_000, // 2026-12-01T07:10:00Z
            }],
        );
        shell.chat.pending_epochs.insert((key.clone(), 103), epoch);
        shell.apply_chat_poll_for_host_with_state(
            SESSION,
            krill_app_core::hosts::HostId::Local,
            ChatPollSnapshot {
                agent: "agy".into(),
                session_id: "conv-2".into(),
                transcript_path: "/fake/brain/conv-2/transcript_full.jsonl".into(),
                bound: true,
                items: vec![ChatItem {
                    kind: ChatItemKind::User,
                    text: "뭐야 언제 시작해".into(),
                    at: "2026-12-03T18:59:00Z".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            None,
            AgentState::Working,
            std::time::Instant::now(),
        );
    });
    view.read_with(cx, |shell, _| {
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty),
            "stale Queued entry must be evicted once a strictly newer User turn appears"
        );
    });

    // 4. `rebind_chat_session` migrates `pending_epochs` and converts `Sending -> Queued` (CHAT-10).
    let next_session = SessionId(SESSION.0 + 1);
    let next_key = local_key(next_session);
    view.update(cx, |shell, _| {
        let epoch = shell.chat.logs[&key].epoch;
        let pane = shell.layout.focused().unwrap();
        shell.chat.pending_prompts.insert(
            key.clone(),
            vec![super::PendingChatPrompt {
                id: 104,
                origin_item: 3,
                submitted_payload: "across handoff".into(),
                display_text: "across handoff".into(),
                attachments: Vec::new(),
                status: super::PendingStatus::Sending,
                submitted_at_ms: 1_796_109_200_000,
            }],
        );
        shell.chat.pending_epochs.insert((key.clone(), 104), epoch);
        shell
            .chat
            .cancelling_pending_prompts
            .insert((key.clone(), 104));
        shell
            .chat
            .cancelling_pending_prompts
            .insert((key.clone(), 999));
        shell
            .chat
            .promoting_pending_prompts
            .insert((key.clone(), 104));
        shell
            .chat
            .promoting_pending_prompts
            .insert((key.clone(), 998));
        shell.rebind_chat_session(
            &krill_app_core::hosts::HostId::Local,
            SESSION,
            next_session,
            &[pane],
        );
    });
    view.read_with(cx, |shell, _| {
        let moved = &shell.chat.pending_prompts[&next_key];
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].status, super::PendingStatus::Queued);
        assert_eq!(moved[0].origin_item, 0);
        assert_eq!(
            shell.chat.pending_epochs.get(&(next_key.clone(), 104)),
            Some(&shell.chat.logs[&next_key].epoch)
        );
        assert!(
            !shell
                .chat
                .cancelling_pending_prompts
                .contains(&(key.clone(), 104)),
            "old cancelling key must be removed on rebind"
        );
        assert!(
            shell
                .chat
                .cancelling_pending_prompts
                .contains(&(next_key.clone(), 104)),
            "active cancelling key must migrate to new_key on rebind"
        );
        assert!(
            !shell
                .chat
                .cancelling_pending_prompts
                .contains(&(key.clone(), 999))
                && !shell
                    .chat
                    .cancelling_pending_prompts
                    .contains(&(next_key.clone(), 999)),
            "orphaned cancelling key must be dropped on rebind"
        );
        assert!(
            !shell
                .chat
                .promoting_pending_prompts
                .contains(&(key.clone(), 104)),
            "old promoting key must be removed on rebind"
        );
        assert!(
            shell
                .chat
                .promoting_pending_prompts
                .contains(&(next_key.clone(), 104)),
            "active promoting key must migrate to new_key on rebind"
        );
        assert!(
            !shell
                .chat
                .promoting_pending_prompts
                .contains(&(key.clone(), 998))
                && !shell
                    .chat
                    .promoting_pending_prompts
                    .contains(&(next_key.clone(), 998)),
            "orphaned promoting key must be dropped on rebind"
        );
    });
}

#[gpui::test]
fn retry_assistant_turn_skips_notice_strips_preamble_and_bare_model_opens_picker(
    cx: &mut TestAppContext,
) {
    use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};

    let (view, cx, _, sent) = fixture(cx, "chat-retry-and-model-slash", &permission(), "ready");
    let key = local_key(SESSION);

    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.focused().unwrap();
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
            // CHAT-11a: bare `/model` opens native picker when `meta.supported == true`.
            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "claude".into(),
                    session_id: "c-1".into(),
                    transcript_path: "/fake/c-1.jsonl".into(),
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "[Typed by Alice]\nactual question".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "[Krill bot mail from peer] Subject: ping\nintervening notice"
                                .into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "bot answer".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            );
            shell.chat.logs.get_mut(&key).unwrap().meta.supported = true;
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("/model", window, cx));
            shell.submit_chat_prompt(&key, window, cx);
            assert!(
                shell.is_model_picker_open(&key),
                "bare `/model` must open native model picker when composer meta is supported"
            );
            assert!(
                input.read(cx).value().is_empty(),
                "composer must be cleared after `/model` opens native picker"
            );
            assert!(
                sent.lock().unwrap().is_empty(),
                "bare `/model` must NOT write `/model` to the hidden PTY"
            );
            shell.close_all_composer_popovers(&key);

            // CHAT-8: `retry_assistant_turn` skips Notice and strips `[from Alice]` sender tag.
            shell.retry_assistant_turn(&key, 2, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec!["\x1b[200~actual question\x1b[201~".as_bytes().to_vec()],
        "retry_assistant_turn must skip Notice rows and strip sender tag"
    );
}
