//! Puts an owner message where it belongs, and moves it when that was wrong.

use std::sync::Arc;
use std::time::Instant;

use krill_proto::SessionId;
use krill_proto::bots::{
    BotConfig, BotEngineMode, BotId, BotItem, BotItemActor, BotItemRerouteMode,
    BotItemRerouteResult, BotSessionKind,
};

use super::turns::TurnClaim;
use super::{NewWork, STOPPED, owner};
use crate::bots::journal::{JournalItemKind, JournalSessionRecord};
use crate::bots::router::{self, ActiveWork, RouteRequest, TurnRoute, TurnRouter as _};
use crate::bots::runtime::BotStartError;
use crate::bots::{BotsManager, MidTurn, PromptOrigin, now_ms, workroom};
use crate::registry::Registry;
use crate::session::lock;

/// Where a delegated message was placed after running through the target bot's parallel router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DelegationPlacement {
    pub session_id: SessionId,
    pub item_uid: Option<String>,
    pub item_number: Option<u32>,
}

impl BotsManager {
    /// Takes an owner message for a structured session. A free session runs it at once. In a busy
    /// Home [`router`] decides, so a message never waits for a turn it has nothing to do with.
    pub(crate) fn take_owner_message(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session: &JournalSessionRecord,
        message: &str,
    ) -> Result<(), BotStartError> {
        self.take_routed_message(
            registry,
            bot,
            session,
            message,
            None,
            PromptOrigin::Owner,
            None,
        )
        .map(|_| ())
    }

    /// Routes a delegated task through the target bot's structured Home placement router while
    /// keeping `message` clean for routing classification and attaching `context_prefix` only to
    /// the model payload. Binds `delegation_id` before any turn begins, queues, or spawns a lane.
    pub(crate) fn take_delegated_message(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session: &JournalSessionRecord,
        message: &str,
        context_prefix: &str,
        delegation_id: &str,
    ) -> Result<DelegationPlacement, BotStartError> {
        self.take_routed_message(
            registry,
            bot,
            session,
            message,
            Some(context_prefix),
            PromptOrigin::NonOwner,
            Some(delegation_id),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "routed placement with optional delegation binding"
    )]
    fn take_routed_message(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session: &JournalSessionRecord,
        message: &str,
        model_context_prefix: Option<&str>,
        origin: PromptOrigin,
        delegation_id: Option<&str>,
    ) -> Result<DelegationPlacement, BotStartError> {
        let sid = session.session_id;
        let home_placement = DelegationPlacement {
            session_id: sid,
            item_uid: None,
            item_number: None,
        };
        if message.starts_with('/') {
            let mut on_bound = |bound_sid: SessionId, bound_seq: u64| {
                if let Some(dlg_id) = delegation_id {
                    self.bind_delegation_target(
                        registry,
                        dlg_id,
                        bound_sid,
                        Some(bound_seq),
                        None,
                        None,
                        false,
                    );
                }
            };
            let mut on_rollback = |_rb_sid: SessionId, _rb_seq: u64| {
                if let Some(dlg_id) = delegation_id {
                    self.fail_delegation(registry, dlg_id, "delegated turn dispatch failed");
                }
            };
            self.run_routed_message(
                registry,
                bot,
                sid,
                message,
                model_context_prefix,
                MidTurn::Queue,
                origin,
                delegation_id,
                Some(&mut on_bound),
                Some(&mut on_rollback),
            )?;
            return Ok(home_placement);
        }
        if self.runtime.parallel_lane(sid).is_some() {
            let item = self
                .runtime
                .parallel_lane(sid)
                .and_then(|lane| self.lane_item(&lane));
            let item_uid = item.as_ref().map(|i| i.uid.clone());
            let item_number = item.as_ref().and_then(|i| u32::try_from(i.number).ok());
            if let Some(dlg_id) = delegation_id {
                self.bind_delegation_target(
                    registry,
                    dlg_id,
                    sid,
                    None,
                    item_uid.clone(),
                    item_number,
                    false,
                );
            }
            self.send_to_lane_with_delegation(
                registry,
                bot,
                sid,
                message,
                model_context_prefix,
                delegation_id,
                false,
            );
            self.start_waiting_lanes(registry, &bot.id);
            return Ok(DelegationPlacement {
                session_id: sid,
                item_uid,
                item_number,
            });
        }
        let routed = session.kind == BotSessionKind::Home
            && session.link_id.is_none()
            && !is_notice(message);
        if !(routed && self.has_open_lane(&bot.id))
            && let Some(claim) = self.claim_free_session(sid, message)
        {
            self.run_claimed_message(
                registry,
                bot,
                claim,
                message,
                model_context_prefix,
                origin,
                delegation_id,
            )?;
            return Ok(home_placement);
        }

        let mut unclear = None;
        if routed {
            let request = self.route_request(bot, session, message);
            let route = router::RuleRouter.route(&request);
            unclear = route.is_none().then_some(request);
            if let Some(route) = route
                && let Some(placed) = self.follow_route_with_context(
                    registry,
                    bot,
                    session,
                    message,
                    model_context_prefix,
                    route,
                    origin,
                    delegation_id,
                )
            {
                return Ok(placed);
            }
            if let Some(claim) = self.claim_free_session(sid, message) {
                self.run_claimed_message(
                    registry,
                    bot,
                    claim,
                    message,
                    model_context_prefix,
                    origin,
                    delegation_id,
                )?;
                return Ok(home_placement);
            }
        }
        if origin == PromptOrigin::Owner {
            self.journal
                .set_last_owner_message_at_ms(sid, now_ms())
                .ok();
        }
        let seq =
            self.queue_message_with_delegation(sid, message, model_context_prefix, delegation_id);
        if let Some(dlg_id) = delegation_id {
            self.bind_delegation_target(registry, dlg_id, sid, Some(seq), None, None, false);
        }
        if let Some(request) = unclear {
            self.judge_in_background(bot, session, seq, request, model_context_prefix);
        }
        self.resume_queue(sid);
        Ok(home_placement)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "claimed turn dispatch with optional delegation"
    )]
    fn run_claimed_message(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        claim: TurnClaim,
        message: &str,
        model_context_prefix: Option<&str>,
        origin: PromptOrigin,
        delegation_id: Option<&str>,
    ) -> Result<(), BotStartError> {
        let sid = claim.session_id;
        let mut claim = Some(claim);
        let mut on_bound = |bound_sid: SessionId, bound_seq: u64| {
            claim = None;
            if let Some(dlg_id) = delegation_id {
                self.bind_delegation_target(
                    registry,
                    dlg_id,
                    bound_sid,
                    Some(bound_seq),
                    None,
                    None,
                    false,
                );
            }
        };
        let mut on_rollback = |_rb_sid: SessionId, _rb_seq: u64| {
            if let Some(dlg_id) = delegation_id {
                self.fail_delegation(registry, dlg_id, "delegated turn dispatch failed");
            }
        };
        let sent = self.run_routed_message(
            registry,
            bot,
            sid,
            message,
            model_context_prefix,
            MidTurn::Queue,
            origin,
            delegation_id,
            Some(&mut on_bound),
            Some(&mut on_rollback),
        );
        if sent.is_err() {
            drop(claim);
            self.resume_queue(sid);
        }
        sent
    }

    fn run_owner_message(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        message: &str,
        mid_turn: MidTurn,
        on_started: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<(), BotStartError> {
        self.run_routed_message(
            registry,
            bot,
            session_id,
            message,
            None,
            mid_turn,
            PromptOrigin::Owner,
            None,
            on_started,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared placement dispatch for owner and delegated prompts"
    )]
    fn run_routed_message(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        session_id: SessionId,
        message: &str,
        model_context_prefix: Option<&str>,
        mid_turn: MidTurn,
        origin: PromptOrigin,
        delegation_id: Option<&str>,
        on_started: Option<&mut dyn FnMut(SessionId, u64)>,
        on_rollback: Option<&mut dyn FnMut(SessionId, u64)>,
    ) -> Result<(), BotStartError> {
        self.deliver_prompt_structured_with_context_and_hooks(
            registry,
            bot,
            session_id,
            message,
            model_context_prefix,
            mid_turn,
            None,
            0,
            origin,
            delegation_id,
            on_started,
            on_rollback,
        )
        .map(|_| ())
    }

    fn has_open_lane(&self, bot_id: &BotId) -> bool {
        self.runtime
            .parallel_lanes(bot_id)
            .iter()
            .any(|state| self.has_work(state.session_id))
    }

    fn route_request(
        &self,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        message: &str,
    ) -> RouteRequest {
        let sid = home.session_id;
        let starting = lock(&self.starting_turns)
            .get(&sid)
            .filter(|p| !p.trim().is_empty())
            .cloned();
        let mut recent = self.recent_home_messages(home);
        if let Some(prompt) = starting.as_ref()
            && !recent.iter().any(|(owner, text)| *owner && text == prompt)
        {
            recent.push((true, prompt.clone()));
        }
        let mut active = Vec::new();
        if lock(&self.starting_turns).contains_key(&sid) || self.runtime.turn_running(sid) {
            let mut told: Vec<String> = starting.into_iter().collect();
            for prompt in self.runtime.prompts_in_progress(sid) {
                if !prompt.trim().is_empty() && !told.contains(&prompt) {
                    told.push(prompt);
                }
            }
            active.push(ActiveWork {
                item_id: None,
                number: 0,
                writes: told.first().is_some_and(|opened| router::may_write(opened))
                    || told.iter().any(|message| router::orders_write(message)),
                about: told.join("\n"),
                cwd: home.cwd.clone(),
            });
        }
        for state in self.runtime.parallel_lanes(&home.bot_id) {
            if let Some(item) = self.lane_item(&state.lane)
                && (self.has_work(state.session_id)
                    || router::is_addressed_to(message, item.number))
            {
                active.push(ActiveWork {
                    number: item.number,
                    about: format!("{}\n{}", item.title, item.description.unwrap_or_default()),
                    item_id: Some(item.uid),
                    writes: state.lane.writes,
                    cwd: state.cwd,
                });
            }
        }
        RouteRequest {
            message: message.to_owned(),
            cwd: home.cwd.clone(),
            has_workspace: bot
                .workspace
                .as_deref()
                .is_some_and(|w| !w.trim().is_empty()),
            active,
            recent,
        }
    }

    /// Latest Home messages, oldest first; `true` marks the owner's. Daemon notices are left out.
    pub(super) fn recent_home_messages(&self, home: &JournalSessionRecord) -> Vec<(bool, String)> {
        self.journal
            .recent_conversation_excerpt(home.session_id, home.context_boundary_seq, None, 12)
            .unwrap_or_default()
            .into_iter()
            .filter(|row| !is_notice(&row.text) && !row.text.trim().is_empty())
            .map(|row| (row.kind == JournalItemKind::User, row.text))
            .collect()
    }

    /// Puts `message` where `route` says, or behind a work that writes the same folder. `None`
    /// leaves it to Home.
    #[expect(
        clippy::too_many_arguments,
        reason = "shared placement route execution with optional model context prefix and delegation"
    )]
    pub(in crate::bots) fn follow_route_with_context(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        message: &str,
        model_context_prefix: Option<&str>,
        route: TurnRoute,
        origin: PromptOrigin,
        delegation_id: Option<&str>,
    ) -> Option<DelegationPlacement> {
        // One at a time, against what runs right now: two writers must not both find the folder free.
        let _order = lock(&self.route_order);
        let route = router::serialize_writes(route, &self.route_request(bot, home, message));
        let sid = home.session_id;
        let show = |path: &str, item_uid: &str| {
            if origin == PromptOrigin::Owner {
                self.journal
                    .set_last_owner_message_at_ms(sid, now_ms())
                    .ok();
            }
            self.show_owner_message(sid, path, item_uid, message);
        };
        let (item_id, join, stop) = match route {
            TurnRoute::SteerActive { item_id, stop } => (item_id, true, stop),
            TurnRoute::QueueAfter { item_id } => (item_id, false, false),
            TurnRoute::SpawnParallel {
                title,
                resolved_brief,
                write_intent,
            } if self.is_busy(sid) => {
                let work = NewWork {
                    message,
                    title: &title,
                    brief: &resolved_brief,
                    writes: write_intent,
                };
                let Ok(item) = self.open_lane_with_context(
                    registry,
                    bot,
                    home,
                    None,
                    &work,
                    model_context_prefix,
                    delegation_id,
                ) else {
                    tracing::warn!(
                        session = sid.0,
                        "no parallel work was opened; Home takes it"
                    );
                    return None;
                };
                let lane_sid = self.lane_of(&bot.id, &item.uid).unwrap_or(sid);
                show("parallel", &item.uid);
                self.start_waiting_lanes(registry, &bot.id);
                return Some(DelegationPlacement {
                    session_id: lane_sid,
                    item_uid: Some(item.uid),
                    item_number: u32::try_from(item.number).ok(),
                });
            }
            TurnRoute::SpawnParallel { .. } | TurnRoute::DirectHomeQueue => return None,
        };
        let Some(uid) = item_id else {
            let mid_turn = if stop {
                MidTurn::Interrupt
            } else {
                MidTurn::Join
            };
            let mut on_bound = |bound_sid: SessionId, bound_seq: u64| {
                if let Some(dlg_id) = delegation_id {
                    self.bind_delegation_target(
                        registry,
                        dlg_id,
                        bound_sid,
                        Some(bound_seq),
                        None,
                        None,
                        false,
                    );
                }
            };
            let mut on_rollback = |_rb_sid: SessionId, _rb_seq: u64| {
                if let Some(dlg_id) = delegation_id {
                    self.fail_delegation(registry, dlg_id, "delegated turn dispatch failed");
                }
            };
            return (join
                && self.runtime.turn_running(sid)
                && self
                    .run_routed_message(
                        registry,
                        bot,
                        sid,
                        message,
                        model_context_prefix,
                        mid_turn,
                        origin,
                        delegation_id,
                        Some(&mut on_bound),
                        Some(&mut on_rollback),
                    )
                    .is_ok())
            .then_some(DelegationPlacement {
                session_id: sid,
                item_uid: None,
                item_number: None,
            });
        };
        let lane_sid = self.lane_of(&bot.id, &uid)?;
        let item_number = self
            .items
            .get_item(&uid)
            .ok()
            .flatten()
            .and_then(|i| u32::try_from(i.number).ok());
        if stop && self.has_work(lane_sid) {
            if self
                .stop_lane(registry, lane_sid, &owner(), STOPPED)
                .is_err()
            {
                return None;
            }
            show("steer", &uid);
            // A plain stop order (`stop: true`) has already stopped the lane work above; bind and
            // complete the delegation immediately so it never drops and sticks in `Running`.
            if let Some(dlg_id) = delegation_id {
                self.rebind_delegation_target(
                    registry,
                    dlg_id,
                    lane_sid,
                    None,
                    Some(uid.clone()),
                    item_number,
                );
                let summary = match item_number {
                    Some(n) => format!("Stopped item #{n} ({STOPPED})"),
                    None => format!("Stopped work ({STOPPED})"),
                };
                self.complete_delegation(registry, dlg_id, &summary);
            }
        } else {
            if let Some(dlg_id) = delegation_id {
                self.rebind_delegation_target(
                    registry,
                    dlg_id,
                    lane_sid,
                    None,
                    Some(uid.clone()),
                    item_number,
                );
            }
            show(if join { "steer" } else { "queue" }, &uid);
            self.send_to_lane_with_delegation(
                registry,
                bot,
                lane_sid,
                message,
                model_context_prefix,
                delegation_id,
                join,
            );
            self.runtime.edit_parallel_lane(lane_sid, |lane| {
                if let Some(lane) = lane {
                    lane.last_routed = Some(message.to_owned());
                }
            });
            self.start_waiting_lanes(registry, &bot.id);
        }
        Some(DelegationPlacement {
            session_id: lane_sid,
            item_uid: Some(uid),
            item_number,
        })
    }

    /// Gives a message the rules could not place a second look while it waits on the Home queue.
    fn judge_in_background(
        &self,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        seq: u64,
        request: RouteRequest,
        model_context_prefix: Option<&str>,
    ) {
        let router = self.model_router(&home.provider);
        let (bot, home) = (bot.clone(), home.clone());
        let context_owned = model_context_prefix.map(ToOwned::to_owned);
        self.in_background("bot-route", move |mgr, reg| {
            let asked = Instant::now();
            let Some(route) = router
                .route(&request)
                .filter(|_| asked.elapsed() <= router::JUDGE_TIMEOUT)
            else {
                return;
            };
            // Both mean the Home queue, where the message already has its place.
            if matches!(
                route,
                TurnRoute::DirectHomeQueue | TurnRoute::QueueAfter { item_id: None }
            ) {
                return;
            }
            let sid = home.session_id;
            // Empty once Home got to the message first.
            for turn in mgr
                .runtime
                .take_queued_turns_full(sid, |queued, _| queued == seq)
            {
                let effective_context = turn.context.as_deref().or(context_owned.as_deref());
                let origin = if effective_context.is_some() {
                    PromptOrigin::NonOwner
                } else {
                    PromptOrigin::Owner
                };
                if mgr
                    .follow_route_with_context(
                        reg,
                        &bot,
                        &home,
                        &turn.prompt,
                        effective_context,
                        route.clone(),
                        origin,
                        turn.delegation_id.as_deref(),
                    )
                    .is_none()
                {
                    let new_seq = mgr.queue_message_with_delegation(
                        sid,
                        &turn.prompt,
                        effective_context,
                        turn.delegation_id.as_deref(),
                    );
                    if let Some(ref dlg_id) = turn.delegation_id {
                        mgr.bind_delegation_target(
                            reg,
                            dlg_id,
                            sid,
                            Some(new_seq),
                            None,
                            None,
                            false,
                        );
                    }
                    mgr.resume_queue(sid);
                }
            }
        });
    }

    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "tests swap in a scripted router")
    )]
    fn model_router(&self, provider: &str) -> Arc<dyn router::TurnRouter> {
        #[cfg(test)]
        if let Some(scripted) = lock(&self.turn_router_override).clone() {
            return scripted;
        }
        Arc::new(router::CliRouter {
            agent_id: provider.to_owned(),
        })
    }

    /// Promotes a single queued follow-up prompt matching `prompt.trim()` straight into its own
    /// parallel work, bypassing `serialize_writes`. Restores the queued turn verbatim if
    /// `open_lane` fails so no message is ever lost.
    pub(crate) fn promote_queued_prompt(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: SessionId,
        prompt: &str,
    ) -> krill_proto::bots::BotRpcResponse {
        use krill_proto::bots::{BotQueuedPromptPromoted, BotRpcResponse};

        let belongs = self.runtime.session_belongs_to_bot(session_id, bot_id)
            || self
                .journal
                .get_session(session_id)
                .ok()
                .flatten()
                .is_some_and(|s| &s.bot_id == bot_id);
        if !belongs {
            return BotRpcResponse::Error(format!(
                "session {} is not bound to bot {}",
                session_id.0,
                bot_id.as_str()
            ));
        }
        let target = prompt.trim();
        if target.is_empty() {
            return BotRpcResponse::Error("queued prompt is empty".to_owned());
        }
        let bot = match self.store.get_bot(bot_id) {
            Ok(Some(bot)) => bot,
            Ok(None) => {
                return BotRpcResponse::Error(format!("bot not found: {}", bot_id.as_str()));
            }
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };
        if bot.paused {
            return BotRpcResponse::Error("bot is paused".to_owned());
        }
        let home = match self.journal.get_session(session_id) {
            Ok(Some(rec))
                if rec.engine_mode == BotEngineMode::Structured
                    && rec.kind == BotSessionKind::Home =>
            {
                rec
            }
            Ok(_) => {
                return BotRpcResponse::Error(
                    "the bot's Home chat does not support parallel works".to_owned(),
                );
            }
            Err(err) => return BotRpcResponse::Error(err.to_string()),
        };

        // Canonical lock order: route_order -> lane_order -> starting_turns -> runtime locks.
        let order = lock(&self.route_order);
        let Some((idx, turn)) = self
            .runtime
            .take_first_queued_turn_with_index(session_id, |_, queued| queued.trim() == target)
        else {
            return BotRpcResponse::BotQueuedPromptPromoted(BotQueuedPromptPromoted {
                promoted: false,
                already_started: true,
                item_id: None,
            });
        };

        let conversation = RouteRequest {
            recent: self.recent_home_messages(&home),
            ..RouteRequest::default()
        };
        let (title, brief) = router::resolve_brief(&turn.prompt, conversation.topic().as_deref());
        let work = NewWork {
            message: &turn.prompt,
            title: &title,
            brief: &brief,
            writes: router::write_intent(&turn.prompt),
        };
        let item = match self.open_lane_with_context(
            registry,
            &bot,
            &home,
            None,
            &work,
            turn.context.as_deref(),
            turn.delegation_id.as_deref(),
        ) {
            Ok(item) => item,
            Err(err) => {
                self.runtime.restore_queued_turn(session_id, idx, turn);
                drop(order);
                self.resume_queue(session_id);
                return BotRpcResponse::Error(err.message());
            }
        };
        self.journal
            .set_last_owner_message_at_ms(session_id, now_ms())
            .ok();
        self.show_owner_message(session_id, "parallel", &item.uid, &turn.prompt);
        self.start_waiting_lanes(registry, &bot.id);
        crate::mobile::pwa_rpc::notify_chat_session(session_id.0);
        BotRpcResponse::BotQueuedPromptPromoted(BotQueuedPromptPromoted {
            promoted: true,
            already_started: false,
            item_id: Some(item.uid),
        })
    }

    // ---------- one-tap corrections ----------

    /// Moves a wrongly routed message: a work back into another one or Home, or out into its own.
    pub(crate) fn reroute_item(
        &self,
        registry: &Registry,
        item: BotItem,
        mode: BotItemRerouteMode,
        target_item_id: Option<&str>,
        actor: &BotItemActor,
    ) -> Result<BotItemRerouteResult, String> {
        let bot = self
            .store
            .get_bot(&item.owner_bot_id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("bot not found: {}", item.owner_bot_id.as_str()))?;
        if bot.paused {
            return Ok(refused(item, "bot is paused"));
        }
        let home = self
            .runtime
            .home_session(&bot.id)
            .and_then(|sid| self.journal.get_session(sid).ok().flatten())
            .filter(|rec| rec.engine_mode == BotEngineMode::Structured);
        let Some(home) = home else {
            let reason = "the bot's Home chat does not support parallel works";
            return Ok(refused(item, reason));
        };
        match (mode, self.lane_of(&bot.id, &item.uid)) {
            (BotItemRerouteMode::MergeInto, None) => {
                Ok(refused(item, "item has no parallel work to merge"))
            }
            (BotItemRerouteMode::MergeInto, Some(lane_sid)) => {
                let target = target_item_id
                    .map(|id| workroom::load_item_by_id(&self.items, id))
                    .transpose()?;
                self.merge_lane(registry, &bot, &home, lane_sid, target, actor)
            }
            (BotItemRerouteMode::SplitParallel, lane_sid) => {
                self.split_item(registry, &bot, &home, item, lane_sid)
            }
        }
    }

    fn merge_lane(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        lane_sid: SessionId,
        target: Option<BotItem>,
        actor: &BotItemActor,
    ) -> Result<BotItemRerouteResult, String> {
        let target_lane = target
            .as_ref()
            .map(|t| {
                self.lane_of(&bot.id, &t.uid)
                    .filter(|sid| *sid != lane_sid)
                    .ok_or_else(|| format!("item #{} has no parallel work to merge into", t.number))
            })
            .transpose()?;
        let note = target.as_ref().map_or_else(
            || "Merged into the main chat".to_owned(),
            |t| format!("Merged into #{}", t.number),
        );
        // Everything the owner told this work, sent or still waiting.
        let mut messages: Vec<String> = self
            .journal
            .recent_conversation_excerpt(lane_sid, 0, None, usize::MAX)
            .map_err(|err| err.to_string())?
            .into_iter()
            .filter(|row| row.kind == JournalItemKind::User && !is_notice(&row.text))
            .map(|row| row.text)
            .collect();
        let (item, unsent) = self
            .stop_lane(registry, lane_sid, actor, &note)
            .map_err(|err| err.to_string())?;
        messages.extend(unsent);
        let message = messages.join("\n\n");
        let home_sid = home.session_id;
        if let Some(target_sid) = target_lane {
            self.send_to_lane(registry, bot, target_sid, &message, None, true);
            self.start_waiting_lanes(registry, &bot.id);
        } else if !self.runtime.turn_running(home_sid)
            || self
                .run_owner_message(registry, bot, home_sid, &message, MidTurn::Join, None)
                .is_err()
        {
            self.queue_message(home_sid, &message, None);
            self.resume_queue(home_sid);
        }
        Ok(BotItemRerouteResult {
            item,
            rerouted: true,
            target_item_id: target.map(|t| t.uid),
            reason: None,
        })
    }

    fn split_item(
        &self,
        registry: &Registry,
        bot: &BotConfig,
        home: &JournalSessionRecord,
        item: BotItem,
        lane_sid: Option<SessionId>,
    ) -> Result<BotItemRerouteResult, String> {
        let opened = if let Some(lane_sid) = lane_sid {
            // The message the router added last leaves; the one the work was opened for stays.
            let lane = self.runtime.parallel_lane(lane_sid);
            let Some(message) = lane.and_then(|lane| lane.last_routed) else {
                return Ok(refused(item, "item already has its own parallel work"));
            };
            let conversation = RouteRequest {
                recent: self.recent_home_messages(home),
                ..RouteRequest::default()
            };
            let (title, brief) = router::resolve_brief(&message, conversation.topic().as_deref());
            let work = NewWork {
                message: &message,
                title: &title,
                brief: &brief,
                writes: router::may_write(&message),
            };
            let opened = self
                .open_lane(registry, bot, home, None, &work)
                .map_err(|err| err.message())?;
            self.runtime.edit_parallel_lane(lane_sid, |lane| {
                if let Some(lane) = lane {
                    lane.last_routed = None;
                }
            });
            let unsent = self
                .runtime
                .take_queued_turns(lane_sid, |_, queued| queued == message);
            if unsent.is_empty() && self.runtime.turn_running(lane_sid) {
                let note = format!(
                    "[Krill: the owner moved this message to its own work. Leave it out here.]\n{message}"
                );
                self.send_to_lane(registry, bot, lane_sid, &note, None, true);
            }
            opened
        } else {
            let brief = item.description.as_deref().unwrap_or(&item.title);
            let work = NewWork {
                message: brief,
                title: &item.title,
                brief,
                writes: router::may_write(brief),
            };
            self.open_lane(registry, bot, home, Some(item.clone()), &work)
                .map_err(|err| err.message())?
        };
        self.start_waiting_lanes(registry, &bot.id);
        Ok(BotItemRerouteResult {
            item: self
                .items
                .get_item(&item.uid)
                .ok()
                .flatten()
                .unwrap_or(item),
            rerouted: true,
            target_item_id: Some(opened.uid),
            reason: None,
        })
    }
}

fn refused(item: BotItem, reason: &str) -> BotItemRerouteResult {
    BotItemRerouteResult {
        item,
        rerouted: false,
        target_item_id: None,
        reason: Some(reason.to_owned()),
    }
}

/// Prompts the daemon wrote itself, which no person said in the chat.
fn is_notice(text: &str) -> bool {
    text.starts_with("[Krill") || text.starts_with("[Owner answered item")
}
