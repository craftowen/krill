//! A structured bot's Home: krilld takes each message at once, its bubble stays until the message
//! has a row, and what krilld did with it is a card that can still be put right.
#![cfg(unix)]

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::i18n::catalog::chat_work as work;
use krill_app_core::settings;
use krill_bots_ui::bots::SidebarBot;
use krill_proto::bots::{
    BotChatStateSnapshot, BotConfig, BotEngineMode, BotItem, BotItemRerouteMode,
    BotItemRerouteResult, BotItemStatus, BotQueuedPromptPromoted, BotRpcRequest, BotRpcResponse,
    BotSessionKind, BotSessionLifecycle,
};
use krill_proto::control::AgentState;

use super::bot_work_tests::{
    MINUTE, NOW, bot_id, bounds, click, close_panel, item, reread, said, working, workroom,
};
use super::feed_marks::TaskMark;
use super::ui_tests::{
    SESSION, active_spinners, bot_for, fixture, poll_items, set_phase2b_session_state,
    structured_bot_for, structured_state_snap,
};
use super::*;

/// krilld as this chat sees it: what reached it, and what it answers.
#[derive(Default)]
struct Daemon {
    working: AtomicBool,
    items: Mutex<Vec<BotItem>>,
    sent: Mutex<Vec<String>>,
    cancelled: Mutex<Vec<String>>,
    cancel_response: Mutex<Option<Result<(), &'static str>>>,
    promoted: Mutex<Vec<String>>,
    promote_response: Mutex<Option<Result<BotQueuedPromptPromoted, &'static str>>>,
    fails: AtomicBool,
    moves: Mutex<Vec<(String, BotItemRerouteMode)>>,
    /// Why it leaves a message where it is (`Ok`), or the error of a krilld that knows no moves.
    refusal: Mutex<Option<Result<&'static str, &'static str>>>,
}

impl Daemon {
    fn call(&self, req: &BotRpcRequest) -> Result<BotRpcResponse, String> {
        match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![
                BotConfig::new(bot_id(), "Shop", "claude", 1_700_000_000_000).unwrap(),
            ])),
            BotRpcRequest::ListItems { .. } => {
                Ok(BotRpcResponse::Items(self.items.lock().unwrap().clone()))
            }
            BotRpcRequest::GetBotChatState { .. } => {
                Ok(BotRpcResponse::BotChatState(Box::new(self.state())))
            }
            BotRpcRequest::SendBotChatPrompt { prompt, .. } => {
                self.sent.lock().unwrap().push(prompt.clone());
                if self.fails.load(Ordering::SeqCst) {
                    return Err("disk full".into());
                }
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::CancelQueuedBotPrompt { prompt, .. } => {
                self.cancelled.lock().unwrap().push(prompt.clone());
                match *self.cancel_response.lock().unwrap() {
                    Some(Err(err)) => Err(err.into()),
                    _ => Ok(BotRpcResponse::Ok),
                }
            }
            BotRpcRequest::PromoteQueuedBotPrompt { prompt, .. } => {
                self.promoted.lock().unwrap().push(prompt.clone());
                match self.promote_response.lock().unwrap().clone() {
                    Some(Err(err)) => Err(err.into()),
                    Some(Ok(res)) => Ok(BotRpcResponse::BotQueuedPromptPromoted(res)),
                    None => Ok(BotRpcResponse::BotQueuedPromptPromoted(
                        BotQueuedPromptPromoted {
                            promoted: true,
                            already_started: false,
                            item_id: Some("item-promoted".into()),
                        },
                    )),
                }
            }
            BotRpcRequest::ClearBotChat { .. } => {
                self.sent.lock().unwrap().push("cleared".into());
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::RerouteBotItem { item_id, mode, .. } => {
                self.moves.lock().unwrap().push((item_id.clone(), *mode));
                let reason = match *self.refusal.lock().unwrap() {
                    Some(Err(error)) => return Err(error.into()),
                    refusal => refusal.map(|r| r.unwrap().to_owned()),
                };
                let items = self.items.lock().unwrap();
                let moved = BotItemRerouteResult {
                    item: items.iter().find(|i| &i.uid == item_id).unwrap().clone(),
                    rerouted: reason.is_none(),
                    target_item_id: None,
                    reason,
                };
                Ok(BotRpcResponse::BotItemRerouted(Box::new(moved)))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    }

    fn state(&self) -> BotChatStateSnapshot {
        let mut state = structured_state_snap(bot_id(), SESSION, BotSessionLifecycle::Live);
        state.working = self.working.load(Ordering::SeqCst);
        state
    }

    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

/// A window on a chat of `bot` holding `transcript`.
fn chat_of<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    bot: SidebarBot,
    transcript: Vec<ChatItem>,
    items: Vec<BotItem>,
) -> (Entity<Shell>, Arc<Daemon>, &'a mut VisualTestContext) {
    let (shell, cx) = fixture(cx, name, transcript);
    cx.simulate_resize(size(px(900.), px(900.)));
    let daemon = Arc::new(Daemon {
        items: Mutex::new(items),
        ..Default::default()
    });
    let rpc = Arc::clone(&daemon);
    shell.update(cx, |s, cx| {
        s.chat.now_override = Some(NOW);
        s.bot_rpc_override = Some(Arc::new(move |req| rpc.call(req)));
        s.sidebar_bots = vec![bot];
        cx.notify();
    });
    cx.run_until_parked();
    (shell, daemon, cx)
}

fn structured(kind: BotSessionKind) -> SidebarBot {
    let live = BotSessionLifecycle::Live;
    let mut bot = structured_bot_for(SESSION, BotEngineMode::Structured, live, 0);
    bot.sessions[0].kind = kind;
    bot
}

fn home<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    transcript: Vec<ChatItem>,
    items: Vec<BotItem>,
) -> (Entity<Shell>, Arc<Daemon>, &'a mut VisualTestContext) {
    chat_of(
        cx,
        name,
        structured(BotSessionKind::Home),
        transcript,
        items,
    )
}

/// The bot's own turn starts or ends.
fn turn(shell: &Entity<Shell>, daemon: &Daemon, cx: &mut VisualTestContext, working: bool) {
    daemon.working.store(working, Ordering::SeqCst);
    let state = daemon.state();
    shell.update(cx, |s, cx| {
        s.apply_bot_chat_state(&local_key(SESSION), state, cx);
    });
    cx.run_until_parked();
}

fn type_text(shell: &Entity<Shell>, cx: &mut VisualTestContext, text: &str, send: bool) {
    let key = local_key(SESSION);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value(text, window, cx));
            if send {
                s.submit_chat_prompt(&key, window, cx);
            }
        });
    });
    cx.run_until_parked();
}

fn say(shell: &Entity<Shell>, cx: &mut VisualTestContext, text: &str) {
    type_text(shell, cx, text, true);
}

/// The messages the app itself keeps for later.
fn held(shell: &Entity<Shell>, cx: &VisualTestContext) -> Vec<String> {
    shell.read_with(cx, |s, _| {
        let log = &s.chat.logs[&local_key(SESSION)];
        let text = |q: &QueuedChatPrompt| q.display_text.clone();
        log.queued_prompts.iter().map(text).collect()
    })
}

fn bubbles(shell: &Entity<Shell>, cx: &VisualTestContext) -> Vec<(String, PendingStatus)> {
    shell.read_with(cx, |s, _| {
        let sent = s.chat.pending_prompts.get(&local_key(SESSION));
        sent.into_iter()
            .flatten()
            .map(|p| (p.display_text.clone(), p.status))
            .collect()
    })
}

fn submitted(texts: &[&str]) -> Vec<(String, PendingStatus)> {
    let sent = |text: &&str| ((*text).to_owned(), PendingStatus::Submitted);
    texts.iter().map(sent).collect()
}

/// The row krilld writes for item `number`: a message it gave that work, or its `result`.
fn task(how: &str, number: u64, text: &str, at_secs: u64) -> ChatItem {
    let kind = if how == "result" {
        ChatItemKind::Assistant
    } else {
        ChatItemKind::User
    };
    ChatItem {
        tool_name: format!("krill:item:{how}"),
        tool_id: format!("item-{number}"),
        ..said(kind, text, at_secs)
    }
}

/// What the rows of tasks say in the chat: their text, their item and where they can still move.
fn tasks(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Vec<(String, Option<TaskMark>)> {
    shell.update(cx, |s, _| {
        let log = s.chat.logs.get_mut(&local_key(SESSION)).unwrap();
        let feed = log.display_feed();
        feed.rows()
            .iter()
            .filter_map(|row| match row {
                work_run::DisplayRow::Item { abs_idx, item } if work_run::is_task_row(item) => {
                    let task = feed.marks(*abs_idx).and_then(|m| m.task);
                    Some((item.text.clone(), task))
                }
                _ => None,
            })
            .collect()
    })
}

/// Whatever the bot is doing and however follow-ups are set, each message reaches krilld at once
/// and its bubble waits below the running turn, without a choice nobody has to make.
#[gpui::test]
fn a_busy_home_is_sent_every_message_at_once(cx: &mut TestAppContext) {
    let transcript = vec![said(ChatItemKind::User, "Build the guide", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-direct-send", transcript, vec![]);
    cx.update(|_, cx| settings::set_bot_queue_follow_ups(true, cx));
    turn(&shell, &daemon, cx, true);

    say(&shell, cx, "And the price list");
    say(&shell, cx, "What time is it?");
    assert_eq!(daemon.sent(), ["And the price list", "What time is it?"]);
    assert!(held(&shell, cx).is_empty());
    let waiting = submitted(&["And the price list", "What time is it?"]);
    assert_eq!(bubbles(&shell, cx), waiting);
    assert!(cx.debug_bounds("chat-queued-strip").is_none());

    // The turn above them is still the one that runs.
    let (status, bubble) = (
        bounds(cx, "chat-turn-status"),
        bounds(cx, "chat-pending-card"),
    );
    assert!(status.bottom() <= bubble.top(), "{status:?} {bubble:?}");
    assert_eq!(active_spinners(cx), 1);

    type_text(&shell, cx, "One more", false);
    assert!(cx.debug_bounds("desktop-chat-send").is_some());
    assert!(cx.debug_bounds("chat-composer-queue").is_none());
    assert!(cx.debug_bounds("chat-composer-steer").is_none());
}

/// krilld runs waiting messages in its own order, so a bubble leaves for the row of its message
/// and nothing else: not for another message, an answer or the end of a turn.
#[gpui::test]
fn a_bubble_leaves_only_for_its_own_row(cx: &mut TestAppContext) {
    let mut transcript = vec![said(ChatItemKind::User, "Build the guide", NOW - MINUTE)];
    let (shell, daemon, cx) = home(
        cx,
        "home-direct-bubbles",
        transcript.clone(),
        vec![working(1, "Tokyo time")],
    );
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "And the price list");
    // krilld trims what it writes down.
    say(&shell, cx, " What time is it in Tokyo?\n");

    transcript.push(task("parallel", 1, "What time is it in Tokyo?", NOW + 1));
    poll_items(&shell, cx, SESSION, &transcript);
    let left = submitted(&["And the price list"]);
    assert_eq!(bubbles(&shell, cx), left);

    transcript.push(task(
        "result",
        1,
        "**#1 Tokyo time**\n\nIt is 12:30.",
        NOW + 5,
    ));
    transcript.push(said(ChatItemKind::Assistant, "Built.", NOW + 9));
    poll_items(&shell, cx, SESSION, &transcript);
    turn(&shell, &daemon, cx, false);
    assert_eq!(bubbles(&shell, cx), left);

    transcript.push(said(ChatItemKind::User, "And the price list", NOW + 10));
    turn(&shell, &daemon, cx, true);
    poll_items(&shell, cx, SESSION, &transcript);
    assert!(bubbles(&shell, cx).is_empty());
    assert!(cx.debug_bounds("chat-pending-card").is_none());
}

/// A message that reached nobody is not dropped: it says so and goes again on a press. One that
/// krilld refused does the same, and the ones after it still arrive.
#[gpui::test]
fn a_lost_message_can_be_sent_again(cx: &mut TestAppContext) {
    let transcript = vec![said(ChatItemKind::User, "Build the guide", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-direct-lost", transcript.clone(), vec![]);
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "And the price list");

    let at = |cx: &mut VisualTestContext, now: u64| {
        shell.update(cx, |s, _| s.chat.now_override = Some(now));
        poll_items(&shell, cx, SESSION, &transcript);
    };
    at(cx, NOW + 5 * MINUTE);
    assert_eq!(bubbles(&shell, cx), submitted(&["And the price list"]));
    turn(&shell, &daemon, cx, false);
    at(cx, NOW + 6 * MINUTE);
    assert_eq!(bubbles(&shell, cx), submitted(&["And the price list"]));
    at(cx, NOW + 8 * MINUTE);
    let lost = |text: &str| (text.to_owned(), PendingStatus::ReviewRequired);
    assert_eq!(bubbles(&shell, cx), [lost("And the price list")]);

    turn(&shell, &daemon, cx, true);
    click(cx, "chat-pending-retry");
    assert_eq!(daemon.sent(), ["And the price list", "And the price list"]);
    assert_eq!(bubbles(&shell, cx), submitted(&["And the price list"]));

    // This one is refused while the next is being typed.
    daemon.fails.store(true, Ordering::SeqCst);
    let key = local_key(SESSION);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            let input = s.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| state.set_value("In euros", window, cx));
            s.submit_chat_prompt(&key, window, cx);
            input.update(cx, |state, cx| state.set_value("And in yen", window, cx));
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-prompt-error").is_some());
    daemon.fails.store(false, Ordering::SeqCst);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.submit_chat_prompt(&key, window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        bubbles(&shell, cx),
        [
            submitted(&["And the price list"]),
            vec![lost("In euros")],
            submitted(&["And in yen"]),
        ]
        .concat()
    );
}

/// A clear ends the turn it meets, so it still waits for that turn. Messages do not wait for it.
#[gpui::test]
fn a_clear_waits_for_the_turn(cx: &mut TestAppContext) {
    let transcript = vec![said(ChatItemKind::User, "Build the guide", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-direct-clear", transcript, vec![]);
    turn(&shell, &daemon, cx, true);
    for clear in ["/clear", "/new"] {
        say(&shell, cx, clear);
    }
    say(&shell, cx, "What time is it?");
    shell.update(cx, |s, cx| {
        s.flush_queued_chat_prompt_if_ready(&local_key(SESSION), cx);
    });
    cx.run_until_parked();
    assert_eq!(held(&shell, cx), ["/clear", "/new"]);
    assert_eq!(daemon.sent(), ["What time is it?"]);

    turn(&shell, &daemon, cx, false);
    assert_eq!(daemon.sent()[1], "cleared");
}

/// Every other chat keeps a message for the end of the turn, as before: a bot in a terminal, a
/// structured bot's other chats, and an agent that is no bot.
#[gpui::test]
fn other_chats_hold_a_message_for_the_turn(cx: &mut TestAppContext) {
    let transcript = || vec![said(ChatItemKind::User, "Build the guide", NOW - MINUTE)];
    for (name, bot) in [
        ("held-terminal-bot", bot_for(SESSION, false)),
        ("held-second-chat", structured(BotSessionKind::Chat)),
    ] {
        let in_terminal = bot.sessions[0].engine_mode == BotEngineMode::Pty;
        let (shell, daemon, cx) = chat_of(cx, name, bot, transcript(), vec![]);
        cx.update(|_, cx| settings::set_bot_queue_follow_ups(true, cx));
        if in_terminal {
            set_phase2b_session_state(&shell, cx, AgentState::Working, 100);
        } else {
            turn(&shell, &daemon, cx, true);
        }
        say(&shell, cx, "And the price list");
        assert_eq!(held(&shell, cx), ["And the price list"], "{name}");
        assert!(daemon.sent().is_empty(), "{name}");
        type_text(&shell, cx, "One more", false);
        assert!(cx.debug_bounds("chat-composer-queue").is_some(), "{name}");
        if in_terminal {
            set_phase2b_session_state(&shell, cx, AgentState::Done, 200);
        } else {
            turn(&shell, &daemon, cx, false);
        }
        shell.update(cx, |s, cx| {
            s.flush_queued_chat_prompt_if_ready(&local_key(SESSION), cx);
        });
        cx.run_until_parked();
        assert!(held(&shell, cx).is_empty(), "{name}");
        assert_eq!(daemon.sent(), ["And the price list"], "{name}");
    }

    let (shell, cx) = fixture(cx, "held-agent-chat", transcript());
    let typed = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&typed);
    shell.update(cx, |s, _| {
        s.chat.send_input = Some(Box::new(move |bytes| {
            record.lock().unwrap().push(bytes);
            true
        }));
    });
    set_phase2b_session_state(&shell, cx, AgentState::Working, 100);
    say(&shell, cx, "And the price list");
    assert_eq!(held(&shell, cx), ["And the price list"]);
    assert!(typed.lock().unwrap().is_empty());
}

/// krilld holds a waiting message whether or not anyone looks, so its bubble is still there when
/// the chat is opened again.
#[gpui::test]
fn a_waiting_bubble_survives_leaving_the_chat(cx: &mut TestAppContext) {
    let mut transcript = vec![said(ChatItemKind::User, "Build the guide", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-direct-leave", transcript.clone(), vec![]);
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "And the price list");

    let show = |cx: &mut VisualTestContext, session: SessionId| {
        shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, session);
            s.layout.set_chat_view(pane, true);
            s.prune_chat_sessions();
            cx.notify();
        });
        cx.run_until_parked();
    };
    show(cx, SessionId(772));
    shell.read_with(cx, |s, _| {
        assert!(!s.chat.logs.contains_key(&local_key(SESSION)));
    });
    show(cx, SESSION);
    transcript.push(said(ChatItemKind::Assistant, "Built.", NOW + 5));
    poll_items(&shell, cx, SESSION, &transcript);
    turn(&shell, &daemon, cx, false);
    assert_eq!(bubbles(&shell, cx), submitted(&["And the price list"]));
    bounds(cx, "chat-pending-card");

    transcript.push(said(ChatItemKind::User, "And the price list", NOW + 6));
    poll_items(&shell, cx, SESSION, &transcript);
    assert!(bubbles(&shell, cx).is_empty());
}

/// Each message krilld gave to a task and each answer it brought back stands with that task's
/// card, which opens it. They are neither tools nor turns of the chat's own.
#[gpui::test]
fn what_a_task_was_given_and_brought_back_is_a_card(cx: &mut TestAppContext) {
    let answer = "**#1 Tokyo time**\n\nIt is 12:30.";
    let transcript = vec![
        said(ChatItemKind::User, "Build the guide", NOW - 9 * MINUTE),
        task("parallel", 1, "What time is it in Tokyo?", NOW - 8 * MINUTE),
        task("parallel", 2, "Draw the logo", NOW - 7 * MINUTE),
        task("steer", 2, "In blue", NOW - 6 * MINUTE),
        task("queue", 2, "Then publish it", NOW - 5 * MINUTE),
        said(ChatItemKind::Assistant, "Built.", NOW - 4 * MINUTE),
        task("result", 1, answer, NOW - 3 * MINUTE),
        task(
            "result",
            9,
            "**#9 Gone**\n\nNobody knows it.",
            NOW - 2 * MINUTE,
        ),
    ];
    let done = item(1, "Tokyo time", BotItemStatus::Done, NOW - 3 * MINUTE);
    let (shell, daemon, cx) = home(
        cx,
        "home-task-cards",
        transcript,
        vec![done, working(2, "Logo")],
    );
    turn(&shell, &daemon, cx, false);

    let (merge, split) = (
        BotItemRerouteMode::MergeInto,
        BotItemRerouteMode::SplitParallel,
    );
    let row = |text: &str, number, moves| (text.to_owned(), Some(TaskMark { number, moves }));
    assert_eq!(
        tasks(&shell, cx),
        [
            row("What time is it in Tokyo?", 1, None),
            row("Draw the logo", 2, Some(merge)),
            row("In blue", 2, None),
            row("Then publish it", 2, Some(split)),
            row("It is 12:30.", 1, None),
            // Without its item there is no card, so the heading says what it is.
            ("**#9 Gone**\n\nNobody knows it.".to_owned(), None),
        ]
    );
    assert!(cx.debug_bounds("chat-work-group").is_none());
    assert_eq!(active_spinners(cx), 0);
    shell.update(cx, |s, _| {
        let log = s.chat.logs.get_mut(&local_key(SESSION)).unwrap();
        let notes = log
            .display_feed()
            .rows()
            .iter()
            .filter(|row| matches!(row, work_run::DisplayRow::ItemNote { .. }))
            .count();
        assert_eq!(notes, 0, "the rows' own cards already tell it");
    });

    // The answer's card sits right above it and opens the item, as does a message's.
    let (card, answer) = (bounds(cx, "chat-task-row"), bounds(cx, "chat-message-card"));
    assert!(card.top() < answer.bottom());
    click(cx, "chat-work-card");
    assert_eq!(workroom(&shell, cx), (true, None));
}

/// One press puts a message right. While krilld decides the button waits, a refusal or a krilld
/// that cannot do it says so and offers it again, and a move that is done leaves nothing to press.
#[gpui::test]
fn a_misplaced_message_moves_with_one_press(cx: &mut TestAppContext) {
    let mut transcript = vec![
        said(ChatItemKind::User, "Build the guide", NOW - 9 * MINUTE),
        task("parallel", 1, "And the price list", NOW - 8 * MINUTE),
    ];
    let (shell, daemon, cx) = home(
        cx,
        "home-task-move",
        transcript.clone(),
        vec![working(1, "Price list")],
    );
    turn(&shell, &daemon, cx, true);
    let notice = |cx: &VisualTestContext| shell.read_with(cx, |s, _| s.notice.clone().unwrap());
    let asked = |mode| ("item-1".to_owned(), mode);
    let merge = asked(BotItemRerouteMode::MergeInto);

    let (card, button) = (bounds(cx, "chat-work-card"), bounds(cx, "chat-task-move"));
    assert!(card.right() <= button.left());
    for (refusal, told) in [
        (Ok("item has no parallel work to merge"), None),
        (Ok("something new"), Some(work::MOVE_REFUSED.get())),
        (Err("Bad request"), Some(work::MOVE_DAEMON_OUTDATED.get())),
        (Err("disk full"), Some("disk full")),
    ] {
        *daemon.refusal.lock().unwrap() = Some(refusal);
        click(cx, "chat-task-move");
        let shown = notice(cx);
        assert!(
            !shown.contains("parallel"),
            "in the reader's words: {shown}"
        );
        if let Some(told) = told {
            assert_eq!(shown, told);
        }
        assert_eq!(bounds(cx, "chat-task-move"), button, "offered again");
        assert!(cx.debug_bounds("chat-prompt-error").is_none());
    }
    assert_eq!(*daemon.moves.lock().unwrap(), vec![merge.clone(); 4]);

    *daemon.refusal.lock().unwrap() = None;
    click(cx, "chat-task-move");
    assert_eq!(notice(cx), work::MOVE_MERGED.get());
    assert!(cx.debug_bounds("chat-task-move").is_none());
    assert_eq!(bounds(cx, "chat-work-card").size.height, card.size.height);
    assert_eq!(daemon.moves.lock().unwrap().len(), 5);

    // The other way round, for a message that joined a task.
    transcript.push(task("steer", 1, "What time is it?", NOW - MINUTE));
    poll_items(&shell, cx, SESSION, &transcript);
    click(cx, "chat-task-move");
    assert_eq!(notice(cx), work::MOVE_WAS_SPLIT.get());
    assert_eq!(
        daemon.moves.lock().unwrap().last(),
        Some(&asked(BotItemRerouteMode::SplitParallel))
    );

    // A closed item stays where it ended, and a narrow pane keeps the button's name in a tooltip.
    transcript.push(task("steer", 1, "In Tokyo", NOW - 30));
    poll_items(&shell, cx, SESSION, &transcript);
    let wide = bounds(cx, "chat-task-move");
    cx.simulate_resize(size(px(400.), px(900.)));
    cx.run_until_parked();
    let narrow = bounds(cx, "chat-task-move");
    assert!(narrow.size.width < wide.size.width && narrow.right() <= px(400.));
    let done = item(1, "Price list", BotItemStatus::Done, NOW);
    *daemon.items.lock().unwrap() = vec![done];
    reread(&shell, cx);
    assert!(cx.debug_bounds("chat-task-move").is_none());
    bounds(cx, "chat-work-card");
}

/// The page a card opens is the item's own, whichever of its rows was pressed, and the bot's
/// other chats show the same rows without a button krilld would refuse.
#[gpui::test]
fn only_a_direct_home_offers_a_move(cx: &mut TestAppContext) {
    let transcript = vec![
        said(ChatItemKind::User, "Build the guide", NOW - 9 * MINUTE),
        task("parallel", 1, "And the price list", NOW - 8 * MINUTE),
    ];
    let (shell, _, cx) = chat_of(
        cx,
        "terminal-task-row",
        bot_for(SESSION, false),
        transcript,
        vec![working(1, "Price list")],
    );
    assert!(cx.debug_bounds("chat-task-move").is_none());
    click(cx, "chat-work-card");
    assert_eq!(workroom(&shell, cx), (true, None));
    close_panel(&shell, cx);
}

/// An idle Home keeps the clean optimistic bubble (`status_row = None`, P0-1).
#[gpui::test]
fn idle_home_submitted_bubble_has_no_queued_status_or_cancel_button(cx: &mut TestAppContext) {
    let (shell, daemon, cx) = home(cx, "home-idle-clean-bubble", vec![], vec![]);
    turn(&shell, &daemon, cx, false);
    say(&shell, cx, "Hello idle Home");

    assert_eq!(bubbles(&shell, cx), submitted(&["Hello idle Home"]));
    assert!(cx.debug_bounds("chat-pending-card").is_some());
    assert!(cx.debug_bounds("chat-pending-cancel-queued").is_none());
}

/// A follow-up sent while Home is busy shows a waiting status row and cancel button that calls
/// `CancelQueuedBotPrompt` and removes only that bubble on success.
#[gpui::test]
fn busy_home_queued_bubble_shows_status_and_cancels_only_selected_entry(cx: &mut TestAppContext) {
    let transcript = vec![said(ChatItemKind::User, "Long task", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-busy-cancel-queued", transcript, vec![]);
    turn(&shell, &daemon, cx, true);

    say(&shell, cx, "First follow-up");
    say(&shell, cx, "Second follow-up");
    assert_eq!(
        bubbles(&shell, cx),
        submitted(&["First follow-up", "Second follow-up"])
    );
    assert!(cx.debug_bounds("chat-pending-cancel-queued").is_some());

    // `debug_bounds` returns the last matching selector (`Second follow-up`); only that bubble is
    // cancelled and the other waiting bubble stays intact.
    click(cx, "chat-pending-cancel-queued");
    assert_eq!(
        daemon.cancelled.lock().unwrap().as_slice(),
        ["Second follow-up"]
    );
    assert_eq!(bubbles(&shell, cx), submitted(&["First follow-up"]));
    assert!(cx.debug_bounds("chat-pending-cancel-queued").is_some());
}

/// When the daemon replies that the queued prompt already started running, the UI shows a notice
/// and triggers a transcript poll instead of crashing or silently dropping it.
#[gpui::test]
fn cancelling_already_running_queued_prompt_notifies_and_polls(cx: &mut TestAppContext) {
    let mut transcript = vec![said(ChatItemKind::User, "Long task", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-busy-cancel-running", transcript.clone(), vec![]);
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "Already started");

    *daemon.cancel_response.lock().unwrap() =
        Some(Err("prompt is already running or no longer queued"));
    click(cx, "chat-pending-cancel-queued");
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.notice.as_deref(),
            Some(ctext::PENDING_CANCEL_ALREADY_RUNNING.get())
        );
    });
    // Bubble stays until the transcript poll confirms it.
    assert_eq!(bubbles(&shell, cx), submitted(&["Already started"]));
    transcript.push(said(ChatItemKind::User, "Already started", NOW + 1));
    poll_items(&shell, cx, SESSION, &transcript);
    assert!(bubbles(&shell, cx).is_empty());
}

/// An older daemon that does not recognize `CancelQueuedBotPrompt` falls back safely with a notice.
#[gpui::test]
fn cancelling_queued_prompt_on_outdated_daemon_shows_notice_safely(cx: &mut TestAppContext) {
    let transcript = vec![said(ChatItemKind::User, "Long task", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-busy-cancel-outdated", transcript, vec![]);
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "Waiting message");

    *daemon.cancel_response.lock().unwrap() = Some(Err("Bad request"));
    click(cx, "chat-pending-cancel-queued");
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.notice.as_deref(),
            Some(ctext::PENDING_CANCEL_DAEMON_OUTDATED.get())
        );
    });
    assert_eq!(bubbles(&shell, cx), submitted(&["Waiting message"]));
    assert!(cx.debug_bounds("chat-pending-cancel-queued").is_some());
}

/// An idle Home keeps the clean optimistic bubble without a promote-to-parallel button.
#[gpui::test]
fn idle_home_submitted_bubble_has_no_promote_button(cx: &mut TestAppContext) {
    let (shell, daemon, cx) = home(cx, "home-idle-no-promote", vec![], vec![]);
    turn(&shell, &daemon, cx, false);
    say(&shell, cx, "Hello idle Home");

    assert_eq!(bubbles(&shell, cx), submitted(&["Hello idle Home"]));
    assert!(cx.debug_bounds("chat-pending-promote-queued").is_none());
}

/// A follow-up waiting behind a busy Home turn renders the one-tap parallel button alongside
/// cancel, invokes `PromoteQueuedBotPrompt`, prevents duplicate clicks while in flight, and
/// removes only the promoted bubble.
#[gpui::test]
fn busy_home_queued_bubble_promotes_only_selected_entry_and_guards_double_click(
    cx: &mut TestAppContext,
) {
    let transcript = vec![said(ChatItemKind::User, "Long task", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-busy-promote-queued", transcript, vec![]);
    turn(&shell, &daemon, cx, true);

    say(&shell, cx, "First follow-up");
    say(&shell, cx, "Second follow-up");
    assert_eq!(
        bubbles(&shell, cx),
        submitted(&["First follow-up", "Second follow-up"])
    );
    assert!(cx.debug_bounds("chat-pending-promote-queued").is_some());
    assert!(cx.debug_bounds("chat-pending-cancel-queued").is_some());

    // Simulate an in-flight promote RPC: duplicate promote or cancel calls must be ignored.
    let key = local_key(SESSION);
    let second_id = shell.read_with(cx, |s, _| s.chat.pending_prompts[&key][1].id);
    shell.update(cx, |s, cx| {
        s.chat
            .promoting_pending_prompts
            .insert((key.clone(), second_id));
        s.promote_queued_bot_prompt(&key, second_id, cx);
        s.cancel_queued_bot_prompt(&key, second_id, cx);
    });
    cx.run_until_parked();
    assert!(daemon.promoted.lock().unwrap().is_empty());
    assert!(daemon.cancelled.lock().unwrap().is_empty());
    shell.update(cx, |s, _| {
        s.chat
            .promoting_pending_prompts
            .remove(&(key.clone(), second_id));
    });

    // Real click promotes only the last waiting bubble (`Second follow-up`).
    click(cx, "chat-pending-promote-queued");
    assert_eq!(
        daemon.promoted.lock().unwrap().as_slice(),
        ["Second follow-up"]
    );
    assert_eq!(bubbles(&shell, cx), submitted(&["First follow-up"]));
    assert!(cx.debug_bounds("chat-pending-promote-queued").is_some());
}

/// When the daemon replies `already_started`, the UI notifies clearly and polls the transcript
/// before dropping the bubble.
#[gpui::test]
fn promoting_already_started_queued_prompt_notifies_and_polls(cx: &mut TestAppContext) {
    let mut transcript = vec![said(ChatItemKind::User, "Long task", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-busy-promote-started", transcript.clone(), vec![]);
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "Already started");

    *daemon.promote_response.lock().unwrap() = Some(Ok(BotQueuedPromptPromoted {
        promoted: false,
        already_started: true,
        item_id: None,
    }));
    click(cx, "chat-pending-promote-queued");
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.notice.as_deref(),
            Some(ctext::PENDING_PROMOTE_ALREADY_STARTED.get())
        );
    });
    assert_eq!(bubbles(&shell, cx), submitted(&["Already started"]));
    transcript.push(said(ChatItemKind::User, "Already started", NOW + 1));
    poll_items(&shell, cx, SESSION, &transcript);
    assert!(bubbles(&shell, cx).is_empty());
}

/// An older daemon that does not recognize `PromoteQueuedBotPrompt` falls back safely with a
/// clear notice and preserves the waiting bubble.
#[gpui::test]
fn promoting_queued_prompt_on_outdated_daemon_shows_notice_safely(cx: &mut TestAppContext) {
    let transcript = vec![said(ChatItemKind::User, "Long task", NOW - MINUTE)];
    let (shell, daemon, cx) = home(cx, "home-busy-promote-outdated", transcript, vec![]);
    turn(&shell, &daemon, cx, true);
    say(&shell, cx, "Waiting message");

    *daemon.promote_response.lock().unwrap() = Some(Err("Bad request"));
    click(cx, "chat-pending-promote-queued");
    shell.read_with(cx, |s, _| {
        assert_eq!(
            s.notice.as_deref(),
            Some(ctext::PENDING_PROMOTE_DAEMON_OUTDATED.get())
        );
    });
    assert_eq!(bubbles(&shell, cx), submitted(&["Waiting message"]));
    assert!(cx.debug_bounds("chat-pending-promote-queued").is_some());
}
