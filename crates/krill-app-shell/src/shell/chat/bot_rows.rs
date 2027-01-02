//! Reading a bot chat's prompts the way Orca draws them: which automation started a turn,
//! automation result/wait lines, created-bot receipts, and typed-by / connector-asker tags.

/// The bot schedule whose prompt started this turn (Orca's automation run row says
/// "Scheduled · {name}" over it).
pub(super) fn scheduled_run<'a>(
    prompt: &str,
    schedules: &'a [(String, String)],
) -> Option<&'a str> {
    let prompt = prompt.trim();
    schedules
        .iter()
        .find(|(_, scheduled)| !scheduled.trim().is_empty() && scheduled.trim() == prompt)
        .map(|(name, _)| name.as_str())
}

/// Optional sender tag above a user prompt (`NativeChatTypedByTag` / `NativeChatConnectorAskerTag`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PromptSenderTag {
    TypedBy(String),
    ConnectorAsker { source: String, name: String },
}

/// Strips a leading `[Typed by <name>]` or `[via <source> · <name>]` tag from a user prompt.
pub(super) fn parse_prompt_sender_tag(text: &str) -> (Option<PromptSenderTag>, &str) {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("[Typed by ")
        && let Some((name, body)) = rest.split_once(']')
        && !name.trim().is_empty()
    {
        return (
            Some(PromptSenderTag::TypedBy(name.trim().to_owned())),
            body.trim_start_matches(['\n', '\r', ' ']),
        );
    }
    if let Some(rest) = trimmed.strip_prefix("[Connector:")
        && let Some((meta, body)) = rest.split_once(']')
        && let Some((source, name)) = meta.split_once('|')
        && !source.trim().is_empty()
        && !name.trim().is_empty()
    {
        return (
            Some(PromptSenderTag::ConnectorAsker {
                source: source.trim().to_owned(),
                name: name.trim().to_owned(),
            }),
            body.trim_start_matches(['\n', '\r', ' ']),
        );
    }
    (None, text)
}

/// Automation result or wait marker row (`NativeChatAutomationResultRow` / `NativeChatWaitRow`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AutomationInlineRow {
    Result { name: String, summary: String },
    Wait { label: String },
}

pub(super) fn parse_automation_inline_row(text: &str) -> Option<AutomationInlineRow> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("[Krill automation result: ")
        && let Some((name, summary)) = rest.split_once(']')
    {
        return Some(AutomationInlineRow::Result {
            name: name.trim().to_owned(),
            summary: summary.trim().to_owned(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("[Krill wait: ")
        && let Some(label) = rest.strip_suffix(']')
    {
        return Some(AutomationInlineRow::Wait {
            label: label.trim().to_owned(),
        });
    }
    None
}

/// Bot created event row (`NativeChatBotCreatedRow`).
pub(super) fn parse_bot_created_row(text: &str) -> Option<(String, Option<String>)> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("[Krill bot created: ")?;
    let inner = rest.strip_suffix(']')?;
    if let Some((name, id)) = inner.split_once('|') {
        Some((name.trim().to_owned(), Some(id.trim().to_owned())))
    } else if !inner.trim().is_empty() {
        Some((inner.trim().to_owned(), None))
    } else {
        None
    }
}

/// One parsed worker-mail entry inside a `[Krill orchestration] Unread worker mail...` prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OrchestrationMailItem {
    pub item_number: Option<u64>,
    pub title: String,
    pub msg_type: String,
    pub from: String,
}

/// Parsed internal orchestration wake prompt so it never renders as a user bubble.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OrchestrationMailRow {
    pub items: Vec<OrchestrationMailItem>,
    pub raw: String,
}

/// Returns true for `[Krill orchestration]` wake prompts (excluding legacy `Unread mail.`
/// notices which are handled by `work_run::parse_inbound_notice`).
pub(crate) fn is_orchestration_mail_prompt(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with("[Krill orchestration]")
        && !trimmed.starts_with("[Krill orchestration] Unread mail.")
}

/// Parses a `[Krill orchestration]` worker-mail wake prompt into structured items plus raw text.
pub(super) fn parse_orchestration_mail_row(text: &str) -> Option<OrchestrationMailRow> {
    let trimmed = text.trim();
    if !is_orchestration_mail_prompt(trimmed) {
        return None;
    }
    let mut items = Vec::new();
    for line in trimmed.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("- item #") {
            let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits_len > 0
                && let Some((num_str, after_raw)) = rest.split_at_checked(digits_len)
                && let Ok(num) = num_str.parse::<u64>()
            {
                let after_num = after_raw.trim_start();
                let (title, meta) = if let Some(titled) = after_num.strip_prefix('(') {
                    if let Some((t, rest_meta)) = titled.split_once(") | ") {
                        (t.trim().to_owned(), rest_meta)
                    } else if let Some((t, _)) = titled.rsplit_once(')') {
                        (t.trim().to_owned(), "")
                    } else {
                        (String::new(), after_num)
                    }
                } else {
                    (
                        String::new(),
                        after_num
                            .strip_prefix('|')
                            .map_or(after_num, str::trim_start),
                    )
                };
                let head_seg = meta.split(" | ").next().unwrap_or(meta).trim();
                let (msg_type, from) = if let Some((ty, who)) = head_seg.split_once(" from ") {
                    (ty.trim().to_owned(), who.trim().to_owned())
                } else {
                    (head_seg.to_owned(), String::new())
                };
                items.push(OrchestrationMailItem {
                    item_number: Some(num),
                    title,
                    msg_type,
                    from,
                });
            }
        }
    }
    Some(OrchestrationMailRow {
        items,
        raw: trimmed.to_owned(),
    })
}

/// Formats the collapsed single-line label for an orchestration mail row using the i18n catalog.
/// Never includes raw machine tokens (`run=`, `dispatch=`, `msg=`, `Read with:`).
pub(super) fn format_orchestration_mail_summary(row: &OrchestrationMailRow) -> String {
    use krill_app_core::i18n::catalog::chat as ctext;
    match row.items.as_slice() {
        [] => ctext::ORCH_MAIL_SUMMARY_GENERIC.get().to_owned(),
        [item] => {
            let kind = match item.msg_type.as_str() {
                "worker_done" => ctext::ORCH_KIND_DONE.get(),
                "question" => ctext::ORCH_KIND_QUESTION.get(),
                "escalation" => ctext::ORCH_KIND_ESCALATION.get(),
                "decision_gate" => ctext::ORCH_KIND_DECISION.get(),
                _ => ctext::ORCH_KIND_UPDATE.get(),
            };
            if let Some(num) = item.item_number {
                let item_label = if item.title.is_empty() {
                    format!("#{num}")
                } else {
                    format!("#{num} {}", item.title)
                };
                ctext::ORCH_MAIL_SUMMARY_ONE.format(&[("item", &item_label), ("kind", kind)])
            } else if !item.from.is_empty() {
                ctext::ORCH_MAIL_SUMMARY_PLAIN.format(&[("worker", &item.from), ("kind", kind)])
            } else {
                ctext::ORCH_MAIL_SUMMARY_GENERIC.get().to_owned()
            }
        }
        [first, rest @ ..] => {
            let first_label = first
                .item_number
                .map(|n| format!("#{n}"))
                .or_else(|| (!first.from.is_empty()).then(|| first.from.clone()))
                .unwrap_or_else(|| ctext::ORCH_MAIL_LABEL.get().to_owned());
            ctext::ORCH_MAIL_SUMMARY_MANY.format(&[
                ("n", &row.items.len().to_string()),
                ("first", &first_label),
                ("rest", &rest.len().to_string()),
            ])
        }
    }
}

/// Returns `true` when `item` is a structured `krill:delegation:*` journal row.
pub(super) fn is_delegation_row(item: &krill_proto::agent_history::ChatItem) -> bool {
    item.tool_name
        .starts_with(krill_proto::bots::CHAT_DELEGATION_ROW_PREFIX)
}

/// Returns the lifecycle event suffix (`created`, `needs_you`, `completed`, `failed`, `canceled`)
/// for a `krill:delegation:*` row.
pub(super) fn delegation_event(item: &krill_proto::agent_history::ChatItem) -> Option<&str> {
    item.tool_name
        .strip_prefix(krill_proto::bots::CHAT_DELEGATION_ROW_PREFIX)
        .filter(|ev| !ev.is_empty())
}

/// Maps a `krill:delegation:<event>` suffix to a [`krill_proto::bots::BotDelegationStatus`].
pub(super) fn delegation_status_from_event(
    event: &str,
    is_error: bool,
) -> krill_proto::bots::BotDelegationStatus {
    use krill_proto::bots::BotDelegationStatus;
    match event.trim().to_ascii_lowercase().as_str() {
        "needs_you" => BotDelegationStatus::NeedsYou,
        "completed" => BotDelegationStatus::Completed,
        "failed" => BotDelegationStatus::Failed,
        "canceled" | "cancelled" => BotDelegationStatus::Canceled,
        _ => {
            if is_error {
                BotDelegationStatus::Failed
            } else {
                BotDelegationStatus::Running
            }
        }
    }
}

/// Localized badge label for a [`krill_proto::bots::BotDelegationStatus`].
pub(super) fn delegation_status_label(
    status: krill_proto::bots::BotDelegationStatus,
) -> &'static str {
    use krill_app_core::i18n::catalog::chat as ctext;
    use krill_proto::bots::BotDelegationStatus;
    match status {
        BotDelegationStatus::Running => ctext::DELEGATION_STATUS_RUNNING.get(),
        BotDelegationStatus::NeedsYou => ctext::DELEGATION_STATUS_NEEDS_YOU.get(),
        BotDelegationStatus::Completed => ctext::DELEGATION_STATUS_COMPLETED.get(),
        BotDelegationStatus::Failed => ctext::DELEGATION_STATUS_FAILED.get(),
        BotDelegationStatus::Canceled => ctext::DELEGATION_STATUS_CANCELED.get(),
    }
}

/// Parses fallback `(target_label, detail)` from the daemon-formatted delegation text
/// (`"Delegation <event> (<target>): <detail>"` or `"Delegation <event>: <target>"`).
pub(super) fn fallback_delegation_target_and_detail(text: &str) -> (Option<&str>, Option<&str>) {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("Delegation ") else {
        return (None, (!trimmed.is_empty()).then_some(trimmed));
    };
    if let Some((head, detail)) = rest.split_once("): ")
        && let Some((_, target)) = head.split_once(" (")
    {
        let t = target.trim();
        let d = detail.trim();
        return ((!t.is_empty()).then_some(t), (!d.is_empty()).then_some(d));
    }
    if let Some((_, target)) = rest.split_once(": ") {
        let t = target.trim();
        return ((!t.is_empty()).then_some(t), None);
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_a_schedule_started_names_it() {
        let schedules = vec![
            ("Morning triage".to_owned(), "Triage new issues.".to_owned()),
            ("Empty".to_owned(), String::new()),
        ];
        assert_eq!(
            scheduled_run("Triage new issues.\n", &schedules),
            Some("Morning triage")
        );
        assert_eq!(scheduled_run("", &schedules), None);
        assert_eq!(scheduled_run("Something else", &schedules), None);
    }

    #[test]
    fn parses_sender_tags_and_automation_rows() {
        assert_eq!(
            parse_prompt_sender_tag("[Typed by Alice]\nRun tests"),
            (Some(PromptSenderTag::TypedBy("Alice".into())), "Run tests")
        );
        assert_eq!(
            parse_prompt_sender_tag("[Connector:Slack|Bob] Check PR"),
            (
                Some(PromptSenderTag::ConnectorAsker {
                    source: "Slack".into(),
                    name: "Bob".into()
                }),
                "Check PR"
            )
        );
        assert_eq!(
            parse_automation_inline_row("[Krill automation result: Daily] 3 PRs merged"),
            Some(AutomationInlineRow::Result {
                name: "Daily".into(),
                summary: "3 PRs merged".into()
            })
        );
        assert_eq!(
            parse_automation_inline_row("[Krill wait: Waiting for CI]"),
            Some(AutomationInlineRow::Wait {
                label: "Waiting for CI".into()
            })
        );
        assert_eq!(
            parse_bot_created_row("[Krill bot created: ReviewBot|bot-1]"),
            Some(("ReviewBot".into(), Some("bot-1".into())))
        );
    }

    #[test]
    fn parses_orchestration_mail_rows_and_excludes_legacy_unread_mail() {
        let single = "[Krill orchestration] Unread worker mail for coordinator:\n\
- item #64 (봇 재시작 시 이전 대화 이어받기) | worker_done from fix-bot | run=run-123 dispatch=disp-456 msg=msg-789 | summary: Done\n\
Read with: krill orchestration check --to coordinator --run 'run-123' --unread --json";
        let row = parse_orchestration_mail_row(single).expect("must parse single item wake");
        assert_eq!(row.items.len(), 1);
        assert_eq!(row.items[0].item_number, Some(64));
        assert_eq!(row.items[0].title, "봇 재시작 시 이전 대화 이어받기");
        assert_eq!(row.items[0].msg_type, "worker_done");
        assert_eq!(row.items[0].from, "fix-bot");
        let summary = format_orchestration_mail_summary(&row);
        assert!(
            summary.contains("#64"),
            "summary must include item #: {summary}"
        );
        assert!(
            summary.contains("봇 재시작 시 이전 대화 이어받기"),
            "summary must include title: {summary}"
        );
        for forbidden in [
            "run=",
            "dispatch=",
            "msg=",
            "Read with:",
            "[Krill orchestration]",
        ] {
            assert!(
                !summary.contains(forbidden),
                "collapsed summary must hide {forbidden}: {summary}"
            );
        }

        let multi = "[Krill orchestration] Unread worker mail for coordinator:\n\
- item #64 (첫 작업 (보완)) | question from w1 | run=r1 dispatch=d1 msg=m1 | summary: Q?\n\
- item #65 (둘째 작업) | escalation from w2 | run=r1 dispatch=d2 msg=m2 | summary: Help\n\
Read with: krill orchestration check --to coordinator --run 'r1' --unread --json";
        let multi_row = parse_orchestration_mail_row(multi).expect("must parse multi item wake");
        assert_eq!(multi_row.items.len(), 2);
        assert_eq!(multi_row.items[0].title, "첫 작업 (보완)");
        assert_eq!(multi_row.items[1].msg_type, "escalation");
        let multi_summary = format_orchestration_mail_summary(&multi_row);
        assert!(multi_summary.contains('2') && multi_summary.contains("#64"));
        assert!(!multi_summary.contains("run=") && !multi_summary.contains("Read with:"));

        let generic = parse_orchestration_mail_row("[Krill orchestration] Future format notice")
            .expect("unknown [Krill orchestration] prefix must still be captured");
        assert!(generic.items.is_empty());
        assert!(!format_orchestration_mail_summary(&generic).contains("[Krill orchestration]"));

        // Legacy single-line pointer stays owned by work_run::parse_inbound_notice.
        assert!(
            parse_orchestration_mail_row(
                "[Krill orchestration] Unread mail. From: 'w1' (worker_done). Read with: krill orchestration check --to 'coordinator' --unread --json"
            )
            .is_none()
        );
        assert!(parse_orchestration_mail_row("User asked about [Krill orchestration]").is_none());
    }

    #[test]
    fn parses_delegation_rows_statuses_and_fallback_details() {
        use krill_proto::agent_history::{ChatItem, ChatItemKind};
        use krill_proto::bots::BotDelegationStatus;

        let mk = |tool_name: &str, text: &str, is_error: bool| ChatItem {
            kind: ChatItemKind::Assistant,
            text: text.to_owned(),
            title: "Run QA".to_owned(),
            tool_name: tool_name.to_owned(),
            tool_id: "del-123".to_owned(),
            file_path: String::new(),
            is_error,
            at: String::new(),
            options: Vec::new(),
            multi_select: false,
            ..Default::default()
        };

        let created = mk(
            "krill:delegation:created",
            "Delegation created: QABot",
            false,
        );
        assert!(is_delegation_row(&created));
        assert_eq!(delegation_event(&created), Some("created"));
        assert_eq!(
            delegation_status_from_event("created", false),
            BotDelegationStatus::Running
        );
        assert_eq!(
            fallback_delegation_target_and_detail(&created.text),
            (Some("QABot"), None)
        );

        let failed = mk(
            "krill:delegation:failed",
            "Delegation failed (QABot): timeout waiting for reply",
            true,
        );
        assert_eq!(
            delegation_status_from_event("failed", true),
            BotDelegationStatus::Failed
        );
        assert_eq!(
            fallback_delegation_target_and_detail(&failed.text),
            (Some("QABot"), Some("timeout waiting for reply"))
        );

        assert_eq!(
            delegation_status_from_event("needs_you", false),
            BotDelegationStatus::NeedsYou
        );
        assert_eq!(
            delegation_status_from_event("completed", false),
            BotDelegationStatus::Completed
        );
        assert_eq!(
            delegation_status_from_event("canceled", false),
            BotDelegationStatus::Canceled
        );

        let normal = mk("Bash", "Delegation created: foo", false);
        assert!(!is_delegation_row(&normal));
        assert_eq!(delegation_event(&normal), None);
    }
}
