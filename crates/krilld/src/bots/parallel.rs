//! Parallel works of a bot. An owner message that does not depend on the running turn gets its own
//! item and its own `Chat` session (a *lane*), so Home never makes it wait.
//!
//! A lane session carries a [`ParallelLane`]. It takes one of [`MAX_PARALLEL_WORKS`] slots while its
//! turn runs or is being started, waits while it only has queued messages, and is finished when it
//! has neither. The item shows the owner that state, and every answer is written to the item and to
//! Home by the daemon, without another model turn.
//!
//! Lock order: `route_order`, `lane_order`, `starting_turns`, then the runtime's own locks. A
//! driver's reader thread never takes the first two: they may be held across a request that thread
//! has to answer.

use std::io;
use std::time::Duration;

use krill_proto::SessionId;
use krill_proto::bots::{
    BOT_ITEM_COMMENT_MAX_BYTES, BotConfig, BotId, BotItem, BotItemActor, BotItemDecision,
    BotItemLink, BotItemStatus, BotSessionKind, BotSessionRefusal, CHAT_ITEM_ROW_PREFIX,
    CreateBotItemParams, FieldPatch, UpdateBotItemParams, fence_quoted_text,
};

use super::items::{clamp_item_description, clamp_item_title, clamp_utf8_bytes};
use super::journal::{JournalItemInput, JournalItemKind, JournalSessionRecord};
use super::router;
use super::runtime::{BotStartError, LaneState, ParallelLane, running_helper_dispatches};
use super::structured::StructuredPendingPrompt;
use super::{BotsManager, MidTurn, PromptOrigin, now_ms, title_gen};
use crate::registry::Registry;
use crate::session::lock;

mod placement;
mod turns;

/// Works one bot runs beside Home at the same time. Further ones wait as `Planned`.
pub(crate) const MAX_PARALLEL_WORKS: usize = 4;
/// Finished works that keep their chat. Older chats are closed; their items keep the answers.
const KEPT_FINISHED_LANES: usize = 20;
/// The CLI of a finished work stops this soon; a follow-up resumes the same session.
pub(super) const FINISHED_LANE_IDLE_STOP: Duration = Duration::from_secs(30);
/// Home messages a new work gets as context, and how much of each.
const SEED_LINES: usize = 5;
const SEED_LINE_CHARS: usize = 200;
const SUMMARY_CHARS: usize = 160;
const ALLOW: &str = "Allow";
const DENY: &str = "Deny";
pub(super) const STOPPED: &str = "Stopped by the owner";

/// A message that gets a session of its own.
pub(super) struct NewWork<'a> {
    pub(super) message: &'a str,
    pub(super) title: &'a str,
    pub(super) brief: &'a str,
    pub(super) writes: bool,
}

impl BotsManager {
    // ---------- lanes ----------

    pub(super) fn lane_of(&self, bot_id: &BotId, item_uid: &str) -> Option<SessionId> {
        self.runtime
            .parallel_lanes(bot_id)
            .into_iter()
            .find(|state| state.lane.item_uid == item_uid)
            .map(|state| state.session_id)
    }

    /// Session of the item's parallel work and whether it still has something to do.
    pub(super) fn lane_for_item(&self, item: &BotItem) -> Option<(SessionId, bool)> {
        let sid = self.lane_of(&item.owner_bot_id, &item.uid)?;
        Some((sid, self.has_work(sid)))
    }

    fn lane_item(&self, lane: &ParallelLane) -> Option<BotItem> {
        self.items.get_item(&lane.item_uid).ok().flatten()
    }

    /// Gives `work` its own chat on whatever agent and folder Home runs on right now, and queues its
    /// message there. It works on `item`, or on a new one.
    pub(super) fn open_lane(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        item: Option<BotItem>,
        work: &NewWork<'_>,
    ) -> Result<BotItem, BotStartError> {
        self.open_lane_with_context(registry, bot, home, item, work, None, None)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "parallel lane creation with optional delegation binding"
    )]
    fn open_lane_with_context(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        item: Option<BotItem>,
        work: &NewWork<'_>,
        context: Option<&str>,
        delegation_id: Option<&str>,
    ) -> Result<BotItem, BotStartError> {
        let ts = now_ms();
        self.close_old_lanes(registry, &bot.id, ts);
        let runner = BotConfig {
            agent_id: home.provider.clone(),
            model: home.model.clone(),
            effort: home.effort.clone(),
            permission_mode: home.permission_mode.unwrap_or(bot.permission_mode),
            ..bot.clone()
        };
        let sid = self.create_at_rest_bot_session(
            registry,
            &runner,
            Some(&home.cwd),
            BotSessionKind::Chat,
            None,
            None,
            ts,
        )?;
        let item = match item {
            Some(item) => item,
            None => self
                .items
                .create_item(
                    &CreateBotItemParams {
                        bot_id: bot.id.clone(),
                        title: clamp_item_title(work.title),
                        description: clamp_item_description(work.brief),
                        done_means: None,
                        status: Some(BotItemStatus::Working),
                        waiting_reason: None,
                        links: Vec::new(),
                    },
                    &BotItemActor::Bot {
                        bot_id: bot.id.clone(),
                        session_id: Some(sid),
                    },
                    ts,
                )
                .map_err(|err| {
                    self.cleanup_removed_session(sid, ts);
                    BotStartError::Other(err.to_string())
                })?,
        };
        self.items
            .record_session_and_group_provenance(&item.uid, sid, None)
            .ok();
        let label = format!("#{} {}", item.number, item.title);
        self.runtime
            .rename_chat(&self.store, &bot.id, sid, &label)
            .ok();
        let seed = lane_seed(&item, work, &self.recent_home_messages(home));
        self.runtime.edit_parallel_lane(sid, |lane| {
            *lane = Some(ParallelLane {
                item_uid: item.uid.clone(),
                writes: work.writes,
                seed: Some(seed),
                last_routed: None,
            });
        });
        self.queue_message_with_delegation(sid, work.message, context, delegation_id);
        if let Some(dlg_id) = delegation_id {
            self.rebind_delegation_target(
                registry,
                dlg_id,
                sid,
                None,
                Some(item.uid.clone()),
                u32::try_from(item.number).ok(),
            );
        }
        registry.notify_orch();
        Ok(item)
    }

    /// Closes the chats of the oldest finished works, which nobody else would do.
    fn close_old_lanes(&self, registry: &Registry, bot_id: &BotId, ts: u64) {
        let finished: Vec<SessionId> = self
            .runtime
            .parallel_lanes(bot_id)
            .into_iter()
            .filter(|state| !self.has_work(state.session_id))
            .filter(|state| {
                self.lane_item(&state.lane)
                    .is_none_or(|item| !item.status.is_open())
            })
            .map(|state| state.session_id)
            .collect();
        for &sid in finished.iter().rev().skip(KEPT_FINISHED_LANES) {
            self.runtime
                .stop_session(registry, &self.tool_relay, bot_id, sid)
                .ok();
            self.cleanup_removed_session(sid, ts);
        }
    }

    /// Hands `message` to a work: into its running turn when `join` and its CLI takes input then,
    /// otherwise behind it. Reopens the item of a finished work.
    fn send_to_lane(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        lane_sid: SessionId,
        message: &str,
        context: Option<&str>,
        join: bool,
    ) {
        self.send_to_lane_with_delegation(registry, bot, lane_sid, message, context, None, join);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "parallel lane dispatch with optional delegation"
    )]
    fn send_to_lane_with_delegation(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        lane_sid: SessionId,
        message: &str,
        context: Option<&str>,
        delegation_id: Option<&str>,
        join: bool,
    ) {
        let _order = lock(&self.lane_order);
        let joined = join
            && self.runtime.turn_running(lane_sid)
            && self
                .deliver_prompt_structured_with_context_and_hooks(
                    registry,
                    bot,
                    lane_sid,
                    message,
                    context,
                    MidTurn::Join,
                    None,
                    0,
                    PromptOrigin::NonOwner,
                    delegation_id,
                    None,
                    None,
                )
                .is_ok();
        if !joined {
            self.queue_message_with_delegation(lane_sid, message, context, delegation_id);
        }
        if router::orders_write(message) {
            self.runtime.edit_parallel_lane(lane_sid, |lane| {
                if let Some(lane) = lane {
                    lane.writes = true;
                }
            });
        }
        // A work blocked on a prompt still needs the owner, one without a slot still waits.
        if self.structured.pending_prompt(lane_sid).is_none()
            && let Some(lane) = self.runtime.parallel_lane(lane_sid)
            && self
                .lane_item(&lane)
                .is_some_and(|item| item.status != BotItemStatus::Planned)
        {
            self.set_lane_status(registry, &lane, BotItemStatus::Working, None);
        }
    }

    /// Hands `message` to the parallel work of `item`, as the answer when it is blocked on a
    /// question. `None` when the item has no such work.
    pub(super) fn send_to_item_lane(
        &self,
        registry: &Registry,
        item: &BotItem,
        message: &str,
        context: Option<&str>,
    ) -> Option<SessionId> {
        let bot = self.store.get_bot(&item.owner_bot_id).ok().flatten()?;
        let lane_sid = self.lane_of(&bot.id, &item.uid)?;
        let answered = self
            .structured
            .pending_prompt(lane_sid)
            .filter(|prompt| !is_permission(prompt))
            .is_some_and(|prompt| self.answer_prompt(lane_sid, &prompt, message).is_ok());
        if answered {
            self.lane_prompt_answered(registry, lane_sid);
        } else {
            self.send_to_lane(registry, &bot, lane_sid, message, context, true);
            self.start_waiting_lanes(registry, &bot.id);
        }
        Some(lane_sid)
    }

    /// Sends a reply to an item with a parallel work straight to that work. `false` when the item
    /// has none, so the reply takes its usual way through `chat`.
    pub(crate) fn reply_to_lane(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        chat: SessionId,
        item_id: &str,
        message: &str,
        context: Option<&str>,
    ) -> Result<bool, BotStartError> {
        self.ensure_runtime_rehydrated(registry);
        let item = self.items.get_item(item_id.trim()).ok().flatten();
        let Some((item, lane_sid)) = item
            .filter(|item| &item.owner_bot_id == bot_id)
            .and_then(|item| self.lane_of(bot_id, &item.uid).map(|sid| (item, sid)))
        else {
            return Ok(false);
        };
        if let Ok(Some(bot)) = self.store.get_bot(bot_id)
            && bot.paused
        {
            return Err(BotStartError::Refused(BotSessionRefusal::bot_paused(
                &bot.name,
            )));
        }
        if chat != lane_sid {
            self.show_owner_message(chat, "steer", &item.uid, message);
        }
        Ok(self
            .send_to_item_lane(registry, &item, message, context)
            .is_some())
    }

    /// Starts waiting works while slots are free, oldest first, and marks the rest as planned.
    pub(super) fn start_waiting_lanes(&self, registry: &Registry, bot_id: &BotId) {
        let waiting = |state: &LaneState| state.queued && !state.running;
        if !self.runtime.parallel_lanes(bot_id).iter().any(waiting)
            || !matches!(self.store.get_bot(bot_id), Ok(Some(bot)) if !bot.paused)
        {
            return;
        }
        let _order = lock(&self.lane_order);
        let lanes = self.runtime.parallel_lanes(bot_id);
        let busy = lanes
            .iter()
            .filter(|state| self.is_busy(state.session_id))
            .count();
        let mut free = MAX_PARALLEL_WORKS.saturating_sub(busy);
        for LaneState {
            session_id, lane, ..
        } in lanes.into_iter().filter(waiting)
        {
            if self
                .lane_item(&lane)
                .is_none_or(|item| !item.status.is_open())
            {
                // Closed by the owner while it waited.
                self.runtime.take_queued_turns(session_id, |_, _| true);
            } else if self.is_busy(session_id) {
                // Being started already.
            } else if free == 0 {
                let reason =
                    format!("Waiting for a free slot ({MAX_PARALLEL_WORKS} works are running)");
                self.set_lane_status(registry, &lane, BotItemStatus::Planned, Some(&reason));
            } else if let Some(claim) = self.claim_turn(session_id, "") {
                free -= 1;
                self.set_lane_status(registry, &lane, BotItemStatus::Working, None);
                self.in_background("bot-lane", move |mgr, reg| mgr.run_queued_turn(reg, claim));
            }
        }
    }

    fn set_lane_status(
        &self,
        registry: &Registry,
        lane: &ParallelLane,
        status: BotItemStatus,
        comment: Option<&str>,
    ) {
        // What its model waits for outside goes on, whatever is said in between.
        let kept = |current| {
            current == status
                || (current == BotItemStatus::Waiting && status == BotItemStatus::Working)
        };
        if self.lane_item(lane).is_some_and(|item| kept(item.status)) {
            return;
        }
        self.update_lane_item(
            registry,
            &daemon(),
            &UpdateBotItemParams {
                status: Some(status),
                comment: comment.map(str::to_owned),
                ..item_patch(lane)
            },
        )
        .ok();
    }

    fn update_lane_item(
        &self,
        registry: &Registry,
        actor: &BotItemActor,
        patch: &UpdateBotItemParams,
    ) -> io::Result<BotItem> {
        let item = self
            .items
            .update_item(patch, actor, now_ms())
            .inspect_err(|err| {
                tracing::warn!(
                    item_uid = %patch.item_id,
                    kind = ?err.kind(),
                    "parallel work item was not updated"
                );
            })?;
        registry.notify_orch();
        Ok(item)
    }

    /// Answer of the turn `session_id` just finished, read before another turn can add rows.
    pub(super) fn lane_answer(&self, session_id: SessionId) -> Option<String> {
        self.journal
            .recent_conversation_excerpt(session_id, 0, None, 1)
            .ok()?
            .pop()
            .filter(|row| row.kind == JournalItemKind::Assistant)
            .map(|row| row.text.trim().to_owned())
            .filter(|text| !text.is_empty() && !krill_proto::bots::is_quiet_reply(text))
    }

    /// Records what a work's turn said on its item and in Home, and closes the item once nothing
    /// is left to run.
    ///
    /// A canceled item (stopped or merged away) reports nothing more. One already marked done, for
    /// example by the model itself, still delivers its answer. An item whose workers still run
    /// stays open: they are linked to it, so their report wakes Home, which closes it.
    pub(super) fn finish_lane_turn(
        &self,
        registry: &Registry,
        session_id: SessionId,
        lane: &ParallelLane,
        outcome: Result<Option<String>, String>,
    ) {
        let workers = running_helper_dispatches(registry, session_id);
        let _order = lock(&self.lane_order);
        let Some(item) = self.lane_item(lane) else {
            return;
        };
        let open = item.status.is_open();
        if item.status == BotItemStatus::Canceled || (!open && !matches!(outcome, Ok(Some(_)))) {
            return;
        }
        if open {
            for worker in &workers {
                let link = BotItemLink::Dispatch(worker.clone());
                self.items
                    .add_link(&item.uid, &link, &daemon(), now_ms())
                    .ok();
            }
        }
        let settled =
            open && workers.is_empty() && !self.has_work(session_id) && !kept_open_by_model(&item);
        let failed = outcome.is_err();
        let (actor, status, text) = match outcome {
            Ok(answer) => (
                BotItemActor::Bot {
                    bot_id: item.owner_bot_id.clone(),
                    session_id: Some(session_id),
                },
                settled.then_some(BotItemStatus::Done),
                answer.unwrap_or_default(),
            ),
            Err(error) => (daemon(), Some(BotItemStatus::NeedsYou), error),
        };
        let done = status == Some(BotItemStatus::Done);
        let updated = self.update_lane_item(
            registry,
            &actor,
            &UpdateBotItemParams {
                status,
                comment: (!text.is_empty())
                    .then(|| clamp_utf8_bytes(&text, BOT_ITEM_COMMENT_MAX_BYTES).to_owned()),
                close_note: (done && !text.is_empty()).then(|| one_line(&text, SUMMARY_CHARS)),
                ..item_patch(lane)
            },
        );
        if !text.is_empty()
            && let Some(home) = self.runtime.home_session(&item.owner_bot_id)
        {
            self.append_item_row(
                home,
                "result",
                &item.uid,
                JournalItemInput {
                    title: item.title.clone(),
                    text: format!("**#{} {}**\n\n{text}", item.number, item.title),
                    is_error: failed,
                    ..blank_row(JournalItemKind::Assistant)
                },
            );
        }
        if failed && let Ok(item) = updated {
            self.notify_bot_item_needs_you_push(registry, &item, now_ms());
            self.on_delegation_item_needs_you(registry, &item, Some(&text));
        } else if done && let Ok(item) = updated {
            self.on_delegation_item_completed(registry, &item, (!text.is_empty()).then_some(&text));
        }
    }

    /// Turns a prompt a work is blocked on into a question on its item. The owner answers on the
    /// item ([`Self::answer_lane`]) or in the work's own chat.
    pub(super) fn ask_for_lane(
        &self,
        registry: &Registry,
        lane: &ParallelLane,
        prompt: &StructuredPendingPrompt,
    ) {
        let question = [prompt.title.trim(), prompt.text.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let options = if is_permission(prompt) {
            vec![ALLOW.to_owned(), DENY.to_owned()]
        } else {
            prompt.options.iter().map(|o| o.label.clone()).collect()
        };
        if let Ok(item) = self.update_lane_item(
            registry,
            &daemon(),
            &UpdateBotItemParams {
                status: Some(BotItemStatus::NeedsYou),
                decisions: vec![BotItemDecision {
                    question: clamp_utf8_bytes(&question, BOT_ITEM_COMMENT_MAX_BYTES).to_owned(),
                    options,
                    recommended: None,
                    multi: prompt.multi_select,
                }],
                ..item_patch(lane)
            },
        ) {
            self.on_delegation_item_needs_you(
                registry,
                &item,
                (!question.is_empty()).then_some(&question),
            );
        }
    }

    /// Passes the owner's answer on an item to its work: to the prompt it is blocked on, or as its
    /// next message.
    pub(super) fn answer_lane(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        lane_sid: SessionId,
        message: &str,
        answer: &str,
    ) {
        let answered = self
            .structured
            .pending_prompt(lane_sid)
            .is_some_and(|prompt| self.answer_prompt(lane_sid, &prompt, answer).is_ok());
        if !answered {
            self.send_to_lane(registry, bot, lane_sid, message, None, false);
            self.start_waiting_lanes(registry, &bot.id);
        }
    }

    /// `answer` is an option label, several joined by ", ", either with " — " and a note, or free
    /// text (`items::AnswerItemOutcome::answer_summary`). Only the exact label approves.
    fn answer_prompt(
        &self,
        lane_sid: SessionId,
        prompt: &StructuredPendingPrompt,
        answer: &str,
    ) -> io::Result<()> {
        let choice = answer.split(" — ").next().unwrap_or(answer).trim();
        let picked: Vec<String> = prompt
            .options
            .iter()
            .map(|option| option.label.clone())
            .filter(|label| label == choice || choice.split(", ").any(|part| part == label))
            .collect();
        self.structured.respond_prompt(
            lane_sid,
            &prompt.request_id,
            !is_permission(prompt) || choice == ALLOW,
            Some(answer),
            &picked,
        )
    }

    /// The owner answered a work's prompt in its own chat, so its item no longer waits for them.
    pub(super) fn lane_prompt_answered(&self, registry: &Registry, session_id: SessionId) {
        if let Some(lane) = self.runtime.parallel_lane(session_id) {
            self.set_lane_status(registry, &lane, BotItemStatus::Working, None);
        }
    }

    /// Closes a work's item with `note` and interrupts its turn. Returns the messages that were
    /// still waiting in it.
    pub(super) fn stop_lane(
        &self,
        registry: &Registry,
        lane_sid: SessionId,
        actor: &BotItemActor,
        note: &str,
    ) -> io::Result<(BotItem, Vec<String>)> {
        let lane = self
            .runtime
            .parallel_lane(lane_sid)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not a parallel work"))?;
        let (item, unsent) = {
            let _order = lock(&self.lane_order);
            // Closed before the interrupt, so the cut turn is not reported as a failure.
            let item = self.update_lane_item(
                registry,
                actor,
                &UpdateBotItemParams {
                    status: Some(BotItemStatus::Canceled),
                    close_note: Some(note.to_owned()),
                    ..item_patch(&lane)
                },
            )?;
            self.on_delegation_item_canceled(registry, &item, Some(note));
            (item, self.runtime.take_queued_turns(lane_sid, |_, _| true))
        };
        self.interrupt_turn(lane_sid);
        self.start_waiting_lanes(registry, &item.owner_bot_id);
        Ok((item, unsent))
    }

    /// Stops the work of `session_id` when it is an open one; `None` for any other session.
    pub(crate) fn stop_open_lane(
        &self,
        registry: &Registry,
        session_id: SessionId,
    ) -> Option<io::Result<()>> {
        let lane = self.runtime.parallel_lane(session_id)?;
        self.lane_item(&lane).filter(|i| i.status.is_open())?;
        let stopped = self.stop_lane(registry, session_id, &owner(), STOPPED);
        Some(stopped.map(|_| ()))
    }

    /// Closes the item of a work whose session is about to be removed and cancels any active
    /// delegations targeting it.
    pub(super) fn cancel_removed_lane(&self, session_id: SessionId) {
        if let Some(lane) = self.runtime.parallel_lane(session_id)
            && let Some(registry) = self.registry_weak().upgrade()
        {
            if let Some(item) = self.lane_item(&lane).filter(|i| i.status.is_open()) {
                self.set_lane_status(&registry, &lane, BotItemStatus::Canceled, None);
                self.on_delegation_item_canceled(&registry, &item, Some("parallel work removed"));
            }
            self.on_delegation_session_canceled(&registry, session_id, "parallel work removed");
        }
    }

    /// After a restart: a work whose turn was cut off asks the owner instead of running it again,
    /// because what it already did is unknown. Messages that never ran are started by the tick, and
    /// orchestration workers outlive the restart.
    pub(super) fn report_cut_lanes(&self, registry: &Registry, boot_ms: u64) {
        for bot in self.store.list_bots().unwrap_or_default() {
            for state in self.runtime.parallel_lanes(&bot.id) {
                let cut = !self.has_work(state.session_id)
                    && self.lane_item(&state.lane).is_some_and(|item| {
                        item.status == BotItemStatus::Working
                            && item.updated_at_ms < boot_ms
                            && super::workroom::extract_dispatch_id(&item).is_none()
                    });
                if cut {
                    self.finish_lane_turn(
                        registry,
                        state.session_id,
                        &state.lane,
                        Err("Krill restarted while this was running".to_owned()),
                    );
                }
            }
        }
    }

    // ---------- helpers ----------

    /// Shows a message the owner sent in `chat` that a work is going to answer.
    fn show_owner_message(&self, chat: SessionId, path: &str, item_uid: &str, message: &str) {
        self.append_item_row(
            chat,
            path,
            item_uid,
            JournalItemInput {
                text: message.to_owned(),
                ..blank_row(JournalItemKind::User)
            },
        );
    }

    /// Adds a row that belongs to an item. `path` tells clients how it got there.
    fn append_item_row(
        &self,
        session_id: SessionId,
        path: &str,
        item_uid: &str,
        row: JournalItemInput,
    ) {
        let key = self.next_submission_id(session_id, 0, now_ms());
        self.append_row(
            session_id,
            JournalItemInput {
                item_key: format!("item:{item_uid}:{key}"),
                tool_name: format!("{CHAT_ITEM_ROW_PREFIX}{path}"),
                tool_id: item_uid.to_owned(),
                ..row
            },
        );
    }

    fn append_row(&self, session_id: SessionId, mut row: JournalItemInput) {
        row.fence = self
            .journal
            .get_session(session_id)
            .ok()
            .flatten()
            .map_or(1, |rec| rec.runtime_fence);
        self.journal.append_item(session_id, &row, now_ms()).ok();
        crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
    }

    /// Runs `work` on its own thread. Whatever it owns is released when it ends or cannot start.
    pub(super) fn in_background(
        &self,
        name: &str,
        work: impl FnOnce(&Self, &Registry) + Send + 'static,
    ) {
        let Some(manager) = self.self_weak.get().cloned() else {
            return;
        };
        let registry = self.registry_weak();
        std::thread::Builder::new()
            .name(name.to_owned())
            .stack_size(512 * 1024)
            .spawn(move || {
                let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let (Some(manager), Some(registry)) = (manager.upgrade(), registry.upgrade())
                    {
                        work(&manager, &registry);
                    }
                }));
                if done.is_err() {
                    tracing::error!("bot background thread panicked; isolated");
                }
            })
            .ok();
    }
}

fn owner() -> BotItemActor {
    BotItemActor::Owner { device: None }
}

fn daemon() -> BotItemActor {
    BotItemActor::System {
        reason: "parallel-work".to_owned(),
    }
}

fn is_permission(prompt: &StructuredPendingPrompt) -> bool {
    !prompt.kind.eq_ignore_ascii_case("question")
}

/// `true` while the work's own model keeps the item open: for something outside, which the daemon
/// never sets, or for a question that is not one of the daemon's.
fn kept_open_by_model(item: &BotItem) -> bool {
    let asked = format!("status -> {}", BotItemStatus::NeedsYou.as_str());
    let last_ask = item.events.iter().rev().find(|event| event.text == asked);
    let by_model = last_ask.is_some_and(|event| matches!(event.actor, BotItemActor::Bot { .. }));
    item.status == BotItemStatus::Waiting || (item.status == BotItemStatus::NeedsYou && by_model)
}

fn item_patch(lane: &ParallelLane) -> UpdateBotItemParams {
    UpdateBotItemParams {
        item_id: lane.item_uid.clone(),
        title: None,
        description: None,
        done_means: None,
        close_note: None,
        status: None,
        comment: None,
        decisions: Vec::new(),
        snoozed_until_ms: FieldPatch::Unchanged,
        waiting_reason: None,
    }
}

fn blank_row(kind: JournalItemKind) -> JournalItemInput {
    JournalItemInput {
        item_key: String::new(),
        turn_id: String::new(),
        fence: 1,
        kind,
        text: String::new(),
        title: String::new(),
        tool_name: String::new(),
        tool_id: String::new(),
        file_path: String::new(),
        is_error: false,
        multi_select: false,
        options: Vec::new(),
        meta_json: "{}".to_owned(),
    }
}

fn one_line(text: &str, max_chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    title_gen::truncate_title_to_limit(&line, max_chars)
}

/// What a new work is told besides the owner's own words: the resolved request, the last few Home
/// messages and how to report. The persona and memory come with the session's launch preamble.
fn lane_seed(item: &BotItem, work: &NewWork<'_>, recent: &[(bool, String)]) -> String {
    let start = recent.len().saturating_sub(SEED_LINES);
    let lines: Vec<String> = recent
        .iter()
        .skip(start)
        .map(|(owner, text)| {
            let who = if *owner { "Owner" } else { "You" };
            format!("{who}: {}", one_line(text, SEED_LINE_CHARS))
        })
        .collect();
    let files = if work.writes {
        "Another session may be open in this folder. Change only the files this request needs."
    } else {
        "This is a read-only request. Do not change files in this folder."
    };
    let number = item.number;
    format!(
        "[Krill: parallel work #{number}]\n\
Your main chat with the owner is still busy, so this session handles one message on its own.\n\
Request: {}\n\n\
Recent main chat, for context only. Do not answer it here:\n{}\n\n\
- Answer only this request, in the owner's language. Its subject may be a guess from the chat; \
the owner's own words at the end decide.\n\
- Your last message is posted to the main chat as the result, so make it complete by itself.\n\
- {files}\n\
- Item #{number} already tracks this request, so do not add another. Workers you start keep it \
open; leave nothing else running when you finish.\n\
- If you cannot go on without the owner, update item #{number} to needs-you with one question and \
its options, then stop.\n\
[End of context]",
        work.brief,
        fence_quoted_text(&lines.join("\n"))
    )
}
