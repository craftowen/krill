//! A bot's work in its own chat: reply cards and the time between them, decisions, work cards,
//! what it hands over, and the strip under the header.
#![cfg(unix)]

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size};
use krill_app_core::i18n::{self, Language};
use krill_bots_ui::bots::LiveStatus;
use krill_proto::bots::{
    BotConfig, BotId, BotItem, BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind,
    BotItemLink, BotItemStatus, BotRpcRequest, BotRpcResponse,
};

use super::ui_tests::{SESSION, active_spinners, bot_for, fixture, poll_items, snapshot};
use super::*;

/// 2026-12-30 03:30 UTC.
pub(super) const NOW: u64 = 1_798_601_400;
pub(super) const MINUTE: u64 = 60;

/// An answer krilld was sent: the item, and the option's position or the words.
type Answer = (String, Option<u32>, Option<String>);

/// The bot's items as krilld keeps them, and the answers it was sent.
#[derive(Default)]
struct Daemon {
    items: Mutex<Vec<BotItem>>,
    answers: Mutex<Vec<Answer>>,
    refuses: AtomicBool,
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
            BotRpcRequest::AnswerBotItem {
                item_id,
                answer_text,
                option_index,
                ..
            } => {
                self.answers.lock().unwrap().push((
                    item_id.clone(),
                    *option_index,
                    answer_text.clone(),
                ));
                if self.refuses.load(Ordering::SeqCst) {
                    return Err("disk full".into());
                }
                let mut items = self.items.lock().unwrap();
                let item = items.iter_mut().find(|i| &i.uid == item_id).unwrap();
                item.status = BotItemStatus::Working;
                item.version += 1;
                item.events.push(event(
                    item,
                    BotItemEventKind::Status,
                    "needs_you -> working",
                    NOW,
                ));
                Ok(BotRpcResponse::Item(Box::new(item.clone())))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    }

    fn answered(&self) -> Vec<Answer> {
        self.answers.lock().unwrap().clone()
    }
}

pub(super) fn bot_id() -> BotId {
    BotId::new("orca-like").unwrap()
}

fn event(item: &BotItem, kind: BotItemEventKind, text: &str, at_secs: u64) -> BotItemEvent {
    BotItemEvent {
        id: item.number * 100 + item.events.len() as u64,
        item_uid: item.uid.clone(),
        actor: BotItemActor::Bot {
            bot_id: bot_id(),
            session_id: Some(SESSION),
        },
        kind,
        text: text.into(),
        decisions: Vec::new(),
        created_at_ms: at_secs * 1_000,
    }
}

/// An item that reached `status` at `at_secs`, a minute after it was added.
pub(super) fn item(number: u64, title: &str, status: BotItemStatus, at_secs: u64) -> BotItem {
    let at_ms = at_secs * 1_000;
    let mut item = BotItem {
        uid: format!("item-{number}"),
        number,
        owner_bot_id: bot_id(),
        title: title.into(),
        description: None,
        done_means: None,
        status,
        close_note: None,
        links: Vec::new(),
        events: Vec::new(),
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: at_ms,
        created_at_ms: at_ms - 60_000,
        updated_at_ms: at_ms,
        closed_at_ms: (!status.is_open()).then_some(at_ms),
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let made = event(&item, BotItemEventKind::Made, title, at_secs - MINUTE);
    item.events.push(made);
    let moved = format!("planned -> {}", status.as_str());
    let moved = event(&item, BotItemEventKind::Status, &moved, at_secs);
    item.events.push(moved);
    item
}

pub(super) fn working(number: u64, title: &str) -> BotItem {
    item(number, title, BotItemStatus::Working, NOW - 5 * MINUTE)
}

/// An item that asks its owner to choose, recommending the option at `recommended`.
fn asking(
    number: u64,
    title: &str,
    question: &str,
    options: &[&str],
    recommended: usize,
) -> BotItem {
    let at_secs = NOW - 2 * MINUTE;
    let mut item = item(number, title, BotItemStatus::NeedsYou, at_secs);
    let mut ask = event(
        &item,
        BotItemEventKind::Commented,
        "The build is green.",
        at_secs,
    );
    ask.decisions = vec![BotItemDecision {
        question: question.into(),
        options: options.iter().map(|o| (*o).to_owned()).collect(),
        recommended: Some(recommended),
        multi: false,
    }];
    item.events.insert(1, ask);
    item.done_means = Some("Live for every customer".into());
    item
}

pub(super) fn said(kind: ChatItemKind, text: &str, at_secs: u64) -> ChatItem {
    ChatItem {
        kind,
        text: text.into(),
        at: at_secs.to_string(),
        ..Default::default()
    }
}

/// A window on the bot's Home Chat holding `transcript`, over a krilld that keeps `items`.
fn work_chat<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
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
        s.sidebar_bots = vec![bot_for(SESSION, false)];
        cx.notify();
    });
    cx.run_until_parked();
    (shell, daemon, cx)
}

/// Reads the bot's items again, as the next poll does.
pub(super) fn reread(shell: &Entity<Shell>, cx: &mut VisualTestContext) {
    shell.update(cx, |s, cx| {
        s.reread_bot_items(&krill_app_core::hosts::HostId::Local);
        cx.notify();
    });
    cx.run_until_parked();
}

pub(super) fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

pub(super) fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

/// What the right panel shows: whether an item's page is open, and the list's filter.
pub(super) fn workroom(
    shell: &Entity<Shell>,
    cx: &VisualTestContext,
) -> (bool, Option<LiveStatus>) {
    shell.read_with(cx, |s, cx| {
        assert!(!s.panel_collapsed, "the workroom is open");
        let view = s.bot_ui.panel.view.as_ref().unwrap().read(cx);
        (
            view.home_item_open(),
            view.home_filter().and_then(|f| f.active),
        )
    })
}

pub(super) fn close_panel(shell: &Entity<Shell>, cx: &mut VisualTestContext) {
    shell.update(cx, |s, cx| {
        s.toggle_panel(cx);
        assert!(s.panel_collapsed);
    });
    cx.run_until_parked();
}

fn dividers(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Vec<(usize, u64)> {
    shell.update(cx, |s, _| {
        let log = s.chat.logs.get_mut(&local_key(SESSION)).unwrap();
        log.display_feed()
            .rows()
            .iter()
            .filter_map(|row| match row {
                work_run::DisplayRow::TimeDivider { abs_idx, at_ms } => {
                    Some((*abs_idx, at_ms / 1_000))
                }
                _ => None,
            })
            .collect()
    })
}

/// Each reply stands on its own surface, clear of its edges and of the next message, and the
/// time is said between groups of messages: not within a turn, however long its work took.
#[gpui::test]
fn replies_stand_apart_and_a_long_pause_says_the_time(cx: &mut TestAppContext) {
    let start = NOW - 200 * MINUTE;
    let transcript = vec![
        said(ChatItemKind::User, "Build the guide", start),
        said(
            ChatItemKind::Assistant,
            "First paragraph.\n\nSecond paragraph.",
            start + 50 * MINUTE,
        ),
        said(ChatItemKind::User, "Thanks", start + 60 * MINUTE),
        said(ChatItemKind::Assistant, "Welcome.", start + 61 * MINUTE),
        said(ChatItemKind::User, "Next one", start + 190 * MINUTE),
        said(ChatItemKind::Assistant, "On it.", start + 191 * MINUTE),
    ];
    let (shell, cx) = fixture(cx, "chat-reply-cards", transcript);
    cx.simulate_resize(size(px(900.), px(900.)));
    shell.update(cx, |s, cx| {
        s.chat.now_override = Some(NOW);
        cx.notify();
    });
    cx.run_until_parked();

    assert_eq!(
        dividers(&shell, cx),
        [(4, start + 190 * MINUTE)],
        "only the pause between groups is told"
    );
    let column = bounds(cx, "chat-message-card");
    let label = bounds(cx, "chat-time-divider-label");
    assert!((label.center().x - column.center().x).abs() <= px(1.));
    assert!(label.bottom() < column.top());

    let body = bounds(cx, "chat-message-body");
    assert!(body.left() - column.left() >= px(12.));
    assert!(column.right() - body.right() >= px(12.));
    assert!(body.top() - column.top() >= px(8.));
    assert!(column.bottom() - body.bottom() >= px(8.));
    cx.update(|_, cx| {
        let p = ui::palette(cx);
        assert!(p.is_dark());
        assert_ne!(p.chat_composer_surface(), p.chat_canvas());
    });

    // `오전 9:24` to one reader, `9:24 AM` to another.
    let before = i18n::language();
    for (lang, clock) in [
        (Language::Ko, ["오전 ", "오후 "]),
        (Language::En, [" AM", " PM"]),
    ] {
        cx.update(|_, cx| i18n::set_language(lang, cx));
        let said = shell.read_with(cx, |s, _| s.chat_clock(NOW * 1_000).unwrap());
        assert!(clock.iter().any(|half| said.contains(half)), "{said}");
    }
    cx.update(|_, cx| i18n::set_language(before, cx));
}

/// A prompt sent after a pause has the time above it at once, and the bubble from the transcript
/// that takes its place stands just as far below it.
#[gpui::test]
fn a_prompt_after_a_pause_says_the_time_at_once(cx: &mut TestAppContext) {
    let before = NOW - 40 * MINUTE;
    let transcript = vec![
        said(ChatItemKind::User, "Build the guide", before - MINUTE),
        said(ChatItemKind::Assistant, "Built.", before),
    ];
    let (shell, cx) = fixture(cx, "chat-prompt-time", transcript);
    cx.simulate_resize(size(px(900.), px(900.)));
    let send = |cx: &mut VisualTestContext, at_secs: u64| {
        shell.update(cx, |s, cx| {
            s.chat.now_override = Some(NOW);
            let key = local_key(SESSION);
            let epoch = s.chat.logs[&key].epoch;
            s.chat.pending_epochs.insert((key.clone(), at_secs), epoch);
            let sent = PendingChatPrompt {
                id: at_secs,
                origin_item: 2,
                submitted_payload: "Next one".into(),
                display_text: "Next one".into(),
                attachments: Vec::new(),
                status: PendingStatus::Submitted,
                submitted_at_ms: at_secs * 1_000,
            };
            s.chat.pending_prompts.insert(key, vec![sent]);
            cx.notify();
        });
        cx.run_until_parked();
    };
    send(cx, before + MINUTE);
    assert!(cx.debug_bounds("chat-pending-card").is_some());
    assert!(cx.debug_bounds("chat-time-divider").is_none(), "no pause");

    send(cx, NOW);
    let gap = |cx: &mut VisualTestContext, bubble: &'static str| {
        bounds(cx, bubble).top() - bounds(cx, "chat-time-divider-label").bottom()
    };
    let sent = gap(cx, "chat-pending-card");
    assert!(sent > px(0.));
    shell.update(cx, |s, cx| {
        s.apply_chat_poll(
            SESSION,
            snapshot(vec![said(ChatItemKind::User, "Next one", NOW)]),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-pending-card").is_none());
    assert_eq!(dividers(&shell, cx), [(2, NOW)]);
    let pane = shell.read_with(cx, |s, _| s.layout.focused().unwrap());
    let bubble = format!("chat-item-{}-2", pane.get());
    assert_eq!(gap(cx, Box::leak(bubble.into_boxed_str())), sent);
}

/// A bot's replies carry the numbers of the items they are about, and only a bot's do.
#[gpui::test]
fn replies_are_tagged_with_the_items_they_are_about(cx: &mut TestAppContext) {
    let (shell, _, cx) = work_chat(
        cx,
        "chat-item-tags",
        vec![
            said(ChatItemKind::User, "How is it going?", NOW - 3 * MINUTE),
            said(
                ChatItemKind::Assistant,
                "#79 is nearly done. PR #80 is open.",
                NOW - 2 * MINUTE,
            ),
        ],
        vec![working(79, "Payments guide"), working(80, "Refund flow")],
    );
    let card = bounds(cx, "chat-message-card");
    let tag = bounds(cx, "chat-item-tag-79");
    assert!(card.contains(&tag.center()));
    assert!(tag.bottom() <= bounds(cx, "chat-message-body").top());
    assert!(
        cx.debug_bounds("chat-item-tag-80").is_none(),
        "a pull request's number is not an item's"
    );
    click(cx, "chat-item-tag-79");
    assert_eq!(workroom(&shell, cx), (true, None));

    // An ordinary agent's chat has no items to name.
    close_panel(&shell, cx);
    shell.update(cx, |s, cx| {
        s.sidebar_bots.clear();
        s.chat.cached_bots.clear();
        s.chat.logs.clear();
        cx.notify();
    });
    poll_items(
        &shell,
        cx,
        SESSION,
        &[said(ChatItemKind::Assistant, "#79 is done", NOW)],
    );
    assert!(cx.debug_bounds("chat-message-card").is_some());
    assert!(cx.debug_bounds("chat-item-tags").is_none());
    assert!(cx.debug_bounds("chat-mission-strip").is_none());
}

/// What a bot asks is a card at the end of its chat. One press answers through krilld and the
/// card gives way to the work it started.
#[gpui::test]
fn a_decision_is_asked_in_the_chat_and_one_press_answers_it(cx: &mut TestAppContext) {
    let (shell, daemon, cx) = work_chat(
        cx,
        "chat-decision-card",
        vec![
            said(ChatItemKind::User, "Ship the guide", NOW - 9 * MINUTE),
            said(ChatItemKind::Assistant, "Checking first.", NOW - 8 * MINUTE),
        ],
        vec![asking(
            79,
            "Payments guide",
            "When should it go live?",
            &["Right away, for everyone", "Tomorrow morning", "Not yet"],
            0,
        )],
    );
    let card = bounds(cx, "chat-decision-card");
    let composer = bounds(cx, "desktop-chat-composer");
    assert!(bounds(cx, "chat-message-card").bottom() < card.top());
    assert!(card.bottom() <= composer.top());
    // Question, facts, then every answer at the card's full width.
    let question = bounds(cx, "chat-decision-question");
    let facts = bounds(cx, "chat-decision-facts");
    let options = [
        "chat-decision-option-0",
        "chat-decision-option-1",
        "chat-decision-option-2",
    ]
    .map(|id| bounds(cx, id));
    assert!(question.bottom() <= facts.top() && facts.bottom() <= options[0].top());
    for pair in options.windows(2) {
        assert!(pair[0].bottom() <= pair[1].top());
    }
    for option in options {
        assert_eq!(option.size.width, facts.size.width);
        assert!(card.contains(&option.origin) && option.right() < card.right());
    }
    assert!(cx.debug_bounds("chat-item-tag-79").is_some());
    assert!(cx.debug_bounds("chat-decision-more").is_none());

    // A refusal says why and gives the buttons back.
    daemon.refuses.store(true, Ordering::SeqCst);
    click(cx, "chat-decision-option-1");
    assert_eq!(daemon.answered(), [("item-79".into(), Some(1), None)]);
    assert!(cx.debug_bounds("chat-decision-error").is_some());
    assert_eq!(
        bounds(cx, "chat-decision-option-1"),
        options[1],
        "pressing the same place again presses the same answer"
    );

    // Taken, the card goes and the item is under way.
    daemon.refuses.store(false, Ordering::SeqCst);
    click(cx, "chat-decision-option-0");
    assert_eq!(
        daemon.answered().last(),
        Some(&("item-79".into(), Some(0), None))
    );
    assert_eq!(daemon.answered().len(), 2);
    assert!(cx.debug_bounds("chat-decision-card").is_none());
    assert!(cx.debug_bounds("chat-mission-needs-you").is_none());
    assert!(cx.debug_bounds("chat-mission-working").is_some());
    assert_eq!(
        shell.read_with(cx, |s, _| s.chat.decision_drafts.len()),
        0,
        "an answered question leaves nothing behind"
    );
}

/// Questions queue behind the one on screen, which keeps its place, and the second press of a
/// double click never reaches the next one.
#[gpui::test]
fn decisions_wait_their_turn_and_a_double_click_answers_one(cx: &mut TestAppContext) {
    let first = asking(79, "Payments guide", "Ship it?", &["Yes", "No"], 0);
    let (shell, daemon, cx) = work_chat(cx, "chat-decision-queue", Vec::new(), vec![first]);
    // It is asked in a chat that has said nothing yet, too.
    assert!(cx.debug_bounds("chat-decision-card").is_some());
    let shown = |cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, _| {
            s.chat_decision(&local_key(SESSION))
                .map(|(asked, more)| (asked.number, more))
        })
    };
    let mut newer = asking(80, "Refund flow", "Refund twice?", &["Yes", "No"], 1);
    for event in &mut newer.events {
        event.created_at_ms += 60_000;
    }
    daemon.items.lock().unwrap().push(newer);
    reread(&shell, cx);
    assert_eq!(shown(cx), Some((79, 1)), "a newer question waits behind");
    click(cx, "chat-decision-more");
    assert_eq!(workroom(&shell, cx), (false, Some(LiveStatus::NeedsYou)));
    close_panel(&shell, cx);

    let at = bounds(cx, "chat-decision-option-0").center();
    for click_count in [1, 2] {
        cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: gpui::MouseButton::Left,
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position: at,
            modifiers: Modifiers::default(),
            button: gpui::MouseButton::Left,
            click_count,
        });
        cx.run_until_parked();
    }
    assert_eq!(daemon.answered(), [("item-79".into(), Some(0), None)]);
    assert_eq!(shown(cx), Some((80, 0)));

    // An answer in the owner's own words is written on the item's page.
    click(cx, "chat-decision-reply");
    assert!(workroom(&shell, cx).0);
}

/// The first reading asks the newest question first.
#[test]
fn the_newest_question_is_asked_first() {
    let mut older = asking(79, "Payments guide", "Ship it?", &["Yes", "No"], 0);
    for event in &mut older.events {
        event.created_at_ms -= 60_000;
    }
    let newer = asking(80, "Refund flow", "Refund twice?", &["Yes", "No"], 1);
    let asked = |items: &[BotItem], before: &[_]| {
        let work = bot_work::BotWork::read(items, before, NOW * 1_000);
        let numbers: Vec<u64> = work.decisions.iter().map(|d| d.number).collect();
        (numbers, work.decisions)
    };
    let (first, shown) = asked(&[older.clone(), newer.clone()], &[]);
    assert_eq!(first, [80, 79]);
    // Once shown, neither moves for the other or for the order they are read in.
    assert_eq!(asked(&[newer, older.clone()], &shown).0, [80, 79]);
    assert_eq!(asked(&[older], &shown).0, [79]);
}

/// Several answers are picked first and sent together.
#[gpui::test]
fn a_choice_of_several_is_sent_together(cx: &mut TestAppContext) {
    let mut several = asking(79, "Payments guide", "Which ones?", &["A", "B", "C"], 0);
    several.events[1].decisions[0].multi = true;
    let (_, daemon, cx) = work_chat(cx, "chat-decision-multi", Vec::new(), vec![several]);
    let before = bounds(cx, "chat-decision-option-1");
    click(cx, "chat-decision-send");
    for option in [
        "chat-decision-option-2",
        "chat-decision-option-0",
        "chat-decision-option-1",
        "chat-decision-option-1",
    ] {
        click(cx, option);
    }
    assert!(
        daemon.answered().is_empty(),
        "nothing is sent while picking"
    );
    assert_eq!(bounds(cx, "chat-decision-option-1"), before);
    click(cx, "chat-decision-send");
    assert_eq!(
        daemon.answered(),
        [("item-79".into(), None, Some("A, C".into()))]
    );
}

/// The item a bot is on and the one it just finished are cards that open the item. Older work
/// stays a line, nothing on them spins, and a narrow pane gives them a second line.
#[gpui::test]
fn work_cards_say_how_an_item_stands_and_open_it(cx: &mut TestAppContext) {
    let day = 24 * 60 * MINUTE;
    let (shell, daemon, cx) = work_chat(
        cx,
        "chat-work-cards",
        vec![
            said(ChatItemKind::User, "Start", NOW - 30 * MINUTE),
            said(ChatItemKind::Assistant, "Started.", NOW - 29 * MINUTE),
        ],
        vec![
            item(70, "Old report", BotItemStatus::Done, NOW - 2 * day),
            item(78, "Toss research", BotItemStatus::Done, NOW - MINUTE),
            working(79, "Payments guide for every storefront team"),
        ],
    );
    let cards = |cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, _| {
            let log = &s.chat.logs[&local_key(SESSION)];
            log.item_notes
                .0
                .iter()
                .filter(|n| n.card)
                .map(|n| (n.number.unwrap(), n.status))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        cards(cx),
        [(79, BotItemStatus::Working), (78, BotItemStatus::Done)],
        "in the order they happened, without the old one"
    );
    let card = bounds(cx, "chat-work-card");
    let state = bounds(cx, "chat-work-card-state");
    assert!(card.contains(&state.center()));
    assert!(card.size.height <= px(40.), "one line: {card:?}");
    assert_eq!(active_spinners(cx), 0);
    click(cx, "chat-work-card");
    assert_eq!(workroom(&shell, cx), (true, None));
    // Pressing it again keeps the page open.
    click(cx, "chat-work-card");
    assert_eq!(workroom(&shell, cx), (true, None));
    close_panel(&shell, cx);

    cx.simulate_resize(size(px(400.), px(900.)));
    cx.run_until_parked();
    let (narrow, state) = (
        bounds(cx, "chat-work-card"),
        bounds(cx, "chat-work-card-state"),
    );
    assert!(narrow.size.height > card.size.height);
    assert!(narrow.right() <= px(400.) && state.right() <= narrow.right());

    // Waiting on something else, it is no longer being worked on.
    for item in daemon.items.lock().unwrap().iter_mut() {
        if item.number == 79 {
            item.status = BotItemStatus::Waiting;
        }
    }
    reread(&shell, cx);
    assert_eq!(cards(cx), [(78, BotItemStatus::Done)]);
}

/// The strip under the header counts live work, leads to exactly those items and leaves with the
/// last of them. No width, language or count pushes it over the header or out of the window.
#[gpui::test]
fn the_mission_strip_counts_live_work_and_fits_any_width(cx: &mut TestAppContext) {
    let live = |needs_you: u64, on: u64, waiting: u64| {
        let mut items: Vec<BotItem> = (0..needs_you)
            .map(|n| asking(100 + n, "Decide", "Ship it?", &["Yes", "No"], 0))
            .collect();
        items.extend((0..on).map(|n| working(200 + n, "Build")));
        items.extend(
            (0..waiting).map(|n| item(300 + n, "Wait", BotItemStatus::Waiting, NOW - MINUTE)),
        );
        items
    };
    let (shell, daemon, cx) = work_chat(
        cx,
        "chat-mission-strip",
        vec![said(ChatItemKind::Assistant, "Ready.", NOW - 9 * MINUTE)],
        vec![item(1, "Finished", BotItemStatus::Done, NOW - MINUTE)],
    );
    let feed = bounds(cx, "desktop-chat-feed").top();
    assert!(cx.debug_bounds("chat-mission-strip").is_none());
    assert_eq!(feed, bounds(cx, "chat-top-header").bottom());

    let before = i18n::language();
    for (lang, counts, width) in [Language::Ko, Language::En]
        .into_iter()
        .flat_map(|lang| [(1, 3, 2), (48, 120, 99)].map(|counts| (lang, counts)))
        .flat_map(|(lang, counts)| [900., 560., 400., 320.].map(|w| (lang, counts, w)))
    {
        cx.update(|_, cx| i18n::set_language(lang, cx));
        *daemon.items.lock().unwrap() = live(counts.0, counts.1, counts.2);
        cx.simulate_resize(size(px(width), px(900.)));
        reread(&shell, cx);
        let case = format!("{lang:?} {counts:?} at {width}px");
        let header = bounds(cx, "chat-top-header");
        let strip = bounds(cx, "chat-mission-strip");
        assert_eq!(strip.top(), header.bottom(), "{case}");
        assert_eq!(strip.size.height, px(28.), "{case}");
        assert_eq!(
            bounds(cx, "desktop-chat-feed").top(),
            strip.bottom(),
            "{case}"
        );
        let row = [
            "chat-mission-needs-you",
            "chat-mission-working",
            "chat-mission-waiting",
            "chat-mission-open",
        ]
        .map(|id| bounds(cx, id));
        for pair in row.windows(2) {
            assert!(pair[0].right() <= pair[1].left(), "{case}: {row:?}");
        }
        for part in row {
            assert!(strip.contains(&part.origin), "{case}: {part:?}");
            assert!(part.right() <= strip.right() && part.bottom() <= strip.bottom());
            assert!(part.size.width > px(16.), "{case}: {part:?}");
        }
        assert!(strip.right() <= px(width), "{case}");
    }
    cx.update(|_, cx| i18n::set_language(before, cx));

    cx.simulate_resize(size(px(1200.), px(900.)));
    *daemon.items.lock().unwrap() = live(1, 3, 2);
    reread(&shell, cx);
    for (chip, status) in [
        ("chat-mission-needs-you", Some(LiveStatus::NeedsYou)),
        ("chat-mission-working", Some(LiveStatus::Working)),
        ("chat-mission-waiting", Some(LiveStatus::Waiting)),
        ("chat-mission-waiting", Some(LiveStatus::Waiting)),
        ("chat-mission-open", None),
    ] {
        click(cx, chip);
        assert_eq!(workroom(&shell, cx), (false, status), "{chip}");
        shell.read_with(cx, |s, cx| {
            let view = s.bot_ui.panel.view.as_ref().unwrap().read(cx);
            let counts = view.home_filter().unwrap().counts;
            assert_eq!(LiveStatus::ALL.map(|s| counts.get(s)), [1, 3, 2]);
        });
    }

    // One state alone has one chip, and nothing live has no strip.
    *daemon.items.lock().unwrap() = live(0, 1, 0);
    reread(&shell, cx);
    assert!(cx.debug_bounds("chat-mission-working").is_some());
    assert!(cx.debug_bounds("chat-mission-needs-you").is_none());
    assert!(cx.debug_bounds("chat-mission-waiting").is_none());
    daemon.items.lock().unwrap().clear();
    reread(&shell, cx);
    assert!(cx.debug_bounds("chat-mission-strip").is_none());
}

/// Files and pull requests a bot hands over are cards apart from its words, and one press opens
/// them.
#[gpui::test]
fn what_a_bot_hands_over_is_a_card_of_its_own(cx: &mut TestAppContext) {
    let dir = crate::shell::tests::state_path("chat-artifact-files");
    std::fs::create_dir_all(&dir).unwrap();
    let guide = dir.join("toss guide.pdf");
    std::fs::write(&guide, vec![b'x'; 2_048]).unwrap();
    let words = format!(
        "Wrote the [payments guide](<{}>), see [the code](src/pay.rs). \
         Published at https://share.krill.page/a/guide",
        guide.display()
    );
    let mut linked = working(79, "Payments guide");
    let link = event(
        &linked,
        BotItemEventKind::Linked,
        "pr:https://github.com/acme/shop/pull/485",
        NOW - MINUTE,
    );
    linked.events.push(link);
    linked.links = vec![BotItemLink::Pr(
        "https://github.com/acme/shop/pull/485".into(),
    )];
    let (shell, _, cx) = work_chat(
        cx,
        "chat-artifact-cards",
        vec![
            said(ChatItemKind::User, "Write it", NOW - 9 * MINUTE),
            said(ChatItemKind::Assistant, &words, NOW - 8 * MINUTE),
        ],
        vec![linked],
    );
    let marks = shell.update(cx, |s, _| {
        let log = s.chat.logs.get_mut(&local_key(SESSION)).unwrap();
        log.display_feed().marks(1).cloned().unwrap()
    });
    assert_eq!(marks.artifacts.len(), 2, "source code stays a link");

    // Side by side under the words, as wide as them, and stacked where that is too narrow.
    let message = bounds(cx, "chat-message-card");
    let group = bounds(cx, "chat-artifacts");
    assert!(message.bottom() < group.top(), "apart from the words");
    assert_eq!(
        (group.left(), group.right()),
        (message.left(), message.right())
    );
    assert!(
        group.size.height >= px(48.),
        "one full card tall: {group:?}"
    );
    cx.simulate_resize(size(px(400.), px(900.)));
    cx.run_until_parked();
    assert!(bounds(cx, "chat-artifacts").size.height >= group.size.height * 2.);
    cx.simulate_resize(size(px(900.), px(900.)));
    cx.run_until_parked();
    assert_eq!(bounds(cx, "chat-artifacts"), group);
    cx.simulate_click(
        group.origin + gpui::point(px(60.), px(20.)),
        Modifiers::default(),
    );
    cx.run_until_parked();
    shell.read_with(cx, |s, _| {
        assert_eq!(s.chat.opened_system_paths, std::slice::from_ref(&guide));
    });

    // The item's pull request is a card where it was attached, and names its item.
    let card = bounds(cx, "chat-artifact-card");
    assert!(card.top() > group.bottom());
    let tag = bounds(cx, "chat-item-tag-79");
    let open = bounds(cx, "chat-artifact-open");
    assert!(card.contains(&tag.center()) && open.right() <= tag.left());
    click(cx, "chat-item-tag-79");
    assert_eq!(workroom(&shell, cx), (true, None));
    std::fs::remove_dir_all(&dir).unwrap();
}
