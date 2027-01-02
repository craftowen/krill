//! Claims, starts and stops the turns of structured chats, one at a time per session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use krill_proto::SessionId;
use krill_proto::bots::{BotEngineMode, BotItemStatus, BotSessionLifecycle, FieldPatch};

use super::blank_row;
use crate::bots::journal::{JournalItemInput, JournalItemKind};
use crate::bots::{BotsManager, MidTurn, PromptOrigin, now_ms};
use crate::registry::Registry;
use crate::session::lock;

/// Claims the next turn of a session while its CLI wakes up, which can take seconds. The session
/// counts as busy until this is dropped, which happens just before the prompt is written.
pub(crate) struct TurnClaim {
    starting: Arc<Mutex<HashMap<SessionId, String>>>,
    pub session_id: SessionId,
}

impl Drop for TurnClaim {
    fn drop(&mut self) {
        lock(&self.starting).remove(&self.session_id);
    }
}

impl BotsManager {
    /// `true` while a turn of `session_id` runs or is being started.
    pub(crate) fn is_busy(&self, session_id: SessionId) -> bool {
        lock(&self.starting_turns).contains_key(&session_id)
            || self.runtime.turn_running(session_id)
    }

    /// `true` while the session runs or still has a message to run.
    pub(crate) fn has_work(&self, session_id: SessionId) -> bool {
        self.is_busy(session_id) || self.runtime.has_queued_turns(session_id)
    }

    /// `None` while the session has a turn running or starting.
    pub(crate) fn claim_turn(&self, session_id: SessionId, prompt: &str) -> Option<TurnClaim> {
        let mut starting = lock(&self.starting_turns);
        if starting.contains_key(&session_id) || self.runtime.turn_running(session_id) {
            return None;
        }
        starting.insert(session_id, prompt.to_owned());
        Some(TurnClaim {
            starting: Arc::clone(&self.starting_turns),
            session_id,
        })
    }

    /// Claims a session that has nothing running, starting or waiting.
    pub(super) fn claim_free_session(
        &self,
        session_id: SessionId,
        message: &str,
    ) -> Option<TurnClaim> {
        (!self.runtime.has_queued_turns(session_id))
            .then(|| self.claim_turn(session_id, message))
            .flatten()
    }

    pub(super) fn queue_message(
        &self,
        session_id: SessionId,
        message: &str,
        context: Option<&str>,
    ) -> u64 {
        self.queue_message_with_delegation(session_id, message, context, None)
    }

    pub(super) fn queue_message_with_delegation(
        &self,
        session_id: SessionId,
        message: &str,
        context: Option<&str>,
        delegation_id: Option<&str>,
    ) -> u64 {
        self.runtime.enqueue_structured_turn_with_delegation(
            session_id,
            message.to_owned(),
            context,
            delegation_id,
            None,
            0,
        )
    }

    /// Runs the queue of an idle owner chat. Does nothing for an empty queue or a busy session.
    /// Works go through [`Self::start_waiting_lanes`]; links and groups run their own queues.
    pub(crate) fn resume_queue(&self, session_id: SessionId) {
        if !self.runtime.has_queued_turns(session_id)
            || self.runtime.parallel_lane(session_id).is_some()
            || self.runtime.group_key_for_session(session_id).is_some()
            || !self
                .journal
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some_and(|rec| {
                    rec.link_id.is_none()
                        && rec.engine_mode == BotEngineMode::Structured
                        && matches!(
                            rec.lifecycle,
                            BotSessionLifecycle::AtRest | BotSessionLifecycle::Live
                        )
                })
        {
            return;
        }
        if let Some(claim) = self.claim_turn(session_id, "") {
            self.in_background("bot-queue", move |mgr, reg| mgr.run_queued_turn(reg, claim));
        }
    }

    /// Sends the oldest queued message of the claimed session as its next turn.
    pub(crate) fn run_queued_turn(&self, registry: &Registry, claim: TurnClaim) {
        let sid = claim.session_id;
        let Some(bot) = self
            .runtime
            .bot_for_session(sid)
            .and_then(|bot_id| self.store.get_bot(&bot_id).ok().flatten())
        else {
            return;
        };
        let Some(turn) = self.runtime.pop_next_queued_turn(sid) else {
            return;
        };
        lock(&self.starting_turns).insert(sid, turn.prompt.clone());
        let lane = self.runtime.parallel_lane(sid);
        let owner_chat =
            turn.link_id.is_none() && self.runtime.group_key_for_session(sid).is_none();
        let context: Vec<&str> = [
            lane.as_ref().and_then(|lane| lane.seed.as_deref()),
            turn.context.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        let lane_item = lane.as_ref().and_then(|l| self.lane_item(l));
        let lane_item_uid = lane_item.as_ref().map(|i| i.uid.clone());
        let lane_item_number = lane_item
            .as_ref()
            .and_then(|i| u32::try_from(i.number).ok());
        let delegation_id = turn.delegation_id.clone();
        let mut claim = Some(claim);
        let mut on_bound = |bound_sid: SessionId, bound_seq: u64| {
            claim = None;
            if let Some(ref dlg_id) = delegation_id {
                self.bind_delegation_target(
                    registry,
                    dlg_id,
                    bound_sid,
                    Some(bound_seq),
                    lane_item_uid.clone(),
                    lane_item_number,
                    false,
                );
            }
        };
        let mut on_rollback = |_rb_sid: SessionId, _rb_seq: u64| {
            if let Some(ref dlg_id) = delegation_id {
                self.fail_delegation(registry, dlg_id, "delegated turn dispatch failed");
            }
        };
        let sent = self.deliver_prompt_structured_with_context_and_hooks(
            registry,
            &bot,
            sid,
            &turn.prompt,
            Some(&context.join("\n\n")),
            MidTurn::Queue,
            turn.link_id,
            turn.mail_hop,
            PromptOrigin::NonOwner,
            turn.delegation_id.as_deref(),
            Some(&mut on_bound),
            Some(&mut on_rollback),
        );
        let failed = sent.err().map(|err| err.message());
        if let Some(error) = failed.as_deref()
            && let Some(ref dlg_id) = turn.delegation_id
        {
            self.fail_delegation(registry, dlg_id, error);
        }
        if let Some(error) = failed.as_deref()
            && owner_chat
        {
            self.show_unsent(sid, &turn.prompt, error);
        }
        if let Some(lane) = lane {
            if let Some(error) = failed {
                self.finish_lane_turn(registry, sid, &lane, Err(error));
                drop(claim);
                self.start_waiting_lanes(registry, &bot.id);
                return;
            }
            if lane.seed.is_some() {
                self.runtime.edit_parallel_lane(sid, |lane| {
                    if let Some(lane) = lane {
                        lane.seed = None;
                    }
                });
            }
            // The owner may have stopped the work while its CLI was waking up.
            if self
                .lane_item(&lane)
                .is_none_or(|item| item.status == BotItemStatus::Canceled)
            {
                self.interrupt_turn(sid);
            }
        } else if failed.is_some() && owner_chat {
            drop(claim);
            self.resume_queue(sid);
        }
    }

    /// Keeps a queued message visible in its chat when it could not be sent.
    fn show_unsent(&self, session_id: SessionId, prompt: &str, error: &str) {
        let ts = now_ms();
        let shown = self
            .journal
            .recent_conversation_excerpt(session_id, 0, None, 1)
            .unwrap_or_default()
            .iter()
            .any(|row| row.kind == JournalItemKind::User && row.text == prompt);
        if !shown {
            self.append_row(
                session_id,
                JournalItemInput {
                    item_key: format!("unsent:{}", self.next_submission_id(session_id, 0, ts)),
                    text: prompt.to_owned(),
                    ..blank_row(JournalItemKind::User)
                },
            );
        }
        self.journal
            .update_session_lifecycle(
                session_id,
                None,
                BotSessionLifecycle::AtRest,
                FieldPatch::Set(error.to_owned()),
                ts,
            )
            .ok();
        crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
    }

    pub(super) fn interrupt_turn(&self, session_id: SessionId) {
        if let Some(driver) = self.structured.driver(session_id) {
            driver.interrupt().ok();
        }
    }
}
