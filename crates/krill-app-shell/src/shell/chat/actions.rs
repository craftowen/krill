//! Chat controls are adapters for a visible terminal prompt, not an agent RPC/ACK.
use super::*;
use krill_app_core::hosts::HostId;

#[derive(Clone)]
pub(super) struct RequestIdentity {
    pane: super::super::PaneId,
    host: HostId,
    pub(super) session: SessionId,
    epoch: u64,
    pub(super) key: String,
    index: usize,
    pub(super) item: ChatItem,
}

#[derive(Clone)]
pub(super) enum Submission {
    Sending,
    Awaiting,
    Confirmed,
    Failed,
    /// Some keys may have reached the TUI. Replaying a toggle could undo it.
    ReviewRequired,
}

impl RequestIdentity {
    pub(super) fn chat_key(&self) -> ChatKey {
        (self.host.clone(), self.session)
    }
}

impl Submission {
    pub(super) fn blocks_input(&self) -> bool {
        matches!(
            self,
            Self::Sending | Self::Awaiting | Self::Confirmed | Self::ReviewRequired
        )
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Sending => ctext::REQUEST_SENDING.get(),
            Self::Awaiting => ctext::REQUEST_QUEUED.get(),
            Self::Confirmed => ctext::REQUEST_CONFIRMED.get(),
            Self::Failed => ctext::REQUEST_FAILED.get(),
            Self::ReviewRequired => ctext::REQUEST_REVIEW.get(),
        }
    }
}

/// Require a recognizable prompt and the card's actual content. Generic approval
/// hints alone are insufficient: historical cards must never type into a shell.
fn screen_matches(item: &ChatItem, rows: &[Vec<Cell>]) -> bool {
    let screen = normalized(
        &rows
            .iter()
            .map(|row| row.iter().map(|cell| cell.ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let text = normalized(&item.text);
    let title = normalized(&item.title);
    match item.kind {
        ChatItemKind::Question => {
            ((!text.is_empty() && screen.contains(&text))
                || (!title.is_empty() && screen.contains(&title)))
                && !item.options.is_empty()
                && question_option_rows(
                    rows,
                    &item
                        .options
                        .iter()
                        .map(|opt| opt.label.clone())
                        .collect::<Vec<_>>(),
                )
                .is_some_and(|matched| matched.iter().all(Option::is_some))
                && detect_question_cursor_index(
                    rows,
                    &item
                        .options
                        .iter()
                        .map(|opt| opt.label.clone())
                        .collect::<Vec<_>>(),
                )
                .is_some()
        }
        ChatItemKind::Permission => {
            if text.chars().count() >= 8
                && screen.contains(&text)
                && ["(y/n)", "[y/n]"]
                    .iter()
                    .any(|hint| screen.to_lowercase().contains(hint))
            {
                return true;
            }
            if let Some(detected) = krill_proto::screen::prompt::detect(rows) {
                let prompt_text = match &detected {
                    krill_proto::screen::prompt::PromptKind::YesNo { prompt }
                    | krill_proto::screen::prompt::PromptKind::NumberedMenu { prompt, .. } => {
                        normalized(prompt)
                    }
                };
                if item.tool_name.eq_ignore_ascii_case("ExitPlanMode")
                    && matches!(
                        detected,
                        krill_proto::screen::prompt::PromptKind::NumberedMenu {
                            is_plan_approval: true,
                            ..
                        }
                    )
                {
                    return true;
                }
                if (!text.is_empty() && (screen.contains(&text) || prompt_text.contains(&text)))
                    || (!title.is_empty()
                        && (screen.contains(&title) || prompt_text.contains(&title)))
                {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

impl Shell {
    pub(super) fn chat_request_identity(
        &self,
        pane: super::super::PaneId,
        session: SessionId,
        index: usize,
        item: &ChatItem,
    ) -> RequestIdentity {
        let host = self.layout.host(pane).clone();
        let epoch = self
            .chat
            .logs
            .get(&(host.clone(), session))
            .map_or(0, |log| log.epoch);
        RequestIdentity {
            pane,
            host,
            session,
            epoch,
            key: format!("{}:{index}", item.tool_id),
            index,
            item: item.clone(),
        }
    }

    fn chat_request_binding_matches(&self, request: &RequestIdentity, cx: &gpui::App) -> bool {
        if !self.is_pane_chat_view(request.pane, cx)
            || self.layout.session(request.pane) != Some(request.session)
            || self.layout.host(request.pane) != &request.host
            || self.layout.file(request.pane).is_some()
        {
            return false;
        }
        let Some(log) = self.chat.logs.get(&request.chat_key()) else {
            return false;
        };
        if !log.bound
            || log.epoch != request.epoch
            || log.host.as_ref() != Some(&request.host)
            || log.binding.0.is_empty()
            || log.binding.1.is_empty()
        {
            return false;
        }
        let Some(index) = request.index.checked_sub(log.base_index) else {
            return false;
        };
        if log
            .items
            .get(index)
            .is_none_or(|item| item.as_ref() != &request.item)
            || log.answered.contains(&request.key)
        {
            return false;
        }
        // Only the most recent unresolved request (or any step in a trailing consecutive
        // Question batch), with no later conversation, can be backed by the current live prompt.
        !log.items.iter().skip(index + 1).any(|item| {
            if request.item.kind == ChatItemKind::Question && item.kind == ChatItemKind::Question {
                false
            } else {
                matches!(
                    item.kind,
                    ChatItemKind::Question
                        | ChatItemKind::Permission
                        | ChatItemKind::User
                        | ChatItemKind::Assistant
                        | ChatItemKind::ToolResult
                )
            }
        })
    }

    fn chat_request_transport_current(&self, request: &RequestIdentity, cx: &gpui::App) -> bool {
        !self.paste_queue.has_pending_for(request.pane)
            && self
                .sidebar
                .read(cx)
                .session_on(&request.host, request.session)
                .is_some_and(|session| {
                    matches!(
                        session.status.state,
                        krill_proto::control::AgentState::Waiting
                            | krill_proto::control::AgentState::Blocked
                    )
                })
            && self.chat_request_binding_matches(request, cx)
            && self.live.get(&request.pane).is_some_and(|live| {
                live.target
                    .as_ref()
                    .is_some_and(|target| target.host() == &request.host && target.is_current())
                    && live.pane.session() == Some(request.session)
                    && live.pane.is_linked()
                    && !live.suspended
                    && !live.pane.is_cold()
                    && !live.pane.is_closed()
                    && !live.pane.account_switching()
            })
    }

    pub(super) fn chat_request_is_current(
        &self,
        request: &RequestIdentity,
        cx: &gpui::App,
    ) -> bool {
        self.chat_request_transport_current(request, cx)
            && self.live.get(&request.pane).is_some_and(|live| {
                screen_matches(&request.item, &live.pane.screen().rows)
                    && (!request.item.multi_select
                        || checked_options(
                            &live.pane.screen().rows,
                            &request
                                .item
                                .options
                                .iter()
                                .map(|opt| opt.label.clone())
                                .collect::<Vec<_>>(),
                        )
                        .is_some())
            })
    }

    fn set_chat_submission(&mut self, request: &RequestIdentity, state: Submission) {
        if let Some(log) = self.chat.logs.get_mut(&request.chat_key())
            && log.epoch == request.epoch
        {
            log.submissions.insert(request.key.clone(), state);
            log.revision = log.revision.wrapping_add(1);
        }
    }

    fn plan_chat_question_steps(
        &self,
        request: &RequestIdentity,
        selected: &[usize],
        multi: bool,
    ) -> Option<Vec<Vec<u8>>> {
        let labels: Vec<_> = request
            .item
            .options
            .iter()
            .map(|opt| opt.label.clone())
            .collect();
        let mut cursor = self
            .live
            .get(&request.pane)
            .and_then(|live| detect_question_cursor_index(&live.pane.screen().rows, &labels))?;
        let mut steps = Vec::new();
        if multi {
            // Do not assume an empty checked set. Only automate a multiselect
            // when the live TUI exposes every checkbox state explicitly.
            let checked = self
                .live
                .get(&request.pane)
                .and_then(|live| checked_options(&live.pane.screen().rows, &labels))?;
            let desired: BTreeSet<_> = selected.iter().copied().collect();
            for &target in checked.symmetric_difference(&desired) {
                step_cursor(&mut steps, &mut cursor, target);
                steps.push(b" ".to_vec());
            }
        } else {
            step_cursor(&mut steps, &mut cursor, selected[0]);
        }
        steps.push(b"\r".to_vec());
        Some(steps)
    }

    pub(super) fn answer_chat_question(
        &mut self,
        request: RequestIdentity,
        selected: Vec<usize>,
        multi: bool,
        cx: &mut Context<Self>,
    ) {
        if selected.is_empty()
            || selected
                .iter()
                .any(|&index| index >= request.item.options.len())
            || request.item.multi_select != multi
        {
            return;
        }
        if !self.chat_request_is_current(&request, cx)
            || self.chat.logs.get(&request.chat_key()).is_some_and(|log| {
                log.submissions
                    .get(&request.key)
                    .is_some_and(Submission::blocks_input)
            })
        {
            return;
        }
        let Some(steps) = self.plan_chat_question_steps(&request, &selected, multi) else {
            return;
        };
        if let Some(log) = self.chat.logs.get_mut(&request.chat_key()) {
            log.multi_selected
                .insert(request.key.clone(), selected.into_iter().collect());
        }
        self.start_chat_request(request, steps, cx);
    }

    /// Submits all answered steps of a multi-question batch in ascending step order, waiting for
    /// the live TUI prompt to advance to each subsequent question before planning its keystrokes.
    pub(super) fn answer_chat_question_batch(
        &mut self,
        batch: Vec<(RequestIdentity, Vec<usize>, bool)>,
        cx: &mut Context<Self>,
    ) {
        let mut valid: Vec<(RequestIdentity, Vec<usize>, bool)> = batch
            .into_iter()
            .filter(|(req, selected, multi)| {
                !selected.is_empty()
                    && selected.iter().all(|&index| index < req.item.options.len())
                    && req.item.multi_select == *multi
            })
            .collect();
        let Some(start) = valid
            .iter()
            .position(|(req, _, _)| self.chat_request_is_current(req, cx))
        else {
            return;
        };
        valid.drain(..start);
        if valid.len() == 1 {
            if let Some((req, selected, multi)) = valid.into_iter().next() {
                self.answer_chat_question(req, selected, multi, cx);
            }
            return;
        }
        let key = valid[0].0.chat_key();
        if self.chat.logs.get(&key).is_some_and(|log| {
            valid.iter().any(|(req, _, _)| {
                log.submissions
                    .get(&req.key)
                    .is_some_and(Submission::blocks_input)
            })
        }) {
            return;
        }
        if let Some(log) = self.chat.logs.get_mut(&key) {
            for (req, selected, _) in &valid {
                log.multi_selected
                    .insert(req.key.clone(), selected.iter().copied().collect());
            }
        }
        let Some(first_steps) = self.plan_chat_question_steps(&valid[0].0, &valid[0].1, valid[0].2)
        else {
            return;
        };
        for (req, _, _) in &valid {
            self.set_chat_submission(req, Submission::Sending);
        }
        let task = cx.spawn(async move |this, cx| {
            let mut awaiting: Vec<RequestIdentity> = Vec::with_capacity(valid.len());
            let mut failed_rest: Vec<(RequestIdentity, Submission)> = Vec::new();
            let mut iter = valid.into_iter().enumerate();
            while let Some((step_pos, (request, selected, multi))) = iter.next() {
                let steps = if step_pos == 0 {
                    first_steps.clone()
                } else {
                    let mut planned = None;
                    for _ in 0..40 {
                        let ready = this
                            .update(cx, |this, cx| {
                                if !this.chat_request_is_current(&request, cx) {
                                    return None;
                                }
                                this.plan_chat_question_steps(&request, &selected, multi)
                            })
                            .ok()
                            .flatten();
                        if ready.is_some() {
                            planned = ready;
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                    }
                    let Some(steps) = planned else {
                        failed_rest.push((request, Submission::ReviewRequired));
                        for (_, (rem_req, _, _)) in iter {
                            failed_rest.push((rem_req, Submission::ReviewRequired));
                        }
                        break;
                    };
                    steps
                };
                let mut step_failed = false;
                for (sent, bytes) in steps.into_iter().enumerate() {
                    if sent > 0 {
                        cx.background_executor()
                            .timer(Duration::from_millis(60))
                            .await;
                    }
                    let ok = this
                        .update(cx, |this, cx| {
                            this.chat_request_is_current(&request, cx)
                                && this.send_to_chat_pane(request.pane, request.session, &bytes, cx)
                        })
                        .unwrap_or(false);
                    if !ok {
                        let status = if sent > 0 || step_pos > 0 {
                            Submission::ReviewRequired
                        } else {
                            Submission::Failed
                        };
                        failed_rest.push((request.clone(), status));
                        for (_, (rem_req, _, _)) in iter.by_ref() {
                            failed_rest.push((rem_req, Submission::ReviewRequired));
                        }
                        step_failed = true;
                        break;
                    }
                }
                if step_failed {
                    break;
                }
                this.update(cx, |this, cx| {
                    this.set_chat_submission(&request, Submission::Awaiting);
                    cx.notify();
                })
                .ok();
                awaiting.push(request);
            }
            if !failed_rest.is_empty() {
                this.update(cx, |this, cx| {
                    for (req, status) in failed_rest {
                        this.set_chat_submission(&req, status);
                    }
                    cx.notify();
                })
                .ok();
            }
            if awaiting.is_empty() {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(5)).await;
            this.update(cx, |this, cx| {
                let mut changed = false;
                for request in &awaiting {
                    if this.chat.logs.get(&request.chat_key()).is_some_and(|log| {
                        log.epoch == request.epoch
                            && matches!(
                                log.submissions.get(&request.key),
                                Some(Submission::Awaiting)
                            )
                    }) {
                        this.set_chat_submission(request, Submission::ReviewRequired);
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        });
        self.chat.request_tasks.insert(key, task);
        cx.notify();
    }

    pub(super) fn answer_chat_question_other(
        &mut self,
        request: RequestIdentity,
        option_index: usize,
        custom_text: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = custom_text.trim();
        if request.item.kind != ChatItemKind::Question
            || trimmed.is_empty()
            || trimmed.len() > 4096
            || trimmed.chars().any(char::is_control)
            || option_index >= request.item.options.len()
        {
            return;
        }
        if !self.chat_request_is_current(&request, cx)
            || self.chat.logs.get(&request.chat_key()).is_some_and(|log| {
                log.submissions
                    .get(&request.key)
                    .is_some_and(Submission::blocks_input)
            })
        {
            return;
        }
        let Some(live) = self.live.get(&request.pane) else {
            return;
        };
        let rows = &live.pane.screen().rows;
        let bracketed = live
            .pane
            .modes()
            .contains(krill_proto::term_modes::Modes::BRACKETED_PASTE);
        let expected = if request.item.text.trim().is_empty() {
            request.item.title.as_str()
        } else {
            request.item.text.as_str()
        };
        if let Ok(steps) = krill_proto::screen::prompt::verify_and_plan(
            rows,
            expected,
            &krill_proto::screen::prompt::PromptReply::Other {
                option_index,
                text: trimmed.to_owned(),
            },
            bracketed,
        ) {
            let relax_after = Some(steps.len().saturating_sub(2));
            self.start_chat_request_with_screen_guard(request, steps, relax_after, cx);
            return;
        }
        // Fallback for unnumbered AskUserQuestion menus matching exact option labels.
        let labels: Vec<String> = request
            .item
            .options
            .iter()
            .map(|opt| opt.label.clone())
            .collect();
        let Some(mut cursor) = detect_question_cursor_index(rows, &labels) else {
            return;
        };
        let mut steps = Vec::new();
        step_cursor(&mut steps, &mut cursor, option_index);
        if request.item.multi_select {
            steps.push(b" ".to_vec());
        } else {
            steps.push(b"\r".to_vec());
        }
        let payload = if bracketed {
            format!("\x1b[200~{trimmed}\x1b[201~").into_bytes()
        } else {
            trimmed.as_bytes().to_vec()
        };
        steps.push(payload);
        steps.push(b"\r".to_vec());
        let relax_after = Some(steps.len().saturating_sub(2));
        self.start_chat_request_with_screen_guard(request, steps, relax_after, cx);
    }

    fn numbered_menu_expected(
        prompt: &str,
        options: &[krill_proto::screen::prompt::PromptOption],
        is_plan_approval: bool,
        item: &ChatItem,
    ) -> String {
        if !prompt.trim().is_empty() {
            return prompt.to_owned();
        }
        if is_plan_approval
            && (item.tool_name.eq_ignore_ascii_case("ExitPlanMode")
                || item.title.eq_ignore_ascii_case("ExitPlanMode"))
            && let Some(first_label) = options
                .iter()
                .map(|o| o.label.trim())
                .find(|label| label.chars().count() >= 3)
        {
            return first_label.to_owned();
        }
        item.text.clone()
    }

    pub(super) fn approve_chat_permission_choice(
        &mut self,
        request: RequestIdentity,
        choice_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if request.item.kind != ChatItemKind::Permission {
            return;
        }
        if !self.chat_request_is_current(&request, cx) {
            return;
        }
        let Some(live) = self.live.get(&request.pane) else {
            return;
        };
        let rows = &live.pane.screen().rows;
        let bracketed = live
            .pane
            .modes()
            .contains(krill_proto::term_modes::Modes::BRACKETED_PASTE);
        let Some(detected) = krill_proto::screen::prompt::detect(rows) else {
            return;
        };
        let expected = match &detected {
            krill_proto::screen::prompt::PromptKind::NumberedMenu {
                prompt,
                options,
                is_plan_approval,
                ..
            } => Self::numbered_menu_expected(prompt, options, *is_plan_approval, &request.item),
            krill_proto::screen::prompt::PromptKind::YesNo { .. } => request.item.text.clone(),
        };
        let Ok(steps) = krill_proto::screen::prompt::verify_and_plan(
            rows,
            &expected,
            &krill_proto::screen::prompt::PromptReply::Choice(choice_idx),
            bracketed,
        ) else {
            return;
        };
        self.start_chat_request(request, steps, cx);
    }

    pub(super) fn approve_chat_permission(
        &mut self,
        request: RequestIdentity,
        yes: bool,
        cx: &mut Context<Self>,
    ) {
        if request.item.kind != ChatItemKind::Permission {
            return;
        }
        if let Some(live) = self.live.get(&request.pane)
            && let Some(krill_proto::screen::prompt::PromptKind::NumberedMenu {
                prompt,
                options,
                is_plan_approval,
                ..
            }) = krill_proto::screen::prompt::detect(&live.pane.screen().rows)
            && !options.is_empty()
        {
            let choice_idx = if yes {
                Some(0)
            } else {
                options.iter().rposition(|opt| {
                    let lower = opt.label.to_ascii_lowercase();
                    lower == "no"
                        || lower.starts_with("no,")
                        || lower.starts_with("no ")
                        || lower.contains("reject")
                        || lower.contains("deny")
                        || lower.contains("cancel")
                        || lower.contains("keep planning")
                        || lower.contains("don't")
                })
            };
            let Some(choice_idx) = choice_idx else {
                // CHAT-4: Never guess an arbitrary option or fall through to `n\r` on a live
                // `NumberedMenu` when no deny/cancel option matches.
                return;
            };
            let expected =
                Self::numbered_menu_expected(&prompt, &options, is_plan_approval, &request.item);
            let rows = &live.pane.screen().rows;
            let bracketed = live
                .pane
                .modes()
                .contains(krill_proto::term_modes::Modes::BRACKETED_PASTE);
            if let Ok(steps) = krill_proto::screen::prompt::verify_and_plan(
                rows,
                &expected,
                &krill_proto::screen::prompt::PromptReply::Choice(choice_idx),
                bracketed,
            ) {
                self.start_chat_request(request, steps, cx);
            }
            // CHAT-4: Never fall through to raw `y\r`/`n\r` on a live `NumberedMenu`, because
            // `n` is ignored and `\r` would silently approve cursor option 1 (`Yes`).
            return;
        }
        self.start_chat_request(
            request,
            vec![if yes {
                b"y\r".to_vec()
            } else {
                b"n\r".to_vec()
            }],
            cx,
        );
    }

    fn start_chat_request(
        &mut self,
        request: RequestIdentity,
        steps: Vec<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        self.start_chat_request_with_screen_guard(request, steps, None, cx);
    }

    fn start_chat_request_with_screen_guard(
        &mut self,
        request: RequestIdentity,
        steps: Vec<Vec<u8>>,
        relax_screen_after: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.chat_request_is_current(&request, cx)
            || self.chat.logs.get(&request.chat_key()).is_some_and(|log| {
                log.submissions
                    .get(&request.key)
                    .is_some_and(Submission::blocks_input)
            })
        {
            return;
        }
        self.set_chat_submission(&request, Submission::Sending);
        let key = request.chat_key();
        let task = cx.spawn(async move |this, cx| {
            for (sent, bytes) in steps.into_iter().enumerate() {
                if sent > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                }
                let ok = this
                    .update(cx, |this, cx| {
                        // Recheck identity for every key; once a custom "Other" answer has opened
                        // inline text input, verify transport/binding/state without requiring static
                        // option labels to stay unchanged (`CHAT-5`).
                        let still_current = if relax_screen_after.is_some_and(|after| sent >= after)
                        {
                            this.chat_request_transport_current(&request, cx)
                        } else {
                            this.chat_request_is_current(&request, cx)
                        };
                        still_current
                            && this.send_to_chat_pane(request.pane, request.session, &bytes, cx)
                    })
                    .unwrap_or(false);
                if !ok {
                    this.update(cx, |this, cx| {
                        this.set_chat_submission(
                            &request,
                            if sent > 0 {
                                Submission::ReviewRequired
                            } else {
                                Submission::Failed
                            },
                        );
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.set_chat_submission(&request, Submission::Awaiting);
                cx.notify();
            })
            .ok();
            // Queue delivery has no agent acceptance ACK. Bound the waiting
            // state and use the terminal for ambiguous retries instead of
            // replaying an approval that may already have been accepted.
            cx.background_executor().timer(Duration::from_secs(5)).await;
            this.update(cx, |this, cx| {
                if this.chat.logs.get(&request.chat_key()).is_some_and(|log| {
                    log.epoch == request.epoch
                        && matches!(
                            log.submissions.get(&request.key),
                            Some(Submission::Awaiting)
                        )
                }) {
                    this.set_chat_submission(&request, Submission::ReviewRequired);
                    cx.notify();
                }
            })
            .ok();
        });
        self.chat.request_tasks.insert(key, task);
        cx.notify();
    }

    /// Forks the conversation from a specific response/turn into a new chat tab via daemon IPC.
    pub(super) fn fork_chat_from_turn(
        &mut self,
        pane: super::super::PaneId,
        abs_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        let host = self.layout.host(pane).clone();
        let key = (host.clone(), session);
        let Some(turn_index) = self
            .chat
            .logs
            .get(&key)
            .and_then(|log| log.turn_index_for_abs_idx(abs_idx))
        else {
            self.notice = Some(ctext::FORK_FAILED.get().to_owned());
            cx.notify();
            return;
        };
        let tab_idx = self
            .layout
            .tabs()
            .iter()
            .position(|t| t.root.contains(pane))
            .unwrap_or_else(|| self.layout.active());
        let target = self.target_for_host(&host);
        let call = krill_app_core::agent_history::daemon_call_for(target);
        #[cfg(test)]
        let call = self.chat.poll_call.clone().unwrap_or(call);
        let req = Request::ForkChatSession {
            session,
            turn_index,
            message_id: None,
        };
        let done_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { call(&req) })
                .await;
            this.update(cx, |this, cx| {
                this.chat.fork_rewind_tasks.remove(&done_key);
                match reply {
                    Ok(Reply::ChatSessionForked {
                        session: forked_session,
                        ..
                    }) => {
                        this.change(true, cx, |l| {
                            l.new_tab_after(tab_idx);
                            if let Some(new_pane) = l.focused() {
                                l.set_host(new_pane, host.clone());
                                l.set_session(new_pane, forked_session);
                                l.set_chat_view(new_pane, true);
                            }
                        });
                    }
                    _ => {
                        this.notice = Some(ctext::FORK_FAILED.get().to_owned());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.chat.fork_rewind_tasks.insert(key, task);
        cx.notify();
    }

    /// Rewinds the conversation back to `abs_idx`'s turn via daemon IPC and refreshes the chat.
    pub(super) fn rewind_chat_to_turn(
        &mut self,
        pane: super::super::PaneId,
        abs_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.layout.session(pane) else {
            return;
        };
        let host = self.layout.host(pane).clone();
        let key = (host.clone(), session);
        let Some(turn_index) = self
            .chat
            .logs
            .get(&key)
            .and_then(|log| log.turn_index_for_abs_idx(abs_idx))
        else {
            self.notice = Some(ctext::REWIND_FAILED.get().to_owned());
            cx.notify();
            return;
        };
        let target = self.target_for_host(&host);
        let call = krill_app_core::agent_history::daemon_call_for(target);
        #[cfg(test)]
        let call = self.chat.poll_call.clone().unwrap_or(call);
        let req = Request::RewindChatSession {
            session,
            turn_index,
            message_id: None,
        };
        let done_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { call(&req) })
                .await;
            this.update(cx, |this, cx| {
                this.chat.fork_rewind_tasks.remove(&done_key);
                match reply {
                    Ok(Reply::ChatSessionRewound {
                        session: target_session,
                        retained_turns,
                    }) => {
                        if target_session != session {
                            this.change(true, cx, |l| {
                                l.rebind_session(&host, session, target_session);
                            });
                        }
                        let target_key = (host.clone(), target_session);
                        let log = this.chat.logs.entry(target_key).or_default();
                        log.offset = 0;
                        log.reset_transcript();
                        log.replace_on_next_poll = true;
                        this.notice = Some(
                            ctext::REWIND_DONE
                                .get()
                                .replace("{n}", &retained_turns.to_string()),
                        );
                        if this.layout.pane_exists(pane) {
                            this.poll_session_chat(pane, target_session, cx);
                        }
                    }
                    _ => {
                        this.notice = Some(ctext::REWIND_FAILED.get().to_owned());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.chat.fork_rewind_tasks.insert(key, task);
        cx.notify();
    }
}

pub(super) fn checked_options(rows: &[Vec<Cell>], labels: &[String]) -> Option<BTreeSet<usize>> {
    let matched = question_option_rows(rows, labels)?;
    let mut checked = BTreeSet::new();
    for (index, row) in matched.into_iter().enumerate() {
        if row?.checked? {
            checked.insert(index);
        }
    }
    Some(checked)
}

#[cfg(all(test, unix))]
mod fork_rewind_guard_tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::shell::tests::{open, state_path};
    use krill_proto::SessionId;
    use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};
    use krill_proto::control::{Reply, Request};

    #[gpui::test]
    fn fork_and_rewind_bail_on_paginated_log_and_do_not_clobber_request_tasks(
        cx: &mut gpui::TestAppContext,
    ) {
        const SESSION: SessionId = SessionId(891);
        let (shell, cx) = open(cx, state_path("fork-rewind-paginated-guard"));
        let calls: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let pane = shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, SESSION);
            s.layout.set_chat_view(pane, true);
            s.chat.poll_call = Some(Arc::new(move |req: &Request| {
                calls_ref.lock().unwrap().push(req.clone());
                Ok(Reply::ChatSessionForked {
                    session: SessionId(892),
                    forked_conversation_id: "22222222-2222-4333-8444-555555555555".into(),
                })
            }));
            s.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "paginated user".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "paginated assistant".into(),
                            ..Default::default()
                        },
                    ],
                    session_id: "fork-guard".into(),
                    transcript_path: "/fake/fork-guard.jsonl".into(),
                    ..Default::default()
                },
            );
            // Simulate paginated window with earlier turns still on disk.
            let key = super::super::local_key(SESSION);
            s.chat.logs.get_mut(&key).unwrap().earlier = Some(1024);
            cx.notify();
            pane
        });
        cx.run_until_parked();

        // Both fork and rewind must refuse to dispatch when earlier.is_some().
        shell.update(cx, |s, cx| {
            s.fork_chat_from_turn(pane, 1, cx);
            assert_eq!(s.notice.as_deref(), Some(ctext::FORK_FAILED.get()));
            s.notice = None;
            s.rewind_chat_to_turn(pane, 0, cx);
            assert_eq!(s.notice.as_deref(), Some(ctext::REWIND_FAILED.get()));
        });
        cx.run_until_parked();
        assert!(
            calls.lock().unwrap().is_empty(),
            "paginated fork/rewind must never send a fallback turn_index=0 RPC"
        );

        // With full history loaded, fork uses fork_rewind_tasks without overwriting request_tasks.
        let key = super::super::local_key(SESSION);
        shell.update(cx, |s, cx| {
            s.chat.logs.get_mut(&key).unwrap().earlier = None;
            let sentinel = cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            });
            s.chat.request_tasks.insert(key.clone(), sentinel);
            s.fork_chat_from_turn(pane, 1, cx);
            assert!(
                s.chat.request_tasks.contains_key(&key),
                "fork must not overwrite interactive request_tasks slot"
            );
            assert!(
                s.chat.fork_rewind_tasks.contains_key(&key),
                "fork must track its in-flight task in fork_rewind_tasks"
            );
        });
        cx.run_until_parked();
        shell.read_with(cx, |s, _| {
            assert!(s.chat.request_tasks.contains_key(&key));
            assert!(!s.chat.fork_rewind_tasks.contains_key(&key));
        });
    }
}
