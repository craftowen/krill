//! Inline interactive bot action cards and collapsible Active Jobs Strip above the chat composer.
//!
//! Brings `BotItemDecision` (`ask_owner`), worker completion confirmations (`NeedsYou`), and open
//! deliverables (`Working` / `Waiting` / `Planned`) directly into the single chat screen so the
//! owner can approve, mark done, request follow-up changes, or snooze in one click without
//! switching panels.

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::ui;
use krill_proto::bots::{
    BotId, BotItem, BotItemActor, BotItemDecision, BotItemEventKind, BotItemStatus, BotRpcRequest,
    BotRpcResponse, FieldPatch, UpdateBotItemParams,
};
use krill_proto::control::AgentState;

use super::{BotKey, ChatKey, worker_dock};
use crate::shell::{PaneId, Shell};

const FOUR_HOURS_MS: u64 = 4 * 60 * 60 * 1000;

/// Active unanswered structured decision on a `NeedsYou` bot item, if any.
pub(super) struct ActiveItemDecision<'a> {
    pub event_id: u64,
    pub index: usize,
    pub decision: &'a BotItemDecision,
    pub context_text: Option<&'a str>,
}

/// Finds the first unanswered `BotItemDecision` from the latest decision-bearing event on `item`.
pub(super) fn active_decision_for_item(item: &BotItem) -> Option<ActiveItemDecision<'_>> {
    let (ev_pos, ask_ev) = item
        .events
        .iter()
        .enumerate()
        .rev()
        .find(|(_, ev)| !ev.decisions.is_empty())?;
    let mut answered_questions: Vec<&str> = Vec::new();
    for later in item.events.get(ev_pos + 1..).unwrap_or(&[]) {
        if matches!(later.actor, BotItemActor::Owner { .. })
            && later.kind == BotItemEventKind::Commented
        {
            for line in later.text.lines() {
                if let Some((q, _)) = line.split_once(" → ") {
                    answered_questions.push(q.trim());
                } else if let Some((q, _)) = line.split_once(" -> ") {
                    answered_questions.push(q.trim());
                }
            }
        }
    }
    let (index, decision) = ask_ev.decisions.iter().enumerate().find(|(_, d)| {
        let q = d.question.trim();
        !answered_questions.contains(&q)
    })?;
    let context_text = {
        let trimmed = ask_ev.text.trim();
        (!trimmed.is_empty()
            && !trimmed.starts_with("status ->")
            && trimmed != decision.question.trim())
        .then_some(trimmed)
    };
    Some(ActiveItemDecision {
        event_id: ask_ev.id,
        index,
        decision,
        context_text,
    })
}

/// Strips legacy machine prefixes like `Worker 'name' finished: ` so human summaries stay readable.
fn strip_legacy_worker_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("Worker '")
        && let Some((_, after_name)) = rest.split_once("' ")
    {
        for tag in ["finished:", "failed:"] {
            if let Some(body) = after_name.strip_prefix(tag) {
                let body = body.trim();
                if !body.is_empty() {
                    return body;
                }
            }
        }
    }
    trimmed
}

/// Extracts a concise latest summary line for a completion-confirmation card.
pub(super) fn latest_item_summary(item: &BotItem) -> Option<String> {
    for ev in item.events.iter().rev() {
        let t = ev.text.trim();
        if t.is_empty() || t.starts_with("status ->") || t.starts_with("status:") {
            continue;
        }
        return Some(truncate_single_line(strip_legacy_worker_prefix(t), 360));
    }
    item.description
        .as_deref()
        .or(item.done_means.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_single_line(strip_legacy_worker_prefix(s), 360))
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
            continue;
        }
        prev_ws = false;
        if out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn is_item_open(item: &BotItem, now_ms: u64) -> bool {
    matches!(
        item.status,
        BotItemStatus::NeedsYou
            | BotItemStatus::Working
            | BotItemStatus::Waiting
            | BotItemStatus::Planned
    ) && item.snoozed_until_ms.is_none_or(|until| until <= now_ms)
}

fn status_sort_rank(status: BotItemStatus) -> u8 {
    match status {
        BotItemStatus::NeedsYou => 0,
        BotItemStatus::Working => 1,
        BotItemStatus::Waiting => 2,
        BotItemStatus::Planned => 3,
        BotItemStatus::Done | BotItemStatus::Canceled => 4,
    }
}

fn status_short_label(status: BotItemStatus) -> &'static str {
    match status {
        BotItemStatus::NeedsYou => ctext::BOT_CARD_STATUS_NEEDS_YOU.get(),
        BotItemStatus::Working => ctext::BOT_CARD_STATUS_WORKING.get(),
        BotItemStatus::Waiting => ctext::BOT_CARD_STATUS_WAITING.get(),
        BotItemStatus::Planned => ctext::BOT_CARD_STATUS_PLANNED.get(),
        BotItemStatus::Done | BotItemStatus::Canceled => ctext::WORKER_STATE_DONE.get(),
    }
}

impl Shell {
    fn open_items_for_bot_chat(&self, bot_key: &BotKey) -> Vec<BotItem> {
        let now = self.chat_now_epoch_ms();
        let mut items: Vec<BotItem> = self
            .chat
            .bot_items
            .get(bot_key)
            .into_iter()
            .flatten()
            .filter(|item| item.owner_bot_id == bot_key.1 && is_item_open(item, now))
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            status_sort_rank(a.status)
                .cmp(&status_sort_rank(b.status))
                .then_with(|| b.last_activity_at_ms.cmp(&a.last_activity_at_ms))
                .then_with(|| b.number.cmp(&a.number))
        });
        items
    }

    fn apply_updated_bot_item_locally(&mut self, bot_key: &BotKey, updated: BotItem) {
        let now = self.chat_now_epoch_ms();
        let entry = self.chat.bot_items.entry(bot_key.clone()).or_default();
        if let Some(slot) = entry.iter_mut().find(|item| item.uid == updated.uid) {
            *slot = updated;
        } else {
            entry.push(updated);
        }
        let work = worker_dock::HomeWork::from_statuses(
            entry
                .iter()
                .filter(|item| {
                    item.owner_bot_id == bot_key.1
                        && item.snoozed_until_ms.is_none_or(|until| until <= now)
                })
                .map(|item| item.status),
        );
        self.chat.home_work.insert(bot_key.clone(), work);
    }

    fn run_bot_item_mutation(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        item_uid: String,
        request: BotRpcRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        if !self
            .chat
            .bot_item_actions_in_flight
            .insert(item_uid.clone())
        {
            return;
        }
        let host = key.0.clone();
        let bot_key: BotKey = (host.clone(), bot_id);
        let done_uid = item_uid;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &request) })
                .await;
            this.update(cx, |this, cx| {
                this.chat.bot_item_actions_in_flight.remove(&done_uid);
                match res {
                    Ok(BotRpcResponse::Item(updated)) => {
                        this.apply_updated_bot_item_locally(&bot_key, *updated);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                this.chat.bot_notes.remove(&bot_key);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn answer_chat_bot_item_option(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        item_uid: String,
        decision_id: Option<String>,
        choice: (u32, String),
        cx: &mut Context<Self>,
    ) {
        let (option_index, answer_text) = choice;
        let request = BotRpcRequest::AnswerBotItemWithOptions {
            item_id: item_uid.clone(),
            answer_text: Some(answer_text),
            option_index: Some(option_index),
            decision_id,
            request_id: None,
            skip_remaining: false,
        };
        self.run_bot_item_mutation(key, bot_id, item_uid, request, cx);
    }

    pub(super) fn complete_chat_bot_item(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        item_uid: String,
        cx: &mut Context<Self>,
    ) {
        let request = BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
            item_id: item_uid.clone(),
            title: None,
            description: None,
            done_means: None,
            status: Some(BotItemStatus::Done),
            comment: None,
            decisions: Vec::new(),
            close_note: None,
            snoozed_until_ms: FieldPatch::Clear,
            waiting_reason: None,
        }));
        self.run_bot_item_mutation(key, bot_id, item_uid, request, cx);
    }

    pub(super) fn snooze_chat_bot_item(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        item_uid: String,
        cx: &mut Context<Self>,
    ) {
        let until = self.chat_now_epoch_ms().saturating_add(FOUR_HOURS_MS);
        let request = BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
            item_id: item_uid.clone(),
            title: None,
            description: None,
            done_means: None,
            status: None,
            comment: None,
            decisions: Vec::new(),
            close_note: None,
            snoozed_until_ms: FieldPatch::Set(until),
            waiting_reason: None,
        }));
        self.run_bot_item_mutation(key, bot_id, item_uid, request, cx);
    }

    pub(super) fn prefill_chat_composer_for_item(
        &mut self,
        key: &ChatKey,
        number: u64,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prefix = format!("[#{number} {}] ", truncate_single_line(title, 48));
        self.apply_suggestion_chip(key, &prefix, window, cx);
    }

    /// Renders an inline interactive action card above the composer when the bot's personal Home
    /// chat has one or more unsnoozed `NeedsYou` items (structured decision choices OR completion
    /// confirmation with one-tap Done / Request changes / Snooze).
    pub(super) fn render_bot_inline_action_card(
        &self,
        pane: PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot = self.chat_bot(key)?;
        if !super::super::bot_section::is_bot_home_session_record(bot, key.1) {
            return None;
        }
        let bot_id = bot.id.clone();
        let bot_key: BotKey = (key.0.clone(), bot_id.clone());
        let needs_items: Vec<BotItem> = self
            .open_items_for_bot_chat(&bot_key)
            .into_iter()
            .filter(|item| item.status == BotItemStatus::NeedsYou)
            .collect();
        if needs_items.is_empty() {
            return None;
        }

        let total = needs_items.len();
        let raw_idx = self.chat.inline_action_index.get(key).copied().unwrap_or(0);
        let current_idx = raw_idx % total;
        let item = needs_items.get(current_idx)?;
        let busy = self.chat.bot_item_actions_in_flight.contains(&item.uid);
        let palette = ui::palette(cx);
        let decision = active_decision_for_item(item);
        let is_decision = decision.is_some();
        let pid = pane.get();

        let header = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::status::status_glyph(
                        AgentState::Waiting,
                        false,
                        ui::status::Size::Sm,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .py_0p5()
                            .rounded(ui::RADIUS_XS)
                            .bg(palette.agent_question.opacity(0.14))
                            .text_size(ui::TEXT_2XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.agent_question)
                            .child(if is_decision {
                                ctext::BOT_CARD_DECISION_BADGE.get()
                            } else {
                                ctext::BOT_CARD_COMPLETION_BADGE.get()
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.foreground)
                            .child(format!("#{} {}", item.number, item.title)),
                    ),
            )
            .when(total > 1, |row| {
                let prev_key = key.clone();
                let next_key = key.clone();
                let step_text = ctext::QUESTION_STEP_OF.format(&[
                    ("cur", &(current_idx + 1).to_string()),
                    ("total", &total.to_string()),
                ]);
                row.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(("bot-inline-prev", pid))
                                .debug_selector(|| "bot-inline-prev".into())
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::ChevronLeft))
                                .tooltip(ctext::BOT_CARD_PREV_ITEM.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let next = if current_idx == 0 {
                                        total.saturating_sub(1)
                                    } else {
                                        current_idx - 1
                                    };
                                    this.chat.inline_action_index.insert(prev_key.clone(), next);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_size(ui::TEXT_XS)
                                .text_color(palette.muted_foreground)
                                .child(step_text),
                        )
                        .child(
                            Button::new(("bot-inline-next", pid))
                                .debug_selector(|| "bot-inline-next".into())
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::ChevronRight))
                                .tooltip(ctext::BOT_CARD_NEXT_ITEM.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let next = (current_idx + 1) % total;
                                    this.chat.inline_action_index.insert(next_key.clone(), next);
                                    cx.notify();
                                })),
                        ),
                )
            });

        let body = if let Some(active) = decision {
            let decision_id = format!("{}:{}", active.event_id, active.index);
            let mut option_buttons: Vec<AnyElement> = Vec::new();
            for (opt_idx, opt_label) in active.decision.options.iter().enumerate() {
                let is_rec = active.decision.recommended == Some(opt_idx);
                let display = if is_rec {
                    format!("{opt_label} ({})", ctext::BOT_CARD_RECOMMENDED.get())
                } else {
                    opt_label.clone()
                };
                let click_key = key.clone();
                let click_bot = bot_id.clone();
                let click_uid = item.uid.clone();
                let click_did = decision_id.clone();
                let click_text = opt_label.clone();
                let opt_u32 = u32::try_from(opt_idx).unwrap_or(u32::MAX);
                let btn = Button::new(SharedString::from(format!(
                    "bot-inline-opt-{pid}-{}-{opt_idx}",
                    item.number
                )))
                .debug_selector(move || {
                    if is_rec {
                        "bot-inline-opt-rec".into()
                    } else {
                        "bot-inline-opt".into()
                    }
                })
                .small()
                .disabled(busy)
                .label(display)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_chat_bot_item_option(
                        &click_key,
                        click_bot.clone(),
                        click_uid.clone(),
                        Some(click_did.clone()),
                        (opt_u32, click_text.clone()),
                        cx,
                    );
                }));
                let btn = if is_rec { btn.primary() } else { btn.outline() };
                option_buttons.push(btn.into_any_element());
            }

            let reply_key = key.clone();
            let reply_num = item.number;
            let reply_title = item.title.clone();
            let done_key = key.clone();
            let done_bot = bot_id.clone();
            let done_uid = item.uid.clone();

            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child(active.decision.question.clone()),
                )
                .children(active.context_text.map(|ctx_line| {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.muted_foreground)
                        .child(truncate_single_line(ctx_line, 200))
                }))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .children(option_buttons)
                        .child(
                            Button::new(("bot-inline-reply", pid))
                                .debug_selector(|| "bot-inline-reply".into())
                                .ghost()
                                .small()
                                .disabled(busy)
                                .icon(Icon::new(IconName::CornerDownRight))
                                .label(ctext::BOT_CARD_REPLY_IN_CHAT.get())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.prefill_chat_composer_for_item(
                                        &reply_key,
                                        reply_num,
                                        &reply_title,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("bot-inline-mark-done-from-dec", pid))
                                .debug_selector(|| "bot-inline-mark-done".into())
                                .ghost()
                                .small()
                                .disabled(busy)
                                .icon(Icon::new(IconName::Check))
                                .label(ctext::BOT_CARD_MARK_DONE.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.complete_chat_bot_item(
                                        &done_key,
                                        done_bot.clone(),
                                        done_uid.clone(),
                                        cx,
                                    );
                                })),
                        ),
                )
        } else {
            let summary = latest_item_summary(item);
            let done_key = key.clone();
            let done_bot = bot_id.clone();
            let done_uid = item.uid.clone();
            let changes_key = key.clone();
            let changes_num = item.number;
            let changes_title = item.title.clone();
            let snooze_key = key.clone();
            let snooze_bot = bot_id;
            let snooze_uid = item.uid.clone();

            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .children(summary.map(|line| {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.muted_foreground)
                        .child(line)
                }))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new(("bot-inline-mark-done", pid))
                                .debug_selector(|| "bot-inline-mark-done".into())
                                .primary()
                                .small()
                                .disabled(busy)
                                .icon(Icon::new(IconName::Check))
                                .label(ctext::BOT_CARD_MARK_DONE.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.complete_chat_bot_item(
                                        &done_key,
                                        done_bot.clone(),
                                        done_uid.clone(),
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("bot-inline-request-changes", pid))
                                .debug_selector(|| "bot-inline-request-changes".into())
                                .outline()
                                .small()
                                .disabled(busy)
                                .icon(Icon::new(IconName::CornerDownRight))
                                .label(ctext::BOT_CARD_REQUEST_CHANGES.get())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.prefill_chat_composer_for_item(
                                        &changes_key,
                                        changes_num,
                                        &changes_title,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("bot-inline-snooze", pid))
                                .debug_selector(|| "bot-inline-snooze".into())
                                .ghost()
                                .small()
                                .disabled(busy)
                                .icon(Icon::new(IconName::Clock))
                                .label(ctext::BOT_CARD_SNOOZE_4H.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.snooze_chat_bot_item(
                                        &snooze_key,
                                        snooze_bot.clone(),
                                        snooze_uid.clone(),
                                        cx,
                                    );
                                })),
                        ),
                )
        };

        Some(
            div()
                .id(SharedString::from(format!("bot-inline-action-card-{pid}")))
                .debug_selector(|| "bot-inline-action-card".into())
                .w_full()
                .min_w_0()
                .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                .mb_2()
                .rounded(ui::RADIUS_XL)
                .border_1()
                .border_color(palette.agent_question.opacity(0.45))
                .bg(palette.chat_composer_surface())
                .px_3()
                .py_2p5()
                .flex()
                .flex_col()
                .gap_2()
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }

    /// Renders the collapsible Active Jobs Strip above the composer for a bot's personal Home
    /// chat. Preserves the `bot-home-work` items-panel button while surfacing live open item
    /// chips and a one-click expandable drawer to mark any active item Done or send a follow-up.
    pub(super) fn render_active_jobs_strip(
        &self,
        pane: PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot = self.chat_bot(key)?;
        if !super::super::bot_section::is_bot_home_session_record(bot, key.1) {
            return None;
        }
        let bot_id = bot.id.clone();
        let bot_key: BotKey = (key.0.clone(), bot_id.clone());
        let open_items = self.open_items_for_bot_chat(&bot_key);
        let work_label = self
            .chat
            .home_work
            .get(&bot_key)
            .map(|work| work.label())
            .filter(|l| !l.is_empty());

        let label = match work_label {
            Some(l) => l,
            None if !open_items.is_empty() => {
                worker_dock::HomeWork::from_statuses(open_items.iter().map(|item| item.status))
                    .label()
            }
            None => return None,
        };
        if label.is_empty() {
            return None;
        }

        let palette = ui::palette(cx);
        let pid = pane.get();
        let expanded = self.chat.active_jobs_expanded.contains(key);
        let toggle_key = key.clone();

        let pills: Vec<AnyElement> = open_items
            .iter()
            .take(3)
            .map(|item| {
                let item_num = item.number;
                let item_title = item.title.clone();
                let click_key = key.clone();
                let pill_text = format!("#{item_num} {}", truncate_single_line(&item_title, 20));
                let glyph: Option<AnyElement> = match item.status {
                    BotItemStatus::NeedsYou => Some(
                        ui::status::status_glyph(
                            AgentState::Waiting,
                            false,
                            ui::status::Size::Sm,
                            cx,
                        )
                        .into_any_element(),
                    ),
                    BotItemStatus::Working => Some(
                        ui::status::status_glyph(
                            AgentState::Working,
                            false,
                            ui::status::Size::Sm,
                            cx,
                        )
                        .into_any_element(),
                    ),
                    BotItemStatus::Waiting => Some(
                        Icon::new(IconName::Clock)
                            .with_size(ui::ICON_XS)
                            .text_color(palette.muted_foreground)
                            .into_any_element(),
                    ),
                    _ => None,
                };
                div()
                    .id(SharedString::from(format!(
                        "bot-active-job-pill-{pid}-{item_num}"
                    )))
                    .debug_selector(|| "bot-active-job-pill".into())
                    .cursor_pointer()
                    .flex_none()
                    .max_w(px(176.))
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .border_1()
                    .border_color(if item.status == BotItemStatus::NeedsYou {
                        palette.agent_question.opacity(0.45)
                    } else {
                        palette.border
                    })
                    .bg(palette.card)
                    .hover(|s| s.bg(palette.accent))
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(glyph)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_XS)
                            .text_color(palette.foreground)
                            .child(pill_text),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.prefill_chat_composer_for_item(
                            &click_key,
                            item_num,
                            &item_title,
                            window,
                            cx,
                        );
                    }))
                    .into_any_element()
            })
            .collect();

        let header_row = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .overflow_hidden()
                    .child(
                        Button::new(("bot-home-work", pid))
                            .debug_selector(|| "bot-home-work".into())
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::ListChecks))
                            .label(label)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.show_chat_items(pane, cx)),
                            ),
                    )
                    .children(pills),
            )
            .when(!open_items.is_empty(), |row| {
                row.child(
                    Button::new(("bot-active-jobs-toggle", pid))
                        .debug_selector(|| "bot-active-jobs-toggle".into())
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        }))
                        .tooltip(if expanded {
                            ctext::BOT_CARD_COLLAPSE_JOBS.get()
                        } else {
                            ctext::BOT_CARD_EXPAND_JOBS.get()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.chat.active_jobs_expanded.remove(&toggle_key) {
                                this.chat.active_jobs_expanded.insert(toggle_key.clone());
                            }
                            cx.notify();
                        })),
                )
            });

        let drawer = (expanded && !open_items.is_empty()).then(|| {
            let rows: Vec<AnyElement> = open_items
                .iter()
                .take(8)
                .map(|item| {
                    let busy = self.chat.bot_item_actions_in_flight.contains(&item.uid);
                    let done_key = key.clone();
                    let done_bot = bot_id.clone();
                    let done_uid = item.uid.clone();
                    let fu_key = key.clone();
                    let fu_num = item.number;
                    let fu_title = item.title.clone();
                    let status_sub = item
                        .waiting_reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map_or_else(
                            || status_short_label(item.status).to_owned(),
                            |r| format!("{} · {}", status_short_label(item.status), r),
                        );
                    let glyph: AnyElement = match item.status {
                        BotItemStatus::NeedsYou => ui::status::status_glyph(
                            AgentState::Waiting,
                            false,
                            ui::status::Size::Sm,
                            cx,
                        )
                        .into_any_element(),
                        BotItemStatus::Working => ui::status::status_glyph(
                            AgentState::Working,
                            false,
                            ui::status::Size::Sm,
                            cx,
                        )
                        .into_any_element(),
                        BotItemStatus::Waiting => Icon::new(IconName::Clock)
                            .with_size(ui::ICON_XS)
                            .text_color(palette.muted_foreground)
                            .into_any_element(),
                        _ => Icon::new(IconName::ListChecks)
                            .with_size(ui::ICON_XS)
                            .text_color(palette.muted_foreground)
                            .into_any_element(),
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .px_2p5()
                        .py_1p5()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(glyph)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui::TEXT_SM)
                                                .text_color(palette.foreground)
                                                .child(format!("#{} {}", item.number, item.title)),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui::TEXT_2XS)
                                                .text_color(palette.muted_foreground)
                                                .child(status_sub),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "bot-active-job-followup-{pid}-{}",
                                        item.number
                                    )))
                                    .debug_selector(|| "bot-active-job-followup".into())
                                    .ghost()
                                    .xsmall()
                                    .disabled(busy)
                                    .label(ctext::BOT_CARD_FOLLOW_UP_SHORT.get())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.prefill_chat_composer_for_item(
                                            &fu_key, fu_num, &fu_title, window, cx,
                                        );
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "bot-active-job-done-{pid}-{}",
                                        item.number
                                    )))
                                    .debug_selector(|| "bot-active-job-done".into())
                                    .outline()
                                    .xsmall()
                                    .disabled(busy)
                                    .icon(Icon::new(IconName::Check))
                                    .label(ctext::BOT_CARD_DONE_SHORT.get())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.complete_chat_bot_item(
                                            &done_key,
                                            done_bot.clone(),
                                            done_uid.clone(),
                                            cx,
                                        );
                                    })),
                                ),
                        )
                        .into_any_element()
                })
                .collect();

            div()
                .id(SharedString::from(format!("bot-active-jobs-drawer-{pid}")))
                .debug_selector(|| "bot-active-jobs-drawer".into())
                .w_full()
                .min_w_0()
                .mt_1()
                .rounded(ui::RADIUS_MD)
                .border_1()
                .border_color(palette.border)
                .bg(palette.card)
                .flex()
                .flex_col()
                .children(rows)
        });

        Some(
            div()
                .w_full()
                .min_w_0()
                .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                .mb_1()
                .flex()
                .flex_col()
                .child(header_row)
                .children(drawer)
                .into_any_element(),
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::{Arc, Mutex};

    use gpui::TestAppContext;
    use krill_app_core::hosts::HostId;
    use krill_proto::SessionId;
    use krill_proto::bots::{
        BotConfig, BotId, BotItem, BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind,
        BotItemStatus, BotRpcRequest, BotRpcResponse, BotSessionKind, BotSessionSummary,
    };

    use crate::shell::tests::{open, state_path};

    fn make_item(
        bot_id: &BotId,
        number: u64,
        title: &str,
        status: BotItemStatus,
        decisions: Vec<BotItemDecision>,
        summary: &str,
    ) -> BotItem {
        BotItem {
            uid: format!("item-{number}"),
            number,
            owner_bot_id: bot_id.clone(),
            title: title.to_owned(),
            description: None,
            done_means: None,
            status,
            close_note: None,
            links: Vec::new(),
            events: vec![BotItemEvent {
                id: 100 + number,
                item_uid: format!("item-{number}"),
                kind: BotItemEventKind::Commented,
                actor: BotItemActor::Bot {
                    bot_id: bot_id.clone(),
                    session_id: Some(SessionId(881)),
                },
                text: summary.to_owned(),
                decisions,
                created_at_ms: 1_700_000_000_000 + number,
            }],
            snoozed_until_ms: None,
            version: 1,
            last_activity_at_ms: 1_700_000_000_000 + number,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000 + number,
            closed_at_ms: None,
            waiting_reason: None,
            waiting_since_ms: None,
        }
    }

    #[gpui::test]
    fn inline_decision_and_completion_cards_and_active_jobs_strip_dispatch_rpcs(
        cx: &mut TestAppContext,
    ) {
        let home_sid = SessionId(881);
        let bot_id = BotId::new("coord-ui-bot").unwrap();
        let cfg = BotConfig::new(bot_id.clone(), "Coord", "claude", 1_700_000_000_000).unwrap();
        let sessions = vec![BotSessionSummary {
            session_id: home_sid,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 1,
            live: true,
            working: false,
            label: String::new(),
            created_at_ms: 1_700_000_000_010,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
        }];
        let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
            .bots
            .remove(0);
        row.sessions = sessions;

        let sent: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_sink = Arc::clone(&sent);
        let bot_id_for_rpc = bot_id.clone();

        let (shell, cx) = open(cx, state_path("bot-inline-action-cards"));
        let pane = shell.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            s.panel_collapsed = true;
            s.sidebar_bots = vec![row];
            let mock_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
                let inner = match req {
                    BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                    other => other,
                };
                sent_sink.lock().unwrap().push(inner.clone());
                match inner {
                    BotRpcRequest::AnswerBotItemWithOptions { item_id, .. } => {
                        let mut item = make_item(
                            &bot_id_for_rpc,
                            1,
                            "Deploy decision",
                            BotItemStatus::Working,
                            Vec::new(),
                            "Answered",
                        );
                        item.uid = item_id.clone();
                        Ok(BotRpcResponse::Item(Box::new(item)))
                    }
                    BotRpcRequest::UpdateItem(params) => {
                        let mut item = make_item(
                            &bot_id_for_rpc,
                            2,
                            "Fix scroll",
                            params.status.unwrap_or(BotItemStatus::Done),
                            Vec::new(),
                            "Updated",
                        );
                        item.uid = params.item_id.clone();
                        Ok(BotRpcResponse::Item(Box::new(item)))
                    }
                    _ => Ok(BotRpcResponse::Ok),
                }
            });
            s.bot_rpc_override = Some(mock_rpc);
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, home_sid);
            s.layout.set_chat_view(pane, true);

            let decision_item = make_item(
                &bot_id,
                1,
                "Deploy decision",
                BotItemStatus::NeedsYou,
                vec![BotItemDecision {
                    question: "Ship v0.5.9 now?".to_owned(),
                    options: vec!["Ship now".to_owned(), "Hold".to_owned()],
                    recommended: Some(0),
                    multi: false,
                }],
                "CI is green",
            );
            let working_item = make_item(
                &bot_id,
                2,
                "Fix scroll",
                BotItemStatus::Working,
                Vec::new(),
                "Worker running",
            );
            s.chat.bot_items.insert(
                (HostId::Local, bot_id.clone()),
                vec![decision_item, working_item],
            );
            cx.notify();
            pane
        });
        cx.run_until_parked();

        // 1) Inline decision card renders recommended button and dispatches AnswerBotItemWithOptions.
        assert!(cx.debug_bounds("bot-inline-action-card").is_some());
        let rec_btn = cx
            .debug_bounds("bot-inline-opt-rec")
            .expect("recommended decision option button");
        cx.simulate_click(rec_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            sent.lock()
                .unwrap()
                .iter()
                .any(|r| matches!(r, BotRpcRequest::AnswerBotItemWithOptions { item_id, option_index: Some(0), .. } if item_id == "item-1"))
        );

        // 2) Active jobs strip expands and lets the owner mark a Working item Done in one click.
        let toggle = cx
            .debug_bounds("bot-active-jobs-toggle")
            .expect("active jobs expand button");
        cx.simulate_click(toggle.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("bot-active-jobs-drawer").is_some());

        let done_btn = cx
            .debug_bounds("bot-active-job-done")
            .expect("active job 1-click Done button");
        cx.simulate_click(done_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(sent.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::UpdateItem(p) if p.status == Some(BotItemStatus::Done)
        )));

        // 3) Completion confirmation card renders for plain NeedsYou (no decisions) and prefills composer on Request changes.
        shell.update(cx, |s, cx| {
            let confirm_item = make_item(
                &bot_id,
                3,
                "Audit cache",
                BotItemStatus::NeedsYou,
                Vec::new(),
                "Worker 'audit-cache' finished: All checks green",
            );
            s.chat
                .bot_items
                .insert((HostId::Local, bot_id.clone()), vec![confirm_item]);
            cx.notify();
        });
        cx.run_until_parked();

        let changes_btn = cx
            .debug_bounds("bot-inline-request-changes")
            .expect("request changes button on completion card");
        cx.simulate_click(changes_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        shell.read_with(cx, |s, cx| {
            let key = (HostId::Local, home_sid);
            let draft = s
                .chat
                .inputs
                .get(&key)
                .map(|(st, _)| st.read(cx).value().to_string())
                .unwrap_or_default();
            assert!(
                draft.contains("[#3 Audit cache]"),
                "expected composer prefill for #3, got {draft:?}"
            );
        });
        let _ = pane;
    }
}
