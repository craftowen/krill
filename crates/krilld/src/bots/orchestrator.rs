//! Orchestrator bot delegation flow, idempotent lifecycle callbacks, and bounded cross-bot chat reading.

use krill_proto::SessionId;
use krill_proto::agent_history::ChatItemKind;
use krill_proto::bots::{
    BotChatReadMessage, BotChatTranscript, BotConfig, BotDelegation, BotDelegationStatus,
    BotEngineMode, BotId, BotItem, BotSessionKind, BotSessionLifecycle, CHAT_DELEGATION_ROW_PREFIX,
    DEFAULT_BOT_CHAT_READ_LIMIT, MAX_BOT_CHAT_READ_LIMIT, MAX_BOT_CHAT_READ_MESSAGE_BYTES,
    MAX_BOT_CHAT_READ_TOTAL_BYTES, MAX_BOT_DELEGATION_DEPTH,
};
use serde_json::json;

use crate::bots::chat_log;
use crate::bots::delegations::DelegationStore;
use crate::bots::journal::{JournalItemInput, JournalItemKind};
use crate::bots::structured::StructuredPendingPrompt;
use crate::bots::{BotsManager, MidTurn, PromptOrigin, now_ms, sync};
use crate::registry::Registry;
use crate::session::lock;

const DELEGATION_SUMMARY_MAX_BYTES: usize = 2048;
/// Cumulative JSON byte budget for `ListBotDelegations` responses (well under `ipc::MAX_FRAME`).
pub(crate) const MAX_LIST_BOT_DELEGATIONS_BYTES: usize = 512 * 1024;
const MAX_LIST_DELEGATION_FIELD_BYTES: usize = 16 * 1024;

impl BotsManager {
    /// Delegates `prompt` to `to_bot`, routing structured targets through their Home parallel
    /// placement router while keeping `prompt` clean for routing classification.
    pub(crate) fn delegate_bot_task(
        &self,
        registry: &Registry,
        from_bot_id: Option<&BotId>,
        from_session_id: Option<SessionId>,
        to_bot: &str,
        title: Option<String>,
        prompt: &str,
    ) -> Result<BotDelegation, String> {
        let trimmed_prompt = prompt.trim();
        if trimmed_prompt.is_empty() {
            return Err("delegation prompt must not be empty".to_owned());
        }
        let target = self
            .store
            .resolve_bot(to_bot)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("target bot not found: {}", to_bot.trim()))?;
        if target.paused {
            return Err(format!("bot {} is paused", target.name));
        }
        if from_bot_id == Some(&target.id) {
            return Err(format!(
                "bot {} cannot delegate a task to itself",
                target.name
            ));
        }

        let parent = from_session_id.and_then(|sid| {
            let active_seq = self.runtime.active_turn_seq(sid);
            self.delegations
                .latest_active_for_target_session_seq(sid, active_seq)
                .ok()
                .flatten()
        });
        let (parent_depth, mut chain) = match parent {
            Some(p) => (p.depth, p.chain),
            None => (0, Vec::new()),
        };
        if let Some(sender_id) = from_bot_id
            && !chain.contains(sender_id)
        {
            chain.push(sender_id.clone());
        }
        let next_depth = parent_depth.saturating_add(1);
        if next_depth > MAX_BOT_DELEGATION_DEPTH {
            return Err(format!(
                "delegation depth limit exceeded (max {MAX_BOT_DELEGATION_DEPTH})"
            ));
        }
        if chain.contains(&target.id) {
            let mut path: Vec<&str> = chain.iter().map(BotId::as_str).collect();
            path.push(target.id.as_str());
            return Err(format!("delegation cycle detected: {}", path.join(" -> ")));
        }

        let sender_label = from_bot_id
            .and_then(|id| self.store.get_bot(id).ok().flatten())
            .map_or_else(
                || from_bot_id.map_or_else(|| "owner".to_owned(), |id| id.as_str().to_owned()),
                |b| b.name,
            );
        let ts = now_ms();
        let delegation_id = DelegationStore::next_id();
        let normalized_title = title.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        let record = BotDelegation {
            delegation_id: delegation_id.clone(),
            from_bot_id: from_bot_id.cloned(),
            from_session_id,
            to_bot_id: target.id.clone(),
            target_session_id: None,
            target_item_uid: None,
            target_item_number: None,
            title: normalized_title,
            prompt: trimmed_prompt.to_owned(),
            depth: next_depth,
            chain,
            status: BotDelegationStatus::Running,
            result_summary: None,
            error: None,
            created_at_ms: ts,
            updated_at_ms: ts,
            completed_at_ms: None,
        };
        let persisted = self
            .delegations
            .insert(record)
            .map_err(|err| err.to_string())?;
        self.append_delegation_row(&persisted, "created", None);
        registry.notify_orch();

        let context_prefix = format!(
            "[Krill delegation: id={delegation_id} | from={sender_label} | depth={next_depth}]"
        );
        let dispatch_res = self.deliver_delegation_to_target(
            registry,
            &target,
            trimmed_prompt,
            &context_prefix,
            &delegation_id,
            ts,
        );

        match dispatch_res {
            Ok((target_sid, item_uid, item_number)) => {
                // Re-read the persisted record without overwriting `target_turn_seq` or any fast
                // terminal transition that already raced in after `on_bound`.
                let current = self
                    .delegations
                    .get(&delegation_id)
                    .ok()
                    .flatten()
                    .unwrap_or(BotDelegation {
                        target_session_id: Some(target_sid),
                        target_item_uid: item_uid,
                        target_item_number: item_number,
                        ..persisted
                    });
                registry.notify_orch();
                Ok(current)
            }
            Err(err) => {
                self.fail_delegation(registry, &delegation_id, &err);
                Err(err)
            }
        }
    }

    fn deliver_delegation_to_target(
        &self,
        registry: &Registry,
        target: &BotConfig,
        prompt: &str,
        context_prefix: &str,
        delegation_id: &str,
        ts: u64,
    ) -> Result<(SessionId, Option<String>, Option<u32>), String> {
        let home_lock = self.runtime.home_launch_lock(&target.id);
        let home_guard = lock(&home_lock);
        if let Some(home_sid) = self.runtime.active_or_at_rest_home_session_for_bot_since(
            registry,
            &target.id,
            target.created_at_ms,
        ) && let Ok(Some(rec)) = self.journal.get_session(home_sid)
            && rec.lifecycle != BotSessionLifecycle::Closed
            && rec.engine_mode == BotEngineMode::Structured
        {
            drop(home_guard);
            let placed = self
                .take_delegated_message(
                    registry,
                    target,
                    &rec,
                    prompt,
                    context_prefix,
                    delegation_id,
                )
                .map_err(|err| err.message())?;
            return Ok((placed.session_id, placed.item_uid, placed.item_number));
        }

        if sync::engine_mode_for_provider(&target.agent_id) == BotEngineMode::Structured
            && self.structured_spawn_permitted(registry, &target.agent_id)
        {
            let home_sid = self
                .create_at_rest_bot_session(
                    registry,
                    target,
                    None,
                    BotSessionKind::Home,
                    None,
                    None,
                    ts,
                )
                .map_err(|err| err.message())?;
            let rec = self
                .journal
                .get_session(home_sid)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| format!("bot home session {} missing", home_sid.0))?;
            drop(home_guard);
            let placed = self
                .take_delegated_message(
                    registry,
                    target,
                    &rec,
                    prompt,
                    context_prefix,
                    delegation_id,
                )
                .map_err(|err| err.message())?;
            return Ok((placed.session_id, placed.item_uid, placed.item_number));
        }

        drop(home_guard);
        let combined = format!("{context_prefix}\n\n{prompt}");
        let mut on_bound = |bound_sid: SessionId, bound_seq: u64| {
            self.bind_delegation_target(
                registry,
                delegation_id,
                bound_sid,
                Some(bound_seq),
                None,
                None,
                false,
            );
        };
        let mut on_rollback = |_rb_sid: SessionId, _rb_seq: u64| {
            self.fail_delegation(registry, delegation_id, "delegated turn dispatch failed");
        };
        let (sid, _woke) = self.deliver_or_wake_bot_with_mail_hop_in_with_hooks(
            registry,
            &target.id,
            &combined,
            0,
            ts,
            Some(delegation_id),
            Some(&mut on_bound),
            Some(&mut on_rollback),
        )?;
        Ok((sid, None, None))
    }

    /// Atomically binds or rebinds a delegation to `(session_id, turn_seq, item_uid, item_number)`.
    /// When `update_row_on_move` is `true` and the target session or item changed, also updates
    /// the sender session's `krill:delegation:created` journal row metadata in place.
    #[expect(
        clippy::too_many_arguments,
        reason = "delegation target binding fields"
    )]
    pub(crate) fn bind_delegation_target(
        &self,
        registry: &Registry,
        delegation_id: &str,
        session_id: SessionId,
        turn_seq: Option<u64>,
        item_uid: Option<String>,
        item_number: Option<u32>,
        update_row_on_move: bool,
    ) -> Option<BotDelegation> {
        let updated_opt = self
            .delegations
            .bind_target(
                delegation_id,
                session_id,
                turn_seq,
                item_uid,
                item_number,
                now_ms(),
            )
            .ok()
            .flatten()?;
        let (updated, changed) = updated_opt;
        if update_row_on_move && changed {
            self.append_delegation_row(&updated, "created", None);
        }
        registry.notify_orch();
        Some(updated)
    }

    /// Rebinds a delegation after parallel routing or promotion moved it to a new target
    /// session/item, updating both the delegation store and the sender's `krill:delegation:created`
    /// row metadata atomically.
    pub(crate) fn rebind_delegation_target(
        &self,
        registry: &Registry,
        delegation_id: &str,
        new_session_id: SessionId,
        new_turn_seq: Option<u64>,
        item_uid: Option<String>,
        item_number: Option<u32>,
    ) -> Option<BotDelegation> {
        self.bind_delegation_target(
            registry,
            delegation_id,
            new_session_id,
            new_turn_seq,
            item_uid,
            item_number,
            true,
        )
    }

    pub(crate) fn complete_delegation(
        &self,
        registry: &Registry,
        delegation_id: &str,
        summary: &str,
    ) {
        let msg = clamp_utf8(summary.trim(), DELEGATION_SUMMARY_MAX_BYTES);
        let result_summary = (!msg.is_empty()).then_some(msg);
        if let Ok(Some(completed)) = self.delegations.claim_terminal(
            delegation_id,
            BotDelegationStatus::Completed,
            result_summary,
            None,
            now_ms(),
        ) {
            self.emit_delegation_callback(registry, &completed);
        }
    }

    pub(crate) fn fail_delegation(&self, registry: &Registry, delegation_id: &str, error: &str) {
        let msg = clamp_utf8(error.trim(), DELEGATION_SUMMARY_MAX_BYTES);
        if let Ok(Some(failed)) = self.delegations.claim_terminal(
            delegation_id,
            BotDelegationStatus::Failed,
            None,
            Some(msg.clone()),
            now_ms(),
        ) {
            self.append_delegation_row(&failed, "failed", Some(&msg));
            registry.notify_orch();
        }
    }

    pub(crate) fn on_delegation_item_needs_you(
        &self,
        registry: &Registry,
        item: &BotItem,
        reason: Option<&str>,
    ) {
        let Ok(list) = self.delegations.active_for_target_item(&item.uid) else {
            return;
        };
        let ts = now_ms();
        let fallback_reason = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(item.waiting_reason.as_deref())
            .map(|s| clamp_utf8(s, DELEGATION_SUMMARY_MAX_BYTES));
        for d in list {
            if let Ok(Some(updated)) =
                self.delegations
                    .claim_needs_you(&d.delegation_id, fallback_reason.clone(), ts)
            {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    pub(crate) fn on_delegation_item_completed(
        &self,
        registry: &Registry,
        item: &BotItem,
        summary: Option<&str>,
    ) {
        let Ok(list) = self.delegations.active_for_target_item(&item.uid) else {
            return;
        };
        let ts = now_ms();
        let text = summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| clamp_utf8(s, DELEGATION_SUMMARY_MAX_BYTES));
        for d in list {
            if let Ok(Some(updated)) = self.delegations.claim_terminal(
                &d.delegation_id,
                BotDelegationStatus::Completed,
                text.clone(),
                None,
                ts,
            ) {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    pub(crate) fn on_delegation_item_canceled(
        &self,
        registry: &Registry,
        item: &BotItem,
        note: Option<&str>,
    ) {
        let Ok(list) = self.delegations.active_for_target_item(&item.uid) else {
            return;
        };
        let ts = now_ms();
        let reason = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| clamp_utf8(s, DELEGATION_SUMMARY_MAX_BYTES));
        for d in list {
            if let Ok(Some(updated)) = self.delegations.claim_terminal(
                &d.delegation_id,
                BotDelegationStatus::Canceled,
                None,
                reason.clone(),
                ts,
            ) {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    pub(crate) fn on_delegation_session_needs_you(
        &self,
        registry: &Registry,
        session_id: SessionId,
        turn_seq: Option<u64>,
        prompt: &StructuredPendingPrompt,
    ) {
        let Ok(list) = self
            .delegations
            .active_for_target_session_seq(session_id, turn_seq)
        else {
            return;
        };
        if list.is_empty() {
            return;
        }
        let reason_joined = [prompt.title.trim(), prompt.text.trim()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let reason = (!reason_joined.is_empty())
            .then(|| clamp_utf8(&reason_joined, DELEGATION_SUMMARY_MAX_BYTES));
        let ts = now_ms();
        for d in list {
            if let Ok(Some(updated)) =
                self.delegations
                    .claim_needs_you(&d.delegation_id, reason.clone(), ts)
            {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    pub(crate) fn on_delegation_session_turn_finished(
        &self,
        registry: &Registry,
        session_id: SessionId,
        turn_seq: Option<u64>,
        is_error: bool,
        detail: Option<&str>,
    ) {
        if self.runtime.parallel_lane(session_id).is_some() {
            // Parallel lane completions are reported from `finish_lane_turn`.
            return;
        }
        let Ok(list) = self
            .delegations
            .active_for_target_session_seq(session_id, turn_seq)
        else {
            return;
        };
        if list.is_empty() {
            return;
        }
        let ts = now_ms();
        let summary = if is_error {
            None
        } else {
            detail
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| self.lane_answer(session_id))
                .map(|s| clamp_utf8(&s, DELEGATION_SUMMARY_MAX_BYTES))
        };
        let error = is_error.then(|| {
            clamp_utf8(
                detail
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("delegated turn failed"),
                DELEGATION_SUMMARY_MAX_BYTES,
            )
        });
        let status = if is_error {
            BotDelegationStatus::Failed
        } else {
            BotDelegationStatus::Completed
        };
        for d in list {
            if let Ok(Some(updated)) = self.delegations.claim_terminal(
                &d.delegation_id,
                status,
                summary.clone(),
                error.clone(),
                ts,
            ) {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    pub(crate) fn on_delegation_session_exited(
        &self,
        registry: &Registry,
        session_id: SessionId,
        reason: &str,
    ) {
        let Ok(list) = self.delegations.active_for_target_session(session_id) else {
            return;
        };
        if list.is_empty() {
            return;
        }
        let ts = now_ms();
        let err = Some(clamp_utf8(reason, DELEGATION_SUMMARY_MAX_BYTES));
        for d in list {
            if d.status != BotDelegationStatus::Running {
                continue;
            }
            if let Ok(Some(updated)) = self.delegations.claim_terminal(
                &d.delegation_id,
                BotDelegationStatus::Failed,
                None,
                err.clone(),
                ts,
            ) {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    /// Cancels all non-terminal delegations (`Running` and `NeedsYou`) targeting `session_id`
    /// when a session is stopped, reset, cleared, or removed cleanly.
    pub(crate) fn on_delegation_session_canceled(
        &self,
        registry: &Registry,
        session_id: SessionId,
        reason: &str,
    ) {
        let Ok(list) = self.delegations.active_for_target_session(session_id) else {
            return;
        };
        if list.is_empty() {
            return;
        }
        let ts = now_ms();
        let note = Some(clamp_utf8(reason, DELEGATION_SUMMARY_MAX_BYTES));
        for d in list {
            if let Ok(Some(updated)) = self.delegations.claim_terminal(
                &d.delegation_id,
                BotDelegationStatus::Canceled,
                None,
                note.clone(),
                ts,
            ) {
                self.emit_delegation_callback(registry, &updated);
            }
        }
    }

    pub(crate) fn emit_delegation_callback(&self, registry: &Registry, delegation: &BotDelegation) {
        let event = delegation.status.as_str();
        let detail = match delegation.status {
            BotDelegationStatus::Completed => delegation.result_summary.as_deref(),
            BotDelegationStatus::NeedsYou
            | BotDelegationStatus::Failed
            | BotDelegationStatus::Canceled => delegation.error.as_deref(),
            BotDelegationStatus::Running => None,
        };
        self.append_delegation_row(delegation, event, detail);
        registry.notify_orch();

        if delegation.from_bot_id.is_none() || delegation.status == BotDelegationStatus::Running {
            return;
        }
        // Dispatch sender wakeup/delivery on a dedicated background thread so a target bot's
        // stdout reader thread never blocks on the sender's `home_launch_lock` or process spawn.
        let delegation_owned = delegation.clone();
        self.in_background("krill-delegation-cb", move |mgr, reg| {
            mgr.deliver_delegation_callback_sync(reg, &delegation_owned);
        });
    }

    /// Synchronously delivers a terminal/`NeedsYou` delegation callback message back to the
    /// originating bot session (falling back to the sender's Home). Called off-thread by
    /// [`Self::emit_delegation_callback`] on `"krill-delegation-cb"`, and directly callable from
    /// deterministic unit tests.
    pub(crate) fn deliver_delegation_callback_sync(
        &self,
        registry: &Registry,
        delegation: &BotDelegation,
    ) {
        let detail = match delegation.status {
            BotDelegationStatus::Completed => delegation.result_summary.as_deref(),
            BotDelegationStatus::NeedsYou
            | BotDelegationStatus::Failed
            | BotDelegationStatus::Canceled => delegation.error.as_deref(),
            BotDelegationStatus::Running => return,
        };
        let Some(ref from_bot_id) = delegation.from_bot_id else {
            return;
        };
        let Some(sender_bot) = self.store.get_bot(from_bot_id).ok().flatten() else {
            return;
        };
        if sender_bot.paused {
            return;
        }
        let target_label = self
            .store
            .get_bot(&delegation.to_bot_id)
            .ok()
            .flatten()
            .map_or_else(|| delegation.to_bot_id.as_str().to_owned(), |b| b.name);
        let item_tag = delegation
            .target_item_number
            .map_or_else(String::new, |n| format!(" | item=#{n}"));
        let header = match delegation.status {
            BotDelegationStatus::Completed => format!(
                "[Krill delegation completed: {} | bot={target_label}{item_tag}]",
                delegation.delegation_id
            ),
            BotDelegationStatus::NeedsYou => format!(
                "[Krill delegation needs-you: {} | bot={target_label}{item_tag}]",
                delegation.delegation_id
            ),
            BotDelegationStatus::Failed => format!(
                "[Krill delegation failed: {} | bot={target_label}{item_tag}]",
                delegation.delegation_id
            ),
            BotDelegationStatus::Canceled => format!(
                "[Krill delegation canceled: {} | bot={target_label}{item_tag}]",
                delegation.delegation_id
            ),
            BotDelegationStatus::Running => return,
        };
        let body = detail.unwrap_or("").trim();
        let message = if body.is_empty() {
            header
        } else {
            format!("{header}\n{body}")
        };
        let ts = now_ms();

        // Deliver back to originating session if still alive and unclosed, else fall back to sender Home.
        if let Some(from_sid) = delegation.from_session_id
            && let Ok(Some(rec)) = self.journal.get_session(from_sid)
            && rec.lifecycle != BotSessionLifecycle::Closed
            && rec.engine_mode == BotEngineMode::Structured
            && self
                .deliver_prompt_structured_with_context_and_hooks(
                    registry,
                    &sender_bot,
                    from_sid,
                    &message,
                    None,
                    MidTurn::Queue,
                    None,
                    0,
                    PromptOrigin::NonOwner,
                    None,
                    None,
                    None,
                )
                .is_ok()
        {
            return;
        }
        if let Err(err) =
            self.deliver_or_wake_bot_with_mail_hop_in(registry, from_bot_id, &message, 0, ts)
        {
            tracing::warn!(
                delegation_id = %delegation.delegation_id,
                from_bot = %from_bot_id,
                error_bytes = err.len(),
                "delegation callback fallback delivery failed"
            );
        }
    }

    fn append_delegation_row(&self, delegation: &BotDelegation, event: &str, detail: Option<&str>) {
        let Some(from_sid) = delegation.from_session_id else {
            return;
        };
        let ts = now_ms();
        let fence = self
            .journal
            .get_session(from_sid)
            .ok()
            .flatten()
            .map_or(1, |rec| rec.runtime_fence);
        let key = self.next_submission_id(from_sid, 0, ts);
        let target_label = self
            .store
            .get_bot(&delegation.to_bot_id)
            .ok()
            .flatten()
            .map_or_else(|| delegation.to_bot_id.as_str().to_owned(), |b| b.name);
        let title = delegation
            .title
            .as_deref()
            .unwrap_or(&target_label)
            .to_owned();
        let text = detail.map(str::trim).filter(|s| !s.is_empty()).map_or_else(
            || format!("Delegation {event}: {target_label}"),
            |d| {
                format!(
                    "Delegation {event} ({target_label}): {}",
                    clamp_utf8(d, 512)
                )
            },
        );
        let meta = json!({
            "delegation_id": delegation.delegation_id,
            "to_bot_id": delegation.to_bot_id.as_str(),
            "target_session_id": delegation.target_session_id.map(|s| s.0),
            "target_item_uid": delegation.target_item_uid,
            "target_item_number": delegation.target_item_number,
            "status": delegation.status.as_str(),
            "depth": delegation.depth,
        });
        let item_key = if event == "created" {
            format!("delegation:{}:created", delegation.delegation_id)
        } else {
            format!("delegation:{}:{event}:{key}", delegation.delegation_id)
        };
        let row = JournalItemInput {
            item_key,
            turn_id: String::new(),
            fence,
            kind: JournalItemKind::Notice,
            text,
            title,
            tool_name: format!("{CHAT_DELEGATION_ROW_PREFIX}{event}"),
            tool_id: delegation.delegation_id.clone(),
            file_path: String::new(),
            is_error: matches!(delegation.status, BotDelegationStatus::Failed),
            multi_select: false,
            options: Vec::new(),
            meta_json: meta.to_string(),
        };
        self.journal.append_item(from_sid, &row, ts).ok();
        crate::mobile::pwa_rpc::notify_chat_session(from_sid.0);
    }

    /// Reads bounded recent messages from a bot's structured journal or legacy daemon chat log.
    pub(crate) fn read_bot_chat(
        &self,
        registry: &Registry,
        bot_id: &BotId,
        session_id: Option<SessionId>,
        limit: Option<u32>,
    ) -> Result<BotChatTranscript, String> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("bot not found: {}", bot_id.as_str()))?;
        let max_messages = usize::try_from(
            limit
                .unwrap_or(DEFAULT_BOT_CHAT_READ_LIMIT)
                .clamp(1, MAX_BOT_CHAT_READ_LIMIT),
        )
        .unwrap_or(DEFAULT_BOT_CHAT_READ_LIMIT as usize);

        let sessions = self
            .runtime
            .list_sessions_for_store(&self.store, registry, Some(bot_id));
        let target_summary = if let Some(sid) = session_id {
            let belongs = self.runtime.session_belongs_to_bot(sid, bot_id)
                || self
                    .journal
                    .get_session(sid)
                    .ok()
                    .flatten()
                    .is_some_and(|rec| &rec.bot_id == bot_id);
            if !belongs {
                return Err(format!(
                    "session {} does not belong to bot {}",
                    sid.0,
                    bot_id.as_str()
                ));
            }
            sessions.into_iter().find(|s| s.session_id == sid)
        } else {
            let mut candidates = sessions;
            candidates.sort_by(|a, b| {
                b.last_activity_at_ms
                    .cmp(&a.last_activity_at_ms)
                    .then_with(|| {
                        (b.kind == BotSessionKind::Home).cmp(&(a.kind == BotSessionKind::Home))
                    })
                    .then_with(|| b.session_id.0.cmp(&a.session_id.0))
            });
            candidates.into_iter().next()
        };

        let target_sid = session_id
            .or_else(|| target_summary.as_ref().map(|s| s.session_id))
            .ok_or_else(|| format!("bot {} has no chat sessions yet", bot.name))?;

        let mut messages: Vec<BotChatReadMessage> = Vec::new();
        let mut truncated = false;

        let mut journal_rows = self
            .journal
            .recent_conversation_excerpt(target_sid, 0, None, max_messages.saturating_add(1))
            .unwrap_or_default();
        if journal_rows.len() > max_messages {
            truncated = true;
            let drop_oldest = journal_rows.len().saturating_sub(max_messages);
            journal_rows.drain(..drop_oldest);
        }
        if journal_rows.is_empty() {
            let log_path = chat_log::log_path(&self.state_dir, target_sid);
            if log_path.exists() {
                let synth = chat_log::synthetic_session_id(target_sid);
                if let Ok((snap, _)) =
                    chat_log::latest_bot_chat_log_page(&bot.agent_id, &synth, &log_path, None)
                {
                    let total = snap.items.len();
                    let skip = total.saturating_sub(max_messages);
                    if skip > 0 {
                        truncated = true;
                    }
                    for (idx, item) in snap.items.into_iter().skip(skip).enumerate() {
                        let role = match item.kind {
                            ChatItemKind::User => "user",
                            ChatItemKind::Assistant => "assistant",
                            _ => "system",
                        };
                        let (text, msg_truncated) =
                            truncate_utf8_with_flag(&item.text, MAX_BOT_CHAT_READ_MESSAGE_BYTES);
                        if msg_truncated {
                            truncated = true;
                        }
                        messages.push(BotChatReadMessage {
                            seq: u64::try_from(skip.saturating_add(idx).saturating_add(1))
                                .unwrap_or(u64::MAX),
                            role: role.to_owned(),
                            text,
                            created_at_ms: 0,
                            truncated: msg_truncated,
                        });
                    }
                }
            }
        } else {
            for row in journal_rows {
                let role = match row.kind {
                    JournalItemKind::User => "user",
                    JournalItemKind::Assistant => "assistant",
                    _ => "system",
                };
                let (text, msg_truncated) =
                    truncate_utf8_with_flag(&row.text, MAX_BOT_CHAT_READ_MESSAGE_BYTES);
                if msg_truncated {
                    truncated = true;
                }
                messages.push(BotChatReadMessage {
                    seq: row.seq,
                    role: role.to_owned(),
                    text,
                    created_at_ms: row.created_at_ms,
                    truncated: msg_truncated,
                });
            }
        }

        // Enforce aggregate payload byte cap (drop oldest messages first, preserving newest).
        let mut total_bytes: usize = messages.iter().map(|m| m.text.len()).sum();
        if total_bytes > MAX_BOT_CHAT_READ_TOTAL_BYTES {
            truncated = true;
            let mut drop_count = 0usize;
            while let Some(msg) = messages.get(drop_count)
                && total_bytes > MAX_BOT_CHAT_READ_TOTAL_BYTES
            {
                total_bytes = total_bytes.saturating_sub(msg.text.len());
                drop_count = drop_count.saturating_add(1);
            }
            if drop_count > 0 {
                messages.drain(..drop_count);
            }
        }

        Ok(BotChatTranscript {
            bot_id: bot.id,
            session_id: target_sid,
            title: target_summary
                .as_ref()
                .map(|s| s.label.clone())
                .filter(|s| !s.is_empty()),
            kind: target_summary.as_ref().map(|s| s.kind),
            messages,
            truncated,
        })
    }
}

fn truncate_utf8_with_flag(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = text.get(..end).unwrap_or("");
    (slice.to_owned(), true)
}

fn clamp_utf8(text: &str, max_bytes: usize) -> String {
    truncate_utf8_with_flag(text, max_bytes).0
}

/// Bounds a `ListBotDelegations` response strictly within `max_bytes` (preserving newest entries
/// first and clamping oversized string fields safely on UTF-8 boundaries).
pub(crate) fn cap_delegations_response_bytes(
    list: Vec<BotDelegation>,
    max_bytes: usize,
) -> Vec<BotDelegation> {
    let mut out = Vec::new();
    let mut used = 2usize; // `[]`
    for mut d in list {
        d.prompt = clamp_utf8(&d.prompt, MAX_LIST_DELEGATION_FIELD_BYTES);
        if let Some(ref mut summary) = d.result_summary {
            *summary = clamp_utf8(summary, DELEGATION_SUMMARY_MAX_BYTES);
        }
        if let Some(ref mut err) = d.error {
            *err = clamp_utf8(err, DELEGATION_SUMMARY_MAX_BYTES);
        }
        let encoded_len = serde_json::to_vec(&d).map_or(0, |b| b.len());
        let cost = encoded_len.saturating_add(usize::from(!out.is_empty()));
        if !out.is_empty() && used.saturating_add(cost) > max_bytes {
            break;
        }
        used = used.saturating_add(cost);
        out.push(d);
    }
    out
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::bots::schedule_tests::{Fixture, wait};
    use crate::bots::tool_relay::{BuiltinMcpCallContext, BuiltinMcpHandler};
    use crate::bots::{DaemonBuiltinMcpHandler, authorize_bot_session_rpc};
    use krill_proto::agent::Permission;
    use krill_proto::bots::{
        BOTS_REUSE_HOME_CAPABILITY, BOTS_STRUCTURED_CAPABILITY, BotRpcRequest, BotRpcResponse,
        CreateBotParams, FieldPatch, UpdateBotParams,
    };
    use std::sync::Arc;

    const FAKE_CLAUDE_ORCH: &str = r#"#!/usr/bin/env python3
import json, os, select, sys

here = os.path.dirname(os.path.abspath(__file__))
def out(v):
    sys.stdout.write(json.dumps(v) + "\n")
    sys.stdout.flush()
def held(words):
    try:
        with open(os.path.join(here, "hold"), encoding="utf-8") as f:
            return any(line.strip() and line.strip() in words for line in f)
    except FileNotFoundError:
        return False
def result(**more):
    out({"type": "result", "subtype": "success", "is_error": False, "user_message_uuid": turn, **more})

if "--version" in sys.argv[1:]:
    print("2.1.358 (Claude Code)")
    sys.exit(0)

turn, said, buf = "", [], b""
while True:
    if select.select([0], [], [], 0.02)[0]:
        chunk = os.read(0, 65536)
        if not chunk:
            break
        buf += chunk
    while b"\n" in buf:
        line, buf = buf.split(b"\n", 1)
        msg = json.loads(line)
        if msg["type"] == "control_request":
            out({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {"capabilities": [], "models": []}}})
        elif msg["type"] == "user":
            text = msg["message"]["content"][0]["text"]
            with open(os.path.join(here, "prompts.log"), "a", encoding="utf-8") as f:
                f.write(json.dumps({"text": text}, ensure_ascii=False) + "\n")
            if not said:
                turn = msg["uuid"]
            said.append(text)
            out({"type": "user", "uuid": msg["uuid"], "message": msg["message"]})
    words = "\n".join(said)
    if not said or held(words):
        continue
    out({"type": "assistant", "message": {"id": "msg-" + turn, "content": [{"type": "text", "text": "완료: " + words[:80]}]}})
    result()
    said = []
"#;

    fn make_bot(fx: &Fixture, name: &str, can_orchestrate: bool) -> BotConfig {
        fx.mgr()
            .store()
            .create_bot(
                CreateBotParams {
                    name: name.to_owned(),
                    agent_id: "claude".to_owned(),
                    description: format!("{name} bot"),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: Some(Permission::Yolo),
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: Some(can_orchestrate),
                },
                1_000,
            )
            .unwrap()
    }

    fn start_home(fx: &Fixture, bot: &BotConfig) -> SessionId {
        let resp = fx.mgr().handle_rpc(
            &fx.reg,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    BOTS_STRUCTURED_CAPABILITY.into(),
                    BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        );
        match resp {
            BotRpcResponse::SessionStarted { session_id, .. } => session_id,
            other => panic!("expected SessionStarted, got {other:?}"),
        }
    }

    fn read_prompts(fx: &Fixture) -> Vec<String> {
        let path = fx.state.join("fake/prompts.log");
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|v| {
                v.get("text")
                    .and_then(|t| t.as_str())
                    .map(ToOwned::to_owned)
            })
            .collect()
    }

    #[test]
    fn authorization_isolates_regular_bots_and_allows_private_orchestrator() {
        let fx = Fixture::with_fake("orch-auth", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Helper", false);
        let store = fx.mgr().store();
        let items = fx.mgr().items();

        let requests = [
            BotRpcRequest::ListBotRecentChats {
                bot_id: orch.id.clone(),
                exclude_session_id: None,
            },
            BotRpcRequest::ReadBotChat {
                bot_id: orch.id.clone(),
                session_id: None,
                limit: Some(10),
            },
            BotRpcRequest::DelegateBotTask {
                from_bot_id: Some(worker.id.clone()),
                from_session_id: None,
                to_bot: orch.id.as_str().to_owned(),
                title: None,
                prompt: "hi".to_owned(),
            },
            BotRpcRequest::ListBotDelegations {
                bot_id: None,
                active_only: false,
                limit: None,
            },
            BotRpcRequest::GetBotDelegation {
                delegation_id: "dlg-123".to_owned(),
            },
        ];

        for req in &requests {
            assert!(
                authorize_bot_session_rpc(store, items, &worker.id, true, req).is_err(),
                "regular bot must be denied {req:?}"
            );
            assert!(
                authorize_bot_session_rpc(store, items, &orch.id, false, req).is_err(),
                "non-private orchestrator session must be denied {req:?}"
            );
        }

        for req in [
            BotRpcRequest::ListBotRecentChats {
                bot_id: worker.id.clone(),
                exclude_session_id: None,
            },
            BotRpcRequest::ReadBotChat {
                bot_id: worker.id.clone(),
                session_id: None,
                limit: Some(10),
            },
            BotRpcRequest::DelegateBotTask {
                from_bot_id: Some(orch.id.clone()),
                from_session_id: None,
                to_bot: worker.id.as_str().to_owned(),
                title: None,
                prompt: "hi".to_owned(),
            },
            BotRpcRequest::ListBotDelegations {
                bot_id: None,
                active_only: false,
                limit: None,
            },
            BotRpcRequest::GetBotDelegation {
                delegation_id: "dlg-123".to_owned(),
            },
        ] {
            assert!(
                authorize_bot_session_rpc(store, items, &orch.id, true, &req).is_ok(),
                "owner-private orchestrator must be allowed {req:?}"
            );
        }

        // Self-delegation and paused target are rejected.
        let self_err = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                None,
                orch.id.as_str(),
                None,
                "self",
            )
            .unwrap_err();
        assert!(self_err.contains("itself"), "{self_err}");

        fx.mgr()
            .store()
            .update_bot(
                UpdateBotParams {
                    bot_id: worker.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();
        let paused_err = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                None,
                worker.id.as_str(),
                None,
                "paused",
            )
            .unwrap_err();
        assert!(paused_err.contains("paused"), "{paused_err}");
    }

    #[test]
    fn fanout_depth_limit_and_cycle_prevention() {
        let fx = Fixture::with_fake("orch-loops", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let bot_a = make_bot(&fx, "BotA", true);
        let bot_b = make_bot(&fx, "BotB", true);
        let bot_c = make_bot(&fx, "BotC", true);
        let bot_d = make_bot(&fx, "BotD", true);
        let bot_e = make_bot(&fx, "BotE", true);

        let orch_sid = start_home(&fx, &orch);
        // Fan-out to 5 bots from orchestrator (depth 0) -> all run at depth 1 (not blocked by 4-hop).
        for target in [&bot_a, &bot_b, &bot_c, &bot_d, &bot_e] {
            let dlg = fx
                .mgr()
                .delegate_bot_task(
                    &fx.reg,
                    Some(&orch.id),
                    Some(orch_sid),
                    target.id.as_str(),
                    Some("Fanout".to_owned()),
                    "quick status check",
                )
                .unwrap();
            assert_eq!(dlg.depth, 1);
            assert_eq!(dlg.chain, vec![orch.id.clone()]);
        }

        // Seed synthetic active chain A (depth 1) -> B (depth 2) -> C (depth 3) -> D (depth 4).
        let sid_b = SessionId(7001);
        let sid_d = SessionId(7004);
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-chain-ab".to_owned(),
                from_bot_id: Some(bot_a.id.clone()),
                from_session_id: Some(SessionId(7000)),
                to_bot_id: bot_b.id.clone(),
                target_session_id: Some(sid_b),
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "step".to_owned(),
                depth: 1,
                chain: vec![bot_a.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 100,
                updated_at_ms: 100,
                completed_at_ms: None,
            })
            .unwrap();
        let cycle_err = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&bot_b.id),
                Some(sid_b),
                bot_a.id.as_str(),
                None,
                "back",
            )
            .unwrap_err();
        assert!(cycle_err.contains("cycle"), "{cycle_err}");

        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-chain-d".to_owned(),
                from_bot_id: Some(bot_c.id.clone()),
                from_session_id: Some(SessionId(7003)),
                to_bot_id: bot_d.id.clone(),
                target_session_id: Some(sid_d),
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "step".to_owned(),
                depth: MAX_BOT_DELEGATION_DEPTH,
                chain: vec![bot_a.id.clone(), bot_b.id.clone(), bot_c.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 101,
                updated_at_ms: 101,
                completed_at_ms: None,
            })
            .unwrap();
        let depth_err = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&bot_d.id),
                Some(sid_d),
                bot_e.id.as_str(),
                None,
                "deep",
            )
            .unwrap_err();
        assert!(depth_err.contains("depth limit"), "{depth_err}");
    }

    #[test]
    fn structured_delegation_runs_idle_home_and_spawns_parallel_lane_when_busy() {
        let fx = Fixture::with_fake("orch-route", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_home = start_home(&fx, &worker);

        // 1) Idle Home -> executes directly in Home and invokes completion callback once.
        let dlg1 = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("Idle task".to_owned()),
                "첫번째 질문 요약해줘",
            )
            .unwrap();
        assert_eq!(dlg1.target_session_id, Some(worker_home));
        assert!(dlg1.target_item_uid.is_none());

        wait("idle home delegation completion and journal row", || {
            let done = fx
                .mgr()
                .delegations
                .get(&dlg1.delegation_id)
                .ok()
                .flatten()
                .is_some_and(|d| d.status == BotDelegationStatus::Completed);
            let logged = fx
                .mgr()
                .journal
                .poll_items(orch_sid, 0)
                .ok()
                .flatten()
                .is_some_and(|snap| {
                    snap.items.iter().any(|r| {
                        r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}completed")
                            && r.tool_id == dlg1.delegation_id
                    })
                });
            done && logged
        });
        let prompts = read_prompts(&fx);
        assert!(
            prompts.iter().any(|p| p.contains(&dlg1.delegation_id)),
            "model payload must include delegation context prefix: {prompts:?}"
        );

        // 2) Busy Home -> spawns parallel work lane with item #N via RuleRouter.
        let hold_path = fx.state.join("fake/hold");
        std::fs::write(&hold_path, "HOLD_MARKER\n").unwrap();
        let dlg_busy = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("Hold task".to_owned()),
                "HOLD_MARKER long task",
            )
            .unwrap();
        wait("worker home busy", || fx.mgr().is_busy(worker_home));
        let dlg_parallel = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("Parallel task".to_owned()),
                "월 전기세는 얼마나 나올까? 사무실 전기로?",
            )
            .unwrap();
        assert_ne!(dlg_parallel.target_session_id, Some(worker_home));
        assert!(dlg_parallel.target_item_uid.is_some());
        assert!(dlg_parallel.target_item_number.is_some());
        std::fs::remove_file(&hold_path).ok();
        wait("busy and parallel delegations completion", || {
            fx.mgr()
                .delegations
                .get(&dlg_busy.delegation_id)
                .ok()
                .flatten()
                .is_some_and(|d| d.status == BotDelegationStatus::Completed)
                && fx
                    .mgr()
                    .delegations
                    .get(&dlg_parallel.delegation_id)
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.status == BotDelegationStatus::Completed)
        });
    }

    #[test]
    fn read_bot_chat_bounds_message_and_total_bytes_and_mcp_checks_permissions() {
        let fx = Fixture::with_fake("orch-read-mcp", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Reader", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_sid = start_home(&fx, &worker);

        // 1) Journal aggregate cap (> 512 KiB drops oldest messages and sets truncated = true).
        let chunk = "a".repeat(8 * 1024);
        for i in 0..80_u64 {
            fx.mgr()
                .journal
                .append_item(
                    worker_sid,
                    &JournalItemInput {
                        item_key: format!("u-{i}"),
                        turn_id: String::new(),
                        fence: 1,
                        kind: JournalItemKind::User,
                        text: chunk.clone(),
                        title: String::new(),
                        tool_name: String::new(),
                        tool_id: String::new(),
                        file_path: String::new(),
                        is_error: false,
                        multi_select: false,
                        options: Vec::new(),
                        meta_json: "{}".to_owned(),
                    },
                    100 + i,
                )
                .unwrap();
        }
        let transcript = fx
            .mgr()
            .read_bot_chat(&fx.reg, &worker.id, Some(worker_sid), Some(100))
            .unwrap();
        assert!(transcript.truncated, "aggregate cap should truncate");
        let total_bytes: usize = transcript.messages.iter().map(|m| m.text.len()).sum();
        assert!(total_bytes <= MAX_BOT_CHAT_READ_TOTAL_BYTES);
        assert!(transcript.messages.len() < 80);

        // 2) Legacy chat_log per-message cap (> 16 KiB truncates individual message safely on UTF-8 boundary).
        let legacy_sid = fx
            .mgr()
            .create_at_rest_bot_session(
                &fx.reg,
                &worker,
                None,
                BotSessionKind::Chat,
                None,
                None,
                200,
            )
            .unwrap();
        let big = "가".repeat(MAX_BOT_CHAT_READ_MESSAGE_BYTES);
        chat_log::append_turn_in_bots_root(
            &fx.state.join("bots"),
            legacy_sid,
            "assistant",
            &big,
            200,
        )
        .unwrap();
        let legacy_transcript = fx
            .mgr()
            .read_bot_chat(&fx.reg, &worker.id, Some(legacy_sid), Some(20))
            .unwrap();
        assert_eq!(legacy_transcript.messages.len(), 1);
        assert!(legacy_transcript.messages[0].text.len() <= MAX_BOT_CHAT_READ_MESSAGE_BYTES);

        // 3) Per-message UTF-8 boundary truncation helper handles oversized multi-byte input.
        let (cut, cut_flag) = truncate_utf8_with_flag(&big, MAX_BOT_CHAT_READ_MESSAGE_BYTES);
        assert!(cut_flag);
        assert!(cut.len() <= MAX_BOT_CHAT_READ_MESSAGE_BYTES);
        assert!(cut.is_char_boundary(cut.len()));

        // MCP handler enforces can_orchestrate_bots and exposes tools only to orchestrators.
        let handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&fx.reg),
            manager: Arc::downgrade(fx.mgr()),
        };
        assert!(handler.can_orchestrate_bots(&orch.id, Some(orch_sid)));
        assert!(!handler.can_orchestrate_bots(&orch.id, None));
        assert!(!handler.can_orchestrate_bots(&worker.id, Some(worker_sid)));

        let denied = handler.call_tool(
            &BuiltinMcpCallContext {
                bot_id: worker.id.clone(),
                session_id: Some(worker_sid),
                link: None,
            },
            "bot_chat_read",
            &json!({ "bot": orch.id.as_str() }),
        );
        assert!(denied.is_err());

        let allowed = handler
            .call_tool(
                &BuiltinMcpCallContext {
                    bot_id: orch.id.clone(),
                    session_id: Some(orch_sid),
                    link: None,
                },
                "bot_chat_read",
                &json!({ "bot": worker.id.as_str(), "limit": 5 }),
            )
            .unwrap();
        assert!(allowed.contains("recent_chats"), "{allowed}");
    }

    #[test]
    fn queued_home_delegation_waits_for_its_own_turn_seq() {
        use crate::bots::router::{RouteRequest, TurnRoute, TurnRouter};
        struct AlwaysHomeQueue;
        impl TurnRouter for AlwaysHomeQueue {
            fn route(&self, _req: &RouteRequest) -> Option<TurnRoute> {
                Some(TurnRoute::DirectHomeQueue)
            }
        }

        let fx = Fixture::with_fake("orch-seq-bind", FAKE_CLAUDE_ORCH);
        *lock(&fx.mgr().turn_router_override) = Some(Arc::new(AlwaysHomeQueue));
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_home = start_home(&fx, &worker);

        let hold_path = fx.state.join("fake/hold");
        std::fs::write(&hold_path, "HOLD_ONE\nHOLD_TWO\n").unwrap();

        let dlg1 = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("First".to_owned()),
                "HOLD_ONE first home turn",
            )
            .unwrap();
        wait("worker busy on dlg1", || fx.mgr().is_busy(worker_home));
        let seq1 = fx.mgr().runtime.active_turn_seq(worker_home);
        assert!(seq1.is_some());

        // Ambiguous prompt avoids RuleRouter SpawnParallel and queues on Home via AlwaysHomeQueue.
        let dlg2 = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("Second".to_owned()),
                "HOLD_TWO continue later",
            )
            .unwrap();
        assert_eq!(dlg2.target_session_id, Some(worker_home));
        assert!(dlg2.target_item_uid.is_none());
        let seq2_queued = fx.mgr().delegations.target_turn_seq(&dlg2.delegation_id);
        assert!(seq2_queued.is_some());
        assert_ne!(seq2_queued, seq1);

        // NeedsYou on turn 1 must NOT transition queued dlg2.
        fx.mgr().on_delegation_session_needs_you(
            &fx.reg,
            worker_home,
            seq1,
            &StructuredPendingPrompt {
                request_id: "req-1".to_owned(),
                kind: "permission".to_owned(),
                tool_name: "Bash".to_owned(),
                title: "Confirm".to_owned(),
                text: "Run cmd?".to_owned(),
                multi_select: false,
                options: Vec::new(),
            },
        );
        assert_eq!(
            fx.mgr()
                .delegations
                .get(&dlg1.delegation_id)
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::NeedsYou
        );
        assert_eq!(
            fx.mgr()
                .delegations
                .get(&dlg2.delegation_id)
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Running
        );

        // Release only HOLD_ONE -> dlg1 completes while dlg2 remains Running (no premature callback).
        std::fs::write(&hold_path, "HOLD_TWO\n").unwrap();
        wait("dlg1 completed", || {
            fx.mgr()
                .delegations
                .get(&dlg1.delegation_id)
                .ok()
                .flatten()
                .is_some_and(|d| d.status == BotDelegationStatus::Completed)
        });
        assert_eq!(
            fx.mgr()
                .delegations
                .get(&dlg2.delegation_id)
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Running
        );
        let premature_row = fx
            .mgr()
            .journal
            .poll_items(orch_sid, 0)
            .ok()
            .flatten()
            .is_some_and(|snap| {
                snap.items.iter().any(|r| {
                    r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}completed")
                        && r.tool_id == dlg2.delegation_id
                })
            });
        assert!(!premature_row, "dlg2 must not complete when dlg1 finishes");

        // Release HOLD_TWO -> dlg2 completes on its own rebound turn_seq and records its row.
        std::fs::remove_file(&hold_path).ok();
        wait("dlg2 completed and row logged", || {
            let done = fx
                .mgr()
                .delegations
                .get(&dlg2.delegation_id)
                .ok()
                .flatten()
                .is_some_and(|d| d.status == BotDelegationStatus::Completed);
            let logged = fx
                .mgr()
                .journal
                .poll_items(orch_sid, 0)
                .ok()
                .flatten()
                .is_some_and(|snap| {
                    snap.items.iter().any(|r| {
                        r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}completed")
                            && r.tool_id == dlg2.delegation_id
                    })
                });
            done && logged
        });
    }

    #[test]
    fn prebound_delegation_prevents_depth_and_cycle_bypass_and_handles_fast_finish() {
        let fx = Fixture::with_fake("orch-prebind", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let bot_a = make_bot(&fx, "Alpha", true);
        let bot_b = make_bot(&fx, "Beta", true);
        let orch_sid = start_home(&fx, &orch);
        let sid_a = start_home(&fx, &bot_a);

        // Simulate running turn seq=1 (from orch -> bot_a) and a queued unrelated turn seq=2 (from bot_b -> bot_a).
        fx.mgr()
            .runtime
            .set_turn_meta_for_test(sid_a, 1, Some(1), None);
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-running-1".to_owned(),
                from_bot_id: Some(orch.id.clone()),
                from_session_id: Some(orch_sid),
                to_bot_id: bot_a.id.clone(),
                target_session_id: None,
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "active".to_owned(),
                depth: 1,
                chain: vec![orch.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 100,
                updated_at_ms: 100,
                completed_at_ms: None,
            })
            .unwrap();
        fx.mgr().bind_delegation_target(
            &fx.reg,
            "dlg-running-1",
            sid_a,
            Some(1),
            None,
            None,
            false,
        );
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-queued-2".to_owned(),
                from_bot_id: Some(bot_b.id.clone()),
                from_session_id: None,
                to_bot_id: bot_a.id.clone(),
                target_session_id: None,
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "queued".to_owned(),
                depth: 1,
                chain: vec![bot_b.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 101,
                updated_at_ms: 101,
                completed_at_ms: None,
            })
            .unwrap();
        fx.mgr()
            .bind_delegation_target(&fx.reg, "dlg-queued-2", sid_a, Some(2), None, None, false);

        // Must inherit dlg-running-1 (seq 1), NOT dlg-queued-2 (seq 2), so delegating back to orch is a cycle.
        let err = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&bot_a.id),
                Some(sid_a),
                orch.id.as_str(),
                None,
                "cycle back",
            )
            .unwrap_err();
        assert!(err.contains("cycle"), "expected cycle error, got: {err}");

        // Fast completion on bot_b must persist Completed without post-dispatch overwrite.
        let dlg_fast = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                bot_b.id.as_str(),
                Some("Fast".to_owned()),
                "즉시 끝나는 작업",
            )
            .unwrap();
        wait("fast delegation completed", || {
            fx.mgr()
                .delegations
                .get(&dlg_fast.delegation_id)
                .ok()
                .flatten()
                .is_some_and(|d| d.status == BotDelegationStatus::Completed)
        });
    }

    #[test]
    fn judge_in_background_rebinds_delegation_to_parallel_lane_and_row_meta() {
        use crate::bots::router::{RouteRequest, TurnRoute, TurnRouter};
        struct AlwaysSpawnParallel;
        impl TurnRouter for AlwaysSpawnParallel {
            fn route(&self, _req: &RouteRequest) -> Option<TurnRoute> {
                Some(TurnRoute::SpawnParallel {
                    title: "Judged parallel".to_owned(),
                    resolved_brief: "handle in lane".to_owned(),
                    write_intent: false,
                })
            }
        }

        let fx = Fixture::with_fake("orch-judge-rebind", FAKE_CLAUDE_ORCH);
        *lock(&fx.mgr().turn_router_override) = Some(Arc::new(AlwaysSpawnParallel));
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_home = start_home(&fx, &worker);

        let hold_path = fx.state.join("fake/hold");
        std::fs::write(&hold_path, "HOLD_HOME\n").unwrap();
        let dlg_home = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("Home hold".to_owned()),
                "HOLD_HOME main work",
            )
            .unwrap();
        wait("worker home busy", || fx.mgr().is_busy(worker_home));

        // Ambiguous prompt -> RuleRouter returns None -> queued on Home -> judge_in_background moves to lane!
        let dlg_judged = fx
            .mgr()
            .delegate_bot_task(
                &fx.reg,
                Some(&orch.id),
                Some(orch_sid),
                worker.id.as_str(),
                Some("Judged".to_owned()),
                "HOLD_HOME_LATER 확인",
            )
            .unwrap();
        wait(
            "judge_in_background rebound delegation to parallel lane",
            || {
                fx.mgr()
                    .delegations
                    .get(&dlg_judged.delegation_id)
                    .ok()
                    .flatten()
                    .is_some_and(|d| {
                        d.target_session_id.is_some()
                            && d.target_session_id != Some(worker_home)
                            && d.target_item_uid.is_some()
                            && d.target_item_number.is_some()
                    })
            },
        );

        let rebound = fx
            .mgr()
            .delegations
            .get(&dlg_judged.delegation_id)
            .unwrap()
            .unwrap();
        let meta_raw = fx
            .mgr()
            .journal
            .item_meta_json_for_test(
                orch_sid,
                &format!("delegation:{}:created", dlg_judged.delegation_id),
            )
            .expect("created row meta_json must exist");
        let meta: serde_json::Value = serde_json::from_str(&meta_raw).unwrap();
        assert_eq!(
            meta.get("target_session_id")
                .and_then(serde_json::Value::as_u64),
            rebound.target_session_id.map(|s| s.0)
        );
        assert_eq!(
            meta.get("target_item_uid").and_then(|v| v.as_str()),
            rebound.target_item_uid.as_deref()
        );
        assert_eq!(
            meta.get("target_item_number")
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            rebound.target_item_number
        );

        std::fs::remove_file(&hold_path).ok();
        wait("home and judged parallel delegations complete", || {
            fx.mgr()
                .delegations
                .get(&dlg_home.delegation_id)
                .ok()
                .flatten()
                .is_some_and(|d| d.status == BotDelegationStatus::Completed)
                && fx
                    .mgr()
                    .delegations
                    .get(&dlg_judged.delegation_id)
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.status == BotDelegationStatus::Completed)
        });
    }

    #[test]
    fn boot_reconcile_emits_failed_row_and_sender_callback_for_dead_delegations() {
        let fx = Fixture::with_fake("orch-reconcile-cb", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let paused_orch = make_bot(&fx, "PausedChief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let paused_sid = start_home(&fx, &paused_orch);

        fx.mgr()
            .store()
            .update_bot(
                UpdateBotParams {
                    bot_id: paused_orch.id.clone(),
                    name: None,
                    description: None,
                    emoji: FieldPatch::Unchanged,
                    avatar: FieldPatch::Unchanged,
                    agent_id: None,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                2_000,
            )
            .unwrap();

        for (id, from_bot, from_sid, dead_sid) in [
            ("dlg-boot-dead", &orch.id, orch_sid, SessionId(99_999)),
            (
                "dlg-boot-paused",
                &paused_orch.id,
                paused_sid,
                SessionId(99_998),
            ),
        ] {
            fx.mgr()
                .delegations
                .insert(BotDelegation {
                    delegation_id: id.to_owned(),
                    from_bot_id: Some(from_bot.clone()),
                    from_session_id: Some(from_sid),
                    to_bot_id: worker.id.clone(),
                    target_session_id: Some(dead_sid),
                    target_item_uid: None,
                    target_item_number: None,
                    title: None,
                    prompt: "interrupted work".to_owned(),
                    depth: 1,
                    chain: vec![from_bot.clone()],
                    status: BotDelegationStatus::Running,
                    result_summary: None,
                    error: None,
                    created_at_ms: 100,
                    updated_at_ms: 100,
                    completed_at_ms: None,
                })
                .unwrap();
        }

        fx.mgr().reconcile_delegations_on_boot(&fx.reg, 5_000);
        // Second call must be idempotent (no duplicate rows).
        fx.mgr().reconcile_delegations_on_boot(&fx.reg, 5_500);

        for (id, from_sid) in [("dlg-boot-dead", orch_sid), ("dlg-boot-paused", paused_sid)] {
            assert_eq!(
                fx.mgr().delegations.get(id).unwrap().unwrap().status,
                BotDelegationStatus::Failed
            );
            let snap = fx.mgr().journal.poll_items(from_sid, 0).unwrap().unwrap();
            let failed_rows = snap
                .items
                .iter()
                .filter(|r| {
                    r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}failed") && r.tool_id == id
                })
                .count();
            assert_eq!(failed_rows, 1, "expected exactly 1 failed row for {id}");
        }

        wait("sender callback delivered to active orchestrator", || {
            read_prompts(&fx)
                .iter()
                .any(|p| p.contains("dlg-boot-dead") && p.contains("failed"))
        });
        assert!(
            !read_prompts(&fx)
                .iter()
                .any(|p| p.contains("dlg-boot-paused")),
            "paused sender must not receive callback turn"
        );
    }

    #[test]
    fn pty_delegation_completes_and_fails_via_runtime_sink() {
        let fx = Fixture::with_fake("orch-pty-sink", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "PtyWorker", false);
        let orch_sid = start_home(&fx, &orch);
        let pty_sid = fx
            .mgr()
            .create_at_rest_bot_session(
                &fx.reg,
                &worker,
                None,
                BotSessionKind::Home,
                None,
                None,
                100,
            )
            .unwrap();
        if let Some(binding) = lock(fx.mgr().runtime.sessions_for_test()).get_mut(&pty_sid) {
            binding.owner_turn_pending = true;
        }
        fx.mgr()
            .runtime
            .set_turn_meta_for_test(pty_sid, 1, Some(1), None);
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-pty-ok".to_owned(),
                from_bot_id: Some(orch.id.clone()),
                from_session_id: Some(orch_sid),
                to_bot_id: worker.id.clone(),
                target_session_id: None,
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "pty ok".to_owned(),
                depth: 1,
                chain: vec![orch.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 100,
                updated_at_ms: 100,
                completed_at_ms: None,
            })
            .unwrap();
        fx.mgr()
            .bind_delegation_target(&fx.reg, "dlg-pty-ok", pty_sid, Some(1), None, None, false);

        fx.mgr()
            .runtime
            .on_inferred_turn_done(&fx.reg, fx.mgr().store(), None, None, pty_sid);
        assert_eq!(
            fx.mgr()
                .delegations
                .get("dlg-pty-ok")
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Completed
        );

        // Now test PTY StopFailure on turn_seq=2 without affecting queued turn_seq=3.
        if let Some(binding) = lock(fx.mgr().runtime.sessions_for_test()).get_mut(&pty_sid) {
            binding.owner_turn_pending = true;
        }
        fx.mgr()
            .runtime
            .set_turn_meta_for_test(pty_sid, 2, Some(2), None);
        for (id, seq) in [("dlg-pty-fail-2", 2_u64), ("dlg-pty-wait-3", 3_u64)] {
            fx.mgr()
                .delegations
                .insert(BotDelegation {
                    delegation_id: id.to_owned(),
                    from_bot_id: Some(orch.id.clone()),
                    from_session_id: Some(orch_sid),
                    to_bot_id: worker.id.clone(),
                    target_session_id: None,
                    target_item_uid: None,
                    target_item_number: None,
                    title: None,
                    prompt: id.to_owned(),
                    depth: 1,
                    chain: vec![orch.id.clone()],
                    status: BotDelegationStatus::Running,
                    result_summary: None,
                    error: None,
                    created_at_ms: 200,
                    updated_at_ms: 200,
                    completed_at_ms: None,
                })
                .unwrap();
            fx.mgr()
                .bind_delegation_target(&fx.reg, id, pty_sid, Some(seq), None, None, false);
        }
        let fail_ev = krill_proto::hook::HookEvent {
            id: krill_proto::hook::EventId {
                pid: 9901,
                unix_ns: 1_000_000,
            },
            agent: "claude".to_owned(),
            ppid: 9901,
            input: krill_proto::hook::Input::Complete,
            payload: json!({
                "hook_event_name": "StopFailure",
                "error": "provider error",
            })
            .to_string()
            .into_bytes(),
        };
        fx.mgr().runtime.on_hook_event_with_groups(
            &fx.reg,
            fx.mgr().store(),
            None,
            None,
            pty_sid,
            &fail_ev,
        );
        assert_eq!(
            fx.mgr()
                .delegations
                .get("dlg-pty-fail-2")
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Failed
        );
        assert_eq!(
            fx.mgr()
                .delegations
                .get("dlg-pty-wait-3")
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Running
        );
    }

    #[test]
    fn session_stop_reset_and_clear_cancel_running_and_needs_you_delegations() {
        let fx = Fixture::with_fake("orch-cancel-stop", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_sid = start_home(&fx, &worker);

        for (id, status) in [
            ("dlg-cancel-run", BotDelegationStatus::Running),
            ("dlg-cancel-needs", BotDelegationStatus::NeedsYou),
        ] {
            fx.mgr()
                .delegations
                .insert(BotDelegation {
                    delegation_id: id.to_owned(),
                    from_bot_id: Some(orch.id.clone()),
                    from_session_id: Some(orch_sid),
                    to_bot_id: worker.id.clone(),
                    target_session_id: Some(worker_sid),
                    target_item_uid: None,
                    target_item_number: None,
                    title: None,
                    prompt: id.to_owned(),
                    depth: 1,
                    chain: vec![orch.id.clone()],
                    status,
                    result_summary: None,
                    error: None,
                    created_at_ms: 100,
                    updated_at_ms: 100,
                    completed_at_ms: None,
                })
                .unwrap();
        }
        fx.mgr()
            .clear_bot_chat_session(&fx.reg, &worker.id, worker_sid, 2_000)
            .unwrap();
        for id in ["dlg-cancel-run", "dlg-cancel-needs"] {
            assert_eq!(
                fx.mgr().delegations.get(id).unwrap().unwrap().status,
                BotDelegationStatus::Canceled
            );
        }

        // Now test StopBotSession / cleanup_removed_session canceling an active delegation.
        let worker_sid2 = start_home(&fx, &worker);
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-cancel-stop".to_owned(),
                from_bot_id: Some(orch.id.clone()),
                from_session_id: Some(orch_sid),
                to_bot_id: worker.id.clone(),
                target_session_id: Some(worker_sid2),
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "stop me".to_owned(),
                depth: 1,
                chain: vec![orch.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 300,
                updated_at_ms: 300,
                completed_at_ms: None,
            })
            .unwrap();
        fx.mgr().cleanup_removed_session(worker_sid2, 3_000);
        assert_eq!(
            fx.mgr()
                .delegations
                .get("dlg-cancel-stop")
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Canceled
        );
        let snap = fx.mgr().journal.poll_items(orch_sid, 0).unwrap().unwrap();
        for id in ["dlg-cancel-run", "dlg-cancel-needs", "dlg-cancel-stop"] {
            assert!(
                snap.items.iter().any(|r| {
                    r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}canceled")
                        && r.tool_id == id
                }),
                "missing canceled row for {id}"
            );
        }
    }

    #[test]
    fn low_fixes_create_v2_precedence_journal_truncated_list_cap_and_tools_list_privacy() {
        use krill_proto::bots::CreateBotV2Params;

        let fx = Fixture::with_fake("orch-low-fixes", FAKE_CLAUDE_ORCH);

        // 1) CreateBotV2Params top-level overrides base.
        let make_v2 = |name: &str, top: Option<bool>, base: Option<bool>| {
            fx.mgr()
                .store()
                .create_bot_v2(
                    CreateBotV2Params {
                        base: CreateBotParams {
                            name: name.to_owned(),
                            agent_id: "claude".to_owned(),
                            description: format!("{name} bot"),
                            emoji: None,
                            avatar: None,
                            model: None,
                            effort: None,
                            permission_mode: Some(Permission::Yolo),
                            workspace: None,
                            template_id: None,
                            initial_soul: None,
                            can_orchestrate_bots: base,
                        },
                        slug: None,
                        avatar_color: None,
                        skills: Vec::new(),
                        events: Vec::new(),
                        can_orchestrate_bots: top,
                    },
                    1_000,
                )
                .unwrap()
        };
        let b_true = make_v2("TopTrue", Some(true), Some(false));
        let b_false = make_v2("TopFalse", Some(false), Some(true));
        let b_inherit = make_v2("TopNone", None, Some(true));
        assert!(b_true.can_orchestrate_bots);
        assert!(!b_false.can_orchestrate_bots);
        assert!(b_inherit.can_orchestrate_bots);

        // 2) read_bot_chat sets truncated = true when journal rows exceed limit.
        let worker_sid = start_home(&fx, &b_false);
        for i in 0..5_u64 {
            fx.mgr()
                .journal
                .append_item(
                    worker_sid,
                    &JournalItemInput {
                        item_key: format!("msg-{i}"),
                        turn_id: String::new(),
                        fence: 1,
                        kind: if i % 2 == 0 {
                            JournalItemKind::User
                        } else {
                            JournalItemKind::Assistant
                        },
                        text: format!("message {i}"),
                        title: String::new(),
                        tool_name: String::new(),
                        tool_id: String::new(),
                        file_path: String::new(),
                        is_error: false,
                        multi_select: false,
                        options: Vec::new(),
                        meta_json: "{}".to_owned(),
                    },
                    100 + i,
                )
                .unwrap();
        }
        let limited = fx
            .mgr()
            .read_bot_chat(&fx.reg, &b_false.id, Some(worker_sid), Some(3))
            .unwrap();
        assert_eq!(limited.messages.len(), 3);
        assert!(
            limited.truncated,
            "omitted older journal rows must set truncated=true"
        );
        let full = fx
            .mgr()
            .read_bot_chat(&fx.reg, &b_false.id, Some(worker_sid), Some(5))
            .unwrap();
        assert_eq!(full.messages.len(), 5);
        assert!(!full.truncated);

        // 3) ListBotDelegations enforces 512 KiB budget with UTF-8 safe truncation.
        let giant = "가".repeat(20_000);
        for i in 0..100_u64 {
            fx.mgr()
                .delegations
                .insert(BotDelegation {
                    delegation_id: format!("dlg-big-{i:03}"),
                    from_bot_id: Some(b_true.id.clone()),
                    from_session_id: None,
                    to_bot_id: b_false.id.clone(),
                    target_session_id: None,
                    target_item_uid: None,
                    target_item_number: None,
                    title: None,
                    prompt: giant.clone(),
                    depth: 1,
                    chain: vec![b_true.id.clone()],
                    status: BotDelegationStatus::Completed,
                    result_summary: Some(giant.clone()),
                    error: None,
                    created_at_ms: 1_000 + i,
                    updated_at_ms: 1_000 + i,
                    completed_at_ms: Some(1_001 + i),
                })
                .unwrap();
        }
        let list_resp = fx.mgr().handle_rpc(
            &fx.reg,
            BotRpcRequest::ListBotDelegations {
                bot_id: None,
                active_only: false,
                limit: Some(100),
            },
        );
        let BotRpcResponse::BotDelegations(items) = list_resp else {
            panic!("expected BotDelegations");
        };
        let encoded = serde_json::to_vec(&items).unwrap();
        assert!(
            encoded.len() <= MAX_LIST_BOT_DELEGATIONS_BYTES,
            "encoded {} > {MAX_LIST_BOT_DELEGATIONS_BYTES}",
            encoded.len()
        );
        assert!(items.len() < 100);
        assert_eq!(items[0].delegation_id, "dlg-big-099");

        // 4) tools/list hides orchestrator tools from non-private / unbound sessions.
        let private_sid = start_home(&fx, &b_true);
        let group_sid = fx
            .mgr()
            .create_at_rest_bot_session(
                &fx.reg,
                &b_true,
                None,
                BotSessionKind::Group,
                None,
                Some(("grp-1".to_owned(), "thr-1".to_owned())),
                2_000,
            )
            .unwrap();
        let handler = DaemonBuiltinMcpHandler {
            registry: Arc::downgrade(&fx.reg),
            manager: Arc::downgrade(fx.mgr()),
        };
        assert!(handler.can_orchestrate_bots(&b_true.id, Some(private_sid)));
        assert!(!handler.can_orchestrate_bots(&b_true.id, None));
        assert!(!handler.can_orchestrate_bots(&b_true.id, Some(group_sid)));
    }

    #[test]
    fn restart_bot_session_cancels_running_and_needs_you_delegations() {
        let fx = Fixture::with_fake("orch-restart-cancel", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_sid = start_home(&fx, &worker);

        for (id, status) in [
            ("dlg-restart-run", BotDelegationStatus::Running),
            ("dlg-restart-needs", BotDelegationStatus::NeedsYou),
        ] {
            fx.mgr()
                .delegations
                .insert(BotDelegation {
                    delegation_id: id.to_owned(),
                    from_bot_id: Some(orch.id.clone()),
                    from_session_id: Some(orch_sid),
                    to_bot_id: worker.id.clone(),
                    target_session_id: Some(worker_sid),
                    target_item_uid: None,
                    target_item_number: None,
                    title: None,
                    prompt: id.to_owned(),
                    depth: 1,
                    chain: vec![orch.id.clone()],
                    status,
                    result_summary: None,
                    error: None,
                    created_at_ms: 100,
                    updated_at_ms: 100,
                    completed_at_ms: None,
                })
                .unwrap();
        }

        let resp = fx.mgr().handle_rpc(
            &fx.reg,
            BotRpcRequest::RestartBotSession {
                bot_id: worker.id.clone(),
                session_id: Some(worker_sid),
            },
        );
        assert!(
            matches!(resp, BotRpcResponse::SessionStarted { .. }),
            "expected SessionStarted, got {resp:?}"
        );

        let snap = fx.mgr().journal.poll_items(orch_sid, 0).unwrap().unwrap();
        for id in ["dlg-restart-run", "dlg-restart-needs"] {
            let dlg = fx.mgr().delegations.get(id).unwrap().unwrap();
            assert_eq!(dlg.status, BotDelegationStatus::Canceled);
            assert_eq!(dlg.error.as_deref(), Some("bot session restarted"));
            assert!(
                snap.items.iter().any(|r| {
                    r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}canceled")
                        && r.tool_id == id
                }),
                "missing canceled row for {id}"
            );
        }
    }

    #[test]
    fn follow_route_stop_with_delegation_completes_instead_of_dropping() {
        use crate::bots::parallel::NewWork;
        use crate::bots::router::TurnRoute;
        use krill_proto::bots::BotItemStatus;

        let fx = Fixture::with_fake("orch-route-stop-dlg", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let orch_sid = start_home(&fx, &orch);
        let worker_home = start_home(&fx, &worker);
        let home_rec = fx.mgr().journal.get_session(worker_home).unwrap().unwrap();

        let item = fx
            .mgr()
            .open_lane(
                &fx.reg,
                &worker,
                &home_rec,
                None,
                &NewWork {
                    message: "HOLD_LANE long work",
                    title: "Long lane",
                    brief: "HOLD_LANE long work",
                    writes: false,
                },
            )
            .unwrap();
        let lane_sid = fx.mgr().lane_of(&worker.id, &item.uid).unwrap();
        // Mark the lane busy so `stop && self.has_work(lane_sid)` triggers.
        let _claim = fx.mgr().claim_turn(lane_sid, "HOLD_LANE");
        assert!(fx.mgr().has_work(lane_sid));

        // Prior delegation targeting the existing lane item should be canceled by `stop_lane`.
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-prior-lane".to_owned(),
                from_bot_id: Some(orch.id.clone()),
                from_session_id: Some(orch_sid),
                to_bot_id: worker.id.clone(),
                target_session_id: Some(lane_sid),
                target_item_uid: Some(item.uid.clone()),
                target_item_number: u32::try_from(item.number).ok(),
                title: None,
                prompt: "long work".to_owned(),
                depth: 1,
                chain: vec![orch.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 100,
                updated_at_ms: 100,
                completed_at_ms: None,
            })
            .unwrap();

        // New delegation ordering a plain stop on the running lane item.
        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-stop-order".to_owned(),
                from_bot_id: Some(orch.id.clone()),
                from_session_id: Some(orch_sid),
                to_bot_id: worker.id.clone(),
                target_session_id: None,
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: format!("stop #{}", item.number),
                depth: 1,
                chain: vec![orch.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 110,
                updated_at_ms: 110,
                completed_at_ms: None,
            })
            .unwrap();

        let placed = fx.mgr().follow_route_with_context(
            &fx.reg,
            &worker,
            &home_rec,
            &format!("stop #{}", item.number),
            None,
            TurnRoute::SteerActive {
                item_id: Some(item.uid.clone()),
                stop: true,
            },
            PromptOrigin::NonOwner,
            Some("dlg-stop-order"),
        );
        assert!(placed.is_some());
        let placed = placed.unwrap();
        assert_eq!(placed.session_id, lane_sid);
        assert_eq!(placed.item_uid.as_deref(), Some(item.uid.as_str()));

        let lane_item = fx.mgr().items.get_item(&item.uid).unwrap().unwrap();
        assert_eq!(lane_item.status, BotItemStatus::Canceled);

        let prior = fx.mgr().delegations.get("dlg-prior-lane").unwrap().unwrap();
        assert_eq!(prior.status, BotDelegationStatus::Canceled);

        let stop_dlg = fx.mgr().delegations.get("dlg-stop-order").unwrap().unwrap();
        assert_eq!(stop_dlg.status, BotDelegationStatus::Completed);
        assert_eq!(stop_dlg.target_session_id, Some(lane_sid));
        assert_eq!(stop_dlg.target_item_uid.as_deref(), Some(item.uid.as_str()));
        assert_eq!(stop_dlg.target_item_number, u32::try_from(item.number).ok());
        let snap = fx.mgr().journal.poll_items(orch_sid, 0).unwrap().unwrap();
        assert!(snap.items.iter().any(|r| {
            r.tool_name == format!("{CHAT_DELEGATION_ROW_PREFIX}completed")
                && r.tool_id == "dlg-stop-order"
        }));
    }

    #[test]
    fn emit_delegation_callback_runs_off_thread_without_blocking_on_home_launch_lock() {
        let fx = Fixture::with_fake("orch-async-cb", FAKE_CLAUDE_ORCH);
        let orch = make_bot(&fx, "Chief", true);
        let worker = make_bot(&fx, "Worker", false);
        let _orch_sid = start_home(&fx, &orch);
        let worker_sid = start_home(&fx, &worker);

        fx.mgr()
            .delegations
            .insert(BotDelegation {
                delegation_id: "dlg-async-cb".to_owned(),
                from_bot_id: Some(orch.id.clone()),
                // Force fallback delivery path which acquires `home_launch_lock(&orch.id)`.
                from_session_id: None,
                to_bot_id: worker.id.clone(),
                target_session_id: Some(worker_sid),
                target_item_uid: None,
                target_item_number: None,
                title: None,
                prompt: "async cb".to_owned(),
                depth: 1,
                chain: vec![orch.id.clone()],
                status: BotDelegationStatus::Running,
                result_summary: None,
                error: None,
                created_at_ms: 100,
                updated_at_ms: 100,
                completed_at_ms: None,
            })
            .unwrap();
        fx.mgr().bind_delegation_target(
            &fx.reg,
            "dlg-async-cb",
            worker_sid,
            Some(1),
            None,
            None,
            false,
        );

        let home_lock = fx.mgr().runtime.home_launch_lock(&orch.id);
        let home_guard = lock(&home_lock);
        // Must return immediately without deadlocking on `home_launch_lock`.
        fx.mgr().on_delegation_session_turn_finished(
            &fx.reg,
            worker_sid,
            Some(1),
            false,
            Some("async done"),
        );
        assert_eq!(
            fx.mgr()
                .delegations
                .get("dlg-async-cb")
                .unwrap()
                .unwrap()
                .status,
            BotDelegationStatus::Completed
        );
        drop(home_guard);

        wait("krill-delegation-cb delivered fallback prompt", || {
            read_prompts(&fx)
                .iter()
                .any(|p| p.contains("dlg-async-cb") && p.contains("async done"))
        });
    }
}
