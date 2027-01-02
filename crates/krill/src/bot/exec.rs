// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Command execution for `krill bot` (offline catalog + daemon RPC dispatch).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::SessionId;
use krill_proto::bots::MAX_RPC_AVATAR_PNG_BYTES;
use krill_proto::bots::catalog::{
    BOT_MCP_APPS, BUILTIN_BOT_SKILLS, BUILTIN_BOT_TEMPLATES, COMPOSIO_CURATED_APPS,
    bot_templates_by_category, find_bot_mcp_app, find_bot_skill, find_bot_template,
    generate_slack_socket_mode_manifest,
};
use krill_proto::bots::home::append_memory_fact;
use krill_proto::bots::package::{BotPackageExportOptions, import_bot_zip};
use krill_proto::bots::{
    AskAdvice, AskAdviceCode, BotConfig, BotDelegation, BotGroupReplyAudience, BotId, BotItem,
    BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind, BotItemLink, BotItemStatus,
    BotItemsPage, BotMcpAuthKind, BotMcpToolConfig, BotRpcRequest, BotRpcResponse,
    BotScheduleConfig, BotSlug, CreateBotItemParams, CreateBotParams, CreateBotV2Params,
    FieldPatch, GoogleServicesConfig, MAX_RPC_ZIP_BYTES, UpdateBotExtrasParams,
    UpdateBotItemParams, UpdateBotParams, bot_item_ask_advice, bot_item_ask_advice_without,
    validate_bot_slug,
};

use super::format;
use super::parse::{
    AppsKind, BotCommand, ConnectorPatch, ConnectorPatchArgs, GoogleServiceKind, ItemsAddArgs,
    ItemsUpdateArgs, NewBotArgs, SecretInputSource, TextInputSource, ToolsAddArgs, ToolsOAuthMode,
    UpdateBotArgs,
};
use super::{BotClient, CliError};

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Executes purely offline commands directly from `krill_proto::bots::catalog`.
/// Returns `None` if the command requires talking to `krilld`.
pub(crate) fn try_execute_offline(cmd: &BotCommand) -> Option<Result<String, CliError>> {
    match cmd {
        BotCommand::Templates {
            category,
            show_id,
            json,
        } => {
            if let Some(id) = show_id {
                let Some(tpl) = find_bot_template(id) else {
                    return Some(Err(CliError::fail(format!("unknown template '{id}'"))));
                };
                Some(format::format_template_detail(tpl, *json))
            } else {
                let list = match category {
                    Some(cat) => bot_templates_by_category(*cat),
                    None => BUILTIN_BOT_TEMPLATES.iter().collect(),
                };
                Some(format::format_templates(&list, *json))
            }
        }
        BotCommand::Skills { show_name, json } => {
            if let Some(name) = show_name {
                let Some(skill) = find_bot_skill(name) else {
                    return Some(Err(CliError::fail(format!("unknown bot skill '{name}'"))));
                };
                Some(format::format_skill_detail(skill, *json))
            } else {
                Some(format::format_skills(BUILTIN_BOT_SKILLS, *json))
            }
        }
        BotCommand::Apps {
            kind,
            category,
            json,
        } => {
            let mcp: Vec<_> = match kind {
                AppsKind::Composio => Vec::new(),
                AppsKind::Mcp | AppsKind::All => BOT_MCP_APPS
                    .iter()
                    .filter(|app| category.is_none_or(|c| app.category == c))
                    .collect(),
            };
            let composio: Vec<_> = match kind {
                AppsKind::Mcp => Vec::new(),
                AppsKind::Composio | AppsKind::All => COMPOSIO_CURATED_APPS.iter().collect(),
            };
            Some(format::format_apps(&mcp, &composio, *json))
        }
        BotCommand::SlackManifest { bot_name, json } => {
            let yaml = generate_slack_socket_mode_manifest(bot_name);
            Some(format::format_slack_manifest(bot_name, &yaml, *json))
        }
        _ => None,
    }
}

pub(crate) fn execute_online<R, F>(
    cmd: BotCommand,
    client: &mut dyn BotClient,
    stdin: &mut R,
    now_ms: u64,
    get_env: F,
) -> Result<String, CliError>
where
    R: Read,
    F: Fn(&str) -> Option<String>,
{
    match cmd {
        BotCommand::Help(_)
        | BotCommand::Templates { .. }
        | BotCommand::Skills { .. }
        | BotCommand::Apps { .. }
        | BotCommand::SlackManifest { .. } => {
            Err(CliError::fail("internal: offline command routed online"))
        }
        BotCommand::List { json } => {
            let resp = client.call(BotRpcRequest::ListBots)?;
            let BotRpcResponse::Bots(bots) = resp else {
                return Err(CliError::fail("unexpected reply for ListBots"));
            };
            format::format_bots(&bots, json)
        }
        BotCommand::New(args) => exec_new(args, client, stdin),
        BotCommand::Show { bot, json } => {
            let cfg = resolve_bot(client, &bot)?;
            format::format_bot_detail(&cfg, json)
        }
        BotCommand::Update(args) => exec_update(args, client),
        BotCommand::Remove {
            bot,
            delete_home,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::DeleteBot {
                bot_id,
                delete_home,
            })?;
            let BotRpcResponse::Deleted { bot_id } = resp else {
                return Err(CliError::fail("unexpected reply for DeleteBot"));
            };
            format::format_deleted(&bot_id, delete_home, json)
        }
        BotCommand::Start {
            bot,
            prompt,
            cwd,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::StartBotSession {
                bot_id,
                cwd,
                prompt,
            })?;
            let BotRpcResponse::SessionStarted {
                bot_id,
                session_id,
                pid,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for StartBotSession"));
            };
            format::format_session_started(&bot_id, session_id, pid, json)
        }
        BotCommand::Restart {
            bot,
            session_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::RestartBotSession {
                bot_id,
                session_id: session_id.map(SessionId),
            })?;
            let BotRpcResponse::SessionStarted {
                bot_id,
                session_id,
                pid,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for RestartBotSession"));
            };
            format::format_session_started(&bot_id, session_id, pid, json)
        }
        BotCommand::SoulGet { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::GetSoul {
                bot_id: bot_id.clone(),
            })?;
            let BotRpcResponse::Text(content) = resp else {
                return Err(CliError::fail("unexpected reply for GetSoul"));
            };
            format::format_soul(&bot_id, &content, json)
        }
        BotCommand::SoulSet { bot, source, json } => {
            let content = read_text_source(&source, stdin)?;
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::SetSoul {
                bot_id: bot_id.clone(),
                content,
            })?;
            match resp {
                BotRpcResponse::Ok | BotRpcResponse::Text(_) => {
                    format::format_soul_saved(&bot_id, json)
                }
                _ => Err(CliError::fail("unexpected reply for SetSoul")),
            }
        }
        BotCommand::MemoryList { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::GetMemory {
                bot_id: bot_id.clone(),
            })?;
            let BotRpcResponse::Text(content) = resp else {
                return Err(CliError::fail("unexpected reply for GetMemory"));
            };
            format::format_memory(&bot_id, &content, json)
        }
        BotCommand::MemoryAdd {
            bot,
            fact,
            date,
            source,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let BotRpcResponse::Text(current) = client.call(BotRpcRequest::GetMemory {
                bot_id: bot_id.clone(),
            })?
            else {
                return Err(CliError::fail("unexpected reply for GetMemory"));
            };
            let date_str = date.unwrap_or_else(|| today_iso_utc(now_ms / 1000));
            let updated = append_memory_fact(&current, &fact, Some(&date_str), source.as_deref());
            let resp = client.call(BotRpcRequest::UpdateMemory {
                bot_id: bot_id.clone(),
                content: updated,
                allow_deletions: false,
            })?;
            let BotRpcResponse::MemoryUpdated {
                content,
                restored_facts,
                removed_count,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for UpdateMemory"));
            };
            format::format_memory_updated(&bot_id, &content, &restored_facts, removed_count, json)
        }
        BotCommand::MemoryForget { bot, fact, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::ForgetMemoryFact {
                bot_id: bot_id.clone(),
                fact,
            })?;
            let BotRpcResponse::MemoryUpdated {
                content,
                restored_facts,
                removed_count,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for ForgetMemoryFact"));
            };
            format::format_memory_updated(&bot_id, &content, &restored_facts, removed_count, json)
        }
        BotCommand::MemoryTidy { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::RunMemoryTidy { bot_id })?;
            let BotRpcResponse::MemoryTidyResult {
                bot_id,
                summary,
                changes,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for RunMemoryTidy"));
            };
            format::format_memory_tidy(&bot_id, &summary, changes, json)
        }
        BotCommand::MemoryTidyStatus { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::GetMemoryTidyStatus {
                bot_id: bot_id.clone(),
            })?;
            let BotRpcResponse::MemoryTidyStatus(status) = resp else {
                return Err(CliError::fail("unexpected reply for GetMemoryTidyStatus"));
            };
            format::format_memory_tidy_status(&bot_id, &status, json)
        }
        BotCommand::MemoryTidyUndo { bot, tidy_id, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::UndoMemoryTidy {
                bot_id: bot_id.clone(),
                tidy_id,
            })?;
            match resp {
                BotRpcResponse::MemoryUpdated {
                    content,
                    restored_facts,
                    removed_count,
                } => format::format_memory_updated(
                    &bot_id,
                    &content,
                    &restored_facts,
                    removed_count,
                    json,
                ),
                BotRpcResponse::MemoryTidyStatus(status) => {
                    format::format_memory_tidy_status(&bot_id, &status, json)
                }
                BotRpcResponse::MemoryTidyResult {
                    bot_id,
                    summary,
                    changes,
                } => format::format_memory_tidy(&bot_id, &summary, changes, json),
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("reverted memory tidy for {bot_id}"), json)
                }
                _ => Err(CliError::fail("unexpected reply for UndoMemoryTidy")),
            }
        }
        BotCommand::MemoryHistory { bot, limit, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::GetMemoryHistory {
                bot_id: bot_id.clone(),
                limit,
            })?;
            let BotRpcResponse::MemoryHistory(entries) = resp else {
                return Err(CliError::fail("unexpected reply for GetMemoryHistory"));
            };
            format::format_memory_history(&bot_id, &entries, json)
        }
        BotCommand::MemoryEdit {
            bot,
            old_fact,
            new_fact,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::EditMemoryFact {
                bot_id: bot_id.clone(),
                old_fact,
                new_fact,
            })?;
            handle_memory_mutation_reply(&bot_id, resp, "EditMemoryFact", json)
        }
        BotCommand::MemoryUndo {
            bot,
            entry_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::UndoMemoryChange {
                bot_id: bot_id.clone(),
                entry_id,
            })?;
            handle_memory_mutation_reply(&bot_id, resp, "UndoMemoryChange", json)
        }
        BotCommand::MemoryTopics { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::ListMemoryTopics {
                bot_id: bot_id.clone(),
            })?;
            let BotRpcResponse::MemoryTopics(topics) = resp else {
                return Err(CliError::fail("unexpected reply for ListMemoryTopics"));
            };
            format::format_memory_topics(&bot_id, &topics, json)
        }
        BotCommand::MemoryTopicGet { bot, topic, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::GetMemoryTopic {
                bot_id: bot_id.clone(),
                topic: topic.clone(),
            })?;
            let BotRpcResponse::Text(content) = resp else {
                return Err(CliError::fail("unexpected reply for GetMemoryTopic"));
            };
            format::format_memory_topic_content(&bot_id, &topic, &content, json)
        }
        BotCommand::MemoryTopicSet {
            bot,
            topic,
            source,
            json,
        } => {
            let content = read_text_source(&source, stdin)?;
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::SetMemoryTopic {
                bot_id: bot_id.clone(),
                topic: topic.clone(),
                content,
            })?;
            match resp {
                BotRpcResponse::Ok | BotRpcResponse::Text(_) => format::format_ok(
                    &format!("updated memory topic '{topic}' for {bot_id}"),
                    json,
                ),
                _ => Err(CliError::fail("unexpected reply for SetMemoryTopic")),
            }
        }
        BotCommand::MemorySet {
            bot,
            source,
            allow_deletions,
            json,
        } => {
            let content = read_text_source(&source, stdin)?;
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::UpdateMemory {
                bot_id: bot_id.clone(),
                content,
                allow_deletions,
            })?;
            let BotRpcResponse::MemoryUpdated {
                content,
                restored_facts,
                removed_count,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for UpdateMemory"));
            };
            format::format_memory_updated(&bot_id, &content, &restored_facts, removed_count, json)
        }
        BotCommand::ItemsList {
            bot,
            status,
            all,
            include_snoozed,
            limit,
            cursor,
            page,
            json,
        } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let include_closed =
                all || matches!(status, Some(BotItemStatus::Done | BotItemStatus::Canceled));
            if limit.is_none() && cursor.is_none() && page.is_none() && !include_snoozed {
                let resp = client.call(BotRpcRequest::ListItems {
                    bot_id,
                    include_closed,
                })?;
                let BotRpcResponse::Items(mut items) = resp else {
                    return Err(CliError::fail("unexpected reply for ListItems"));
                };
                items.retain(|i| {
                    i.snoozed_until_ms.is_none_or(|until| until <= now_ms)
                        && status.is_none_or(|filter| i.status == filter)
                });
                format::format_items(&items, json)
            } else if let Some(filter) = status {
                let page_resp = list_filtered_items_page(
                    client,
                    FilteredItemsPageQuery {
                        bot_id,
                        status: filter,
                        include_closed,
                        include_snoozed,
                        limit,
                        cursor: cursor.as_deref(),
                        page,
                        now_ms,
                    },
                )?;
                format::format_items_page(&page_resp, json)
            } else {
                let mut cur_cursor = cursor;
                if let Some(target_page) = page
                    && target_page > 1
                {
                    let mut exhausted: Option<BotItemsPage> = None;
                    for _ in 1..target_page {
                        let resp = client.call(BotRpcRequest::ListItemsPage {
                            bot_id: bot_id.clone(),
                            include_closed,
                            include_snoozed,
                            limit,
                            cursor: cur_cursor.take(),
                        })?;
                        let BotRpcResponse::ItemsPage(p) = resp else {
                            return Err(CliError::fail("unexpected reply for ListItemsPage"));
                        };
                        if p.next_cursor.is_none() {
                            exhausted = Some(BotItemsPage {
                                items: Vec::new(),
                                next_cursor: None,
                                total_count: p.total_count,
                                unseen_count: p.unseen_count,
                            });
                            break;
                        }
                        cur_cursor = p.next_cursor;
                    }
                    if let Some(empty_page) = exhausted {
                        return format::format_items_page(&empty_page, json);
                    }
                }
                let resp = client.call(BotRpcRequest::ListItemsPage {
                    bot_id,
                    include_closed,
                    include_snoozed,
                    limit,
                    cursor: cur_cursor,
                })?;
                let BotRpcResponse::ItemsPage(page_resp) = resp else {
                    return Err(CliError::fail("unexpected reply for ListItemsPage"));
                };
                format::format_items_page(&page_resp, json)
            }
        }
        BotCommand::ItemsShow { bot, item_id, json } => {
            let (resolved_bot, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let resp = client.call(BotRpcRequest::GetBotItem { item_id: qualified })?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for GetBotItem"));
            };
            if let Some(expected_bot) = resolved_bot
                && item.owner_bot_id != expected_bot
            {
                return Err(CliError::fail(format!(
                    "item '{}' belongs to '{}', not '{}'",
                    item.uid, item.owner_bot_id, expected_bot
                )));
            }
            format::format_item_detail(&item, json)
        }
        BotCommand::ItemsAdd(args) => exec_items_add(args, client),
        BotCommand::ItemsUpdate(args) => exec_items_update(args, client, now_ms),
        BotCommand::ItemsAnswer {
            bot,
            item_id,
            text,
            option_indices,
            decision_id,
            request_id,
            skip_remaining,
            json,
        } => {
            let (_, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let (answer_text, option_index, effective_decision_id, use_extended) = if option_indices
                .len()
                > 1
            {
                let fetched = client.call(BotRpcRequest::GetBotItem {
                    item_id: qualified.clone(),
                })?;
                let BotRpcResponse::Item(item) = fetched else {
                    return Err(CliError::fail("unexpected reply for GetBotItem"));
                };
                let (ev_id, dec_idx, decision) =
                    resolve_answer_decision(&item, decision_id.as_deref()).ok_or_else(|| {
                        CliError::usage(format!(
                            "item '{}' has no matching decision for multiple --option flags",
                            item.uid
                        ))
                    })?;
                let mut labels = Vec::with_capacity(option_indices.len());
                for &idx in &option_indices {
                    let Some(label) = usize::try_from(idx)
                        .ok()
                        .and_then(|i| decision.options.get(i))
                    else {
                        return Err(CliError::usage(format!(
                            "--option {idx} out of range (decision has {} options)",
                            decision.options.len()
                        )));
                    };
                    labels.push(label.as_str());
                }
                let joined = labels.join(", ");
                let combined = match text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(extra) => format!("{joined}\n{extra}"),
                    None => joined,
                };
                (
                    Some(combined),
                    None,
                    Some(format!("{ev_id}:{dec_idx}")),
                    true,
                )
            } else {
                (
                    text,
                    option_indices.first().copied(),
                    decision_id,
                    skip_remaining,
                )
            };
            let req = if use_extended {
                BotRpcRequest::AnswerBotItemWithOptions {
                    item_id: qualified,
                    answer_text,
                    option_index,
                    decision_id: effective_decision_id,
                    request_id,
                    skip_remaining,
                }
            } else {
                BotRpcRequest::AnswerBotItem {
                    item_id: qualified,
                    answer_text,
                    option_index,
                    decision_id: effective_decision_id,
                    request_id,
                }
            };
            let resp = client.call(req)?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for AnswerBotItem"));
            };
            format::format_item_detail(&item, json)
        }
        BotCommand::ItemsComment {
            bot,
            item_id,
            author,
            text,
            json,
        } => {
            let text = read_text_source(&text, stdin)?;
            if text.trim().is_empty() {
                return Err(CliError::usage("items comment requires non-empty text"));
            }
            let (_, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let author = author.unwrap_or_else(|| "owner".to_owned());
            let resp = client.call(BotRpcRequest::AddItemComment {
                item_id: qualified,
                author,
                text: text.clone(),
            })?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for AddItemComment"));
            };
            let advice = (item.status == BotItemStatus::NeedsYou)
                .then(|| bot_item_ask_advice(Some(&text), &[]))
                .flatten()
                .filter(|a| a.code == AskAdviceCode::ProseChoices);
            format::format_item_detail_with_advice(&item, advice.as_ref(), json)
        }
        BotCommand::ItemsSnooze {
            bot,
            item_id,
            until,
            json,
        } => {
            let patch = parse_snooze_until(&until, now_ms)?;
            let (_, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let resp = client.call(BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
                item_id: qualified,
                title: None,
                description: None,
                done_means: None,
                status: None,
                comment: None,
                decisions: Vec::new(),
                close_note: None,
                snoozed_until_ms: patch,
                waiting_reason: None,
            })))?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateItem"));
            };
            format::format_item_detail(&item, json)
        }
        BotCommand::ItemsUnsnooze { bot, item_id, json } => {
            let (_, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let resp = client.call(BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
                item_id: qualified,
                title: None,
                description: None,
                done_means: None,
                status: None,
                comment: None,
                decisions: Vec::new(),
                close_note: None,
                snoozed_until_ms: FieldPatch::Clear,
                waiting_reason: None,
            })))?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateItem"));
            };
            format::format_item_detail(&item, json)
        }
        BotCommand::ItemsLink {
            bot,
            item_id,
            link,
            json,
        } => {
            let (_, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let resp = client.call(BotRpcRequest::AddItemLink {
                item_id: qualified,
                link,
            })?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for AddItemLink"));
            };
            format::format_item_detail(&item, json)
        }
        BotCommand::ItemsClose {
            bot,
            item_id,
            status,
            note,
            json,
        } => {
            let (_, qualified) = qualify_item_id(client, bot.as_deref(), &item_id)?;
            let resp = client.call(BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
                item_id: qualified,
                title: None,
                description: None,
                done_means: None,
                status: Some(status),
                comment: None,
                decisions: Vec::new(),
                close_note: note,
                snoozed_until_ms: FieldPatch::Unchanged,
                waiting_reason: None,
            })))?;
            let BotRpcResponse::Item(item) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateItem"));
            };
            format::format_item_detail(&item, json)
        }
        BotCommand::SuggestionsList {
            bot,
            include_dismissed,
            json,
        } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::ListSuggestions {
                bot_id: bot_id.clone(),
                include_dismissed,
            })?;
            let BotRpcResponse::Suggestions(suggestions) = resp else {
                return Err(CliError::fail("unexpected reply for ListSuggestions"));
            };
            format::format_suggestions(bot_id.as_ref(), &suggestions, json)
        }
        BotCommand::SuggestionsDismiss {
            bot,
            suggestion_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::DismissSuggestion {
                bot_id: bot_id.clone(),
                suggestion_id: suggestion_id.clone(),
            })?;
            match resp {
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("dismissed suggestion {suggestion_id}"), json)
                }
                BotRpcResponse::Suggestions(suggestions) => {
                    format::format_suggestions(Some(&bot_id), &suggestions, json)
                }
                _ => Err(CliError::fail("unexpected reply for DismissSuggestion")),
            }
        }
        BotCommand::SuggestionsStart {
            bot,
            suggestion_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::StartSuggestion {
                bot_id: bot_id.clone(),
                suggestion_id: suggestion_id.clone(),
            })?;
            match resp {
                BotRpcResponse::SessionStarted {
                    bot_id,
                    session_id,
                    pid,
                } => format::format_session_started(&bot_id, session_id, pid, json),
                BotRpcResponse::Item(item) => format::format_item_detail(&item, json),
                BotRpcResponse::Suggestions(suggestions) => {
                    format::format_suggestions(Some(&bot_id), &suggestions, json)
                }
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("started suggestion {suggestion_id}"), json)
                }
                _ => Err(CliError::fail("unexpected reply for StartSuggestion")),
            }
        }
        BotCommand::UpNextSeen { bot, json } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::MarkUpNextSeen { bot_id })?;
            match resp {
                BotRpcResponse::Ok => format::format_ok("marked up-next items seen", json),
                _ => Err(CliError::fail("unexpected reply for MarkUpNextSeen")),
            }
        }
        BotCommand::SchedulesList { bot, json } => {
            let cfg = resolve_bot(client, &bot)?;
            format::format_schedules(&cfg.id, &cfg.schedules, json)
        }
        BotCommand::SchedulesAdd {
            bot,
            id,
            name,
            cron,
            prompt,
            timezone,
            enabled,
            once,
            run_at_ms,
            json,
        } => {
            let cfg = resolve_bot(client, &bot)?;
            let mut schedules = cfg.schedules.clone();
            let sched_id = if let Some(explicit) = id {
                let trimmed = explicit.trim();
                if trimmed.is_empty() {
                    return Err(CliError::usage("--id must not be empty"));
                }
                if schedules.iter().any(|s| s.id == trimmed) {
                    return Err(CliError::fail(format!(
                        "schedule '{trimmed}' already exists on bot '{}'",
                        cfg.slug
                    )));
                }
                trimmed.to_owned()
            } else {
                let base = format!("sched-{}", BotSlug::from_name(&name));
                let mut candidate = base.clone();
                let mut suffix = 2u32;
                while schedules.iter().any(|s| s.id == candidate) {
                    candidate = format!("{base}-{suffix}");
                    suffix = suffix.saturating_add(1);
                }
                candidate
            };
            schedules.push(BotScheduleConfig {
                id: sched_id,
                name,
                cron,
                prompt,
                enabled,
                timezone,
                once,
                run_at_ms,
                last_fired_ms: None,
            });
            update_bot_schedules(client, cfg.id, schedules, json)
        }
        BotCommand::SchedulesSetEnabled {
            bot,
            id,
            enabled,
            json,
        } => {
            let cfg = resolve_bot(client, &bot)?;
            let mut schedules = cfg.schedules.clone();
            let Some(slot) = schedules.iter_mut().find(|s| s.id == id) else {
                return Err(CliError::fail(format!(
                    "schedule '{id}' is not configured on bot '{}'",
                    cfg.slug
                )));
            };
            slot.enabled = enabled;
            update_bot_schedules(client, cfg.id, schedules, json)
        }
        BotCommand::SchedulesRemove { bot, id, json } => {
            let cfg = resolve_bot(client, &bot)?;
            let mut schedules = cfg.schedules.clone();
            let before = schedules.len();
            schedules.retain(|s| s.id != id);
            if schedules.len() == before {
                return Err(CliError::fail(format!(
                    "schedule '{id}' is not configured on bot '{}'",
                    cfg.slug
                )));
            }
            update_bot_schedules(client, cfg.id, schedules, json)
        }
        BotCommand::ChatsList { bot, all, json } => {
            let cfg = resolve_bot(client, &bot)?;
            let exclude_session_id = if all {
                None
            } else {
                get_env("MK_PANE_ID")
                    .and_then(|raw| raw.trim().parse::<u64>().ok())
                    .map(SessionId)
            };
            let resp = client.call(BotRpcRequest::ListBotRecentChats {
                bot_id: cfg.id.clone(),
                exclude_session_id,
            })?;
            let BotRpcResponse::BotRecentChats(chats) = resp else {
                return Err(CliError::fail("unexpected reply for ListBotRecentChats"));
            };
            format::format_recent_chats(&cfg.name, &chats, now_ms, json)
        }
        BotCommand::Delegate {
            to_bot,
            title,
            prompt,
            wait,
            timeout_secs,
            json,
        } => {
            let from_session_id = get_env("MK_PANE_ID")
                .and_then(|raw| raw.trim().parse::<u64>().ok())
                .map(SessionId);
            let resp = client.call(BotRpcRequest::DelegateBotTask {
                from_bot_id: None,
                from_session_id,
                to_bot,
                title,
                prompt,
            })?;
            let BotRpcResponse::BotDelegation(mut delegation) = resp else {
                return Err(CliError::fail("unexpected reply for DelegateBotTask"));
            };
            if wait && !delegation.status.is_terminal() {
                *delegation = wait_for_delegation(client, &delegation.delegation_id, timeout_secs)?;
            }
            format::format_delegation(&delegation, json)
        }
        BotCommand::DelegationsList {
            bot,
            active_only,
            limit,
            json,
        } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::ListBotDelegations {
                bot_id,
                active_only,
                limit,
            })?;
            let BotRpcResponse::BotDelegations(list) = resp else {
                return Err(CliError::fail("unexpected reply for ListBotDelegations"));
            };
            format::format_delegations(&list, json)
        }
        BotCommand::DelegationGet {
            delegation_id,
            json,
        } => {
            let resp = client.call(BotRpcRequest::GetBotDelegation { delegation_id })?;
            let BotRpcResponse::BotDelegation(delegation) = resp else {
                return Err(CliError::fail("unexpected reply for GetBotDelegation"));
            };
            format::format_delegation(&delegation, json)
        }
        BotCommand::ReadChat {
            bot,
            session_id,
            limit,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::ReadBotChat {
                bot_id,
                session_id: session_id.map(SessionId),
                limit,
            })?;
            let BotRpcResponse::BotChatTranscript(transcript) = resp else {
                return Err(CliError::fail("unexpected reply for ReadBotChat"));
            };
            format::format_chat_transcript(&transcript, json)
        }
        BotCommand::SessionsList { bot, json } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::ListBotSessions { bot_id })?;
            let BotRpcResponse::BotSessions(sessions) = resp else {
                return Err(CliError::fail("unexpected reply for ListBotSessions"));
            };
            format::format_sessions(&sessions, json)
        }
        BotCommand::SessionsReset {
            bot,
            session_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::ResetBotChat {
                bot_id: bot_id.clone(),
                session_id: session_id.map(SessionId),
            })?;
            match resp {
                BotRpcResponse::Ok => format::format_ok(&format!("reset chat for {bot_id}"), json),
                BotRpcResponse::SessionStarted {
                    bot_id,
                    session_id,
                    pid,
                } => format::format_session_started(&bot_id, session_id, pid, json),
                _ => Err(CliError::fail("unexpected reply for ResetBotChat")),
            }
        }
        BotCommand::SessionsStop {
            bot,
            session_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::StopBotSession {
                bot_id,
                session_id: SessionId(session_id),
            })?;
            match resp {
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("stopped session s{session_id}"), json)
                }
                _ => Err(CliError::fail("unexpected reply for StopBotSession")),
            }
        }
        BotCommand::SessionsRetryKickoff { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::RetryBotKickoff {
                bot_id: bot_id.clone(),
            })?;
            match resp {
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("retried kickoff for {bot_id}"), json)
                }
                BotRpcResponse::SessionStarted {
                    bot_id,
                    session_id,
                    pid,
                } => format::format_session_started(&bot_id, session_id, pid, json),
                _ => Err(CliError::fail("unexpected reply for RetryBotKickoff")),
            }
        }
        BotCommand::SessionsTakeOver {
            bot,
            session_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::TakeOverWorkspace {
                bot_id,
                session_id: SessionId(session_id),
            })?;
            match resp {
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("took over workspace for s{session_id}"), json)
                }
                BotRpcResponse::SessionStarted {
                    bot_id,
                    session_id,
                    pid,
                } => format::format_session_started(&bot_id, session_id, pid, json),
                _ => Err(CliError::fail("unexpected reply for TakeOverWorkspace")),
            }
        }
        BotCommand::SessionsRunAgain {
            bot,
            session_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::SendBotRunAgain {
                bot_id,
                session_id: SessionId(session_id),
            })?;
            match resp {
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("re-triggered run on s{session_id}"), json)
                }
                BotRpcResponse::SessionStarted {
                    bot_id,
                    session_id,
                    pid,
                } => format::format_session_started(&bot_id, session_id, pid, json),
                _ => Err(CliError::fail("unexpected reply for SendBotRunAgain")),
            }
        }
        BotCommand::SuggestRun { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::RunLookAround { bot_id })?;
            let BotRpcResponse::LookAroundResult {
                bot_id,
                suggestions,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for RunLookAround"));
            };
            format::format_look_around(&bot_id, &suggestions, json)
        }
        BotCommand::SuggestPropose {
            bot,
            title,
            why,
            ask,
            link,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            // FLOW-7: an Up Next suggestion card, not a Planned item.
            match client.call(BotRpcRequest::CreateSuggestion {
                bot_id: bot_id.clone(),
                title: title.clone(),
                why: why.clone(),
                ask: ask.clone(),
                link: link.clone(),
            }) {
                Ok(BotRpcResponse::Suggestions(suggestions)) => {
                    format::format_suggestions(Some(&bot_id), &suggestions, json)
                }
                Ok(_) => Err(CliError::fail("unexpected reply for CreateSuggestion")),
                Err(err) if is_old_daemon_rejection(&err) => {
                    // An older krilld has no `CreateSuggestion`; keep the old Planned item.
                    let mut desc_parts = Vec::new();
                    if !why.trim().is_empty() {
                        desc_parts.push(format!("Why: {}", why.trim()));
                    }
                    if !ask.trim().is_empty() {
                        desc_parts.push(format!("Ask: {}", ask.trim()));
                    }
                    let links = link.into_iter().map(BotItemLink::Url).collect();
                    let resp =
                        client.call(BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                            bot_id,
                            title,
                            description: (!desc_parts.is_empty()).then(|| desc_parts.join("\n")),
                            done_means: None,
                            status: Some(BotItemStatus::Planned),
                            links,
                            waiting_reason: None,
                        })))?;
                    let BotRpcResponse::Item(item) = resp else {
                        return Err(CliError::fail("unexpected reply for CreateItem"));
                    };
                    format::format_item_detail(&item, json)
                }
                Err(err) => Err(err),
            }
        }
        BotCommand::Offer {
            bot,
            name,
            purpose,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            match client.call(BotRpcRequest::OfferBot {
                bot_id,
                name,
                purpose,
            })? {
                BotRpcResponse::Text(message) => {
                    format::format_ok(message.trim_end_matches(['\r', '\n']), json)
                }
                _ => Err(CliError::fail("unexpected reply for OfferBot")),
            }
        }
        BotCommand::Reply {
            bot,
            text,
            link_id,
            files,
            reaction,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let files = resolve_reply_file_paths(files)?;
            let resp = client.call(BotRpcRequest::PostBotReply {
                bot_id: bot_id.clone(),
                link_id,
                text,
                files,
                reaction,
            })?;
            let BotRpcResponse::ReplyPosted { external_ref } = resp else {
                return Err(CliError::fail("unexpected reply for PostBotReply"));
            };
            format::format_reply_posted(&bot_id, external_ref.as_deref(), json)
        }
        BotCommand::SendMail {
            from,
            to_bot,
            kind,
            subject,
            body,
            thread_id,
            json,
        } => {
            let effective_subject = match (kind, subject) {
                (Some(k), Some(s)) if !s.trim().is_empty() => format!("[{}] {}", k.as_str(), s),
                (Some(k), _) => format!("[{}]", k.as_str()),
                (None, Some(s)) => s,
                (None, None) => String::new(),
            };
            let resp = client.call(BotRpcRequest::SendBotMail {
                from: from.unwrap_or_else(|| "owner".to_owned()),
                to_bot: to_bot.clone(),
                subject: effective_subject,
                body,
                thread_id,
            })?;
            let BotRpcResponse::MailSent { message_id } = resp else {
                return Err(CliError::fail("unexpected reply for SendBotMail"));
            };
            format::format_mail_sent(&to_bot, &message_id, json)
        }
        BotCommand::GroupsList { json } => {
            let resp = client.call(BotRpcRequest::ListGroups)?;
            let BotRpcResponse::Groups(groups) = resp else {
                return Err(CliError::fail("unexpected reply for ListGroups"));
            };
            format::format_groups(&groups, json)
        }
        BotCommand::GroupsCreate {
            name,
            members,
            description,
            json,
        } => {
            let bot_ids = resolve_bot_ids(client, &members)?;
            let resp = client.call(BotRpcRequest::CreateGroup {
                name,
                bot_ids,
                description,
            })?;
            let BotRpcResponse::Group(group) = resp else {
                return Err(CliError::fail("unexpected reply for CreateGroup"));
            };
            format::format_group_detail(&group, json)
        }
        BotCommand::GroupsUpdate {
            group_id,
            name,
            description,
            members,
            json,
        } => {
            let bot_ids = match members {
                Some(list) => Some(resolve_bot_ids(client, &list)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::UpdateGroup {
                group_id,
                name,
                description,
                bot_ids,
            })?;
            let BotRpcResponse::Group(group) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateGroup"));
            };
            format::format_group_detail(&group, json)
        }
        BotCommand::GroupsRemove { group_id, json } => {
            let resp = client.call(BotRpcRequest::DeleteGroup {
                group_id: group_id.clone(),
            })?;
            match resp {
                BotRpcResponse::Ok | BotRpcResponse::Deleted { .. } => {
                    format::format_ok(&format!("deleted group {group_id}"), json)
                }
                BotRpcResponse::Groups(groups) => format::format_groups(&groups, json),
                _ => Err(CliError::fail("unexpected reply for DeleteGroup")),
            }
        }
        BotCommand::GroupsReorder { group_ids, json } => {
            let resp = client.call(BotRpcRequest::ReorderGroups { group_ids })?;
            match resp {
                BotRpcResponse::Groups(groups) => format::format_groups(&groups, json),
                BotRpcResponse::Ok => format::format_ok("reordered groups", json),
                _ => Err(CliError::fail("unexpected reply for ReorderGroups")),
            }
        }
        BotCommand::GroupsNewThread {
            group_id,
            title,
            json,
        } => {
            let resp = client.call(BotRpcRequest::NewGroupThread {
                group_id: group_id.clone(),
                title,
            })?;
            match resp {
                BotRpcResponse::GroupView(view) => format::format_group_view(&view, json),
                BotRpcResponse::Group(group) => format::format_group_detail(&group, json),
                BotRpcResponse::Text(tid) => {
                    format::format_ok(&format!("created thread {tid} in {group_id}"), json)
                }
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("created thread in {group_id}"), json)
                }
                _ => Err(CliError::fail("unexpected reply for NewGroupThread")),
            }
        }
        BotCommand::GroupsRead {
            group_id,
            thread_id,
            limit,
            json,
        } => {
            let resp = client.call(BotRpcRequest::ReadGroup {
                group_id,
                thread_id,
                limit,
            })?;
            let BotRpcResponse::GroupView(view) = resp else {
                return Err(CliError::fail("unexpected reply for ReadGroup"));
            };
            format::format_group_view(&view, json)
        }
        BotCommand::GroupsSend {
            group_id,
            thread_id,
            sender,
            text,
            reply_mode,
            to_bot,
            json,
        } => {
            let sender = sender.unwrap_or_else(|| "owner".to_owned());
            let req = if let Some(target_bot) = to_bot {
                let bot_id = resolve_bot_id(client, &target_bot)?;
                BotRpcRequest::SendGroupMessageWithAudience {
                    group_id,
                    thread_id,
                    sender,
                    text,
                    audience: BotGroupReplyAudience::Bot { bot_id },
                }
            } else {
                BotRpcRequest::SendGroupMessage {
                    group_id,
                    thread_id,
                    sender,
                    text,
                    reply_mode,
                }
            };
            let resp = client.call(req)?;
            match resp {
                BotRpcResponse::GroupMessagePosted {
                    message,
                    dispatched_bots,
                } => format::format_group_message_posted(&message, &dispatched_bots, json),
                BotRpcResponse::GroupRoom(room) => format::format_group_cleared(&room, json),
                _ => Err(CliError::fail("unexpected reply for SendGroupMessage")),
            }
        }
        BotCommand::GroupsStop {
            group_id,
            thread_id,
            json,
        } => {
            let resp = client.call(BotRpcRequest::StopGroup {
                group_id: group_id.clone(),
                thread_id,
            })?;
            match resp {
                BotRpcResponse::Ok => format::format_ok(&format!("stopped group {group_id}"), json),
                BotRpcResponse::GroupView(view) => format::format_group_view(&view, json),
                _ => Err(CliError::fail("unexpected reply for StopGroup")),
            }
        }
        BotCommand::ConnectorStatus { bot, json } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::ConnectorStatus { bot_id })?;
            let BotRpcResponse::ConnectorStatuses(statuses) = resp else {
                return Err(CliError::fail("unexpected reply for ConnectorStatus"));
            };
            format::format_connector_statuses(&statuses, json)
        }
        BotCommand::ConnectorReload { bot, json } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::ReloadConnectors { bot_id })?;
            match resp {
                BotRpcResponse::ConnectorStatuses(statuses) => {
                    format::format_connector_statuses(&statuses, json)
                }
                BotRpcResponse::Ok => format::format_ok("connectors reloaded", json),
                _ => Err(CliError::fail("unexpected reply for ReloadConnectors")),
            }
        }
        BotCommand::ConnectorSync { bot, source, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::TriggerSyncNow { bot_id, source })?;
            let BotRpcResponse::SyncTriggered {
                bot_id,
                sources_synced,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for TriggerSyncNow"));
            };
            format::format_sync_triggered(&bot_id, &sources_synced, json)
        }
        BotCommand::ConnectorTest { bot, source, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::TestConnector {
                bot_id: bot_id.clone(),
                source,
            })?;
            let BotRpcResponse::ConnectorTest(res) = resp else {
                return Err(CliError::fail("unexpected reply for TestConnector"));
            };
            format::format_connector_test(&bot_id, &res, json)
        }
        BotCommand::ConnectorConfigure(args) => exec_connector_configure(args, client),
        BotCommand::TrackerDefaultGet { json } => {
            let resp = client.call(BotRpcRequest::GetDefaultTrackerBots)?;
            let BotRpcResponse::DefaultTrackerBots(defaults) = resp else {
                return Err(CliError::fail("unexpected reply for GetDefaultTrackerBots"));
            };
            format::format_tracker_defaults(&defaults, json)
        }
        BotCommand::TrackerDefaultSet { source, bot, json } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::SetDefaultTrackerBot { source, bot_id })?;
            match resp {
                BotRpcResponse::DefaultTrackerBots(defaults) => {
                    format::format_tracker_defaults(&defaults, json)
                }
                BotRpcResponse::Ok => format::format_ok(
                    &format!("updated default {} tracker bot", source.as_str()),
                    json,
                ),
                _ => Err(CliError::fail("unexpected reply for SetDefaultTrackerBot")),
            }
        }
        BotCommand::ComposioConnections { bot, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::ListComposioConnections {
                bot_id: bot_id.clone(),
            })?;
            let BotRpcResponse::ComposioConnections(conns) = resp else {
                return Err(CliError::fail(
                    "unexpected reply for ListComposioConnections",
                ));
            };
            format::format_composio_connections(&bot_id, &conns, json)
        }
        BotCommand::ComposioConnect { bot, app_id, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::StartComposioConnect {
                bot_id: bot_id.clone(),
                app_id,
            })?;
            let BotRpcResponse::ComposioConnectStarted {
                connection_id,
                redirect_url,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for StartComposioConnect"));
            };
            format::format_composio_connect_started(&bot_id, &connection_id, &redirect_url, json)
        }
        BotCommand::ComposioDisconnect {
            bot,
            connection_id,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::DisconnectComposioAccount {
                bot_id: bot_id.clone(),
                connection_id: connection_id.clone(),
            })?;
            match resp {
                BotRpcResponse::Ok => format::format_ok(
                    &format!("disconnected Composio connection {connection_id}"),
                    json,
                ),
                BotRpcResponse::ComposioConnections(conns) => {
                    format::format_composio_connections(&bot_id, &conns, json)
                }
                _ => Err(CliError::fail(
                    "unexpected reply for DisconnectComposioAccount",
                )),
            }
        }
        BotCommand::AccessList { bot, json } => {
            let bot_id = match bot {
                Some(ref b) => Some(resolve_bot_id(client, b)?),
                None => None,
            };
            let resp = client.call(BotRpcRequest::ListAccessRequests { bot_id })?;
            let BotRpcResponse::AccessRequests(requests) = resp else {
                return Err(CliError::fail("unexpected reply for ListAccessRequests"));
            };
            format::format_access_requests(&requests, json)
        }
        BotCommand::AccessDecide {
            token,
            approve,
            json,
        } => {
            let resp = client.call(BotRpcRequest::DecideAccessRequest { token, approve })?;
            let BotRpcResponse::AccessRequestDecided(req) = resp else {
                return Err(CliError::fail("unexpected reply for DecideAccessRequest"));
            };
            format::format_access_decided(&req, json)
        }
        BotCommand::AccessRedeem { code, json } => {
            let resp = client.call(BotRpcRequest::RedeemPairingCode { code })?;
            match resp {
                BotRpcResponse::AccessRequestDecided(req) => {
                    format::format_access_decided(&req, json)
                }
                BotRpcResponse::Bot(cfg) => format::format_bot_detail(&cfg, json),
                BotRpcResponse::Ok => format::format_ok("pairing code redeemed", json),
                _ => Err(CliError::fail("unexpected reply for RedeemPairingCode")),
            }
        }
        BotCommand::SecretSet {
            bot,
            key,
            source,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let secret_ref = build_secret_ref(&bot_id, &key);
            let value = match source {
                SecretInputSource::Stdin => {
                    let mut buf = String::new();
                    stdin
                        .read_to_string(&mut buf)
                        .map_err(|e| CliError::fail(format!("read secret from stdin: {e}")))?;
                    let trimmed = buf
                        .strip_suffix("\r\n")
                        .or_else(|| buf.strip_suffix('\n'))
                        .unwrap_or(&buf);
                    if trimmed.is_empty() {
                        return Err(CliError::usage("secret value from stdin must not be empty"));
                    }
                    trimmed.to_owned()
                }
                SecretInputSource::Env(var) => {
                    let val = get_env(&var).ok_or_else(|| {
                        CliError::usage(format!("environment variable '{var}' is not set"))
                    })?;
                    if val.is_empty() {
                        return Err(CliError::usage(format!(
                            "environment variable '{var}' is empty"
                        )));
                    }
                    val
                }
            };
            let resp = client.call(BotRpcRequest::SetSecret {
                secret_ref: secret_ref.clone(),
                value,
            })?;
            match resp {
                BotRpcResponse::Ok => format::format_secret_changed(&secret_ref, true, json),
                _ => Err(CliError::fail("unexpected reply for SetSecret")),
            }
        }
        BotCommand::SecretRemove { bot, key, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let secret_ref = build_secret_ref(&bot_id, &key);
            let resp = client.call(BotRpcRequest::DeleteSecret {
                secret_ref: secret_ref.clone(),
            })?;
            match resp {
                BotRpcResponse::Ok => format::format_secret_changed(&secret_ref, false, json),
                _ => Err(CliError::fail("unexpected reply for DeleteSecret")),
            }
        }
        BotCommand::ToolsList { bot, json } => {
            let cfg = resolve_bot(client, &bot)?;
            format::format_tools(&cfg.id, &cfg.mcp_tools, json)
        }
        BotCommand::ToolsAdd(args) => exec_tools_add(args, client),
        BotCommand::ToolsSetEnabled {
            bot,
            app_id,
            enabled,
            json,
        } => {
            let cfg = resolve_bot(client, &bot)?;
            let mut tools = cfg.mcp_tools.clone();
            let Some(slot) = tools.iter_mut().find(|t| t.id == app_id) else {
                return Err(CliError::fail(format!(
                    "tool '{app_id}' is not configured on bot '{}'",
                    cfg.slug
                )));
            };
            slot.enabled = enabled;
            let resp = client.call(BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: cfg.id,
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: Some(tools),
                can_orchestrate_bots: None,
            })))?;
            let BotRpcResponse::Bot(updated) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateBot"));
            };
            format::format_tools(&updated.id, &updated.mcp_tools, json)
        }
        BotCommand::ToolsOAuth {
            bot,
            tool_id,
            mode,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let req = match mode {
                ToolsOAuthMode::Start => BotRpcRequest::StartMcpOAuth {
                    bot_id: bot_id.clone(),
                    tool_id: tool_id.clone(),
                },
                ToolsOAuthMode::Status => BotRpcRequest::McpOAuthStatus {
                    bot_id: bot_id.clone(),
                    tool_id: tool_id.clone(),
                },
                ToolsOAuthMode::Cancel => BotRpcRequest::CancelMcpOAuth {
                    bot_id: bot_id.clone(),
                    tool_id: tool_id.clone(),
                },
            };
            let resp = client.call(req)?;
            match resp {
                BotRpcResponse::McpOAuth(state) => format::format_mcp_oauth(&state, json),
                BotRpcResponse::Ok if mode == ToolsOAuthMode::Cancel => format::format_ok(
                    &format!("canceled MCP OAuth for {tool_id} on {bot_id}"),
                    json,
                ),
                _ => Err(CliError::fail("unexpected reply for MCP OAuth")),
            }
        }
        BotCommand::ToolsRemove { bot, app_id, json } => {
            let cfg = resolve_bot(client, &bot)?;
            let mut tools = cfg.mcp_tools.clone();
            let before = tools.len();
            tools.retain(|t| t.id != app_id);
            if tools.len() == before {
                return Err(CliError::fail(format!(
                    "tool '{app_id}' is not configured on bot '{}'",
                    cfg.slug
                )));
            }
            let resp = client.call(BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                bot_id: cfg.id.clone(),
                name: None,
                description: None,
                emoji: FieldPatch::Unchanged,
                avatar: FieldPatch::Unchanged,
                agent_id: None,
                model: FieldPatch::Unchanged,
                effort: FieldPatch::Unchanged,
                permission_mode: None,
                workspace: FieldPatch::Unchanged,
                paused: None,
                first_run_completed: None,
                notifications: None,
                schedules: None,
                look_around: None,
                memory_tidy: None,
                mcp_tools: Some(tools),
                can_orchestrate_bots: None,
            })))?;
            let BotRpcResponse::Bot(updated) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateBot"));
            };
            format::format_tools(&updated.id, &updated.mcp_tools, json)
        }
        BotCommand::ToolsRelayStatus { json } => {
            let resp = client.call(BotRpcRequest::ToolRelayStatus)?;
            let BotRpcResponse::ToolRelayStatus(status) = resp else {
                return Err(CliError::fail("unexpected reply for ToolRelayStatus"));
            };
            format::format_tool_relay_status(&status, json)
        }
        BotCommand::AvatarSet {
            bot,
            png_path,
            json,
        } => {
            let png_bytes = fs::read(&png_path)
                .map_err(|e| CliError::fail(format!("read '{png_path}': {e}")))?;
            if png_bytes.is_empty() || png_bytes.len() > MAX_RPC_AVATAR_PNG_BYTES {
                return Err(CliError::usage(format!(
                    "avatar PNG must be 1..={MAX_RPC_AVATAR_PNG_BYTES} bytes"
                )));
            }
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::UploadBotAvatar {
                bot_id: bot_id.clone(),
                png_bytes,
            })?;
            match resp {
                BotRpcResponse::BotAvatar(data) => format::format_avatar_updated(
                    &data.bot_id,
                    &data.mime,
                    data.png_bytes.len(),
                    json,
                ),
                BotRpcResponse::Bot(cfg) => format::format_bot_detail(&cfg, json),
                BotRpcResponse::Ok => {
                    format::format_ok(&format!("updated avatar for {bot_id}"), json)
                }
                _ => Err(CliError::fail("unexpected reply for UploadBotAvatar")),
            }
        }
        BotCommand::AvatarGet {
            bot,
            out_path,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::GetBotAvatar {
                bot_id: bot_id.clone(),
            })?;
            let BotRpcResponse::BotAvatar(data) = resp else {
                return Err(CliError::fail("unexpected reply for GetBotAvatar"));
            };
            let target_path = resolve_output_file_path(&out_path, &format!("{bot_id}.png"))?;
            fs::write(&target_path, &data.png_bytes)?;
            format::format_avatar_saved(
                &data.bot_id,
                &target_path.display().to_string(),
                &data.mime,
                data.png_bytes.len(),
                json,
            )
        }
        BotCommand::AvatarColor { bot, color, json } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::UpdateBotExtras(Box::new(
                UpdateBotExtrasParams {
                    bot_id,
                    avatar_color: FieldPatch::Set(color),
                    skills: None,
                    events: None,
                },
            )))?;
            let BotRpcResponse::Bot(updated) = resp else {
                return Err(CliError::fail("unexpected reply for UpdateBotExtras"));
            };
            format::format_bot_detail(&updated, json)
        }
        BotCommand::ExportZip {
            bot,
            out_path,
            include_memory,
            include_avatar,
            json,
        } => {
            let bot_id = resolve_bot_id(client, &bot)?;
            let resp = client.call(BotRpcRequest::ExportBotZip {
                bot_id: bot_id.clone(),
                options: BotPackageExportOptions {
                    include_memory,
                    include_avatar,
                },
            })?;
            let BotRpcResponse::ExportedZip {
                filename,
                zip_bytes,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for ExportBotZip"));
            };
            let target_path = resolve_output_file_path(&out_path, &filename)?;
            fs::write(&target_path, &zip_bytes)?;
            format::format_exported_zip(
                &bot_id,
                &target_path.display().to_string(),
                &filename,
                zip_bytes.len(),
                json,
            )
        }
        BotCommand::ImportZip {
            in_path,
            slug,
            name,
            agent,
            json,
        } => {
            let raw_bytes =
                fs::read(&in_path).map_err(|e| CliError::fail(format!("read '{in_path}': {e}")))?;
            if raw_bytes.len() > MAX_RPC_ZIP_BYTES {
                return Err(CliError::fail(format!(
                    "package exceeds maximum RPC size ({} > {MAX_RPC_ZIP_BYTES} bytes)",
                    raw_bytes.len()
                )));
            }
            // Validate archive integrity, CRC32, and path allow-list locally before sending.
            import_bot_zip(&raw_bytes)
                .map_err(|e| CliError::fail(format!("invalid bot package: {e}")))?;
            let slug_override = slug
                .as_deref()
                .map(BotSlug::new)
                .transpose()
                .map_err(|e| CliError::usage(e.to_string()))?;
            let resp = client.call(BotRpcRequest::ImportBotZipV2 {
                zip_bytes: raw_bytes,
                name_override: name,
                slug_override,
                agent_override: agent,
            })?;
            let BotRpcResponse::Bot(cfg) = resp else {
                return Err(CliError::fail("unexpected reply for ImportBotZipV2"));
            };
            format::format_bot_detail(&cfg, json)
        }
        BotCommand::ImportExternal {
            source,
            path,
            apply,
            json,
        } => {
            let resp = client.call(BotRpcRequest::ImportExternalBots {
                source,
                path,
                dry_run: !apply,
            })?;
            let BotRpcResponse::ImportedExternalBots {
                candidates,
                imported,
            } = resp
            else {
                return Err(CliError::fail("unexpected reply for ImportExternalBots"));
            };
            format::format_imported_external(&candidates, &imported, !apply, json)
        }
    }
}

fn validate_default_export_filename(default_filename: &str) -> Result<(), CliError> {
    let has_drive_prefix = default_filename
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        && default_filename.as_bytes().get(1) == Some(&b':');
    let mut comps = Path::new(default_filename).components();
    let single_normal = matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if !single_normal || default_filename.contains(['/', '\\', '\0']) || has_drive_prefix {
        return Err(CliError::fail(format!(
            "refusing unsafe filename from daemon: {default_filename:?}"
        )));
    }
    Ok(())
}

fn resolve_output_file_path(
    out_path: &str,
    default_filename: &str,
) -> Result<std::path::PathBuf, CliError> {
    validate_default_export_filename(default_filename)?;
    let p = Path::new(out_path);
    let target_path = if out_path.ends_with('/') || out_path.ends_with('\\') || p.is_dir() {
        p.join(default_filename)
    } else {
        p.to_path_buf()
    };
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(target_path)
}

fn handle_memory_mutation_reply(
    bot_id: &BotId,
    resp: BotRpcResponse,
    op_name: &str,
    json: bool,
) -> Result<String, CliError> {
    match resp {
        BotRpcResponse::MemoryUpdated {
            content,
            restored_facts,
            removed_count,
        } => format::format_memory_updated(bot_id, &content, &restored_facts, removed_count, json),
        BotRpcResponse::Text(content) => format::format_memory(bot_id, &content, json),
        BotRpcResponse::Ok => format::format_ok(&format!("updated memory for {bot_id}"), json),
        _ => Err(CliError::fail(format!("unexpected reply for {op_name}"))),
    }
}

fn update_bot_schedules(
    client: &mut dyn BotClient,
    bot_id: BotId,
    schedules: Vec<BotScheduleConfig>,
    json: bool,
) -> Result<String, CliError> {
    let resp = client.call(BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
        bot_id,
        name: None,
        description: None,
        emoji: FieldPatch::Unchanged,
        avatar: FieldPatch::Unchanged,
        agent_id: None,
        model: FieldPatch::Unchanged,
        effort: FieldPatch::Unchanged,
        permission_mode: None,
        workspace: FieldPatch::Unchanged,
        paused: None,
        first_run_completed: None,
        notifications: None,
        schedules: Some(schedules),
        look_around: None,
        memory_tidy: None,
        mcp_tools: None,
        can_orchestrate_bots: None,
    })))?;
    let BotRpcResponse::Bot(updated) = resp else {
        return Err(CliError::fail("unexpected reply for UpdateBot"));
    };
    format::format_schedules(&updated.id, &updated.schedules, json)
}

fn exec_new<R: Read>(
    args: NewBotArgs,
    client: &mut dyn BotClient,
    stdin: &mut R,
) -> Result<String, CliError> {
    let template = match args.template_id.as_deref() {
        Some(id) => {
            let tpl = find_bot_template(id)
                .ok_or_else(|| CliError::usage(format!("unknown template '{id}'")))?;
            Some(tpl)
        }
        None => None,
    };
    let name = args
        .name
        .or_else(|| template.map(|t| t.name.to_owned()))
        .ok_or_else(|| CliError::usage("new requires <name> or --template <id>"))?;
    let slug = if let Some(ref slug_raw) = args.slug {
        validate_bot_slug(slug_raw).map_err(|e| CliError::usage(e.to_string()))?;
        Some(BotSlug::new(slug_raw).map_err(|e| CliError::usage(e.to_string()))?)
    } else {
        None
    };
    let initial_soul = match args.soul {
        Some(src) => Some(read_text_source(&src, stdin)?),
        None => None,
    };
    let description = args
        .description
        .or_else(|| template.map(|t| t.description.to_owned()))
        .unwrap_or_default();

    let resp = client.call(BotRpcRequest::CreateBotV2(Box::new(CreateBotV2Params {
        base: CreateBotParams {
            name,
            agent_id: args.agent_id,
            description,
            emoji: args.emoji,
            avatar: args.avatar,
            model: args.model,
            effort: args.effort,
            permission_mode: args.permission_mode,
            workspace: args.folder,
            template_id: args.template_id,
            initial_soul,
            can_orchestrate_bots: args.can_orchestrate_bots,
        },
        slug,
        avatar_color: args.avatar_color,
        skills: args.skills,
        events: Vec::new(),
        can_orchestrate_bots: args.can_orchestrate_bots,
    })))?;
    let BotRpcResponse::Bot(cfg) = resp else {
        return Err(CliError::fail("unexpected reply for CreateBotV2"));
    };
    format::format_bot_detail(&cfg, args.json)
}

fn exec_update(args: UpdateBotArgs, client: &mut dyn BotClient) -> Result<String, CliError> {
    let needs_existing = args.look_around_enabled.is_some()
        || args.look_around_interval_secs.is_some()
        || args.look_around_max_suggestions.is_some()
        || args.look_around_weekdays_only.is_some()
        || args.look_around_focus.is_some()
        || args.memory_tidy_enabled.is_some()
        || args.memory_tidy_interval_secs.is_some()
        || args.notify_permission.is_some()
        || args.notify_complete.is_some()
        || args.notify_error.is_some();

    let (bot_id, look_around, memory_tidy, notifications) = if needs_existing {
        let cfg = resolve_bot(client, &args.bot)?;
        let mut la = cfg.look_around.clone();
        let mut la_changed = false;
        if let Some(v) = args.look_around_enabled {
            la.enabled = v;
            la_changed = true;
        }
        if let Some(v) = args.look_around_interval_secs {
            la.interval_secs = v;
            la_changed = true;
        }
        if let Some(v) = args.look_around_max_suggestions {
            la.max_suggestions = v;
            la_changed = true;
        }
        if let Some(v) = args.look_around_weekdays_only {
            la.weekdays_only = v;
            la_changed = true;
        }
        if let Some(v) = args.look_around_focus {
            la.focus = v;
            la_changed = true;
        }

        let mut mt = cfg.memory_tidy;
        let mut mt_changed = false;
        if let Some(v) = args.memory_tidy_enabled {
            mt.enabled = v;
            mt_changed = true;
        }
        if let Some(v) = args.memory_tidy_interval_secs {
            mt.interval_secs = v;
            mt_changed = true;
        }

        let mut notif = cfg.notifications;
        let mut notif_changed = false;
        if let Some(v) = args.notify_permission {
            notif.needs_permission = v;
            notif_changed = true;
        }
        if let Some(v) = args.notify_complete {
            notif.task_complete = v;
            notif_changed = true;
        }
        if let Some(v) = args.notify_error {
            notif.could_not_finish = v;
            notif_changed = true;
        }
        (
            cfg.id,
            la_changed.then_some(la),
            mt_changed.then_some(mt),
            notif_changed.then_some(notif),
        )
    } else {
        (resolve_bot_id(client, &args.bot)?, None, None, None)
    };

    let has_base_patch = args.name.is_some()
        || args.description.is_some()
        || !args.emoji.is_unchanged()
        || !args.avatar.is_unchanged()
        || args.agent_id.is_some()
        || !args.model.is_unchanged()
        || !args.effort.is_unchanged()
        || args.permission_mode.is_some()
        || !args.workspace.is_unchanged()
        || args.paused.is_some()
        || args.first_run_completed.is_some()
        || args.can_orchestrate_bots.is_some()
        || notifications.is_some()
        || look_around.is_some()
        || memory_tidy.is_some();

    let mut latest: Option<BotConfig> = None;
    if has_base_patch {
        let resp = client.call(BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
            bot_id: bot_id.clone(),
            name: args.name,
            description: args.description,
            emoji: args.emoji,
            avatar: args.avatar,
            agent_id: args.agent_id,
            model: args.model,
            effort: args.effort,
            permission_mode: args.permission_mode,
            workspace: args.workspace,
            paused: args.paused,
            first_run_completed: args.first_run_completed,
            notifications,
            schedules: None,
            look_around,
            memory_tidy,
            mcp_tools: None,
            can_orchestrate_bots: args.can_orchestrate_bots,
        })))?;
        let BotRpcResponse::Bot(updated) = resp else {
            return Err(CliError::fail("unexpected reply for UpdateBot"));
        };
        latest = Some(*updated);
    }

    if !args.avatar_color.is_unchanged() {
        let resp = client.call(BotRpcRequest::UpdateBotExtras(Box::new(
            UpdateBotExtrasParams {
                bot_id,
                avatar_color: args.avatar_color,
                skills: None,
                events: None,
            },
        )))?;
        let BotRpcResponse::Bot(updated) = resp else {
            return Err(CliError::fail("unexpected reply for UpdateBotExtras"));
        };
        latest = Some(*updated);
    }

    let updated =
        latest.ok_or_else(|| CliError::usage("update requires at least one field flag"))?;
    format::format_bot_detail(&updated, args.json)
}

fn qualify_item_id(
    client: &mut dyn BotClient,
    bot: Option<&str>,
    raw_item_id: &str,
) -> Result<(Option<BotId>, String), CliError> {
    let trimmed = raw_item_id.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("item ID must not be empty"));
    }
    let Some(bot_sel) = bot else {
        return Ok((None, trimmed.to_owned()));
    };
    let bot_id = resolve_bot_id(client, bot_sel)?;
    if let Some(num) = trimmed.strip_prefix('#')
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit())
    {
        return Ok((Some(bot_id.clone()), format!("{bot_id}#{num}")));
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Ok((Some(bot_id.clone()), format!("{bot_id}#{trimmed}")));
    }
    if let Some((prefix, _)) = trimmed.split_once('#')
        && prefix != bot_id.as_str()
    {
        return Err(CliError::usage(format!(
            "item '{trimmed}' does not belong to bot '{}'",
            bot_id.as_str()
        )));
    }
    Ok((Some(bot_id), trimmed.to_owned()))
}

fn resolve_optional_comment(
    comment: Option<String>,
    comment_file: Option<&str>,
) -> Result<(Option<String>, bool), CliError> {
    if let Some(path) = comment_file {
        let file_text =
            fs::read_to_string(path).map_err(|e| CliError::fail(format!("read '{path}': {e}")))?;
        if file_text.trim().is_empty() {
            return Err(CliError::usage(format!("comment file '{path}' is empty")));
        }
        let merged = match comment {
            Some(note) if !note.trim().is_empty() => format!("{file_text}\n\n{note}"),
            _ => file_text,
        };
        Ok((Some(merged), true))
    } else {
        Ok((comment, false))
    }
}

fn compute_items_ask_advice(
    status: Option<BotItemStatus>,
    comment: Option<&str>,
    comment_from_file: bool,
    decisions: &[BotItemDecision],
) -> Option<AskAdvice> {
    let run_linter = |c: Option<&str>, ds: &[BotItemDecision]| {
        if comment_from_file {
            bot_item_ask_advice_without(c, ds, AskAdviceCode::LongContext)
        } else {
            bot_item_ask_advice(c, ds)
        }
    };
    if !decisions.is_empty() {
        return run_linter(comment, decisions);
    }
    if status == Some(BotItemStatus::NeedsYou) {
        let no_structured_tip = "Posted. Tip: Pass --ask \"<question>?\" with --option values so your owner sees quick-reply buttons. Set Needs you again if you rewrite it.";
        if comment.is_none_or(|c| c.trim().is_empty()) {
            return Some(AskAdvice {
                code: AskAdviceCode::NoQuestion,
                tip: no_structured_tip.to_owned(),
            });
        }
        return run_linter(comment, &[]).or_else(|| {
            Some(AskAdvice {
                code: AskAdviceCode::ProseChoices,
                tip: no_structured_tip.to_owned(),
            })
        });
    }
    None
}

/// An older `krilld` answers a request variant or trailer it cannot decode with `bad request`.
fn is_old_daemon_rejection(err: &CliError) -> bool {
    err.message == "bad request"
}

/// Sends `UpdateItem`. An N-1 `krilld` rejects the multi-select trailer (`--multi`), so retry
/// once without it rather than failing the whole update.
fn call_update_item(
    client: &mut dyn BotClient,
    params: UpdateBotItemParams,
) -> Result<BotRpcResponse, CliError> {
    let legacy = params.decisions.iter().any(|d| d.multi).then(|| {
        let mut legacy = params.clone();
        for decision in &mut legacy.decisions {
            decision.multi = false;
        }
        legacy
    });
    match client.call(BotRpcRequest::UpdateItem(Box::new(params))) {
        Err(err) if is_old_daemon_rejection(&err) => match legacy {
            Some(legacy) => client.call(BotRpcRequest::UpdateItem(Box::new(legacy))),
            None => Err(err),
        },
        other => other,
    }
}

fn exec_items_add(args: ItemsAddArgs, client: &mut dyn BotClient) -> Result<String, CliError> {
    let (comment, comment_from_file) =
        resolve_optional_comment(args.comment, args.comment_file.as_deref())?;
    let advice = compute_items_ask_advice(
        args.status,
        comment.as_deref(),
        comment_from_file,
        &args.decisions,
    );
    let needs_followup = !args.decisions.is_empty() || comment.is_some();
    let defer_needs_you =
        !args.decisions.is_empty() && args.status == Some(BotItemStatus::NeedsYou);
    let create_status = if defer_needs_you { None } else { args.status };

    let bot_id = resolve_bot_id(client, &args.bot)?;
    let resp = client.call(BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
        bot_id,
        title: args.title,
        description: args.body,
        done_means: args.done_means,
        status: create_status,
        links: args.links,
        waiting_reason: args.waiting_reason,
    })))?;
    let BotRpcResponse::Item(created) = resp else {
        return Err(CliError::fail("unexpected reply for CreateItem"));
    };
    let item = if needs_followup {
        let update_resp = call_update_item(
            client,
            UpdateBotItemParams {
                item_id: created.uid,
                title: None,
                description: None,
                done_means: None,
                status: if defer_needs_you {
                    Some(BotItemStatus::NeedsYou)
                } else {
                    None
                },
                comment,
                decisions: args.decisions,
                close_note: None,
                snoozed_until_ms: FieldPatch::Unchanged,
                waiting_reason: None,
            },
        )?;
        let BotRpcResponse::Item(updated) = update_resp else {
            return Err(CliError::fail("unexpected reply for UpdateItem"));
        };
        updated
    } else {
        created
    };
    format::format_item_detail_with_advice(&item, advice.as_ref(), args.json)
}

fn exec_items_update(
    args: ItemsUpdateArgs,
    client: &mut dyn BotClient,
    now_ms: u64,
) -> Result<String, CliError> {
    let snoozed_until_ms = if args.unsnooze {
        FieldPatch::Clear
    } else if let Some(ref until) = args.snooze {
        parse_snooze_until(until, now_ms)?
    } else {
        FieldPatch::Unchanged
    };
    let (comment, comment_from_file) =
        resolve_optional_comment(args.comment, args.comment_file.as_deref())?;
    let advice = compute_items_ask_advice(
        args.status,
        comment.as_deref(),
        comment_from_file,
        &args.decisions,
    );
    let (_, qualified) = qualify_item_id(client, args.bot.as_deref(), &args.item_id)?;
    let resp = call_update_item(
        client,
        UpdateBotItemParams {
            item_id: qualified,
            title: args.title,
            description: args.body,
            done_means: args.done_means,
            status: args.status,
            comment,
            decisions: args.decisions,
            close_note: args.close_note,
            snoozed_until_ms,
            waiting_reason: args.waiting_reason,
        },
    )?;
    let BotRpcResponse::Item(item) = resp else {
        return Err(CliError::fail("unexpected reply for UpdateItem"));
    };
    format::format_item_detail_with_advice(&item, advice.as_ref(), args.json)
}

fn exec_connector_configure(
    args: ConnectorPatchArgs,
    client: &mut dyn BotClient,
) -> Result<String, CliError> {
    let cfg = resolve_bot(client, &args.bot)?;
    let mut connectors = cfg.connectors.clone();
    let mut start_google_oauth = false;
    let mut config_changed = false;

    match args.patch {
        ConnectorPatch::Telegram {
            enabled,
            secret_ref,
            allowed_chats,
            allowed_users,
            acts_for,
        } => {
            if let Some(v) = enabled {
                connectors.telegram.enabled = v;
                if v && connectors.telegram.secret_ref.is_none() {
                    connectors.telegram.secret_ref = Some(build_secret_ref(&cfg.id, "telegram"));
                }
                config_changed = true;
            }
            if let Some(r) = secret_ref {
                connectors.telegram.secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            }
            if let Some(chats) = allowed_chats {
                connectors.telegram.allowed_chat_ids = chats;
                config_changed = true;
            }
            if let Some(users) = allowed_users {
                connectors.telegram.allowed_user_ids = users;
                config_changed = true;
            }
            if let Some(a) = acts_for {
                connectors.telegram.acts_for = a;
                config_changed = true;
            }
        }
        ConnectorPatch::Slack {
            enabled,
            app_token_ref,
            bot_token_ref,
            allowed_channels,
            allowed_users,
            mirror_desktop,
            acts_for,
        } => {
            if let Some(v) = enabled {
                connectors.slack.enabled = v;
                if v {
                    if connectors.slack.app_token_secret_ref.is_none() {
                        connectors.slack.app_token_secret_ref =
                            Some(build_secret_ref(&cfg.id, "slack-app"));
                    }
                    if connectors.slack.bot_token_secret_ref.is_none() {
                        connectors.slack.bot_token_secret_ref =
                            Some(build_secret_ref(&cfg.id, "slack-bot"));
                    }
                }
                config_changed = true;
            }
            if let Some(r) = app_token_ref {
                connectors.slack.app_token_secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            }
            if let Some(r) = bot_token_ref {
                connectors.slack.bot_token_secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            }
            if let Some(ch) = allowed_channels {
                connectors.slack.allowed_channel_ids = ch;
                config_changed = true;
            }
            if let Some(u) = allowed_users {
                connectors.slack.allowed_user_ids = u;
                config_changed = true;
            }
            if let Some(m) = mirror_desktop {
                connectors.slack.mirror_desktop = m;
                config_changed = true;
            }
            if let Some(a) = acts_for {
                connectors.slack.acts_for = a;
                config_changed = true;
            }
        }
        ConnectorPatch::Discord {
            enabled,
            bot_token_ref,
            allowed_guilds,
            allowed_channels,
            allowed_users,
            acts_for,
        } => {
            if let Some(v) = enabled {
                connectors.discord.enabled = v;
                if v && connectors.discord.bot_token_secret_ref.is_none() {
                    connectors.discord.bot_token_secret_ref =
                        Some(build_secret_ref(&cfg.id, "discord"));
                }
                config_changed = true;
            }
            if let Some(r) = bot_token_ref {
                connectors.discord.bot_token_secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            }
            if let Some(g) = allowed_guilds {
                connectors.discord.allowed_guild_ids = g;
                config_changed = true;
            }
            if let Some(c) = allowed_channels {
                connectors.discord.allowed_channel_ids = c;
                config_changed = true;
            }
            if let Some(u) = allowed_users {
                connectors.discord.allowed_user_ids = u;
                config_changed = true;
            }
            if let Some(a) = acts_for {
                connectors.discord.acts_for = a;
                config_changed = true;
            }
        }
        ConnectorPatch::Google {
            enabled,
            poll_secs,
            services,
            client_secret_ref,
            token_secret_ref,
            start_oauth,
        } => {
            start_google_oauth = start_oauth;
            config_changed = enabled.is_some()
                || poll_secs.is_some()
                || services.is_some()
                || client_secret_ref.is_some()
                || token_secret_ref.is_some();
            if let Some(v) = enabled {
                connectors.google.enabled = v;
                if v {
                    if connectors.google.oauth_client_secret_ref.is_none() {
                        connectors.google.oauth_client_secret_ref =
                            Some(build_secret_ref(&cfg.id, "google-oauth"));
                    }
                    if connectors.google.token_secret_ref.is_none() {
                        connectors.google.token_secret_ref =
                            Some(build_secret_ref(&cfg.id, "google-token"));
                    }
                    if services.is_none() {
                        let s = &mut connectors.google.services;
                        if !(s.gmail || s.calendar || s.drive || s.docs || s.sheets || s.contacts) {
                            s.gmail = true;
                            s.calendar = true;
                        }
                    }
                }
            }
            if let Some(secs) = poll_secs {
                connectors.google.poll_interval_secs = secs;
            }
            if let Some(svcs) = services {
                let mut g = GoogleServicesConfig::default();
                for s in svcs {
                    match s {
                        GoogleServiceKind::Gmail => g.gmail = true,
                        GoogleServiceKind::Calendar => g.calendar = true,
                        GoogleServiceKind::Drive => g.drive = true,
                        GoogleServiceKind::Docs => g.docs = true,
                        GoogleServiceKind::Sheets => g.sheets = true,
                        GoogleServiceKind::Contacts => g.contacts = true,
                    }
                }
                connectors.google.services = g;
            }
            if let Some(r) = client_secret_ref {
                connectors.google.oauth_client_secret_ref = Some(build_secret_ref(&cfg.id, &r));
            }
            if let Some(r) = token_secret_ref {
                connectors.google.token_secret_ref = Some(build_secret_ref(&cfg.id, &r));
            }
        }
        ConnectorPatch::GitHub {
            enabled,
            repos,
            use_gh_cli,
            token_ref,
            poll_secs,
        } => {
            if let Some(v) = enabled {
                connectors.github.enabled = v;
                config_changed = true;
            }
            if let Some(r) = repos {
                connectors.github.repos = r;
                config_changed = true;
            }
            if let Some(gh) = use_gh_cli {
                connectors.github.use_gh_cli = gh;
                config_changed = true;
            }
            if let Some(r) = token_ref {
                connectors.github.token_secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            } else if config_changed
                && connectors.github.enabled
                && !connectors.github.use_gh_cli
                && connectors.github.token_secret_ref.is_none()
            {
                connectors.github.token_secret_ref = Some(build_secret_ref(&cfg.id, "github"));
            }
            if let Some(secs) = poll_secs {
                connectors.github.poll_interval_secs = secs;
                config_changed = true;
            }
        }
        ConnectorPatch::Linear {
            enabled,
            teams,
            api_key_ref,
            poll_secs,
        } => {
            if let Some(v) = enabled {
                connectors.linear.enabled = v;
                if v && connectors.linear.api_key_secret_ref.is_none() {
                    connectors.linear.api_key_secret_ref =
                        Some(build_secret_ref(&cfg.id, "linear"));
                }
                config_changed = true;
            }
            if let Some(t) = teams {
                connectors.linear.team_keys = t;
                config_changed = true;
            }
            if let Some(r) = api_key_ref {
                connectors.linear.api_key_secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            }
            if let Some(secs) = poll_secs {
                connectors.linear.poll_interval_secs = secs;
                config_changed = true;
            }
        }
        ConnectorPatch::Composio {
            enabled,
            apps,
            api_key_ref,
        } => {
            if let Some(v) = enabled {
                connectors.composio.enabled = v;
                if v && connectors.composio.api_key_secret_ref.is_none() {
                    connectors.composio.api_key_secret_ref =
                        Some(build_secret_ref(&cfg.id, "composio"));
                }
                config_changed = true;
            }
            if let Some(a) = apps {
                connectors.composio.enabled_apps = a;
                config_changed = true;
            }
            if let Some(r) = api_key_ref {
                connectors.composio.api_key_secret_ref = Some(build_secret_ref(&cfg.id, &r));
                config_changed = true;
            }
        }
    }

    let mut updated_bot = cfg.clone();
    if config_changed {
        let resp = client.call(BotRpcRequest::SetConnectorConfig {
            bot_id: cfg.id.clone(),
            connectors: Box::new(connectors),
        })?;
        match resp {
            BotRpcResponse::Bot(b) => updated_bot = *b,
            BotRpcResponse::Ok => {}
            _ => return Err(CliError::fail("unexpected reply for SetConnectorConfig")),
        }
    }

    if start_google_oauth {
        let resp = client.call(BotRpcRequest::StartGoogleOAuth {
            bot_id: updated_bot.id.clone(),
        })?;
        let BotRpcResponse::GoogleOAuthStarted { auth_url, state } = resp else {
            return Err(CliError::fail("unexpected reply for StartGoogleOAuth"));
        };
        return format::format_google_oauth_started(&updated_bot.id, &auth_url, &state, args.json);
    }

    format::format_bot_connectors(&updated_bot, args.json)
}

fn is_allowed_mcp_url(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    for prefix in ["http://127.0.0.1", "http://localhost", "http://[::1]"] {
        if let Some(rest) = url.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with(':') || rest.starts_with('/'))
        {
            return true;
        }
    }
    false
}

fn exec_tools_add(args: ToolsAddArgs, client: &mut dyn BotClient) -> Result<String, CliError> {
    let cfg = resolve_bot(client, &args.bot)?;
    let curated = find_bot_mcp_app(&args.app_id);

    let endpoint_url = args
        .url
        .or_else(|| curated.map(|app| app.endpoint_url.to_owned()));
    if endpoint_url.is_none() && args.command.is_empty() {
        return Err(CliError::usage(format!(
            "unknown curated MCP app '{}'; specify --url <https://...> or --cmd <bin>",
            args.app_id
        )));
    }
    if let Some(ref url) = endpoint_url
        && !is_allowed_mcp_url(url)
    {
        return Err(CliError::usage(
            "MCP endpoint --url must use https:// (or loopback http://127.0.0.1 / http://localhost / http://[::1])",
        ));
    }

    let name = args
        .name
        .or_else(|| curated.map(|app| app.name.to_owned()))
        .unwrap_or_else(|| args.app_id.clone());
    let mut header_names = args.headers;
    if header_names.is_empty()
        && let Some(h) = curated.and_then(|app| app.header_name)
    {
        header_names.push(h.to_owned());
    }
    let auth_kind = args.auth_kind.unwrap_or_else(|| {
        if let Some(app) = curated {
            app.auth_kind
        } else if !header_names.is_empty() || args.secret_ref.is_some() {
            BotMcpAuthKind::BearerHeader
        } else {
            BotMcpAuthKind::None
        }
    });
    let secret_ref = match args.secret_ref {
        Some(r) => Some(build_secret_ref(&cfg.id, &r)),
        None if auth_kind != BotMcpAuthKind::None => {
            Some(build_secret_ref(&cfg.id, &format!("mcp:{}", args.app_id)))
        }
        None => None,
    };

    let entry = BotMcpToolConfig {
        id: args.app_id,
        name,
        endpoint_url,
        command: args.command,
        auth_kind,
        header_names,
        secret_ref,
        enabled: true,
    };

    let mut tools = cfg.mcp_tools;
    if let Some(slot) = tools.iter_mut().find(|t| t.id == entry.id) {
        *slot = entry;
    } else {
        tools.push(entry);
    }

    let resp = client.call(BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
        bot_id: cfg.id,
        name: None,
        description: None,
        emoji: FieldPatch::Unchanged,
        avatar: FieldPatch::Unchanged,
        agent_id: None,
        model: FieldPatch::Unchanged,
        effort: FieldPatch::Unchanged,
        permission_mode: None,
        workspace: FieldPatch::Unchanged,
        paused: None,
        first_run_completed: None,
        notifications: None,
        schedules: None,
        look_around: None,
        memory_tidy: None,
        mcp_tools: Some(tools),
        can_orchestrate_bots: None,
    })))?;
    let BotRpcResponse::Bot(updated) = resp else {
        return Err(CliError::fail("unexpected reply for UpdateBot"));
    };
    format::format_tools(&updated.id, &updated.mcp_tools, args.json)
}

pub(crate) fn build_secret_ref(bot_id: &BotId, key: &str) -> String {
    let trimmed = key.trim();
    let bot_prefix = format!("{}:", bot_id.as_str());
    if trimmed.starts_with(&bot_prefix) || trimmed.starts_with("keychain:") {
        trimmed.to_owned()
    } else {
        format!("{bot_prefix}{trimmed}")
    }
}

fn read_text_source<R: Read>(source: &TextInputSource, stdin: &mut R) -> Result<String, CliError> {
    match source {
        TextInputSource::Inline(s) => Ok(s.clone()),
        TextInputSource::File(path) => {
            fs::read_to_string(path).map_err(|e| CliError::fail(format!("read '{path}': {e}")))
        }
        TextInputSource::Stdin => {
            let mut buf = String::new();
            stdin
                .read_to_string(&mut buf)
                .map_err(|e| CliError::fail(format!("read stdin: {e}")))?;
            Ok(buf)
        }
    }
}

fn is_not_found_error(err: &CliError) -> bool {
    let lower = err.message.to_ascii_lowercase();
    lower.contains("not found") || lower.contains("unknown bot")
}

/// Returns `true` for canonical daemon-assigned numeric bot IDs (`bot-<digits>`).
/// When `GetBot` returns `"bot not found"` for a canonical ID, retrying or falling back
/// to `ListBots` cannot resurrect a deleted bot and only creates extra RPC bursts.
fn is_canonical_bot_id(selector: &str) -> bool {
    selector
        .strip_prefix("bot-")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn match_bot_in_list(bots: &[BotConfig], trimmed: &str) -> Result<BotConfig, CliError> {
    if let Some(found) = bots
        .iter()
        .find(|b| b.id.as_str() == trimmed || b.slug.as_str() == trimmed)
    {
        return Ok(found.clone());
    }
    let name_matches: Vec<&BotConfig> = bots
        .iter()
        .filter(|b| b.name.eq_ignore_ascii_case(trimmed))
        .collect();
    match name_matches.as_slice() {
        [only] => Ok((*only).clone()),
        [] => Err(CliError::fail(format!("bot '{trimmed}' not found"))),
        _ => Err(CliError::fail(format!(
            "ambiguous bot name '{trimmed}'; specify its slug or ID"
        ))),
    }
}

/// Resolves a bot reference (exact ID, slug, or case-insensitive display name) to its `BotConfig`.
fn resolve_bot(client: &mut dyn BotClient, selector: &str) -> Result<BotConfig, CliError> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("bot selector must not be empty"));
    }
    if let Ok(bot_id) = BotId::new(trimmed) {
        match client.call(BotRpcRequest::GetBot { bot_id }) {
            Ok(BotRpcResponse::Bot(cfg)) => return Ok(*cfg),
            Ok(_) => return Err(CliError::fail("unexpected reply for GetBot")),
            Err(err) => {
                if !is_not_found_error(&err) {
                    return Err(err);
                }
                if is_canonical_bot_id(trimmed) {
                    return Err(CliError::fail(format!("bot '{trimmed}' not found")));
                }
            }
        }
    }
    let resp = client.call(BotRpcRequest::ListBots)?;
    let BotRpcResponse::Bots(bots) = resp else {
        return Err(CliError::fail("unexpected reply for ListBots"));
    };
    match_bot_in_list(&bots, trimmed)
}

fn resolve_bot_id(client: &mut dyn BotClient, selector: &str) -> Result<BotId, CliError> {
    Ok(resolve_bot(client, selector)?.id)
}

/// Resolves multiple bot selectors without retrying `GetBot` after a `"bot not found"` reply:
/// once `ListBots` is fetched for any slug/name fallback, all remaining selectors resolve from it.
fn resolve_bot_ids(
    client: &mut dyn BotClient,
    selectors: &[String],
) -> Result<Vec<BotId>, CliError> {
    let mut cached_list: Option<Vec<BotConfig>> = None;
    let mut out = Vec::with_capacity(selectors.len());
    for selector in selectors {
        let trimmed = selector.trim();
        if trimmed.is_empty() {
            return Err(CliError::usage("bot selector must not be empty"));
        }
        if let Some(bots) = &cached_list {
            out.push(match_bot_in_list(bots, trimmed)?.id);
            continue;
        }
        if let Ok(bot_id) = BotId::new(trimmed) {
            match client.call(BotRpcRequest::GetBot { bot_id }) {
                Ok(BotRpcResponse::Bot(cfg)) => {
                    out.push(cfg.id);
                    continue;
                }
                Ok(_) => return Err(CliError::fail("unexpected reply for GetBot")),
                Err(err) => {
                    if !is_not_found_error(&err) {
                        return Err(err);
                    }
                    if is_canonical_bot_id(trimmed) {
                        return Err(CliError::fail(format!("bot '{trimmed}' not found")));
                    }
                }
            }
        }
        let resp = client.call(BotRpcRequest::ListBots)?;
        let BotRpcResponse::Bots(bots) = resp else {
            return Err(CliError::fail("unexpected reply for ListBots"));
        };
        let found = match_bot_in_list(&bots, trimmed)?;
        out.push(found.id);
        cached_list = Some(bots);
    }
    Ok(out)
}

/// Parses a snooze deadline (`30m`, `2h`, `1d`, `1w`, epoch secs/ms, ISO `YYYY-MM-DD[THH:MM[:SS]Z]`,
/// or `clear`/`none`/`off`) into a `FieldPatch<u64>` epoch-millisecond timestamp.
pub(crate) fn parse_snooze_until(raw: &str, now_ms: u64) -> Result<FieldPatch<u64>, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("snooze duration or timestamp is empty"));
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "clear" | "none" | "off"
    ) {
        return Ok(FieldPatch::Clear);
    }
    // Pure integer: epoch ms (>= 1e12) or epoch secs (>= 1e9)
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let num = trimmed
            .parse::<u64>()
            .map_err(|_| CliError::usage(format!("invalid snooze timestamp '{trimmed}'")))?;
        let ms = if num >= 1_000_000_000_000 {
            num
        } else {
            num.saturating_mul(1000)
        };
        return Ok(FieldPatch::Set(ms));
    }
    // Relative suffix: s / m / h / d / w
    if let Some(unit) = trimmed.bytes().last()
        && let Some(prefix) = trimmed.get(..trimmed.len().saturating_sub(1))
        && !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_digit())
    {
        let mult_secs: Option<u64> = match unit.to_ascii_lowercase() {
            b's' => Some(1),
            b'm' => Some(60),
            b'h' => Some(3_600),
            b'd' => Some(86_400),
            b'w' => Some(7 * 86_400),
            _ => None,
        };
        if let Some(mult) = mult_secs {
            let count = prefix
                .parse::<u64>()
                .map_err(|_| CliError::usage(format!("invalid snooze duration '{trimmed}'")))?;
            let delta_ms = count.saturating_mul(mult).saturating_mul(1000);
            return Ok(FieldPatch::Set(now_ms.saturating_add(delta_ms)));
        }
    }
    // ISO date or UTC datetime: YYYY-MM-DD or YYYY-MM-DDTHH:MM(:SS)?Z?
    if let Some(ms) = parse_iso_utc_ms(trimmed) {
        return Ok(FieldPatch::Set(ms));
    }
    Err(CliError::usage(format!(
        "invalid snooze value '{trimmed}' (expected e.g. 30m, 2h, 1d, 2026-11-25, 2026-11-25T09:00Z, or clear)"
    )))
}

fn days_in_month(year: i64, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => {
            let is_leap =
                (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0;
            Some(if is_leap { 29 } else { 28 })
        }
        _ => None,
    }
}

fn parse_iso_utc_ms(raw: &str) -> Option<u64> {
    let (date_part, time_part) = match raw.split_once('T').or_else(|| raw.split_once('t')) {
        Some((d, t)) => (d, Some(t.trim_end_matches(['Z', 'z']))),
        None => (raw, None),
    };
    let mut date_it = date_part.split('-');
    let year: i64 = date_it.next()?.parse().ok()?;
    let month: u32 = date_it.next()?.parse().ok()?;
    let day: u32 = date_it.next()?.parse().ok()?;
    let max_day = days_in_month(year, month)?;
    if date_it.next().is_some() || !(1..=max_day).contains(&day) {
        return None;
    }
    let (hour, minute, second) = match time_part {
        None => (0u64, 0u64, 0u64),
        Some(tp) => {
            let mut t_it = tp.split(':');
            let h: u64 = t_it.next()?.parse().ok()?;
            let m: u64 = t_it.next()?.parse().ok()?;
            let s: u64 = match t_it.next() {
                Some(sec) => sec.parse().ok()?,
                None => 0,
            };
            if t_it.next().is_some() || h > 23 || m > 59 || s > 59 {
                return None;
            }
            (h, m, s)
        }
    };
    let days = days_from_civil(year, month, day)?;
    if days < 0 {
        return None;
    }
    let secs = u64::try_from(days)
        .ok()?
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    secs.checked_mul(1000)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = if month <= 2 {
        year.checked_sub(1)?
    } else {
        year
    };
    let era = y.div_euclid(400);
    let yoe = u64::try_from(y.rem_euclid(400)).ok()?;
    let m = u64::from(month);
    let d = u64::from(day);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let total = era
        .checked_mul(146_097)?
        .checked_add(i64::try_from(doe).ok()?)?
        .checked_sub(719_468)?;
    Some(total)
}

/// Howard Hinnant's days-to-civil algorithm: formats UTC epoch seconds as `YYYY-MM-DD`.
pub(crate) fn today_iso_utc(epoch_secs: u64) -> String {
    let z = i64::try_from(epoch_secs / 86_400)
        .unwrap_or(0)
        .saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

const DEFAULT_ITEMS_PAGE_LIMIT: usize = 50;
const MAX_ITEMS_PAGE_LIMIT: usize = 200;

fn parse_items_cursor(raw: &str) -> Result<(u64, &str), CliError> {
    let Some((ts_str, uid)) = raw.split_once('|') else {
        return Err(CliError::usage(
            "invalid --cursor (expected <timestamp_ms>|<uid>)",
        ));
    };
    let ts = ts_str
        .parse::<u64>()
        .map_err(|_| CliError::usage("invalid --cursor timestamp"))?;
    if uid.is_empty() {
        return Err(CliError::usage("invalid --cursor uid"));
    }
    Ok((ts, uid))
}

struct FilteredItemsPageQuery<'a> {
    bot_id: Option<BotId>,
    status: BotItemStatus,
    include_closed: bool,
    include_snoozed: bool,
    limit: Option<u32>,
    cursor: Option<&'a str>,
    page: Option<u32>,
    now_ms: u64,
}

fn list_filtered_items_page(
    client: &mut dyn BotClient,
    query: FilteredItemsPageQuery<'_>,
) -> Result<BotItemsPage, CliError> {
    let FilteredItemsPageQuery {
        bot_id,
        status,
        include_closed,
        include_snoozed,
        limit,
        cursor,
        page,
        now_ms,
    } = query;
    let parsed_cursor = cursor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_items_cursor)
        .transpose()?;

    let resp = client.call(BotRpcRequest::ListItems {
        bot_id,
        include_closed,
    })?;
    let BotRpcResponse::Items(mut items) = resp else {
        return Err(CliError::fail("unexpected reply for ListItems"));
    };

    items.retain(|item| {
        item.status == status
            && (include_snoozed || item.snoozed_until_ms.is_none_or(|until| until <= now_ms))
    });
    items.sort_by(|a, b| {
        b.last_activity_at_ms
            .cmp(&a.last_activity_at_ms)
            .then_with(|| b.uid.cmp(&a.uid))
    });

    let total_count = items.len();
    let unseen_count = if items.is_empty() {
        0
    } else {
        let mut seen_by_bot: BTreeMap<BotId, u64> = BTreeMap::new();
        let owners: BTreeSet<BotId> = items.iter().map(|i| i.owner_bot_id.clone()).collect();
        for owner in owners {
            let seen_id = match client.call(BotRpcRequest::GetBotUpcoming {
                bot_id: owner.clone(),
            }) {
                Ok(BotRpcResponse::Upcoming(up)) => up.items_seen_event_id,
                _ => 0,
            };
            seen_by_bot.insert(owner, seen_id);
        }
        items
            .iter()
            .filter(|item| {
                let seen_id = seen_by_bot.get(&item.owner_bot_id).copied().unwrap_or(0);
                item.events.iter().any(|ev| ev.id > seen_id)
            })
            .count()
    };

    let after_cursor: Vec<BotItem> = match parsed_cursor {
        Some((cursor_ts, cursor_uid)) => items
            .into_iter()
            .filter(|item| {
                item.last_activity_at_ms < cursor_ts
                    || (item.last_activity_at_ms == cursor_ts && item.uid.as_str() < cursor_uid)
            })
            .collect(),
        None => items,
    };

    let page_limit = limit
        .and_then(|n| usize::try_from(n).ok())
        .map_or(DEFAULT_ITEMS_PAGE_LIMIT, |n| {
            n.clamp(1, MAX_ITEMS_PAGE_LIMIT)
        });
    let skip = page.map_or(0, |p| {
        usize::try_from(p.saturating_sub(1))
            .unwrap_or(usize::MAX)
            .saturating_mul(page_limit)
    });
    let page_items: Vec<BotItem> = after_cursor
        .iter()
        .skip(skip)
        .take(page_limit)
        .cloned()
        .collect();
    let has_more = after_cursor.len() > skip.saturating_add(page_items.len());
    let next_cursor = if has_more {
        page_items
            .last()
            .map(|last| format!("{}|{}", last.last_activity_at_ms, last.uid))
    } else {
        None
    };

    Ok(BotItemsPage {
        items: page_items,
        next_cursor,
        total_count,
        unseen_count,
    })
}

fn raw_decision_question_line(question: &str) -> &str {
    question
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| question.trim())
}

fn decision_question_line(question: &str) -> String {
    let first = raw_decision_question_line(question);
    let stripped = first.trim_start_matches(|c: char| {
        matches!(c, '#' | '>' | '-' | '*' | '+') || c.is_whitespace()
    });
    stripped
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim()
        .to_owned()
}

fn active_decision_event(events: &[BotItemEvent]) -> Option<&BotItemEvent> {
    let mut current: Option<&BotItemEvent> = None;
    let mut prev_had_decisions = false;
    for ev in events {
        if ev.kind == BotItemEventKind::Status {
            let lower = ev.text.to_ascii_lowercase();
            if lower.contains("-> done")
                || lower.contains("-> canceled")
                || (lower.contains("-> working") && lower.contains("skipped"))
            {
                current = None;
                prev_had_decisions = false;
                continue;
            }
            if lower.contains("-> needs_you") {
                if !ev.decisions.is_empty() {
                    current = Some(ev);
                    prev_had_decisions = true;
                } else if !prev_had_decisions {
                    current = None;
                }
                continue;
            }
        }
        if ev.decisions.is_empty() {
            prev_had_decisions = false;
        } else {
            current = Some(ev);
            prev_had_decisions = true;
        }
    }
    current
}

fn collect_decision_answers(
    decisions: &[BotItemDecision],
    events: &[BotItemEvent],
    ask_event_id: u64,
) -> Vec<Option<String>> {
    let mut answers = vec![None; decisions.len()];
    for ev in events {
        if ev.id <= ask_event_id
            || ev.kind != BotItemEventKind::Commented
            || !matches!(ev.actor, BotItemActor::Owner { .. })
        {
            continue;
        }
        for raw_line in ev.text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let mut best_len = 0_usize;
            let mut best_matches: Vec<(usize, String)> = Vec::new();
            for (idx, dec) in decisions.iter().enumerate() {
                let norm = decision_question_line(&dec.question);
                let raw = raw_decision_question_line(&dec.question);
                let mut best_for_dec: Option<String> = None;
                for cand in [norm.as_str(), raw] {
                    if cand.is_empty() {
                        continue;
                    }
                    let prefix = format!("{cand} →");
                    if line.starts_with(&prefix)
                        && best_for_dec
                            .as_ref()
                            .is_none_or(|prev| prefix.len() > prev.len())
                    {
                        best_for_dec = Some(prefix);
                    }
                }
                if let Some(prefix) = best_for_dec {
                    match prefix.len().cmp(&best_len) {
                        std::cmp::Ordering::Greater => {
                            best_len = prefix.len();
                            best_matches.clear();
                            best_matches.push((idx, prefix));
                        }
                        std::cmp::Ordering::Equal => {
                            best_matches.push((idx, prefix));
                        }
                        std::cmp::Ordering::Less => {}
                    }
                }
            }
            let Some((target_idx, matched_prefix)) = best_matches
                .iter()
                .find(|(idx, _)| answers.get(*idx).is_some_and(Option::is_none))
                .or_else(|| best_matches.first())
            else {
                continue;
            };
            let val = line
                .strip_prefix(matched_prefix.as_str())
                .unwrap_or("")
                .trim();
            if let Some(slot) = answers.get_mut(*target_idx) {
                *slot = Some(val.to_owned());
            }
        }
    }
    answers
}

/// Resolves the target decision on the active `NeedsYou` decision event, mirroring
/// `krilld::bots::items::resolve_target_decision_on_event` (`ev_id:dec_idx`, numeric `dec_idx`,
/// question-text match, or first unanswered decision when omitted).
fn resolve_answer_decision<'a>(
    item: &'a BotItem,
    decision_id: Option<&str>,
) -> Option<(u64, usize, &'a BotItemDecision)> {
    if item.status != BotItemStatus::NeedsYou {
        return None;
    }
    let ask_ev = active_decision_event(&item.events)?;
    let existing = collect_decision_answers(&ask_ev.decisions, &item.events, ask_ev.id);
    let trimmed = decision_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(raw) = trimmed {
        if let Some((ev_part, dec_part)) = raw.split_once(':')
            && let (Ok(ev_id), Ok(dec_idx)) = (ev_part.parse::<u64>(), dec_part.parse::<usize>())
        {
            if ev_id == ask_ev.id {
                return ask_ev
                    .decisions
                    .get(dec_idx)
                    .map(|d| (ask_ev.id, dec_idx, d));
            }
            return None;
        }
        if let Ok(dec_idx) = raw.parse::<usize>() {
            return ask_ev
                .decisions
                .get(dec_idx)
                .map(|d| (ask_ev.id, dec_idx, d));
        }
        let mut matches = ask_ev.decisions.iter().enumerate().filter(|(_, d)| {
            let q = d.question.trim();
            q == raw
                || raw_decision_question_line(&d.question) == raw
                || decision_question_line(&d.question) == raw
        });
        let first = matches.next()?;
        if existing.get(first.0).is_some_and(Option::is_some) {
            for candidate in matches {
                if existing.get(candidate.0).is_some_and(Option::is_none) {
                    return Some((ask_ev.id, candidate.0, candidate.1));
                }
            }
        }
        return Some((ask_ev.id, first.0, first.1));
    }
    let idx = existing.iter().position(Option::is_none).unwrap_or(0);
    ask_ev.decisions.get(idx).map(|d| (ask_ev.id, idx, d))
}

fn resolve_reply_file_paths(files: Vec<String>) -> Result<Vec<String>, CliError> {
    if !files
        .iter()
        .any(|f| !f.trim().is_empty() && Path::new(f.trim()).is_relative())
    {
        return Ok(files);
    }
    let cwd = std::env::current_dir()
        .map_err(|err| CliError::fail(format!("failed to resolve current directory: {err}")))?;
    Ok(resolve_reply_file_paths_in(&cwd, files))
}

fn resolve_reply_file_paths_in(cwd: &Path, files: Vec<String>) -> Vec<String> {
    files
        .into_iter()
        .map(|raw| {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_relative() {
                cwd.join(trimmed).to_string_lossy().into_owned()
            } else {
                raw
            }
        })
        .collect()
}

fn wait_for_delegation(
    client: &mut dyn BotClient,
    delegation_id: &str,
    timeout_secs: u64,
) -> Result<BotDelegation, CliError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(CliError::fail(format!(
                "timed out waiting for delegation {delegation_id} after {timeout_secs}s"
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        let resp = client.call(BotRpcRequest::GetBotDelegation {
            delegation_id: delegation_id.to_owned(),
        })?;
        let BotRpcResponse::BotDelegation(delegation) = resp else {
            return Err(CliError::fail("unexpected reply for GetBotDelegation"));
        };
        if delegation.status.is_terminal() {
            return Ok(*delegation);
        }
    }
}

#[cfg(test)]
mod exec_reply_path_tests {
    use super::*;

    #[test]
    fn resolve_reply_file_paths_joins_relative_paths_onto_cwd_and_preserves_absolute() {
        let base = std::env::temp_dir().join("krill-cli-reply-cwd");
        let abs = base.join("already-abs.png").to_string_lossy().into_owned();
        let resolved = resolve_reply_file_paths_in(
            &base,
            vec![
                "out/report.pdf".to_owned(),
                "./chart.png".to_owned(),
                abs.clone(),
            ],
        );
        assert_eq!(
            resolved[0],
            base.join("out/report.pdf").to_string_lossy().as_ref()
        );
        assert_eq!(
            resolved[1],
            base.join("./chart.png").to_string_lossy().as_ref()
        );
        assert_eq!(resolved[2], abs);
    }

    struct StubClient {
        responses: std::collections::VecDeque<Result<BotRpcResponse, CliError>>,
        recorded: Vec<BotRpcRequest>,
    }

    impl BotClient for StubClient {
        fn call(&mut self, request: BotRpcRequest) -> Result<BotRpcResponse, CliError> {
            self.recorded.push(request);
            self.responses
                .pop_front()
                .unwrap_or_else(|| Err(CliError::fail("unexpected extra RPC")))
        }
    }

    #[test]
    fn resolve_bot_stops_on_bot_not_found_for_canonical_id_and_caches_list_for_groups() {
        let mut client = StubClient {
            responses: std::collections::VecDeque::from([Err(CliError::fail("bot not found"))]),
            recorded: Vec::new(),
        };
        let err = resolve_bot(&mut client, "bot-999").unwrap_err();
        assert!(err.message.contains("not found"));
        assert_eq!(
            client.recorded.len(),
            1,
            "canonical deleted bot ID must not retry GetBot or fall back to ListBots"
        );
        assert!(matches!(client.recorded[0], BotRpcRequest::GetBot { .. }));

        let bot_a = BotConfig::new(
            BotId::new("bot-1").unwrap(),
            "Alpha",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let bot_b = BotConfig::new(
            BotId::new("bot-2").unwrap(),
            "Beta",
            "codex",
            1_700_000_000_001,
        )
        .unwrap();
        let mut multi = StubClient {
            responses: std::collections::VecDeque::from([
                Err(CliError::fail("bot not found")),
                Ok(BotRpcResponse::Bots(vec![bot_a, bot_b])),
            ]),
            recorded: Vec::new(),
        };
        let ids = resolve_bot_ids(&mut multi, &["alpha".to_owned(), "beta".to_owned()]).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].as_str(), "bot-1");
        assert_eq!(ids[1].as_str(), "bot-2");
        assert_eq!(
            multi.recorded.len(),
            2,
            "after first ListBots fallback, remaining slugs must not issue extra GetBot calls"
        );
    }
}
