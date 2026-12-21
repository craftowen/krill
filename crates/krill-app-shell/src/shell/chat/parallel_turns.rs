//! Inline parallel turns for personal bot `Home` chats in the Desktop GPUI chat stream.
//!
//! When the bot's primary `Home` session is actively `Working`, normal `ChatSubmitMode::Auto`
//! text submissions without attachments dispatch to an isolated parallel worker via
//! [`BotRpcRequest::SendBotParallelTurn`] instead of piling up in `queued_prompts`.
//!
//! Each parallel turn renders inline in the `ChatList` tail segment inside the same centered
//! `ui::CHAT_CONTENT_MAX_WIDTH` column as normal turns:
//! - a right-aligned native user bubble matching `view.rs`, and
//! - a flat native assistant flow with markdown rendering, subtle status line, minimal Done
//!   footer (Copy, `이어서 지시`, icon-only Terminal), and a compact inline error banner only
//!   when `Failed`.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::{Language, catalog::chat as ctext};
use krill_app_core::ui;
use krill_proto::bots::{
    BotId, BotParallelTurn, BotParallelTurnStatus, BotRpcRequest, BotRpcResponse,
};

use super::{ChatKey, ChatSubmitMode, DraftAttachment, QueuedChatPrompt};
use crate::shell::{PaneId, Shell};

const PARALLEL_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const PARALLEL_IDLE_REFRESH: Duration = Duration::from_secs(6);
const OPTIMISTIC_ID_PREFIX: &str = "pending-pt-";
const PARALLEL_ABS_IDX_BASE: usize = 1_000_000;
const PARALLEL_ABS_IDX_MOD: u64 = 1_000_000_000;

fn is_optimistic_turn_id(turn_id: &str) -> bool {
    turn_id.starts_with(OPTIMISTIC_ID_PREFIX)
}

fn is_home_session_idle_err(err: &str) -> bool {
    err.to_ascii_lowercase().contains("home_session_idle")
}

fn is_unsupported_parallel_rpc_err(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("unknown variant")
        || lower.contains("invalid enum")
        || lower.contains("unsupported")
        || lower.contains("deserialize")
        || lower.contains("unexpected eof")
}

/// Deterministic high `abs_idx` for a parallel turn so markdown/copy element IDs never collide
/// with normal `0..rows.len()` chat feed indices.
pub(super) fn parallel_turn_abs_idx(turn_id: &str) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in turn_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    PARALLEL_ABS_IDX_BASE.saturating_add((hash % PARALLEL_ABS_IDX_MOD) as usize)
}

/// Translates raw daemon error strings for parallel turns into friendly localized user copy.
pub(super) fn format_parallel_turn_error(raw: Option<&str>) -> String {
    format_parallel_turn_error_in(raw, krill_app_core::i18n::language())
}

pub(super) fn format_parallel_turn_error_in(raw: Option<&str>, lang: Language) -> String {
    let lower = raw.unwrap_or_default().trim().to_ascii_lowercase();
    if lower.contains("parallel worker exited before completing")
        || lower.contains("bot agent exited")
    {
        ctext::PARALLEL_TURN_ERR_EXITED.in_language(lang).to_owned()
    } else if lower.contains("parallel turn limit reached") {
        ctext::PARALLEL_TURN_ERR_LIMIT.in_language(lang).to_owned()
    } else {
        ctext::PARALLEL_TURN_ERR_GENERIC
            .in_language(lang)
            .to_owned()
    }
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

    /// Locally hides a failed parallel turn from the chat timeline.
    pub(super) fn dismiss_parallel_turn(
        &mut self,
        key: &ChatKey,
        turn_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.chat
            .dismissed_parallel_turns
            .insert(turn_id.to_owned());
        if self
            .chat
            .parallel_followup_target
            .get(key)
            .is_some_and(|(tid, _)| tid == turn_id)
        {
            self.chat.parallel_followup_target.remove(key);
        }
        self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        cx.notify();
    }

    /// Dismisses a failed parallel turn and re-submits its prompt into the chat queue, flushing
    /// directly into the Home session immediately when Home is idle.
    pub(super) fn retry_failed_parallel_turn(
        &mut self,
        key: &ChatKey,
        turn_id: &str,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        self.chat
            .dismissed_parallel_turns
            .insert(turn_id.to_owned());
        if self
            .chat
            .parallel_followup_target
            .get(key)
            .is_some_and(|(tid, _)| tid == turn_id)
        {
            self.chat.parallel_followup_target.remove(key);
        }
        if prompt.trim().is_empty() {
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
        } else {
            self.chat.next_pending_id = self.chat.next_pending_id.wrapping_add(1);
            let entry = QueuedChatPrompt {
                id: self.chat.next_pending_id,
                display_text: prompt.clone(),
                submitted_payload: prompt,
                attachments: Vec::new(),
            };
            self.chat
                .logs
                .entry(key.clone())
                .or_default()
                .queued_prompts
                .push_back(entry);
            self.chat.pending_revision = self.chat.pending_revision.wrapping_add(1);
            self.flush_queued_chat_prompt_if_ready(key, cx);
        }
        cx.notify();
    }

    /// Dispatches a new parallel turn optimistically, replacing the placeholder when the daemon
    /// confirms and seamlessly falling back to `queued_prompts` when Home became idle before
    /// arrival (`home_session_idle`) or an N-1 daemon lacks support.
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
                        this.remove_parallel_turn_entry(&req_key, &temp_id);
                        this.notice = Some(krill_bots_ui::bots::rpc::unexpected_response_error());
                    }
                    Err(err) => {
                        this.remove_parallel_turn_entry(&req_key, &temp_id);
                        if is_home_session_idle_err(&err) {
                            // Home became idle before the parallel RPC reached the daemon:
                            // hand off cleanly to the normal Home queue and flush immediately.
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
                            this.chat.pending_revision = this.chat.pending_revision.wrapping_add(1);
                            this.flush_queued_chat_prompt_if_ready(&req_key, cx);
                            cx.notify();
                            return;
                        } else if is_unsupported_parallel_rpc_err(&err) {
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
                            this.notice = Some(format_parallel_turn_error(Some(&err)));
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

    fn remove_parallel_turn_entry(&mut self, key: &ChatKey, turn_id: &str) {
        let remove_key = if let Some(list) = self.chat.parallel_turns.get_mut(key) {
            list.retain(|t| t.turn_id != turn_id);
            list.is_empty()
        } else {
            false
        };
        if remove_key {
            self.chat.parallel_turns.remove(key);
        }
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
                        this.notice = Some(format_parallel_turn_error(Some(&err)));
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
            self.remove_parallel_turn_entry(key, &turn_id);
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
                        this.notice = Some(format_parallel_turn_error(Some(&err)));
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

    /// Renders the dismissible `[이어서 지시: <preview> ×]` pill inside the composer box
    /// (which is constrained to `ui::CHAT_CONTENT_MAX_WIDTH`).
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
                .rounded(ui::RADIUS_SM)
                .bg(palette.muted)
                .border_1()
                .border_color(palette.border)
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
                                .text_size(ui::TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.foreground)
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

    /// Renders one inline parallel turn (native user bubble + flat native assistant reply flow)
    /// centered inside `ui::CHAT_CONTENT_MAX_WIDTH` to match normal `view.rs` chat items.
    pub(super) fn render_parallel_turn_card(
        &mut self,
        key: &ChatKey,
        pane: PaneId,
        turn: &BotParallelTurn,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let now_ms = self.chat_now_epoch_ms();
        let active = turn.status.is_active();
        let is_failed = turn.status == BotParallelTurnStatus::Failed;
        let is_done = turn.status == BotParallelTurnStatus::Done;
        let busy_action = self.chat.parallel_actions_in_flight.contains(&turn.turn_id);
        let abs_idx = parallel_turn_abs_idx(&turn.turn_id);
        let epoch = self.chat.logs.get(key).map_or(0, |log| log.epoch);
        let is_copied = self
            .chat
            .copied_item
            .as_ref()
            .is_some_and(|(copied_key, idx, at)| {
                copied_key == key && *idx == abs_idx && at.elapsed() < Duration::from_secs(2)
            });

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
        let copy_btn_id = SharedString::from(format!(
            "chat-parallel-copy-{}-{}",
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
        let retry_btn_id = SharedString::from(format!(
            "chat-parallel-retry-{}-{}",
            pane.get(),
            turn.turn_id
        ));
        let dismiss_btn_id = SharedString::from(format!(
            "chat-parallel-dismiss-{}-{}",
            pane.get(),
            turn.turn_id
        ));

        let user_row = div().w_full().min_w_0().flex().justify_end().child(
            div()
                .debug_selector(|| "chat-parallel-user-bubble".into())
                .min_w_0()
                .max_w(gpui::relative(0.85))
                .overflow_hidden()
                .rounded(ui::RADIUS_XL)
                .border_1()
                .border_color(palette.border)
                .bg(palette.muted)
                .px_3p5()
                .py_2p5()
                .child(
                    div()
                        .min_w_0()
                        .text_size(ui::TEXT_MD)
                        .text_color(palette.foreground)
                        .whitespace_normal()
                        .child(turn.prompt.clone()),
                ),
        );

        let reply_text_trimmed = turn
            .reply_text
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());

        let markdown_body: Option<AnyElement> = reply_text_trimmed.map(|reply| {
            self.append_chat_segments(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .id(SharedString::from(format!(
                        "chat-parallel-body-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-parallel-body".into()),
                reply,
                &super::view::SegmentStyle {
                    pane,
                    session: key.1,
                    key,
                    abs_idx,
                    markdown: true,
                    stream_fade: active,
                    full_width: true,
                    text_size: ui::TEXT_MD,
                    text_color: palette.foreground,
                    epoch,
                    palette,
                },
                cx,
            )
            .into_any_element()
        });

        let assistant_section: AnyElement = if is_failed {
            let retry_key = key.clone();
            let retry_tid = turn.turn_id.clone();
            let retry_prompt = turn.prompt.clone();
            let dismiss_key = key.clone();
            let dismiss_tid = turn.turn_id.clone();
            let error_banner = div()
                .debug_selector(|| "chat-parallel-error-banner".into())
                .w_full()
                .min_w_0()
                .rounded(ui::RADIUS_LG)
                .px_3()
                .py_2p5()
                .bg(palette.destructive.opacity(0.08))
                .border_1()
                .border_color(palette.destructive.opacity(0.28))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.destructive)
                        .whitespace_normal()
                        .child(format_parallel_turn_error(turn.error.as_deref())),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            ui::secondary(retry_btn_id, ctext::PARALLEL_TURN_RETRY.get())
                                .xsmall()
                                .debug_selector(|| "chat-parallel-retry".into())
                                .icon(Icon::new(IconName::RotateCcw))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.retry_failed_parallel_turn(
                                        &retry_key,
                                        &retry_tid,
                                        retry_prompt.clone(),
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            ui::ghost(dismiss_btn_id, ctext::PARALLEL_TURN_DISMISS.get())
                                .xsmall()
                                .debug_selector(|| "chat-parallel-dismiss".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.dismiss_parallel_turn(&dismiss_key, &dismiss_tid, cx);
                                })),
                        ),
                );
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .children(markdown_body)
                .child(error_banner)
                .into_any_element()
        } else {
            let status_text = match turn.status {
                BotParallelTurnStatus::Starting => {
                    ctext::PARALLEL_TURN_STATUS_STARTING.get().to_owned()
                }
                BotParallelTurnStatus::Running => format!(
                    "{} {}",
                    ctext::PARALLEL_TURN_STATUS_RUNNING.get(),
                    format_elapsed_short(turn.started_at_ms, now_ms)
                ),
                BotParallelTurnStatus::Done => match turn.finished_at_ms {
                    Some(finished) if finished >= turn.started_at_ms => {
                        let secs = (finished - turn.started_at_ms) / 1_000;
                        ctext::WORKED_FOR
                            .format(&[("time", &super::work_run::format_turn_duration(secs))])
                    }
                    _ => ctext::PARALLEL_TURN_STATUS_DONE.get().to_owned(),
                },
                BotParallelTurnStatus::Canceled => {
                    ctext::PARALLEL_TURN_STATUS_CANCELED.get().to_owned()
                }
                BotParallelTurnStatus::Failed => unreachable!(),
            };

            let cancel_key = key.clone();
            let cancel_bot = turn.bot_id.clone();
            let cancel_tid = turn.turn_id.clone();

            let status_header = div()
                .debug_selector(|| "chat-parallel-status-header".into())
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .when(active, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .size(ui::STATE_DOT)
                            .rounded_full()
                            .bg(palette.primary),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.muted_foreground)
                        .child(status_text),
                )
                .when(active, |d| {
                    d.child(
                        Button::new(cancel_btn_id)
                            .debug_selector(|| "chat-parallel-cancel".into())
                            .ghost()
                            .xsmall()
                            .disabled(busy_action)
                            .text_color(palette.muted_foreground)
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
                });

            let body_el: Option<AnyElement> = if let Some(md) = markdown_body {
                Some(md)
            } else if active {
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.muted_foreground)
                        .child(ctext::PARALLEL_TURN_SEND_HINT.get())
                        .into_any_element(),
                )
            } else if is_done {
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.muted_foreground)
                        .child(ctext::PARALLEL_TURN_EMPTY_REPLY.get())
                        .into_any_element(),
                )
            } else {
                None
            };

            let copy_button = (!active)
                .then_some(reply_text_trimmed)
                .flatten()
                .map(|reply| {
                    let copy_text = krill_term::select::clean_text(reply);
                    let copy_key = key.clone();
                    Button::new(copy_btn_id)
                        .debug_selector(|| "chat-parallel-copy".into())
                        .icon(if is_copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .tooltip(if is_copied {
                            ctext::COPIED.get()
                        } else {
                            ctext::COPY_MESSAGE.get()
                        })
                        .accessibility_label(if is_copied {
                            ctext::COPIED.get()
                        } else {
                            ctext::COPY_MESSAGE.get()
                        })
                        .ghost()
                        .small()
                        .text_color(if is_copied {
                            palette.success
                        } else {
                            palette.muted_foreground
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_text.clone(),
                            ));
                            this.mark_chat_item_copied(copy_key.clone(), abs_idx, cx);
                            cx.notify();
                        }))
                });

            let followup_button = (is_done && !is_optimistic_turn_id(&turn.turn_id)).then(|| {
                let fu_key = key.clone();
                let fu_tid = turn.turn_id.clone();
                let fu_preview = turn.reply_to_preview.clone();
                Button::new(fu_btn_id)
                    .debug_selector(|| "chat-parallel-followup".into())
                    .ghost()
                    .xsmall()
                    .disabled(busy_action)
                    .text_color(palette.muted_foreground)
                    .icon(Icon::new(IconName::CornerDownRight))
                    .label(ctext::PARALLEL_TURN_FOLLOW_UP.get())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.chat
                            .parallel_followup_target
                            .insert(fu_key.clone(), (fu_tid.clone(), fu_preview.clone()));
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
                    }))
            });

            let terminal_button = turn.worker_session_id.map(|sid| {
                let term_host = key.0.clone();
                Button::new(term_btn_id)
                    .debug_selector(|| "chat-parallel-terminal".into())
                    .ghost()
                    .small()
                    .text_color(palette.muted_foreground)
                    .icon(Icon::new(IconName::Terminal))
                    .tooltip(ctext::PARALLEL_TURN_OPEN_TERMINAL.get())
                    .accessibility_label(ctext::PARALLEL_TURN_OPEN_TERMINAL.get())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_worker_session_from_dock(term_host.clone(), sid, cx);
                    }))
            });

            let show_footer =
                copy_button.is_some() || followup_button.is_some() || terminal_button.is_some();

            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(status_header)
                .children(body_el)
                .when(show_footer, |d| {
                    d.child(
                        div()
                            .mt_0p5()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(copy_button)
                            .children(followup_button)
                            .children(terminal_button),
                    )
                })
                .into_any_element()
        };

        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id(card_id)
                    .debug_selector(|| "chat-parallel-turn-card".into())
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(user_row)
                    .child(assistant_section),
            )
            .into_any_element()
    }
}

#[cfg(all(test, unix))]
#[expect(clippy::unwrap_used, reason = "unit tests")]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use gpui::{Context, Task, TestAppContext, px, size};
    use krill_app_core::hosts::HostId;
    use krill_app_core::i18n::{Language, catalog::chat as ctext};
    use krill_app_core::sidebar;
    use krill_app_core::ui;
    use krill_proto::SessionId;
    use krill_proto::bots::{
        BotConfig, BotId, BotParallelTurn, BotParallelTurnStatus, BotRpcRequest, BotRpcResponse,
        BotSessionKind, BotSessionSummary,
    };
    use krill_proto::control::{AgentState, AgentStatus};

    use super::{format_parallel_turn_error_in, parallel_turn_abs_idx};
    use crate::shell::Shell;
    use crate::shell::tests::{open, state_path};

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    fn seed_home_bot(
        s: &mut Shell,
        sid: SessionId,
        parallel_turns_enabled: bool,
        agent_state: AgentState,
        cx: &mut Context<Shell>,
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
            working: agent_state == AgentState::Working,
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
        set_session_agent_state(s, sid, agent_state, cx);
        bot_id
    }

    fn set_session_agent_state(
        s: &mut Shell,
        sid: SessionId,
        state: AgentState,
        cx: &mut Context<Shell>,
    ) {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(
                Arc::new(Memory(krill_app_core::sidebar::Snapshot {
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
                })),
                cx,
            );
        });
    }

    #[test]
    fn format_parallel_turn_error_localizes_known_and_unknown_errors() {
        let ko_exited = format_parallel_turn_error_in(
            Some("parallel worker exited before completing"),
            Language::Ko,
        );
        assert_eq!(
            ko_exited,
            ctext::PARALLEL_TURN_ERR_EXITED.in_language(Language::Ko)
        );
        assert!(
            !ko_exited.contains("parallel worker exited"),
            "must not leak raw English in Korean locale: {ko_exited}"
        );

        let en_exited =
            format_parallel_turn_error_in(Some("bot agent exited unexpectedly"), Language::En);
        assert_eq!(
            en_exited,
            ctext::PARALLEL_TURN_ERR_EXITED.in_language(Language::En)
        );

        let ko_limit =
            format_parallel_turn_error_in(Some("parallel turn limit reached (3)"), Language::Ko);
        assert_eq!(
            ko_limit,
            ctext::PARALLEL_TURN_ERR_LIMIT.in_language(Language::Ko)
        );

        let en_limit =
            format_parallel_turn_error_in(Some("parallel turn limit reached"), Language::En);
        assert_eq!(
            en_limit,
            ctext::PARALLEL_TURN_ERR_LIMIT.in_language(Language::En)
        );

        let ko_unknown = format_parallel_turn_error_in(
            Some("tokio::sync::oneshot::error::RecvError"),
            Language::Ko,
        );
        assert_eq!(
            ko_unknown,
            ctext::PARALLEL_TURN_ERR_GENERIC.in_language(Language::Ko)
        );
        assert!(!ko_unknown.contains("tokio"));

        let en_none = format_parallel_turn_error_in(None, Language::En);
        assert_eq!(
            en_none,
            ctext::PARALLEL_TURN_ERR_GENERIC.in_language(Language::En)
        );

        assert!(parallel_turn_abs_idx("pt-42") >= super::PARALLEL_ABS_IDX_BASE);
        assert_eq!(
            parallel_turn_abs_idx("pt-42"),
            parallel_turn_abs_idx("pt-42")
        );
        assert_ne!(
            parallel_turn_abs_idx("pt-42"),
            parallel_turn_abs_idx("pt-43")
        );
    }

    #[gpui::test]
    fn in_flight_delivery_when_not_working_does_not_trigger_parallel_turn(cx: &mut TestAppContext) {
        let sid = SessionId(703);
        let key = (HostId::Local, sid);
        let seen_reqs: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cap = Arc::clone(&seen_reqs);

        let (shell, cx) = open(cx, state_path("bot-parallel-no-false-positive"));
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_collapsed = true;
                s.panel_collapsed = true;
                let _ = seed_home_bot(s, sid, true, AgentState::Done, cx);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                let _ = s.ensure_chat_input(key.clone(), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert_eq!(s.session_agent_state(&key.0, key.1, cx), AgentState::Done);
                // Only in-flight prompt delivery, while Home agent_state is Done (NOT Working).
                s.chat.prompt_tasks.insert(key.clone(), Task::ready(()));
                s.bot_rpc_override = Some(Arc::new(move |req| {
                    let inner = match req {
                        BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                        other => other,
                    };
                    seen_cap.lock().unwrap().push(inner.clone());
                    Ok(BotRpcResponse::Ok)
                }));
                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |st, cx| {
                    st.set_value("잠깐 배달 중 메시지", window, cx);
                });
                s.submit_chat_prompt(&key, window, cx);
            });
        });
        cx.run_until_parked();

        shell.read_with(cx, |s, _| {
            assert!(
                !seen_reqs
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|r| matches!(r, BotRpcRequest::SendBotParallelTurn { .. })),
                "in_flight_delivery alone when !working must NOT dispatch SendBotParallelTurn"
            );
            assert!(
                s.chat.parallel_turns.get(&key).is_none_or(Vec::is_empty),
                "no parallel turn placeholder should be created when !working"
            );
            let queue = &s.chat.logs.get(&key).expect("log exists").queued_prompts;
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].display_text, "잠깐 배달 중 메시지");
        });
    }

    #[gpui::test]
    fn home_session_idle_error_falls_back_seamlessly_to_home_delivery(cx: &mut TestAppContext) {
        let sid = SessionId(704);
        let key = (HostId::Local, sid);
        let seen_reqs: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cap = Arc::clone(&seen_reqs);

        let (shell, cx) = open(cx, state_path("bot-parallel-home-idle-fallback"));
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_collapsed = true;
                s.panel_collapsed = true;
                let _ = seed_home_bot(s, sid, true, AgentState::Working, cx);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                let _ = s.ensure_chat_input(key.clone(), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert_eq!(
                    s.session_agent_state(&key.0, key.1, cx),
                    AgentState::Working
                );
                s.bot_rpc_override = Some(Arc::new(move |req| {
                    let inner = match req {
                        BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                        other => other,
                    };
                    seen_cap.lock().unwrap().push(inner.clone());
                    match inner {
                        BotRpcRequest::SendBotParallelTurn { .. } => {
                            Err("home_session_idle: primary session is idle".to_owned())
                        }
                        _ => Ok(BotRpcResponse::Ok),
                    }
                }));
                let input = s.ensure_chat_input(key.clone(), window, cx);
                input.update(cx, |st, cx| {
                    st.set_value("홈으로 바로 전달돼야 함", window, cx);
                });
                s.submit_chat_prompt(&key, window, cx);
                // Home transitions to idle before the parallel RPC reply flushes.
                set_session_agent_state(s, sid, AgentState::Done, cx);
            });
        });
        cx.run_until_parked();
        // Trigger a flush pass in case sidebar refresh completed after the RPC callback.
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.flush_queued_chat_prompt_if_ready(&key, cx);
            });
        });
        cx.run_until_parked();

        shell.read_with(cx, |s, _| {
            assert!(
                seen_reqs.lock().unwrap().iter().any(|r| matches!(
                    r,
                    BotRpcRequest::SendBotParallelTurn { prompt, .. }
                        if prompt == "홈으로 바로 전달돼야 함"
                )),
                "must have attempted SendBotParallelTurn while Working"
            );
            assert!(
                !s.chat.parallel_rpc_unsupported.contains(&HostId::Local),
                "home_session_idle must NOT mark host parallel_rpc_unsupported"
            );
            assert!(
                s.notice.is_none(),
                "home_session_idle must NOT show an error notice: {:?}",
                s.notice
            );
            assert!(
                s.chat.parallel_turns.get(&key).is_none_or(Vec::is_empty),
                "optimistic parallel card must be removed on home_session_idle"
            );
            let queue_len = s.chat.logs.get(&key).map_or(0, |l| l.queued_prompts.len());
            assert_eq!(
                queue_len, 0,
                "queued prompt should flush immediately into Home when idle"
            );
            assert!(
                seen_reqs.lock().unwrap().iter().any(|r| matches!(
                    r,
                    BotRpcRequest::SendBotChatPrompt { prompt, .. }
                        if prompt == "홈으로 바로 전달돼야 함"
                )),
                "prompt must be delivered directly to Home via SendBotChatPrompt"
            );
        });
    }

    #[gpui::test]
    fn failed_parallel_turn_dismiss_and_retry_work_cleanly(cx: &mut TestAppContext) {
        let sid = SessionId(705);
        let key = (HostId::Local, sid);
        let seen_reqs: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_cap = Arc::clone(&seen_reqs);

        let (shell, cx) = open(cx, state_path("bot-parallel-failed-dismiss-retry"));
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_collapsed = true;
                s.panel_collapsed = true;
                let bot_id = seed_home_bot(s, sid, true, AgentState::Done, cx);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                s.bot_rpc_override = Some(Arc::new(move |req| {
                    let inner = match req {
                        BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                        other => other,
                    };
                    seen_cap.lock().unwrap().push(inner.clone());
                    Ok(BotRpcResponse::Ok)
                }));
                let _ = s.ensure_chat_input(key.clone(), window, cx);
                s.chat.parallel_turns.insert(
                    key.clone(),
                    vec![
                        BotParallelTurn {
                            turn_id: "pt-fail-1".to_owned(),
                            bot_id: bot_id.clone(),
                            home_session_id: sid,
                            worker_session_id: Some(SessionId(910)),
                            prompt: "닫을 실패 질문".to_owned(),
                            reply_to_preview: "닫을 실패 질문".to_owned(),
                            status: BotParallelTurnStatus::Failed,
                            reply_text: None,
                            error: Some("parallel worker exited before completing".to_owned()),
                            model: None,
                            warm_start: false,
                            synced_to_home: false,
                            started_at_ms: 1_700_000_000_000,
                            updated_at_ms: 1_700_000_002_000,
                            finished_at_ms: Some(1_700_000_002_000),
                        },
                        BotParallelTurn {
                            turn_id: "pt-fail-2".to_owned(),
                            bot_id,
                            home_session_id: sid,
                            worker_session_id: Some(SessionId(911)),
                            prompt: "다시 시도할 질문".to_owned(),
                            reply_to_preview: "다시 시도할 질문".to_owned(),
                            status: BotParallelTurnStatus::Failed,
                            reply_text: None,
                            error: Some("parallel worker exited before completing".to_owned()),
                            model: None,
                            warm_start: false,
                            synced_to_home: false,
                            started_at_ms: 1_700_000_003_000,
                            updated_at_ms: 1_700_000_005_000,
                            finished_at_ms: Some(1_700_000_005_000),
                        },
                    ],
                );
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Failed turns render compact inline error banner inside centered column, WITHOUT Follow up or Terminal buttons.
        let card_bounds = cx
            .debug_bounds("chat-parallel-turn-card")
            .expect("failed parallel turn renders centered card");
        let max_px = ui::CHAT_CONTENT_MAX_WIDTH.to_pixels(px(16.));
        assert!(
            card_bounds.size.width <= max_px + px(2.),
            "parallel turn card must stay within CHAT_CONTENT_MAX_WIDTH ({max_px:?}), got {:?}",
            card_bounds.size.width
        );
        assert!(cx.debug_bounds("chat-parallel-error-banner").is_some());
        assert!(
            cx.debug_bounds("chat-parallel-followup").is_none(),
            "Failed parallel turn must NOT show Follow up button"
        );
        assert!(
            cx.debug_bounds("chat-parallel-terminal").is_none(),
            "Failed parallel turn must NOT show Terminal button"
        );

        // 1) Dismiss first failed turn -> hidden from visible rows.
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.dismiss_parallel_turn(&key, "pt-fail-1", cx);
            });
        });
        cx.run_until_parked();
        shell.read_with(cx, |s, _| {
            assert!(s.chat.dismissed_parallel_turns.contains("pt-fail-1"));
        });
        assert!(
            cx.debug_bounds("chat-parallel-turn-card").is_some(),
            "second failed turn should still be visible before retry"
        );

        // 2) Retry second failed turn -> dismisses it AND flushes prompt directly to idle Home!
        let retry_btn = cx
            .debug_bounds("chat-parallel-retry")
            .expect("failed parallel turn renders Retry button");
        cx.simulate_click(retry_btn.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        shell.read_with(cx, |s, _| {
            assert!(s.chat.dismissed_parallel_turns.contains("pt-fail-2"));
            assert!(
                seen_reqs.lock().unwrap().iter().any(|r| matches!(
                    r,
                    BotRpcRequest::SendBotChatPrompt { prompt, .. }
                        if prompt == "다시 시도할 질문"
                )),
                "Retry must deliver the failed prompt directly into idle Home"
            );
        });
        assert!(
            cx.debug_bounds("chat-parallel-turn-card").is_none(),
            "all dismissed failed parallel turns must be hidden from visible rows"
        );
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
        cx.simulate_resize(size(px(1400.), px(800.)));
        let bot_id_slot = Arc::new(Mutex::new(None));
        let bot_id_cap = Arc::clone(&bot_id_slot);
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.sidebar_collapsed = true;
                s.panel_collapsed = true;
                let bot_id = seed_home_bot(s, sid, true, AgentState::Working, cx);
                *bot_id_cap.lock().unwrap() = Some(bot_id);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                let _ = s.ensure_chat_input(key.clone(), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert_eq!(
                    s.session_agent_state(&key.0, key.1, cx),
                    AgentState::Working
                );
                let rpc_bot = bot_id_slot.lock().unwrap().clone().unwrap();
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
                            reply_text: Some("**재생 중**입니다.\n\n- 트랙 1".to_owned()),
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

        // 1) Busy Home submit bypassed queued_prompts and rendered the centered native bubble + markdown body.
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
            assert!(seen_reqs.lock().unwrap().iter().any(|r| matches!(
                r,
                BotRpcRequest::SendBotParallelTurn { prompt, .. } if prompt == "음악 틀어줘"
            )));
        });
        let card_bounds = cx
            .debug_bounds("chat-parallel-turn-card")
            .expect("inline parallel turn card must render inside ChatList");
        let max_px = ui::CHAT_CONTENT_MAX_WIDTH.to_pixels(px(16.));
        assert!(
            card_bounds.size.width <= max_px + px(2.),
            "parallel turn column must be centered within CHAT_CONTENT_MAX_WIDTH ({max_px:?}), got {:?}",
            card_bounds.size.width
        );
        assert!(
            card_bounds.origin.x > px(100.),
            "parallel turn column must be centered on a 1400px viewport, got x={:?}",
            card_bounds.origin.x
        );
        let bubble_bounds = cx
            .debug_bounds("chat-parallel-user-bubble")
            .expect("native user bubble must render");
        assert!(
            bubble_bounds.right() <= card_bounds.right() + px(2.),
            "user bubble must stay aligned inside centered CHAT_CONTENT_MAX_WIDTH column"
        );
        assert!(
            cx.debug_bounds("chat-parallel-body").is_some(),
            "markdown body must render via append_chat_segments"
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
        assert!(
            cx.debug_bounds("chat-parallel-followup").is_none(),
            "Canceled turn must NOT show Follow up button"
        );

        // 3) Transition turn to Done -> renders Copy, Follow up, and icon-only Terminal buttons.
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                if let Some(list) = s.chat.parallel_turns.get_mut(&key)
                    && let Some(turn) = list.first_mut()
                {
                    turn.status = BotParallelTurnStatus::Done;
                    turn.reply_text = Some("재생을 완료했습니다.".to_owned());
                    turn.finished_at_ms = Some(1_700_000_004_000);
                }
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-parallel-copy").is_some());
        assert!(cx.debug_bounds("chat-parallel-terminal").is_some());
        let fu_btn = cx
            .debug_bounds("chat-parallel-followup")
            .expect("Done parallel turn renders Follow up button");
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
                let _ = seed_home_bot(s, sid, true, AgentState::Working, cx);
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                let _ = s.ensure_chat_input(key.clone(), window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                assert_eq!(
                    s.session_agent_state(&key.0, key.1, cx),
                    AgentState::Working
                );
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
