//! Inline parallel turns for personal bot `Home` chats in the Desktop GPUI chat stream.
//!
//! When the bot's primary `Home` session is busy (`Working` or in-flight prompt delivery),
//! normal `ChatSubmitMode::Auto` submissions immediately dispatch to an isolated parallel worker
//! via [`BotRpcRequest::SendBotParallelTurn`] instead of piling up in `queued_prompts`.
//!
//! Each parallel turn renders inline in the `ChatList` tail segment as:
//! - a right-aligned user bubble for the parallel request, and
//! - an attributed parallel reply card with `reply_to` quote pill, live status / elapsed timer,
//!   live streaming preview or final reply, `[중단]` while active, `[이어서 지시]` reply-target
//!   pill when done/failed/canceled, and `[터미널]` when a worker session is bound.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::ui;
use krill_proto::bots::{
    BotId, BotParallelTurn, BotParallelTurnStatus, BotRpcRequest, BotRpcResponse,
};

use super::{ChatKey, ChatSubmitMode, DraftAttachment, QueuedChatPrompt};
use crate::shell::{PaneId, Shell};

const PARALLEL_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const PARALLEL_IDLE_REFRESH: Duration = Duration::from_secs(6);
const OPTIMISTIC_ID_PREFIX: &str = "pending-pt-";

fn is_optimistic_turn_id(turn_id: &str) -> bool {
    turn_id.starts_with(OPTIMISTIC_ID_PREFIX)
}

fn is_unsupported_parallel_rpc_err(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("unknown variant")
        || lower.contains("invalid enum")
        || lower.contains("unsupported")
        || lower.contains("deserialize")
        || lower.contains("unexpected eof")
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

fn format_elapsed_short(started_at_ms: u64, now_ms: u64) -> String {
    let secs = now_ms.saturating_sub(started_at_ms) / 1_000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

impl Shell {
    /// Returns true if a busy `submit_chat_prompt_with_mode` submission should bypass
    /// `queued_prompts` and launch an immediate inline parallel turn instead.
    pub(super) fn should_dispatch_bot_parallel_turn(
        &self,
        key: &ChatKey,
        mode: ChatSubmitMode,
        base_display: &str,
    ) -> Option<BotId> {
        if mode != ChatSubmitMode::Auto {
            return None;
        }
        #[cfg(test)]
        if self.chat.send_input.is_some() {
            return None;
        }
        if self.chat.parallel_rpc_unsupported.contains(&key.0) {
            return None;
        }
        let trimmed = base_display.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') {
            return None;
        }
        let bot = self.chat_bot(key)?;
        if bot.paused || !bot.parallel_turns_enabled {
            return None;
        }
        if !crate::shell::bot_section::is_bot_home_session_record(bot, key.1) {
            return None;
        }
        self.bot_rpc_on(&key.0)?;
        Some(bot.id.clone())
    }

    /// Returns true if the chat currently has an active `[이어서 지시]` parallel follow-up target
    /// pinned above the composer and the prompt can be routed directly to it.
    pub(super) fn pending_parallel_followup_target(
        &self,
        key: &ChatKey,
        mode: ChatSubmitMode,
        base_display: &str,
    ) -> Option<(BotId, String)> {
        if mode != ChatSubmitMode::Auto {
            return None;
        }
        let trimmed = base_display.trim();
        if trimmed.is_empty() || trimmed.starts_with('/') {
            return None;
        }
        let (turn_id, _) = self.chat.parallel_followup_target.get(key)?;
        let bot = self.chat_bot(key)?;
        if bot.paused {
            return None;
        }
        self.bot_rpc_on(&key.0)?;
        Some((bot.id.clone(), turn_id.clone()))
    }

    /// Dismisses any pinned parallel follow-up target pill above the composer (returns true if set).
    pub(super) fn dismiss_parallel_followup_target(&mut self, key: &ChatKey) -> bool {
        self.chat.parallel_followup_target.remove(key).is_some()
    }

    /// Dispatches a new parallel turn optimistically, replacing the placeholder when the daemon
    /// confirms and seamlessly falling back to `queued_prompts` if an N-1 daemon lacks support.
    #[expect(clippy::too_many_arguments, reason = "chat submit fallback context")]
    pub(super) fn dispatch_bot_parallel_turn(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        display_text: String,
        submitted_payload: String,
        attachments: Vec<DraftAttachment>,
        insert_pos: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        self.chat.next_pending_id = self.chat.next_pending_id.wrapping_add(1);
        let temp_seq = self.chat.next_pending_id;
        let temp_id = format!("{OPTIMISTIC_ID_PREFIX}{temp_seq}");
        let now_ms = self.chat_now_epoch_ms();
        let optimistic = BotParallelTurn {
            turn_id: temp_id.clone(),
            bot_id: bot_id.clone(),
            home_session_id: key.1,
            worker_session_id: None,
            prompt: display_text.clone(),
            reply_to_preview: truncate_single_line(&display_text, 72),
            status: BotParallelTurnStatus::Starting,
            reply_text: None,
            error: None,
            model: None,
            warm_start: false,
            synced_to_home: false,
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
        };
        self.chat
            .parallel_turns
            .entry(key.clone())
            .or_default()
            .push(optimistic);
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        self.ensure_parallel_turns_poll_timer(key, cx);
        cx.notify();

        let req_key = key.clone();
        let req = BotRpcRequest::SendBotParallelTurn {
            bot_id,
            home_session_id: key.1,
            prompt: submitted_payload.clone(),
        };
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &req) })
                .await;
            this.update(cx, |this, cx| {
                match reply {
                    Ok(BotRpcResponse::ParallelTurn(real)) => {
                        let list = this.chat.parallel_turns.entry(req_key.clone()).or_default();
                        if let Some(slot) = list.iter_mut().find(|t| t.turn_id == temp_id) {
                            *slot = *real;
                        } else if !list.iter().any(|t| t.turn_id == real.turn_id) {
                            list.push(*real);
                        }
                        this.ensure_parallel_turns_poll_timer(&req_key, cx);
                    }
                    Ok(_) => {
                        if let Some(list) = this.chat.parallel_turns.get_mut(&req_key) {
                            list.retain(|t| t.turn_id != temp_id);
                        }
                        this.notice = Some(krill_bots_ui::bots::rpc::unexpected_response_error());
                    }
                    Err(err) => {
                        if let Some(list) = this.chat.parallel_turns.get_mut(&req_key) {
                            list.retain(|t| t.turn_id != temp_id);
                        }
                        if is_unsupported_parallel_rpc_err(&err) {
                            // N-1 daemon compatibility: fall back cleanly to the FIFO wait queue
                            // without losing the user's message.
                            this.chat.parallel_rpc_unsupported.insert(req_key.0.clone());
                            this.chat.next_pending_id = this.chat.next_pending_id.wrapping_add(1);
                            let entry = QueuedChatPrompt {
                                id: this.chat.next_pending_id,
                                display_text,
                                submitted_payload,
                                attachments,
                            };
                            let queue = &mut this
                                .chat
                                .logs
                                .entry(req_key.clone())
                                .or_default()
                                .queued_prompts;
                            if let Some(pos) = insert_pos {
                                let clamped = pos.min(queue.len());
                                queue.insert(clamped, entry);
                            } else {
                                queue.push_back(entry);
                            }
                        } else {
                            this.notice = Some(err);
                        }
                    }
                }
                this.chat.pending_revision = this.chat.pending_revision.wrapping_add(1);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Sends a follow-up prompt directly to an existing parallel turn (`turn_id`).
    pub(super) fn dispatch_bot_parallel_followup(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        turn_id: String,
        display_text: String,
        submitted_payload: String,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        self.chat.parallel_followup_target.remove(key);
        self.chat.parallel_actions_in_flight.insert(turn_id.clone());
        let now_ms = self.chat_now_epoch_ms();
        if let Some(list) = self.chat.parallel_turns.get_mut(key)
            && let Some(existing) = list.iter_mut().find(|t| t.turn_id == turn_id)
            && existing.status == BotParallelTurnStatus::Done
        {
            existing.status = BotParallelTurnStatus::Running;
            existing.prompt = display_text;
            existing.reply_to_preview = truncate_single_line(&existing.prompt, 72);
            existing.reply_text = None;
            existing.error = None;
            existing.started_at_ms = now_ms;
            existing.updated_at_ms = now_ms;
            existing.finished_at_ms = None;
        }
        self.ensure_parallel_turns_poll_timer(key, cx);
        cx.notify();

        let req_key = key.clone();
        let req_tid = turn_id.clone();
        let req = BotRpcRequest::SendBotParallelTurnFollowUp {
            bot_id,
            turn_id,
            prompt: submitted_payload,
        };
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &req) })
                .await;
            this.update(cx, |this, cx| {
                this.chat.parallel_actions_in_flight.remove(&req_tid);
                match reply {
                    Ok(BotRpcResponse::ParallelTurn(updated)) => {
                        let list = this.chat.parallel_turns.entry(req_key.clone()).or_default();
                        if let Some(slot) = list.iter_mut().find(|t| t.turn_id == updated.turn_id) {
                            *slot = *updated;
                        } else {
                            list.push(*updated);
                        }
                        this.ensure_parallel_turns_poll_timer(&req_key, cx);
                    }
                    Ok(_) => {
                        this.notice = Some(krill_bots_ui::bots::rpc::unexpected_response_error());
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        this.refresh_bot_parallel_turns(&req_key, true, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Cancels an active parallel turn via [`BotRpcRequest::CancelBotParallelTurn`].
    pub(super) fn cancel_bot_parallel_turn(
        &mut self,
        key: &ChatKey,
        bot_id: BotId,
        turn_id: String,
        cx: &mut Context<Self>,
    ) {
        if is_optimistic_turn_id(&turn_id) {
            if let Some(list) = self.chat.parallel_turns.get_mut(key) {
                list.retain(|t| t.turn_id != turn_id);
            }
            cx.notify();
            return;
        }
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        if !self.chat.parallel_actions_in_flight.insert(turn_id.clone()) {
            return;
        }
        cx.notify();
        let req_key = key.clone();
        let req_tid = turn_id.clone();
        let req = BotRpcRequest::CancelBotParallelTurn { bot_id, turn_id };
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &req) })
                .await;
            this.update(cx, |this, cx| {
                this.chat.parallel_actions_in_flight.remove(&req_tid);
                match reply {
                    Ok(BotRpcResponse::ParallelTurn(updated)) => {
                        if let Some(list) = this.chat.parallel_turns.get_mut(&req_key)
                            && let Some(slot) =
                                list.iter_mut().find(|t| t.turn_id == updated.turn_id)
                        {
                            *slot = *updated;
                        }
                    }
                    Ok(_) => {
                        this.notice = Some(krill_bots_ui::bots::rpc::unexpected_response_error());
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Refreshes the parallel turns snapshot for a bot's personal `Home` chat.
    pub(super) fn refresh_bot_parallel_turns(
        &mut self,
        key: &ChatKey,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if self.chat.parallel_rpc_unsupported.contains(&key.0) {
            return;
        }
        let Some(bot) = self.chat_bot(key).cloned() else {
            return;
        };
        if !crate::shell::bot_section::is_bot_home_session_record(&bot, key.1) {
            return;
        }
        if self.chat.parallel_poll_tasks.contains_key(key) {
            return;
        }
        let has_active = self
            .chat
            .parallel_turns
            .get(key)
            .is_some_and(|list| list.iter().any(|t| t.status.is_active()));
        let min_gap = if has_active {
            PARALLEL_POLL_INTERVAL
        } else {
            PARALLEL_IDLE_REFRESH
        };
        if !force
            && self
                .chat
                .parallel_last_poll
                .get(key)
                .is_some_and(|at| at.elapsed() < min_gap)
        {
            return;
        }
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        self.chat
            .parallel_last_poll
            .insert(key.clone(), Instant::now());
        let req_key = key.clone();
        let req = BotRpcRequest::ListBotParallelTurns {
            bot_id: bot.id,
            home_session_id: Some(key.1),
            include_finished: true,
        };
        let task = cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &req) })
                .await;
            this.update(cx, |this, cx| {
                this.chat.parallel_poll_tasks.remove(&req_key);
                match reply {
                    Ok(BotRpcResponse::ParallelTurns(server_turns)) => {
                        // Preserve any still-unconfirmed optimistic placeholders alongside server rows.
                        let optimistic: Vec<BotParallelTurn> = this
                            .chat
                            .parallel_turns
                            .get(&req_key)
                            .into_iter()
                            .flatten()
                            .filter(|t| is_optimistic_turn_id(&t.turn_id))
                            .cloned()
                            .collect();
                        let mut merged = server_turns;
                        merged.extend(optimistic);
                        let still_active = merged.iter().any(|t| t.status.is_active());
                        if merged.is_empty() {
                            this.chat.parallel_turns.remove(&req_key);
                        } else {
                            this.chat.parallel_turns.insert(req_key.clone(), merged);
                        }
                        if still_active {
                            this.ensure_parallel_turns_poll_timer(&req_key, cx);
                        } else {
                            this.chat.parallel_poll_timers.remove(&req_key);
                        }
                        cx.notify();
                    }
                    Err(err) if is_unsupported_parallel_rpc_err(&err) => {
                        this.chat.parallel_rpc_unsupported.insert(req_key.0.clone());
                        this.chat.parallel_poll_timers.remove(&req_key);
                    }
                    _ => {}
                }
            })
            .ok();
        });
        self.chat.parallel_poll_tasks.insert(key.clone(), task);
    }

    /// Arms a 1.5s repeating poll timer ONLY while at least one parallel turn is active in `key`.
    pub(super) fn ensure_parallel_turns_poll_timer(
        &mut self,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) {
        if self.chat.parallel_poll_timers.contains_key(key) {
            return;
        }
        let timer_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PARALLEL_POLL_INTERVAL).await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        let any_active = this
                            .chat
                            .parallel_turns
                            .get(&timer_key)
                            .is_some_and(|list| list.iter().any(|t| t.status.is_active()));
                        if !any_active {
                            this.chat.parallel_poll_timers.remove(&timer_key);
                            return false;
                        }
                        this.refresh_bot_parallel_turns(&timer_key, true, cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self.chat.parallel_poll_timers.insert(key.clone(), task);
    }

    /// Renders the dismissible `[이어서 지시: <preview> ×]` pill inside the composer when active.
    pub(super) fn render_parallel_followup_pill(
        &self,
        pane: PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (_, preview) = self.chat.parallel_followup_target.get(key)?;
        let palette = ui::palette(cx);
        let dismiss_key = key.clone();
        Some(
            div()
                .id(SharedString::from(format!(
                    "chat-parallel-followup-pill-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-parallel-followup-pill".into())
                .w_full()
                .min_w_0()
                .px_2()
                .py_1()
                .rounded(ui::RADIUS_MD)
                .bg(palette.primary.opacity(0.10))
                .border_1()
                .border_color(palette.primary.opacity(0.30))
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
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::CornerDownRight)
                                .size(px(ui::ICON_SM))
                                .text_color(palette.primary),
                        )
                        .child(
                            div()
                                .text_size(ui::TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.primary)
                                .flex_none()
                                .child(ctext::PARALLEL_TURN_FOLLOW_UP.get()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui::TEXT_XS)
                                .text_color(palette.muted_foreground)
                                .child(preview.clone()),
                        ),
                )
                .child(
                    Button::new(("chat-parallel-followup-dismiss", pane.get()))
                        .debug_selector(|| "chat-parallel-followup-dismiss".into())
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_parallel_followup_target(&dismiss_key);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// Renders one inline parallel turn (user prompt bubble + attributed parallel reply card)
    /// inside the virtualized `ChatList` tail segment.
    pub(super) fn render_parallel_turn_card(
        &self,
        key: &ChatKey,
        pane: PaneId,
        turn: &BotParallelTurn,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let now_ms = self.chat_now_epoch_ms();
        let active = turn.status.is_active();
        let busy_action = self.chat.parallel_actions_in_flight.contains(&turn.turn_id);

        let (status_label, status_color) = match turn.status {
            BotParallelTurnStatus::Starting => (
                ctext::PARALLEL_TURN_STATUS_STARTING.get().to_owned(),
                palette.primary,
            ),
            BotParallelTurnStatus::Running => (
                format!(
                    "{} {}",
                    ctext::PARALLEL_TURN_STATUS_RUNNING.get(),
                    format_elapsed_short(turn.started_at_ms, now_ms)
                ),
                palette.primary,
            ),
            BotParallelTurnStatus::Done => (
                ctext::PARALLEL_TURN_STATUS_DONE.get().to_owned(),
                palette.success,
            ),
            BotParallelTurnStatus::Failed => (
                ctext::PARALLEL_TURN_STATUS_FAILED.get().to_owned(),
                palette.destructive,
            ),
            BotParallelTurnStatus::Canceled => (
                ctext::PARALLEL_TURN_STATUS_CANCELED.get().to_owned(),
                palette.muted_foreground,
            ),
        };

        let cancel_key = key.clone();
        let cancel_bot = turn.bot_id.clone();
        let cancel_tid = turn.turn_id.clone();

        let fu_key = key.clone();
        let fu_tid = turn.turn_id.clone();
        let fu_preview = turn.reply_to_preview.clone();

        let term_host = key.0.clone();
        let term_sid = turn.worker_session_id;

        let card_id = SharedString::from(format!(
            "chat-parallel-turn-{}-{}",
            pane.get(),
            turn.turn_id
        ));
        let cancel_btn_id = SharedString::from(format!(
            "chat-parallel-cancel-{}-{}",
            pane.get(),
            turn.turn_id
        ));
        let fu_btn_id = SharedString::from(format!(
            "chat-parallel-followup-{}-{}",
            pane.get(),
            turn.turn_id
        ));
        let term_btn_id = SharedString::from(format!(
            "chat-parallel-term-{}-{}",
            pane.get(),
            turn.turn_id
        ));

        let user_row = div().w_full().min_w_0().flex().justify_end().child(
            div()
                .max_w(px(560.))
                .min_w_0()
                .px_3()
                .py_2()
                .rounded(ui::RADIUS_LG)
                .bg(palette.secondary)
                .border_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(ui::RADIUS_SM)
                                .bg(palette.primary.opacity(0.14))
                                .text_size(ui::TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.primary)
                                .child(ctext::PARALLEL_TURN_BADGE.get()),
                        )
                        .when(turn.warm_start, |d| {
                            d.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(ui::RADIUS_SM)
                                    .bg(palette.success.opacity(0.14))
                                    .text_size(ui::TEXT_XS)
                                    .text_color(palette.success)
                                    .child(ctext::PARALLEL_TURN_WARM_BADGE.get()),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.foreground)
                        .child(turn.prompt.clone()),
                ),
        );

        let body_element: AnyElement = if let Some(ref reply) = turn.reply_text
            && !reply.trim().is_empty()
        {
            div()
                .w_full()
                .min_w_0()
                .text_size(ui::TEXT_SM)
                .text_color(palette.foreground)
                .child(reply.clone())
                .into_any_element()
        } else if turn.status == BotParallelTurnStatus::Failed {
            div()
                .w_full()
                .min_w_0()
                .text_size(ui::TEXT_SM)
                .text_color(palette.destructive)
                .child(
                    turn.error
                        .clone()
                        .unwrap_or_else(|| ctext::PARALLEL_TURN_STATUS_FAILED.get().to_owned()),
                )
                .into_any_element()
        } else if active {
            div()
                .w_full()
                .min_w_0()
                .text_size(ui::TEXT_SM)
                .text_color(palette.muted_foreground)
                .child(ctext::PARALLEL_TURN_SEND_HINT.get())
                .into_any_element()
        } else if turn.status == BotParallelTurnStatus::Canceled {
            div()
                .w_full()
                .min_w_0()
                .text_size(ui::TEXT_SM)
                .text_color(palette.muted_foreground)
                .child(ctext::PARALLEL_TURN_STATUS_CANCELED.get())
                .into_any_element()
        } else {
            div()
                .w_full()
                .min_w_0()
                .text_size(ui::TEXT_SM)
                .text_color(palette.muted_foreground)
                .child(ctext::PARALLEL_TURN_EMPTY_REPLY.get())
                .into_any_element()
        };

        let reply_card = div()
            .id(card_id)
            .debug_selector(|| "chat-parallel-turn-card".into())
            .w_full()
            .min_w_0()
            .p_3()
            .rounded(ui::RADIUS_LG)
            .bg(palette.card)
            .border_1()
            .border_color(if active {
                palette.primary.opacity(0.42)
            } else if turn.status == BotParallelTurnStatus::Failed {
                palette.destructive.opacity(0.42)
            } else {
                palette.border
            })
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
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
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::CornerDownRight)
                                    .size(px(ui::ICON_SM))
                                    .text_color(palette.muted_foreground),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(palette.muted_foreground)
                                    .child(turn.reply_to_preview.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px_2()
                            .py(px(2.))
                            .rounded(ui::RADIUS_SM)
                            .bg(status_color.opacity(0.14))
                            .text_size(ui::TEXT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(status_color)
                            .child(status_label),
                    ),
            )
            .child(body_element)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .when(active, |d| {
                        d.child(
                            Button::new(cancel_btn_id)
                                .debug_selector(|| "chat-parallel-cancel".into())
                                .danger()
                                .ghost()
                                .xsmall()
                                .disabled(busy_action)
                                .label(ctext::PARALLEL_TURN_CANCEL.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_bot_parallel_turn(
                                        &cancel_key,
                                        cancel_bot.clone(),
                                        cancel_tid.clone(),
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(!active && !is_optimistic_turn_id(&turn.turn_id), |d| {
                        d.child(
                            Button::new(fu_btn_id)
                                .debug_selector(|| "chat-parallel-followup".into())
                                .ghost()
                                .xsmall()
                                .disabled(busy_action)
                                .icon(Icon::new(IconName::CornerDownRight))
                                .label(ctext::PARALLEL_TURN_FOLLOW_UP.get())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.chat.parallel_followup_target.insert(
                                        fu_key.clone(),
                                        (fu_tid.clone(), fu_preview.clone()),
                                    );
                                    if let Some(input) = this
                                        .chat
                                        .inputs
                                        .get(&fu_key)
                                        .map(|(input, _)| input.clone())
                                    {
                                        input.update(cx, |state, cx| {
                                            state.focus(window, cx);
                                        });
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when_some(term_sid, |d, sid| {
                        d.child(
                            Button::new(term_btn_id)
                                .debug_selector(|| "chat-parallel-terminal".into())
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Terminal))
                                .label(ctext::PARALLEL_TURN_OPEN_TERMINAL.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_worker_session_from_dock(term_host.clone(), sid, cx);
                                })),
                        )
                    }),
            );

        div()
            .w_full()
            .min_w_0()
            .py_1()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(user_row)
            .child(reply_card)
            .into_any_element()
    }
}

#[cfg(all(test, unix))]
#[expect(clippy::unwrap_used, reason = "unit tests")]
mod tests {
    use std::sync::{Arc, Mutex};

    use gpui::{Task, TestAppContext};
    use krill_app_core::hosts::HostId;
    use krill_proto::SessionId;
    use krill_proto::bots::{
        BotConfig, BotId, BotParallelTurn, BotParallelTurnStatus, BotRpcRequest, BotRpcResponse,
        BotSessionKind, BotSessionSummary,
    };

    use crate::shell::tests::{open, state_path};

    fn seed_home_bot(
        s: &mut crate::shell::Shell,
        sid: SessionId,
        parallel_turns_enabled: bool,
    ) -> BotId {
        let bot_id = BotId::new("bot-parallel-ui").unwrap();
        let mut cfg = BotConfig::new(bot_id.clone(), "Krill", "claude", 1_700_000_000_000).unwrap();
        cfg.parallel_turns_enabled = parallel_turns_enabled;
        let summary = BotSessionSummary {
            session_id: sid,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 9001,
            live: true,
            working: true,
            label: "Home".to_owned(),
            created_at_ms: 1_700_000_000_000,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 1_700_000_000_000,
        };
        let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(
            &[cfg],
            &[],
            &[],
            std::slice::from_ref(&summary),
        )
        .bots
        .remove(0);
        row.host = HostId::Local;
        row.sessions = vec![summary];
        s.sidebar_bots.push(row);
        bot_id
    }

    #[gpui::test]
    fn busy_bot_home_submit_launches_parallel_turn_renders_card_cancel_and_followup(
        cx: &mut TestAppContext,
    ) {
        let sid = SessionId(701);
        let key = (HostId::Local, sid);
        let seen_reqs: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cap = Arc::clone(&seen_reqs);

        let (shell, cx) = open(cx, state_path("bot-parallel-turns-live"));
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_collapsed = true;
                s.panel_collapsed = true;
                let bot_id = seed_home_bot(s, sid, true);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                // Simulate busy Home chat (in-flight primary delivery).
                s.chat.prompt_tasks.insert(key.clone(), Task::ready(()));
                let rpc_bot = bot_id.clone();
                s.bot_rpc_override = Some(Arc::new(move |req| {
                    let inner = match req {
                        BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                        other => other,
                    };
                    seen_cap.lock().unwrap().push(inner.clone());
                    match inner {
                        BotRpcRequest::SendBotParallelTurn {
                            home_session_id,
                            prompt,
                            ..
                        } => Ok(BotRpcResponse::ParallelTurn(Box::new(BotParallelTurn {
                            turn_id: "pt-42".to_owned(),
                            bot_id: rpc_bot.clone(),
                            home_session_id: *home_session_id,
                            worker_session_id: Some(SessionId(902)),
                            prompt: prompt.clone(),
                            reply_to_preview: prompt.clone(),
                            status: BotParallelTurnStatus::Running,
                            reply_text: Some("재생 중입니다.".to_owned()),
                            error: None,
                            model: Some("claude-opus-4-6".to_owned()),
                            warm_start: true,
                            synced_to_home: false,
                            started_at_ms: 1_700_000_000_000,
                            updated_at_ms: 1_700_000_001_000,
                            finished_at_ms: None,
                        }))),
                        BotRpcRequest::CancelBotParallelTurn { turn_id, .. } => {
                            Ok(BotRpcResponse::ParallelTurn(Box::new(BotParallelTurn {
                                turn_id: turn_id.clone(),
                                bot_id: rpc_bot.clone(),
                                home_session_id: sid,
                                worker_session_id: Some(SessionId(902)),
                                prompt: "음악 틀어줘".to_owned(),
                                reply_to_preview: "음악 틀어줘".to_owned(),
                                status: BotParallelTurnStatus::Canceled,
                                reply_text: None,
                                error: None,
                                model: None,
                                warm_start: true,
                                synced_to_home: false,
                                started_at_ms: 1_700_000_000_000,
                                updated_at_ms: 1_700_000_003_000,
                                finished_at_ms: Some(1_700_000_003_000),
                            })))
                        }
                        BotRpcRequest::SendBotParallelTurnFollowUp {
                            turn_id, prompt, ..
                        } => Ok(BotRpcResponse::ParallelTurn(Box::new(BotParallelTurn {
                            turn_id: turn_id.clone(),
                            bot_id: rpc_bot.clone(),
                            home_session_id: sid,
                            worker_session_id: Some(SessionId(902)),
                            prompt: prompt.clone(),
                            reply_to_preview: prompt.clone(),
                            status: BotParallelTurnStatus::Running,
                            reply_text: Some("볼륨을 낮췄습니다.".to_owned()),
                            error: None,
                            model: None,
                            warm_start: true,
                            synced_to_home: false,
                            started_at_ms: 1_700_000_004_000,
                            updated_at_ms: 1_700_000_004_000,
                            finished_at_ms: None,
                        }))),
                        _ => Ok(BotRpcResponse::Ok),
                    }
                }));
                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |st, cx| {
                    st.set_value("음악 틀어줘", window, cx);
                });
                s.submit_chat_prompt(&key, window, cx);
            });
        });
        cx.run_until_parked();

        // 1) Busy Home submit bypassed queued_prompts and rendered the inline parallel card.
        shell.read_with(cx, |s, _| {
            let queued = s.chat.logs.get(&key).map_or(0, |l| l.queued_prompts.len());
            assert_eq!(queued, 0, "busy Home submit must NOT enter queued_prompts");
            let turns = s
                .chat
                .parallel_turns
                .get(&key)
                .expect("parallel turn stored");
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0].turn_id, "pt-42");
            assert!(turns[0].warm_start);
            assert!(seen_reqs.lock().unwrap().iter().any(|r| matches!(
                r,
                BotRpcRequest::SendBotParallelTurn { prompt, .. } if prompt == "음악 틀어줘"
            )));
        });
        assert!(
            cx.debug_bounds("chat-parallel-turn-card").is_some(),
            "inline parallel turn card must render inside ChatList"
        );

        // 2) Clicking [중단] dispatches CancelBotParallelTurn and transitions card to Canceled.
        let cancel_btn = cx
            .debug_bounds("chat-parallel-cancel")
            .expect("active parallel turn renders Cancel button");
        cx.simulate_click(cancel_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(seen_reqs.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::CancelBotParallelTurn { turn_id, .. } if turn_id == "pt-42"
        )));

        // 3) Clicking [이어서 지시] reveals follow-up pill above composer and submits follow-up RPC.
        let fu_btn = cx
            .debug_bounds("chat-parallel-followup")
            .expect("canceled/finished parallel turn renders Follow up button");
        cx.simulate_click(fu_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("chat-parallel-followup-pill").is_some(),
            "follow-up reply pill must appear inside composer"
        );
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |st, cx| {
                    st.set_value("볼륨 낮춰줘", window, cx);
                });
                s.submit_chat_prompt(&key, window, cx);
            });
        });
        cx.run_until_parked();
        assert!(seen_reqs.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::SendBotParallelTurnFollowUp { turn_id, prompt, .. }
                if turn_id == "pt-42" && prompt == "볼륨 낮춰줘"
        )));
    }

    #[gpui::test]
    fn n_minus_1_unsupported_daemon_falls_back_to_queued_prompts(cx: &mut TestAppContext) {
        let sid = SessionId(702);
        let key = (HostId::Local, sid);
        let (shell, cx) = open(cx, state_path("bot-parallel-turns-n-minus-1"));

        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_collapsed = true;
                s.panel_collapsed = true;
                let _ = seed_home_bot(s, sid, true);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                s.chat.prompt_tasks.insert(key.clone(), Task::ready(()));
                s.bot_rpc_override = Some(Arc::new(|_| {
                    Err("unknown variant `SendBotParallelTurn`".to_owned())
                }));
                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |st, cx| {
                    st.set_value("legacy daemon msg", window, cx);
                });
                s.submit_chat_prompt(&key, window, cx);
            });
        });
        cx.run_until_parked();

        shell.read_with(cx, |s, _| {
            assert!(s.chat.parallel_rpc_unsupported.contains(&HostId::Local));
            let queue = &s.chat.logs.get(&key).expect("log exists").queued_prompts;
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].display_text, "legacy daemon msg");
        });
    }
}
