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
        if self.chat.fork_rewind_tasks.contains_key(&key) {
            return;
        }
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
        if host.is_remote() && target.is_none() {
            self.notice = Some(ctext::FORK_FAILED.get().to_owned());
            cx.notify();
            return;
        }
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
        if self.chat.fork_rewind_tasks.contains_key(&key) {
            return;
        }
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
        if host.is_remote() && target.is_none() {
            self.notice = Some(ctext::REWIND_FAILED.get().to_owned());
            cx.notify();
            return;
        }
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
                        let target_key = (host.clone(), target_session);
                        if target_session != session {
                            let bot_sidebar_rebound = this.sidebar.update(cx, |sidebar, cx| {
                                sidebar.rebind_bot_session(&host, session, target_session, cx)
                            });
                            let bot_ui_rebound =
                                this.rebind_bot_session_ui(&host, session, target_session);
                            this.change_with_policy_and_hook(
                                true,
                                super::super::close::Policy::Preserve,
                                cx,
                                |l| l.rebind_session(&host, session, target_session),
                                |this, rebound_panes| {
                                    this.rebind_chat_session(
                                        &host,
                                        session,
                                        target_session,
                                        &rebound_panes,
                                    );
                                },
                            );
                            this.on_chat_session_rebound(&host, session, target_session, cx);
                            if bot_sidebar_rebound || bot_ui_rebound {
                                this.refresh_bots_for_host(&host, true, cx);
                            }
                        }
                        // Cancel any in-flight poll and advance poll_generations so a stale
                        // pre-rewind poll cannot overwrite the rewound conversation.
                        this.chat.poll_tasks.remove(&done_key);
                        this.chat.poll_tasks.remove(&target_key);
                        this.chat.next_poll_generation =
                            this.chat.next_poll_generation.wrapping_add(1);
                        let rewind_generation = this.chat.next_poll_generation;
                        if target_key != done_key {
                            this.chat
                                .poll_generations
                                .insert(target_key.clone(), rewind_generation);
                        }
                        this.chat
                            .poll_generations
                            .insert(done_key, rewind_generation);
                        let log = this.chat.logs.entry(target_key).or_default();
                        log.offset = 0;
                        log.reset_transcript();
                        log.replace_on_next_poll = true;
                        this.notice = Some(
                            ctext::REWIND_DONE
                                .get()
                                .replace("{n}", &retained_turns.to_string()),
                        );
                        if this.layout.pane_exists(pane)
                            && this.layout.host(pane) == &host
                            && this.layout.session(pane) == Some(target_session)
                        {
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

    /// Toggles an option index on an active multi-select structured `BotPendingPromptRequest`.
    pub(super) fn toggle_bot_structured_prompt_option(
        &mut self,
        key: &ChatKey,
        request_id: &str,
        option_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let entry = self
            .chat
            .bot_structured_prompt_selected
            .entry((key.clone(), request_id.to_owned()))
            .or_default();
        if !entry.remove(&option_idx) {
            entry.insert(option_idx);
        }
        cx.notify();
    }

    /// Answers an active structured `BotPendingPromptRequest` via `RespondBotStructuredPrompt` (`v0.5.20`).
    pub(super) fn respond_bot_structured_prompt(
        &mut self,
        key: &ChatKey,
        request_id: String,
        approved: bool,
        answer_text: Option<String>,
        selected_options: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(bot_id) = self.bound_bot_id_for_chat(key, cx) else {
            return;
        };
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            self.notice = Some(
                krill_app_core::i18n::catalog::bots::DAEMON_UNAVAILABLE
                    .get()
                    .to_owned(),
            );
            cx.notify();
            return;
        };
        if self.chat.bot_structured_prompt_pending.get(key) == Some(&request_id) {
            return;
        }
        self.chat
            .bot_structured_prompt_pending
            .insert(key.clone(), request_id.clone());
        let task_key = key.clone();
        let session = key.1;
        let req_id_bg = request_id.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::respond_bot_structured_prompt(
                        &rpc,
                        bot_id,
                        session,
                        req_id_bg,
                        approved,
                        answer_text,
                        selected_options,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.chat.bot_structured_prompt_tasks.remove(&task_key);
                this.chat.bot_structured_prompt_pending.remove(&task_key);
                match res {
                    Ok(maybe_snap) => {
                        this.chat
                            .bot_structured_prompt_selected
                            .remove(&(task_key.clone(), request_id.clone()));
                        this.chat
                            .bot_structured_prompt_inputs
                            .remove(&(task_key.clone(), request_id.clone()));
                        this.chat
                            .bot_structured_prompt_input_subs
                            .remove(&(task_key.clone(), request_id.clone()));
                        if let Some(snap) = maybe_snap {
                            this.apply_bot_chat_state(&task_key, snap, cx);
                        } else if let Some(st) = this.chat.bot_chat_states.get_mut(&task_key)
                            && st
                                .pending_prompt
                                .as_ref()
                                .is_some_and(|p| p.request_id == request_id)
                        {
                            st.pending_prompt = None;
                        }
                        this.refresh_bot_chat_state(&task_key, cx);
                        this.poll_visible_chats(cx);
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.chat
            .bot_structured_prompt_tasks
            .insert(key.clone(), task);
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

    #[gpui::test]
    fn fork_and_rewind_refuse_disconnected_remote_host_without_falling_back_to_local(
        cx: &mut gpui::TestAppContext,
    ) {
        const SESSION: SessionId = SessionId(892);
        let remote_host = HostId::Remote("offline-remote-host".into());
        let (shell, cx) = open(cx, state_path("fork-rewind-disconnected-remote"));
        let calls: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let pane = shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_host(pane, remote_host.clone());
            s.layout.set_session(pane, SESSION);
            s.layout.set_chat_view(pane, true);
            // Remote host intentionally has no entry in `host_targets` (disconnected).
            assert!(s.target_for_host(&remote_host).is_none());
            s.chat.poll_call = Some(Arc::new(move |req: &Request| {
                calls_ref.lock().unwrap().push(req.clone());
                Ok(Reply::ChatSessionForked {
                    session: SessionId(999),
                    forked_conversation_id: "44444444-4444-4333-8444-555555555555".into(),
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
                            text: "remote user".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "remote reply".into(),
                            ..Default::default()
                        },
                    ],
                    session_id: "remote-sess".into(),
                    transcript_path: "/remote/sess.jsonl".into(),
                    ..Default::default()
                },
            );
            cx.notify();
            pane
        });
        cx.run_until_parked();

        let key = (remote_host, SESSION);
        shell.update(cx, |s, cx| {
            s.fork_chat_from_turn(pane, 1, cx);
            assert_eq!(s.notice.as_deref(), Some(ctext::FORK_FAILED.get()));
            assert!(!s.chat.fork_rewind_tasks.contains_key(&key));

            s.notice = None;
            s.rewind_chat_to_turn(pane, 0, cx);
            assert_eq!(s.notice.as_deref(), Some(ctext::REWIND_FAILED.get()));
            assert!(!s.chat.fork_rewind_tasks.contains_key(&key));
        });
        cx.run_until_parked();
        assert!(
            calls.lock().unwrap().is_empty(),
            "disconnected remote host must fail fast without invoking local krilld"
        );
    }

    #[gpui::test]
    fn fork_and_rewind_ignore_duplicate_requests_while_in_flight(cx: &mut gpui::TestAppContext) {
        const SESSION: SessionId = SessionId(893);
        let (shell, cx) = open(cx, state_path("fork-rewind-inflight-guard"));
        let calls: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let pane = shell.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, SESSION);
            s.layout.set_chat_view(pane, true);
            s.chat.poll_call = Some(Arc::new(move |req: &Request| {
                calls_ref.lock().unwrap().push(req.clone());
                Ok(Reply::ChatSessionForked {
                    session: SessionId(894),
                    forked_conversation_id: "33333333-3333-4333-8444-555555555555".into(),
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
                            text: "first user".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "first reply".into(),
                            ..Default::default()
                        },
                    ],
                    session_id: "inflight-guard".into(),
                    transcript_path: "/fake/inflight-guard.jsonl".into(),
                    ..Default::default()
                },
            );
            let key = super::super::local_key(SESSION);
            // Simulate an already in-flight fork/rewind task for this session.
            let pending = cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            });
            s.chat.fork_rewind_tasks.insert(key, pending);
            cx.notify();
            pane
        });
        cx.run_until_parked();

        shell.update(cx, |s, cx| {
            s.fork_chat_from_turn(pane, 1, cx);
            s.rewind_chat_to_turn(pane, 0, cx);
        });
        cx.run_until_parked();

        assert!(
            calls.lock().unwrap().is_empty(),
            "duplicate fork/rewind calls while a task is in flight must return early without sending RPCs"
        );
        let key = super::super::local_key(SESSION);
        shell.read_with(cx, |s, _| {
            assert!(
                s.chat.fork_rewind_tasks.contains_key(&key),
                "in-flight fork/rewind task must remain intact"
            );
        });
    }

    #[gpui::test]
    fn rewind_rebinds_chat_state_bumps_poll_generation_and_skips_poll_if_navigated(
        cx: &mut gpui::TestAppContext,
    ) {
        use krill_proto::agent_history::{Action, Response};

        const OLD_SESSION: SessionId = SessionId(895);
        const NEW_SESSION: SessionId = SessionId(896);
        const OTHER_SESSION: SessionId = SessionId(897);

        let (shell, cx) = open(cx, state_path("rewind-rebind-and-poll-guard"));
        let calls: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);

        let pane = shell.update(cx, |s, cx| {
            s.paths = Some(krill_proto::daemon::Paths {
                socket: "/unused".into(),
                holder: "/unused".into(),
                krilld: "/unused".into(),
            });
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, OLD_SESSION);
            s.layout.set_chat_view(pane, true);
            s.chat.poll_call = Some(Arc::new(move |req: &Request| {
                calls_ref.lock().unwrap().push(req.clone());
                match req {
                    Request::RewindChatSession { .. } => Ok(Reply::ChatSessionRewound {
                        session: NEW_SESSION,
                        retained_turns: 1,
                    }),
                    Request::AgentHistory(Action::ChatPoll { .. }) => Ok(Reply::AgentHistory(
                        Response::ChatPolled(ChatPollSnapshot {
                            agent: "claude".into(),
                            bound: true,
                            items: vec![ChatItem {
                                kind: ChatItemKind::User,
                                text: "rewound user".into(),
                                ..Default::default()
                            }],
                            session_id: "rewound-session".into(),
                            transcript_path: "/fake/rewound.jsonl".into(),
                            ..Default::default()
                        }),
                    )),
                    _ => Err(std::io::ErrorKind::InvalidInput.into()),
                }
            }));
            s.apply_chat_poll(
                OLD_SESSION,
                ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "turn 0".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "reply 0".into(),
                            ..Default::default()
                        },
                    ],
                    session_id: "old-session".into(),
                    transcript_path: "/fake/old.jsonl".into(),
                    ..Default::default()
                },
            );
            let old_key = super::super::local_key(OLD_SESSION);
            s.chat
                .sent_history
                .insert(old_key.clone(), vec!["remembered prompt".into()]);
            s.chat
                .history_saved_draft
                .insert(old_key.clone(), "in-progress draft".into());
            let stale_poll = cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            });
            s.chat.poll_tasks.insert(old_key.clone(), stale_poll);
            s.chat.poll_generations.insert(old_key, 1);
            s.chat.next_poll_generation = 1;
            cx.notify();
            pane
        });
        cx.run_until_parked();

        shell.update(cx, |s, cx| {
            s.rewind_chat_to_turn(pane, 0, cx);
        });
        cx.run_until_parked();

        let old_key = super::super::local_key(OLD_SESSION);
        let new_key = super::super::local_key(NEW_SESSION);
        shell.read_with(cx, |s, _| {
            assert_eq!(s.layout.session(pane), Some(NEW_SESSION));
            assert!(
                !s.chat.sent_history.contains_key(&old_key),
                "retired session must not retain orphaned sent_history"
            );
            assert_eq!(
                s.chat.sent_history.get(&new_key),
                Some(&vec!["remembered prompt".to_owned()])
            );
            assert_eq!(
                s.chat.history_saved_draft.get(&new_key).map(String::as_str),
                Some("in-progress draft")
            );
            assert!(
                s.chat.poll_generations.get(&old_key).copied().unwrap_or(0) > 1,
                "rewind must bump poll_generations for retired key"
            );
            assert!(
                s.chat.poll_generations.get(&new_key).copied().unwrap_or(0) > 1,
                "rewind must bump poll_generations for target key"
            );
        });
        let sent = calls.lock().unwrap().clone();
        assert!(
            sent.iter().any(|r| matches!(
                r,
                Request::AgentHistory(Action::ChatPoll {
                    session,
                    ..
                }) if *session == NEW_SESSION
            )),
            "rewind must poll the rebound target session when pane still shows it"
        );

        // If the pane navigates elsewhere while rewind is in flight, completion must NOT poll
        // the rewound target session into the navigated pane.
        calls.lock().unwrap().clear();
        let calls_nav = Arc::clone(&calls);
        shell.update(cx, |s, cx| {
            s.chat.poll_call = Some(Arc::new(move |req: &Request| {
                calls_nav.lock().unwrap().push(req.clone());
                if matches!(req, Request::RewindChatSession { .. }) {
                    return Ok(Reply::ChatSessionRewound {
                        session: NEW_SESSION,
                        retained_turns: 1,
                    });
                }
                Ok(Reply::AgentHistory(Response::ChatPolled(
                    ChatPollSnapshot::default(),
                )))
            }));
            s.rewind_chat_to_turn(pane, 0, cx);
            // Navigate the pane away before the queued rewind RPC task finishes.
            s.layout.set_session(pane, OTHER_SESSION);
            cx.notify();
        });
        cx.run_until_parked();

        shell.read_with(cx, |s, _| {
            assert_eq!(s.layout.session(pane), Some(OTHER_SESSION));
        });
        let nav_sent = calls.lock().unwrap().clone();
        assert!(
            nav_sent
                .iter()
                .any(|r| matches!(r, Request::RewindChatSession { .. })),
            "rewind RPC must have executed"
        );
        assert!(
            !nav_sent
                .iter()
                .any(|r| matches!(r, Request::AgentHistory(Action::ChatPoll { .. }))),
            "rewind completion must not poll a pane that navigated to a different session"
        );
    }
}
