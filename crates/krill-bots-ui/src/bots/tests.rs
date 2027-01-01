// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px};
use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::bots::{
    BOT_MCP_APPS, BUILTIN_BOT_TEMPLATES, BotAccessRequest, BotAccessRequestStatus, BotConfig,
    BotConnectorStatus, BotConnectorTestResult, BotGroupChat, BotGroupMessage, BotGroupThread,
    BotGroupView, BotId, BotItem, BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind,
    BotItemLink, BotItemStatus, BotMcpAuthKind, BotMcpOAuthState, BotMemoryHistoryEntry,
    BotMemoryTidyStatus, BotMemoryTopicInfo, BotRpcRequest, BotRpcResponse, BotSessionSummary,
    BotSuggestion, BotTemplateCategory, BotToolRelayStatus, BotToolServerStatus,
    COMPOSIO_CURATED_APPS, ComposioConnectionInfo, ConnectorHealthState, DefaultTrackerBots,
    ExternalBotCandidate, ExternalBotSourceApp, ExternalSource, forget_memory_fact,
    generate_slack_socket_mode_manifest,
};

use super::items::ItemFilter;
use super::rpc::{
    BOT_RUNTIMES, BotRpcCall, format_csv_i64s, format_csv_strings, parse_csv_i64s,
    parse_csv_strings, runtime_models, sidebar_snapshot,
};
use super::templates::filter_templates;
use super::{BadgeChanged, Close, DetailTab, OpenSession, Screen, View};

#[derive(Default)]
struct MockState {
    bots: Vec<BotConfig>,
    items: Vec<BotItem>,
    soul: String,
    memory: String,
    memory_history: Vec<BotMemoryHistoryEntry>,
    tidy_status: BotMemoryTidyStatus,
    topics: BTreeMap<String, String>,
    sessions: Vec<BotSessionSummary>,
    groups: Vec<BotGroupChat>,
    group_threads: Vec<BotGroupThread>,
    group_messages: Vec<BotGroupMessage>,
    statuses: Vec<BotConnectorStatus>,
    access_requests: Vec<BotAccessRequest>,
    relay: BotToolRelayStatus,
    secrets: Vec<(String, String)>,
    requests: Vec<BotRpcRequest>,
    candidates: Vec<ExternalBotCandidate>,
    imported_sources: Vec<(String, BotId)>,
    suggestions: Vec<BotSuggestion>,
    oauth_states: BTreeMap<(BotId, String), BotMcpOAuthState>,
    composio_connections: Vec<ComposioConnectionInfo>,
    default_trackers: DefaultTrackerBots,
    extras: krill_proto::bots::BotSettingsExtras,
    fail_get_soul: Option<String>,
    fail_get_memory: Option<String>,
    fail_create_item: Option<String>,
    fail_list_items: Option<String>,
    fail_reload_connectors: Option<String>,
    fail_set_connector_config: Option<String>,
    /// `ListAgentModels` replies by agent; a missing agent answers like a daemon that predates it.
    agent_models: BTreeMap<String, krill_proto::bots::BotAgentModels>,
    upcoming: Option<krill_proto::bots::BotUpcoming>,
    /// Optional override for `FollowUpBotItem` responses in regression tests.
    followup_override: Option<Result<krill_proto::bots::BotItemFollowUpResult, String>>,
}

fn sample_bot(id: &str, name: &str) -> BotConfig {
    let mut cfg =
        BotConfig::new(BotId::new(id).unwrap(), name, "claude", 1_700_000_000_000).unwrap();
    cfg.description = "Reviews pull requests automatically".to_owned();
    cfg.emoji = Some("🤖".to_owned());
    cfg.connectors.slack.enabled = true;
    cfg
}

fn sample_item(bot_id: &str, uid: &str, number: u64, status: BotItemStatus) -> BotItem {
    BotItem {
        uid: uid.to_owned(),
        number,
        owner_bot_id: BotId::new(bot_id).unwrap(),
        title: format!("Task #{number}"),
        description: Some("Detailed context for task".to_owned()),
        done_means: Some("Tests pass and PR merged".to_owned()),
        status,
        close_note: None,
        links: vec![BotItemLink::Pr(
            "https://github.com/acme/repo/pull/42".to_owned(),
        )],
        events: vec![BotItemEvent {
            id: 1,
            item_uid: uid.to_owned(),
            kind: BotItemEventKind::Commented,
            actor: krill_proto::bots::BotItemActor::Owner { device: None },
            text: "Initial comment".to_owned(),
            decisions: Vec::new(),
            created_at_ms: 1_700_000_000_000,
        }],
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_000_000,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    }
}

fn mock_create_bot_v2(st: &mut MockState, v2: &krill_proto::bots::CreateBotV2Params) -> BotConfig {
    let base = &v2.base;
    let id_str = v2.slug.as_ref().map_or_else(
        || format!("bot-{}", st.bots.len() + 1),
        |s| s.as_str().to_owned(),
    );
    let mut cfg = BotConfig::new(
        BotId::new(&id_str).unwrap(),
        &base.name,
        &base.agent_id,
        1_700_000_000_000,
    )
    .unwrap();
    if let Some(slug) = &v2.slug {
        cfg.slug = slug.clone();
    }
    cfg.description.clone_from(&base.description);
    cfg.emoji.clone_from(&base.emoji);
    cfg.avatar.clone_from(&base.avatar);
    cfg.avatar_color.clone_from(&v2.avatar_color);
    cfg.model.clone_from(&base.model);
    cfg.effort.clone_from(&base.effort);
    if let Some(perm) = base.permission_mode {
        cfg.permission_mode = perm;
    }
    cfg.workspace.clone_from(&base.workspace);
    cfg.template_id.clone_from(&base.template_id);
    cfg.skills.clone_from(&v2.skills);
    if let Some(s) = &base.initial_soul {
        st.soul.clone_from(s);
    }
    st.bots.push(cfg.clone());
    cfg
}

fn make_mock_rpc(state: Arc<Mutex<MockState>>) -> BotRpcCall {
    Arc::new(move |req: &BotRpcRequest| {
        let mut st = state.lock().unwrap();
        st.requests.push(req.clone());
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        match inner {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(st.bots.clone())),
            BotRpcRequest::CreateBot(params) => {
                let id = format!("bot-{}", st.bots.len() + 1);
                let mut cfg = BotConfig::new(
                    BotId::new(&id).unwrap(),
                    &params.name,
                    &params.agent_id,
                    1_700_000_000_000,
                )
                .unwrap();
                cfg.description.clone_from(&params.description);
                cfg.emoji.clone_from(&params.emoji);
                cfg.model.clone_from(&params.model);
                cfg.workspace.clone_from(&params.workspace);
                cfg.template_id.clone_from(&params.template_id);
                if let Some(s) = &params.initial_soul {
                    st.soul.clone_from(s);
                }
                st.bots.push(cfg.clone());
                Ok(BotRpcResponse::Bot(Box::new(cfg)))
            }
            BotRpcRequest::CreateBotV2(v2) => {
                let cfg = mock_create_bot_v2(&mut st, v2);
                Ok(BotRpcResponse::Bot(Box::new(cfg)))
            }
            BotRpcRequest::UpdateBot(params) => {
                let bot = st
                    .bots
                    .iter_mut()
                    .find(|b| b.id == params.bot_id)
                    .ok_or_else(|| "bot not found".to_owned())?;
                if let Some(name) = &params.name {
                    bot.name.clone_from(name);
                }
                if let Some(desc) = &params.description {
                    bot.description.clone_from(desc);
                }
                params.emoji.clone().apply(&mut bot.emoji);
                params.avatar.clone().apply(&mut bot.avatar);
                if let Some(agent_id) = &params.agent_id {
                    bot.agent_id.clone_from(agent_id);
                }
                params.model.clone().apply(&mut bot.model);
                params.effort.clone().apply(&mut bot.effort);
                if let Some(perm) = params.permission_mode {
                    bot.permission_mode = perm;
                }
                params.workspace.clone().apply(&mut bot.workspace);
                if let Some(p) = params.paused {
                    bot.paused = p;
                }
                if let Some(n) = params.notifications {
                    bot.notifications = n;
                }
                if let Some(schedules) = &params.schedules {
                    bot.schedules.clone_from(schedules);
                }
                if let Some(look_around) = &params.look_around {
                    bot.look_around = look_around.clone();
                }
                if let Some(memory_tidy) = params.memory_tidy {
                    bot.memory_tidy = memory_tidy;
                }
                if let Some(tools) = &params.mcp_tools {
                    bot.mcp_tools.clone_from(tools);
                }
                Ok(BotRpcResponse::Bot(Box::new(bot.clone())))
            }
            BotRpcRequest::UpdateBotExtras(params) => {
                let bot = st
                    .bots
                    .iter_mut()
                    .find(|b| b.id == params.bot_id)
                    .ok_or_else(|| "bot not found".to_owned())?;
                params.avatar_color.clone().apply(&mut bot.avatar_color);
                if let Some(skills) = &params.skills {
                    bot.skills.clone_from(skills);
                }
                Ok(BotRpcResponse::Bot(Box::new(bot.clone())))
            }
            BotRpcRequest::DeleteBot { bot_id, .. } => {
                st.bots.retain(|b| &b.id != bot_id);
                Ok(BotRpcResponse::Deleted {
                    bot_id: bot_id.clone(),
                })
            }
            BotRpcRequest::UploadBotAvatar { bot_id, png_bytes } => {
                if let Some(b) = st.bots.iter_mut().find(|b| &b.id == bot_id) {
                    b.avatar = Some("avatar.png".to_owned());
                }
                Ok(BotRpcResponse::BotAvatar(
                    krill_proto::bots::BotAvatarData {
                        bot_id: bot_id.clone(),
                        mime: "image/png".to_owned(),
                        png_bytes: png_bytes.clone(),
                    },
                ))
            }
            BotRpcRequest::StartBotSession { bot_id, .. } => {
                let sid = SessionId(77 + st.sessions.len() as u64);
                st.sessions.push(BotSessionSummary {
                    session_id: sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 4242,
                    live: true,
                    working: false,
                    label: "Bot Chat".to_owned(),
                    created_at_ms: 1_700_000_000_000,
                    kind: krill_proto::bots::BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: krill_proto::bots::BotEngineMode::Pty,
                    lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                });
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: sid,
                    pid: 4242,
                })
            }
            BotRpcRequest::ListBotSessions { bot_id } => {
                let filtered = st
                    .sessions
                    .iter()
                    .filter(|s| bot_id.as_ref().is_none_or(|b| &s.bot_id == b))
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::BotSessions(filtered))
            }
            BotRpcRequest::StopBotSession { session_id, .. } => {
                if let Some(s) = st.sessions.iter_mut().find(|s| s.session_id == *session_id) {
                    s.live = false;
                }
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::GetSoul { .. } => {
                if let Some(err) = st.fail_get_soul.clone() {
                    return Err(err);
                }
                Ok(BotRpcResponse::Text(st.soul.clone()))
            }
            BotRpcRequest::SetSoul { content, .. } => {
                st.soul.clone_from(content);
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::GetMemory { .. } => {
                if let Some(err) = st.fail_get_memory.clone() {
                    return Err(err);
                }
                Ok(BotRpcResponse::Text(st.memory.clone()))
            }
            BotRpcRequest::UpdateMemory { content, .. } => {
                st.memory.clone_from(content);
                Ok(BotRpcResponse::MemoryUpdated {
                    content: st.memory.clone(),
                    restored_facts: Vec::new(),
                    removed_count: 0,
                })
            }
            BotRpcRequest::ForgetMemoryFact { fact, .. } => {
                let (next, removed) = forget_memory_fact(&st.memory, fact);
                st.memory = next.clone();
                Ok(BotRpcResponse::MemoryUpdated {
                    content: next,
                    restored_facts: Vec::new(),
                    removed_count: removed,
                })
            }
            BotRpcRequest::EditMemoryFact {
                bot_id,
                old_fact,
                new_fact,
            } => {
                let before = st.memory.clone();
                st.memory = st.memory.replace(old_fact, new_fact);
                let after = st.memory.clone();
                let idx = st.memory_history.len() + 1;
                st.memory_history.push(BotMemoryHistoryEntry {
                    entry_id: format!("hist-{idx}"),
                    bot_id: bot_id.clone(),
                    timestamp_ms: 1_700_000_000_000,
                    actor: "owner".to_owned(),
                    action: "edit".to_owned(),
                    added: vec![new_fact.clone()],
                    removed: vec![old_fact.clone()],
                    before_content: before,
                    after_content: after.clone(),
                    undoable: true,
                    undone: false,
                });
                Ok(BotRpcResponse::MemoryUpdated {
                    content: after,
                    restored_facts: Vec::new(),
                    removed_count: 0,
                })
            }
            BotRpcRequest::GetMemoryHistory { .. } => {
                Ok(BotRpcResponse::MemoryHistory(st.memory_history.clone()))
            }
            BotRpcRequest::UndoMemoryChange { entry_id, .. } => {
                let restored = st
                    .memory_history
                    .iter_mut()
                    .find(|e| e.entry_id == *entry_id)
                    .map(|entry| {
                        entry.undone = true;
                        entry.before_content.clone()
                    });
                if let Some(before) = restored {
                    st.memory = before;
                }
                Ok(BotRpcResponse::MemoryUpdated {
                    content: st.memory.clone(),
                    restored_facts: Vec::new(),
                    removed_count: 0,
                })
            }
            BotRpcRequest::RunMemoryTidy { bot_id } => {
                st.tidy_status.last_tidy_id = Some("tidy-1".to_owned());
                st.tidy_status.undoable = true;
                Ok(BotRpcResponse::MemoryTidyResult {
                    bot_id: bot_id.clone(),
                    summary: "Compacted 1 duplicate fact".to_owned(),
                    changes: 1,
                })
            }
            BotRpcRequest::GetMemoryTidyStatus { .. } => {
                Ok(BotRpcResponse::MemoryTidyStatus(st.tidy_status.clone()))
            }
            BotRpcRequest::UndoMemoryTidy { .. } => Ok(BotRpcResponse::MemoryUpdated {
                content: st.memory.clone(),
                restored_facts: Vec::new(),
                removed_count: 0,
            }),
            BotRpcRequest::ListMemoryTopics { .. } => {
                let list = st
                    .topics
                    .iter()
                    .map(|(topic, body)| BotMemoryTopicInfo {
                        topic: topic.clone(),
                        bytes: body.len() as u64,
                        updated_at_ms: 1_700_000_000_000,
                    })
                    .collect();
                Ok(BotRpcResponse::MemoryTopics(list))
            }
            BotRpcRequest::GetMemoryTopic { topic, .. } => Ok(BotRpcResponse::Text(
                st.topics.get(topic).cloned().unwrap_or_default(),
            )),
            BotRpcRequest::SetMemoryTopic { topic, content, .. } => {
                st.topics.insert(topic.clone(), content.clone());
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::RunLookAround { bot_id } => Ok(BotRpcResponse::LookAroundResult {
                bot_id: bot_id.clone(),
                suggestions: st.suggestions.clone(),
            }),
            BotRpcRequest::ListSuggestions {
                bot_id,
                include_dismissed,
            } => {
                let filtered = st
                    .suggestions
                    .iter()
                    .filter(|s| bot_id.as_ref().is_none_or(|b| &s.bot_id == b))
                    .filter(|s| *include_dismissed || !s.dismissed)
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::Suggestions(filtered))
            }
            BotRpcRequest::DismissSuggestion { suggestion_id, .. } => {
                if let Some(s) = st.suggestions.iter_mut().find(|s| s.id == *suggestion_id) {
                    s.dismissed = true;
                }
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::StartSuggestion {
                bot_id,
                suggestion_id,
            } => {
                st.suggestions.retain(|s| s.id != *suggestion_id);
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: SessionId(91),
                    pid: 4243,
                })
            }
            BotRpcRequest::ListItems {
                bot_id,
                include_closed,
            } => {
                if let Some(err) = st.fail_list_items.clone() {
                    return Err(err);
                }
                let filtered = st
                    .items
                    .iter()
                    .filter(|i| bot_id.as_ref().is_none_or(|b| &i.owner_bot_id == b))
                    .filter(|i| *include_closed || i.status.is_open())
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::Items(filtered))
            }
            BotRpcRequest::CreateItem(params) => {
                if let Some(err) = st.fail_create_item.clone() {
                    return Err(err);
                }
                let num = (st.items.len() as u64) + 1;
                let item = BotItem {
                    uid: format!("item-{num}"),
                    number: num,
                    owner_bot_id: params.bot_id.clone(),
                    title: params.title.clone(),
                    description: params.description.clone(),
                    done_means: params.done_means.clone(),
                    status: params.status.unwrap_or(BotItemStatus::Planned),
                    close_note: None,
                    links: params.links.clone(),
                    events: Vec::new(),
                    snoozed_until_ms: None,
                    version: 1,
                    last_activity_at_ms: 1_700_000_000_000,
                    created_at_ms: 1_700_000_000_000,
                    updated_at_ms: 1_700_000_000_000,
                    closed_at_ms: None,
                    waiting_reason: params.waiting_reason.clone(),
                    waiting_since_ms: params.waiting_reason.as_ref().map(|_| 1_700_000_000_000),
                };
                st.items.push(item.clone());
                Ok(BotRpcResponse::Item(Box::new(item)))
            }
            BotRpcRequest::UpdateItem(params) => {
                let item = st
                    .items
                    .iter_mut()
                    .find(|i| i.uid == params.item_id)
                    .ok_or_else(|| "item not found".to_owned())?;
                if let Some(title) = &params.title {
                    item.title.clone_from(title);
                }
                if let Some(desc) = &params.description {
                    item.description = Some(desc.clone());
                }
                if let Some(done) = &params.done_means {
                    item.done_means = Some(done.clone());
                }
                if let Some(status) = params.status {
                    item.status = status;
                }
                if let Some(note) = &params.close_note {
                    item.close_note = Some(note.clone());
                }
                params
                    .snoozed_until_ms
                    .clone()
                    .apply(&mut item.snoozed_until_ms);
                Ok(BotRpcResponse::Item(Box::new(item.clone())))
            }
            BotRpcRequest::AnswerBotItem {
                item_id,
                answer_text,
                option_index,
                ..
            } => {
                let item = st
                    .items
                    .iter_mut()
                    .find(|i| i.uid == *item_id)
                    .ok_or_else(|| "item not found".to_owned())?;
                let txt = answer_text
                    .clone()
                    .unwrap_or_else(|| format!("Selected option {}", option_index.unwrap_or(0)));
                item.events.push(BotItemEvent {
                    id: (item.events.len() as u64) + 1,
                    item_uid: item.uid.clone(),
                    kind: BotItemEventKind::Commented,
                    actor: BotItemActor::Owner { device: None },
                    text: txt,
                    decisions: Vec::new(),
                    created_at_ms: 1_700_000_000_000,
                });
                if item.status == BotItemStatus::NeedsYou {
                    item.status = BotItemStatus::Working;
                }
                Ok(BotRpcResponse::Item(Box::new(item.clone())))
            }
            BotRpcRequest::AddItemComment { item_id, text, .. } => {
                let item = st
                    .items
                    .iter_mut()
                    .find(|i| i.uid == *item_id)
                    .ok_or_else(|| "item not found".to_owned())?;
                item.events.push(BotItemEvent {
                    id: (item.events.len() as u64) + 1,
                    item_uid: item.uid.clone(),
                    kind: BotItemEventKind::Commented,
                    actor: BotItemActor::Owner { device: None },
                    text: text.clone(),
                    decisions: Vec::new(),
                    created_at_ms: 1_700_000_000_000,
                });
                Ok(BotRpcResponse::Item(Box::new(item.clone())))
            }
            BotRpcRequest::FollowUpBotItem { item_id, text, .. } => {
                if let Some(res) = st.followup_override.clone() {
                    return res.map(|r| BotRpcResponse::BotItemFollowUp(Box::new(r)));
                }
                let item = st
                    .items
                    .iter_mut()
                    .find(|i| i.uid == *item_id)
                    .ok_or_else(|| "item not found".to_owned())?;
                item.events.push(BotItemEvent {
                    id: (item.events.len() as u64) + 1,
                    item_uid: item.uid.clone(),
                    kind: BotItemEventKind::Commented,
                    actor: BotItemActor::Owner { device: None },
                    text: text.clone(),
                    decisions: Vec::new(),
                    created_at_ms: 1_700_000_000_000,
                });
                Ok(BotRpcResponse::BotItemFollowUp(Box::new(
                    krill_proto::bots::BotItemFollowUpResult {
                        item: item.clone(),
                        delivery: krill_proto::bots::BotItemFollowUpDelivery::Delivered,
                        routed_to: "bot_home".to_owned(),
                        dispatch_id: None,
                        reason: None,
                    },
                )))
            }
            BotRpcRequest::AddItemLink { item_id, link } => {
                let item = st
                    .items
                    .iter_mut()
                    .find(|i| i.uid == *item_id)
                    .ok_or_else(|| "item not found".to_owned())?;
                item.links.push(link.clone());
                Ok(BotRpcResponse::Item(Box::new(item.clone())))
            }
            BotRpcRequest::ListGroups => Ok(BotRpcResponse::Groups(st.groups.clone())),
            BotRpcRequest::CreateGroup {
                name,
                bot_ids,
                description,
            } => {
                let id = format!("grp-{}", st.groups.len() + 1);
                let g = BotGroupChat {
                    id: id.clone(),
                    name: name.clone(),
                    bot_ids: bot_ids.clone(),
                    description: description.clone(),
                    created_at_ms: 1_700_000_000_000,
                    updated_at_ms: 1_700_000_000_000,
                };
                st.groups.push(g.clone());
                st.group_threads.push(BotGroupThread {
                    thread_id: format!("thr-{id}-1"),
                    group_id: id,
                    title: "Main".to_owned(),
                    created_at_ms: 1_700_000_000_000,
                    updated_at_ms: 1_700_000_000_000,
                });
                Ok(BotRpcResponse::Group(g))
            }
            BotRpcRequest::UpdateGroup {
                group_id,
                name,
                description,
                bot_ids,
            } => {
                let g = st
                    .groups
                    .iter_mut()
                    .find(|g| g.id == *group_id)
                    .ok_or_else(|| "group not found".to_owned())?;
                if let Some(n) = name {
                    g.name.clone_from(n);
                }
                if let Some(d) = description {
                    g.description.clone_from(d);
                }
                if let Some(ids) = bot_ids {
                    g.bot_ids.clone_from(ids);
                }
                Ok(BotRpcResponse::Group(g.clone()))
            }
            BotRpcRequest::DeleteGroup { group_id } => {
                st.groups.retain(|g| g.id != *group_id);
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::ReorderGroups { group_ids } => {
                let mut reordered = Vec::new();
                for id in group_ids {
                    if let Some(g) = st.groups.iter().find(|g| &g.id == id) {
                        reordered.push(g.clone());
                    }
                }
                st.groups = reordered;
                Ok(BotRpcResponse::Groups(st.groups.clone()))
            }
            BotRpcRequest::NewGroupThread { group_id, title } => {
                let tid = format!("thr-{}-{}", group_id, st.group_threads.len() + 1);
                let g = st
                    .groups
                    .iter()
                    .find(|g| g.id == *group_id)
                    .cloned()
                    .ok_or_else(|| "group not found".to_owned())?;
                st.group_threads.push(BotGroupThread {
                    thread_id: tid.clone(),
                    group_id: group_id.clone(),
                    title: title.clone().unwrap_or_else(|| "Thread".to_owned()),
                    created_at_ms: 1_700_000_000_000,
                    updated_at_ms: 1_700_000_000_000,
                });
                let threads = st
                    .group_threads
                    .iter()
                    .filter(|t| t.group_id == *group_id)
                    .cloned()
                    .collect();
                let messages = st
                    .group_messages
                    .iter()
                    .filter(|m| m.group_id == *group_id && m.thread_id == tid)
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::GroupView(BotGroupView {
                    group: g,
                    threads,
                    messages,
                    active_run: false,
                }))
            }
            BotRpcRequest::ReadGroup {
                group_id,
                thread_id,
                ..
            } => {
                let g = st
                    .groups
                    .iter()
                    .find(|g| g.id == *group_id)
                    .cloned()
                    .ok_or_else(|| "group not found".to_owned())?;
                let threads: Vec<_> = st
                    .group_threads
                    .iter()
                    .filter(|t| t.group_id == *group_id)
                    .cloned()
                    .collect();
                let active_tid = thread_id
                    .as_deref()
                    .or_else(|| threads.first().map(|t| t.thread_id.as_str()));
                let messages = st
                    .group_messages
                    .iter()
                    .filter(|m| {
                        m.group_id == *group_id && active_tid.is_none_or(|t| m.thread_id == t)
                    })
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::GroupView(BotGroupView {
                    group: g,
                    threads,
                    messages,
                    active_run: false,
                }))
            }
            BotRpcRequest::SendGroupMessage {
                group_id,
                thread_id,
                sender,
                text,
                ..
            } => {
                let tid = thread_id.clone().unwrap_or_else(|| {
                    st.group_threads
                        .iter()
                        .find(|t| t.group_id == *group_id)
                        .map_or_else(|| "thr-1".to_owned(), |t| t.thread_id.clone())
                });
                let msg = BotGroupMessage {
                    message_id: format!("msg-{}", st.group_messages.len() + 1),
                    group_id: group_id.clone(),
                    thread_id: tid,
                    sender_id: sender.clone(),
                    sender_name: sender.clone(),
                    body: text.clone(),
                    mentions: Vec::new(),
                    created_at_ms: 1_700_000_000_000,
                    in_progress: false,
                };
                st.group_messages.push(msg.clone());
                Ok(BotRpcResponse::GroupMessagePosted {
                    message: msg,
                    dispatched_bots: Vec::new(),
                })
            }
            BotRpcRequest::SetConnectorConfig { bot_id, connectors } => {
                if let Some(err) = st.fail_set_connector_config.clone() {
                    return Err(err);
                }
                let bot = st
                    .bots
                    .iter_mut()
                    .find(|b| &b.id == bot_id)
                    .ok_or_else(|| "bot not found".to_owned())?;
                bot.connectors = (**connectors).clone();
                Ok(BotRpcResponse::Bot(Box::new(bot.clone())))
            }
            BotRpcRequest::SetSecret { secret_ref, value } => {
                st.secrets.push((secret_ref.clone(), value.clone()));
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::DeleteSecret { secret_ref } => {
                st.secrets.retain(|(k, _)| k != secret_ref);
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::ReloadConnectors { .. } => {
                if let Some(err) = st.fail_reload_connectors.clone() {
                    return Err(err);
                }
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::TestConnector { source, .. } => {
                Ok(BotRpcResponse::ConnectorTest(BotConnectorTestResult {
                    source: *source,
                    ok: true,
                    account_label: Some("@bot".to_owned()),
                    detail: "connected".to_owned(),
                }))
            }
            BotRpcRequest::RedeemPairingCode { code } => {
                if let Some(req) = st.access_requests.first_mut() {
                    req.status = BotAccessRequestStatus::Approved;
                }
                let _ = code;
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::StartMcpOAuth { bot_id, tool_id }
            | BotRpcRequest::McpOAuthStatus { bot_id, tool_id } => {
                let st_val = BotMcpOAuthState {
                    bot_id: bot_id.clone(),
                    tool_id: tool_id.clone(),
                    status: "connected".to_owned(),
                    auth_url: None,
                    error: None,
                    updated_at_ms: 1_700_000_000_000,
                };
                st.oauth_states
                    .insert((bot_id.clone(), tool_id.clone()), st_val.clone());
                Ok(BotRpcResponse::McpOAuth(st_val))
            }
            BotRpcRequest::CancelMcpOAuth { bot_id, tool_id } => {
                let st_val = BotMcpOAuthState {
                    bot_id: bot_id.clone(),
                    tool_id: tool_id.clone(),
                    status: "canceled".to_owned(),
                    auth_url: None,
                    error: None,
                    updated_at_ms: 1_700_000_000_000,
                };
                st.oauth_states
                    .insert((bot_id.clone(), tool_id.clone()), st_val.clone());
                Ok(BotRpcResponse::McpOAuth(st_val))
            }
            BotRpcRequest::ListComposioConnections { .. } => Ok(
                BotRpcResponse::ComposioConnections(st.composio_connections.clone()),
            ),
            BotRpcRequest::SetDefaultTrackerBot { source, bot_id } => {
                match source {
                    ExternalSource::GitHub => st.default_trackers.github.clone_from(bot_id),
                    ExternalSource::Linear => st.default_trackers.linear.clone_from(bot_id),
                    _ => {}
                }
                Ok(BotRpcResponse::DefaultTrackerBots(
                    st.default_trackers.clone(),
                ))
            }
            BotRpcRequest::GetDefaultTrackerBots => Ok(BotRpcResponse::DefaultTrackerBots(
                st.default_trackers.clone(),
            )),
            BotRpcRequest::GetBotSettingsExtras { .. } => {
                Ok(BotRpcResponse::BotSettingsExtras(st.extras))
            }
            BotRpcRequest::UpdateBotSettingsExtras {
                items_stale,
                look_around_every,
                tidy_every,
                ..
            } => {
                if let Some(v) = items_stale {
                    st.extras.items_stale = *v;
                }
                if let Some(v) = look_around_every {
                    st.extras.look_around_every = *v;
                }
                if let Some(v) = tidy_every {
                    st.extras.tidy_every = *v;
                }
                Ok(BotRpcResponse::BotSettingsExtras(st.extras))
            }
            BotRpcRequest::ConnectorStatus { bot_id } => {
                let filtered = st
                    .statuses
                    .iter()
                    .filter(|s| bot_id.as_ref().is_none_or(|b| &s.bot_id == b))
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::ConnectorStatuses(filtered))
            }
            BotRpcRequest::TriggerSyncNow { bot_id, source } => Ok(BotRpcResponse::SyncTriggered {
                bot_id: bot_id.clone(),
                sources_synced: source.iter().copied().collect(),
            }),
            BotRpcRequest::ListAccessRequests { bot_id } => {
                let filtered = st
                    .access_requests
                    .iter()
                    .filter(|r| bot_id.as_ref().is_none_or(|b| &r.bot_id == b))
                    .cloned()
                    .collect();
                Ok(BotRpcResponse::AccessRequests(filtered))
            }
            BotRpcRequest::DecideAccessRequest { token, approve } => {
                let req = st
                    .access_requests
                    .iter_mut()
                    .find(|r| r.token == *token)
                    .ok_or_else(|| "request not found".to_owned())?;
                req.status = if *approve {
                    BotAccessRequestStatus::Approved
                } else {
                    BotAccessRequestStatus::Declined
                };
                Ok(BotRpcResponse::AccessRequestDecided(req.clone()))
            }
            BotRpcRequest::StartGoogleOAuth { .. } => Ok(BotRpcResponse::GoogleOAuthStarted {
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth?state=test".to_owned(),
                state: "test".to_owned(),
            }),
            BotRpcRequest::ToolRelayStatus => Ok(BotRpcResponse::ToolRelayStatus(st.relay.clone())),
            BotRpcRequest::ImportExternalBots { dry_run, .. } => {
                let cands = st.candidates.clone();
                let imported = if *dry_run {
                    Vec::new()
                } else {
                    let b = sample_bot("imported-orca", "Imported Orca Bot");
                    st.bots.push(b.clone());
                    vec![b]
                };
                Ok(BotRpcResponse::ImportedExternalBots {
                    candidates: cands,
                    imported,
                })
            }
            BotRpcRequest::ListImportedSources => {
                Ok(BotRpcResponse::ImportedSources(st.imported_sources.clone()))
            }
            BotRpcRequest::ImportExternalBotCopy { path, params, .. } => {
                let cfg = mock_create_bot_v2(&mut st, params);
                if !st.imported_sources.iter().any(|(p, _)| p == path) {
                    st.imported_sources.push((path.clone(), cfg.id.clone()));
                }
                Ok(BotRpcResponse::Bot(Box::new(cfg)))
            }
            BotRpcRequest::ListAgentModels { agent_id } => Ok(st
                .agent_models
                .get(agent_id)
                .map_or(BotRpcResponse::Ok, |m| {
                    BotRpcResponse::AgentModels(m.clone())
                })),
            BotRpcRequest::GetBotUpcoming { .. } => Ok(st
                .upcoming
                .clone()
                .map_or(BotRpcResponse::Ok, BotRpcResponse::Upcoming)),
            _ => Ok(BotRpcResponse::Ok),
        }
    })
}

fn open_view(
    cx: &mut TestAppContext,
    state: Arc<Mutex<MockState>>,
) -> (Entity<View>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.simulate_resize(gpui::size(px(1040.), px(720.)));
    vcx.run_until_parked();
    (view, vcx)
}

#[test]
fn catalog_helpers_cover_24_templates_6_categories_8_runtimes_and_csv() {
    assert_eq!(BUILTIN_BOT_TEMPLATES.len(), 24);
    assert_eq!(filter_templates(None, "").len(), 24);
    let mut sum = 0usize;
    for &cat in BotTemplateCategory::ALL {
        let count = filter_templates(Some(cat), "").len();
        assert!(count >= 2, "category {cat:?} should have templates");
        sum += count;
    }
    assert_eq!(sum, 24);
    assert_eq!(BOT_RUNTIMES.len(), 8);
    assert_eq!(BOT_MCP_APPS.len(), 13);
    assert_eq!(COMPOSIO_CURATED_APPS.len(), 24);

    assert_eq!(
        parse_csv_strings(" acme/a, acme/b\nacme/a , "),
        vec!["acme/a", "acme/b"]
    );
    assert_eq!(format_csv_strings(&["a".into(), "b".into()]), "a, b");
    assert_eq!(
        parse_csv_i64s("123, -100456, bad, 123"),
        vec![123, -100_456]
    );
    assert_eq!(format_csv_i64s(&[123, -100_456]), "123, -100456");
}

#[gpui::test]
fn items_inbox_filters_status_snooze_comments_and_open_chat(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    mock.items
        .push(sample_item("bot-1", "item-1", 1, BotItemStatus::NeedsYou));
    mock.items
        .push(sample_item("bot-1", "item-2", 2, BotItemStatus::Working));
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());

    let opened_session = Arc::new(Mutex::new(None));
    let opened_capture = opened_session.clone();
    let badge_seen = Arc::new(Mutex::new(0usize));
    let badge_capture = badge_seen.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &OpenSession, _| {
            *opened_capture.lock().unwrap() = Some(ev.session_id);
        })
        .detach();
        cx.subscribe(&view, move |_, ev: &BadgeChanged, _| {
            *badge_capture.lock().unwrap() = ev.attention_count;
        })
        .detach();
    });

    assert!(vcx.debug_bounds("bots-item-card-item-1").is_some());
    assert!(vcx.debug_bounds("bots-item-card-item-2").is_some());

    // Filter NeedsYou -> only item-1 shown
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_item_filter(ItemFilter::NeedsYou, cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-item-card-item-1").is_some());
    assert!(vcx.debug_bounds("bots-item-card-item-2").is_none());

    // Mark item-1 Done -> badge drops to 0; add comment; create item; open chat
    let bot_id = BotId::new("bot-1").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.update_item_status(bot_id.clone(), "item-1".into(), BotItemStatus::Done, cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(*badge_seen.lock().unwrap(), 0);

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_item_filter(ItemFilter::All, cx);
            v.snooze_item(bot_id.clone(), "item-2".into(), Some(9_999_999_999_999), cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        state.lock().unwrap().items[1].snoozed_until_ms,
        Some(9_999_999_999_999)
    );

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.submit_item_comment("item-2".into(), "Looks great", None, cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        state.lock().unwrap().items[1]
            .events
            .iter()
            .any(|e| e.text == "Looks great")
    );

    let chat_btn = vcx.debug_bounds("bots-open-chat").unwrap();
    vcx.simulate_click(chat_btn.center(), Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(*opened_session.lock().unwrap(), Some(SessionId(77)));
}

#[gpui::test]
fn soul_memory_guard_blocks_silent_deletion_and_allows_forget_tidy_look_around(
    cx: &mut TestAppContext,
) {
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Memory Bot"));
    mock.soul = "# Memory Bot\n\nReviews carefully.\n".to_owned();
    mock.memory =
        "# Memory\n\n- 2026-11-20 Always check tests\n- 2026-11-19 Prefer small PRs\n".to_owned();
    mock.suggestions.push(BotSuggestion {
        id: "sug-1".to_owned(),
        bot_id: BotId::new("bot-1").unwrap(),
        title: "Review flaky test".to_owned(),
        why: "Failed twice on CI".to_owned(),
        ask: "Want me to investigate?".to_owned(),
        link: Some("https://github.com/acme/repo/issues/9".to_owned()),
        source: Some(ExternalSource::GitHub),
        dismissed: false,
        created_at_ms: 1_700_000_000_000,
    });
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());
    let bot_id = BotId::new("bot-1").unwrap();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::SoulMemory, cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-tab-soul-memory-body").is_some());

    // Attempt to save MEMORY.md with a line silently deleted -> blocked by MemoryDeletionViolation!
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.save_memory(
                bot_id.clone(),
                "# Memory\n\n- 2026-11-20 Always check tests\n".to_owned(),
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bots-memory-deletion-violation").is_some(),
        "silent deletion must display MemoryDeletionViolation banner"
    );

    // Explicit Forget removes the fact cleanly via ForgetMemoryFact
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.forget_memory_fact(bot_id.clone(), "Prefer small PRs".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-memory-deletion-violation").is_none());
    assert!(!state.lock().unwrap().memory.contains("Prefer small PRs"));

    // Run Memory Tidy-up & Run Look Around
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.run_memory_tidy(bot_id.clone(), cx));
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.run_look_around(bot_id.clone(), cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-suggestion-0").is_some());
}

#[gpui::test]
fn connectors_slack_manifest_composio_access_and_tools_relay_and_escape(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Ops Bot"));
    mock.statuses.push(BotConnectorStatus {
        bot_id: BotId::new("bot-1").unwrap(),
        source: ExternalSource::Slack,
        enabled: true,
        connected: true,
        state: ConnectorHealthState::Connected,
        account_label: Some("ops-ws".to_owned()),
        last_sync_ms: None,
        last_error: None,
        error_category: None,
    });
    mock.access_requests.push(BotAccessRequest {
        token: "tok-approve-me".to_owned(),
        bot_id: BotId::new("bot-1").unwrap(),
        source: ExternalSource::Telegram,
        sender_id: "u-99".to_owned(),
        sender_name: "Alice".to_owned(),
        channel_id: "chat-1".to_owned(),
        status: BotAccessRequestStatus::Pending,
        created_at: 1_700_000_000_000,
        decided_at: None,
    });
    mock.relay = BotToolRelayStatus {
        running: true,
        listen_addr: Some("127.0.0.1:49152".to_owned()),
        endpoint_url: Some("http://127.0.0.1:49152/bot-tools".to_owned()),
        connected_tools: vec![BotToolServerStatus {
            id: "sentry".to_owned(),
            name: "Sentry".to_owned(),
            endpoint_url: "https://mcp.sentry.dev/mcp".to_owned(),
            connected: true,
            tool_count: 5,
            last_error: None,
            bot_id: None,
            tool_id: None,
        }],
        last_error: None,
    };
    mock.candidates.push(ExternalBotCandidate {
        app: ExternalBotSourceApp::Orca,
        agent: "claude".to_owned(),
        name: "Migrated Bot".to_owned(),
        path: "/tmp/orca/bots/migrated".to_owned(),
        soul_preview: Some("Helps with triage".to_owned()),
    });
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());

    let closed = Arc::new(Mutex::new(false));
    let closed_cap = closed.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &Close, _| {
            *closed_cap.lock().unwrap() = true;
        })
        .detach();
    });

    // Tab 3: Connectors & Access
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::Connectors, cx));
    });
    vcx.run_until_parked();
    for sel in [
        "bots-conn-telegram",
        "bots-conn-slack",
        "bots-conn-discord",
        "bots-conn-google",
        "bots-conn-github",
        "bots-conn-linear",
        "bots-conn-composio",
        "bots-access-req-0",
    ] {
        assert!(vcx.debug_bounds(sel).is_some(), "missing {sel}");
    }

    // Copy Slack Socket Mode manifest YAML
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.copy_slack_manifest("Ops Bot", cx));
    });
    vcx.run_until_parked();
    let expected_yaml = generate_slack_socket_mode_manifest("Ops Bot");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()),
        Some(expected_yaml)
    );

    // Approve access request
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.decide_access_request("tok-approve-me".to_owned(), true, cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        state.lock().unwrap().access_requests[0].status,
        BotAccessRequestStatus::Approved
    );

    // Tab 4: Tools & Sharing (all 13 MCP apps + ToolRelay status)
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::ToolsSharing, cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-tool-relay-card").is_some());
    for sel in [
        "bots-mcp-app-vercel",
        "bots-mcp-app-sentry",
        "bots-mcp-app-datadog",
        "bots-mcp-app-posthog",
        "bots-mcp-app-cloudflare",
        "bots-mcp-app-supabase",
        "bots-mcp-app-neon",
        "bots-mcp-app-netlify",
        "bots-mcp-app-gitlab",
        "bots-mcp-app-context7",
        "bots-mcp-app-atlassian",
        "bots-mcp-app-notion",
        "bots-mcp-app-stripe",
    ] {
        assert!(vcx.debug_bounds(sel).is_some(), "missing MCP app {sel}");
    }
    assert_eq!(BOT_MCP_APPS[9].auth_kind, BotMcpAuthKind::None);

    // Import modal + Escape closes the dialog directly when no Pick step is waiting behind Export.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.open_import(cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-import-view").is_some());
    assert!(vcx.debug_bounds("bot-import-hero").is_some());

    vcx.update(|_, cx| view.update(cx, View::handle_escape));
    vcx.run_until_parked();
    assert!(*closed.lock().unwrap());
}

#[gpui::test]
fn concurrency_slots_error_preservation_ime_and_dirty_guard(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Bot One"));
    mock.bots.push(sample_bot("bot-2", "Bot Two"));
    mock.soul = "Original Soul\n".to_owned();
    mock.memory = "# Memory\n\n- Keep me\n".to_owned();
    mock.items
        .push(sample_item("bot-1", "item-1", 1, BotItemStatus::NeedsYou));
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());
    let bot1 = BotId::new("bot-1").unwrap();
    let bot2 = BotId::new("bot-2").unwrap();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::SoulMemory, cx));
    });
    vcx.run_until_parked();

    // Inject GetSoul + GetMemory errors -> must keep loaded editor contents & show Retry.
    state.lock().unwrap().fail_get_soul = Some("soul down".to_owned());
    state.lock().unwrap().fail_get_memory = Some("memory down".to_owned());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.load_selected_bot_detail(bot1.clone(), cx));
    });
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bots-error-retry").is_some());
    vcx.update(|window, cx| {
        let v = view.read(cx);
        assert!(v.error.is_some());
        let soul_val = v
            .soul_memory
            .soul_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        let mem_val = v
            .soul_memory
            .memory_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        assert_eq!(soul_val, "Original Soul\n");
        assert!(mem_val.contains("- Keep me"));

        // Clear failure, click Retry via load, then test dirty switch guard.
        {
            let mut st = state.lock().unwrap();
            st.fail_get_soul = None;
            st.fail_get_memory = None;
        }
        view.update(cx, |v, cx| {
            assert!(!v.input_is_composing(window, cx));
            v.reload(cx);
        });
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.error.is_none()));

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            if let Some(inp) = &v.soul_memory.soul_input {
                inp.update(cx, |s, cx| s.set_value("Unsaved edit", window, cx));
            }
            v.select_bot(bot2.clone(), cx);
            assert_eq!(v.pending_switch_bot, Some(bot2.clone()));
            assert_eq!(v.selected_bot_id, Some(bot1.clone()));
            v.confirm_select_bot(bot2.clone(), cx);
            assert_eq!(v.selected_bot_id, Some(bot2.clone()));
            assert!(v.pending_switch_bot.is_none());
            v.confirm_select_bot(bot1.clone(), cx);
        });
    });
    vcx.run_until_parked();

    // Independent task slots allow concurrent actions without stranding busy flags.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.run_memory_tidy(bot1.clone(), cx);
            v.update_item_status(bot1.clone(), "item-1".to_owned(), BotItemStatus::Done, cx);
            v.start_bot_chat(bot1.clone(), cx);
            v.toggle_pause_bot(bot1.clone(), true, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(!v.soul_memory.tidy_running);
        assert!(!v.items.busy);
        assert!(!v.chats.opening);
        assert!(!v.busy);
        assert!(v.bots().iter().find(|b| b.id == bot1).unwrap().paused);
        assert_eq!(state.lock().unwrap().items[0].status, BotItemStatus::Done);
    });

    // Empty rejection + input draft preservation on CreateItem failure.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::Items, cx));
    });
    vcx.run_until_parked();
    state.lock().unwrap().fail_create_item = Some("disk full".to_owned());
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.create_bot_item(bot1.clone(), "   ", None, Some(window), cx);
            assert!(v.error.is_some());
            if let Some(inp) = &v.items.new_title_input {
                inp.update(cx, |s, cx| s.set_value("Keep draft", window, cx));
            }
            v.create_bot_item(bot1.clone(), "Keep draft", None, Some(window), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(v.error.is_some());
        let preserved = v
            .items
            .new_title_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        assert_eq!(preserved, "Keep draft");
    });
}

#[gpui::test]
fn v2_groups_settings_memory_undo_decisions_and_connectors(cx: &mut TestAppContext) {
    let bot1 = BotId::new("bot-1").unwrap();
    let bot2 = BotId::new("bot-2").unwrap();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Ops Bot"));
    mock.bots.push(sample_bot("bot-2", "Review Bot"));
    mock.soul = "# Ops\n".to_owned();
    mock.memory = "# Memory\n\n- Old fact A\n- Fact B\n".to_owned();
    mock.topics
        .insert("deploy".to_owned(), "# Deploy\nRun checks".to_owned());
    mock.suggestions.push(BotSuggestion {
        id: "sug-1".to_owned(),
        bot_id: bot1.clone(),
        title: "Clean stale PR".to_owned(),
        why: "Inactive 14 days".to_owned(),
        ask: "Close it?".to_owned(),
        link: None,
        source: Some(ExternalSource::GitHub),
        dismissed: false,
        created_at_ms: 1_700_000_000_000,
    });
    let mut decision_item = sample_item("bot-1", "item-d", 1, BotItemStatus::NeedsYou);
    decision_item
        .links
        .push(BotItemLink::Dispatch("88".to_owned()));
    decision_item.events.push(BotItemEvent {
        id: 2,
        item_uid: "item-d".to_owned(),
        kind: BotItemEventKind::Status,
        actor: BotItemActor::Bot {
            bot_id: bot1.clone(),
            session_id: None,
        },
        text: "Need decision".to_owned(),
        decisions: vec![BotItemDecision {
            question: "Ship now?".to_owned(),
            options: vec!["Go".to_owned(), "Wait".to_owned()],
            recommended: Some(0),
            multi: false,
        }],
        created_at_ms: 1_700_000_000_100,
    });
    mock.items.push(decision_item);
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(55),
        bot_id: bot2.clone(),
        link_id: None,
        pid: 9001,
        live: true,
        working: false,
        label: "Existing Review".to_owned(),
        created_at_ms: 1_700_000_000_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });

    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());
    let opened = Arc::new(Mutex::new(Vec::<SessionId>::new()));
    let opened_cap = opened.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &OpenSession, _| {
            opened_cap.lock().unwrap().push(ev.session_id);
        })
        .detach();
    });

    // Decision quick-reply + open chat guard (paused blocked, live session focuses without duplicate RPC)
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.answer_item_decision("item-d".to_owned(), None, Some(0), None, cx);
            v.start_bot_chat(bot2.clone(), cx);
            v.toggle_pause_bot(bot1.clone(), true, cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        state.lock().unwrap().items[0].status,
        BotItemStatus::Working
    );
    assert_eq!(*opened.lock().unwrap(), vec![SessionId(55)]);
    assert!(!state.lock().unwrap().requests.iter().any(|r| {
        let inner = match r {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        matches!(inner, BotRpcRequest::StartBotSession { bot_id, .. } if *bot_id == bot2)
    }));
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.start_bot_chat(bot1.clone(), cx));
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.error.is_some()));

    // Settings tab: edit identity + schedule + save
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::Settings, cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bots-tab-settings-body").is_some());
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            if let Some(inp) = &v.settings.name_input {
                inp.update(cx, |s, cx| s.set_value("Ops Bot v2", window, cx));
            }
            v.settings.effort = "high".to_owned();
            v.settings.permission_mode = Permission::Yolo;
            if let Some(sn) = &v.settings.sched_name_input {
                sn.update(cx, |s, cx| s.set_value("Daily triage", window, cx));
            }
            if let Some(sc) = &v.settings.sched_cron_input {
                sc.update(cx, |s, cx| s.set_value("0 9 * * *", window, cx));
            }
            if let Some(sp) = &v.settings.sched_prompt_input {
                sp.update(cx, |s, cx| s.set_value("Check inbox", window, cx));
            }
            v.add_schedule(bot1.clone(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.save_bot_settings(bot1.clone(), cx));
    });
    vcx.run_until_parked();
    {
        let st = state.lock().unwrap();
        assert_eq!(st.bots[0].name, "Ops Bot v2");
        assert_eq!(st.bots[0].permission_mode, Permission::Yolo);
        assert_eq!(st.bots[0].schedules.len(), 1);
    }

    // Soul & Memory: fact edit -> undo -> topic load/save -> dismiss suggestion
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_detail_tab(DetailTab::SoulMemory, cx);
            v.edit_memory_fact(bot1.clone(), "- Old fact A".to_owned(), "- New fact A", cx);
        });
    });
    vcx.run_until_parked();
    assert!(state.lock().unwrap().memory.contains("- New fact A"));
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.undo_memory_change(bot1.clone(), "hist-1".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(state.lock().unwrap().memory.contains("- Old fact A"));
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.select_memory_topic(bot1.clone(), "deploy", cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            assert_eq!(v.soul_memory.selected_topic.as_deref(), Some("deploy"));
            v.save_memory_topic(bot1.clone(), "ops", "# Ops\n".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.dismiss_suggestion(bot1.clone(), "sug-1".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(state.lock().unwrap().topics.contains_key("ops"));
    assert!(state.lock().unwrap().suggestions[0].dismissed);

    // Group items panel: merges member bot items and switches chat/bot filters
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-triage", &[bot1.clone(), bot2.clone()], &[], cx);
            v.set_group_chat_scope(super::GroupChatScope::AllTheirWork, cx);
        });
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| {
        v.group_panel_active()
            && v.group_items_filter().chat_scope == super::GroupChatScope::AllTheirWork
    }));

    // Connectors rollback + reload error propagation + pairing + tracker + MCP OAuth
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.screen = Screen::Detail;
            v.set_detail_tab(DetailTab::Connectors, cx);
        });
    });
    vcx.run_until_parked();
    state.lock().unwrap().fail_reload_connectors = Some("relay timeout".to_owned());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.reload_connectors(bot1.clone(), cx));
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| {
        v.error
            .as_ref()
            .is_some_and(|e| e.contains("relay timeout"))
    }));

    state.lock().unwrap().fail_reload_connectors = None;
    state.lock().unwrap().fail_set_connector_config = Some("db read-only".to_owned());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            let conn = v.selected_bot().unwrap().connectors.clone();
            v.save_connector_secret(bot1.clone(), "tg:tok".to_owned(), "sec-123", conn, None, cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        state.lock().unwrap().secrets.is_empty(),
        "SetConnectorConfig failure must roll back SetSecret with DeleteSecret"
    );

    state.lock().unwrap().fail_set_connector_config = None;
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.test_connector(bot1.clone(), ExternalSource::Telegram, cx);
        });
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |v, _| v.notice.is_some()));
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.redeem_pairing_code("PAIR-42", None, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_default_tracker_bot(ExternalSource::GitHub, Some(bot1.clone()), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_detail_tab(DetailTab::ToolsSharing, cx);
            v.start_mcp_oauth(bot1.clone(), "vercel".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.connectors.default_tracker_bots.github, Some(bot1.clone()));
        assert_eq!(
            v.tools
                .mcp_oauth_states
                .get(&(bot1, "vercel".to_owned()))
                .map(|s| s.status.as_str()),
            Some("connected")
        );
    });
}

#[test]
fn sidebar_snapshot_counts_attention_per_bot_and_offers_models_per_runtime() {
    let bots = vec![sample_bot("bot-a", "A"), sample_bot("bot-b", "B")];
    let items = vec![
        sample_item("bot-a", "i1", 1, BotItemStatus::NeedsYou),
        sample_item("bot-a", "i2", 2, BotItemStatus::Working),
        sample_item("bot-gone", "i3", 3, BotItemStatus::NeedsYou),
    ];
    let snap = sidebar_snapshot(&bots, &items, &[], &[]);
    let names: Vec<_> = snap
        .bots
        .iter()
        .map(|b| (b.name.as_str(), b.attention))
        .collect();
    assert_eq!(names, vec![("A", 1), ("B", 0)]);
    assert_eq!(
        snap.attention, 2,
        "the badge total keeps items of bots not listed"
    );

    for rt in BOT_RUNTIMES {
        let models = runtime_models(rt.id);
        assert!(
            models
                .iter()
                .all(|m| !m.id.is_empty() && m.id != "default" && !m.label.is_empty())
        );
    }
    // The composer's list: "Default" is the picker's own row, Fable is 5.2.
    let claude = runtime_models("claude");
    assert!(claude.iter().any(|m| m.id == "opus"));
    assert!(
        claude
            .iter()
            .any(|m| m.id == "fable" && m.label == "Fable 5.2")
    );
    // agy ids change per account and release; only `agy models` names them.
    assert!(runtime_models("agy").is_empty());
    assert!(runtime_models("pi").is_empty());
}

#[gpui::test]
fn new_bot_dialog_saves_the_mascot_and_clears_unchecked_template_skills(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(MockState::default()));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let tpl = krill_proto::bots::find_bot_template("pr-review").unwrap();
    assert!(!tpl.skills.is_empty());
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        super::new_bot::NewBot::new(
            vec![super::new_bot::HostChoice {
                id: crate::hosts::HostId::Local,
                label: "My Mac".into(),
                rpc,
            }],
            Vec::new(),
            Some(tpl),
            window,
            cx,
        )
    });
    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            for skill in tpl.skills {
                d.toggle_skill(skill, cx);
            }
            d.submit(cx);
        });
    });
    vcx.run_until_parked();
    let reqs = state.lock().unwrap().requests.clone();
    let expected_name = super::templates::localized_template_name(tpl);
    let expected_slug = krill_proto::bots::bot_slug_from_name(tpl.name);
    assert!(reqs.iter().any(|r| matches!(
        r,
        BotRpcRequest::CreateBotV2(p)
            if p.base.template_id.as_deref() == Some("pr-review")
                && p.base.avatar.as_deref() == Some(tpl.mascot)
                && p.base.name == expected_name
                && (expected_name == tpl.name
                    || p.slug.as_ref().map(krill_proto::bots::BotSlug::as_str)
                        == Some(expected_slug.as_str()))
    )));
    // krilld would otherwise fill the template's skills back in.
    assert!(reqs.iter().any(|r| matches!(
        r,
        BotRpcRequest::UpdateBotExtras(p) if p.skills.as_deref() == Some(&[][..])
    )));
}

#[gpui::test]
fn new_bot_dialog_lists_the_agents_own_models_and_launches_the_pick(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotAgentModel, BotAgentModels};
    let model = |id: &str, label: &str| BotAgentModel {
        id: id.to_owned(),
        label: label.to_owned(),
    };
    let mut mock = MockState::default();
    mock.agent_models.insert(
        "agy".to_owned(),
        BotAgentModels {
            models: vec![
                model("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
                model("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ],
            reason: None,
        },
    );
    // Claude Code reports only configured models; its native aliases stay listed.
    mock.agent_models.insert(
        "claude".to_owned(),
        BotAgentModels {
            models: vec![model("opus[1m]", "opus[1m]")],
            reason: None,
        },
    );
    mock.agent_models.insert(
        "grok".to_owned(),
        BotAgentModels {
            models: Vec::new(),
            reason: Some("grok was not found on this computer.".to_owned()),
        },
    );
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        // A remote host offers every runtime, installed here or not.
        super::new_bot::NewBot::new(
            vec![super::new_bot::HostChoice {
                id: crate::hosts::HostId::Remote("iroh:studio".into()),
                label: "Studio".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    let ids = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|_, cx| {
            dialog
                .read(cx)
                .model_choices()
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        })
    };

    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.set_runtime("agy", cx)));
    // Cold: nothing guessed for agy, and the picker says it is loading.
    assert!(ids(vcx).is_empty());
    assert!(vcx.update(|_, cx| dialog.read(cx).model_notice().is_some()));
    vcx.run_until_parked();
    assert_eq!(ids(vcx), ["gemini-4-neon-low", "gemini-4-neon-high"]);
    assert_eq!(vcx.update(|_, cx| dialog.read(cx).model_notice()), None);

    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.set_runtime("claude", cx)));
    vcx.run_until_parked();
    let claude = ids(vcx);
    assert!(claude.contains(&"fable".to_owned()) && !claude.contains(&"opus[1m]".to_owned()));
    assert!(
        vcx.update(|_, cx| {
            dialog
                .read(cx)
                .model_choices()
                .iter()
                .any(|m| m.id == "opus" && m.label == "Opus 5.6")
        }),
        "custom-only discovered list retains builtin Opus 5.6 native alias"
    );

    // An updated krilld reporting native Claude aliases drives dynamic labels (Opus 5.6 / future Opus 5.7).
    state.lock().unwrap().agent_models.insert(
        "claude".to_owned(),
        BotAgentModels {
            models: vec![
                model("opus", "Opus 5.7"),
                model("fable", "Fable 5.2"),
                model("sonnet", "Sonnet 5.7"),
                model("haiku", "Haiku 5.5"),
            ],
            reason: None,
        },
    );
    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.set_runtime("codex", cx)));
    vcx.run_until_parked();
    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.set_runtime("claude", cx)));
    vcx.run_until_parked();
    assert!(
        vcx.update(|_, cx| {
            dialog
                .read(cx)
                .model_choices()
                .iter()
                .any(|m| m.id == "opus" && m.label == "Opus 5.7")
        }),
        "dynamic Claude catalog with native aliases overrides static fallback"
    );

    // A daemon that predates the request keeps the built-in list, without a notice.
    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.set_runtime("codex", cx)));
    vcx.run_until_parked();
    assert!(ids(vcx).contains(&"gpt-5.4".to_owned()));
    assert_eq!(vcx.update(|_, cx| dialog.read(cx).model_notice()), None);

    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.set_runtime("grok", cx)));
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| dialog.read(cx).model_notice())
            .as_deref(),
        Some("grok was not found on this computer.")
    );

    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            d.set_runtime("agy", cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.set_name_for_test("Agy Bot", window, cx);
            // Bare/default model accepts effort, whereas effort-suffixed agy models reject
            // duplicate separate effort (`BOTS-23`).
            d.set_effort(Some("high".to_owned()), cx);
            assert_eq!(d.setup().effort.as_deref(), Some("high"));
            d.set_model(Some("gemini-4-neon-high".to_owned()), cx);
            d.set_effort(Some("high".to_owned()), cx);
            assert_eq!(d.setup().effort, None);
            d.set_permission(Some(Permission::Yolo), cx);
            d.submit(cx);
        });
    });
    vcx.run_until_parked();
    let reqs = state.lock().unwrap().requests.clone();
    assert!(reqs.iter().any(|r| matches!(
        r,
        BotRpcRequest::CreateBotV2(p)
            if p.base.agent_id == "agy"
                && p.base.model.as_deref() == Some("gemini-4-neon-high")
                && p.base.effort.is_none()
                && p.base.permission_mode == Some(Permission::Yolo)
    )));
}

#[gpui::test]
fn saving_bot_settings_leaves_an_orca_background_alone(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    let mut bot = sample_bot("bot-1", "Lavender bot");
    bot.avatar = Some("B1".to_owned());
    bot.avatar_color = Some("#c9b8e8".to_owned());
    mock.bots.push(bot);
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());
    let bot_id = BotId::new("bot-1").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.select_bot(bot_id.clone(), cx);
            v.set_detail_tab(DetailTab::Settings, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| view.update(cx, |v, cx| v.save_bot_settings(bot_id.clone(), cx)));
    vcx.run_until_parked();
    let st = state.lock().unwrap();
    let sent_extras = st
        .requests
        .iter()
        .any(|r| matches!(r, BotRpcRequest::UpdateBotExtras(_)));
    assert!(
        !sent_extras,
        "unchanged avatar_color should skip redundant UpdateBotExtras RPC"
    );
    assert_eq!(st.bots[0].avatar_color.as_deref(), Some("#c9b8e8"));
}

#[test]
fn home_groups_items_as_orca_does() {
    use super::home::{Group, group_of, grouped, short_age, snooze_presets};
    let now = 1_795_341_600_000; // Sun 2026-11-22 10:00 UTC
    let at = |uid: &str, n: u64, status: BotItemStatus, ago_min: u64| {
        let mut item = sample_item("bot-1", uid, n, status);
        item.last_activity_at_ms = now - ago_min * 60_000;
        item
    };
    let needs = at("a", 1, BotItemStatus::NeedsYou, 5);
    let working = at("b", 2, BotItemStatus::Working, 10);
    let mut snoozed = at("c", 3, BotItemStatus::Planned, 1);
    snoozed.snoozed_until_ms = Some(now + 60_000);
    let stale = at("d", 4, BotItemStatus::NeedsYou, 6 * 24 * 60);
    let done = at("e", 5, BotItemStatus::Done, 1);
    let newer_done = at("f", 6, BotItemStatus::Canceled, 0);
    assert_eq!(group_of(&needs, false, Some(5), now), Group::NeedsYou);
    assert_eq!(group_of(&snoozed, false, Some(5), now), Group::Snoozed);
    assert_eq!(group_of(&stale, false, Some(5), now), Group::Stale);
    // A live worker keeps an old In progress item out of Stale.
    let old_working = at("g", 7, BotItemStatus::Working, 6 * 24 * 60);
    assert_eq!(group_of(&old_working, false, Some(5), now), Group::Stale);
    assert_eq!(group_of(&old_working, true, Some(5), now), Group::Working);
    // Settings › Items: a longer wait keeps it out of Stale, and Never keeps everything out.
    assert_eq!(group_of(&stale, false, Some(7), now), Group::NeedsYou);
    assert_eq!(group_of(&stale, false, None, now), Group::NeedsYou);
    let items = [needs, working, snoozed, stale, done, newer_done];
    let groups = grouped(&items, |_| false, Some(5), now);
    let uids =
        |g: Group| -> Vec<&str> { groups[g as usize].iter().map(|i| i.uid.as_str()).collect() };
    assert_eq!(uids(Group::NeedsYou), ["a"]);
    assert_eq!(uids(Group::Working), ["b"]);
    assert_eq!(uids(Group::Closed), ["f", "e"], "latest change first");

    assert_eq!(short_age(now - 30_000, now), "now");
    assert_eq!(short_age(now - 6 * 60_000, now), "6m");
    assert_eq!(short_age(now - 22 * 3_600_000, now), "22h");
    assert_eq!(short_age(now - 50 * 3_600_000, now), "2d");

    // Sunday 10:00: later is 6 PM, then Monday 9 AM twice.
    let at_ms = |p: &[(String, u64); 3]| p.iter().map(|(_, at)| *at).collect::<Vec<_>>();
    assert_eq!(
        at_ms(&snooze_presets(now, 0)),
        [1_795_370_400_000, 1_795_424_400_000, 1_795_424_400_000]
    );
    // Monday 18:30: three hours out (rounded up to the hour), Tuesday, next Monday.
    assert_eq!(
        at_ms(&snooze_presets(1_795_458_600_000, 0)),
        [1_795_471_200_000, 1_795_510_800_000, 1_796_029_200_000]
    );
}

#[gpui::test]
fn home_panel_groups_filters_and_opens_an_item(cx: &mut TestAppContext) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    mock.bots.push(sample_bot("bot-2", "Quiet Bot"));
    let mut add = |uid: &str, n: u64, status: BotItemStatus| {
        let mut item = sample_item("bot-1", uid, n, status);
        item.last_activity_at_ms = now;
        mock.items.push(item);
    };
    add("ask", 3, BotItemStatus::NeedsYou);
    add("run", 7, BotItemStatus::Working);
    add("plan", 8, BotItemStatus::Planned);
    add("shipped", 5, BotItemStatus::Done);
    let ask = mock.items.iter_mut().find(|i| i.uid == "ask").unwrap();
    ask.events.push(BotItemEvent {
        id: 2,
        item_uid: "ask".to_owned(),
        kind: BotItemEventKind::Status,
        actor: BotItemActor::Bot {
            bot_id: BotId::new("bot-1").unwrap(),
            session_id: None,
        },
        text: "status -> needs_you".to_owned(),
        decisions: vec![BotItemDecision {
            question: "Ship it?".to_owned(),
            options: vec!["Yes".to_owned(), "No".to_owned()],
            recommended: Some(0),
            multi: false,
        }],
        created_at_ms: now,
    });
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(340.), px(900.)));
    vcx.run_until_parked();
    let show = |vcx: &mut VisualTestContext, id: &str| {
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&BotId::new(id).unwrap(), DetailTab::Items, cx);
            });
        });
        vcx.run_until_parked();
    };
    show(vcx, "bot-1");
    let click = |vcx: &mut VisualTestContext, sel: &'static str| {
        let at = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        vcx.simulate_click(at.center(), Modifiers::default());
        vcx.run_until_parked();
    };

    // Needs you and In progress open; Planned and Closed folded to their headers.
    let ask_row = vcx
        .debug_bounds("bot-home-item-ask")
        .expect("needs you row");
    let run_row = vcx
        .debug_bounds("bot-home-item-run")
        .expect("in progress row");
    assert!(ask_row.top() < run_row.top());
    assert!(vcx.debug_bounds("bot-home-group-planned").is_some());
    assert!(vcx.debug_bounds("bot-home-item-plan").is_none());
    assert!(vcx.debug_bounds("bot-home-item-shipped").is_none());
    assert!(vcx.debug_bounds("bot-home-automation-tidy-up").is_some());
    assert!(
        vcx.debug_bounds("bot-home-automation-look-around")
            .is_some()
    );
    assert!(vcx.debug_bounds("bot-home-automations-empty").is_some());
    // No always-open add form, no status chips.
    assert!(vcx.debug_bounds("bots-item-add-btn").is_none());
    assert!(vcx.debug_bounds("bots-items-filters").is_none());

    click(vcx, "bot-home-group-closed");
    assert!(vcx.debug_bounds("bot-home-item-shipped").is_some());

    // Needs you only.
    vcx.update(|_, cx| {
        let f = view
            .read(cx)
            .home_filter()
            .expect("filter shows with items");
        assert_eq!(f.active, None);
        assert_eq!(f.counts.get(super::LiveStatus::NeedsYou), 1);
        view.update(cx, |v, cx| {
            v.set_status_filter(Some(super::LiveStatus::NeedsYou), cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-home-item-ask").is_some());
    assert!(vcx.debug_bounds("bot-home-item-run").is_none());
    click(vcx, "bot-home-filter-chip-clear");
    assert!(vcx.debug_bounds("bot-home-item-run").is_some());

    // In progress only: its group opens even when it was folded, and nothing else is listed.
    click(vcx, "bot-home-group-working");
    assert!(vcx.debug_bounds("bot-home-item-run").is_none());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_status_filter(Some(super::LiveStatus::Working), cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-home-item-run").is_some());
    assert!(vcx.debug_bounds("bot-home-item-ask").is_none());
    assert!(vcx.debug_bounds("bot-home-group-needs-you").is_none());

    // Nothing waits: the note says so and clears the filter.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_status_filter(Some(super::LiveStatus::Waiting), cx);
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-home-filtered-empty").is_some());
    click(vcx, "bot-home-clear-filters");
    assert!(vcx.debug_bounds("bot-home-item-ask").is_some());
    assert!(vcx.debug_bounds("bot-home-item-run").is_some());

    // A row opens its item in the list's place; a quick reply answers its question.
    click(vcx, "bot-home-item-ask");
    assert!(vcx.debug_bounds("bot-item-pane").is_some());
    assert!(vcx.debug_bounds("bot-home-items").is_none());
    assert!(vcx.debug_bounds("bot-item-done-means").is_some());
    assert!(vcx.debug_bounds("bot-item-comment-box").is_some());
    vcx.update(|_, cx| assert!(view.read(cx).home_item_open()));
    click(vcx, "bot-item-reply-2-0-0");
    assert!(state.lock().unwrap().requests.iter().any(|r| matches!(
        r,
        BotRpcRequest::AnswerBotItem {
            item_id,
            option_index: Some(0),
            ..
        } if item_id == "ask"
    )));
    click(vcx, "bot-item-back");
    assert!(vcx.debug_bounds("bot-home-items").is_some());

    // A bot with no items: Orca's empty state.
    show(vcx, "bot-2");
    assert!(vcx.debug_bounds("bot-home-empty").is_some());
    vcx.update(|_, cx| assert!(view.read(cx).home_filter().is_none()));
}

#[test]
fn unsupported_daemon_errors_read_back_and_load_errors_show_once() {
    use super::rpc::{join_errors, unsupported_error, unsupported_version};
    assert_eq!(
        unsupported_version(&unsupported_error("0.2.10+dev.00ab")),
        Some("0.2.10")
    );
    // Builds before the version rode along said only this.
    assert_eq!(
        unsupported_version("krilld does not support FEAT_BOTS"),
        Some("")
    );
    assert_eq!(unsupported_version("connection refused"), None);
    let errors = ["a", "b", "a", "a", "b"].map(str::to_owned);
    assert_eq!(join_errors(&errors), "a | b");
}

/// A daemon too old for bots: every request fails the way `call_daemon_bot` does.
fn old_daemon_rpc(calls: Arc<Mutex<usize>>) -> BotRpcCall {
    Arc::new(move |_| {
        *calls.lock().unwrap() += 1;
        Err(super::rpc::unsupported_error("0.2.10+dev.00ab"))
    })
}

#[gpui::test]
fn a_host_without_bots_is_explained_instead_of_erroring(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let calls = Arc::new(Mutex::new(0));
    let rpc = old_daemon_rpc(calls.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.simulate_resize(gpui::size(px(1040.), px(720.)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.error, None, "an old daemon is not an error");
        assert_eq!(v.unsupported.as_deref(), Some("0.2.10"));
    });
    assert!(vcx.debug_bounds("bots-unsupported").is_some());
    assert!(vcx.debug_bounds("bots-empty").is_none());
    assert!(vcx.debug_bounds("bots-error-retry").is_none());

    // Opening a bot from the sidebar must not fire a dozen doomed detail calls.
    let before = *calls.lock().unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.select_bot(BotId::new("bot-1").unwrap(), cx));
    });
    vcx.run_until_parked();
    assert_eq!(*calls.lock().unwrap(), before);
    vcx.update(|_, cx| assert_eq!(view.read(cx).error, None));
}

#[gpui::test]
fn a_failed_bot_detail_shows_each_error_once_with_the_host_name(cx: &mut TestAppContext) {
    let state = Arc::new(Mutex::new(MockState::default()));
    state
        .lock()
        .unwrap()
        .bots
        .push(sample_bot("bot-1", "Helper"));
    let (view, vcx) = open_view(cx, state.clone());
    {
        let mut st = state.lock().unwrap();
        st.fail_get_soul = Some("connection reset".to_owned());
        st.fail_get_memory = Some("connection reset".to_owned());
    }
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_host_target(
                crate::hosts::HostId::Local,
                None,
                vec![
                    (crate::hosts::HostId::Local, "My Mac".to_owned(), None),
                    (
                        crate::hosts::HostId::Remote("iroh:studio".into()),
                        "Studio".to_owned(),
                        None,
                    ),
                ],
                cx,
            );
            v.select_bot(BotId::new("bot-1").unwrap(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert_eq!(
            view.read(cx).error.as_deref(),
            Some("My Mac: connection reset")
        );
    });
}

#[gpui::test]
fn new_bot_makes_the_bot_on_the_picked_computer_and_greys_out_old_ones(cx: &mut TestAppContext) {
    use super::new_bot::{Event, HostChoice, NewBot};
    use crate::hosts::HostId;
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let here = Arc::new(Mutex::new(MockState::default()));
    let studio = Arc::new(Mutex::new(MockState::default()));
    let old_calls = Arc::new(Mutex::new(0));
    let studio_id = HostId::Remote("iroh:studio".into());
    let old_id = HostId::Remote("iroh:old".into());
    let hosts = vec![
        HostChoice {
            id: HostId::Local,
            label: "My Mac".into(),
            rpc: make_mock_rpc(here.clone()),
        },
        HostChoice {
            id: old_id.clone(),
            label: "Old".into(),
            rpc: old_daemon_rpc(old_calls),
        },
        HostChoice {
            id: studio_id.clone(),
            label: "Studio".into(),
            rpc: make_mock_rpc(studio.clone()),
        },
    ];
    let (dialog, vcx) =
        cx.add_window_view(|window, cx| NewBot::new(hosts, Vec::new(), None, window, cx));
    let created: Arc<Mutex<Vec<HostId>>> = Arc::default();
    let seen = created.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&dialog, move |_, ev: &Event, _| {
            if let Event::Created { host, .. } = ev {
                seen.lock().unwrap().push(host.clone());
            }
        })
        .detach();
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            // Krill on "Old" predates bots: it can't be picked.
            d.select_host(&old_id, cx);
            assert_eq!(d.host(), &HostId::Local);
            d.select_host(&studio_id, cx);
            assert_eq!(d.host(), &studio_id);
            d.set_name_for_test("Studio Bot", window, cx);
            d.submit(cx);
        });
    });
    vcx.run_until_parked();
    let made_on_studio = studio
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|r| matches!(r, BotRpcRequest::CreateBotV2(_)));
    let made_here = here
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|r| matches!(r, BotRpcRequest::CreateBotV2(_)));
    assert!(made_on_studio, "the bot is made on the picked computer");
    assert!(!made_here);
    assert_eq!(*created.lock().unwrap(), vec![studio_id]);
}

#[gpui::test]
fn new_bot_moves_off_a_default_computer_that_cannot_run_bots(cx: &mut TestAppContext) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let old_id = HostId::Remote("iroh:old".into());
    let hosts = vec![
        HostChoice {
            id: old_id.clone(),
            label: "Old".into(),
            rpc: old_daemon_rpc(Arc::default()),
        },
        HostChoice {
            id: HostId::Local,
            label: "My Mac".into(),
            rpc: make_mock_rpc(Arc::default()),
        },
    ];
    let (dialog, vcx) =
        cx.add_window_view(|window, cx| NewBot::new(hosts, Vec::new(), None, window, cx));
    vcx.run_until_parked();
    vcx.update(|_, cx| assert_eq!(dialog.read(cx).host(), &HostId::Local));
}

#[gpui::test]
fn home_panel_selects_rows_steps_items_and_lists_asks(cx: &mut TestAppContext) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    let mut bot = sample_bot("bot-1", "PR Bot");
    bot.schedules.push(krill_proto::bots::BotScheduleConfig {
        id: "s1".to_owned(),
        name: "Mentions triage".to_owned(),
        cron: "0 9 * * *".to_owned(),
        prompt: "triage".to_owned(),
        enabled: true,
        timezone: None,
        once: false,
        run_at_ms: None,
        last_fired_ms: None,
    });
    mock.bots.push(bot);
    for (uid, n, status) in [
        ("ask", 3, BotItemStatus::NeedsYou),
        ("run", 7, BotItemStatus::Working),
        ("run2", 9, BotItemStatus::Working),
    ] {
        let mut item = sample_item("bot-1", uid, n, status);
        item.last_activity_at_ms = now;
        item.links.clear();
        mock.items.push(item);
    }
    // A bot's comment after the owner last looked: the row is unseen.
    let run = mock.items.iter_mut().find(|i| i.uid == "run").unwrap();
    run.events.push(BotItemEvent {
        id: 9,
        item_uid: "run".to_owned(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: BotId::new("bot-1").unwrap(),
            session_id: Some(SessionId(41)),
        },
        text: "Working on it".to_owned(),
        decisions: vec![],
        created_at_ms: now,
    });
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(41),
        bot_id: BotId::new("bot-1").unwrap(),
        link_id: None,
        pid: 1,
        live: true,
        working: false,
        label: String::new(),
        created_at_ms: now,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    mock.upcoming = Some(krill_proto::bots::BotUpcoming {
        look_around_next_ms: Some(now + 3_600_000),
        schedules: vec![krill_proto::bots::BotScheduleUpcoming {
            id: "s1".to_owned(),
            running: true,
            ..Default::default()
        }],
        items_seen_event_id: 5,
        ..Default::default()
    });
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(360.), px(900.)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();
    let click = |vcx: &mut VisualTestContext, sel: &'static str| {
        let at = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        vcx.simulate_click(at.center(), Modifiers::default());
        vcx.run_until_parked();
    };

    // The header says the running automation; the row spins.
    vcx.update(|_, cx| {
        let (line, _, running) = view.read(cx).home_quiet_line().unwrap();
        assert!(running);
        assert!(line.contains("Mentions triage"), "{line}");
    });
    assert!(
        vcx.debug_bounds("bot-home-automation-automation-s1")
            .is_some()
    );
    assert!(vcx.debug_bounds("bot-home-automations-new").is_some());
    // The row the bot wrote on since the owner looked keeps its dot.
    assert!(vcx.debug_bounds("bot-home-item-unseen").is_some());
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::MarkBotItemsOpened { .. }))
    );

    // Checking two rows shows the pill; Move to Done writes both.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.items.selected.insert("run".to_owned());
            v.items.selected.insert("run2".to_owned());
            cx.notify();
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-home-selection-pill").is_some());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_items_status(
                BotId::new("bot-1").unwrap(),
                &["run".to_owned(), "run2".to_owned()],
                BotItemStatus::Done,
                cx,
            );
        });
    });
    vcx.run_until_parked();
    let done = state
        .lock()
        .unwrap()
        .items
        .iter()
        .filter(|i| i.status == BotItemStatus::Done)
        .count();
    assert_eq!(done, 2);
    assert!(vcx.debug_bounds("bot-home-selection-pill").is_none());

    // Pick a time: the dialog's custom grid snoozes the item.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.open_snooze_pick(BotId::new("bot-1").unwrap(), vec!["ask".to_owned()], cx);
        });
    });
    vcx.run_until_parked();
    click(vcx, "bot-snooze-custom");
    assert!(vcx.debug_bounds("bot-snooze-time").is_some());
    click(vcx, "bot-snooze-submit");
    assert!(vcx.debug_bounds("bot-snooze-pick").is_none());
    assert!(
        state
            .lock()
            .unwrap()
            .items
            .iter()
            .any(|i| i.uid == "ask" && i.snoozed_until_ms.is_some())
    );
}

#[gpui::test]
fn home_item_steps_shows_its_chat_and_steps_several_questions(cx: &mut TestAppContext) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    for (uid, n) in [("a", 1), ("b", 2)] {
        let mut item = sample_item("bot-1", uid, n, BotItemStatus::NeedsYou);
        item.last_activity_at_ms = now - n;
        item.links.clear();
        mock.items.push(item);
    }
    let a = mock.items.iter_mut().find(|i| i.uid == "a").unwrap();
    a.events.push(BotItemEvent {
        id: 2,
        item_uid: "a".to_owned(),
        kind: BotItemEventKind::Status,
        actor: BotItemActor::Bot {
            bot_id: BotId::new("bot-1").unwrap(),
            session_id: None,
        },
        text: "status -> needs_you".to_owned(),
        decisions: ["Ship it?", "Tell the team?"]
            .map(|q| BotItemDecision {
                question: q.to_owned(),
                options: vec!["Yes".to_owned(), "No".to_owned()],
                recommended: Some(0),
                multi: false,
            })
            .to_vec(),
        created_at_ms: now,
    });
    a.events.push(BotItemEvent {
        id: 3,
        item_uid: "a".to_owned(),
        kind: BotItemEventKind::Edited,
        actor: BotItemActor::Owner { device: None },
        text: r#"{"fields":{"title":{"from":"Old","to":"Task #1"}}}"#.to_owned(),
        decisions: vec![],
        created_at_ms: now,
    });
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(360.), px(900.)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
            v.open_home_item("a".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    let click = |vcx: &mut VisualTestContext, sel: &'static str| {
        let at = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        vcx.simulate_click(at.center(), Modifiers::default());
        vcx.run_until_parked();
    };
    assert!(vcx.debug_bounds("bot-item-chat").is_some());
    assert!(vcx.debug_bounds("bot-item-stepper").is_some());
    assert!(vcx.debug_bounds("bot-item-replying-to").is_some());
    // The edit opens to its before and after.
    click(vcx, "bot-item-change-3:title");

    // Two questions, one line at a time: the first reply holds, the second sends both.
    click(vcx, "bot-item-step-reply-0-0");
    click(vcx, "bot-item-step-reply-1-1");
    assert!(state.lock().unwrap().requests.iter().any(|r| matches!(
        r,
        BotRpcRequest::AnswerBotItem { answer_text: Some(t), .. }
            if t == "Ship it? → Yes\nTell the team? → No"
    )));

    // Answered, it moved to In progress below #2: ↑ steps back to it.
    click(vcx, "bot-item-prev");
    vcx.update(|_, cx| assert_eq!(view.read(cx).items.open_uid.as_deref(), Some("b")));
}

/// The desktop used to show a linked worker as "Worker #disp-7 · session ended" and say nothing
/// about what it changed; only the phone's workroom page did.
#[gpui::test(iterations = 8)]
fn open_item_shows_its_worker_and_changed_files(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotItemLink, BotItemWorkroom, BotWorkroomDetails, BotWorkroomFileChange,
    };

    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    let mut linked = sample_item("bot-1", "a", 1, BotItemStatus::Working);
    linked.links = vec![BotItemLink::Dispatch("disp-7".to_owned())];
    let mut plain = sample_item("bot-1", "b", 2, BotItemStatus::Working);
    plain.links.clear();
    let worker = "desktop-chat-ux-audit-with-a-long-name";
    let mut named = sample_item("bot-1", "c", 3, BotItemStatus::Working);
    named.links = vec![BotItemLink::Dispatch(worker.to_owned())];
    mock.items.extend([linked.clone(), plain, named]);
    let file = |path: &str, added, removed| BotWorkroomFileChange {
        path: path.to_owned(),
        status: "M".to_owned(),
        added,
        removed,
    };
    let read = BotItemWorkroom {
        item: linked,
        workroom: BotWorkroomDetails {
            dispatch_id: Some("disp-7".to_owned()),
            worker_name: Some(worker.to_owned()),
            worker_state: Some("active".to_owned()),
            branch: Some("feat/desktop-chat-ux-audit-with-a-long-name".to_owned()),
            changed_files: vec![
                file("crates/krill-app-shell/src/shell/chat/view.rs", 10, 4),
                file("README.md", 2, 0),
            ],
            total_added: 12,
            total_removed: 4,
            ..Default::default()
        },
    };
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (seen, inner) = (asked.clone(), make_mock_rpc(Arc::new(Mutex::new(mock))));
    let rpc: BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::GetBotItemWorkroom { item_id } => {
            seen.lock().unwrap().push(item_id.clone());
            Ok(BotRpcResponse::BotItemWorkroom(Box::new(read.clone())))
        }
        req => inner(req),
    });
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(280.), px(900.)));
    vcx.run_until_parked();
    let open = |vcx: &mut VisualTestContext, uid: &str| {
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
                v.open_home_item(uid.to_owned(), cx);
            });
        });
        vcx.run_until_parked();
    };

    open(vcx, "a");
    let card = vcx
        .debug_bounds("bot-item-workroom")
        .expect("the linked worker shows on the item");
    for part in ["bot-item-workroom-state", "bot-item-workroom-files"] {
        let part = vcx.debug_bounds(part).unwrap();
        assert!(
            part.left() >= card.left() && part.right() <= card.right(),
            "long names must not push {part:?} out of {card:?}"
        );
    }
    assert!(
        vcx.debug_bounds("bot-item-link-chips").is_none(),
        "the card stands for the worker's link"
    );
    assert!(vcx.debug_bounds("bot-item-workroom-file-0").is_none());
    let files = vcx.debug_bounds("bot-item-workroom-files").unwrap();
    vcx.simulate_click(files.center(), Modifiers::default());
    vcx.run_until_parked();
    for part in ["bot-item-workroom-file-0", "bot-item-workroom-file-1"] {
        assert!(vcx.debug_bounds(part).is_some(), "{part}");
    }
    assert_eq!(
        *asked.lock().unwrap(),
        ["a"],
        "one read per item version, not one per frame"
    );

    open(vcx, "b");
    assert!(vcx.debug_bounds("bot-item-pane").is_some());
    assert!(vcx.debug_bounds("bot-item-workroom").is_none());
    assert_eq!(asked.lock().unwrap().len(), 1, "no worker, nothing to read");

    // Stepping on before the first answer is in: the two may arrive in either order.
    vcx.update(|window, cx| {
        for uid in ["c", "a"] {
            view.update(cx, |v, cx| v.open_home_item(uid.to_owned(), cx));
            window.draw(cx).clear(cx);
        }
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bot-item-workroom").is_some(),
        "a late answer for the item left behind must not take the open item's card"
    );
    assert!(vcx.debug_bounds("bot-item-link-chips").is_none());
    assert_eq!(asked.lock().unwrap().len(), 3, "both were read again");
}

/// An item krilld works on beside the bot's Home can be taken into it from the item's own page,
/// and one the Home holds can get work of its own. Where krilld could do neither, nothing offers it.
#[gpui::test]
fn open_item_moves_in_and_out_of_the_main_chat(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotEngineMode, BotItemLink, BotItemRerouteMode, BotItemRerouteResult, BotItemWorkroom,
        BotSessionKind, BotSessionLifecycle, BotWorkroomDetails,
    };

    use crate::i18n::catalog::{chat_work as work, daemon_notice as reasons};

    let mut lane = sample_item("bot-1", "a", 1, BotItemStatus::Working);
    lane.links.clear();
    let mut held = lane.clone();
    held.uid = "b".to_owned();
    held.links = vec![BotItemLink::Dispatch("disp-7".to_owned())];
    let mut done = lane.clone();
    (done.uid, done.status) = ("c".to_owned(), BotItemStatus::Done);
    let bot = sample_bot("bot-1", "PR Bot");
    let home = BotSessionSummary {
        session_id: SessionId(7),
        bot_id: bot.id.clone(),
        link_id: None,
        pid: 0,
        live: true,
        working: true,
        label: String::new(),
        created_at_ms: bot.created_at_ms,
        kind: BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: BotEngineMode::Structured,
        lifecycle: BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let mock = Arc::new(Mutex::new(MockState {
        bots: vec![bot],
        items: vec![lane.clone(), held, done],
        sessions: vec![home],
        ..MockState::default()
    }));
    // Whether item `a` runs as its own work, and why krilld leaves it as it is.
    let krilld = Arc::new(Mutex::new((true, None::<&str>)));
    let moves = Arc::new(Mutex::new(Vec::new()));
    let (inner, now, seen) = (make_mock_rpc(mock.clone()), krilld.clone(), moves.clone());
    let rpc: BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::GetBotItemWorkroom { .. } => {
            Ok(BotRpcResponse::BotItemWorkroom(Box::new(BotItemWorkroom {
                item: lane.clone(),
                workroom: BotWorkroomDetails {
                    can_stop: now.lock().unwrap().0,
                    ..Default::default()
                },
            })))
        }
        BotRpcRequest::RerouteBotItem { item_id, mode, .. } => {
            seen.lock().unwrap().push((item_id.clone(), *mode));
            let mut now = now.lock().unwrap();
            if now.1.is_none() {
                now.0 = *mode == BotItemRerouteMode::SplitParallel;
            }
            Ok(BotRpcResponse::BotItemRerouted(Box::new(
                BotItemRerouteResult {
                    item: lane.clone(),
                    rerouted: now.1.is_none(),
                    target_item_id: None,
                    reason: now.1.map(str::to_owned),
                },
            )))
        }
        req => inner(req),
    });
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(340.), px(900.)));
    vcx.run_until_parked();
    let open = |vcx: &mut VisualTestContext, uid: &str| {
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
                v.open_home_item(uid.to_owned(), cx);
            });
        });
        vcx.run_until_parked();
        let item = |v: &View| v.items.items.iter().find(|i| i.uid == uid).cloned();
        view.read_with(vcx, |v, _| v.move_of(&item(v).unwrap()))
    };
    // The status menu's row after the five statuses the item is not in.
    let press = |vcx: &mut VisualTestContext| {
        let status = vcx.debug_bounds("bot-item-status").unwrap();
        vcx.simulate_click(status.center(), Modifiers::default());
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down down down down down down enter");
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert!(v.error.is_none() && !v.items.busy);
            v.notice.clone().unwrap().to_string()
        })
    };
    let asked = |mode| ("a".to_owned(), mode);
    let (merge, split) = (
        BotItemRerouteMode::MergeInto,
        BotItemRerouteMode::SplitParallel,
    );

    assert_eq!(open(vcx, "a"), Some(merge));
    assert!(vcx.debug_bounds("bot-item-workroom").is_none());
    krilld.lock().unwrap().1 = Some("bot is paused");
    assert_eq!(press(vcx), reasons::TASK_BOT_PAUSED.get());
    krilld.lock().unwrap().1 = None;
    assert_eq!(press(vcx), work::MOVE_MERGED.get());
    assert_eq!(press(vcx), work::MOVE_WAS_SPLIT.get());
    assert_eq!(
        *moves.lock().unwrap(),
        [asked(merge), asked(merge), asked(split)]
    );

    assert_eq!(open(vcx, "b"), None, "its worker holds it");
    assert_eq!(open(vcx, "c"), None, "it is over");
    let lifecycle = BotSessionLifecycle::PtyTakeover;
    vcx.update(|_, cx| view.update(cx, |v, _| v.bot_sessions[0].lifecycle = lifecycle));
    assert_eq!(open(vcx, "a"), None, "a terminal has one turn at a time");
}

use crate::i18n::catalog::bots as text;

/// Orca's settings view: each root row opens its own page, the crumb names it, Back returns to
/// the list; Settings › Items reaches Home's Stale group.
#[gpui::test]
fn settings_rows_open_their_own_pages(cx: &mut TestAppContext) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Helper"));
    let mut old = sample_item("bot-1", "old", 1, BotItemStatus::NeedsYou);
    old.last_activity_at_ms = now - 6 * 24 * 3_600_000;
    mock.items.push(old);
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(340.), px(1400.)));
    vcx.run_until_parked();
    let bot = BotId::new("bot-1").unwrap();
    let show = |vcx: &mut VisualTestContext, tab: DetailTab| {
        vcx.update(|_, cx| view.update(cx, |v, cx| _ = v.show_in_panel(&bot, tab, cx)));
        vcx.run_until_parked();
    };
    let click = |vcx: &mut VisualTestContext, sel: &'static str| {
        let at = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        vcx.simulate_click(at.center(), Modifiers::default());
        vcx.run_until_parked();
    };
    // Five days by default: the six-day-old item is Stale.
    show(vcx, DetailTab::Items);
    assert!(vcx.debug_bounds("bot-home-group-stale").is_some());

    show(vcx, DetailTab::Settings);
    assert!(vcx.debug_bounds("bot-settings-root").is_some());
    for (row, page, title) in [
        (
            "bot-settings-agent",
            "bot-settings-agent-page",
            text::SV_AGENT_MODEL.get(),
        ),
        (
            "bot-settings-permissions",
            "bot-settings-permissions-page",
            text::SV_PERMISSIONS.get(),
        ),
        (
            "bot-settings-computer",
            "bot-settings-computer-page",
            text::SV_COMPUTER.get(),
        ),
        (
            "bot-settings-look-around-open",
            "bot-settings-look-around-page",
            text::SV_LOOK_AROUND.get(),
        ),
        (
            "bot-settings-memory-upkeep-open",
            "bot-settings-tidy-up-page",
            text::SV_MEMORY_UPKEEP.get(),
        ),
        (
            "bot-settings-soul",
            "bot-settings-soul-page",
            text::SV_SOUL.get(),
        ),
        (
            "bot-settings-memory",
            "bot-settings-memory-page",
            text::SV_MEMORY.get(),
        ),
        (
            "bot-settings-who-can-ask",
            "bot-settings-who-can-ask-page",
            text::SV_WHO_CAN_ASK.get(),
        ),
        (
            "bot-settings-tools",
            "bot-settings-tools-page",
            text::SV_TOOLS.get(),
        ),
        (
            "bot-settings-skills",
            "bot-settings-skills-page",
            text::SV_SKILLS.get(),
        ),
        (
            "bot-settings-sharing",
            "bot-settings-sharing-page",
            text::SV_SHARING.get(),
        ),
    ] {
        click(vcx, row);
        assert!(vcx.debug_bounds(page).is_some(), "{row} opens {page}");
        assert!(vcx.debug_bounds("bot-settings-root").is_none());
        vcx.update(|_, cx| assert_eq!(view.read(cx).settings_subpage(), Some(title)));
        vcx.update(|_, cx| view.update(cx, View::close_settings_subpage));
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("bot-settings-root").is_some(),
            "back from {page}"
        );
    }

    // Memory: What it knows, then History.
    click(vcx, "bot-settings-memory");
    click(vcx, "bot-memory-tab-history");
    vcx.update(|_, cx| assert!(view.read(cx).settings.memory_history_tab));
    vcx.update(|_, cx| view.update(cx, View::close_settings_subpage));
    vcx.run_until_parked();

    // Settings › Items › Never: nothing goes Stale on Home.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.update_settings_extras(
                bot.clone(),
                super::settings_root::Extras {
                    items_stale: Some(krill_proto::bots::BotItemsStale::Never),
                    ..Default::default()
                },
                cx,
            );
        });
    });
    vcx.run_until_parked();
    assert!(state.lock().unwrap().requests.iter().any(|r| matches!(
        r,
        BotRpcRequest::UpdateBotSettingsExtras {
            items_stale: Some(krill_proto::bots::BotItemsStale::Never),
            ..
        }
    )));
    show(vcx, DetailTab::Items);
    assert!(vcx.debug_bounds("bot-home-group-stale").is_none());
}

#[gpui::test]
fn import_dialog_supports_picture_picker_runs_on_copy_update_and_filter_threshold(
    cx: &mut TestAppContext,
) {
    let mut mock = MockState::default();
    let existing = sample_bot("imported-scout", "Scout Old");
    mock.bots.push(existing.clone());
    for i in 1..=11 {
        mock.candidates.push(ExternalBotCandidate {
            app: if i % 2 == 1 {
                ExternalBotSourceApp::OpenClaw
            } else {
                ExternalBotSourceApp::Hermes
            },
            agent: "claude".to_owned(),
            name: format!("Agent {i}"),
            path: format!("/tmp/external-bot-{i}"),
            soul_preview: Some(format!("External bot #{i}")),
        });
    }
    mock.imported_sources
        .push(("/tmp/external-bot-1".to_owned(), existing.id.clone()));

    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state.clone());
    let closed = Arc::new(Mutex::new(false));
    let closed_flag = closed.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &Close, _| {
            let _ = ev;
            *closed_flag.lock().unwrap() = true;
        })
        .detach();
    });

    vcx.update(|_, cx| view.update(cx, View::open_import));
    vcx.run_until_parked();

    // Candidate 1 was already imported (Update mode hides BotRunsOnPicker) and filter input appears past FILTER_FROM (10).
    assert!(vcx.debug_bounds("bots-import-view").is_some());
    assert!(vcx.debug_bounds("bot-import-filter").is_some());
    assert!(vcx.debug_bounds("bot-import-update").is_some());
    assert!(vcx.debug_bounds("import-bot-runs-on").is_none());

    // Typing a new name switches to Copy mode, revealing BotRunsOnPicker + "Create".
    vcx.simulate_input("Agent Copy");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-import-create").is_some());
    assert!(vcx.debug_bounds("import-bot-runs-on").is_some());
    let pic_btn = vcx.debug_bounds("import-bot-picture-btn").unwrap();
    vcx.simulate_click(pic_btn.center(), Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("import-bot-carousel").is_some());
    let ink = vcx.debug_bounds("import-bot-swatch-1f2126").unwrap();
    vcx.simulate_click(ink.center(), Modifiers::default());
    vcx.run_until_parked();
    vcx.simulate_click(pic_btn.center(), Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("import-bot-carousel").is_none());

    // Filter narrows the list below the scroll fold and reveals "Another app..." right away.
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            if let Some(filter) = &v.import_dialog.filter_input {
                filter.update(cx, |s, cx| s.set_value("Agent 11", window, cx));
            }
            cx.notify();
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-import-pick-Agent 11").is_some());
    assert!(vcx.debug_bounds("bot-import-pick-Agent 2").is_none());

    // Switching to "Another app..." goes to Export; first Escape returns to Pick; second closes.
    let other_app = vcx.debug_bounds("bot-import-other-app").unwrap();
    vcx.simulate_click(other_app.center(), Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-import-choose-folder").is_some());

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.import_dialog.folder = Some(std::path::PathBuf::from("/tmp/exported-helper"));
            v.import_dialog.typed = None;
            if let Some(inp) = &v.import_dialog.name_input {
                inp.update(cx, |s, cx| s.set_value("", window, cx));
            }
            cx.notify();
        });
    });
    vcx.run_until_parked();
    let suggestion = vcx
        .debug_bounds("bot-import-suggestion")
        .expect("export folder suggestion visible");
    vcx.simulate_click(suggestion.center(), Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert_eq!(
            view.read(cx).import_dialog.typed.as_deref(),
            Some("Exported helper")
        );
    });

    vcx.update(|_, cx| view.update(cx, View::handle_escape));
    vcx.run_until_parked();
    assert!(!*closed.lock().unwrap());
    assert_eq!(
        view.read_with(vcx, |v, _| v.import_dialog.view),
        super::import_dialog::ImportView::Pick
    );

    // Back in Pick (still filtered to "Agent 11"), submit creates an imported copy of the visible
    // filtered candidate `/tmp/external-bot-11` rather than the hidden `/tmp/external-bot-1` (`BOTS-5`).
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.import_dialog.typed = Some("Scout Two".to_owned());
            v.create_imported_bot(cx);
        });
    });
    vcx.run_until_parked();
    let reqs = state.lock().unwrap().requests.clone();
    assert!(reqs.iter().any(|r| matches!(
        r,
        BotRpcRequest::ImportExternalBotCopy { path, params, .. }
            if path == "/tmp/external-bot-11"
                && params.base.name == "Scout Two"
                && params.avatar_color.as_deref() == Some("#1f2126")
    )));
}

#[gpui::test]
fn new_bot_import_nudge_opens_import_and_dismisses_cleanly(cx: &mut TestAppContext) {
    use super::new_bot::{Event, HostChoice, NewBot};
    use crate::hosts::HostId;
    let temp_state =
        std::env::temp_dir().join(format!("krill-bots-nudge-test-{}", std::process::id()));
    std::fs::remove_dir_all(&temp_state).ok();
    std::fs::create_dir_all(&temp_state).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::settings::init_at(Some(temp_state.clone()), cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        crate::settings::edit(cx, |s| s.bot_import_nudge_dismissed = false);
    });
    let rpc = make_mock_rpc(Arc::default());
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Local,
                label: "My Mac".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let ev_ref = events.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&dialog, move |_, ev: &Event, _| {
            if matches!(ev, Event::OpenImport) {
                ev_ref.lock().unwrap().push("open_import".to_owned());
            }
        })
        .detach();
        dialog.update(cx, |d, cx| {
            d.set_nudge_candidates_for_test(
                &[ExternalBotCandidate {
                    app: ExternalBotSourceApp::OpenClaw,
                    agent: "claude".to_owned(),
                    name: "Claw".to_owned(),
                    path: "/tmp/openclaw-agent".to_owned(),
                    soul_preview: None,
                }],
                cx,
            );
        });
    });
    vcx.run_until_parked();

    let action = vcx
        .debug_bounds("new-bot-import-nudge-action")
        .expect("nudge action rendered");
    vcx.simulate_click(action.center(), Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(events.lock().unwrap().as_slice(), ["open_import"]);

    let dismiss = vcx
        .debug_bounds("new-bot-import-nudge-dismiss")
        .expect("nudge dismiss rendered");
    vcx.simulate_click(dismiss.center(), Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("new-bot-import-nudge").is_none());
    vcx.update(|_, cx| {
        assert!(crate::settings::current(cx).bot_import_nudge_dismissed);
        crate::settings::edit(cx, |s| s.bot_import_nudge_dismissed = false);
    });
    std::fs::remove_dir_all(&temp_state).ok();
}

#[gpui::test]
fn new_bot_proposal_fields_template_chips_and_avatar_gen_work(cx: &mut TestAppContext) {
    use super::avatar_gen::{
        AvatarAgentStatusKind, AvatarGenerationCapability, AvatarGenerationFailure,
        AvatarImageAgent, AvatarImageAgentStatus,
    };
    use super::new_bot::{HostChoice, NewBot};
    use super::picture_picker::{GenRunState, PictureFace};
    use crate::hosts::HostId;
    use krill_proto::bots::{BotProposal, HandedWorkspace};

    let state = Arc::new(Mutex::new(MockState::default()));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let proposal = BotProposal {
        name: "Release Marshal".to_owned(),
        purpose: "Coordinates releases and watches CI failures.".to_owned(),
        watches: Some("PRs labeled release".to_owned()),
        does: Some("Summarizes blockers".to_owned()),
        reports: Some("Daily in #release".to_owned()),
        automations: Vec::new(),
        template_id: None,
        mascot: Some("krill".to_owned()),
        worktrees: vec![HandedWorkspace {
            id: "wt-1".to_owned(),
            name: "bot-create-group".to_owned(),
        }],
    };
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new_with_proposal(
            vec![HostChoice {
                id: HostId::Local,
                label: "My Mac".into(),
                rpc: rpc.clone(),
            }],
            Vec::new(),
            None,
            Some(proposal),
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    for sel in [
        "new-bot-watches",
        "new-bot-does",
        "new-bot-reports",
        "new-bot-takes-over",
    ] {
        assert!(
            vcx.debug_bounds(sel).is_some(),
            "missing proposal field {sel}"
        );
    }

    // Verify AvatarGenerateFace capability + real-person safety guard.
    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.picture.set_capability_for_test(
                AvatarGenerationCapability {
                    agents: vec![AvatarImageAgentStatus {
                        agent: AvatarImageAgent::Codex,
                        status: AvatarAgentStatusKind::Ready,
                    }],
                },
                cx,
            );
            assert!(d.picture.faces().contains(&PictureFace::Generate));
            d.set_gen_description_for_test("portrait of a real person", window, cx);
            d.picture.start_generation(NewBot::picture_mut, cx);
            assert!(matches!(
                d.picture.gen_run,
                GenRunState::Error {
                    failure: AvatarGenerationFailure::RealPerson,
                    ..
                }
            ));
            d.submit(cx);
        });
    });
    vcx.run_until_parked();

    let reqs = state.lock().unwrap().requests.clone();
    assert!(reqs.iter().any(|r| matches!(
        r,
        BotRpcRequest::CreateBotV2(p)
            if p.base.name == "Release Marshal"
                && p.base.description.contains("Coordinates releases")
                && p.base.initial_soul.as_deref().is_some_and(|soul| {
                    soul.contains("Watches") && soul.contains("Does") && soul.contains("Reports")
                })
    )));

    // Also verify interactive template chips popover (`pr-review`).
    let tpl = krill_proto::bots::find_bot_template("pr-review").unwrap();
    let (tpl_dialog, vcx2) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Local,
                label: "My Mac".into(),
                rpc,
            }],
            Vec::new(),
            Some(tpl),
            window,
            cx,
        )
    });
    let _ = &tpl_dialog;
    vcx2.run_until_parked();
    assert!(vcx2.debug_bounds("new-bot-template-parts").is_some());
    let skills_chip = vcx2.debug_bounds("new-bot-chip-skills").unwrap();
    vcx2.simulate_click(skills_chip.center(), Modifiers::default());
    vcx2.run_until_parked();
    assert_eq!(tpl.skills, ["pr-review-checklist"]);
    assert!(
        vcx2.debug_bounds("new-bot-skill-switch-pr-review-checklist")
            .is_some()
    );
}

#[test]
fn settings_roundtrip_preserves_new_bot_nudge_and_avatar_agent() {
    let mut s = crate::settings::Settings::default();
    assert!(!s.bot_import_nudge_dismissed);
    assert_eq!(s.avatar_generation_agent, None);
    s.bot_import_nudge_dismissed = true;
    s.avatar_generation_agent = Some("codex".to_owned());
    let json = serde_json::to_string(&s).unwrap();
    let back: crate::settings::Settings = serde_json::from_str(&json).unwrap();
    assert!(back.bot_import_nudge_dismissed);
    assert_eq!(back.avatar_generation_agent.as_deref(), Some("codex"));
}

#[test]
fn agy_effort_options_and_alias_helpers_cover_all_cli_levels() {
    use super::rpc::{effort_label, effort_options_for_runtime, runtime_display_label};

    let agy_efforts = effort_options_for_runtime("agy");
    assert_eq!(agy_efforts, &["", "low", "medium", "high", "xhigh", "max"]);
    assert_eq!(effort_options_for_runtime("antigravity"), agy_efforts);
    assert_eq!(
        runtime_display_label("antigravity"),
        runtime_display_label("agy")
    );
    for level in ["", "low", "medium", "high", "xhigh", "very_high", "max"] {
        assert!(!effort_label(level).is_empty(), "missing label for {level}");
    }
    assert_eq!(effort_label("very_high"), effort_label("xhigh"));
    assert_eq!(effort_label("very-high"), effort_label("xhigh"));
    let (_, builtin_efforts) = crate::agent_models::builtin("agy");
    assert_eq!(builtin_efforts, &["low", "medium", "high", "xhigh", "max"]);
}

#[gpui::test]
fn new_bot_picker_supports_agy_effort_and_clears_effort_on_suffixed_model(cx: &mut TestAppContext) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;

    let state = Arc::new(Mutex::new(MockState::default()));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Local,
                label: "My Mac".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            d.set_runtime("agy", cx);
            assert!(
                d.setup().supports_effort(),
                "agy must support effort in picker"
            );
            d.set_effort(Some("xhigh".to_owned()), cx);
            assert_eq!(d.setup().effort.as_deref(), Some("xhigh"));
            d.set_model(Some("gemini-3.8-flash-low".to_owned()), cx);
            assert_eq!(d.setup().model.as_deref(), Some("gemini-3.8-flash-low"));
            assert_eq!(
                d.setup().effort,
                None,
                "selecting an effort-suffixed agy model must clear separate effort"
            );
        });
    });
}

#[gpui::test]
fn switching_bot_provider_in_settings_refreshes_models_and_clears_old_sessions(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotAgentModel, BotAgentModels};

    let mut mock = MockState::default();
    let mut bot = sample_bot("switch-bot", "Switch Bot");
    bot.agent_id = "claude".to_owned();
    bot.model = Some("opus".to_owned());
    bot.effort = Some("high".to_owned());
    let bot_id = bot.id.clone();
    mock.bots.push(bot);
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(55),
        bot_id: bot_id.clone(),
        link_id: None,
        pid: 1234,
        live: true,
        working: false,
        label: "Switch Bot".to_owned(),
        created_at_ms: 1_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    mock.agent_models.insert(
        "agy".to_owned(),
        BotAgentModels {
            models: vec![
                BotAgentModel {
                    id: "gemini-3.8-flash-low".to_owned(),
                    label: "Gemini 3.8 Flash (Low)".to_owned(),
                },
                BotAgentModel {
                    id: "gemini-4-neon-high".to_owned(),
                    label: "Gemini 4 Neon (High)".to_owned(),
                },
            ],
            reason: None,
        },
    );
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    let sessions_emitted = Arc::new(Mutex::new(Vec::<usize>::new()));
    let emitted_ref = sessions_emitted.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &super::SessionsChanged, _| {
            emitted_ref.lock().unwrap().push(ev.sessions.len());
        })
        .detach();
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_id, DetailTab::Settings, cx);
        });
    });
    vcx.run_until_parked();

    let params = krill_proto::bots::UpdateBotParams {
        agent_id: Some("agy".to_owned()),
        model: krill_proto::bots::FieldPatch::Clear,
        effort: krill_proto::bots::FieldPatch::Clear,
        ..super::settings_root::patch(&state.lock().unwrap().bots[0])
    };
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.patch_bot(params, cx));
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        let updated = v.selected_bot().unwrap();
        assert_eq!(updated.agent_id, "agy");
        assert_eq!(updated.model, None);
        assert_eq!(updated.effort, None);
        assert!(
            v.sessions_for_bot(&bot_id).is_empty(),
            "old provider sessions must be dropped from view state"
        );
        let (agent, models) = v.settings.agent_models.as_ref().expect("agy models loaded");
        assert_eq!(agent, "agy");
        assert_eq!(models.models.len(), 2);
        assert_eq!(models.models[0].id, "gemini-3.8-flash-low");
    });
    assert!(
        sessions_emitted.lock().unwrap().contains(&0),
        "SessionsChanged must emit cleared session map"
    );
}

#[test]
fn bot_refusal_text_and_automation_rows_surface_specific_reasons() {
    // Mirrors Orca `bot-presentation.test.ts` (#46838, #46892) and run-card refusal wording.
    use krill_proto::bots::{
        BotScheduleConfig, BotScheduleUpcoming, BotSessionRefusal, BotUpcoming,
    };

    let too_old = BotSessionRefusal::cli_too_old("hermes", "0.20.5", "0.23.0");
    let local_msg = super::rpc::bot_refusal_text(&too_old, Some("this computer"));
    assert!(local_msg.contains("Hermes"), "{local_msg}");
    assert!(local_msg.contains("0.20.5"), "{local_msg}");
    assert!(local_msg.contains("0.23.0"), "{local_msg}");

    // Paired server without a name must never be called "this computer".
    let remote_msg = super::rpc::bot_refusal_text(&too_old, None);
    assert!(remote_msg.contains("Hermes"), "{remote_msg}");
    assert!(
        !remote_msg.contains("this computer") && !remote_msg.contains("이 컴퓨터"),
        "{remote_msg}"
    );

    // call_checked_on promotes SessionRefused into a host-worded Err instead of generic text.
    let refused_rpc: super::rpc::BotRpcCall = Arc::new(move |_| {
        Ok(BotRpcResponse::SessionRefused(Box::new(
            BotSessionRefusal::cli_too_old("hermes", "0.20.5", "0.23.0"),
        )))
    });
    let err = super::rpc::call_checked_on(
        &refused_rpc,
        &BotRpcRequest::StartBotSession {
            bot_id: BotId::new("refused-bot").unwrap(),
            cwd: None,
            prompt: None,
        },
        Some("Mac Studio"),
    )
    .unwrap_err();
    assert!(err.contains("Hermes"), "{err}");
    assert!(err.contains("Mac Studio"), "{err}");
    assert!(err.contains("0.20.5"), "{err}");
    assert!(err.contains("0.23.0"), "{err}");

    // Schedule run cards carry `last_refusal` so Home Automation rows mark them failed with reason.
    let mut bot = sample_bot("sched-refused", "Nightly Bot");
    bot.schedules.push(BotScheduleConfig {
        id: "nightly".to_owned(),
        name: "Nightly triage".to_owned(),
        cron: "0 9 * * *".to_owned(),
        prompt: "Triage issues".to_owned(),
        enabled: true,
        timezone: None,
        once: false,
        run_at_ms: None,
        last_fired_ms: None,
    });
    let up = BotUpcoming {
        schedules: vec![BotScheduleUpcoming {
            id: "nightly".to_owned(),
            next_ms: Some(200_000),
            last_ms: None,
            running: false,
            last_error: Some(
                "Your Hermes CLI on this computer is 0.20.5. Chats need 0.23.0 or newer."
                    .to_owned(),
            ),
            last_refusal: Some(too_old),
        }],
        ..BotUpcoming::default()
    };
    let rows = super::home_upcoming::automation_rows_on(
        &bot,
        Some(&up),
        false,
        None,
        Some("Build Server"),
        100_000,
    );
    let sched_row = rows
        .iter()
        .find(|r| r.id == "nightly")
        .expect("schedule row");
    let failed = sched_row.failed.as_deref().expect("failed reason");
    assert!(failed.contains("Hermes"), "{failed}");
    assert!(failed.contains("Build Server"), "{failed}");
    assert!(failed.contains("0.20.5"), "{failed}");
    assert!(failed.contains("0.23.0"), "{failed}");
}

#[gpui::test]
fn u01_panel_soul_settings_syncs_input_when_switching_bots(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    let bot_a = sample_bot("bot-a", "Bot A");
    let bot_b = sample_bot("bot-b", "Bot B");
    let id_a = bot_a.id.clone();
    let id_b = bot_b.id.clone();
    mock.bots.push(bot_a);
    mock.bots.push(bot_b);
    mock.soul = "Soul of A".to_owned();
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(1040.), px(720.)));
    vcx.run_until_parked();

    // Open Bot A Settings > Soul so soul_input & memory_input are created.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&id_a, DetailTab::Settings, cx);
            v.settings.page = super::settings_root::SettingsPage::Soul;
            cx.notify();
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        let inp = v
            .soul_memory
            .soul_input
            .as_ref()
            .expect("soul input created");
        assert_eq!(inp.read(cx).value().as_ref(), "Soul of A");
    });

    // Switch to Bot B Settings > Soul: existing soul_input MUST sync to Bot B's SOUL.
    state.lock().unwrap().soul = "Soul of B".to_owned();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&id_b, DetailTab::Settings, cx);
            v.settings.page = super::settings_root::SettingsPage::Soul;
            cx.notify();
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        let inp = v
            .soul_memory
            .soul_input
            .as_ref()
            .expect("soul input reused");
        assert_eq!(
            inp.read(cx).value().as_ref(),
            "Soul of B",
            "switching bots in panel Settings > Soul must sync existing input to new bot's SOUL"
        );
    });
}

#[gpui::test]
fn u03_u04_group_panel_upsert_updates_backing_and_panel_return_reloads_single_bot(
    cx: &mut TestAppContext,
) {
    let mut mock = MockState::default();
    let bot_a = sample_bot("bot-a", "Bot A");
    let bot_b = sample_bot("bot-b", "Bot B");
    let id_a = bot_a.id.clone();
    let id_b = bot_b.id.clone();
    mock.bots.push(bot_a);
    mock.bots.push(bot_b);
    let item_a = sample_item("bot-a", "uid-a1", 1, BotItemStatus::NeedsYou);
    let item_b = sample_item("bot-b", "uid-b1", 2, BotItemStatus::Planned);
    mock.items.push(item_a.clone());
    mock.items.push(item_b.clone());
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&id_a, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    // Enter group panel covering both bot A and bot B.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-1", &[id_a.clone(), id_b.clone()], &[], cx);
        });
    });
    vcx.run_until_parked();

    // U-03: Upserting an updated item must update group_panel.all_items and NOT duplicate
    // bot_b's item into all_open_items under bot_a.
    let mut done_a = item_a;
    done_a.status = BotItemStatus::Done;
    done_a.version += 1;
    vcx.update(|_, cx| {
        view.update(cx, |v, _| {
            v.upsert_item(done_a.clone(), &id_a);
            let in_group = v
                .group_panel
                .all_items
                .iter()
                .find(|i| i.uid == "uid-a1")
                .expect("updated item in group backing");
            assert_eq!(in_group.status, BotItemStatus::Done);
            let b_copies = v
                .all_open_items
                .iter()
                .filter(|i| i.uid == "uid-b1")
                .count();
            assert_eq!(
                b_copies, 1,
                "sync_open_items_for_bot must not duplicate other bots' items"
            );
        });
    });

    // U-04: Returning to bot_a (same selected_bot_id!) must exit group panel and reload bot_a's
    // single-bot items so bot_b's item does not leak.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&id_a, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(!v.group_panel.active);
        assert!(
            v.items.items.iter().all(|i| i.owner_bot_id == id_a),
            "returning from group panel to same bot must not leak other bots' items"
        );
    });
}

#[gpui::test]
fn u16_u26_panel_open_import_emits_event_and_silent_mark_seen_sets_no_notice(
    cx: &mut TestAppContext,
) {
    let mut mock = MockState::default();
    let bot = sample_bot("bot-1", "Bot One");
    let bot_id = bot.id.clone();
    mock.bots.push(bot);
    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    let import_requested = Arc::new(Mutex::new(false));
    let flag = import_requested.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &super::RequestImport, _| {
            *flag.lock().unwrap() = true;
        })
        .detach();
        view.update(cx, |v, cx| {
            v.open_import(cx);
            assert_eq!(
                v.screen(),
                Screen::Detail,
                "Panel mode must not switch internal screen to Import"
            );
            v.mark_bot_items_opened_silently(bot_id.clone(), cx);
            assert!(
                !v.items.busy,
                "silent mark_bot_items_opened must not set items.busy"
            );
        });
    });
    vcx.run_until_parked();

    assert!(
        *import_requested.lock().unwrap(),
        "Panel mode open_import must emit RequestImport"
    );
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(
            v.notice.is_none(),
            "silent mark_bot_items_opened must not flash a Saved notice banner"
        );
    });
}

#[test]
fn u47_find_imported_bot_matches_direct_and_precomputed_canonical_without_fs() {
    let bot = sample_bot("imp-1", "Imported Bot");
    let sources = vec![("/real/path/agent".to_owned(), bot.id.clone())];
    assert_eq!(
        super::pickers::find_imported_bot(
            std::slice::from_ref(&bot),
            &sources,
            "/symlink/agent",
            Some("/real/path/agent"),
        )
        .map(|b| &b.id),
        Some(&bot.id)
    );
    assert!(
        super::pickers::find_imported_bot(
            std::slice::from_ref(&bot),
            &sources,
            "/symlink/agent",
            None,
        )
        .is_none()
    );
}

/// Commit 5 (`eefd93a3`): Bot Home and Group panels show the greyed 40px bot/group avatar above
/// folded groups when nothing needs attention and nothing is running, and hide it when paused.
#[gpui::test]
fn bot_home_and_group_all_clear_show_avatar_above_folded_groups_and_hide_when_paused(
    cx: &mut gpui::TestAppContext,
) {
    let mut bot = sample_bot("clear-bot", "Clear Bot");
    bot.avatar = Some("B1".into());
    let now = super::now_unix_ms();
    let planned = krill_proto::bots::BotItem {
        uid: "item-planned".into(),
        number: 1,
        owner_bot_id: bot.id.clone(),
        title: "Backlog cleanup".into(),
        description: None,
        done_means: None,
        status: BotItemStatus::Planned,
        snoozed_until_ms: None,
        close_note: None,
        closed_at_ms: None,
        links: Vec::new(),
        events: Vec::new(),
        version: 1,
        created_at_ms: now,
        updated_at_ms: now,
        last_activity_at_ms: now,
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot.clone()],
        items: vec![planned.clone()],
        ..MockState::default()
    }));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| {
        let mut v = View::with_rpc(rpc, None, cx).into_panel();
        v.bots = vec![bot.clone()];
        v.selected_bot_id = Some(bot.id.clone());
        v.items.set_items(vec![planned.clone()]);
        v
    });
    vcx.run_until_parked();

    // Orca `#47436`: All clear renders as a left-aligned single plain line without an avatar.
    let all_clear = vcx
        .debug_bounds("bot-home-all-clear")
        .expect("BotItemsAllClear should render when only Planned items exist");
    assert!(
        vcx.debug_bounds("bot-home-all-clear-avatar").is_none(),
        "AllClear must not render an avatar after Orca #47436"
    );
    let planned_header = vcx
        .debug_bounds("bot-home-group-planned")
        .expect("Planned group header");
    assert!(
        all_clear.top() < planned_header.top(),
        "AllClear must sit above folded groups: all_clear={:?} planned={:?}",
        all_clear.top(),
        planned_header.top()
    );

    // Pausing the bot hides AllClear.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.bots[0].paused = true;
            cx.notify();
        });
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bot-home-all-clear").is_none(),
        "Paused bot must not show AllClear"
    );

    // Group panel AllClear shows 40px group faces when active and hides when all members paused.
    let mut grp_item = planned.clone();
    grp_item.uid = "item-grp-planned".into();
    grp_item.description = Some("grp-clear".into());
    state.lock().unwrap().items = vec![grp_item.clone()];
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.bots[0].paused = false;
            v.group_panel.all_items = vec![grp_item];
            v.show_group_in_panel("grp-clear", &[bot.id.clone()], &[], cx);
            v.clear_group_filters(cx);
            cx.notify();
        });
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bot-group-all-clear").is_some(),
        "Group panel should render AllClear with default filters and only Planned items"
    );
    // Orca #47436: BotItemsAllClear is a single muted line with no 40px avatar cluster.
    assert!(
        vcx.debug_bounds("bot-group-all-clear-avatar").is_none(),
        "Group panel AllClear should not render a 40px avatar cluster"
    );
}

/// Commit 6 (`d6cc2684`): an agent's long asking comment above an open question is shown whole
/// while waiting, and regular/answered long comments clamp at 8 lines with a Show more toggle.
#[gpui::test]
fn waiting_question_comment_is_shown_whole_and_settled_comment_clamps(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::bots::{BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind};

    let bot = sample_bot("ask-bot", "Ask Bot");
    let long_body = (1..=14)
        .map(|i| format!("Line {i}: detailed explanation of the choice."))
        .collect::<Vec<_>>()
        .join("\n");
    let settled_comment = BotItemEvent {
        id: 1,
        item_uid: "item-ask".into(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: bot.id.clone(),
            session_id: None,
        },
        text: long_body.clone(),
        decisions: Vec::new(),
        created_at_ms: 1_000,
    };
    let asking_comment = BotItemEvent {
        id: 2,
        item_uid: "item-ask".into(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: bot.id.clone(),
            session_id: None,
        },
        text: long_body,
        decisions: vec![BotItemDecision {
            question: "Proceed with option A?".into(),
            options: vec!["Yes".into(), "No".into()],
            recommended: Some(0),
            multi: false,
        }],
        created_at_ms: 2_000,
    };
    let item = krill_proto::bots::BotItem {
        uid: "item-ask".into(),
        number: 7,
        owner_bot_id: bot.id.clone(),
        title: "Choose migration strategy".into(),
        description: None,
        done_means: None,
        status: BotItemStatus::NeedsYou,
        snoozed_until_ms: None,
        close_note: None,
        closed_at_ms: None,
        links: Vec::new(),
        events: vec![settled_comment, asking_comment],
        version: 1,
        created_at_ms: 1_000,
        updated_at_ms: 2_000,
        last_activity_at_ms: 2_000,
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot.clone()],
        items: vec![item.clone()],
        ..MockState::default()
    }));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (_view, vcx) = cx.add_window_view(|_, cx| {
        let mut v = View::with_rpc(rpc, None, cx).into_panel();
        v.bots = vec![bot.clone()];
        v.selected_bot_id = Some(bot.id.clone());
        v.items.set_items(vec![item.clone()]);
        v.open_home_item(item.uid.clone(), cx);
        v
    });
    vcx.run_until_parked();

    // Event 2 (waiting open question) is rendered whole with NO Show more toggle.
    assert!(
        vcx.debug_bounds("bot-item-comment-whole").is_some(),
        "Waiting question comment must render whole"
    );
    assert!(
        vcx.debug_bounds("bot-item-comment-toggle-2").is_none(),
        "Waiting question comment must not have a clamp toggle"
    );
    // Event 1 (settled long comment) IS clamped at 8 lines with a toggle button.
    let clamped = vcx
        .debug_bounds("bot-item-comment-clamped")
        .expect("Settled long comment must clamp");
    assert!(
        clamped.size.height <= px(154.),
        "Clamped comment height should be capped around 152px, got {:?}",
        clamped.size.height
    );
    let toggle = vcx
        .debug_bounds("bot-item-comment-toggle-1")
        .expect("Settled long comment should have Show more toggle");
    vcx.simulate_click(toggle.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bot-item-comment-clamped").is_none(),
        "Clicking Show more must unclamp the settled comment"
    );
}

/// Commit 7 (`22927c89`): Create stays enabled on New bot, reveals inline validation on empty
/// submit without calling `CreateBotV2`, clears error when typed, and waits while a picture loads.
#[gpui::test]
fn new_bot_keeps_create_available_and_validates_inline(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let state = Arc::new(Mutex::new(MockState::default()));
    let rpc = make_mock_rpc(state.clone());
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        super::new_bot::NewBot::new(
            vec![super::new_bot::HostChoice {
                id: crate::hosts::HostId::Local,
                label: "This Mac".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    // No error before first submit attempt.
    assert!(vcx.debug_bounds("new-bot-name-error").is_none());

    // Clicking Create on an empty form shows inline "Add a name" without sending CreateBotV2.
    let create_btn = vcx
        .debug_bounds("new-bot-create")
        .expect("Create button must be rendered");
    vcx.simulate_click(create_btn.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| dialog.read(cx).is_submitted()));
    assert!(
        vcx.debug_bounds("new-bot-name-error").is_some(),
        "Empty submit must display inline Add a name error"
    );
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .all(|r| !matches!(r, BotRpcRequest::CreateBotV2(_))),
        "Invalid submit must not call CreateBotV2"
    );

    // Typing a name clears the inline error and allows Create to succeed.
    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.set_name_for_test("Scout", window, cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("new-bot-name-error").is_none(),
        "Typing a name must clear the inline error"
    );

    let create_btn = vcx.debug_bounds("new-bot-create").expect("Create button");
    vcx.simulate_click(create_btn.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::CreateBotV2(p) if p.base.name == "Scout")),
        "Valid submit must call CreateBotV2 with the entered name"
    );
}

#[gpui::test]
fn s2_05_group_panel_dedups_in_flight_and_blocks_error_retry_storm(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let state = Arc::new(Mutex::new(MockState::default()));
    {
        let mut st = state.lock().unwrap();
        st.bots.push(sample_bot("alice", "Alice"));
        st.items
            .push(sample_item("alice", "item-1", 1, BotItemStatus::NeedsYou));
    }
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.run_until_parked();

    let alice = BotId::new("alice").unwrap();
    // Clear initial reload requests so we only count group-panel ListItems calls.
    state.lock().unwrap().requests.clear();

    // Repeated show_group_in_panel calls before the first RPC settles must issue only 1 ListItems.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-1", std::slice::from_ref(&alice), &[], cx);
            v.show_group_in_panel("grp-1", std::slice::from_ref(&alice), &[], cx);
            v.show_group_in_panel("grp-1", std::slice::from_ref(&alice), &[], cx);
        });
    });
    vcx.run_until_parked();
    let count_ok = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| {
            matches!(
                r,
                BotRpcRequest::ListItems {
                    bot_id: None,
                    include_closed: true
                }
            )
        })
        .count();
    assert_eq!(
        count_ok, 1,
        "repeated renders must not fire duplicate ListItems RPCs while loading or after success"
    );

    // On error, repeated show_group_in_panel calls must NOT cause an infinite retry storm.
    {
        let mut st = state.lock().unwrap();
        st.requests.clear();
        st.fail_list_items = Some("daemon busy".into());
    }
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-err", std::slice::from_ref(&alice), &[], cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-err", std::slice::from_ref(&alice), &[], cx);
            v.show_group_in_panel("grp-err", std::slice::from_ref(&alice), &[], cx);
        });
    });
    vcx.run_until_parked();
    let count_err = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| {
            matches!(
                r,
                BotRpcRequest::ListItems {
                    bot_id: None,
                    include_closed: true
                }
            )
        })
        .count();
    assert_eq!(
        count_err, 1,
        "failed group ListItems must not re-fire on subsequent renders"
    );

    // Explicit retry clears the failed guard and issues one fresh attempt.
    state.lock().unwrap().fail_list_items = None;
    vcx.update(|_, cx| {
        view.update(cx, View::retry_group_panel_items);
    });
    vcx.run_until_parked();
    let count_after_retry = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| {
            matches!(
                r,
                BotRpcRequest::ListItems {
                    bot_id: None,
                    include_closed: true
                }
            )
        })
        .count();
    assert_eq!(
        count_after_retry, 2,
        "explicit retry must issue one new RPC"
    );
}

#[gpui::test]
fn s2_10_clear_bot_avatar_emits_badge_changed(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let state = Arc::new(Mutex::new(MockState::default()));
    {
        let mut st = state.lock().unwrap();
        let mut bot = sample_bot("alice", "Alice");
        bot.avatar = Some("avatar.png".into());
        st.bots.push(bot);
    }
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.run_until_parked();

    let badges = Arc::new(Mutex::new(0usize));
    let badges_sub = badges.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &BadgeChanged, _| {
            *badges_sub.lock().unwrap() += 1;
        })
        .detach();
    });

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.clear_bot_avatar(BotId::new("alice").unwrap(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        *badges.lock().unwrap() >= 1,
        "clearing bot avatar must emit BadgeChanged immediately"
    );
}

#[gpui::test]
fn ub10_group_panel_avoids_list_items_storm_and_retries_on_refresh(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot_a = sample_bot("alpha", "Alpha");
    let bot_b = sample_bot("beta", "Beta");
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        fail_list_items: Some("simulated daemon outage".to_owned()),
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();
    state.lock().unwrap().requests.clear();

    let members = vec![bot_a.id.clone(), bot_b.id.clone()];
    let threads = vec!["thr-1".to_owned()];

    // Calling show_group_in_panel repeatedly while in-flight must only dispatch one ListItems.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-1", &members, &threads, cx);
            v.show_group_in_panel("grp-1", &members, &threads, cx);
            v.show_group_in_panel("grp-1", &members, &threads, cx);
        });
    });
    vcx.run_until_parked();
    let count_after_error = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| {
            matches!(
                r,
                BotRpcRequest::ListItems {
                    bot_id: None,
                    include_closed: true
                }
            )
        })
        .count();
    assert_eq!(
        count_after_error, 1,
        "in-flight dedup must avoid spawning redundant ListItems RPCs"
    );

    // Subsequent renders after failure must not storm-retry until manual retry / stale refresh.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-1", &members, &threads, cx);
            v.show_group_in_panel("grp-1", &members, &threads, cx);
        });
    });
    vcx.run_until_parked();
    let count_still_failed = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| {
            matches!(
                r,
                BotRpcRequest::ListItems {
                    bot_id: None,
                    include_closed: true
                }
            )
        })
        .count();
    assert_eq!(
        count_still_failed, 1,
        "failed group load must not re-fire ListItems on subsequent frames"
    );

    // Explicit retry refreshes items once daemon recovers.
    {
        let mut st = state.lock().unwrap();
        st.fail_list_items = None;
        st.items
            .push(sample_item("alpha", "u-grp-1", 1, BotItemStatus::NeedsYou));
    }
    vcx.update(|_, cx| {
        view.update(cx, View::retry_group_panel_items);
    });
    vcx.run_until_parked();
    let loaded_uids: Vec<String> = vcx.update(|_, cx| {
        view.read(cx)
            .group_panel
            .all_items
            .iter()
            .map(|i| i.uid.clone())
            .collect()
    });
    assert_eq!(loaded_uids, vec!["u-grp-1".to_owned()]);
}

#[gpui::test]
fn ub13_panel_show_in_panel_guards_unsaved_soul_and_respects_cancel(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot_a = sample_bot("alpha", "Alpha");
    let bot_b = sample_bot("beta", "Beta");
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        soul: "original soul".to_owned(),
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    // Open Bot A Settings > Soul, wait for initial GetSoul load, then introduce an unsaved edit.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            assert!(v.show_in_panel(&bot_a.id, DetailTab::Settings, cx));
            v.settings.page = super::settings_root::SettingsPage::Soul;
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let input = cx.new(|cx| {
                let mut s = gpui_component::input::TextareaState::new(window, cx);
                s.set_value("unsaved soul edit", window, cx);
                s
            });
            v.soul_memory.soul_input = Some(input);
        });
    });
    vcx.run_until_parked();

    // Attempting to switch panel to Bot B must NOT clobber detail_tab or settings.page.
    let switched = vcx
        .update(|_, cx| view.update(cx, |v, cx| v.show_in_panel(&bot_b.id, DetailTab::Items, cx)));
    assert!(!switched);
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.selected_bot_id(), Some(&bot_a.id));
        assert_eq!(v.detail_tab(), DetailTab::Settings);
        assert_eq!(v.settings.page, super::settings_root::SettingsPage::Soul);
        assert_eq!(v.pending_switch_bot, Some(bot_b.id.clone()));
        assert!(v.is_panel_switch_blocked(&bot_b.id, cx));
    });

    // Clicking Cancel ("Stay") declines switching to Bot B without re-opening the banner.
    vcx.update(|_, cx| {
        view.update(cx, View::handle_escape);
    });
    let switched_again = vcx
        .update(|_, cx| view.update(cx, |v, cx| v.show_in_panel(&bot_b.id, DetailTab::Items, cx)));
    assert!(!switched_again);
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.pending_switch_bot, None);
        assert!(v.is_panel_switch_blocked(&bot_b.id, cx));
        assert_eq!(v.detail_tab(), DetailTab::Settings);
        assert_eq!(v.settings.page, super::settings_root::SettingsPage::Soul);
    });
}

#[gpui::test]
fn ub28_confirm_select_bot_clears_stale_items_and_preserves_open_items_on_error(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot_a = sample_bot("alpha", "Alpha");
    let bot_b = sample_bot("beta", "Beta");
    let item_a = sample_item("alpha", "item-a", 1, BotItemStatus::NeedsYou);
    let item_b = sample_item("beta", "item-b", 2, BotItemStatus::NeedsYou);
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        items: vec![item_a.clone(), item_b.clone()],
        suggestions: vec![BotSuggestion {
            id: "sug-a".to_owned(),
            bot_id: bot_a.id.clone(),
            title: "Alpha suggestion".to_owned(),
            why: "Reason".to_owned(),
            ask: "Ask".to_owned(),
            source: None,
            link: None,
            created_at_ms: 1_000,
            dismissed: false,
        }],
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.selected_bot_id(), Some(&bot_a.id));
        assert_eq!(v.items.items.len(), 1);
        assert_eq!(v.soul_memory.suggestions.len(), 1);
        assert_eq!(v.all_open_items.len(), 2);
    });

    // Simulate ListItems failure when switching to Bot B.
    state.lock().unwrap().fail_list_items = Some("temporary error".to_owned());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.confirm_select_bot(bot_b.id.clone(), cx));
        // Immediately cleared before RPC finishes (no stale Bot A items/suggestions).
        let v = view.read(cx);
        assert!(v.items.items.is_empty());
        assert!(v.soul_memory.suggestions.is_empty());
    });
    vcx.run_until_parked();

    // After ListItems error, Bot B's open item in all_open_items must NOT be wiped.
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(
            v.all_open_items.iter().any(|i| i.owner_bot_id == bot_b.id),
            "ListItems failure must not wipe Bot B from all_open_items"
        );
    });
}

#[gpui::test]
fn ub35_returning_to_home_or_switching_bots_resets_seen_marks(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot_a = sample_bot("alpha", "Alpha");
    let bot_b = sample_bot("beta", "Beta");
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    // Seed seen marks on Bot A and switch to Settings then back to Items.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_a.id, DetailTab::Items, cx);
            v.items.seen_at_open.insert(bot_a.id.clone(), 500);
            v.items.up_next_seen_at_open.insert(bot_a.id.clone(), 500);
            v.show_in_panel(&bot_a.id, DetailTab::Settings, cx);
            v.show_in_panel(&bot_a.id, DetailTab::Items, cx);
            assert!(!v.items.seen_at_open.contains_key(&bot_a.id));
            assert!(!v.items.up_next_seen_at_open.contains_key(&bot_a.id));

            // Now seed Bot B seen marks while on Bot A Items and switch directly to Bot B Items.
            v.items.seen_at_open.insert(bot_b.id.clone(), 700);
            v.items.up_next_seen_at_open.insert(bot_b.id.clone(), 700);
            v.show_in_panel(&bot_b.id, DetailTab::Items, cx);
            assert!(!v.items.seen_at_open.contains_key(&bot_b.id));
            assert!(!v.items.up_next_seen_at_open.contains_key(&bot_b.id));
        });
    });
}

#[test]
fn rs02_sanitize_http_url_restricts_schemes_and_encodes_non_ascii() {
    // Rejects dangerous/non-HTTP schemes (file, javascript, mailto, custom, http-prefixed).
    assert_eq!(super::sanitize_http_url("file:///etc/passwd"), None);
    assert_eq!(super::sanitize_http_url("javascript:alert(1)"), None);
    assert_eq!(super::sanitize_http_url("mailto:user@example.com"), None);
    assert_eq!(super::sanitize_http_url("http-evil:payload"), None);
    assert_eq!(super::sanitize_http_url("https://example.com/a b"), None);

    // Percent-encodes Korean/non-ASCII URLs so macOS NSURL::initWithString: accepts them.
    let encoded = super::sanitize_http_url("https://example.com/문서/한글?q=테스트")
        .expect("Korean HTTPS URL should sanitize cleanly");
    assert!(encoded.starts_with("https://example.com/"));
    assert!(
        encoded.is_ascii(),
        "sanitized URL must be pure ASCII for NSURL: {encoded}"
    );
    assert!(encoded.contains("%EB%AC%B8%EC%84%9C"));

    // Preserves clean ASCII HTTP/HTTPS URLs.
    assert_eq!(
        super::sanitize_http_url("https://github.com/acme/repo/pull/42").as_deref(),
        Some("https://github.com/acme/repo/pull/42")
    );
}

#[gpui::test]
fn r3a05_bot_panel_inputs_ignore_secondary_and_shift_enter(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot = sample_bot("alpha", "Alpha");
    let mut item = sample_item("alpha", "item-1", 1, BotItemStatus::NeedsYou);
    item.events.push(BotItemEvent {
        id: 2,
        item_uid: "item-1".to_owned(),
        kind: BotItemEventKind::Status,
        actor: BotItemActor::Bot {
            bot_id: bot.id.clone(),
            session_id: None,
        },
        text: "status -> needs_you".to_owned(),
        decisions: vec![BotItemDecision {
            question: "Target env?".to_owned(),
            options: vec!["Staging".to_owned(), "Prod".to_owned()],
            recommended: Some(0),
            multi: false,
        }],
        created_at_ms: 1_700_000_001_000,
    });
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot.clone()],
        items: vec![item],
        memory: "- 2026-11-23 Existing fact\n".to_owned(),
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot.id, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    // Ensure all non-modal Bot Panel inputs exist by touching each section.
    let (title_inp, desc_inp, comment_inp, link_inp, decision_inp, mem_add_inp, look_inp, pair_inp) =
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                assert!(!v.items.items.is_empty());
                v.items.open_uid = Some("item-1".to_owned());
                v.ensure_per_item_inputs("item-1", window, cx);
                // Trigger Items composer + decision input + memory + look focus + pairing inputs.
                let _ = v.render_items_tab(&bot, crate::ui::palette(cx), window, cx);
                v.settings.page = super::settings_root::SettingsPage::Memory;
                let _ = v.render_settings_tab(&bot, crate::ui::palette(cx), window, cx);
                v.settings.page = super::settings_root::SettingsPage::LookAround;
                let _ = v.render_settings_tab(&bot, crate::ui::palette(cx), window, cx);
                v.settings.page = super::settings_root::SettingsPage::WhoCanAsk;
                let _ = v.render_settings_tab(&bot, crate::ui::palette(cx), window, cx);

                let title_inp = v.items.new_title_input.clone();
                let desc_inp = v.items.new_desc_input.clone();
                let comment_inp = v.items.comment_inputs.get("item-1").cloned();
                let link_inp = v.items.link_inputs.get("item-1").cloned();
                let decision_inp = v.items.decision_inputs.values().next().cloned();
                let mem_add_inp = v.settings.memory_add_input.clone();
                let look_inp = v.settings.look_focus_input.clone();
                let pair_inp = v.connectors.pairing_code_input.clone();

                for (inp, val) in [
                    (&title_inp, "New Task"),
                    (&desc_inp, "Task desc"),
                    (&link_inp, "https://example.com"),
                    (&decision_inp, "Staging"),
                    (&mem_add_inp, "New fact"),
                    (&look_inp, "Watch CI"),
                    (&pair_inp, "PAIR-1234"),
                ] {
                    if let Some(ent) = inp {
                        let owned = val.to_owned();
                        ent.update(cx, |s, cx| s.set_value(owned, window, cx));
                    }
                }
                if let Some(ent) = &comment_inp {
                    ent.update(cx, |s, cx| {
                        s.set_value("Comment body".to_owned(), window, cx);
                    });
                }
                (
                    title_inp,
                    desc_inp,
                    comment_inp,
                    link_inp,
                    decision_inp,
                    mem_add_inp,
                    look_inp,
                    pair_inp,
                )
            })
        });
    vcx.run_until_parked();

    // Verify we actually mounted every expected input.
    assert!(title_inp.is_some());
    assert!(desc_inp.is_some());
    assert!(comment_inp.is_some());
    assert!(link_inp.is_some());
    assert!(decision_inp.is_some());
    assert!(mem_add_inp.is_some());
    assert!(look_inp.is_some());
    assert!(pair_inp.is_some());

    // Clear initial read RPCs, then fire PressEnter with secondary=true/shift=true on every mounted input.
    state.lock().unwrap().requests.clear();
    vcx.update(|_, cx| {
        for inp in [
            &title_inp,
            &desc_inp,
            &link_inp,
            &decision_inp,
            &mem_add_inp,
            &look_inp,
            &pair_inp,
        ]
        .into_iter()
        .flatten()
        {
            for (secondary, shift) in [(true, true), (true, false), (false, true)] {
                inp.update(cx, |_, cx| {
                    cx.emit(gpui_component::input::InputEvent::PressEnter { secondary, shift });
                });
            }
        }
        if let Some(ent) = &comment_inp {
            for (secondary, shift) in [(true, true), (true, false), (false, true)] {
                ent.update(cx, |_, cx| {
                    cx.emit(gpui_component::input::InputEvent::PressEnter { secondary, shift });
                });
            }
        }
    });
    vcx.run_until_parked();

    assert!(
        state.lock().unwrap().requests.is_empty(),
        "modified PressEnter (Cmd+Shift+Enter / Cmd+Enter / Shift+Enter) must not trigger any mutating RPC: {:?}",
        state.lock().unwrap().requests
    );

    // Plain PressEnter on look_focus_input still submits UpdateBot as expected.
    if let Some(inp) = &look_inp {
        vcx.update(|_, cx| {
            inp.update(cx, |_, cx| {
                cx.emit(gpui_component::input::InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                });
            });
        });
        vcx.run_until_parked();
        assert!(
            state
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|r| matches!(r, BotRpcRequest::UpdateBot(_))),
            "plain PressEnter on look_focus_input should submit UpdateBot"
        );
    }
}

#[gpui::test]
fn perf_bench_bot_panel_open_and_switch(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let mut bot_a = sample_bot("alpha", "Alpha");
    bot_a.avatar = Some(super::avatar::UPLOAD_AVATAR.to_owned());
    bot_a.connectors.composio.enabled = true;
    let mut bot_b = sample_bot("beta", "Beta");
    bot_b.avatar = Some(super::avatar::UPLOAD_AVATAR.to_owned());
    bot_b.connectors.composio.enabled = true;
    let item_a = sample_item("alpha", "item-a", 1, BotItemStatus::NeedsYou);
    let item_b = sample_item("beta", "item-b", 2, BotItemStatus::NeedsYou);
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        items: vec![item_a, item_b],
        soul: "Original soul".to_owned(),
        memory: "Original memory".to_owned(),
        suggestions: vec![
            BotSuggestion {
                id: "sug-a".to_owned(),
                bot_id: bot_a.id.clone(),
                title: "Alpha suggestion".to_owned(),
                why: "Reason".to_owned(),
                ask: "Ask".to_owned(),
                source: None,
                link: None,
                created_at_ms: 1_000,
                dismissed: false,
            },
            BotSuggestion {
                id: "sug-b".to_owned(),
                bot_id: bot_b.id.clone(),
                title: "Beta suggestion".to_owned(),
                why: "Reason".to_owned(),
                ask: "Ask".to_owned(),
                source: None,
                link: None,
                created_at_ms: 2_000,
                dismissed: false,
            },
        ],
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());
    // Simulate first bot panel open: View::with_rpc().into_panel() followed immediately by show_in_panel
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_a.id, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();
    let first_open_rpcs = state.lock().unwrap().requests.len();
    state.lock().unwrap().requests.clear();

    // Switch to Bot B
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_b.id, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();
    let switch_to_b_reqs = state.lock().unwrap().requests.clone();
    let switch_to_b_rpcs = switch_to_b_reqs.len();
    assert!(
        !switch_to_b_reqs.iter().any(|r| matches!(
            r,
            BotRpcRequest::GetSoul { .. }
                | BotRpcRequest::GetMemory { .. }
                | BotRpcRequest::GetMemoryHistory { .. }
                | BotRpcRequest::GetMemoryTidyStatus { .. }
                | BotRpcRequest::ListMemoryTopics { .. }
                | BotRpcRequest::GetDefaultTrackerBots
                | BotRpcRequest::ListComposioConnections { .. }
                | BotRpcRequest::ToolRelayStatus
        )),
        "Home-tab bot switch must not fetch Soul/Memory/Connectors/Tools RPCs: {switch_to_b_reqs:?}"
    );
    state.lock().unwrap().requests.clear();

    // Switch back to Bot A (check immediate SWR hydration BEFORE run_until_parked!)
    let (immediate_items, immediate_suggestions) = vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.hydrate_cached_items(&bot_a.id, cx);
            v.show_in_panel(&bot_a.id, DetailTab::Items, cx);
        });
        let v = view.read(cx);
        (v.items.items.len(), v.soul_memory.suggestions.len())
    });
    vcx.run_until_parked();
    let switch_back_a_rpcs = state.lock().unwrap().requests.len();
    eprintln!(
        "[BENCH] bot_panel: first_open_rpcs={first_open_rpcs}, switch_to_b_rpcs={switch_to_b_rpcs}, switch_back_a_rpcs={switch_back_a_rpcs}, immediate_items_on_back={immediate_items}, immediate_suggestions_on_back={immediate_suggestions}"
    );
    assert!(
        first_open_rpcs <= 12,
        "expected deduplicated first panel open <= 12 RPCs, got {first_open_rpcs}"
    );
    assert!(
        switch_to_b_rpcs <= 6,
        "expected Home-scoped bot switch <= 6 RPCs, got {switch_to_b_rpcs}"
    );
    assert!(
        switch_back_a_rpcs <= 5,
        "expected cached switch back <= 5 RPCs, got {switch_back_a_rpcs}"
    );
    assert_eq!(
        immediate_items, 1,
        "switching back to a visited bot must immediately show cached items before RPC completes"
    );
    assert_eq!(
        immediate_suggestions, 1,
        "switching back to a visited bot must immediately show cached suggestions before RPC completes"
    );

    // Lazy tab scopes: entering SoulMemory and Connectors fetches their data on demand.
    state.lock().unwrap().requests.clear();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.set_detail_tab(DetailTab::SoulMemory, cx));
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.soul_memory.soul_loaded, "Original soul");
        assert_eq!(v.soul_memory.memory_loaded, "Original memory");
    });
    let soul_reqs = state.lock().unwrap().requests.clone();
    assert!(
        soul_reqs
            .iter()
            .any(|r| matches!(r, BotRpcRequest::GetSoul { .. })),
        "switching to SoulMemory tab must lazily fetch GetSoul"
    );
}

#[gpui::test]
fn modified_enter_does_not_submit_inline_rename_or_bot_dialogs(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot = sample_bot("alpha", "Alpha");
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot.clone()],
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());

    // 1. Inline bot rename in settings_root.rs & Import dialog in import_dialog.rs
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc.clone(), None, cx));
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.start_inline_name_edit(&bot, window, cx);
            v.open_import(cx);
            v.ensure_import_dialog_inputs(window, cx);
            if let Some(inp) = v.import_dialog.name_input.clone() {
                inp.update(cx, |s, cx| s.set_value("Imported Bot", window, cx));
            }
        });
    });
    vcx.run_until_parked();
    state.lock().unwrap().requests.clear();
    vcx.update(|_, cx| {
        let (inline_inp, import_inp) = view.read_with(cx, |v, _| {
            (
                v.settings.inline_name_input.clone().unwrap(),
                v.import_dialog.name_input.clone().unwrap(),
            )
        });
        for inp in [&inline_inp, &import_inp] {
            for (secondary, shift) in [(true, true), (true, false), (false, true)] {
                inp.update(cx, |_, cx| {
                    cx.emit(gpui_component::input::InputEvent::PressEnter { secondary, shift });
                });
            }
        }
    });
    vcx.run_until_parked();
    assert!(
        state.lock().unwrap().requests.is_empty(),
        "modified PressEnter must not submit inline rename or import dialog: {:?}",
        state.lock().unwrap().requests
    );
    vcx.read_entity(&view, |v, _| {
        assert!(v.settings.inline_name_editing);
        assert_eq!(v.screen, Screen::Import);
    });

    // 2. NewBot name input (new_bot.rs)
    let submitted_new = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let submitted_new_c = submitted_new.clone();
    let rpc_new = rpc.clone();
    let (nb, nb_vcx) = cx.add_window_view(|window, cx| {
        super::new_bot::NewBot::new(
            vec![super::new_bot::HostChoice {
                id: crate::hosts::HostId::Local,
                label: "My Mac".into(),
                rpc: rpc_new,
            }],
            vec![],
            None,
            window,
            cx,
        )
    });
    nb_vcx.update(|window, cx| {
        cx.subscribe(&nb, move |_, ev: &super::new_bot::Event, _| {
            if matches!(ev, super::new_bot::Event::Created { .. }) {
                submitted_new_c.store(true, std::sync::atomic::Ordering::Release);
            }
        })
        .detach();
        nb.update(cx, |d, cx| {
            d.name
                .update(cx, |s, cx| s.set_value("Partial Bot", window, cx));
        });
    });
    state.lock().unwrap().requests.clear();
    nb_vcx.update(|_, cx| {
        let inp = nb.read(cx).name.clone();
        for (secondary, shift) in [(true, true), (true, false), (false, true)] {
            inp.update(cx, |_, cx| {
                cx.emit(gpui_component::input::InputEvent::PressEnter { secondary, shift });
            });
        }
    });
    nb_vcx.run_until_parked();
    assert!(state.lock().unwrap().requests.is_empty());
    assert!(!submitted_new.load(std::sync::atomic::Ordering::Acquire));

    // 3. GroupDialog name input (group_dialog.rs)
    let submitted_grp = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let submitted_grp_c = submitted_grp.clone();
    let sidebar_bots = sidebar_snapshot(std::slice::from_ref(&bot), &[], &[], &[]).bots;
    let (gd, gd_vcx) = cx.add_window_view(|window, cx| {
        super::group_dialog::BotGroupMembersDialog::new_group(
            sidebar_bots,
            std::collections::HashMap::new(),
            window,
            cx,
        )
    });
    gd_vcx.update(|window, cx| {
        cx.subscribe(&gd, move |_, ev: &super::group_dialog::Event, _| {
            if !matches!(ev, super::group_dialog::Event::Close) {
                submitted_grp_c.store(true, std::sync::atomic::Ordering::Release);
            }
        })
        .detach();
        gd.update(cx, |d, cx| {
            d.name_input
                .update(cx, |s, cx| s.set_value("My Group", window, cx));
        });
    });
    gd_vcx.update(|_, cx| {
        let inp = gd.read(cx).name_input.clone();
        for (secondary, shift) in [(true, true), (true, false), (false, true)] {
            inp.update(cx, |_, cx| {
                cx.emit(gpui_component::input::InputEvent::PressEnter { secondary, shift });
            });
        }
    });
    gd_vcx.run_until_parked();
    assert!(!submitted_grp.load(std::sync::atomic::Ordering::Acquire));

    // 4. Templates search input (templates.rs)
    let picked_tpl = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let picked_tpl_c = picked_tpl.clone();
    let (tpl, tpl_vcx) = cx.add_window_view(super::templates::Templates::new);
    tpl_vcx.update(|_, cx| {
        cx.subscribe(&tpl, move |_, ev: &super::templates::Event, _| {
            if matches!(ev, super::templates::Event::Use(_)) {
                picked_tpl_c.store(true, std::sync::atomic::Ordering::Release);
            }
        })
        .detach();
    });
    tpl_vcx.update(|_, cx| {
        let inp = tpl.read(cx).search.clone();
        for (secondary, shift) in [(true, true), (true, false), (false, true)] {
            inp.update(cx, |_, cx| {
                cx.emit(gpui_component::input::InputEvent::PressEnter { secondary, shift });
            });
        }
    });
    tpl_vcx.run_until_parked();
    assert!(!picked_tpl.load(std::sync::atomic::Ordering::Acquire));
}

#[gpui::test]
fn delete_selected_bot_resets_per_bot_secrets_drafts_subpages_and_busy_flags(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot_a = sample_bot("del-alpha", "Alpha");
    let bot_b = sample_bot("del-beta", "Beta");
    let item_a = sample_item("del-alpha", "item-a", 1, BotItemStatus::NeedsYou);
    let item_b = sample_item("del-beta", "item-b", 2, BotItemStatus::Planned);
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        items: vec![item_a, item_b],
        soul: "Shared soul".to_owned(),
        memory: "Shared memory".to_owned(),
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.run_until_parked();

    // Populate Bot A's secrets, unsaved soul draft, settings/connectors subpages, and busy flags.
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.confirm_select_bot(bot_a.id.clone(), cx);
            v.set_detail_tab(DetailTab::Connectors, cx);
            v.ensure_connector_inputs(&bot_a, window, cx);
            if let Some(tok) = v.connectors.slack_bot_token.clone() {
                tok.update(cx, |st, cx| {
                    st.set_value("xoxb-secret-alpha".to_owned(), window, cx);
                });
            }
            v.connectors.page = Some(ExternalSource::Slack);
            v.settings.page = super::settings_root::SettingsPage::Memory;
            v.ensure_soul_memory_inputs(&bot_a, window, cx);
            if let Some(soul) = v.soul_memory.soul_input.clone() {
                soul.update(cx, |st, cx| {
                    st.set_value("Unsaved alpha soul draft".to_owned(), window, cx);
                });
            }
            v.soul_memory.busy = true;
            v.connectors.busy = true;
            v.tools.busy = true;
            v.soul_memory.look_around_running.insert(bot_a.id.clone());
            v.tools.mcp_oauth_states.insert(
                (bot_a.id.clone(), "github".to_owned()),
                BotMcpOAuthState {
                    bot_id: bot_a.id.clone(),
                    tool_id: "github".to_owned(),
                    status: "connected".to_owned(),
                    auth_url: None,
                    error: None,
                    updated_at_ms: 1_700_000_000_000,
                },
            );
            v.delete_bot(bot_a.id.clone(), cx);
        });
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.selected_bot_id, Some(bot_b.id.clone()));
        assert_eq!(v.settings.page, super::settings_root::SettingsPage::Root);
        assert!(v.connectors.page.is_none());
        assert!(!v.soul_memory.busy);
        assert!(!v.connectors.busy);
        assert!(!v.tools.busy);
        assert!(!v.soul_memory.look_around_running.contains(&bot_a.id));
        assert!(
            v.tools
                .mcp_oauth_states
                .keys()
                .all(|(bid, _)| bid != &bot_a.id),
            "deleted bot OAuth state must be purged"
        );
        if let Some(tok) = &v.connectors.slack_bot_token {
            assert!(
                tok.read(cx).value().is_empty(),
                "deleted bot secret token input must be cleared before showing next bot"
            );
        }
        assert!(
            v.items.items.iter().all(|i| i.owner_bot_id == bot_b.id),
            "deleted bot items must not leak into next selected bot"
        );
    });
}

#[gpui::test]
fn modal_escape_cancels_inline_fact_edit_and_stale_confirm_before_closing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot = sample_bot("esc-bot", "Esc Bot");
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot.clone()],
        memory: "# Memory\n\n- 2026-11-20 Fact one\n".to_owned(),
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state);
    let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let closed_c = Arc::clone(&closed);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &Close, _| {
            closed_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
        .detach();
    });
    vcx.run_until_parked();

    // 1. Stale confirmation dialog is dismissed by handle_escape before emitting Close.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.items.stale_confirm = Some(());
            v.handle_escape(cx);
            assert!(v.items.stale_confirm.is_none());
        });
    });
    assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 2. Inline rename is dismissed by handle_escape before emitting Close.
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.start_inline_name_edit(&bot, window, cx);
            assert!(v.settings.inline_name_editing);
            v.handle_escape(cx);
            assert!(!v.settings.inline_name_editing);
        });
    });
    assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 3. Inline memory fact editing is dismissed by handle_escape before emitting Close.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.soul_memory.editing_fact = Some((0, "Fact one".to_owned()));
            v.handle_escape(cx);
            assert!(v.soul_memory.editing_fact.is_none());
        });
    });
    assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 4. With all sub-states cleared, Escape emits Close.
    vcx.update(|_, cx| {
        view.update(cx, View::handle_escape);
    });
    assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[gpui::test]
fn start_bot_chat_prefers_live_home_chat_over_earlier_linked_session(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot = sample_bot("chat-pref", "ChatBot");
    let linked_session = BotSessionSummary {
        session_id: SessionId(101),
        bot_id: bot.id.clone(),
        link_id: Some("slack:C123:1700.01".to_owned()),
        pid: 1111,
        live: true,
        working: false,
        label: "Slack Thread".to_owned(),
        created_at_ms: 1_700_000_001_000,
        kind: krill_proto::bots::BotSessionKind::External,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let older_home_session = BotSessionSummary {
        session_id: SessionId(202),
        bot_id: bot.id.clone(),
        link_id: None,
        pid: 2222,
        live: true,
        working: false,
        label: "Older Home Chat".to_owned(),
        created_at_ms: 1_700_000_002_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let newest_home_session = BotSessionSummary {
        session_id: SessionId(303),
        bot_id: bot.id.clone(),
        link_id: None,
        pid: 3333,
        live: true,
        working: false,
        label: "Newest Home Chat".to_owned(),
        created_at_ms: 1_700_000_005_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot.clone()],
        // Place linked session BEFORE home chats so a naive `.find()` would pick SessionId(101).
        sessions: vec![linked_session, older_home_session, newest_home_session],
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state);
    let opened = Arc::new(Mutex::new(Vec::<SessionId>::new()));
    let opened_c = Arc::clone(&opened);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &OpenSession, _| {
            opened_c.lock().unwrap().push(ev.session_id);
        })
        .detach();
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.start_bot_chat(bot.id.clone(), cx);
        });
    });
    vcx.run_until_parked();

    assert_eq!(
        opened.lock().unwrap().as_slice(),
        &[SessionId(303)],
        "start_bot_chat must open the newest live Home Chat (link_id: None) rather than an earlier linked thread"
    );
}

#[gpui::test]
fn swr_caches_stay_in_sync_after_suggestion_dismiss_look_around_and_connector_updates(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let bot_a = sample_bot("swr-a", "Alpha");
    let bot_b = sample_bot("swr-b", "Beta");
    let sug_a = BotSuggestion {
        id: "sug-a-1".to_owned(),
        bot_id: bot_a.id.clone(),
        title: "Investigate flaky test".to_owned(),
        why: "CI failed twice".to_owned(),
        ask: "Check test".to_owned(),
        source: None,
        link: None,
        created_at_ms: 1_700_000_000_000,
        dismissed: false,
    };
    let req_a = BotAccessRequest {
        token: "tok-a-1".to_owned(),
        bot_id: bot_a.id.clone(),
        source: ExternalSource::Slack,
        sender_id: "U1".to_owned(),
        sender_name: "Alice".to_owned(),
        channel_id: "C1".to_owned(),
        status: BotAccessRequestStatus::Pending,
        created_at: 1_700_000_000_000,
        decided_at: None,
    };
    let status_a = BotConnectorStatus {
        bot_id: bot_a.id.clone(),
        source: ExternalSource::Slack,
        enabled: true,
        connected: true,
        state: ConnectorHealthState::Connected,
        account_label: Some("@alpha".to_owned()),
        last_sync_ms: Some(1_700_000_000_000),
        last_error: None,
        error_category: None,
    };
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone(), bot_b.clone()],
        suggestions: vec![sug_a.clone()],
        access_requests: vec![req_a],
        statuses: vec![status_a],
        ..MockState::default()
    }));
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    // Load Bot A Home & Connectors so caches populate.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_a.id, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_detail_tab(DetailTab::Connectors, cx);
        });
    });
    vcx.run_until_parked();

    // Dismiss suggestion and approve access request on Bot A.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.dismiss_suggestion(bot_a.id.clone(), "sug-a-1".to_owned(), cx);
            v.decide_access_request("tok-a-1".to_owned(), true, cx);
        });
    });
    vcx.run_until_parked();

    // Switch to Bot B and immediately back to Bot A (BEFORE background refresh settles):
    // hydrated SWR caches must already reflect the dismissed suggestion & approved request.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_b.id, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.confirm_select_bot(bot_a.id.clone(), cx);
            assert!(
                v.soul_memory.suggestions.is_empty(),
                "dismissed suggestion must not flash back from stale suggestions_cache"
            );
            assert!(
                v.connectors
                    .bot_access_requests
                    .iter()
                    .all(|r| r.status != BotAccessRequestStatus::Pending),
                "decided access request must not flash back as Pending from stale cache"
            );
        });
    });
    vcx.run_until_parked();

    // Now add a fresh suggestion in MockState and trigger RunLookAround on Bot A,
    // then immediately check that suggestions_cache updated too.
    let fresh_sug = BotSuggestion {
        id: "sug-a-2".to_owned(),
        ..sug_a
    };
    state.lock().unwrap().suggestions = vec![fresh_sug];
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.run_look_around(bot_a.id.clone(), cx);
        });
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        let cached = v
            .soul_memory
            .suggestions_cache
            .get(&bot_a.id)
            .expect("suggestions_cache should contain Bot A after run_look_around");
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].id, "sug-a-2");
    });
}

#[gpui::test]
fn bots_1_reconcile_runtime_and_block_uninstalled_submit(cx: &mut TestAppContext) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;

    let state = Arc::new(Mutex::new(MockState::default()));
    let rpc = make_mock_rpc(state.clone());
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        // Start with detection still pending (`None`), so NewBot initially picks default `claude`.
        cx.set_global(crate::accounts::installed::InstalledAgents(None));
    });
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Local,
                label: "Local".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    // Detection finishes asynchronously reporting ONLY `codex` -> must auto-switch & submit `codex`.
    vcx.update(|_, cx| {
        let mut only_codex = std::collections::BTreeSet::new();
        only_codex.insert("codex".to_owned());
        cx.set_global(crate::accounts::installed::InstalledAgents(Some(
            only_codex,
        )));
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        assert_eq!(dialog.read(cx).setup().runtime, "codex");
        dialog.update(cx, |d, cx| {
            d.set_name_for_test("Codex Bot", window, cx);
            d.submit(cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::CreateBotV2(p) if p.base.agent_id == "codex")),
        "async InstalledAgents update must reconcile NewBot to codex and submit agent_id=codex (BOTS-1)"
    );

    // When zero local runtimes are installed, submitting must be blocked with zero CreateBotV2 RPCs.
    state.lock().unwrap().requests.clear();
    let rpc2 = make_mock_rpc(state.clone());
    let (blocked_dialog, blocked_vcx) = cx.add_window_view(|window, cx| {
        cx.set_global(crate::accounts::installed::InstalledAgents(Some(
            std::collections::BTreeSet::new(),
        )));
        NewBot::new(
            vec![HostChoice {
                id: HostId::Local,
                label: "Local".into(),
                rpc: rpc2,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    blocked_vcx.update(|window, cx| {
        blocked_dialog.update(cx, |d, cx| {
            d.set_name_for_test("Blocked Bot", window, cx);
            d.submit(cx);
        });
    });
    blocked_vcx.run_until_parked();
    assert!(
        !state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::CreateBotV2(_))),
        "uninstalled local runtime must block CreateBotV2 submission (BOTS-1)"
    );
}

#[gpui::test]
fn bots_2_show_in_panel_during_loading_retriggers_reload(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Existing"));
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state);
    vcx.update(|_, cx| {
        view.update(cx, |v, _| {
            v.loading = true;
            v.reload_needed = false;
        });
    });

    let new_id = BotId::new("bot-new").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            let switched = v.show_in_panel(&new_id, DetailTab::Items, cx);
            assert!(switched);
            assert!(
                v.reload_needed,
                "show_in_panel for an unseen bot while loading must mark reload_needed (BOTS-2)"
            );
        });
    });
}

#[gpui::test]
fn bots_3_import_dialog_repeated_renders_emit_zero_name_input_notifications(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut mock = MockState::default();
    mock.candidates.push(ExternalBotCandidate {
        app: ExternalBotSourceApp::OpenClaw,
        agent: "claude".to_owned(),
        name: "Scout".to_owned(),
        path: "/tmp/external-scout".to_owned(),
        soul_preview: Some("Helps with triage".to_owned()),
    });
    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state);

    vcx.update(|_, cx| view.update(cx, View::open_import));
    vcx.run_until_parked();

    let notifies = Arc::new(AtomicUsize::new(0));
    let notifies_c = notifies.clone();
    vcx.update(|_, cx| {
        let name_inp = view
            .read(cx)
            .import_dialog
            .name_input
            .clone()
            .expect("import name_input initialized");
        cx.observe(&name_inp, move |_, _| {
            notifies_c.fetch_add(1, Ordering::AcqRel);
        })
        .detach();
    });

    // Repeated renders with unchanged placeholder must emit zero redundant `name_input` notifies.
    for _ in 0..5 {
        vcx.update(|_, cx| view.update(cx, |_, cx| cx.notify()));
        vcx.run_until_parked();
    }
    assert_eq!(
        notifies.load(Ordering::Acquire),
        0,
        "sync_import_name must not notify name_input when placeholder is unchanged (BOTS-3)"
    );
}

#[gpui::test]
fn bots_4_and_23_korean_template_identity_long_template_edit_and_model_effort_alignment(
    cx: &mut TestAppContext,
) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;
    use crate::i18n::Language;

    // BOTS-23: effort_options_for_model aligns protocol validation (Claude Opus/Sonnet/Fable support xhigh),
    // per-model caps (Haiku & GPT-5.4 Mini cap at high, including versioned `claude-haiku-5-5`), and agy suffix handling.
    let claude_opus = super::rpc::effort_options_for_model("claude", Some("opus"));
    assert_eq!(
        claude_opus,
        vec!["", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(
        super::rpc::effort_options_for_model("claude", Some("claude-opus-5-6")),
        vec!["", "low", "medium", "high", "xhigh", "max"]
    );
    let claude_haiku = super::rpc::effort_options_for_model("claude", Some("haiku"));
    assert_eq!(claude_haiku, vec!["", "low", "medium", "high"]);
    assert_eq!(
        super::rpc::effort_options_for_model("claude", Some("claude-haiku-5-5")),
        vec!["", "low", "medium", "high"]
    );
    let codex_mini = super::rpc::effort_options_for_model("codex", Some("gpt-5.4-mini"));
    assert_eq!(codex_mini, vec!["", "low", "medium", "high"]);
    assert!(super::rpc::effort_options_for_model("agy", Some("gemini-4-neon")).len() > 1);
    assert_eq!(
        super::rpc::effort_options_for_model("agy", Some("gemini-4-neon-high")),
        vec![""]
    );
    assert_eq!(
        super::rpc::effort_options_for_model("agy", Some("gemini-3.8-flash-low")),
        vec![""]
    );

    let prev = crate::i18n::language();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        crate::i18n::set_language(Language::Ko, cx);
    });
    // BOTS-4 (KO): localized_proposal_identity produces no English Watches/Reports prefixes.
    for tpl in krill_proto::bots::BUILTIN_BOT_TEMPLATES {
        let desc = super::templates::localized_template_description(tpl);
        let identity = super::templates::localized_proposal_identity(
            Some("GitHub PR"),
            Some(desc),
            Some("Slack"),
        );
        assert!(
            !identity.starts_with("Watches "),
            "Korean template identity must not start with English 'Watches ': {identity}"
        );
        assert!(
            !identity.contains("Reports "),
            "Korean template identity must not embed English 'Reports ': {identity}"
        );
    }

    // BOTS-4 (EN): editing a >200-char prefilled template (e.g. pr-review) keeps
    // `!identity_too_long()` and stays submittable.
    cx.update(|cx| crate::i18n::set_language(Language::En, cx));
    let long_tpl = krill_proto::bots::BUILTIN_BOT_TEMPLATES
        .iter()
        .find(|t| {
            let prop = krill_proto::bots::template_proposal(t);
            let identity = krill_proto::bots::proposal_identity(
                prop.watches.as_deref(),
                prop.does.as_deref(),
                prop.reports.as_deref(),
            );
            identity.chars().count() > 200
        })
        .expect("at least one builtin EN template exceeds 200 chars");
    let state = Arc::new(Mutex::new(MockState::default()));
    let rpc = make_mock_rpc(state.clone());
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Remote("iroh:studio".into()),
                label: "Studio".into(),
                rpc,
            }],
            Vec::new(),
            Some(long_tpl),
            window,
            cx,
        )
    });
    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            let cur = d.purpose_for_test(cx);
            assert!(cur.chars().count() > 200);
            d.set_purpose(format!("{cur} Extra note."), window, cx);
            assert!(
                !d.identity_too_long(cx),
                "editing a >200-char prefilled template must remain within identity_max_chars (BOTS-4)"
            );
            d.submit(cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::CreateBotV2(_))),
        "edited >200-char template must submit cleanly (BOTS-4)"
    );
    cx.update(|cx| crate::i18n::set_language(prev, cx));
}

#[gpui::test]
fn bots_19_initial_panel_open_fetches_items_and_upcoming_once(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    let bot = sample_bot("bot-1", "Ops");
    let bot_id = bot.id.clone();
    mock.bots.push(bot);
    let state = Arc::new(Mutex::new(mock));
    let rpc = make_mock_rpc(state.clone());

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bot_id, DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    let reqs = state.lock().unwrap().requests.clone();
    let bot_items_calls = reqs
        .iter()
        .filter(|r| matches!(r, BotRpcRequest::ListItems { bot_id: Some(id), .. } if id == &bot_id))
        .count();
    let upcoming_calls = reqs
        .iter()
        .filter(|r| matches!(r, BotRpcRequest::GetBotUpcoming { bot_id: id } if id == &bot_id))
        .count();
    assert_eq!(
        bot_items_calls, 1,
        "initial panel open must fetch per-bot ListItems exactly once, not twice (BOTS-19)"
    );
    assert_eq!(
        upcoming_calls, 1,
        "initial panel open must fetch GetBotUpcoming exactly once, not twice (BOTS-19)"
    );
}

#[gpui::test]
fn bots_21_start_bot_chat_skips_group_dead_and_stale_sessions(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    let bot = BotConfig::new(BotId::new("bot-1").unwrap(), "Ops", "claude", 5_000).unwrap();
    let bot_id = bot.id.clone();
    mock.bots.push(bot);
    // 1. Dead session -> must skip
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(1),
        bot_id: bot_id.clone(),
        link_id: None,
        pid: 100,
        live: false,
        working: false,
        label: "Ops".to_owned(),
        created_at_ms: 9_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    // 2. Worker / linked session -> must skip
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(2),
        bot_id: bot_id.clone(),
        link_id: Some("item-1".to_owned()),
        pid: 101,
        live: true,
        working: true,
        label: "Ops worker".to_owned(),
        created_at_ms: 9_500,
        kind: krill_proto::bots::BotSessionKind::Schedule,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    // 3. Group session (typed Group kind and/or legacy "(group:" label) -> must skip
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(3),
        bot_id: bot_id.clone(),
        link_id: None,
        pid: 102,
        live: true,
        working: false,
        label: "Ops (group: design-room)".to_owned(),
        created_at_ms: 9_800,
        kind: krill_proto::bots::BotSessionKind::Group,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    // 3b. Secondary chat session (typed Chat kind) -> must skip
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(30),
        bot_id: bot_id.clone(),
        link_id: None,
        pid: 105,
        live: true,
        working: false,
        label: "Ops".to_owned(),
        created_at_ms: 9_900,
        kind: krill_proto::bots::BotSessionKind::Chat,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    // 4. Stale pre-creation session (created_at_ms < bot.created_at_ms) -> must skip
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(4),
        bot_id: bot_id.clone(),
        link_id: None,
        pid: 103,
        live: true,
        working: false,
        label: "Ops".to_owned(),
        created_at_ms: 1_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });
    // 5. Real live Home Chat session -> MUST select!
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(42),
        bot_id: bot_id.clone(),
        link_id: None,
        pid: 104,
        live: true,
        working: false,
        label: "Ops".to_owned(),
        created_at_ms: 6_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });

    let state = Arc::new(Mutex::new(mock));
    let (view, vcx) = open_view(cx, state);
    let opened: Arc<Mutex<Option<SessionId>>> = Arc::new(Mutex::new(None));
    let opened_c = opened.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &OpenSession, _| {
            *opened_c.lock().unwrap() = Some(ev.session_id);
        })
        .detach();
        view.update(cx, |v, cx| {
            v.start_bot_chat(bot_id.clone(), cx);
        });
    });
    vcx.run_until_parked();
    assert_eq!(
        *opened.lock().unwrap(),
        Some(SessionId(42)),
        "start_bot_chat must pick only live non-group non-linked current-generation Home Chat (BOTS-21)"
    );
}

#[gpui::test]
fn bui_1_switching_bots_never_overwrites_other_bot_soul_or_blocks_switch(cx: &mut TestAppContext) {
    let bot_a = sample_bot("bui1-a", "Alpha");
    let bot_b = sample_bot("bui1-b", "Beta");
    let bot_c = sample_bot("bui1-c", "Gamma");
    let id_a = bot_a.id.clone();
    let id_b = bot_b.id.clone();
    let id_c = bot_c.id.clone();

    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a, bot_b, bot_c],
        soul: "Soul of Alpha".to_owned(),
        memory: "# Memory\n- Alpha fact".to_owned(),
        ..MockState::default()
    }));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(1040.), px(720.)));
    vcx.run_until_parked();

    // Open Bot A Settings > Soul so soul_input is created and holds "Soul of Alpha".
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            assert!(v.show_in_panel(&id_a, DetailTab::Settings, cx));
            v.settings.page = super::settings_root::SettingsPage::Soul;
            cx.notify();
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(
            v.soul_memory.soul_input.as_ref().unwrap().read(cx).value(),
            "Soul of Alpha"
        );
    });

    // Switch to Bot B staying on Home (Items), so Settings > Soul does NOT render.
    state.lock().unwrap().soul = "Soul of Beta".to_owned();
    let switched_b =
        vcx.update(|_, cx| view.update(cx, |v, cx| v.show_in_panel(&id_b, DetailTab::Items, cx)));
    assert!(switched_b);
    vcx.run_until_parked();

    // Verify Bot B is clean, flushing or switching tabs NEVER writes Alpha's SOUL onto Beta,
    // and switching Beta -> Gamma is not blocked by false unsaved edits.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            assert!(
                !v.soul_memory.has_unsaved_edits(cx),
                "stale Bot A soul_input must not mark Bot B dirty (BUI-1)"
            );
            v.flush_unsaved_soul_edits(cx);
            assert!(v.show_in_panel(&id_b, DetailTab::Connectors, cx));
        });
    });
    vcx.run_until_parked();

    let set_soul_calls: Vec<_> = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|r| matches!(r, BotRpcRequest::SetSoul { .. }))
        .cloned()
        .collect();
    assert!(
        set_soul_calls.is_empty(),
        "switching bots and tabs must never flush Bot A's SOUL.md onto Bot B (BUI-1): {set_soul_calls:?}"
    );

    let switched_c =
        vcx.update(|_, cx| view.update(cx, |v, cx| v.show_in_panel(&id_c, DetailTab::Items, cx)));
    assert!(
        switched_c,
        "switching from Bot B to Bot C must not be blocked by stale Bot A input (BUI-1)"
    );
}

#[gpui::test]
fn bui_6_modal_delete_bot_keeps_folder_and_emits_bot_deleted(cx: &mut TestAppContext) {
    let bot_a = sample_bot("bui6-a", "Alpha");
    let bot_b = sample_bot("bui6-b", "Beta");
    let id_a = bot_a.id.clone();
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a, bot_b],
        ..MockState::default()
    }));
    let (view, vcx) = open_view(cx, state.clone());
    let deleted_events: Arc<Mutex<Vec<super::BotDeleted>>> = Arc::new(Mutex::new(Vec::new()));
    let del_c = deleted_events.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &super::BotDeleted, _| {
            del_c.lock().unwrap().push(ev.clone());
        })
        .detach();
        view.update(cx, |v, cx| v.delete_bot(id_a.clone(), cx));
    });
    vcx.run_until_parked();

    let reqs = state.lock().unwrap().requests.clone();
    assert!(
        reqs.iter().any(|r| matches!(
            r,
            BotRpcRequest::DeleteBot {
                bot_id,
                delete_home: false
            } if bot_id == &id_a
        )),
        "modal DeleteBot must pass delete_home: false to keep folder on disk (BUI-6)"
    );
    assert_eq!(
        *deleted_events.lock().unwrap(),
        vec![super::BotDeleted {
            host: crate::hosts::HostId::Local,
            bot_id: id_a,
        }],
        "modal DeleteBot must emit BotDeleted so Shell closes open panes (BUI-6)"
    );
}

#[gpui::test]
fn bui_8_and_18_group_panel_return_clears_item_and_scopes_bot_counts(cx: &mut TestAppContext) {
    let bot_a = sample_bot("bui8-a", "Alpha");
    let bot_b = sample_bot("bui8-b", "Beta");
    let id_a = bot_a.id.clone();
    let id_b = bot_b.id.clone();
    let mut item_in_group = sample_item("bui8-a", "item-in", 1, BotItemStatus::Planned);
    item_in_group.description = Some("Related to grp-bui8".to_owned());
    let mut item_outside = sample_item("bui8-a", "item-out", 2, BotItemStatus::Planned);
    item_outside.description = Some("Unrelated task".to_owned());

    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a, bot_b],
        items: vec![item_in_group, item_outside],
        ..MockState::default()
    }));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    let members = vec![id_a.clone(), id_b.clone()];
    let threads = vec!["thr-main".to_owned()];
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-bui8", &members, &threads, cx);
        });
    });
    vcx.run_until_parked();

    // BUI-18: by_bot counts must respect ThisGroup chat_scope vs AllTheirWork.
    vcx.update(|_, cx| {
        let v = view.read(cx);
        let (by_bot, _) = v.group_filter_counts();
        assert_eq!(
            by_bot,
            vec![(id_a.clone(), 1), (id_b.clone(), 0)],
            "by_bot filter counts must apply active ThisGroup chat_scope (BUI-18)"
        );
    });
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.set_group_chat_scope(super::GroupChatScope::AllTheirWork, cx);
        });
    });
    vcx.update(|_, cx| {
        let v = view.read(cx);
        let (by_bot, _) = v.group_filter_counts();
        assert_eq!(by_bot, vec![(id_a.clone(), 2), (id_b.clone(), 0)]);
    });

    // BUI-8: open an item on a member bot, then return to the same group -> open_uid & error clear.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            assert!(v.show_in_panel(&id_a, DetailTab::Items, cx));
            v.items.open_uid = Some("item-out".to_owned());
            v.items.selected.insert("item-out".to_owned());
            v.error = Some("stale error".into());
            v.show_group_in_panel("grp-bui8", &members, &threads, cx);
            assert_eq!(
                v.items.open_uid, None,
                "returning from member bot to same group must clear open_uid (BUI-8)"
            );
            assert!(v.items.selected.is_empty());
            assert!(v.error.is_none());
        });
    });
}

#[gpui::test]
fn bui_10_and_11_connector_save_is_scoped_and_preserves_other_drafts(cx: &mut TestAppContext) {
    let bot_a = sample_bot("bui10-a", "Alpha");
    let id_a = bot_a.id.clone();
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a.clone()],
        ..MockState::default()
    }));
    let (view, vcx) = open_view(cx, state);

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.confirm_select_bot(id_a.clone(), cx);
            v.set_detail_tab(DetailTab::Connectors, cx);
            v.ensure_connector_inputs(&bot_a, window, cx);
            v.connectors
                .tg_chats
                .as_ref()
                .unwrap()
                .update(cx, |s, cx| s.set_value("12345".to_owned(), window, cx));
            v.connectors
                .slack_channels
                .as_ref()
                .unwrap()
                .update(cx, |s, cx| s.set_value("C999".to_owned(), window, cx));
            let next = v.connectors.collect_connector_inputs_for(
                &bot_a.connectors,
                ExternalSource::Telegram,
                cx,
            );
            assert_eq!(next.telegram.allowed_chat_ids, vec![12345]);
            assert!(
                next.slack.allowed_channel_ids.is_empty(),
                "saving Telegram must not leak unsaved Slack draft fields (BUI-10)"
            );
            v.save_connectors_config(id_a.clone(), next, cx);
        });
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(
            v.connectors.loaded_connectors.is_some(),
            "save_connectors_config must retain loaded_connectors (BUI-11)"
        );
        assert_eq!(
            v.connectors
                .slack_channels
                .as_ref()
                .unwrap()
                .read(cx)
                .value()
                .as_ref(),
            "C999",
            "saving Telegram must not wipe unsaved Slack draft input on re-render (BUI-11)"
        );
    });
}

#[gpui::test]
fn bui_14_multi_question_attachment_preserves_newlines(cx: &mut TestAppContext) {
    let bot_a = sample_bot("bui14-a", "Alpha");
    let mut item = sample_item("bui14-a", "item-multi", 10, BotItemStatus::NeedsYou);
    item.events = vec![BotItemEvent {
        id: 2,
        item_uid: "item-multi".to_owned(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: bot_a.id.clone(),
            session_id: None,
        },
        text: "Need two answers".to_owned(),
        decisions: vec![
            BotItemDecision {
                question: "Target branch?".to_owned(),
                options: vec!["dev".to_owned(), "main".to_owned()],
                recommended: None,
                multi: false,
            },
            BotItemDecision {
                question: "Run smoke tests?".to_owned(),
                options: vec!["yes".to_owned(), "no".to_owned()],
                recommended: None,
                multi: false,
            },
        ],
        created_at_ms: 1_700_000_000_000,
    }];
    let state = Arc::new(Mutex::new(MockState {
        bots: vec![bot_a],
        items: vec![item],
        ..MockState::default()
    }));
    let (view, vcx) = open_view(cx, state.clone());
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.items.open_uid = Some("item-multi".to_owned());
            v.items
                .attachments
                .insert("item-multi".to_owned(), vec!["/tmp/spec file.md".into()]);
            v.send_item_comment("item-multi".to_owned(), "dev", None, cx);
        });
    });
    vcx.run_until_parked();

    let answers: Vec<String> = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter_map(|r| match r {
            BotRpcRequest::AnswerBotItem {
                answer_text: Some(text),
                ..
            }
            | BotRpcRequest::AnswerBotItemWithOptions {
                answer_text: Some(text),
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(answers.len(), 1);
    assert!(
        answers[0].contains("Target branch? → dev\n"),
        "answer line must not swallow attachment block: {:?}",
        answers[0]
    );
    assert!(
        answers[0].contains("\n- /tmp/spec file.md"),
        "attachment path must remain on its own bullet line (BUI-14): {:?}",
        answers[0]
    );
}

#[gpui::test]
fn reload_and_tab_switch_preserve_unsaved_bot_settings_and_ime_preedit(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let mut cfg = BotConfig::new(
        BotId::new("bot-dirty").unwrap(),
        "Original Name",
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    cfg.description = "Initial desc".to_owned();
    let shared_bot = Arc::new(std::sync::Mutex::new(cfg));
    let rpc_bot = Arc::clone(&shared_bot);
    let rpc: super::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![rpc_bot.lock().unwrap().clone()])),
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) = cx.add_window_view(|_, cx| {
        let mut v = View::with_rpc(rpc, None, cx);
        v.reopen(cx);
        v
    });
    vcx.run_until_parked();

    let bot_id = BotId::new("bot-dirty").unwrap();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.select_bot(bot_id.clone(), cx);
            v.set_detail_tab(DetailTab::Settings, cx);
            let snapshot = shared_bot.lock().unwrap().clone();
            v.ensure_settings_inputs(&snapshot, window, cx);
            if let Some(name) = v.settings.name_input.clone() {
                name.update(cx, |s, cx| {
                    s.set_value("Edited Name".to_owned(), window, cx);
                });
            }
            if let Some(desc) = v.settings.desc_input.clone() {
                desc.update(cx, |s, cx| {
                    s.focus(window, cx);
                    s.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
            }
        });
    });

    // Trigger background reload & tab switch away/back while dirty + IME composing.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.reload(cx);
            v.set_detail_tab(DetailTab::Items, cx);
            v.set_detail_tab(DetailTab::Settings, cx);
        });
    });
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        let v = view.read(cx);
        let name = v
            .settings
            .name_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        assert_eq!(name, "Edited Name");
        let desc = v.settings.desc_input.as_ref().unwrap().clone();
        let has_preedit = desc.update(cx, |s, cx| s.marked_text_range(window, cx).is_some())
            || desc.read(cx).value().as_str().contains('ㅎ');
        assert!(
            has_preedit,
            "active IME preedit must survive reload and tab switch"
        );
    });
}

#[test]
fn linked_project_choices_disambiguates_duplicates_and_preserves_custom_workspace() {
    let projects = vec![
        super::ProjectChoice {
            path: "/work/a/app".into(),
            name: "app".into(),
        },
        super::ProjectChoice {
            path: "/work/b/app".into(),
            name: "app".into(),
        },
        super::ProjectChoice {
            path: "/work/yuntalk".into(),
            name: "yuntalk".into(),
        },
    ];

    let (idx_none, choices_none) =
        super::settings_root::linked_project_choices(&projects, None, "None");
    assert_eq!(idx_none, 0);
    assert_eq!(choices_none.len(), 4);
    assert_eq!(choices_none[0], (None, "None".into()));
    assert_eq!(
        choices_none[1],
        (Some("/work/a/app".into()), "app (a)".into())
    );
    assert_eq!(
        choices_none[2],
        (Some("/work/b/app".into()), "app (b)".into())
    );
    assert_eq!(
        choices_none[3],
        (Some("/work/yuntalk".into()), "yuntalk".into())
    );

    let (idx_match, _) =
        super::settings_root::linked_project_choices(&projects, Some("/work/yuntalk"), "None");
    assert_eq!(idx_match, 3);

    let (idx_custom, choices_custom) =
        super::settings_root::linked_project_choices(&projects, Some("/custom/repo"), "None");
    assert_eq!(idx_custom, 4);
    assert_eq!(
        choices_custom[4],
        (Some("/custom/repo".into()), "repo".into())
    );
}

#[gpui::test]
fn new_bot_submits_linked_project_scoped_to_host(cx: &mut TestAppContext) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let state = Arc::new(Mutex::new(MockState::default()));
    let rpc = make_mock_rpc(state.clone());
    let host = HostId::Remote("iroh:studio".into());
    let mut projects_by_host = std::collections::HashMap::new();
    projects_by_host.insert(
        host.clone(),
        vec![super::ProjectChoice {
            path: "/Users/me/yuntalk".into(),
            name: "yuntalk".into(),
        }],
    );

    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        let mut d = NewBot::new(
            vec![HostChoice {
                id: host.clone(),
                label: "Studio".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        );
        d.set_projects_by_host(projects_by_host, cx);
        d
    });

    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.name
                .update(cx, |s, cx| s.set_value("YuntalkBot", window, cx));
            d.set_selected_workspace_for_test(Some("/Users/me/yuntalk".into()), cx);
            d.submit(cx);
        });
    });
    vcx.run_until_parked();

    let created = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .find_map(|r| match r {
            BotRpcRequest::CreateBotV2(p) => Some(p.base.workspace.clone()),
            _ => None,
        })
        .expect("CreateBotV2 request sent");
    assert_eq!(created.as_deref(), Some("/Users/me/yuntalk"));
}

#[gpui::test]
fn u06_soul_and_memory_saves_blocked_until_loaded_for_selected_bot(cx: &mut TestAppContext) {
    let mut state = MockState::default();
    let bot = sample_bot("bot-u06", "Guard");
    let bot_id = bot.id.clone();
    state.bots.push(bot);
    state.fail_get_soul = Some("soul unavailable".into());
    state.fail_get_memory = Some("memory unavailable".into());
    let state = Arc::new(Mutex::new(state));
    let (view, vcx) = open_view(cx, state.clone());

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            assert!(!v.soul_memory.is_soul_loaded(&bot_id));
            assert!(!v.soul_memory.is_memory_loaded(&bot_id));
            assert!(
                !v.try_save_soul(bot_id.clone(), "clobber soul".into(), cx),
                "try_save_soul must refuse before soul finishes loading"
            );
            v.save_memory(bot_id.clone(), "clobber memory".into(), cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        !state.lock().unwrap().requests.iter().any(|r| matches!(
            r,
            BotRpcRequest::SetSoul { .. } | BotRpcRequest::UpdateMemory { .. }
        )),
        "neither SetSoul nor UpdateMemory may fire while sections failed to load"
    );

    // Once loaded via apply_loaded_sections, saving succeeds.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.soul_memory.apply_loaded_sections(
                &bot_id,
                Some("Original soul".into()),
                Some("- Existing fact".into()),
                cx,
            );
            assert!(v.soul_memory.is_soul_loaded(&bot_id));
            assert!(v.soul_memory.is_memory_loaded(&bot_id));
            assert!(v.try_save_soul(bot_id.clone(), "Updated soul".into(), cx));
        });
    });
    vcx.run_until_parked();
    assert!(
        state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::SetSoul { .. }))
    );
}

#[test]
fn u08_agy_effort_options_derived_from_discovered_choices_and_standalone_has_none() {
    use krill_proto::bots::BotAgentModel;

    let choices = vec![
        BotAgentModel {
            id: "gemini-3-pro-low".into(),
            label: "Gemini 3 Pro (Low)".into(),
        },
        BotAgentModel {
            id: "gemini-3-pro-high".into(),
            label: "Gemini 3 Pro (High)".into(),
        },
        BotAgentModel {
            id: "standalone-flash".into(),
            label: "Standalone Flash".into(),
        },
    ];
    assert_eq!(
        super::settings_pages::agy_effort_options_from_choices(&choices, "gemini-3-pro"),
        vec!["", "low", "high"]
    );
    assert_eq!(
        super::settings_pages::agy_effort_options_from_choices(&choices, "standalone-flash"),
        vec![""],
        "standalone agy model without suffixed siblings must not offer effort levels"
    );
}

#[gpui::test]
fn u10_panel_switch_preserves_group_panel_active_when_held_by_unsaved_soul(
    cx: &mut TestAppContext,
) {
    let mut state = MockState::default();
    let bot_a = sample_bot("bot-a", "Alpha");
    let bot_b = sample_bot("bot-b", "Beta");
    let id_a = bot_a.id.clone();
    let id_b = bot_b.id.clone();
    state.bots.push(bot_a);
    state.bots.push(bot_b);
    state.soul = "Saved soul".into();
    let state = Arc::new(Mutex::new(state));
    let (view, vcx) = open_view(cx, state);

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.detail_tab = DetailTab::SoulMemory;
            v.ensure_soul_memory_inputs(&v.bots[0].clone(), window, cx);
            let inp = v.soul_memory.soul_input.clone().unwrap();
            inp.update(cx, |s, cx| s.set_value("Unsaved draft", window, cx));
            v.show_group_in_panel("grp-1", &[id_a.clone(), id_b.clone()], &["t1".into()], cx);
            assert!(v.group_panel.active);

            let switched = v.show_in_panel(&id_b, DetailTab::Items, cx);
            assert!(!switched, "unsaved Soul edits must hold back bot switch");
            assert!(
                v.group_panel.active,
                "blocked show_in_panel must not wipe group_panel.active"
            );
        });
    });
}

#[gpui::test]
fn u09_u16_group_panel_walk_order_uses_sessions_and_multi_picks_preserved_on_failure(
    cx: &mut TestAppContext,
) {
    let mut state = MockState::default();
    let bot = sample_bot("bot-g", "GroupBot");
    let bot_id = bot.id.clone();
    state.bots.push(bot);
    let mut item = sample_item("bot-g", "u16-item", 1, BotItemStatus::NeedsYou);
    item.links = vec![BotItemLink::Dispatch("55".into())];
    item.events.push(BotItemEvent {
        id: 9,
        item_uid: item.uid.clone(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: bot_id.clone(),
            session_id: Some(SessionId(55)),
        },
        text: "Pick any".into(),
        decisions: vec![BotItemDecision {
            question: "Which?".into(),
            options: vec!["A".into(), "B".into()],
            recommended: None,
            multi: true,
        }],
        created_at_ms: 1_700_000_000_001,
    });
    state.items.push(item.clone());
    state.sessions.push(BotSessionSummary {
        session_id: SessionId(55),
        bot_id: bot_id.clone(),
        link_id: Some("group:grp-1:t1".to_owned()),
        pid: 5500,
        live: true,
        working: false,
        label: "Group Chat (group:grp-1:t1)".to_owned(),
        created_at_ms: 1_700_000_000_000,
        kind: krill_proto::bots::BotSessionKind::Group,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });

    // Custom RPC that fails AnswerBotItem to verify U-16 preserves multi_picks on Err.
    let failing_rpc: BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::AnswerBotItem { .. } | BotRpcRequest::AnswerBotItemWithOptions { .. } => {
            Err("network down".into())
        }
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(state.bots.clone())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(state.items.clone())),
        BotRpcRequest::ListBotSessions { .. } => {
            Ok(BotRpcResponse::BotSessions(state.sessions.clone()))
        }
        _ => Ok(BotRpcResponse::Ok),
    });
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) =
        cx.add_window_view(|_, cx| View::with_rpc(failing_rpc, None, cx).into_panel());
    vcx.run_until_parked();

    let pick_key = (item.uid.clone(), 9u64, 0usize);
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_group_in_panel("grp-1", std::slice::from_ref(&bot_id), &["t1".into()], cx);
            v.group_panel.filter.chat_scope = super::group_panel::GroupChatScope::ThisGroup;
        });
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            // U-09: walk_order matches item via bot_sessions group provenance.
            let order = v.walk_order();
            assert_eq!(order, vec![item.uid.clone()]);

            // U-16: failing multi-select answer preserves multi_picks.
            v.items
                .multi_picks
                .entry(pick_key.clone())
                .or_default()
                .insert(0);
            v.answer_item_decision_multi(
                item.uid.clone(),
                Some("A".into()),
                Some("9:0".into()),
                pick_key.clone(),
                cx,
            );
        });
    });
    vcx.run_until_parked();
    vcx.read_entity(&view, |v, _| {
        assert!(
            v.items.multi_picks.contains_key(&pick_key),
            "multi_picks must not be cleared when AnswerBotItem fails (U-16)"
        );
    });
}

#[test]
fn u15_and_u18_tidy_running_surface_and_disabled_configured_connectors() {
    let mut bot = sample_bot("bot-u18", "ConnBot");
    bot.connectors.slack.enabled = false;
    bot.connectors.slack.bot_token_secret_ref = Some("secret:slack".into());
    bot.connectors.telegram.enabled = false;
    bot.connectors.telegram.secret_ref = None;

    // U-18: configured-but-disabled Slack stays in added_connectors; unconfigured Telegram does not.
    let added = View::added_connectors(&bot);
    assert!(added.contains(&ExternalSource::Slack));
    assert!(!added.contains(&ExternalSource::Telegram));

    // U-15: automation_rows_on_with_tidy propagates tidy_running onto the tidy-up row.
    let rows = super::home_upcoming::automation_rows_on_with_tidy(
        &bot,
        None,
        false,
        true,
        None,
        None,
        1_700_000_000_000,
    );
    let tidy = rows
        .iter()
        .find(|r| r.key == "tidy-up")
        .expect("tidy-up row");
    assert!(
        tidy.running,
        "tidy_running must propagate to tidy-up AutoRow"
    );
}

#[gpui::test]
fn u12_u17_u21_models_error_preserved_schedule_emits_badge_and_rename_validates(
    cx: &mut TestAppContext,
) {
    let mut state = MockState::default();
    let bot = sample_bot("bot-u21", "ValidBot");
    let bot_id = bot.id.clone();
    state.bots.push(bot);
    let state = Arc::new(Mutex::new(state));
    let (view, vcx) = open_view(cx, state.clone());

    // U-17: persist_schedules emits BadgeChanged.
    let badges = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let badges_cb = Arc::clone(&badges);
    vcx.update(|window, cx| {
        cx.subscribe(&view, move |_, _: &BadgeChanged, _| {
            badges_cb.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        })
        .detach();
        view.update(cx, |v, cx| {
            // U-21: save_bot_settings rejects overlong >64-byte names before RPC.
            let inp = cx.new(|cx| {
                let mut s = gpui_component::input::InputState::new(window, cx);
                s.set_value("x".repeat(80), window, cx);
                s
            });
            v.settings.name_input = Some(inp);
            v.save_bot_settings(bot_id.clone(), cx);
            assert!(
                v.error.is_some(),
                "save_bot_settings must reject >64-byte name inline (U-21)"
            );
            v.error = None;
            // U-17: persist_schedules emits badge on success.
            v.persist_schedules(bot_id.clone(), Vec::new(), false, cx);
        });
    });
    vcx.run_until_parked();
    assert!(
        badges.load(std::sync::atomic::Ordering::Acquire) >= 1,
        "persist_schedules must emit BadgeChanged after updating bot config (U-17)"
    );
    assert!(
        !state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::UpdateBot(p) if p.name.as_deref().is_some_and(|n| n.len() > 64))),
        "invalid >64-byte name must never be sent to UpdateBot (U-21)"
    );
}

#[gpui::test]
fn u11_u12_pickers_unreachable_retry_and_model_error_reason(cx: &mut TestAppContext) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_bg = Arc::clone(&calls);
    let rpc: BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ListBots => {
            let n = calls_bg.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            if n == 0 {
                Err("connection refused".into())
            } else {
                Ok(BotRpcResponse::Bots(Vec::new()))
            }
        }
        BotRpcRequest::ListAgentModels { .. } => Err("agy CLI timed out".into()),
        _ => Ok(BotRpcResponse::Ok),
    });

    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Remote("studio".into()),
                label: "Studio".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    // Initially unreachable (U-11); switching to agy records the RPC error in model_notice (U-12).
    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            assert!(
                d.setup().is_blocked(),
                "first probe failure marks unreachable"
            );
            d.set_runtime("agy", cx);
        });
    });
    vcx.run_until_parked();
    vcx.read_entity(&dialog, |d, _| {
        assert_eq!(
            d.setup().model_notice().as_deref(),
            Some("agy CLI timed out"),
            "ListAgentModels RPC failure must surface in model_notice (U-12)"
        );
    });

    // Clicking the inline Retry clears Unreachable and re-probes to healthy (U-11).
    let retry_bounds = vcx
        .debug_bounds("new-bot-host-retry")
        .expect("unreachable banner must render inline Retry control (U-11)");
    vcx.simulate_click(retry_bounds.center(), Modifiers::default());
    vcx.run_until_parked();
    vcx.read_entity(&dialog, |d, _| {
        assert!(
            !d.setup().is_blocked(),
            "Retry must re-probe hosts and clear Blocked::Unreachable (U-11)"
        );
    });
}

#[gpui::test]
fn u07_decide_access_request_syncs_clean_allowlist_inputs(cx: &mut TestAppContext) {
    let mut bot = sample_bot("bot-u07", "AllowBot");
    bot.connectors.telegram.enabled = true;
    let bot_id = bot.id.clone();
    let req = BotAccessRequest {
        token: "tok-u07".to_owned(),
        bot_id: bot_id.clone(),
        source: ExternalSource::Telegram,
        sender_id: "777".to_owned(),
        sender_name: "Owen".to_owned(),
        channel_id: "888".to_owned(),
        status: BotAccessRequestStatus::Pending,
        created_at: 1_700_000_000_000,
        decided_at: None,
    };
    let mut updated_bot = bot.clone();
    updated_bot.connectors.telegram.allowed_user_ids = vec![777];
    updated_bot.connectors.telegram.allowed_chat_ids = vec![888];
    let mut decided = req.clone();
    decided.status = BotAccessRequestStatus::Approved;
    let decided_bg = decided.clone();
    let updated_bg = updated_bot.clone();
    let initial_bot = bot.clone();

    let rpc: BotRpcCall = Arc::new(move |r| match r {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![initial_bot.clone()])),
        BotRpcRequest::DecideAccessRequest { .. } => {
            Ok(BotRpcResponse::AccessRequestDecided(decided_bg.clone()))
        }
        BotRpcRequest::GetBot { .. } => Ok(BotRpcResponse::Bot(Box::new(updated_bg.clone()))),
        BotRpcRequest::ListAccessRequests { .. } => {
            Ok(BotRpcResponse::AccessRequests(vec![req.clone()]))
        }
        _ => Ok(BotRpcResponse::Ok),
    });
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.detail_tab = DetailTab::Connectors;
            let current_bot = v.bots[0].clone();
            v.ensure_connector_inputs(&current_bot, window, cx);
            assert_eq!(
                v.connectors
                    .tg_users
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .value()
                    .as_str(),
                ""
            );
            v.decide_access_request("tok-u07".into(), true, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        view.update(cx, |v, cx| {
            let current_bot = v.bots[0].clone();
            v.ensure_connector_inputs(&current_bot, window, cx);
            assert_eq!(
                v.connectors
                    .tg_users
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .value()
                    .as_str(),
                "777",
                "approved access request must sync updated allowlist into clean connector input (U-07)"
            );
            assert_eq!(
                v.connectors
                    .tg_chats
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .value()
                    .as_str(),
                "888"
            );
        });
    });
}

#[gpui::test]
fn u14_remote_session_refused_names_remote_host_on_run_look_around(cx: &mut TestAppContext) {
    use crate::hosts::HostId;
    use krill_proto::bots::BotSessionRefusal;

    let bot = sample_bot("bot-u14", "RemoteBot");
    let bot_id = bot.id.clone();
    let bot_bg = bot.clone();
    let rpc: BotRpcCall = Arc::new(move |r| match r {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot_bg.clone()])),
        BotRpcRequest::RunLookAround { .. } => Ok(BotRpcResponse::SessionRefused(Box::new(
            BotSessionRefusal::cli_too_old("claude", "0.1.0", "1.0.0"),
        ))),
        _ => Ok(BotRpcResponse::Ok),
    });
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            let remote = HostId::Remote("mac-studio".into());
            v.host = remote.clone();
            v.available_hosts = vec![(remote, "Mac Studio".into(), None)];
            v.run_look_around(bot_id.clone(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.read_entity(&view, |v, _| {
        let err = v.error.as_deref().expect("refusal error shown");
        assert!(
            err.contains("Mac Studio"),
            "remote SessionRefused must name the remote host instead of 'this computer' (U-14): {err}"
        );
    });
}

#[gpui::test]
fn u20_new_bot_try_submit_commits_korean_ime_preedit(cx: &mut TestAppContext) {
    use super::new_bot::{HostChoice, NewBot};
    use crate::hosts::HostId;
    use gpui::EntityInputHandler as _;

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let state = Arc::new(Mutex::new(MockState::default()));
    let rpc = make_mock_rpc(state.clone());
    let (dialog, vcx) = cx.add_window_view(|window, cx| {
        NewBot::new(
            vec![HostChoice {
                id: HostId::Local,
                label: "Local".into(),
                rpc,
            }],
            Vec::new(),
            None,
            window,
            cx,
        )
    });
    vcx.run_until_parked();

    vcx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.name.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, "한글봇", None, window, cx);
            });
            d.try_submit(Some(window), cx);
        });
    });
    vcx.run_until_parked();
    let created_name = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .find_map(|r| match r {
            BotRpcRequest::CreateBotV2(p) => Some(p.base.name.clone()),
            _ => None,
        })
        .expect("NewBot try_submit with Korean IME preedit must submit CreateBotV2 (U-20)");
    assert_eq!(created_name, "한글봇");
}

#[gpui::test]
fn structured_bot_settings_updates_preserve_sessions_in_place_while_legacy_pty_restarts(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{
        BotAgentModel, BotAgentModels, BotEngineMode, BotSessionKind, BotSessionLifecycle,
        FieldPatch, UpdateBotParams,
    };

    let mut mock = MockState::default();
    let mut s_bot = sample_bot("struct-bot", "Struct Bot");
    s_bot.agent_id = "claude".to_owned();
    s_bot.model = Some("sonnet".to_owned());
    s_bot.effort = Some("medium".to_owned());
    let s_id = s_bot.id.clone();
    let s_created = s_bot.created_at_ms;
    mock.bots.push(s_bot);
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(71),
        bot_id: s_id.clone(),
        link_id: None,
        pid: 0,
        live: false,
        working: false,
        label: "Home".to_owned(),
        created_at_ms: s_created + 100,
        kind: BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: BotEngineMode::Structured,
        lifecycle: BotSessionLifecycle::AtRest,
        active_agent_id: Some("claude".to_owned()),
        staged_agent_id: None,
    });

    let mut p_bot = sample_bot("pty-bot", "PTY Bot");
    p_bot.agent_id = "claude".to_owned();
    p_bot.model = Some("sonnet".to_owned());
    let p_id = p_bot.id.clone();
    let p_created = p_bot.created_at_ms;
    mock.bots.push(p_bot);
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(72),
        bot_id: p_id.clone(),
        link_id: None,
        pid: 2222,
        live: true,
        working: false,
        label: "Home".to_owned(),
        created_at_ms: p_created + 100,
        kind: BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: BotEngineMode::Pty,
        lifecycle: BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    });

    mock.agent_models.insert(
        "codex".to_owned(),
        BotAgentModels {
            models: vec![BotAgentModel {
                id: "gpt-5.4".to_owned(),
                label: "GPT-5.4".to_owned(),
            }],
            reason: None,
        },
    );

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&s_id, DetailTab::Settings, cx);
        });
    });
    vcx.run_until_parked();

    // 1. Model/effort change on Structured/AtRest bot applies live with ZERO RestartBotSession.
    let model_params = UpdateBotParams {
        model: FieldPatch::Set("opus".to_owned()),
        effort: FieldPatch::Set("high".to_owned()),
        ..super::settings_root::patch(&state.lock().unwrap().bots[0])
    };
    vcx.update(|_, cx| view.update(cx, |v, cx| v.patch_bot(model_params, cx)));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(
            v.sessions_for_bot(&s_id).len(),
            1,
            "structured model update must preserve session in place"
        );
        assert_eq!(
            v.settings.runtime_change_notice,
            Some((
                s_id.clone(),
                super::settings::RuntimeChangeNotice::LiveUpdated
            ))
        );
    });
    assert!(
        !state.lock().unwrap().requests.iter().any(
            |r| matches!(r, BotRpcRequest::RestartBotSession { bot_id, .. } if bot_id == &s_id)
        ),
        "structured/at-rest model update must not restart session"
    );

    // 2. Switching provider (claude -> codex) preserves session in place and updates active_agent_id.
    let switch_params = UpdateBotParams {
        agent_id: Some("codex".to_owned()),
        model: FieldPatch::Clear,
        effort: FieldPatch::Clear,
        ..super::settings_root::patch(&state.lock().unwrap().bots[0])
    };
    vcx.update(|_, cx| view.update(cx, |v, cx| v.patch_bot(switch_params, cx)));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        let sessions = v.sessions_for_bot(&s_id);
        assert_eq!(
            sessions.len(),
            1,
            "in-place provider switch must preserve existing chat sessions"
        );
        assert_eq!(sessions[0].active_agent_id.as_deref(), Some("codex"));
        assert_eq!(
            v.settings.runtime_change_notice,
            Some((
                s_id.clone(),
                super::settings::RuntimeChangeNotice::AgentSwitchedInPlace
            ))
        );
    });

    // 3. Switching provider while working stages the switch without dropping history.
    vcx.update(|_, cx| {
        view.update(cx, |v, _| {
            if let Some(sess) = v.bot_sessions.iter_mut().find(|s| s.bot_id == s_id) {
                sess.working = true;
            }
        });
    });
    let staged_params = UpdateBotParams {
        agent_id: Some("claude".to_owned()),
        ..super::settings_root::patch(&state.lock().unwrap().bots[0])
    };
    vcx.update(|_, cx| view.update(cx, |v, cx| v.patch_bot(staged_params, cx)));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        let sessions = v.sessions_for_bot(&s_id);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].staged_agent_id.as_deref(), Some("claude"));
        assert_eq!(
            v.settings.runtime_change_notice,
            Some((
                s_id.clone(),
                super::settings::RuntimeChangeNotice::SwitchStaged
            ))
        );
    });

    // 4. Changing workspace still resets sessions with SessionReset.
    let ws_params = UpdateBotParams {
        workspace: FieldPatch::Set("/tmp/new-workspace".to_owned()),
        ..super::settings_root::patch(&state.lock().unwrap().bots[0])
    };
    vcx.update(|_, cx| view.update(cx, |v, cx| v.patch_bot(ws_params, cx)));
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(
            v.sessions_for_bot(&s_id).is_empty(),
            "workspace change must still reset existing sessions"
        );
        assert_eq!(
            v.settings.runtime_change_notice,
            Some((
                s_id.clone(),
                super::settings::RuntimeChangeNotice::SessionReset
            ))
        );
    });

    // 5. Legacy live PTY bot changing model now applies in-place with ZERO RestartBotSession.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&p_id, DetailTab::Settings, cx);
        });
    });
    vcx.run_until_parked();
    let pty_model_params = UpdateBotParams {
        model: FieldPatch::Set("opus".to_owned()),
        ..super::settings_root::patch(&state.lock().unwrap().bots[1])
    };
    vcx.update(|_, cx| view.update(cx, |v, cx| v.patch_bot(pty_model_params, cx)));
    vcx.run_until_parked();

    assert!(
        !state.lock().unwrap().requests.iter().any(
            |r| matches!(r, BotRpcRequest::RestartBotSession { bot_id, .. } if bot_id == &p_id)
        ),
        "UpdateBot must never auto-restart sessions; all 8 providers apply updates in-place"
    );
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(
            v.settings.runtime_change_notice,
            Some((
                p_id.clone(),
                super::settings::RuntimeChangeNotice::LiveUpdated
            ))
        );
    });
}

#[gpui::test]
fn bot_item_comment_box_cmd_v_pastes_clipboard_images_and_submits_with_empty_text(
    cx: &mut TestAppContext,
) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    let mut work = sample_item("bot-1", "work", 10, BotItemStatus::Working);
    work.last_activity_at_ms = now;
    mock.items.push(work);

    let mut ask = sample_item("bot-1", "ask", 11, BotItemStatus::NeedsYou);
    ask.last_activity_at_ms = now;
    ask.events.push(BotItemEvent {
        id: 2,
        item_uid: "ask".to_owned(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: BotId::new("bot-1").unwrap(),
            session_id: None,
        },
        text: "Need decisions".to_owned(),
        decisions: vec![
            BotItemDecision {
                question: "Ship tonight?".to_owned(),
                options: vec!["Yes".to_owned(), "No".to_owned()],
                recommended: Some(0),
                multi: false,
            },
            BotItemDecision {
                question: "Notify team?".to_owned(),
                options: vec!["Slack".to_owned(), "Skip".to_owned()],
                recommended: None,
                multi: false,
            },
        ],
        created_at_ms: now,
    });
    mock.items.push(ask);

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(340.), px(900.)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    let click = |vcx: &mut VisualTestContext, sel: &'static str| {
        let at = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        vcx.simulate_click(at.center(), Modifiers::default());
        vcx.run_until_parked();
    };

    // 1. Open regular Working item, focus its comment box, paste a PNG clipboard image, and send with empty text.
    click(vcx, "bot-home-item-work");
    assert!(vcx.debug_bounds("bot-item-comment-box").is_some());

    let png_bytes = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let png = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes.clone());
    vcx.write_to_clipboard(gpui::ClipboardItem::new_image(&png));
    vcx.update(|window, cx| {
        let inp = view
            .read(cx)
            .items
            .comment_inputs
            .get("work")
            .unwrap()
            .clone();
        inp.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();

    let saved_png = vcx.update(|_, cx| {
        let v = view.read(cx);
        let atts = v
            .items
            .attachments
            .get("work")
            .expect("clipboard PNG must be attached");
        assert_eq!(atts.len(), 1);
        let inp = v.items.comment_inputs.get("work").unwrap();
        assert_eq!(
            inp.read(cx).value().as_ref(),
            "",
            "image paste must stop propagation and leave textarea empty"
        );
        atts[0].clone()
    });
    assert_eq!(saved_png.extension().and_then(|e| e.to_str()), Some("png"));
    assert_eq!(std::fs::read(&saved_png).unwrap(), png_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&saved_png).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert!(vcx.debug_bounds("bot-item-attachment-0").is_some());
    assert!(vcx.debug_bounds("bot-item-attachment-remove-0").is_some());

    // Clicking Send with empty text submits the pasted image attachment and clears draft attachments.
    click(vcx, "bot-item-comment-send");
    let expected_png_bullet = format!("- {}", saved_png.display());
    assert!(
        state.lock().unwrap().requests.iter().any(|r| matches!(
            r,
            BotRpcRequest::FollowUpBotItem { item_id, text, request_id: Some(req_id) }
                if item_id == "work"
                    && text.contains(&expected_png_bullet)
                    && req_id.starts_with("desk-fu-")
        )),
        "expected FollowUpBotItem carrying pasted image path"
    );
    vcx.update(|_, cx| assert!(!view.read(cx).items.attachments.contains_key("work")));
    assert!(vcx.debug_bounds("bot-item-attachment-0").is_none());

    // 2. Open NeedsYou question item, paste JPEG bytes declared as PNG (magic-byte sniffed as .jpg),
    //    and submit via question reply flow with empty text.
    click(vcx, "bot-item-back");
    click(vcx, "bot-home-item-ask");
    let fake_jpg_bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    let fake_jpg = gpui::Image::from_bytes(gpui::ImageFormat::Png, fake_jpg_bytes.clone());
    vcx.write_to_clipboard(gpui::ClipboardItem::new_image(&fake_jpg));
    vcx.update(|window, cx| {
        let inp = view
            .read(cx)
            .items
            .comment_inputs
            .get("ask")
            .unwrap()
            .clone();
        inp.update(cx, |s, cx| s.focus(window, cx));
        // Exercise the OS menu `Edit -> Paste` forwarding path as well.
        let handle = view
            .read(cx)
            .focused_item_comment_handle(window, cx)
            .expect("focused comment input handle");
        handle.dispatch_action(&gpui_component::input::Paste, window, cx);
    });
    vcx.run_until_parked();

    let saved_jpg = vcx.update(|_, cx| {
        let atts = view
            .read(cx)
            .items
            .attachments
            .get("ask")
            .expect("sniffed JPEG must be attached");
        assert_eq!(atts.len(), 1);
        atts[0].clone()
    });
    assert_eq!(saved_jpg.extension().and_then(|e| e.to_str()), Some("jpg"));
    assert_eq!(std::fs::read(&saved_jpg).unwrap(), fake_jpg_bytes);

    click(vcx, "bot-item-comment-send");
    let expected_jpg_bullet = format!("- {}", saved_jpg.display());
    assert!(
        state.lock().unwrap().requests.iter().any(|r| matches!(
            r,
            BotRpcRequest::AnswerBotItem {
                item_id,
                answer_text: Some(text),
                ..
            } if item_id == "ask" && text.contains(&expected_jpg_bullet)
        )),
        "expected AnswerBotItem carrying pasted image path"
    );
    vcx.update(|_, cx| assert!(!view.read(cx).items.attachments.contains_key("ask")));

    std::fs::remove_file(saved_png).ok();
    std::fs::remove_file(saved_jpg).ok();
}

#[gpui::test]
fn bot_item_comment_box_cmd_v_plain_text_passes_through_without_attaching(cx: &mut TestAppContext) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    let mut work = sample_item("bot-1", "work", 12, BotItemStatus::Working);
    work.last_activity_at_ms = now;
    mock.items.push(work);

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(340.), px(900.)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    let row = vcx.debug_bounds("bot-home-item-work").unwrap();
    vcx.simulate_click(row.center(), Modifiers::default());
    vcx.run_until_parked();

    // Plain text paste must NOT stop propagation and must insert into Textarea normally.
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string("plain reply text".into()));
    vcx.update(|window, cx| {
        let inp = view
            .read(cx)
            .items
            .comment_inputs
            .get("work")
            .unwrap()
            .clone();
        inp.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(!v.items.attachments.contains_key("work"));
        let inp = v.items.comment_inputs.get("work").unwrap();
        assert_eq!(inp.read(cx).value().as_ref(), "plain reply text");
    });
    assert!(vcx.debug_bounds("bot-item-attachment-0").is_none());

    // Rich text accompanied by an image representation (e.g. Word/Slack) must paste text, not attach.
    let icon = gpui::Image::from_bytes(
        gpui::ImageFormat::Tiff,
        vec![b'I', b'I', b'*', 0x00, 0x08, 0x00, 0x00, 0x00],
    );
    vcx.write_to_clipboard(gpui::ClipboardItem {
        entries: vec![
            gpui::ClipboardEntry::String(gpui::ClipboardString::new(" + more".into())),
            gpui::ClipboardEntry::Image(icon),
        ],
    });
    vcx.update(|window, cx| {
        let inp = view
            .read(cx)
            .items
            .comment_inputs
            .get("work")
            .unwrap()
            .clone();
        inp.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(!v.items.attachments.contains_key("work"));
        let inp = v.items.comment_inputs.get("work").unwrap();
        assert_eq!(inp.read(cx).value().as_ref(), "plain reply text + more");
    });
}

#[gpui::test]
fn bot_item_comment_box_cmd_v_dedup_multi_external_paths_and_remove(cx: &mut TestAppContext) {
    let now = super::now_unix_ms();
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "PR Bot"));
    let mut work = sample_item("bot-1", "work", 13, BotItemStatus::Working);
    work.last_activity_at_ms = now;
    mock.items.push(work);

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state);
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(340.), px(900.)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&BotId::new("bot-1").unwrap(), DetailTab::Items, cx);
        });
    });
    vcx.run_until_parked();

    let click = |vcx: &mut VisualTestContext, sel: &'static str| {
        let at = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        vcx.simulate_click(at.center(), Modifiers::default());
        vcx.run_until_parked();
    };
    click(vcx, "bot-home-item-work");

    let paste = |vcx: &mut VisualTestContext, item: gpui::ClipboardItem| {
        vcx.write_to_clipboard(item);
        vcx.update(|window, cx| {
            let inp = view
                .read(cx)
                .items
                .comment_inputs
                .get("work")
                .unwrap()
                .clone();
            inp.update(cx, |s, cx| s.focus(window, cx));
            window.dispatch_action(Box::new(gpui_component::input::Paste), cx);
        });
        vcx.run_until_parked();
    };

    let img_a = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xAA],
    );
    let img_b = gpui::Image::from_bytes(
        gpui::ImageFormat::Gif,
        b"GIF89a\x01\x00\x01\x00\x00".to_vec(),
    );
    let img_c = gpui::Image::from_bytes(
        gpui::ImageFormat::Webp,
        b"RIFF\x0c\x00\x00\x00WEBPVP8 ".to_vec(),
    );

    // 1. Duplicate paste of image A deduplicates.
    paste(vcx, gpui::ClipboardItem::new_image(&img_a));
    paste(vcx, gpui::ClipboardItem::new_image(&img_a));
    vcx.update(|_, cx| {
        assert_eq!(
            view.read(cx).items.attachments.get("work").map(Vec::len),
            Some(1)
        );
    });

    // 2. Second distinct image B appends cleanly.
    paste(vcx, gpui::ClipboardItem::new_image(&img_b));
    vcx.update(|_, cx| {
        assert_eq!(
            view.read(cx).items.attachments.get("work").map(Vec::len),
            Some(2)
        );
    });
    assert!(vcx.debug_bounds("bot-item-attachment-0").is_some());
    assert!(vcx.debug_bounds("bot-item-attachment-1").is_some());

    // 3. Copied existing image file via ExternalPaths attaches original path (not Finder icon TIFF).
    let tmp_dir = std::env::temp_dir().join(format!("krill-bot-paste-{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let external_img = tmp_dir.join("copied-shot.png");
    std::fs::write(&external_img, b"png").unwrap();
    paste(
        vcx,
        gpui::ClipboardItem {
            entries: vec![
                gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                    vec![external_img.clone()].into(),
                )),
                gpui::ClipboardEntry::String(gpui::ClipboardString::new("copied-shot.png".into())),
                gpui::ClipboardEntry::Image(img_c.clone()),
            ],
        },
    );
    vcx.update(|_, cx| {
        let atts = view.read(cx).items.attachments.get("work").unwrap();
        assert_eq!(atts.len(), 3);
        assert_eq!(atts[2], external_img);
    });

    // 4. Dead screenshot temp path + filename String + real image C falls back to saving image C.
    paste(
        vcx,
        gpui::ClipboardItem {
            entries: vec![
                gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                    vec![tmp_dir.join("deleted-shot.png")].into(),
                )),
                gpui::ClipboardEntry::String(gpui::ClipboardString::new("deleted-shot.png".into())),
                gpui::ClipboardEntry::Image(img_c),
            ],
        },
    );
    let all_paths = vcx.update(|_, cx| {
        let atts = view.read(cx).items.attachments.get("work").unwrap().clone();
        assert_eq!(atts.len(), 4);
        assert_eq!(atts[3].extension().and_then(|e| e.to_str()), Some("webp"));
        atts
    });

    // 5. Removing pasted attachments via the `x` button updates state and cleans up the map entry.
    click(vcx, "bot-item-attachment-remove-0");
    vcx.update(|_, cx| {
        let atts = view.read(cx).items.attachments.get("work").unwrap();
        assert_eq!(atts.len(), 3);
        assert_eq!(atts[0], all_paths[1]);
    });
    for _ in 0..3 {
        click(vcx, "bot-item-attachment-remove-0");
    }
    vcx.update(|_, cx| assert!(!view.read(cx).items.attachments.contains_key("work")));
    assert!(vcx.debug_bounds("bot-item-attachment-0").is_none());

    // 6. Remote host never attaches unreachable local temp files.
    vcx.update(|_, cx| {
        view.update(cx, |v, _| {
            v.host = crate::hosts::HostId::Remote("mac-mini".into());
        });
    });
    paste(vcx, gpui::ClipboardItem::new_image(&img_a));
    vcx.update(|_, cx| assert!(!view.read(cx).items.attachments.contains_key("work")));

    for p in all_paths {
        if p != external_img {
            std::fs::remove_file(p).ok();
        }
    }
    std::fs::remove_dir_all(tmp_dir).ok();
}

#[gpui::test]
fn all_eight_bot_runtimes_are_structured_zero_pty_and_switch_in_place_emitting_detach_event(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{
        BotEngineMode, BotSessionKind, BotSessionLifecycle, FieldPatch, UpdateBotParams,
    };

    // 1. All 8 BOT_RUNTIMES report structured support and infer (Structured, AtRest) at pid=0.
    assert_eq!(super::rpc::BOT_RUNTIMES.len(), 8);
    for rt in super::rpc::BOT_RUNTIMES {
        assert!(
            super::rpc::supports_structured_engine_for_agent(rt.id),
            "runtime {} must be structured zero-PTY",
            rt.id
        );
        assert_eq!(
            super::rpc::inferred_started_session_mode(rt.id, 0),
            (BotEngineMode::Structured, BotSessionLifecycle::AtRest),
            "runtime {} pid=0 must infer (Structured, AtRest)",
            rt.id
        );
        let summary = BotSessionSummary {
            session_id: SessionId(1),
            bot_id: BotId::new("b-all").unwrap(),
            link_id: None,
            pid: 0,
            live: false,
            working: false,
            label: "Home".into(),
            created_at_ms: 1,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: BotEngineMode::Pty,
            lifecycle: BotSessionLifecycle::AtRest,
            active_agent_id: Some(rt.id.to_owned()),
            staged_agent_id: None,
        };
        assert!(
            super::rpc::is_structured_bot_session(Some(&summary), None),
            "AtRest session on {} must be recognized as structured",
            rt.id
        );
    }

    // 2. Switching across all 8 providers via patch_bot emits BotProviderSwitching proactively,
    //    never invokes RestartBotSession, preserves sessions, and transitions to (Structured, AtRest).
    let mut mock = MockState::default();
    let mut bot = sample_bot("zero-pty-bot", "Zero PTY Bot");
    bot.agent_id = "claude".to_owned();
    let bid = bot.id.clone();
    let created = bot.created_at_ms;
    mock.bots.push(bot);
    mock.sessions.push(BotSessionSummary {
        session_id: SessionId(901),
        bot_id: bid.clone(),
        link_id: None,
        pid: 4444,
        live: true,
        working: false,
        label: "Home".to_owned(),
        created_at_ms: created + 10,
        kind: BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: BotEngineMode::Pty,
        lifecycle: BotSessionLifecycle::Live,
        active_agent_id: Some("claude".to_owned()),
        staged_agent_id: None,
    });

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    let switching_events: Arc<Mutex<Vec<super::BotProviderSwitching>>> =
        Arc::new(Mutex::new(Vec::new()));
    let switching_sink = switching_events.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, ev: &super::BotProviderSwitching, _| {
            switching_sink.lock().unwrap().push(ev.clone());
        })
        .detach();
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bid, DetailTab::Settings, cx);
        });
    });
    vcx.run_until_parked();

    for target in [
        "agy", "opencode", "cursor", "pi", "omp", "grok", "codex", "claude",
    ] {
        let params = UpdateBotParams {
            agent_id: Some(target.to_owned()),
            model: FieldPatch::Clear,
            effort: FieldPatch::Clear,
            ..super::settings_root::patch(&state.lock().unwrap().bots[0])
        };
        vcx.update(|_, cx| view.update(cx, |v, cx| v.patch_bot(params, cx)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let v = view.read(cx);
            let sessions = v.sessions_for_bot(&bid);
            assert_eq!(
                sessions.len(),
                1,
                "provider {target} switch must preserve session"
            );
            assert_eq!(sessions[0].session_id, SessionId(901));
            assert_eq!(sessions[0].active_agent_id.as_deref(), Some(target));
            assert_eq!(sessions[0].engine_mode, BotEngineMode::Structured);
            assert_eq!(sessions[0].lifecycle, BotSessionLifecycle::AtRest);
        });
    }

    assert_eq!(
        switching_events.lock().unwrap().len(),
        8,
        "each provider switch must proactively emit BotProviderSwitching"
    );
    assert!(
        !state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| matches!(r, BotRpcRequest::RestartBotSession { .. })),
        "zero-PTY provider switches must never send RestartBotSession"
    );
}

#[gpui::test]
fn desktop_item_followup_routes_delivery_notices_and_non_needs_you_statuses(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotItemFollowUpDelivery, BotItemFollowUpResult};

    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Worker Bot"));
    let mut work = sample_item("bot-1", "work", 1, BotItemStatus::Working);
    work.last_activity_at_ms = super::now_unix_ms();
    mock.items.push(work.clone());
    for (uid, num, status) in [
        ("wait", 2, BotItemStatus::Waiting),
        ("plan", 3, BotItemStatus::Planned),
        ("done", 4, BotItemStatus::Done),
        ("canc", 5, BotItemStatus::Canceled),
    ] {
        let mut it = sample_item("bot-1", uid, num, status);
        it.last_activity_at_ms = super::now_unix_ms();
        mock.items.push(it);
    }

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        crate::i18n::set_language(crate::i18n::Language::Ko, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(420.), px(900.)));
    vcx.run_until_parked();
    let bid = BotId::new("bot-1").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bid, DetailTab::Items, cx);
            v.open_home_item("work".to_owned(), cx);
        });
    });
    vcx.run_until_parked();

    let cases = [
        (
            BotItemFollowUpDelivery::Delivered,
            "worker_session",
            "실행 중인 워커에 전달됨",
            "Delivered to active worker",
        ),
        (
            BotItemFollowUpDelivery::Delivered,
            "bot_home",
            "봇 홈에 전달됨",
            "Delivered to bot home",
        ),
        (
            BotItemFollowUpDelivery::Queued,
            "worker_session",
            "워커 대기열에 등록됨",
            "Queued for worker",
        ),
    ];

    let mut seen_ids = std::collections::BTreeSet::new();
    for (idx, (delivery, routed_to, expected_ko, expected_en)) in cases.iter().enumerate() {
        let mut updated = work.clone();
        updated.events.push(BotItemEvent {
            id: 100 + idx as u64,
            item_uid: "work".to_owned(),
            kind: BotItemEventKind::Commented,
            actor: BotItemActor::Owner { device: None },
            text: format!("follow up {idx}"),
            decisions: Vec::new(),
            created_at_ms: 1_700_000_001_000 + idx as u64,
        });
        state.lock().unwrap().followup_override = Some(Ok(BotItemFollowUpResult {
            item: updated,
            delivery: *delivery,
            routed_to: (*routed_to).to_owned(),
            dispatch_id: Some("disp-1".to_owned()),
            reason: None,
        }));
        let lang = if idx % 2 == 0 {
            crate::i18n::Language::Ko
        } else {
            crate::i18n::Language::En
        };
        let expected_msg = if lang == crate::i18n::Language::Ko {
            *expected_ko
        } else {
            *expected_en
        };
        vcx.update(|_, cx| {
            crate::i18n::set_language(lang, cx);
            view.update(cx, |v, cx| {
                v.send_item_comment("work".to_owned(), &format!("follow up {idx}"), None, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let v = view.read(cx);
            assert_eq!(v.error, None);
            assert_eq!(v.notice.as_deref(), Some(expected_msg));
        });
        let last_req = state.lock().unwrap().requests.last().cloned();
        match last_req {
            Some(BotRpcRequest::FollowUpBotItem {
                item_id,
                text,
                request_id: Some(req_id),
            }) => {
                assert_eq!(item_id, "work");
                assert_eq!(text, format!("follow up {idx}"));
                assert!(req_id.starts_with("desk-fu-"), "unexpected id: {req_id}");
                assert!(seen_ids.insert(req_id), "request_id must be unique");
            }
            other => panic!("expected FollowUpBotItem, got {other:?}"),
        }
    }

    // Waiting / Planned / Done / Canceled also route through FollowUpBotItem (including modal).
    state.lock().unwrap().followup_override = None;
    for uid in ["wait", "plan", "done", "canc"] {
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                if uid == "done" {
                    v.submit_modal_item_comment(uid.to_owned(), &format!("note {uid}"), None, cx);
                } else {
                    v.send_item_comment(uid.to_owned(), &format!("note {uid}"), None, cx);
                }
            });
        });
        vcx.run_until_parked();
        let last_req = state.lock().unwrap().requests.last().cloned();
        assert!(
            matches!(
                &last_req,
                Some(BotRpcRequest::FollowUpBotItem {
                    item_id,
                    request_id: Some(_),
                    ..
                }) if item_id == uid
            ),
            "expected FollowUpBotItem for {uid}, got {last_req:?}"
        );
    }
    vcx.update(|_, cx| crate::i18n::set_language(crate::i18n::Language::En, cx));
}

#[gpui::test]
fn desktop_item_followup_rejected_paused_preserves_draft_and_retries(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotItemFollowUpDelivery, BotItemFollowUpResult};

    let mut mock = MockState::default();
    let mut bot = sample_bot("bot-1", "Paused Bot");
    bot.paused = true;
    mock.bots.push(bot);
    let mut work = sample_item("bot-1", "work", 7, BotItemStatus::Working);
    work.last_activity_at_ms = super::now_unix_ms();
    mock.items.push(work.clone());
    mock.followup_override = Some(Ok(BotItemFollowUpResult {
        item: work.clone(),
        delivery: BotItemFollowUpDelivery::Rejected,
        routed_to: "bot_home".to_owned(),
        dispatch_id: None,
        reason: Some("bot is paused".to_owned()),
    }));

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        crate::i18n::set_language(crate::i18n::Language::Ko, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(420.), px(1200.)));
    vcx.run_until_parked();
    let bid = BotId::new("bot-1").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bid, DetailTab::Items, cx);
            v.open_home_item("work".to_owned(), cx);
            v.items
                .attachments
                .insert("work".to_owned(), vec!["/tmp/spec.txt".into()]);
            v.send_item_comment("work".to_owned(), "Keep this draft", None, cx);
        });
    });
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(
            v.error.as_deref(),
            Some("봇이 일시정지되어 전달할 수 없습니다")
        );
        assert_eq!(v.notice, None);
        assert!(!v.items.attachments.contains_key("work"));
        let failed = v
            .items
            .failed_comments
            .get("work")
            .expect("panel moves rejected draft to Retry card");
        assert_eq!(failed.len(), 1);
        assert!(failed[0].follow_up);
        assert!(failed[0].text.contains("Keep this draft"));
        assert!(failed[0].text.contains("/tmp/spec.txt"));
    });
    assert_eq!(
        state.lock().unwrap().items[0].events.len(),
        1,
        "rejected follow-up must not save comment"
    );

    // Unpause bot and click Retry -> retries via FollowUpBotItem and clears failed card.
    {
        let mut st = state.lock().unwrap();
        st.bots[0].paused = false;
        st.followup_override = None;
    }
    vcx.update(|_, cx| {
        crate::i18n::set_language(crate::i18n::Language::En, cx);
        view.update(cx, |_, cx| cx.notify());
    });
    vcx.run_until_parked();
    let btn = vcx
        .debug_bounds("bot-item-failed-retry-1")
        .expect("failed retry button rendered");
    vcx.simulate_click(btn.center(), Modifiers::default());
    vcx.run_until_parked();
    let reqs = state.lock().unwrap().requests.clone();
    let fu_count = reqs
        .iter()
        .filter(
            |r| matches!(r, BotRpcRequest::FollowUpBotItem { item_id, .. } if item_id == "work"),
        )
        .count();
    assert_eq!(
        fu_count,
        2,
        "Retry must resend via FollowUpBotItem (btn={btn:?}, busy={})",
        vcx.update(|_, cx| view.read(cx).items.busy)
    );
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.error, None);
        assert_eq!(v.notice.as_deref(), Some("Delivered to bot home"));
        assert!(
            v.items
                .failed_comments
                .get("work")
                .is_none_or(Vec::is_empty)
        );
    });

    // Modal mode: Rejected leaves the draft in the Textarea instead of creating a Retry card.
    state.lock().unwrap().followup_override = Some(Ok(BotItemFollowUpResult {
        item: work,
        delivery: BotItemFollowUpDelivery::Rejected,
        routed_to: "bot_home".to_owned(),
        dispatch_id: None,
        reason: Some("bot is paused".to_owned()),
    }));
    let modal_inp = vcx.update(|window, cx| {
        let inp = cx.new(|cx| gpui_component::input::TextareaState::new(window, cx));
        inp.update(cx, |s, cx| s.set_value("Modal draft", window, cx));
        view.update(cx, |v, cx| {
            v.mode = super::Mode::Modal;
            v.items.failed_comments.remove("work");
            v.submit_modal_item_comment("work".to_owned(), "Modal draft", Some(inp.clone()), cx);
        });
        inp
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(
            v.error.as_deref(),
            Some("Cannot deliver while bot is paused")
        );
        assert_eq!(modal_inp.read(cx).value().as_ref(), "Modal draft");
        assert!(
            v.items
                .failed_comments
                .get("work")
                .is_none_or(Vec::is_empty)
        );
    });
}

#[gpui::test]
fn desktop_item_followup_legacy_daemon_falls_back_to_add_item_comment(cx: &mut TestAppContext) {
    let mut mock = MockState::default();
    mock.bots.push(sample_bot("bot-1", "Legacy Bot"));
    let mut work = sample_item("bot-1", "work", 9, BotItemStatus::Working);
    work.last_activity_at_ms = super::now_unix_ms();
    mock.items.push(work);
    mock.followup_override = Some(Err(
        "unknown variant `FollowUpBotItem`, expected one of `ListBots`".to_owned(),
    ));

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(420.), px(900.)));
    vcx.run_until_parked();
    let bid = BotId::new("bot-1").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bid, DetailTab::Items, cx);
            v.open_home_item("work".to_owned(), cx);
            v.items
                .attachments
                .insert("work".to_owned(), vec!["/tmp/log.txt".into()]);
            v.send_item_comment("work".to_owned(), "Fallback note", None, cx);
        });
    });
    vcx.run_until_parked();

    let reqs = state.lock().unwrap().requests.clone();
    assert!(
        reqs.iter().any(
            |r| matches!(r, BotRpcRequest::FollowUpBotItem { item_id, .. } if item_id == "work")
        )
    );
    assert!(reqs.iter().any(|r| matches!(
        r,
        BotRpcRequest::AddItemComment { item_id, text, .. }
            if item_id == "work" && text.contains("Fallback note") && text.contains("/tmp/log.txt")
    )));
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.error, None);
        assert!(!v.items.attachments.contains_key("work"));
    });
    assert!(
        state.lock().unwrap().items[0]
            .events
            .iter()
            .any(|e| e.text.contains("Fallback note"))
    );
}

#[gpui::test]
fn desktop_item_followup_preserves_needs_you_answer_and_reply_hidden_side_comment(
    cx: &mut TestAppContext,
) {
    let mut mock = MockState::default();
    let bot = sample_bot("bot-1", "Decision Bot");
    mock.bots.push(bot.clone());
    let mut ask_item = sample_item("bot-1", "ask-item", 11, BotItemStatus::NeedsYou);
    ask_item.events = vec![BotItemEvent {
        id: 50,
        item_uid: "ask-item".to_owned(),
        kind: BotItemEventKind::Commented,
        actor: BotItemActor::Bot {
            bot_id: bot.id.clone(),
            session_id: None,
        },
        text: "Proceed?".to_owned(),
        decisions: vec![BotItemDecision {
            question: "Proceed?".to_owned(),
            options: vec!["Yes".to_owned(), "No".to_owned()],
            recommended: Some(0),
            multi: false,
        }],
        created_at_ms: 1_700_000_000_000,
    }];
    ask_item.last_activity_at_ms = super::now_unix_ms();
    mock.items.push(ask_item);

    let state = Arc::new(Mutex::new(mock));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let rpc = make_mock_rpc(state.clone());
    let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
    vcx.simulate_resize(gpui::size(px(420.), px(900.)));
    vcx.run_until_parked();
    let bid = BotId::new("bot-1").unwrap();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.show_in_panel(&bid, DetailTab::Items, cx);
            v.open_home_item("ask-item".to_owned(), cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            // 1) reply_hidden set (ITEM-9) -> side comment only (AddItemComment).
            v.items.reply_hidden.insert("ask-item".to_owned(), 50);
            v.send_item_comment("ask-item".to_owned(), "Just a side memo", None, cx);
        });
    });
    vcx.run_until_parked();
    let reqs_side = state.lock().unwrap().requests.clone();
    assert!(
        reqs_side.iter().any(|r| matches!(
            r,
            BotRpcRequest::AddItemComment { item_id, text, .. }
                if item_id == "ask-item" && text == "Just a side memo"
        )),
        "expected AddItemComment for reply_hidden side memo, got {reqs_side:?}"
    );
    assert!(
        !reqs_side.iter().any(|r| matches!(
            r,
            BotRpcRequest::FollowUpBotItem { item_id, text, .. }
                if item_id == "ask-item" && text == "Just a side memo"
        )),
        "reply_hidden side memo must not send FollowUpBotItem"
    );

    // 2) Clear reply_hidden -> default NeedsYou reply uses AnswerBotItem.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.items.reply_hidden.remove("ask-item");
            v.send_item_comment("ask-item".to_owned(), "Go ahead", None, cx);
        });
    });
    vcx.run_until_parked();
    let reqs_ans = state.lock().unwrap().requests.clone();
    assert!(
        reqs_ans.iter().any(|r| matches!(
            r,
            BotRpcRequest::AnswerBotItem {
                item_id,
                answer_text: Some(text),
                ..
            } | BotRpcRequest::AnswerBotItemWithOptions {
                item_id,
                answer_text: Some(text),
                ..
            } if item_id == "ask-item" && text == "Go ahead"
        )),
        "expected AnswerBotItem for NeedsYou reply, got {reqs_ans:?}"
    );
}
