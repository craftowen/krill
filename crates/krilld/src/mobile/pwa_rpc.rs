//! 모바일 JSON 요청을 기존 IPC·M8 원자 저장소로 연결한다. 인증 전에는 호출하지 않는다.
use super::devices::hex;
use super::e2ee::{invalid, random};
use crate::bots::workroom;
use crate::registry::Registry;
use krill_proto::os::{
    ffi::{OsStrExt, OsStringExt},
    fs::{DirBuilderExt, OpenOptionsExt},
    net::UnixStream,
};
use krill_proto::{
    SessionId,
    control::{self, Create, Program, Reply, Request},
    input::{Input, InputAck, InputId, InputResult},
    ipc::{self, ClientRole, ServerHello},
    orchestration::OrchestrationStore,
    screen::{Attach, Msg, Seq, Stream},
    usage::{ProviderKind, UsageReply, UsageRequest},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

mod command_catalog;
pub(super) mod composer;
pub(crate) mod composer_status;
mod drops;
pub(super) mod feed;
pub(crate) use feed::notify_chat_session;
mod media;
mod mention_files;
pub(crate) use mention_files::compose_hangul_nfc;
mod requests;

const SNAPSHOT_MAX_DATA_BYTES: usize = ipc::MAX_FRAME.saturating_sub(256);

fn json_byte_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

fn truncate_string_value(value: &mut Value, max_chars: usize) {
    if let Value::String(text) = value
        && text.chars().count() > max_chars
    {
        let keep = text
            .char_indices()
            .nth(max_chars)
            .map_or(text.len(), |(idx, _)| idx);
        text.truncate(keep);
    }
}

fn trim_snapshot_card_lines(data: &mut Value, max_lines: usize, max_chars: usize) {
    let Some(cards) = data.get_mut("sessions").and_then(Value::as_array_mut) else {
        return;
    };
    for card in cards {
        let Some(lines) = card.get_mut("lines").and_then(Value::as_array_mut) else {
            continue;
        };
        if max_lines == 0 {
            lines.clear();
            continue;
        }
        if lines.len() > max_lines {
            let drain = lines.len() - max_lines;
            lines.drain(..drain);
        }
        for line in lines {
            truncate_string_value(line, max_chars);
        }
    }
}

fn trim_snapshot_card_fields(data: &mut Value, drop_command_context: bool) {
    let Some(cards) = data.get_mut("sessions").and_then(Value::as_array_mut) else {
        return;
    };
    for card in cards {
        for key in [
            "title",
            "foreground",
            "startup_stall",
            "turn_error",
            "cwd",
            "branch",
            "group_label",
            "group_path",
        ] {
            if let Some(value) = card.get_mut(key) {
                truncate_string_value(value, 200);
            }
        }
        if drop_command_context && let Some(obj) = card.as_object_mut() {
            obj.insert("command_context".into(), Value::Null);
        }
    }
}

fn trim_snapshot_secondary_sections(data: &mut Value) {
    if let Some(orch) = data.get_mut("orchestration").and_then(Value::as_object_mut) {
        for (key, limit) in [
            ("runs", 16),
            ("tasks", 32),
            ("gates", 16),
            ("questions", 16),
        ] {
            if let Some(items) = orch.get_mut(key).and_then(Value::as_array_mut) {
                if items.len() > limit {
                    items.truncate(limit);
                }
                for item in items {
                    if let Some(fields) = item.as_object_mut() {
                        for text_key in ["title", "summary", "body"] {
                            if let Some(val) = fields.get_mut(text_key) {
                                truncate_string_value(val, 240);
                            }
                        }
                    }
                }
            }
        }
    }
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    if let Some(qc) = data.get_mut("quick_commands").and_then(Value::as_array_mut) {
        qc.clear();
    }
}

/// Orders sessions before applying the 64-card mobile snapshot cap (`MOB-11`):
/// live sessions ahead of exited ones, bot sessions protected ahead of generic ones,
/// active attention states (`Waiting`/`Blocked`/`Working`) ahead of idle, then newest first.
fn prioritize_snapshot_sessions(
    sessions: &mut [crate::registry::MobileSessionRow],
    bot_session_ids: &HashSet<SessionId>,
) {
    sessions.sort_by_key(|row| {
        let exited = row.info.status.is_some();
        let is_bot = bot_session_ids.contains(&row.info.session);
        let state_rank: u8 = match row.status.state {
            control::AgentState::Waiting | control::AgentState::Blocked => 0,
            control::AgentState::Working => 1,
            control::AgentState::Done => 2,
            control::AgentState::Unknown => 3,
            control::AgentState::Exited => 4,
        };
        (
            exited,
            !is_bot,
            state_rank,
            std::cmp::Reverse(row.info.session.0),
        )
    });
}

pub(super) fn bound_snapshot_payload(data: &mut Value) {
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    trim_snapshot_card_lines(data, 1, 160);
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    trim_snapshot_card_lines(data, 0, 0);
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    trim_snapshot_card_fields(data, false);
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    trim_snapshot_card_fields(data, true);
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    trim_snapshot_secondary_sections(data);
    if json_byte_len(data) <= SNAPSHOT_MAX_DATA_BYTES {
        return;
    }
    if let Some(cards) = data.get_mut("sessions").and_then(Value::as_array_mut)
        && !cards.is_empty()
    {
        while !cards.is_empty()
            && json_byte_len(&Value::Array(cards.clone())) > SNAPSHOT_MAX_DATA_BYTES / 2
        {
            cards.pop();
        }
        if let Some(obj) = data.as_object_mut() {
            obj.insert("truncated".into(), Value::Bool(true));
        }
    }
    while json_byte_len(data) > SNAPSHOT_MAX_DATA_BYTES {
        let Some(cards) = data.get_mut("sessions").and_then(Value::as_array_mut) else {
            break;
        };
        if cards.pop().is_none() {
            break;
        }
        if let Some(obj) = data.as_object_mut() {
            obj.insert("truncated".into(), Value::Bool(true));
        }
    }
    if json_byte_len(data) > SNAPSHOT_MAX_DATA_BYTES
        && let Some(obj) = data.as_object_mut()
    {
        obj.insert(
            "orchestration".into(),
            json!({"runs":[],"tasks":[],"gates":[],"questions":[]}),
        );
        for key in ["workspaces", "repositories", "agents"] {
            if json_byte_len(&Value::Object(obj.clone())) <= SNAPSHOT_MAX_DATA_BYTES {
                break;
            }
            if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
                arr.clear();
            }
        }
    }
}

const BOT_PAGE_DEFAULT_LIMIT: usize = 50;
const BOT_PAGE_MAX_LIMIT: usize = 100;
const BOT_TEXT_DOC_MAX_BYTES: usize = 256 * 1024;
const MOBILE_FRAME_HEADROOM: usize = 32;
const BOT_STATE_FILES: &[&str] = &[
    "bots.json",
    "bot-items.db",
    "bot-items.db-wal",
    "bot-chats.db",
    "bot-chats.db-wal",
    "access_requests.json",
    "folders.json",
    "events.json",
    "groups.json",
    "group-threads.json",
    "group-messages.json",
    "group-turns.json",
    "group-meta.json",
    "suggestions.json",
    "offers.json",
    "scheduler-state.json",
    "bot-settings.json",
    "runtime-bindings.json",
];
const BOT_STATE_SMALL_CONTENT_FILES: &[&str] = &[
    "folders.json",
    "events.json",
    "groups.json",
    "suggestions.json",
    "offers.json",
];
const BOT_STATE_CONTENT_HASH_MAX_BYTES: u64 = 64 * 1024;

fn validate_bot_secret_ref(raw: &str) -> io::Result<String> {
    if raw.is_empty()
        || raw.len() > 256
        || raw != raw.trim()
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid());
    }
    Ok(raw.to_owned())
}

fn bot_secret_ref_allowed(bot: &krill_proto::bots::BotConfig, secret_ref: &str) -> bool {
    let id = bot.id.as_str();
    if secret_ref.starts_with(&format!("{id}:"))
        || secret_ref.starts_with(&format!("bot.{id}."))
        || secret_ref.starts_with(&format!("bot.{}.", bot.slug.as_str()))
    {
        return true;
    }
    let c = &bot.connectors;
    let refs = [
        c.telegram.secret_ref.as_deref(),
        c.slack.app_token_secret_ref.as_deref(),
        c.slack.bot_token_secret_ref.as_deref(),
        c.discord.bot_token_secret_ref.as_deref(),
        c.google.oauth_client_secret_ref.as_deref(),
        c.google.token_secret_ref.as_deref(),
        c.github.token_secret_ref.as_deref(),
        c.linear.api_key_secret_ref.as_deref(),
        c.composio.api_key_secret_ref.as_deref(),
    ];
    if refs.into_iter().flatten().any(|r| r == secret_ref) {
        return true;
    }
    bot.mcp_tools
        .iter()
        .filter_map(|t| t.secret_ref.as_deref())
        .any(|r| r == secret_ref)
}

fn parse_external_source(raw: &str) -> io::Result<krill_proto::bots::ExternalSource> {
    let trimmed = validate_bot_token(raw, 32)?;
    match trimmed.to_ascii_lowercase().as_str() {
        "telegram" => Ok(krill_proto::bots::ExternalSource::Telegram),
        "slack" => Ok(krill_proto::bots::ExternalSource::Slack),
        "discord" => Ok(krill_proto::bots::ExternalSource::Discord),
        "google" => Ok(krill_proto::bots::ExternalSource::Google),
        "github" | "git_hub" => Ok(krill_proto::bots::ExternalSource::GitHub),
        "linear" => Ok(krill_proto::bots::ExternalSource::Linear),
        "composio" => Ok(krill_proto::bots::ExternalSource::Composio),
        _ => Err(invalid()),
    }
}

fn hash_path_metadata(ctx: &mut ring::digest::Context, path: &Path, hash_small_content: bool) {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    match fs::metadata(path) {
        Ok(meta) => {
            ctx.update(&[1]);
            ctx.update(&meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                ctx.update(&dur.as_secs().to_le_bytes());
                ctx.update(&dur.subsec_nanos().to_le_bytes());
            }
            #[cfg(unix)]
            {
                ctx.update(&meta.dev().to_le_bytes());
                ctx.update(&meta.ino().to_le_bytes());
                ctx.update(&meta.ctime().to_le_bytes());
                ctx.update(&meta.ctime_nsec().to_le_bytes());
            }
            if hash_small_content
                && meta.len() <= BOT_STATE_CONTENT_HASH_MAX_BYTES
                && let Ok(bytes) = fs::read(path)
            {
                ctx.update(&(bytes.len() as u64).to_le_bytes());
                ctx.update(&bytes);
            }
        }
        Err(_) => {
            ctx.update(&[0]);
        }
    }
}

const BOT_GROUP_MESSAGE_MAX_BYTES: usize = 32 * 1024;
const BOT_GROUP_STATE_FILES: &[&str] = &[
    "groups.json",
    "group-threads.json",
    "group-messages.json",
    "group-turns.json",
    "group-meta.json",
];

fn format_group_room_payload_with(
    room: krill_proto::bots::BotGroupRoomView,
    members: Option<Vec<Value>>,
    cleared: bool,
) -> io::Result<Value> {
    let active_run =
        !room.active_turns.is_empty() || room.messages.iter().any(|msg| msg.in_progress);
    let mut room_val = to_value(room)?;
    if let Some(obj) = room_val.as_object_mut() {
        obj.insert("active_run".to_owned(), Value::Bool(active_run));
        if let Some(member_list) = members {
            obj.insert("members".to_owned(), Value::Array(member_list));
        }
    }
    let mut payload = json!({"group": room_val});
    if cleared && let Some(obj) = payload.as_object_mut() {
        obj.insert("cleared".to_owned(), Value::Bool(true));
    }
    bound_group_view_payload(payload)
}

#[cfg(test)]
fn format_group_room_payload(room: krill_proto::bots::BotGroupRoomView) -> io::Result<Value> {
    format_group_room_payload_with(room, None, false)
}

fn resolve_force_new_chat_cwd(
    store: &crate::bots::store::BotStore,
    bot: &krill_proto::bots::BotConfig,
) -> String {
    bot.workspace
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty() && Path::new(w).is_dir())
        .map_or_else(
            || store.bot_home(bot).to_string_lossy().into_owned(),
            str::to_owned,
        )
}

fn resolve_chat_open_cwd(
    store: &crate::bots::store::BotStore,
    bot_id: &krill_proto::bots::BotId,
    explicit_cwd: Option<String>,
    force_new: bool,
) -> io::Result<Option<String>> {
    if !force_new || explicit_cwd.is_some() {
        return Ok(explicit_cwd);
    }
    let bot = store.get_bot(bot_id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("bot not found: {}", bot_id.as_str()),
        )
    })?;
    Ok(Some(resolve_force_new_chat_cwd(store, &bot)))
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn validate_bot_token(raw: &str, max_bytes: usize) -> io::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_bytes || trimmed.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(trimmed.to_owned())
}

fn validate_opt_bot_token(raw: Option<&str>, max_bytes: usize) -> io::Result<Option<String>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(value) => validate_bot_token(value, max_bytes).map(Some),
    }
}

fn validate_bot_text(
    raw: &str,
    max_bytes: usize,
    allow_newlines: bool,
    allow_empty: bool,
) -> io::Result<String> {
    if raw.len() > max_bytes {
        return Err(invalid());
    }
    let has_bad_ctrl = raw
        .chars()
        .any(|ch| ch.is_control() && !(allow_newlines && matches!(ch, '\n' | '\r' | '\t')));
    if has_bad_ctrl || (!allow_empty && raw.trim().is_empty()) {
        return Err(invalid());
    }
    Ok(raw.to_owned())
}

fn validate_opt_bot_text(
    raw: Option<&str>,
    max_bytes: usize,
    allow_newlines: bool,
    allow_empty: bool,
) -> io::Result<Option<String>> {
    raw.map(|text| validate_bot_text(text, max_bytes, allow_newlines, allow_empty))
        .transpose()
}

fn validate_bot_item_link(link: &krill_proto::bots::BotItemLink) -> io::Result<()> {
    let value = match link {
        krill_proto::bots::BotItemLink::Dispatch(v)
        | krill_proto::bots::BotItemLink::Pr(v)
        | krill_proto::bots::BotItemLink::Url(v)
        | krill_proto::bots::BotItemLink::File(v) => v,
    };
    validate_bot_token(value, 2048).map(|_| ())
}

fn validate_bot_decisions(decisions: &[krill_proto::bots::BotItemDecision]) -> io::Result<()> {
    if decisions.len() > 16 {
        return Err(invalid());
    }
    for decision in decisions {
        validate_bot_text(&decision.question, 1024, true, false)?;
        if decision.options.len() > 16 {
            return Err(invalid());
        }
        for option in &decision.options {
            validate_bot_text(option, 256, false, false)?;
        }
        if let Some(recommended) = decision.recommended
            && recommended >= decision.options.len()
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn parse_bot_page(limit: Option<usize>, cursor: Option<&str>) -> io::Result<(usize, usize)> {
    let bounded_limit = match limit {
        Some(0) => return Err(invalid()),
        Some(n) => n.min(BOT_PAGE_MAX_LIMIT),
        None => BOT_PAGE_DEFAULT_LIMIT,
    };
    let offset = match validate_opt_bot_token(cursor, 64)? {
        None => 0,
        Some(raw) => raw.parse::<usize>().map_err(|_| invalid())?,
    };
    Ok((offset, bounded_limit))
}

fn wrapped_ok_len(data: &Value) -> usize {
    serde_json::to_vec(&json!({"ok": true, "data": data})).map_or(usize::MAX, |bytes| bytes.len())
}

fn shrink_bot_list_entry(entry: &mut Value) -> bool {
    let Some(obj) = entry.as_object_mut() else {
        return false;
    };
    if let Some(events) = obj.get_mut("events").and_then(Value::as_array_mut)
        && !events.is_empty()
    {
        events.clear();
        return true;
    }
    for field in ["description", "done_means", "close_note", "body"] {
        if let Some(val) = obj.get_mut(field)
            && let Some(s) = val.as_str()
            && s.chars().count() > 256
        {
            truncate_string_value(val, 256);
            return true;
        }
    }
    false
}

fn build_bot_list_value(
    list_key: &str,
    items: &[Value],
    truncated: bool,
    next_cursor: Option<&str>,
    total_count: usize,
    extra_fields: &[(&str, Value)],
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert(list_key.to_owned(), Value::Array(items.to_vec()));
    obj.insert("truncated".to_owned(), Value::Bool(truncated));
    obj.insert(
        "next_cursor".to_owned(),
        next_cursor.map_or(Value::Null, |c| Value::String(c.to_owned())),
    );
    obj.insert("total_count".to_owned(), json!(total_count));
    for (k, v) in extra_fields {
        obj.insert((*k).to_owned(), v.clone());
    }
    Value::Object(obj)
}

fn item_cursor_from_value(item: &Value) -> Option<String> {
    let ts = item.get("last_activity_at_ms")?.as_u64()?;
    let uid = item.get("uid")?.as_str()?;
    Some(format!("{ts}|{uid}"))
}

fn bound_bot_list_payload(
    items: &[Value],
    list_key: &str,
    offset: usize,
    limit: usize,
    total_count: usize,
    upstream_next_cursor: Option<String>,
    extra_fields: &[(&str, Value)],
) -> io::Result<Value> {
    let max_wrapped = ipc::MAX_FRAME.saturating_sub(MOBILE_FRAME_HEADROOM);
    let slice_start = offset.min(items.len());
    let mut end = slice_start.saturating_add(limit).min(items.len());
    let mut page_items: Vec<Value> = items
        .get(slice_start..end)
        .map(<[Value]>::to_vec)
        .unwrap_or_default();
    let mut truncated = upstream_next_cursor.is_some() || end < items.len();
    let mut next_cursor = upstream_next_cursor.or_else(|| {
        if end < items.len() {
            if list_key == "items" {
                page_items
                    .last()
                    .and_then(item_cursor_from_value)
                    .or_else(|| Some(end.to_string()))
            } else {
                Some(end.to_string())
            }
        } else {
            None
        }
    });

    let mut data = build_bot_list_value(
        list_key,
        &page_items,
        truncated,
        next_cursor.as_deref(),
        total_count,
        extra_fields,
    );
    while wrapped_ok_len(&data) >= max_wrapped {
        if page_items.len() > 1 {
            page_items.pop();
            end = slice_start.saturating_add(page_items.len());
            truncated = true;
            next_cursor = (list_key == "items")
                .then(|| page_items.last().and_then(item_cursor_from_value))
                .flatten()
                .or_else(|| Some(end.to_string()));
            data = build_bot_list_value(
                list_key,
                &page_items,
                truncated,
                next_cursor.as_deref(),
                total_count,
                extra_fields,
            );
            continue;
        }
        if let Some(first) = page_items.first_mut()
            && shrink_bot_list_entry(first)
        {
            truncated = true;
            data = build_bot_list_value(
                list_key,
                &page_items,
                truncated,
                next_cursor.as_deref(),
                total_count,
                extra_fields,
            );
            continue;
        }
        if !page_items.is_empty() {
            page_items.clear();
            truncated = true;
            next_cursor = None;
            data = build_bot_list_value(
                list_key,
                &page_items,
                truncated,
                next_cursor.as_deref(),
                total_count,
                extra_fields,
            );
            continue;
        }
        return Err(io::Error::other("response exceeds mobile frame limit"));
    }
    Ok(data)
}

fn bound_group_view_payload(mut data: Value) -> io::Result<Value> {
    let max_wrapped = ipc::MAX_FRAME.saturating_sub(MOBILE_FRAME_HEADROOM);
    if let Some(obj) = data.as_object_mut() {
        obj.insert("truncated".to_owned(), Value::Bool(false));
    }
    while wrapped_ok_len(&data) >= max_wrapped {
        let mut removed_leading = false;
        let drained = data
            .get_mut("group")
            .and_then(|g| g.get_mut("messages"))
            .and_then(Value::as_array_mut)
            .is_some_and(|msgs| {
                if msgs.len() > 1 {
                    msgs.remove(0);
                    removed_leading = true;
                    true
                } else if let Some(first) = msgs.first_mut() {
                    shrink_bot_list_entry(first)
                } else {
                    false
                }
            });
        if !drained {
            return Err(io::Error::other("response exceeds mobile frame limit"));
        }
        if removed_leading
            && let Some(group_obj) = data.get_mut("group").and_then(Value::as_object_mut)
        {
            group_obj.insert("has_earlier".to_owned(), Value::Bool(true));
        }
        if let Some(obj) = data.as_object_mut() {
            obj.insert("truncated".to_owned(), Value::Bool(true));
        }
    }
    Ok(data)
}

fn bound_bot_doc_payload(bot_id: &str, mut content: String) -> io::Result<Value> {
    let max_wrapped = ipc::MAX_FRAME.saturating_sub(MOBILE_FRAME_HEADROOM);
    let mut truncated = content.len() > BOT_TEXT_DOC_MAX_BYTES;
    if truncated {
        let mut boundary = BOT_TEXT_DOC_MAX_BYTES;
        while boundary > 0 && !content.is_char_boundary(boundary) {
            boundary -= 1;
        }
        content.truncate(boundary);
    }
    loop {
        let candidate = json!({
            "bot_id": bot_id,
            "content": content,
            "truncated": truncated,
            "readonly_too_large": truncated,
            "max_bytes": BOT_TEXT_DOC_MAX_BYTES,
        });
        if wrapped_ok_len(&candidate) < max_wrapped {
            return Ok(candidate);
        }
        if content.is_empty() {
            return Err(io::Error::other("response exceeds mobile frame limit"));
        }
        truncated = true;
        let new_len = content.len() / 2;
        let mut boundary = new_len;
        while boundary > 0 && !content.is_char_boundary(boundary) {
            boundary -= 1;
        }
        content.truncate(boundary);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct QuickCommandEntry {
    name: String,
    text: String,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct QuickCommandsFile {
    #[serde(default)]
    quick_commands: Vec<QuickCommandEntry>,
}

fn normalize_quick_command(mut entry: QuickCommandEntry) -> QuickCommandEntry {
    entry.name = entry.name.trim().to_owned();
    entry
        .text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_matches('\n')
        .clone_into(&mut entry.text);
    entry
}

fn load_quick_commands(dir: Option<&Path>) -> Vec<QuickCommandEntry> {
    dir.and_then(|dir| fs::read_to_string(dir.join("settings.toml")).ok())
        .and_then(|content| toml::from_str::<QuickCommandsFile>(&content).ok())
        .unwrap_or_default()
        .quick_commands
        .into_iter()
        .filter(|entry| !entry.name.trim().is_empty() && !entry.text.trim().is_empty())
        .map(normalize_quick_command)
        .take(128)
        .collect()
}

fn quick_commands_json(dir: Option<&Path>) -> Value {
    load_quick_commands(dir)
        .into_iter()
        .map(|entry| json!({"name":entry.name,"text":entry.text}))
        .collect()
}

fn agent_profile_installed(profile: &krill_proto::agent::Profile) -> bool {
    use krill_proto::os::ffi::OsStrExt as _;
    let Some(program) = profile.program() else {
        return false;
    };
    let path = Path::new(program);
    if program.contains(std::path::is_separator) {
        return krill_proto::agent::which(program, std::ffi::OsStr::new("")).is_some();
    }
    if path.components().count() > 1 {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        return krill_proto::agent::which(file_name, parent.as_os_str()).is_some();
    }
    if let Some(profile_path) = profile
        .env
        .iter()
        .find(|(k, _)| {
            #[cfg(windows)]
            {
                k.eq_ignore_ascii_case("PATH")
            }
            #[cfg(not(windows))]
            {
                k.as_str() == "PATH"
            }
        })
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        && krill_proto::agent::which(program, std::ffi::OsStr::new(profile_path)).is_some()
    {
        return true;
    }
    let login_path = std::ffi::OsStr::from_bytes(crate::shell::login_path());
    if krill_proto::agent::which(program, login_path).is_some() {
        return true;
    }
    if let Some(env_path) = std::env::var_os("PATH")
        && krill_proto::agent::which(program, &env_path).is_some()
    {
        return true;
    }
    krill_proto::os::home_dir()
        .and_then(|home| {
            #[cfg(unix)]
            {
                let fallback = crate::shell::fallback_agent_path(Some(home.as_os_str().as_bytes()));
                krill_proto::agent::which(program, std::ffi::OsStr::from_bytes(&fallback))
            }
            #[cfg(not(unix))]
            {
                krill_proto::agent::which(program, home.join(".local/bin").as_os_str())
            }
        })
        .is_some()
}

/// `create_terminal`이 받는 에이전트 프로필(`registry` create와 같은 출처) id·이름·설치 여부, 표준 순서. 설정을 못 읽으면 빈 목록.
/// 미설치 CLI도 싣는다 — 띄우면 로그인 셸 preflight가 설치 안내를 보여 준다.
fn format_agents_json(agents: Option<&krill_proto::agent::Agents>) -> Value {
    const AGENTS_CACHE_TTL: Duration = Duration::from_secs(60);
    type AgentsKey = Vec<(String, String, Vec<String>, Vec<(String, String)>)>;
    type AgentsCache = Mutex<Option<(AgentsKey, Instant, Value)>>;
    static CACHE: std::sync::OnceLock<AgentsCache> = std::sync::OnceLock::new();

    let Some(agents) = agents else {
        return json!([]);
    };
    let mut entries: Vec<_> = agents.profiles.iter().collect();
    entries.sort_by(|(a, _), (b, _)| {
        (krill_proto::agent::profile_rank(a), *a).cmp(&(krill_proto::agent::profile_rank(b), *b))
    });
    let key: AgentsKey = entries
        .iter()
        .map(|(id, p)| {
            let mut env: Vec<_> = p.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            env.sort();
            ((*id).clone(), p.name.clone(), p.launch.clone(), env)
        })
        .collect();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = crate::session::lock(cache);
        if let Some((cached_key, at, value)) = guard.as_ref()
            && at.elapsed() < AGENTS_CACHE_TTL
            && *cached_key == key
        {
            return value.clone();
        }
    }
    let value: Value = entries
        .into_iter()
        .map(|(id, p)| {
            json!({
                "id": id,
                "name": p.name,
                "installed": agent_profile_installed(p),
            })
        })
        .collect();
    *crate::session::lock(cache) = Some((key, Instant::now(), value.clone()));
    value
}

pub(super) struct Backend {
    registry: Weak<Registry>,
    dir: Option<PathBuf>,
    hello: ServerHello,
    host: Value,
    /// 카드 git 요약(branch·added·deleted) cwd별 캐시. 실패도 `Null`로 캐시한다.
    git_cache: Arc<Mutex<HashMap<PathBuf, (Instant, Value)>>>,
    git_inflight: Arc<Mutex<HashSet<PathBuf>>>,
    git_revision: Arc<AtomicU64>,
    /// 프로젝트 아이콘 비동기 SWR 캐시(스냅샷 응답 0ms 유지 + 콘텐츠 해시 배치 서빙).
    repo_icons: Arc<super::project_icons::RepoIconCache>,
    snapshot_cache: Mutex<Option<DashboardSnapshot>>,
    /// 스냅샷을 새로 만들 때마다 늘어난다. 늦게 도착한 옛 스냅샷이 새 것을 덮지 않게 한다.
    snapshot_rev: AtomicU64,
    catalog_cache: Mutex<Option<CatalogSnapshot>>,
    settings_lock: Mutex<()>,
    /// `~/Downloads/Krill Drop`, where finished phone uploads land.
    drop_inbox: Option<PathBuf>,
    // ponytail: global drop lock, per-upload locks if concurrent uploads matter
    drop_lock: Mutex<()>,
    voice_fallback: std::sync::OnceLock<Arc<crate::voice::VoiceService>>,
    #[cfg(test)]
    voice_override: std::sync::OnceLock<Arc<crate::voice::VoiceService>>,
    push_fallback: std::sync::OnceLock<Arc<super::push::WebPushService>>,
    pending_models: Arc<Mutex<HashMap<SessionId, composer::PendingModelChange>>>,
    pending_model_workers: Arc<Mutex<std::collections::HashSet<SessionId>>>,
    pending_model_seq: Arc<AtomicU64>,
    bots_hub_cache: Mutex<HashMap<HubBundleKey, CachedBotBundle>>,
    bots_workspace_cache: Mutex<HashMap<WorkspaceBundleKey, CachedBotBundle>>,
    /// Short-lived negative cache of deleted/unknown bot IDs so repeat `GetBot` polls
    /// short-circuit cleanly without hammering `BotManager::handle_rpc`.
    missing_bots: Mutex<HashMap<String, Instant>>,
}

type HubBundleKey = (usize, bool);
type WorkspaceBundleKey = (String, bool, bool, bool, bool);
type BotChatDecor = (krill_proto::bots::BotId, bool, Option<JournalChatLiveDecor>);

#[derive(Clone, Copy)]
enum PrecomputedBotDecor<'a> {
    Compute,
    Ready(Option<&'a BotChatDecor>),
}

struct CachedBotBundle {
    rev: u64,
    etag: String,
    ok_json: Arc<String>,
    unchanged_json: Arc<String>,
    next_snooze_ms: Option<u64>,
}

enum RpcResponse {
    Value(Value),
    PreSerializedOk(Arc<String>),
}
type FileStamp = Option<crate::agent::control::cache::Stamp>;
type SnapshotDependencies = (Vec<PathBuf>, Vec<FileStamp>);

struct DashboardSnapshot {
    revision: u64,
    voice_available: bool,
    paths: Vec<PathBuf>,
    stamps: Vec<FileStamp>,
    at: Instant,
    data: Value,
    etag: String,
    rev: u64,
}

struct CatalogSnapshot {
    repositories: Vec<control::RepositoryTrees>,
    paths: Vec<PathBuf>,
    stamps: Vec<FileStamp>,
    at: Instant,
    catalog: Arc<super::workspaces::Catalog>,
}

fn file_stamps(paths: &[PathBuf]) -> Vec<FileStamp> {
    paths
        .iter()
        .map(|path| crate::agent::control::cache::stamp(path))
        .collect()
}

/// 스냅샷 폴링이 같은 cwd마다 git 자식을 다시 띄우지 않게 하는 카드 요약 수명. 상세 git 화면은 캐시를 안 쓴다.
const GIT_TTL: Duration = Duration::from_secs(5);
impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backend").finish_non_exhaustive()
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PromptMode {
    #[default]
    Normal,
    Steer,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    /// `since`가 직전 응답의 `etag`와 같으면 본문 없이 `{"unchanged":true}`만 보낸다(폴링 대역폭·복호화·재렌더 절약).
    Snapshot {
        #[serde(default)]
        since: Option<String>,
        /// 변경 피드 간격(ms, 0=일시정지). `capabilities.change_feed`를 본 클라이언트만 보낸다.
        #[serde(default)]
        feed: Option<u64>,
    },
    #[serde(alias = "set_quick_commands")]
    SaveQuickCommands {
        commands: Vec<QuickCommandEntry>,
    },
    CreateTerminal {
        #[serde(default)]
        cwd_session: Option<u64>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        agent: Option<String>,
    },
    CreateWorkspace {
        repository: String,
        name: String,
        #[serde(default)]
        base: Option<String>,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        setup_hash: Option<String>,
        #[serde(default)]
        skip_setup: bool,
    },
    CloseTerminal {
        session: u64,
    },
    Prompt {
        session: u64,
        text: String,
        #[serde(default)]
        photo: Option<PreparedPhoto>,
        #[serde(default)]
        photos: Vec<PreparedPhoto>,
        #[serde(default)]
        attachments: Vec<String>,
        #[serde(default)]
        mode: PromptMode,
        #[serde(default)]
        reply_to_item_id: Option<String>,
        #[serde(default)]
        reply_to_excerpt: Option<String>,
    },
    LivePromptReply {
        session: u64,
        expected_prompt: String,
        #[serde(default)]
        yes: Option<bool>,
        #[serde(default)]
        choice: Option<usize>,
        #[serde(default)]
        multi_selected: Option<Vec<usize>>,
        #[serde(default)]
        custom_text: Option<String>,
    },
    Interrupt {
        session: u64,
    },
    #[expect(
        dead_code,
        reason = "Legacy approval fields are decoded for compatibility but cannot authorize PTY input"
    )]
    Approve {
        session: u64,
        value: String,
    },
    Photo {
        session: u64,
        mime: String,
        data: String,
        #[serde(default)]
        prompt: Option<String>,
    },
    AttachPut {
        upload: String,
        name: String,
        size: u64,
        offset: u64,
        data: String,
        #[serde(default)]
        session: Option<u64>,
        #[serde(default)]
        insert: bool,
    },
    ChatPoll {
        session: u64,
        #[serde(default)]
        offset: u64,
        /// Open at the tail, or page backwards from `end_offset`.
        #[serde(default)]
        latest: bool,
        /// Display-only replay boundary from a previously observed page; never approval authority.
        #[serde(default)]
        end_offset: Option<u64>,
    },
    /// Retires the session's current conversation binding so `/clear` resets the chat view
    /// cleanly across Desktop, remote hosts, and Mobile PWA without resurrecting old history.
    ChatClear {
        session: u64,
    },
    #[expect(
        dead_code,
        reason = "Legacy question fields are decoded for compatibility but cannot authorize PTY input"
    )]
    AnswerQuestion {
        session: u64,
        #[serde(default)]
        selected: Vec<usize>,
        #[serde(default)]
        option_count: usize,
        #[serde(default)]
        multi_select: bool,
        #[serde(default)]
        custom_text: Option<String>,
    },
    Accounts,
    SwitchAccount {
        provider: String,
        account_id: String,
    },
    Orchestration,
    GateReply {
        id: String,
        decision: String,
    },
    QuestionReply {
        id: String,
        body: String,
    },
    Handoff {
        session: u64,
        agent: String,
    },
    Git {
        session: u64,
        path: Option<String>,
    },
    #[serde(rename = "media.image_read")]
    MediaImageRead {
        path: String,
        #[serde(default)]
        session: Option<u32>,
        #[serde(default)]
        offset: Option<u64>,
    },
    /// Selected session CLI skills and custom command metadata.
    CommandCatalog {
        session: u64,
    },
    MentionFiles {
        session: u64,
        query: String,
    },
    ChatComposer {
        session: u64,
    },
    ComposerModels {
        session: u64,
    },
    SetModel {
        session: u64,
        model: String,
        #[serde(default)]
        effort: Option<String>,
    },
    SetEffort {
        session: u64,
        effort: String,
        #[serde(default)]
        model: Option<String>,
    },
    DropPut {
        upload: String,
        name: String,
        size: u64,
        offset: u64,
        data: String,
    },
    DropList,
    DropGet {
        id: String,
        offset: u64,
    },
    DropRemove {
        id: String,
    },
    #[serde(rename = "bots.list")]
    BotsList {
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        cursor: Option<String>,
    },
    #[serde(rename = "bots.templates")]
    BotsTemplates {},
    #[serde(rename = "bots.models")]
    BotsModels {
        agent_id: String,
    },
    #[serde(rename = "bots.upcoming")]
    BotsUpcoming {
        bot_id: String,
    },
    #[serde(rename = "bots.sessions.list")]
    BotsSessionsList {
        #[serde(default)]
        bot_id: Option<String>,
    },
    #[serde(rename = "bots.sessions.stop")]
    BotsSessionStop {
        bot_id: String,
        session_id: u64,
    },
    #[serde(rename = "bots.schedule.run")]
    BotsScheduleRun {
        bot_id: String,
        schedule_id: String,
    },
    #[serde(rename = "bots.schedule.toggle")]
    BotsScheduleToggle {
        bot_id: String,
        schedule_id: String,
        enabled: bool,
    },
    #[serde(rename = "bots.schedules.add")]
    BotsSchedulesAdd {
        bot_id: String,
        name: String,
        #[serde(default)]
        cron: Option<String>,
        prompt: String,
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        timezone: Option<String>,
        #[serde(default)]
        once: Option<bool>,
        #[serde(default)]
        run_at_ms: Option<u64>,
    },
    #[serde(rename = "bots.schedules.update")]
    BotsSchedulesUpdate {
        bot_id: String,
        schedule_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        cron: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        timezone: Option<String>,
        #[serde(default)]
        clear_timezone: bool,
        #[serde(default)]
        once: Option<bool>,
        #[serde(default)]
        run_at_ms: Option<u64>,
        #[serde(default)]
        clear_run_at: bool,
    },
    #[serde(rename = "bots.schedules.delete")]
    BotsSchedulesDelete {
        bot_id: String,
        schedule_id: String,
    },
    #[serde(rename = "bots.events.list")]
    BotsEventsList {
        bot_id: String,
    },
    #[serde(rename = "bots.events.set")]
    BotsEventsSet {
        bot_id: String,
        events: Vec<krill_proto::bots::BotEventRuleConfig>,
    },
    #[serde(rename = "bots.folders.list")]
    BotsFoldersList {},
    #[serde(rename = "bots.folders.create")]
    BotsFoldersCreate {
        name: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        bot_ids: Option<Vec<String>>,
        #[serde(default)]
        group_ids: Option<Vec<String>>,
    },
    #[serde(rename = "bots.folders.update")]
    BotsFoldersUpdate {
        folder_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        clear_color: bool,
        #[serde(default)]
        collapsed: Option<bool>,
        #[serde(default)]
        bot_ids: Option<Vec<String>>,
        #[serde(default)]
        group_ids: Option<Vec<String>>,
    },
    #[serde(rename = "bots.folders.delete")]
    BotsFoldersDelete {
        folder_id: String,
    },
    #[serde(rename = "bots.folders.reorder")]
    BotsFoldersReorder {
        folder_ids: Vec<String>,
    },
    #[serde(rename = "bots.update")]
    BotsUpdate {
        bot_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        avatar: Option<String>,
        #[serde(default)]
        clear_avatar: bool,
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        clear_model: bool,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        clear_effort: bool,
        #[serde(default)]
        permission_mode: Option<krill_proto::agent::Permission>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        clear_workspace: bool,
        #[serde(default)]
        paused: Option<bool>,
        #[serde(default)]
        can_orchestrate_bots: Option<bool>,
    },
    #[serde(rename = "bots.create")]
    BotsCreate {
        name: String,
        agent_id: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        emoji: Option<String>,
        #[serde(default)]
        avatar: Option<String>,
        #[serde(default)]
        slug: Option<String>,
        #[serde(default)]
        avatar_color: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        permission_mode: Option<krill_proto::agent::Permission>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        template_id: Option<String>,
        #[serde(default)]
        initial_soul: Option<String>,
        #[serde(default)]
        skills: Vec<String>,
        #[serde(default)]
        can_orchestrate_bots: Option<bool>,
    },
    #[serde(rename = "bots.delegations.list")]
    BotsDelegationsList {
        #[serde(default)]
        bot_id: Option<String>,
        #[serde(default)]
        active_only: bool,
        #[serde(default)]
        limit: Option<u32>,
    },
    #[serde(rename = "bots.delegation.get")]
    BotsDelegationGet {
        delegation_id: String,
    },
    #[serde(rename = "bots.delete")]
    BotsDelete {
        bot_id: String,
        #[serde(default)]
        delete_home: bool,
    },
    #[serde(rename = "bots.chat.open")]
    BotsChatOpen {
        bot_id: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        session_id: Option<u64>,
        #[serde(default)]
        force_new: bool,
        #[serde(default)]
        new_chat: Option<bool>,
    },
    #[serde(rename = "bots.chat.restart")]
    BotsChatRestart {
        bot_id: String,
        #[serde(default)]
        session_id: Option<u64>,
    },
    #[serde(rename = "bots.chat.rename")]
    BotsChatRename {
        bot_id: String,
        session_id: u64,
        title: String,
    },
    #[serde(rename = "bots.chat.regenerate_title")]
    BotsChatRegenerateTitle {
        bot_id: String,
        session_id: u64,
    },
    #[serde(rename = "bots.chat.switch_agent")]
    BotsChatSwitchAgent {
        bot_id: String,
        session_id: u64,
        target_agent_id: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        permission_mode: Option<krill_proto::agent::Permission>,
    },
    #[serde(rename = "bots.chat.clear")]
    BotsChatClear {
        bot_id: String,
        session_id: u64,
    },
    #[serde(rename = "bots.chat.takeover_terminal")]
    BotsChatTakeoverTerminal {
        bot_id: String,
        session_id: u64,
        #[serde(default)]
        force: bool,
    },
    #[serde(rename = "bots.chat.state")]
    BotsChatState {
        bot_id: String,
        session_id: u64,
    },
    #[serde(rename = "bots.chat.respond_prompt")]
    BotsChatRespondPrompt {
        bot_id: String,
        session_id: u64,
        request_id: String,
        approved: bool,
        #[serde(default)]
        answer_text: Option<String>,
        #[serde(default)]
        selected_options: Vec<String>,
    },
    #[serde(rename = "bots.chat.interrupt")]
    BotsChatInterrupt {
        bot_id: String,
        session_id: u64,
    },
    #[serde(rename = "bots.chat.parallel_turns")]
    BotsChatParallelTurns {
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        bot_id: String,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        home_session_id: Option<u64>,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        include_finished: bool,
    },
    #[serde(rename = "bots.chat.parallel_cancel")]
    BotsChatParallelCancel {
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        bot_id: String,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        turn_id: String,
    },
    #[serde(rename = "bots.chat.parallel_followup")]
    BotsChatParallelFollowUp {
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        bot_id: String,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        turn_id: String,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        prompt: String,
    },
    #[serde(rename = "bots.worker_config.update")]
    BotsWorkerConfigUpdate {
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        bot_id: String,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        worker_model: Option<String>,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        clear_worker_model: bool,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        worker_effort: Option<String>,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        clear_worker_effort: bool,
        #[serde(default)]
        #[expect(dead_code, reason = "deprecated compat field ignored on server")]
        parallel_turns_enabled: Option<bool>,
    },
    #[serde(rename = "bots.items")]
    BotsItems {
        #[serde(default)]
        bot_id: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        include_closed: bool,
        #[serde(default)]
        include_snoozed: bool,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    #[serde(rename = "bots.item.create")]
    BotsItemCreate {
        bot_id: String,
        title: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        done_means: Option<String>,
        #[serde(default)]
        status: Option<krill_proto::bots::BotItemStatus>,
        #[serde(default)]
        links: Vec<krill_proto::bots::BotItemLink>,
        #[serde(default)]
        waiting_reason: Option<String>,
    },
    #[serde(rename = "bots.item.update")]
    BotsItemUpdate {
        item_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        done_means: Option<String>,
        #[serde(default)]
        status: Option<krill_proto::bots::BotItemStatus>,
        #[serde(default)]
        comment: Option<String>,
        #[serde(default)]
        decisions: Vec<krill_proto::bots::BotItemDecision>,
        #[serde(default)]
        close_note: Option<String>,
        #[serde(default)]
        snoozed_until_ms: krill_proto::bots::FieldPatch<u64>,
        #[serde(default)]
        waiting_reason: Option<String>,
    },
    #[serde(rename = "bots.item.answer")]
    BotsItemAnswer {
        item_id: String,
        #[serde(default)]
        answer_text: Option<String>,
        #[serde(default)]
        option_index: Option<u32>,
        #[serde(default)]
        decision_id: Option<String>,
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        skip_remaining: bool,
    },
    #[serde(rename = "bots.items.mark_opened")]
    BotsItemsMarkOpened {
        bot_id: String,
        #[serde(default)]
        up_to_event_id: Option<String>,
    },
    #[serde(rename = "bots.offers.list")]
    BotsOffersList {
        bot_id: String,
        #[serde(default)]
        include_resolved: bool,
    },
    #[serde(rename = "bots.offers.resolve")]
    BotsOffersResolve {
        offer_id: String,
        #[serde(default)]
        created: Option<String>,
    },
    #[serde(rename = "bots.item.link")]
    BotsItemLink {
        item_id: String,
        link: krill_proto::bots::BotItemLink,
    },
    #[serde(rename = "bots.item.workroom")]
    BotsItemWorkroom {
        item_id: String,
    },
    #[serde(rename = "bots.item.workroom.diff")]
    BotsItemWorkroomDiff {
        item_id: String,
        path: String,
    },
    #[serde(rename = "bots.item.followup")]
    BotsItemFollowUp {
        item_id: String,
        text: String,
        #[serde(default)]
        request_id: Option<String>,
    },
    #[serde(rename = "bots.item.stop_worker")]
    BotsItemStopWorker {
        item_id: String,
        #[serde(default)]
        request_id: Option<String>,
    },
    #[serde(rename = "bots.item.reroute")]
    BotsItemReroute {
        item_id: String,
        mode: krill_proto::bots::BotItemRerouteMode,
        #[serde(default)]
        target_item_id: Option<String>,
        #[serde(default)]
        request_id: Option<String>,
    },
    #[serde(rename = "bots.access.list")]
    BotsAccessList {
        #[serde(default)]
        bot_id: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        cursor: Option<String>,
    },
    #[serde(rename = "bots.access.decide")]
    BotsAccessDecide {
        token: String,
        approve: bool,
    },
    #[serde(rename = "bots.access.redeem")]
    BotsAccessRedeem {
        code: String,
    },
    #[serde(rename = "bots.reply")]
    BotsReply {
        bot_id: String,
        #[serde(default)]
        link_id: Option<String>,
        text: String,
        #[serde(default)]
        reaction: Option<String>,
    },
    #[serde(rename = "bots.connectors.status")]
    BotsConnectorsStatus {
        #[serde(default)]
        bot_id: Option<String>,
    },
    #[serde(rename = "bots.connectors.test")]
    BotsConnectorsTest {
        bot_id: String,
        source: String,
    },
    #[serde(rename = "bots.connectors.reload")]
    BotsConnectorsReload {
        #[serde(default)]
        bot_id: Option<String>,
    },
    #[serde(rename = "bots.connectors.configure")]
    BotsConnectorsConfigure {
        bot_id: String,
        connectors: Box<krill_proto::bots::BotConnectorConfig>,
    },
    #[serde(rename = "bots.secrets.set")]
    BotsSecretsSet {
        bot_id: String,
        secret_ref: String,
        value: String,
    },
    #[serde(rename = "bots.secrets.delete")]
    BotsSecretsDelete {
        bot_id: String,
        secret_ref: String,
    },
    #[serde(rename = "bots.tools.list")]
    BotsToolsList {
        bot_id: String,
    },
    #[serde(rename = "bots.tools.set")]
    BotsToolsSet {
        bot_id: String,
        mcp_tools: Vec<krill_proto::bots::BotMcpToolConfig>,
    },
    #[serde(rename = "bots.composio.disconnect")]
    BotsComposioDisconnect {
        bot_id: String,
        connection_id: String,
    },
    ChatSubscribe {
        session: u64,
        #[serde(default)]
        offset: u64,
    },
    ChatUnsubscribe {
        session: u64,
    },
    #[serde(rename = "bots.groups.list")]
    BotsGroupsList {
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        cursor: Option<String>,
    },
    #[serde(rename = "bots.groups.create")]
    BotsGroupsCreate {
        name: String,
        bot_ids: Vec<String>,
        #[serde(default)]
        description: String,
    },
    #[serde(rename = "bots.groups.update")]
    BotsGroupsUpdate {
        group_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        bot_ids: Option<Vec<String>>,
    },
    #[serde(rename = "bots.groups.delete")]
    BotsGroupsDelete {
        group_id: String,
    },
    #[serde(rename = "bots.groups.read")]
    BotsGroupsRead {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        before_message_id: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    #[serde(rename = "bots.groups.send")]
    BotsGroupsSend {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        sender: Option<String>,
        text: String,
        #[serde(default)]
        reply_mode: Option<krill_proto::bots::BotGroupReplyMode>,
        #[serde(default)]
        reply_audience: Option<krill_proto::bots::BotGroupReplyAudience>,
    },
    #[serde(rename = "bots.groups.set_audience")]
    BotsGroupsSetAudience {
        group_id: String,
        reply_audience: krill_proto::bots::BotGroupReplyAudience,
    },
    #[serde(rename = "bots.groups.new_thread")]
    BotsGroupsNewThread {
        group_id: String,
        #[serde(default)]
        title: Option<String>,
    },
    #[serde(rename = "bots.groups.clear")]
    BotsGroupsClear {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    #[serde(rename = "bots.groups.stop")]
    BotsGroupsStop {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    #[serde(rename = "bots.groups.stop_member")]
    BotsGroupsStopMember {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        bot_id: Option<String>,
    },
    #[serde(rename = "bots.look_around")]
    BotsLookAround {
        bot_id: String,
    },
    #[serde(rename = "bots.suggestions.list")]
    BotsSuggestionsList {
        #[serde(default)]
        bot_id: Option<String>,
        #[serde(default)]
        include_dismissed: bool,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        cursor: Option<String>,
    },
    #[serde(rename = "bots.suggestions.dismiss")]
    BotsSuggestionsDismiss {
        bot_id: String,
        suggestion_id: String,
    },
    #[serde(rename = "bots.suggestions.start")]
    BotsSuggestionsStart {
        bot_id: String,
        suggestion_id: String,
    },
    #[serde(rename = "repo_icons.read")]
    RepoIconsRead {
        keys: Vec<String>,
    },
    #[serde(rename = "bots.avatar.read")]
    BotsAvatarRead {
        bot_id: String,
    },
    #[serde(rename = "bots.avatars.read")]
    BotsAvatarsRead {
        bot_ids: Vec<String>,
    },
    #[serde(rename = "bots.hub")]
    BotsHub {
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        capabilities: Vec<String>,
        #[serde(default)]
        since: Option<String>,
    },
    #[serde(rename = "bots.workspace")]
    BotsWorkspace {
        bot_id: String,
        #[serde(default)]
        include_closed: bool,
        #[serde(default)]
        include_snoozed: bool,
        #[serde(default)]
        include_rail: bool,
        #[serde(default)]
        capabilities: Vec<String>,
        #[serde(default)]
        since: Option<String>,
    },
    #[serde(rename = "bots.todo")]
    BotsTodo {
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        include_closed: bool,
        #[serde(default)]
        include_snoozed: bool,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        capabilities: Vec<String>,
        #[serde(default)]
        since: Option<String>,
    },
    #[serde(rename = "bots.soul.get")]
    BotsSoulGet {
        bot_id: String,
    },
    #[serde(rename = "bots.soul.set")]
    BotsSoulSet {
        bot_id: String,
        content: String,
    },
    #[serde(rename = "bots.memory.get")]
    BotsMemoryGet {
        bot_id: String,
    },
    #[serde(rename = "bots.memory.update")]
    BotsMemoryUpdate {
        bot_id: String,
        content: String,
        #[serde(default)]
        allow_deletions: bool,
    },
    #[serde(rename = "bots.memory.forget")]
    BotsMemoryForget {
        bot_id: String,
        fact: String,
    },
    #[serde(rename = "bots.memory.history")]
    BotsMemoryHistory {
        bot_id: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    #[serde(rename = "bots.memory.undo")]
    BotsMemoryUndo {
        bot_id: String,
        entry_id: String,
    },
    #[serde(rename = "bots.memory.topics.list")]
    BotsMemoryTopicsList {
        bot_id: String,
    },
    #[serde(rename = "bots.memory.topics.get")]
    BotsMemoryTopicsGet {
        bot_id: String,
        topic: String,
    },
    #[serde(rename = "bots.memory.topics.set")]
    BotsMemoryTopicsSet {
        bot_id: String,
        topic: String,
        content: String,
    },
    #[serde(rename = "bots.memory.tidy.status")]
    BotsMemoryTidyStatus {
        bot_id: String,
    },
    #[serde(rename = "bots.memory.tidy")]
    BotsMemoryTidy {
        bot_id: String,
    },
    #[serde(rename = "bots.memory.tidy.undo")]
    BotsMemoryTidyUndo {
        bot_id: String,
        #[serde(default)]
        tidy_id: Option<String>,
    },
    #[serde(rename = "voice.status")]
    VoiceStatus {},
    #[serde(rename = "voice.warm")]
    VoiceWarm {
        #[serde(default)]
        target_kind: Option<String>,
        #[serde(default)]
        target_id: Option<String>,
    },
    #[serde(rename = "voice.transcribe")]
    VoiceTranscribe {
        #[serde(default)]
        audio_wav_b64: Option<String>,
        #[serde(default)]
        data_b64: Option<String>,
        #[serde(default)]
        upload_id: Option<String>,
        #[serde(default)]
        chunk_index: Option<u16>,
        #[serde(default)]
        total_chunks: Option<u16>,
        #[serde(default)]
        target_kind: Option<String>,
        #[serde(default)]
        target_id: Option<String>,
        #[serde(default)]
        refine: Option<bool>,
        #[serde(default)]
        target_lang: Option<String>,
    },
    #[serde(rename = "voice.feedback")]
    VoiceFeedback {
        before: String,
        after: String,
        #[serde(default)]
        target_kind: Option<String>,
        #[serde(default)]
        target_id: Option<String>,
    },
    #[serde(rename = "voice.config_get")]
    VoiceConfigGet {},
    #[serde(rename = "voice.config_set")]
    VoiceConfigSet {
        #[serde(default)]
        refine_enabled: Option<bool>,
        #[serde(default)]
        desktop_shortcut: Option<String>,
        #[serde(default)]
        add_pinned: Option<String>,
        #[serde(default)]
        remove_pinned: Option<String>,
        #[serde(default)]
        ignore_word: Option<String>,
        #[serde(default)]
        unignore_word: Option<String>,
        #[serde(default)]
        target_lang: Option<String>,
    },
    #[serde(rename = "voice.stream_start")]
    VoiceStreamStart {
        #[serde(default)]
        sample_rate: Option<u32>,
        #[serde(default)]
        target_kind: Option<String>,
        #[serde(default)]
        target_id: Option<String>,
        #[serde(default)]
        refine: Option<bool>,
        #[serde(default)]
        target_lang: Option<String>,
    },
    #[serde(rename = "voice.stream_feed")]
    VoiceStreamFeed {
        stream_id: String,
        pcm_s16le_b64: String,
    },
    #[serde(rename = "voice.stream_finish")]
    VoiceStreamFinish {
        stream_id: String,
        #[serde(default)]
        pcm_s16le_b64: Option<String>,
    },
    #[serde(rename = "voice.stream_cancel")]
    VoiceStreamCancel {
        stream_id: String,
    },
    #[serde(rename = "plugins.list")]
    PluginsList {},
    #[serde(rename = "plugins.set_enabled")]
    PluginsSetEnabled {
        plugin_key: String,
        enabled: bool,
        #[serde(default)]
        approve_fingerprint: Option<String>,
    },
    #[serde(rename = "plugins.reload")]
    PluginsReload {},
    #[serde(rename = "push.config")]
    PushConfig {},
    #[serde(rename = "push.subscribe")]
    PushSubscribe {
        endpoint: String,
        keys: super::push::WebPushKeys,
        #[serde(default)]
        prefs: Option<super::push::WebPushPrefs>,
    },
    #[serde(rename = "push.unsubscribe")]
    PushUnsubscribe {
        #[serde(default)]
        endpoint: Option<String>,
    },
    #[serde(rename = "push.update_prefs")]
    PushUpdatePrefs {
        prefs: super::push::WebPushPrefs,
    },
    #[serde(rename = "push.test")]
    PushTest {},
    #[serde(rename = "ui.prefs_get")]
    UiPrefsGet {},
    #[serde(rename = "ui.prefs_set")]
    UiPrefsSet {
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        translate_thinking: Option<bool>,
    },
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedPhoto {
    mime: String,
    data: String,
}

const CHAT_PAGE_MAX_BYTES: usize = ipc::MAX_FRAME.saturating_sub(1024);

fn shrink_chat_item_strings(item: &mut Value, max_chars: usize) -> bool {
    let Some(obj) = item.as_object_mut() else {
        return false;
    };
    let mut shrank = false;
    for (key, val) in obj.iter_mut() {
        if matches!(key.as_str(), "id" | "kind" | "at" | "tool_name") {
            continue;
        }
        if let Value::String(s) = val
            && s.chars().count() > max_chars
        {
            truncate_string_value(val, max_chars);
            shrank = true;
        }
    }
    shrank
}

/// Ensures serialized `chat_poll` / `chat_delta` responses always stay strictly below
/// `MAX_FRAME - 1024` so a burst of large tool outputs never overflows `Backend::request`
/// into an infinite `"response unavailable"` retry storm (`MOB-7`).
#[cfg(test)]
fn bound_chat_page_value(value: &mut Value) {
    let mut empty = Vec::new();
    bound_chat_page_value_with_starts(value, &mut empty);
}

fn bound_chat_page_value_with_starts(value: &mut Value, item_starts: &mut Vec<u64>) {
    if wrapped_ok_len(value) <= CHAT_PAGE_MAX_BYTES {
        return;
    }
    let mut dropped_front = false;
    while wrapped_ok_len(value) > CHAT_PAGE_MAX_BYTES {
        let len = value
            .get("items")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if len <= 1 {
            break;
        }
        let drop_count = (len / 2).max(1).min(len - 1);
        if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
            items.drain(..drop_count);
            if item_starts.len() >= drop_count {
                item_starts.drain(..drop_count);
            } else {
                item_starts.clear();
            }
            dropped_front = true;
        }
    }
    if wrapped_ok_len(value) > CHAT_PAGE_MAX_BYTES {
        for cap in [65_536usize, 16_384, 4_096, 1_024, 256] {
            if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
                for item in items.iter_mut() {
                    shrink_chat_item_strings(item, cap);
                }
            }
            if wrapped_ok_len(value) <= CHAT_PAGE_MAX_BYTES {
                break;
            }
        }
    }
    if wrapped_ok_len(value) > CHAT_PAGE_MAX_BYTES
        && let Some(items) = value.get_mut("items").and_then(Value::as_array_mut)
    {
        items.clear();
        item_starts.clear();
        dropped_front = true;
    }
    if dropped_front && let Some(obj) = value.as_object_mut() {
        let remaining_non_empty = obj
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        if remaining_non_empty && let Some(&new_page_start) = item_starts.first() {
            obj.insert("page_start".into(), new_page_start.into());
        }
        obj.insert("has_earlier".into(), Value::Bool(true));
    }
}

struct OwnerDecisionNotice {
    item_num: String,
    title: String,
    decision: String,
}

fn parse_owner_answered_item(text: &str) -> Option<OwnerDecisionNotice> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("[Owner answered item #")?;
    let close = rest.find(']')?;
    let header = rest.get(..close)?;
    let (num, title) = match header.split_once(':') {
        Some((n, t)) => (n.trim(), t.trim()),
        None => (header.trim(), ""),
    };
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after = rest.get(close.saturating_add(1)..)?.trim();
    let decision = after
        .strip_prefix("Decision:")
        .or_else(|| after.strip_prefix("decision:"))
        .map_or(after, str::trim);
    Some(OwnerDecisionNotice {
        item_num: num.to_owned(),
        title: title.to_owned(),
        decision: decision.to_owned(),
    })
}

fn agent_state_label(state: control::AgentState) -> &'static str {
    match state {
        control::AgentState::Working => "Working",
        control::AgentState::Waiting => "Waiting",
        control::AgentState::Blocked => "Blocked",
        control::AgentState::Done => "Done",
        control::AgentState::Exited => "Exited",
        control::AgentState::Unknown => "Unknown",
    }
}

fn collect_bot_chat_notes(
    registry: &Registry,
    session_id: SessionId,
    cleared_at_ms: Option<u64>,
    known_meta: Option<(&krill_proto::bots::BotId, bool, u64)>,
) -> Option<Vec<Value>> {
    const BOT_NOTES_TTL: Duration = Duration::from_secs(15);
    const BOT_NOTES_CAP: usize = 64;
    type BotNotesKey = (String, u64, bool, u64);
    type BotNotesStamp = (u64, Vec<FileStamp>);
    type BotNotesCache = Mutex<HashMap<BotNotesKey, (BotNotesStamp, Instant, Vec<Value>)>>;
    static CACHE: std::sync::OnceLock<BotNotesCache> = std::sync::OnceLock::new();

    let mgr = registry.bots_if_configured()?;
    let (bot_id, is_home, created_at_ms) = if let Some((bid, home, created)) = known_meta {
        (bid.clone(), home, created)
    } else if let Some(meta) = mgr.runtime().binding_meta_for_notes(session_id) {
        meta
    } else {
        let bot_id = mgr.bot_id_for_session_in(registry, session_id)?;
        let sess_rec = mgr.journal().get_session(session_id).ok().flatten();
        let is_home = sess_rec
            .as_ref()
            .is_none_or(|s| s.kind == krill_proto::bots::BotSessionKind::Home);
        let created_at_ms = sess_rec.map_or(0, |s| s.created_at_ms);
        (bot_id, is_home, created_at_ms)
    };
    let since = created_at_ms.max(cleared_at_ms.map_or(0, |ms| ms.saturating_add(1)));

    let (db_path, total_changes) = mgr.items().cache_stamp();
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    let mut stamp_paths = vec![db_path.to_path_buf(), wal_path];
    if let Ok(Some(bot_cfg)) = mgr.store().get_bot(&bot_id) {
        stamp_paths.push(
            mgr.store()
                .bot_home(&bot_cfg)
                .join("memory")
                .join(".history.jsonl"),
        );
    }
    let stamp = (total_changes, file_stamps(&stamp_paths));
    let cache_key = (bot_id.as_str().to_owned(), session_id.0, is_home, since);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = crate::session::lock(cache);
        if let Some((cached_stamp, at, cached_notes)) = guard.get(&cache_key)
            && at.elapsed() < BOT_NOTES_TTL
            && *cached_stamp == stamp
        {
            return Some(cached_notes.clone());
        }
    }

    let mut notes: Vec<(u64, Value)> = Vec::new();
    let event_rows = mgr
        .items()
        .list_item_events_since(&bot_id, since, 200)
        .unwrap_or_default();
    for row in &event_rows {
        use krill_proto::bots::{BotItemActor, BotItemEventKind, BotItemStatus};
        if row.created_at_ms < since {
            continue;
        }
        let (actor_kind, ev_session) = match &row.actor {
            BotItemActor::Owner { .. } => ("owner", None),
            BotItemActor::Bot {
                session_id: sid, ..
            } => ("bot", *sid),
            BotItemActor::System { .. } => ("bot", None),
        };
        if !is_home && ev_session != Some(session_id) {
            continue;
        }
        let (action, to_status, detail) = match row.event_kind {
            BotItemEventKind::Made => ("made", None, String::new()),
            BotItemEventKind::Edited => ("edited", None, String::new()),
            BotItemEventKind::Commented => (
                "commented",
                None,
                row.text.split_whitespace().collect::<Vec<_>>().join(" "),
            ),
            BotItemEventKind::Linked => (
                "linked",
                None,
                row.text
                    .split_once(':')
                    .map_or(row.text.as_str(), |(_, target)| target)
                    .to_owned(),
            ),
            BotItemEventKind::Status => {
                let to = row
                    .text
                    .rsplit("-> ")
                    .next()
                    .unwrap_or_default()
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .trim();
                let Some(status) = BotItemStatus::ALL.into_iter().find(|s| s.as_str() == to) else {
                    continue;
                };
                ("status", Some(status.as_str()), String::new())
            }
            BotItemEventKind::Snoozed | BotItemEventKind::Unsnoozed => continue,
        };
        notes.push((
            row.created_at_ms,
            json!({
                "id": format!("item:{}:{}", row.item_uid, row.event_id),
                "kind": "item",
                "at_ms": row.created_at_ms,
                "actor": actor_kind,
                "action": action,
                "status": to_status.unwrap_or_else(|| row.item_status.as_str()),
                "item_uid": row.item_uid,
                "item_number": row.item_number,
                "title": row.item_title,
                "detail": detail,
            }),
        ));
    }

    if let Ok(entries) = mgr.store().get_memory_history(&bot_id, Some(40)) {
        for entry in entries {
            if entry.timestamp_ms < since {
                continue;
            }
            if !(entry.actor == "bot" || entry.actor.starts_with("bot:")) {
                continue;
            }
            if !is_home && entry.turn_session() != Some(session_id.0) {
                continue;
            }
            let other_changes = entry.added.is_empty() && entry.removed.is_empty();
            notes.push((
                entry.timestamp_ms,
                json!({
                    "id": format!("mem:{}", entry.entry_id),
                    "kind": "memory",
                    "at_ms": entry.timestamp_ms,
                    "added": entry.added,
                    "removed": entry.removed,
                    "other_changes": other_changes,
                }),
            ));
        }
    }

    notes.sort_by_key(|(ts, _)| *ts);
    if notes.len() > 40 {
        notes.drain(..notes.len() - 40);
    }
    let out: Vec<Value> = notes.into_iter().map(|(_, v)| v).collect();
    let mut guard = crate::session::lock(cache);
    if guard.len() >= BOT_NOTES_CAP {
        guard.retain(|_, (_, at, _)| at.elapsed() < BOT_NOTES_TTL);
        if guard.len() >= BOT_NOTES_CAP
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, (_, at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
    }
    guard.insert(cache_key, (stamp, Instant::now(), out.clone()));
    Some(out)
}

#[cfg(test)]
fn chat_page_value(
    snapshot: krill_proto::agent_history::ChatPollSnapshot,
    offset: u64,
) -> io::Result<Value> {
    let mut value = chat_page_value_for(snapshot, offset, false)?;
    bound_chat_page_value(&mut value);
    Ok(value)
}

#[cfg(test)]
fn chat_page_value_for(
    snapshot: krill_proto::agent_history::ChatPollSnapshot,
    offset: u64,
    is_bot_session: bool,
) -> io::Result<Value> {
    chat_page_value_for_with_origins(snapshot, offset, is_bot_session, None).map(|(v, _)| v)
}

fn chat_page_value_for_with_origins(
    mut snapshot: krill_proto::agent_history::ChatPollSnapshot,
    offset: u64,
    is_bot_session: bool,
    origins: Option<&[crate::agent_history::chat::ChatItemOrigin]>,
) -> io::Result<(Value, Vec<u64>)> {
    let identity = crate::agent_history::chat::generation(&snapshot);
    let generation = hex(ring::digest::digest(&ring::digest::SHA256, identity.as_bytes()).as_ref());
    let start = if snapshot.reset { 0 } else { offset };
    let aligned_origins = origins.filter(|o| o.len() == snapshot.items.len());
    let mut kept_meta: Vec<(String, String, Option<OwnerDecisionNotice>)> =
        Vec::with_capacity(snapshot.items.len());
    let mut kept_starts: Vec<u64> = Vec::with_capacity(snapshot.items.len());
    let mut kept_items = Vec::with_capacity(snapshot.items.len());
    for (orig_index, mut item) in snapshot.items.into_iter().enumerate() {
        if item.kind == krill_proto::agent_history::ChatItemKind::Assistant
            && let Some(cleaned) =
                krill_proto::bots::strip_quiet_marker(&item.text).map(str::to_owned)
        {
            if cleaned.is_empty() {
                continue;
            }
            item.text = cleaned;
        }
        let mut decision_notice = None;
        if item.kind == krill_proto::agent_history::ChatItemKind::User {
            if is_bot_session
                && let Some(stripped) = krill_proto::bots::strip_bot_prompt_wrappers(&item.text)
            {
                let cleaned = stripped.trim().to_owned();
                if cleaned.is_empty() && item.file_path.is_empty() {
                    continue;
                }
                item.text = cleaned;
            }
            if let Some(parsed) = parse_owner_answered_item(&item.text) {
                decision_notice = Some(parsed);
            }
        }
        let (item_id, item_start) =
            if let Some(origin) = aligned_origins.and_then(|o| o.get(orig_index)) {
                (origin.id.clone(), origin.start_offset)
            } else {
                (format!("{start}:{orig_index}"), start)
            };
        kept_meta.push((item_id, item.at.clone(), decision_notice));
        kept_starts.push(item_start);
        kept_items.push(item);
    }
    snapshot.items = kept_items;
    // `at`은 postcard 와이어에서 빠지는 필드라 직렬화 뒤 같은 순서의 항목에 붙인다.
    let mut value = to_value(snapshot)?;
    if let Some(object) = value.as_object_mut() {
        object.insert("generation".into(), generation.into());
        object.insert("page_start".into(), start.into());
        object.insert("reply_mode".into(), "review_in_term".into());
        if let Some(items) = object.get_mut("items").and_then(Value::as_array_mut) {
            for (item, (item_id, at, decision_notice)) in items.iter_mut().zip(kept_meta) {
                if let Some(fields) = item.as_object_mut() {
                    fields.insert("id".into(), item_id.into());
                    if !at.is_empty() {
                        fields.insert("at".into(), at.into());
                    }
                    if let Some(OwnerDecisionNotice {
                        item_num,
                        title,
                        decision,
                    }) = decision_notice
                    {
                        fields.insert("kind".into(), "bot_decision_answer".into());
                        fields.insert("item_num".into(), item_num.into());
                        fields.insert("title".into(), title.into());
                        fields.insert("text".into(), decision.into());
                    }
                }
            }
        }
    }
    Ok((value, kept_starts))
}

fn extract_pending_reasoning_envelope(
    registry: &Registry,
    value: &Value,
    translator_version: u64,
) -> Option<feed::PendingReasoningEnvelope> {
    if !registry.thinking_translator().is_translation_active() {
        return None;
    }
    let items_arr = value.get("items")?.as_array()?;
    if items_arr.is_empty() {
        return None;
    }
    let page_start = value.get("page_start").and_then(Value::as_u64).unwrap_or(0);
    let now = Instant::now();
    let mut pending = Vec::new();
    for item in items_arr {
        if item.get("kind").and_then(Value::as_str) != Some("reasoning") {
            continue;
        }
        if item
            .get("translated_text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(text) = item.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !crate::thinking_translate::needs_korean_translation(text) {
            continue;
        }
        pending.push(feed::PendingReasoningItem {
            id: id.to_owned(),
            text: text.to_owned(),
            orig_page_start: page_start,
            item_json: item.clone(),
            enqueued_at: now,
        });
    }
    if pending.is_empty() {
        return None;
    }
    if pending.len() > feed::MAX_PENDING_REASONING {
        let drop_n = pending.len() - feed::MAX_PENDING_REASONING;
        pending.drain(..drop_n);
    }
    Some(feed::PendingReasoningEnvelope {
        agent: value
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        session_id: value
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        transcript_path: value
            .get("transcript_path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        generation: value
            .get("generation")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        translator_version,
        items: pending,
    })
}

struct JournalChatLiveDecor {
    engine_mode: krill_proto::bots::BotEngineMode,
    lifecycle: krill_proto::bots::BotSessionLifecycle,
    provider: String,
    working: bool,
    runtime_fence: u64,
    streaming_text: String,
    streaming_reasoning: String,
    streaming_reasoning_translated: Option<String>,
    pending_prompt: Option<krill_proto::bots::BotPendingPromptRequest>,
}

impl JournalChatLiveDecor {
    fn fingerprint(&self) -> u64 {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        ctx.update(self.engine_mode.as_str().as_bytes());
        ctx.update(&[0]);
        ctx.update(self.lifecycle.as_str().as_bytes());
        ctx.update(&[0]);
        ctx.update(self.provider.as_bytes());
        ctx.update(&[0, u8::from(self.working)]);
        ctx.update(&self.runtime_fence.to_le_bytes());
        ctx.update(&(self.streaming_text.len() as u64).to_le_bytes());
        ctx.update(self.streaming_text.as_bytes());
        ctx.update(&(self.streaming_reasoning.len() as u64).to_le_bytes());
        ctx.update(self.streaming_reasoning.as_bytes());
        if let Some(ref translated) = self.streaming_reasoning_translated {
            ctx.update(&[1]);
            ctx.update(&(translated.len() as u64).to_le_bytes());
            ctx.update(translated.as_bytes());
        } else {
            ctx.update(&[0]);
        }
        if let Some(ref prompt) = self.pending_prompt {
            ctx.update(&[1]);
            if let Ok(encoded) = serde_json::to_vec(prompt) {
                ctx.update(&encoded);
            }
        } else {
            ctx.update(&[0]);
        }
        let digest = ctx.finish();
        let bytes = digest.as_ref();
        let mut head = [0u8; 8];
        if let Some(slice) = bytes.get(..8) {
            head.copy_from_slice(slice);
        }
        u64::from_le_bytes(head)
    }
}

#[derive(Clone, Copy)]
enum KnownJournal<'a> {
    Loaded(Option<&'a crate::bots::journal::JournalSessionRecord>),
}

fn collect_bot_chat_decor(
    registry: &Registry,
    session_id: SessionId,
    known_journal: KnownJournal<'_>,
) -> Option<(krill_proto::bots::BotId, bool, Option<JournalChatLiveDecor>)> {
    let mgr = registry.bots_if_configured()?;
    let KnownJournal::Loaded(loaded_rec) = known_journal;
    let bid = if let Some(rec) = loaded_rec {
        rec.bot_id.clone()
    } else {
        mgr.bot_id_for_session_in(registry, session_id)?
    };
    let is_home = loaded_rec.is_some_and(|rec| rec.kind == krill_proto::bots::BotSessionKind::Home)
        || mgr.runtime().session_kind(session_id) == Some(krill_proto::bots::BotSessionKind::Home);
    let journal_meta = loaded_rec
        .filter(|rec| rec.lifecycle != krill_proto::bots::BotSessionLifecycle::Closed)
        .map(|rec| {
            let live_driver = mgr.structured().driver(session_id);
            let live_pty = registry.is_bot_session_live(session_id);
            let lifecycle = if live_driver.is_some() {
                krill_proto::bots::BotSessionLifecycle::Live
            } else if live_pty {
                if rec.lifecycle == krill_proto::bots::BotSessionLifecycle::PtyTakeover {
                    krill_proto::bots::BotSessionLifecycle::PtyTakeover
                } else {
                    krill_proto::bots::BotSessionLifecycle::Live
                }
            } else {
                rec.lifecycle
            };
            let working = if live_driver.is_some() {
                mgr.is_structured_session_working(session_id)
            } else if lifecycle == krill_proto::bots::BotSessionLifecycle::AtRest {
                false
            } else {
                mgr.runtime().turn_running(session_id)
                    || (live_pty && registry.agent_working(session_id))
            };
            let stream = mgr.structured().active_stream(session_id);
            let pending_prompt = mgr.structured().pending_prompt(session_id).map(|p| {
                krill_proto::bots::BotPendingPromptRequest {
                    request_id: p.request_id,
                    kind: p.kind,
                    title: p.title,
                    text: p.text,
                    tool_name: p.tool_name,
                    options: p.options,
                    multi_select: p.multi_select,
                }
            });
            let streaming_reasoning = stream
                .as_ref()
                .map_or_else(String::new, |s| s.reasoning.clone());
            let streaming_reasoning_translated = registry
                .thinking_translator()
                .translate_or_enqueue_for_session(Some(session_id), &streaming_reasoning, true);
            JournalChatLiveDecor {
                engine_mode: rec.engine_mode,
                lifecycle,
                provider: rec.provider.clone(),
                working,
                runtime_fence: rec.runtime_fence,
                streaming_text: stream.as_ref().map_or_else(String::new, |s| s.text.clone()),
                streaming_reasoning,
                streaming_reasoning_translated,
                pending_prompt,
            }
        });
    Some((bid, is_home, journal_meta))
}

fn decorate_chat_page_with(
    registry: &Registry,
    session_id: SessionId,
    value: &mut Value,
    mut item_starts: Vec<u64>,
    include_bot_notes: bool,
    known_journal: Option<&crate::bots::journal::JournalSessionRecord>,
    precomputed_decor: PrecomputedBotDecor<'_>,
) {
    let cleared_at_ms = registry.chat_cleared_at_ms(session_id);
    let state_str = agent_state_label(registry.session_agent_state(session_id));
    let owned_decor;
    let bot_info: Option<&BotChatDecor> = match precomputed_decor {
        PrecomputedBotDecor::Compute => {
            owned_decor =
                collect_bot_chat_decor(registry, session_id, KnownJournal::Loaded(known_journal));
            owned_decor.as_ref()
        }
        PrecomputedBotDecor::Ready(decor) => decor,
    };
    let has_journal = bot_info.is_some_and(|(_, _, jm)| jm.is_some());
    let bot_notes = include_bot_notes.then(|| {
        let known_meta = known_journal.map(|rec| {
            (
                &rec.bot_id,
                rec.kind == krill_proto::bots::BotSessionKind::Home,
                rec.created_at_ms,
            )
        });
        collect_bot_chat_notes(registry, session_id, cleared_at_ms, known_meta)
    });
    if let Some(object) = value.as_object_mut() {
        object.insert("session_state".into(), state_str.into());
        // Inject `cleared_at_ms` ONLY for legacy PTY sessions (`journal_meta.is_none()`):
        // journal-backed structured sessions preserve full history above the
        // `krill:divider:context_clear` divider and must not trigger mobile's
        // `applyCrossClientClear()` full-history wipe.
        if !has_journal && let Some(ms) = cleared_at_ms {
            object.insert("cleared_at_ms".into(), ms.into());
        }
        if let Some((bid, is_home, journal_meta)) = bot_info {
            object.insert("bot_id".into(), bid.as_str().into());
            if *is_home {
                object.insert("is_bot_home".into(), Value::Bool(true));
            }
            if let Some(jm) = journal_meta {
                object.insert("engine_mode".into(), jm.engine_mode.as_str().into());
                object.insert("lifecycle".into(), jm.lifecycle.as_str().into());
                if !jm.provider.is_empty() {
                    object.insert("active_agent_id".into(), jm.provider.as_str().into());
                }
                object.insert("working".into(), Value::Bool(jm.working));
                object.insert("runtime_fence".into(), jm.runtime_fence.into());
                object.insert("streaming_text".into(), jm.streaming_text.as_str().into());
                object.insert(
                    "streaming_reasoning".into(),
                    jm.streaming_reasoning.as_str().into(),
                );
                if let Some(ref translated) = jm.streaming_reasoning_translated {
                    object.insert(
                        "streaming_reasoning_translated".into(),
                        translated.as_str().into(),
                    );
                }
                let prompt_val = jm
                    .pending_prompt
                    .as_ref()
                    .and_then(|p| serde_json::to_value(p).ok())
                    .unwrap_or(Value::Null);
                object.insert("pending_prompt".into(), prompt_val);
            }
        }
        if let Some(Some(notes)) = bot_notes {
            object.insert("bot_notes".into(), Value::Array(notes));
        }
    }
    bound_chat_page_value_with_starts(value, &mut item_starts);
}

fn review_in_term() -> io::Error {
    io::Error::other(
        "This historical request cannot be verified against the current question. Confirm in Term.",
    )
}

const RPC_GENERIC_ERROR: &str = "Request failed. Check the desktop connection and try again.";

fn contains_session_prefix(lower: &str) -> bool {
    let mut rest = lower;
    while let Some((_, after)) = rest.split_once("session ") {
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after.as_bytes().get(digits) == Some(&b':') {
            return true;
        }
        rest = after;
    }
    false
}

fn redact_local_paths(input: &str) -> String {
    const POSIX_PREFIXES: &[&str] = &["/users/", "/home/", "/var/", "/tmp/", "/volumes/"];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(tail) = input.get(i..) {
        let Some(ch) = tail.chars().next() else {
            break;
        };
        let at_token_start = i == 0
            || bytes.get(i.saturating_sub(1)).is_some_and(|&prev| {
                matches!(
                    prev,
                    b' ' | b'\t'
                        | b'\n'
                        | b'\r'
                        | b'\''
                        | b'"'
                        | b'('
                        | b'['
                        | b'{'
                        | b':'
                        | b'='
                        | b','
                )
            });
        let posix_match = at_token_start
            && POSIX_PREFIXES.iter().any(|prefix| {
                tail.get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            });
        let win_match = at_token_start
            && bytes.get(i).is_some_and(u8::is_ascii_alphabetic)
            && bytes.get(i + 1) == Some(&b':')
            && bytes.get(i + 2) == Some(&b'\\');
        if posix_match || win_match {
            out.push_str("[path]");
            while let Some(&b) = bytes.get(i) {
                if matches!(
                    b,
                    b' ' | b'\t' | b'\n' | b'\r' | b'\'' | b'"' | b')' | b']' | b'}' | b',' | b';'
                ) {
                    break;
                }
                i += 1;
            }
            while i < bytes.len() && !input.is_char_boundary(i) {
                i += 1;
            }
            continue;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_mobile_rpc_error(err: &io::Error) -> String {
    let raw = err.to_string();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return RPC_GENERIC_ERROR.to_string();
    }
    if trimmed.eq_ignore_ascii_case("invalid mobile authentication or frame")
        || trimmed.contains("Confirm in Term")
    {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if err.kind() == io::ErrorKind::TimedOut {
        return "Request timed out. Try again.".to_string();
    }
    if err.kind() == io::ErrorKind::PermissionDenied
        && (lower == "permission denied" || lower.contains("os error"))
    {
        return "Permission denied on desktop.".to_string();
    }
    if matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::UnexpectedEof
    ) || lower.contains("os error")
        || lower.contains("broken pipe")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
        || lower.contains("unexpected control reply")
        || lower.contains("unexpected daemon reply")
        || lower.contains("bad request")
        || lower.contains("usage api")
        || lower.contains(".sock")
        || trimmed.starts_with("\\\\")
        || trimmed.contains("\\\\")
        || lower.contains("sqlite")
        || lower.contains("rusqlite")
        || lower.contains("database is locked")
        || lower.contains("no such table")
        || lower.contains("constraint failed")
        || lower.contains("sql logic error")
        || lower.contains("vault")
        || lower.contains("master key")
        || lower.contains("secrets.enc")
        || lower.contains("secrets.key")
        || lower.contains("dpapi")
        || lower.contains("keychain")
        || lower.contains("cryptprotect")
        || contains_session_prefix(&lower)
    {
        return RPC_GENERIC_ERROR.to_string();
    }
    if lower == "entity not found" || lower == "no such file or directory" {
        return "File or folder not found on desktop.".to_string();
    }
    redact_local_paths(trimmed)
}

pub(crate) fn sanitize_tap_reason(error: &io::Error) -> &'static str {
    if error.kind() == io::ErrorKind::NotFound {
        return "Session is no longer active.";
    }
    match error.to_string().trim() {
        "Session has exited." => "Session has exited.",
        "Wait for the running agent to become idle" => "Wait for the running agent to become idle",
        "Wait for an idle Claude Code 2.1.311 or later chat with an empty native composer" => {
            "Wait for an idle Claude Code 2.1.311 or later chat with an empty native composer"
        }
        "Wait for an idle Claude Code chat with an empty native composer" => {
            "Wait for an idle Claude Code chat with an empty native composer"
        }
        "Wait for an idle Codex 0.164.0 or later chat with an empty native composer" => {
            "Wait for an idle Codex 0.164.0 or later chat with an empty native composer"
        }
        _ => "Could not connect to the live agent session.",
    }
}

/// Carries a structured [`krill_proto::bots::BotSessionRefusal`] through `io::Error` so
/// `Backend::request` emits `data.refusal` instead of collapsing it into a generic error
/// (Orca `e1779f39` / `#46892`, `5fba3d89` / `#46862`).
#[derive(Debug)]
struct BotRefusedIoError(krill_proto::bots::BotSessionRefusal);

impl std::fmt::Display for BotRefusedIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.message_en(None))
    }
}

impl std::error::Error for BotRefusedIoError {}

impl Backend {
    pub(super) fn new(registry: Weak<Registry>, dir: Option<&Path>, hello: ServerHello) -> Self {
        Self {
            registry,
            dir: dir.map(Path::to_path_buf),
            hello,
            host: host_metadata(),
            git_cache: Arc::default(),
            git_inflight: Arc::default(),
            git_revision: Arc::default(),
            repo_icons: Arc::default(),
            snapshot_cache: Mutex::default(),
            snapshot_rev: AtomicU64::default(),
            catalog_cache: Mutex::default(),
            settings_lock: Mutex::default(),
            drop_inbox: krill_proto::os::home_dir().map(|home| krill_proto::drop::inbox_dir(&home)),
            drop_lock: Mutex::default(),
            voice_fallback: std::sync::OnceLock::new(),
            #[cfg(test)]
            voice_override: std::sync::OnceLock::new(),
            push_fallback: std::sync::OnceLock::new(),
            pending_models: Arc::default(),
            pending_model_workers: Arc::default(),
            pending_model_seq: Arc::default(),
            bots_hub_cache: Mutex::default(),
            bots_workspace_cache: Mutex::default(),
            missing_bots: Mutex::default(),
        }
    }
    #[cfg(test)]
    fn set_voice_service_for_test(&self, service: Arc<crate::voice::VoiceService>) {
        self.voice_override.set(service).ok();
    }
    fn voice_service(&self) -> Arc<crate::voice::VoiceService> {
        #[cfg(test)]
        if let Some(svc) = self.voice_override.get() {
            return Arc::clone(svc);
        }
        if let Some(reg) = self.registry.upgrade() {
            reg.voice()
        } else {
            Arc::clone(
                self.voice_fallback
                    .get_or_init(|| Arc::new(crate::voice::VoiceService::new(self.dir.as_deref()))),
            )
        }
    }
    pub(super) fn push_service(&self) -> Arc<super::push::WebPushService> {
        if let Some(reg) = self.registry.upgrade() {
            reg.web_push()
        } else {
            Arc::clone(
                self.push_fallback.get_or_init(|| {
                    Arc::new(super::push::WebPushService::new(self.dir.as_deref()))
                }),
            )
        }
    }
    pub(super) fn revoke_push_device(&self, device_id: Option<&str>, all: bool) {
        if let Some(reg) = self.registry.upgrade() {
            if reg.has_web_push_subscriptions() {
                reg.web_push().revoke_device(device_id, all);
            }
        } else if let Some(svc) = self.push_fallback.get() {
            svc.revoke_device(device_id, all);
        }
    }
    pub(super) fn request(&self, request: &str) -> String {
        let result = (|| {
            if request.len() > 750_000 {
                return Err(invalid());
            }
            let action: Action = serde_json::from_str(request).map_err(|_| invalid())?;
            self.handle_raw(action)
        })();
        let out = match result {
            Ok(RpcResponse::PreSerializedOk(json)) => {
                if json.len() < ipc::MAX_FRAME.saturating_sub(32) {
                    (*json).clone()
                } else {
                    "{\"ok\":false,\"error\":\"response unavailable\"}".into()
                }
            }
            Ok(RpcResponse::Value(data)) => {
                let value = json!({"ok":true,"data":data});
                serde_json::to_string(&value)
                    .ok()
                    .filter(|text| text.len() < ipc::MAX_FRAME.saturating_sub(32))
                    .unwrap_or_else(|| "{\"ok\":false,\"error\":\"response unavailable\"}".into())
            }
            Err(e) => {
                let value = if let Some(refused) = e
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<BotRefusedIoError>())
                {
                    json!({
                        "ok": false,
                        "error": refused.0.message_en(None),
                        "data": { "refusal": &refused.0 }
                    })
                } else {
                    json!({"ok":false,"error":sanitize_mobile_rpc_error(&e)})
                };
                serde_json::to_string(&value)
                    .ok()
                    .filter(|text| text.len() < ipc::MAX_FRAME.saturating_sub(32))
                    .unwrap_or_else(|| "{\"ok\":false,\"error\":\"response unavailable\"}".into())
            }
        };
        crate::alloc::purge();
        out
    }
    fn handle_raw(&self, action: Action) -> io::Result<RpcResponse> {
        match action {
            Action::BotsHub {
                limit,
                capabilities,
                since,
            } => self.handle_bots_hub_raw(limit, &capabilities, since.as_deref()),
            Action::BotsWorkspace {
                bot_id,
                include_closed,
                include_snoozed,
                include_rail,
                capabilities,
                since,
            } => self.handle_bots_workspace_raw(
                &bot_id,
                include_closed,
                include_snoozed,
                include_rail,
                &capabilities,
                since.as_deref(),
            ),
            other => self.handle(other).map(RpcResponse::Value),
        }
    }
    fn handle(&self, action: Action) -> io::Result<Value> {
        match action {
            Action::Snapshot { since, feed } => {
                let (mut value, rev) = self.snapshot_versioned(since.as_deref())?;
                // 응답은 언제나 피드에 반영한다. rev·현재 간격은 feed를 보낸(새) 클라이언트에만 덧붙여
                // 옛 클라이언트의 응답은 그대로 둔다(etag 밖이라 본문 동일성에도 영향 없음).
                if let Some(etag) = value.get("etag").and_then(Value::as_str).map(str::to_owned)
                    && let Some(armed) = feed::observe(feed, &etag, rev)
                    && feed.is_some()
                    && let Some(object) = value.as_object_mut()
                {
                    object.insert("rev".into(), rev.into());
                    object.insert("feed".into(), armed.into());
                }
                Ok(value)
            }
            Action::SaveQuickCommands { commands } => self.save_quick_commands(commands),
            Action::CreateTerminal {
                cwd_session,
                workspace,
                agent,
            } => {
                let program = match agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    None => Program::Login,
                    Some(id) if crate::agent::control::valid_session_id(id) => {
                        Program::Agent { id: id.to_owned() }
                    }
                    Some(_) => return Err(invalid()),
                };
                let cwd = match (cwd_session, workspace) {
                    (Some(session), None) => self.cwd(session)?,
                    (None, Some(key)) => {
                        let repositories = self
                            .registry
                            .upgrade()
                            .ok_or_else(invalid)?
                            .mobile_repositories()?;
                        self.catalog(&repositories).cwd(&key).ok_or_else(invalid)?
                    }
                    _ => return Err(invalid()),
                };
                match self.control(&Request::Create(Create {
                    program,
                    cwd: cwd.into_os_string().into_vec(),
                    cols: 80,
                    rows: 24,
                    account: None,
                }))? {
                    Reply::Created { session, .. } => {
                        self.prewarm_composer(session.0);
                        Ok(json!({"session":session.0}))
                    }
                    Reply::Failed(error) => Err(io::Error::other(error.to_string())),
                    _ => Err(invalid()),
                }
            }
            Action::CreateWorkspace {
                repository,
                name,
                base,
                agent,
                setup_hash,
                skip_setup,
            } => {
                let program = match agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    None => Program::Login,
                    Some(id) if crate::agent::control::valid_session_id(id) => {
                        Program::Agent { id: id.to_owned() }
                    }
                    Some(_) => return Err(invalid()),
                };
                let name = name.trim();
                if name.is_empty()
                    || name.len() > 256
                    || name.chars().any(char::is_control)
                    || base
                        .as_ref()
                        .is_some_and(|b| b.len() > 256 || b.chars().any(char::is_control))
                    || skip_setup && setup_hash.is_some()
                {
                    return Err(invalid());
                }
                let repositories = self
                    .registry
                    .upgrade()
                    .ok_or_else(invalid)?
                    .mobile_repositories()?;
                let repo = self
                    .catalog(&repositories)
                    .repository(&repository)
                    .ok_or_else(invalid)?;
                let setup = if skip_setup {
                    control::Setup::Skip
                } else if let Some(hash) = setup_hash {
                    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(invalid());
                    }
                    let bytes = hash
                        .as_bytes()
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| {
                            std::str::from_utf8(pair)
                                .map_err(|_| invalid())
                                .and_then(|s| u8::from_str_radix(s, 16).map_err(|_| invalid()))
                        })
                        .collect::<io::Result<Vec<_>>>()?;
                    control::Setup::Approve(bytes)
                } else {
                    control::Setup::Ask
                };
                match self.control(&Request::NewWorktree(control::NewWorktree {
                    repo,
                    name: name.to_owned(),
                    base: base.filter(|b| !b.trim().is_empty()),
                    setup,
                }))? {
                    Reply::SetupUntrusted { script, hash } => {
                        Ok(json!({"needs_setup":true,"script":script,"hash":hex(&hash)}))
                    }
                    Reply::WorktreeCreated(mut tree) => {
                        let session = if let Ok(Reply::Created { session, .. }) =
                            self.control(&Request::Create(Create {
                                program,
                                cwd: tree.path.clone(),
                                cols: 80,
                                rows: 24,
                                account: None,
                            })) {
                            if let Some(dir) = self.dir.as_deref()
                                && !krill_proto::git::is_default_branch_or_worktree_name(name)
                            {
                                krill_proto::git::record_session_auto_title(dir, session, name)
                                    .ok();
                            }
                            self.prewarm_composer(session.0);
                            Some(session.0)
                        } else {
                            tree.warnings
                                .push("Workspace created; terminal unavailable".to_string());
                            None
                        };
                        let path = PathBuf::from(std::ffi::OsStr::from_bytes(&tree.path));
                        let path = krill_proto::os::canonicalize(&path)
                            .unwrap_or_else(|_| krill_proto::os::shell_path(&path));
                        Ok(json!({"workspace":hex(path.as_os_str().as_bytes()),
                            "path":path.to_string_lossy(),"branch":tree.branch,"session":session,
                            "setup_session":tree.setup.map(|s| s.0),"warnings":tree.warnings}))
                    }
                    Reply::WorktreeFailed(error) => Err(io::Error::other(error)),
                    Reply::Failed(error) => Err(io::Error::other(error.to_string())),
                    _ => Err(invalid()),
                }
            }
            Action::CloseTerminal { session } => {
                match self.control(&Request::Close {
                    session: SessionId(session),
                })? {
                    Reply::Closed => Ok(json!({"closed":true})),
                    Reply::Failed(error) => Err(io::Error::other(error.to_string())),
                    _ => Err(invalid()),
                }
            }
            Action::Prompt {
                session,
                text,
                photo,
                photos,
                attachments,
                mode,
                reply_to_item_id,
                reply_to_excerpt,
            } => {
                if text.len() >= krill_proto::input::MAX_INPUT {
                    return Err(invalid());
                }
                if !text.trim().is_empty() {
                    let cwd = self.registry.upgrade().and_then(|reg| {
                        reg.voice_target_cwd(
                            krill_proto::voice::VoiceTargetKind::Session,
                            &session.to_string(),
                        )
                    });
                    self.voice_service().observe_prompt(
                        krill_proto::voice::VoiceTargetKind::Session,
                        &session.to_string(),
                        &text,
                        cwd,
                    );
                }
                let all_photos: Vec<PreparedPhoto> = photo.into_iter().chain(photos).collect();
                if all_photos.len().saturating_add(attachments.len()) > 4 {
                    let message = if attachments.is_empty() {
                        "Maximum 4 photos per message."
                    } else {
                        "Maximum 4 attachments per message."
                    };
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
                }
                let mut seen_attachments = HashSet::with_capacity(attachments.len());
                let mut attachment_paths = Vec::with_capacity(attachments.len());
                for id in &attachments {
                    if !seen_attachments.insert(id.as_str()) {
                        return Err(invalid());
                    }
                    attachment_paths.push(resolve_staged_attachment(id)?);
                }
                if let Some(reg) = self.registry.upgrade()
                    && let Some(status) = reg.mobile_session_status_nonblocking(SessionId(session))
                    && matches!(
                        status.state,
                        control::AgentState::Waiting | control::AgentState::Blocked
                    )
                {
                    let has_live_prompt =
                        reg.session_capture(SessionId(session))
                            .is_some_and(|screen| {
                                krill_proto::screen::prompt::detect(&screen.rows).is_some()
                            });
                    if has_live_prompt {
                        return Err(io::Error::other(
                            "Wait for the active prompt before sending a new message",
                        ));
                    }
                }
                // Prepare images before sending anything, then submit attachment paths and text in order.
                let mut decoded_photos = Vec::with_capacity(all_photos.len());
                let mut total_photo_bytes: usize = 0;
                for item in all_photos {
                    let (ext, bytes) = decode_photo(&item.mime, &item.data)?;
                    total_photo_bytes = total_photo_bytes.saturating_add(bytes.len());
                    if total_photo_bytes > MAX_PROMPT_PHOTO_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Photos are too large to send together. Remove a photo or choose smaller images.",
                        ));
                    }
                    decoded_photos.push((ext, bytes));
                }
                let mut saved_paths = Vec::with_capacity(decoded_photos.len());
                for (ext, bytes) in decoded_photos {
                    match write_photo(ext, &bytes) {
                        Ok(path) => saved_paths.push(path),
                        Err(err) => {
                            for saved in saved_paths {
                                fs::remove_file(saved).ok();
                            }
                            return Err(err);
                        }
                    }
                }
                let mut all_paths =
                    Vec::with_capacity(saved_paths.len().saturating_add(attachment_paths.len()));
                all_paths.extend(saved_paths.iter().cloned());
                all_paths.extend(attachment_paths);
                let combined = if all_paths.is_empty() {
                    text
                } else {
                    let quoted: Vec<String> = all_paths
                        .iter()
                        .map(|path| quote_mobile_attachment_path(path, cfg!(windows)))
                        .collect();
                    if text.trim().is_empty() {
                        quoted.join(" ")
                    } else {
                        format!("{} {text}", quoted.join(" "))
                    }
                };
                let agy_steer_baseline = if mode == PromptMode::Steer {
                    self.registry.upgrade().and_then(|reg| {
                        let is_agy = reg
                            .mobile_session_status_nonblocking(SessionId(session))
                            .is_some_and(|s| krill_proto::agent::canonical_id(&s.agent) == "agy");
                        if !is_agy {
                            return None;
                        }
                        let baseline =
                            reg.session_capture(SessionId(session)).map_or(0, |screen| {
                                krill_proto::screen::agy::count_queued_matches(&screen, &combined)
                                    .count
                            });
                        Some(baseline)
                    })
                } else {
                    None
                };
                let clear_cmd = if all_paths.is_empty() {
                    let trimmed = combined.trim();
                    let is_clear = trimmed.eq_ignore_ascii_case("/clear");
                    let is_new = trimmed.eq_ignore_ascii_case("/new");
                    if is_clear || is_new {
                        let agent = self
                            .registry
                            .upgrade()
                            .and_then(|reg| {
                                let from_status = reg
                                    .mobile_session_status_nonblocking(SessionId(session))?
                                    .agent;
                                if !from_status.is_empty() {
                                    return Some(from_status);
                                }
                                reg.session_agent_profile(SessionId(session))
                            })
                            .unwrap_or_default();
                        let canon = krill_proto::agent::canonical_id(&agent);
                        let lower = canon.to_ascii_lowercase();
                        let uses_new =
                            lower.contains("opencode") || lower == "omp" || lower == "pi";
                        let is_codex = lower.contains("codex");
                        if is_clear || uses_new || is_codex {
                            // Live Codex 0.172.0 opens an interactive git worktree modal on `/new`
                            // that swallows the next prompt, whereas `/clear` clears cleanly with
                            // zero modal. Translate `/clear -> /new` ONLY for opencode/omp/pi.
                            let cmd = if uses_new { "/new" } else { "/clear" };
                            Some(cmd.to_owned())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                let send_text = clear_cmd.as_deref().unwrap_or(&combined);
                // MOB-1 / BOT-2 / MODEL-2: Route both normal prompts and `/clear` for bot-bound
                // sessions through serialized bot delivery (preamble gate + delivery lock +
                // startup error check + transparent resume for dormant/exited normal prompts).
                let bot_binding = if send_text.trim().is_empty() {
                    None
                } else {
                    self.registry.upgrade().and_then(|reg| {
                        let bots = Arc::clone(reg.bots_if_configured()?);
                        let bot_id = bots.bot_id_for_session_in(&reg, SessionId(session))?;
                        Some((reg, bots, bot_id))
                    })
                };
                if clear_cmd.is_none() && mode != PromptMode::Steer && !send_text.trim().is_empty()
                {
                    self.flush_pending_model_before_prompt(session);
                }
                let delivered_via_bot = bot_binding.is_some();
                let map_bot_err = |err: crate::bots::runtime::BotStartError| match err {
                    crate::bots::runtime::BotStartError::Refused(refusal) => {
                        io::Error::other(BotRefusedIoError(refusal))
                    }
                    crate::bots::runtime::BotStartError::Other(msg) => io::Error::other(msg),
                };
                let is_structured_journal_bot = bot_binding.as_ref().is_some_and(|(_, bots, _)| {
                    bots.is_journal_or_structured_session(SessionId(session))
                });
                let result: io::Result<Option<SessionId>> = if clear_cmd.is_some() {
                    if let Some((reg, bots, bot_id)) = bot_binding {
                        self.ensure_not_agy_auth_screen(session).and_then(|()| {
                            bots.clear_owner_chat_in(&reg, &bot_id, SessionId(session), send_text)
                                .map(|()| None)
                                .map_err(map_bot_err)
                        })
                    } else if let Some(reg) = self.registry.upgrade() {
                        let sid = SessionId(session);
                        if reg.is_session_closed(sid)
                            || !reg.is_session_live(sid)
                            || reg.is_agent_exited(sid)
                        {
                            Err(io::Error::other("Session has exited."))
                        } else {
                            self.ensure_not_agy_auth_screen(session).and_then(|()| {
                                reg.deliver_bot_input(sid, send_text.as_bytes(), true)
                                    .map(|()| None)
                            })
                        }
                    } else {
                        self.send_prompt(session, send_text).map(|()| None)
                    }
                } else if let Some((reg, bots, bot_id)) = bot_binding {
                    let reply_ctx = bots.build_model_reply_context(
                        &reg,
                        &bot_id,
                        reply_to_item_id.as_deref(),
                        reply_to_excerpt.as_deref(),
                    );
                    self.ensure_not_agy_auth_screen(session).and_then(|()| {
                        // A reply to a parallel work goes to the session doing it.
                        if let Some(item) = reply_to_item_id.as_deref()
                            && bots
                                .reply_to_lane(
                                    &reg,
                                    &bot_id,
                                    SessionId(session),
                                    item,
                                    send_text,
                                    reply_ctx.as_deref(),
                                )
                                .map_err(map_bot_err)?
                        {
                            return Ok(None);
                        }
                        bots.deliver_or_resume_owner_prompt_with_context_in(
                            &reg,
                            &bot_id,
                            SessionId(session),
                            send_text,
                            reply_ctx.as_deref(),
                            mode == PromptMode::Steer,
                        )
                        .map_err(map_bot_err)
                    })
                } else {
                    self.send_prompt(session, send_text).map(|()| None)
                };
                if result.is_err() {
                    for path in saved_paths {
                        fs::remove_file(path).ok();
                    }
                }
                let resumed_session_id = result?;
                let mut cleared_at_ms = None;
                if clear_cmd.is_some() {
                    if !is_structured_journal_bot && let Some(reg) = self.registry.upgrade() {
                        cleared_at_ms = reg.clear_chat_session(SessionId(session)).ok().flatten();
                    }
                    self.clear_pending_model(SessionId(session));
                    if !is_structured_journal_bot {
                        feed::unsubscribe_chat(session);
                    }
                    composer_status::invalidate_all();
                } else {
                    if resumed_session_id.is_none()
                        && let Some(baseline) = agy_steer_baseline
                    {
                        self.promote_agy_steer_if_queued(session, send_text, baseline);
                    }
                    if !delivered_via_bot
                        && let Some(reg) = self.registry.upgrade()
                        && let Some(bots) = reg.bots_if_configured()
                    {
                        bots.on_owner_prompt_submitted_in(&reg, SessionId(session), send_text);
                    }
                }
                if clear_cmd.is_some() {
                    let mut payload = serde_json::Map::new();
                    payload.insert("sent".into(), Value::Bool(true));
                    payload.insert("cleared".into(), Value::Bool(true));
                    if let Some(ms) = cleared_at_ms {
                        payload.insert("cleared_at_ms".into(), ms.into());
                    }
                    Ok(Value::Object(payload))
                } else if let Some(new_sid) = resumed_session_id {
                    Ok(json!({"sent": true, "session_id": new_sid.0}))
                } else {
                    Ok(json!({"sent": true}))
                }
            }
            Action::Interrupt { session } => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let stopped_work = registry
                    .bots_if_configured()
                    .and_then(|bots| bots.stop_open_lane(&registry, SessionId(session)));
                let interrupted = match stopped_work {
                    Some(stopped) => stopped.map(|()| true)?,
                    None => registry.mobile_interrupt(SessionId(session))?,
                };
                let session_state =
                    agent_state_label(registry.session_agent_state(SessionId(session)));
                Ok(json!({"interrupted": interrupted, "session_state": session_state}))
            }
            Action::Approve { .. } => {
                // Transcript IDs and visible text cannot atomically prove the current PTY question.
                // Fail closed, including requests from older clients without a card identity.
                Err(review_in_term())
            }
            Action::Photo {
                session,
                mime,
                data,
                prompt,
            } => {
                struct TempPhotoGuard(Option<PathBuf>);
                impl Drop for TempPhotoGuard {
                    fn drop(&mut self) {
                        if let Some(path) = self.0.take() {
                            fs::remove_file(path).ok();
                        }
                    }
                }
                self.ensure_not_agy_auth_screen(session)?;
                let path = save_photo(&mime, &data)?;
                let mut guard = TempPhotoGuard(Some(path.clone()));
                let quoted = quote_mobile_attachment_path(&path, cfg!(windows));
                let trimmed_prompt = prompt.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let combined = match trimmed_prompt {
                    Some(p) => {
                        if p.len() >= krill_proto::input::MAX_INPUT {
                            return Err(invalid());
                        }
                        format!("{quoted} {p}")
                    }
                    None => format!("{quoted} "),
                };
                let mut resumed_session_id = None;
                if trimmed_prompt.is_some() {
                    self.ensure_not_agy_auth_screen(session)?;
                    self.flush_pending_model_before_prompt(session);
                    // MOB-14 / BOT-2: Route bot session photo+prompt submissions through serialized
                    // bot delivery (with transparent auto-resume for dormant/exited sessions).
                    let bot_binding = self.registry.upgrade().and_then(|reg| {
                        let bots = Arc::clone(reg.bots_if_configured()?);
                        let bot_id = bots.bot_id_for_session_in(&reg, SessionId(session))?;
                        Some((reg, bots, bot_id))
                    });
                    if let Some((reg, bots, bot_id)) = bot_binding {
                        resumed_session_id = bots
                            .deliver_or_resume_owner_prompt_in(
                                &reg,
                                &bot_id,
                                SessionId(session),
                                &combined,
                            )
                            .map_err(|err| match err {
                                crate::bots::runtime::BotStartError::Refused(refusal) => {
                                    io::Error::other(BotRefusedIoError(refusal))
                                }
                                crate::bots::runtime::BotStartError::Other(msg) => {
                                    io::Error::other(msg)
                                }
                            })?;
                    } else {
                        self.send_prompt(session, &combined)?;
                    }
                } else {
                    let bracketed =
                        self.session_bracketed_paste(session) || combined.contains(['\n', '\r']);
                    let payload = if bracketed {
                        format_bracketed_paste(&combined)
                    } else {
                        sanitize_plain_input(&combined)
                    };
                    if payload.len() > krill_proto::input::MAX_INPUT {
                        return Err(invalid());
                    }
                    self.ensure_not_agy_auth_screen(session)?;
                    self.input(session, payload)?;
                }
                guard.0 = None;
                if let Some(new_sid) = resumed_session_id {
                    Ok(json!({
                        "attached": true,
                        "sent": true,
                        "session_id": new_sid.0,
                        "path": path.to_string_lossy(),
                    }))
                } else {
                    Ok(json!({"attached":true,"path":path.to_string_lossy()}))
                }
            }
            Action::AttachPut {
                upload,
                name,
                size,
                offset,
                data,
                session,
                insert,
            } => {
                if insert {
                    let sid = session.ok_or_else(invalid)?;
                    self.ensure_not_agy_auth_screen(sid)?;
                }
                let (received, published) =
                    stage_attachment_chunk(&upload, &name, size, offset, &data)?;
                if let Some(path) = published {
                    if insert {
                        struct StagedAttachmentDirGuard(Option<PathBuf>);
                        impl Drop for StagedAttachmentDirGuard {
                            fn drop(&mut self) {
                                if let Some(dir) = self.0.take() {
                                    fs::remove_dir_all(dir).ok();
                                }
                            }
                        }
                        let mut guard =
                            StagedAttachmentDirGuard(path.parent().map(Path::to_path_buf));
                        let sid = session.ok_or_else(invalid)?;
                        let quoted = quote_mobile_attachment_path(&path, cfg!(windows));
                        let combined = format!("{quoted} ");
                        let bracketed =
                            self.session_bracketed_paste(sid) || combined.contains(['\n', '\r']);
                        let payload = if bracketed {
                            format_bracketed_paste(&combined)
                        } else {
                            sanitize_plain_input(&combined)
                        };
                        if payload.len() > krill_proto::input::MAX_INPUT {
                            return Err(invalid());
                        }
                        self.ensure_not_agy_auth_screen(sid)?;
                        self.input(sid, payload)?;
                        guard.0 = None;
                        return Ok(json!({
                            "received": received,
                            "attachment_id": upload,
                            "attached": true,
                        }));
                    }
                    return Ok(json!({
                        "received": received,
                        "attachment_id": upload,
                    }));
                }
                Ok(json!({"received": received}))
            }
            Action::ChatPoll {
                session,
                offset,
                latest,
                end_offset,
            } => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let sid = SessionId(session);
                let tr_ver_before = registry.thinking_translator().version();
                if latest {
                    let (snapshot, start, origins, journal_rec) =
                        if let Some((snap, start, origins, rec)) = registry
                            .chat_latest_page_journal_with_session_and_origins(sid, end_offset)
                        {
                            (snap, start, origins, Some(rec))
                        } else {
                            let resolved = registry.resolve_chat_transcript(sid);
                            if crate::bots::journal::is_bot_chat_journal_session_id(
                                &resolved.session_id,
                            ) && let Some((mut snap, start, origins, rec)) =
                                registry.bots_if_configured().and_then(|bots| {
                                    let rec = bots.journal().get_session(sid).ok().flatten()?;
                                    let (snap, start, origins) = bots
                                        .journal()
                                        .latest_items_page_for_session_with_origins(
                                            &rec, end_offset,
                                        )
                                        .ok()?;
                                    Some((snap, start, origins, rec))
                                })
                            {
                                registry.enrich_chat_snapshot(Some(sid), &mut snap);
                                (snap, start, origins, Some(rec))
                            } else {
                                let (mut snap, start, origins) =
                                    crate::agent_history::chat::latest_page_with_origins(
                                        resolved, end_offset,
                                    )?;
                                registry.enrich_chat_snapshot(Some(sid), &mut snap);
                                (snap, start, origins, None)
                            }
                        };
                    let is_bot_session = journal_rec.is_some()
                        || registry
                            .bots_if_configured()
                            .and_then(|mgr| mgr.bot_id_for_session_in(&registry, sid))
                            .is_some();
                    let next_offset = snapshot.next_offset;
                    let (mut value, item_starts) = chat_page_value_for_with_origins(
                        snapshot,
                        start,
                        is_bot_session,
                        Some(&origins),
                    )?;
                    if let Some(object) = value.as_object_mut() {
                        let already_has_earlier = object
                            .get("has_earlier")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        object.insert(
                            "has_earlier".into(),
                            (start > 0 || already_has_earlier).into(),
                        );
                    }
                    decorate_chat_page_with(
                        &registry,
                        sid,
                        &mut value,
                        item_starts,
                        end_offset.is_none(),
                        journal_rec.as_ref(),
                        PrecomputedBotDecor::Compute,
                    );
                    if end_offset.is_none() {
                        feed::note_chat_poll(session, next_offset);
                        if let Some(env) =
                            extract_pending_reasoning_envelope(&registry, &value, tr_ver_before)
                        {
                            feed::note_pending_reasoning(session, env);
                        }
                    }
                    return Ok(value);
                }
                let (snapshot, origins, journal_rec) = if let Some(end) = end_offset {
                    if let Some((bounded, origins, rec)) = registry
                        .chat_poll_bounded_journal_with_session_and_origins(sid, offset, Some(end))
                    {
                        (bounded, origins, Some(rec))
                    } else {
                        let (snapshot, _, rec) =
                            registry.chat_poll_with_journal_and_origins(sid, offset);
                        let (mut replayed, origins) =
                            crate::agent_history::chat::replay_page_with_origins(
                                snapshot, offset, end,
                            )?;
                        registry.enrich_chat_snapshot(Some(sid), &mut replayed);
                        (replayed, origins, rec)
                    }
                } else {
                    registry.chat_poll_with_journal_and_origins(sid, offset)
                };
                let is_bot_session = journal_rec.is_some()
                    || registry
                        .bots_if_configured()
                        .and_then(|mgr| mgr.bot_id_for_session_in(&registry, sid))
                        .is_some();
                let next_offset = snapshot.next_offset;
                let (mut value, item_starts) = chat_page_value_for_with_origins(
                    snapshot,
                    offset,
                    is_bot_session,
                    Some(&origins),
                )?;
                decorate_chat_page_with(
                    &registry,
                    sid,
                    &mut value,
                    item_starts,
                    end_offset.is_none(),
                    journal_rec.as_ref(),
                    PrecomputedBotDecor::Compute,
                );
                if end_offset.is_none() {
                    feed::note_chat_poll(session, next_offset);
                    if let Some(env) =
                        extract_pending_reasoning_envelope(&registry, &value, tr_ver_before)
                    {
                        feed::note_pending_reasoning(session, env);
                    }
                }
                Ok(value)
            }
            Action::ChatClear { session } => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let sid = SessionId(session);
                if let Some(bots) = registry.bots_if_configured()
                    && bots.is_journal_or_structured_session(sid)
                    && let Some(bot_id) = bots.bot_id_for_session_in(&registry, sid)
                {
                    bots.clear_owner_chat_in(&registry, &bot_id, sid, "/clear")
                        .map_err(|err| io::Error::other(err.message()))?;
                    self.clear_pending_model(sid);
                    composer_status::invalidate_all();
                    return Ok(json!({"cleared": true}));
                }
                let cleared_at_ms = registry.clear_chat_session(sid)?;
                self.clear_pending_model(sid);
                feed::unsubscribe_chat(session);
                composer_status::invalidate_all();
                let mut payload = serde_json::Map::new();
                payload.insert("cleared".into(), Value::Bool(true));
                if let Some(ms) = cleared_at_ms {
                    payload.insert("cleared_at_ms".into(), ms.into());
                }
                Ok(Value::Object(payload))
            }
            Action::AnswerQuestion { .. } => Err(review_in_term()),
            Action::Accounts => to_value(self.accounts(&UsageRequest::ListAccounts)?),
            Action::SwitchAccount {
                provider,
                account_id,
            } => {
                let provider = ProviderKind::parse(&provider).ok_or_else(invalid)?;
                to_value(self.accounts(&UsageRequest::SwitchAccount {
                    provider,
                    account_id,
                })?)
            }
            Action::Orchestration => self.orchestration(),
            Action::GateReply { id, decision } => {
                let dir = self.dir.as_deref().ok_or_else(invalid)?;
                let out = to_value(OrchestrationStore::mutate(dir, |store| {
                    if !store
                        .gates
                        .iter()
                        .any(|g| g.id == id && requests::gate_pending(store, g))
                    {
                        return Err(io::Error::other("This request is no longer pending."));
                    }
                    store.resolve_gate(&id, &decision, None, "mobile")
                })?)?;
                if let Some(reg) = self.registry.upgrade() {
                    reg.notify_orch();
                }
                *crate::session::lock(&self.snapshot_cache) = None;
                Ok(out)
            }
            Action::QuestionReply { id, body } => {
                if body.len() > 16 * 1024 {
                    return Err(invalid());
                }
                let dir = self.dir.as_deref().ok_or_else(invalid)?;
                let out = to_value(OrchestrationStore::mutate(dir, |store| {
                    if body.trim().is_empty() {
                        return Err(invalid());
                    }
                    if !store
                        .messages
                        .iter()
                        .any(|m| m.id == id && requests::question_pending(store, m))
                    {
                        return Err(io::Error::other("This request is no longer pending."));
                    }
                    store.reply_message(&id, "mobile", &body)
                })?)?;
                if let Some(reg) = self.registry.upgrade() {
                    reg.notify_orch();
                }
                *crate::session::lock(&self.snapshot_cache) = None;
                Ok(out)
            }
            Action::Handoff { session, agent } => {
                let agent = krill_proto::agent::canonical_id(&agent);
                if !["codex", "claude", "agy"].contains(&agent) {
                    return Err(invalid());
                }
                let cwd = self.cwd(session)?;
                let binary = krill_proto::daemon::sibling_exe("krill")?;
                let mut command = krill_proto::os::background_command(binary);
                command
                    .args([
                        "handoff",
                        "--from",
                        &session.to_string(),
                        "--to-agent",
                        agent,
                        "--lines",
                        "3",
                        "--json",
                    ])
                    .current_dir(cwd)
                    .stdin(Stdio::null());
                if let Some(dir) = &self.dir {
                    command.env("KRILL_STATE_DIR", dir);
                }
                let output = bounded_command(&mut command, Duration::from_secs(15), 128 * 1024)?;
                if output.is_empty() {
                    return Err(io::Error::other(
                        "agent handoff failed; check the desktop agent configuration",
                    ));
                }
                serde_json::from_slice(&output).map_err(io::Error::other)
            }
            Action::Git { session, path } => self.git(session, path.as_deref()),
            Action::MediaImageRead {
                path,
                session,
                offset,
            } => {
                let cwd = match session {
                    Some(sid) if media::is_relative_input(&path) => Some(self.cwd(u64::from(sid))?),
                    Some(sid) => self.cwd(u64::from(sid)).ok(),
                    None => None,
                };
                media::image_read(&path, cwd.as_deref(), offset.unwrap_or(0), |base| {
                    git_root(base).ok()
                })
            }
            Action::CommandCatalog { session } => {
                let context = self.composer_context(session)?;
                Ok(command_catalog::load(
                    &context.home,
                    &context.cwd,
                    &context.agent,
                    context.config.as_deref(),
                ))
            }
            Action::MentionFiles { session, query } => {
                mention_files::load(&self.cwd(session)?, &query)
            }
            Action::LivePromptReply {
                session,
                expected_prompt,
                yes,
                choice,
                multi_selected,
                custom_text,
            } => self.live_prompt_reply(
                session,
                &expected_prompt,
                yes,
                choice,
                multi_selected,
                custom_text,
            ),
            Action::ChatComposer { session } => self.chat_composer_status(session),
            Action::ComposerModels { session } => self.composer_models(session),
            Action::SetModel {
                session,
                model,
                effort,
            } => {
                composer_status::invalidate_all();
                self.set_composer_model(session, &model, effort.as_deref())
            }
            Action::SetEffort {
                session,
                effort,
                model,
            } => {
                composer_status::invalidate_all();
                self.set_composer_effort(session, &effort, model.as_deref())
            }
            Action::DropPut {
                upload,
                name,
                size,
                offset,
                data,
            } => {
                let (state, inbox) = self.drop_dirs()?;
                let _guard = crate::session::lock(&self.drop_lock);
                drops::put(
                    state,
                    inbox,
                    &drops::Chunk {
                        upload: &upload,
                        name: &name,
                        size,
                        offset,
                        data: &data,
                    },
                )
            }
            Action::DropList => {
                let (state, inbox) = self.drop_dirs()?;
                let _guard = crate::session::lock(&self.drop_lock);
                drops::list(state, inbox)
            }
            Action::DropGet { id, offset } => drops::get(self.drop_dirs()?.0, &id, offset),
            Action::DropRemove { id } => {
                let (state, _) = self.drop_dirs()?;
                let _guard = crate::session::lock(&self.drop_lock);
                drops::remove(state, &id)
            }
            Action::BotsList { limit, cursor } => {
                let (offset, limit) = parse_bot_page(limit, cursor.as_deref())?;
                if self.bots_inactive()? {
                    return bound_bot_list_payload(&[], "bots", 0, limit, 0, None, &[]);
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListBots)? {
                    krill_proto::bots::BotRpcResponse::Bots(bots) => {
                        let total = bots.len();
                        let values = bots
                            .into_iter()
                            .map(serde_json::to_value)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| invalid())?;
                        bound_bot_list_payload(&values, "bots", offset, limit, total, None, &[])
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsTemplates {} => {
                let templates: Vec<Value> = krill_proto::bots::BUILTIN_BOT_TEMPLATES
                    .iter()
                    .map(|tpl| {
                        json!({
                            "id": tpl.id,
                            "category": tpl.category,
                            "name": tpl.name,
                            "description": tpl.description,
                            "mascot": tpl.mascot,
                            "needs_setup": tpl.needs_setup,
                        })
                    })
                    .collect();
                Ok(json!({"templates": templates}))
            }
            Action::BotsModels { agent_id } => {
                let agent_id = validate_bot_token(&agent_id, 64)?;
                let canon = krill_proto::agent::canonical_id(&agent_id).to_owned();
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListAgentModels {
                    agent_id: canon,
                })? {
                    krill_proto::bots::BotRpcResponse::AgentModels(found) => Ok(to_value(found)?),
                    _ => Err(invalid()),
                }
            }
            Action::BotsUpcoming { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBotUpcoming { bot_id })? {
                    krill_proto::bots::BotRpcResponse::Upcoming(up) => Ok(to_value(up)?),
                    _ => Err(invalid()),
                }
            }
            Action::BotsSessionsList { bot_id } => {
                let bot_id = parse_opt_bot_id(bot_id.as_deref())?;
                if self.bots_inactive()? {
                    return Ok(json!({"sessions": []}));
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListBotSessions { bot_id })? {
                    krill_proto::bots::BotRpcResponse::BotSessions(sessions) => {
                        Ok(json!({"sessions": to_value(sessions)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSessionStop { bot_id, session_id } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::StopBotSession {
                    bot_id,
                    session_id: SessionId(session_id),
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"stopped": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsScheduleRun {
                bot_id,
                schedule_id,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let schedule_id = validate_bot_token(&schedule_id, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RunScheduleNow {
                    bot_id,
                    schedule_id,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"started": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsScheduleToggle {
                bot_id,
                schedule_id,
                enabled,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let schedule_id = validate_bot_token(&schedule_id, 128)?;
                let mut bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                let mut found = false;
                for sched in &mut bot.schedules {
                    if sched.id == schedule_id {
                        sched.enabled = enabled;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Err(io::Error::other(format!(
                        "schedule not found: {schedule_id}"
                    )));
                }
                let params = krill_proto::bots::UpdateBotParams {
                    bot_id,
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: Some(bot.schedules),
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        Ok(json!({"bot": to_value(*updated)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            act @ (Action::BotsSchedulesAdd { .. }
            | Action::BotsSchedulesUpdate { .. }
            | Action::BotsSchedulesDelete { .. }
            | Action::BotsEventsList { .. }
            | Action::BotsEventsSet { .. }
            | Action::BotsFoldersList {}
            | Action::BotsFoldersCreate { .. }
            | Action::BotsFoldersUpdate { .. }
            | Action::BotsFoldersDelete { .. }
            | Action::BotsFoldersReorder { .. }) => self.handle_wave2b_sched_events_folders(act),
            Action::BotsUpdate {
                bot_id,
                name,
                description,
                avatar,
                clear_avatar,
                agent_id,
                model,
                clear_model,
                effort,
                clear_effort,
                permission_mode,
                workspace,
                clear_workspace,
                paused,
                can_orchestrate_bots,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let name = name
                    .map(|n| {
                        krill_proto::bots::validate_bot_name(&n).map_err(|err| {
                            io::Error::new(io::ErrorKind::InvalidInput, err.to_string())
                        })
                    })
                    .transpose()?;
                let description = validate_opt_bot_text(
                    description.as_deref(),
                    krill_proto::bots::BOT_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                let avatar = if clear_avatar {
                    krill_proto::bots::FieldPatch::Clear
                } else {
                    match validate_opt_bot_token(avatar.as_deref(), 64)? {
                        Some(a) => krill_proto::bots::FieldPatch::Set(a),
                        None => krill_proto::bots::FieldPatch::Unchanged,
                    }
                };
                let agent_id = validate_opt_bot_token(agent_id.as_deref(), 64)?
                    .map(|a| krill_proto::agent::canonical_id(&a).to_owned());
                let model = if clear_model {
                    krill_proto::bots::FieldPatch::Clear
                } else {
                    match validate_opt_bot_token(model.as_deref(), 128)? {
                        Some(m) => krill_proto::bots::FieldPatch::Set(m),
                        None => krill_proto::bots::FieldPatch::Unchanged,
                    }
                };
                let effort = if clear_effort {
                    krill_proto::bots::FieldPatch::Clear
                } else {
                    match validate_opt_bot_token(effort.as_deref(), 64)? {
                        Some(e) => krill_proto::bots::FieldPatch::Set(e),
                        None => krill_proto::bots::FieldPatch::Unchanged,
                    }
                };
                let workspace = if clear_workspace {
                    krill_proto::bots::FieldPatch::Clear
                } else {
                    match validate_opt_bot_token(workspace.as_deref(), 4096)? {
                        Some(w) => krill_proto::bots::FieldPatch::Set(w),
                        None => krill_proto::bots::FieldPatch::Unchanged,
                    }
                };
                let params = krill_proto::bots::UpdateBotParams {
                    bot_id,
                    name,
                    description,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar,
                    agent_id,
                    model,
                    effort,
                    permission_mode,
                    workspace,
                    paused,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => {
                        Ok(json!({"bot": to_value(*bot)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsCreate {
                name,
                agent_id,
                description,
                emoji,
                avatar,
                slug,
                avatar_color,
                model,
                effort,
                permission_mode,
                workspace,
                template_id,
                initial_soul,
                skills,
                can_orchestrate_bots,
            } => {
                let name = krill_proto::bots::validate_bot_name(&name)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err.to_string()))?;
                let agent_id =
                    krill_proto::agent::canonical_id(&validate_bot_token(&agent_id, 64)?)
                        .to_owned();
                let description = validate_bot_text(
                    &description,
                    krill_proto::bots::BOT_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                let slug = match validate_opt_bot_token(
                    slug.as_deref(),
                    krill_proto::bots::BOT_SLUG_MAX_BYTES,
                )? {
                    Some(s) => Some(krill_proto::bots::BotSlug::new(&s).map_err(|err| {
                        io::Error::new(io::ErrorKind::InvalidInput, err.to_string())
                    })?),
                    None => None,
                };
                let avatar_color = validate_opt_bot_token(avatar_color.as_deref(), 32)?;
                let emoji = validate_opt_bot_token(emoji.as_deref(), 32)?;
                let avatar = validate_opt_bot_token(avatar.as_deref(), 64)?;
                let model = validate_opt_bot_token(model.as_deref(), 128)?;
                let effort = validate_opt_bot_token(effort.as_deref(), 64)?;
                let workspace = validate_opt_bot_token(workspace.as_deref(), 4096)?;
                let template_id = validate_opt_bot_token(template_id.as_deref(), 128)?;
                let initial_soul = validate_opt_bot_text(
                    initial_soul.as_deref(),
                    BOT_TEXT_DOC_MAX_BYTES,
                    true,
                    true,
                )?;
                if skills.len() > 64 {
                    return Err(invalid());
                }
                let mut clean_skills = Vec::with_capacity(skills.len());
                for skill in &skills {
                    clean_skills.push(validate_bot_token(skill, 128)?);
                }
                let params = krill_proto::bots::CreateBotV2Params {
                    base: krill_proto::bots::CreateBotParams {
                        name,
                        agent_id,
                        description,
                        emoji,
                        avatar,
                        model,
                        effort,
                        permission_mode,
                        workspace,
                        template_id,
                        initial_soul,
                        can_orchestrate_bots,
                    },
                    slug,
                    avatar_color,
                    skills: clean_skills,
                    events: Vec::new(),
                    can_orchestrate_bots,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::CreateBotV2(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => {
                        Ok(json!({"bot": to_value(*bot)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsDelegationsList {
                bot_id,
                active_only,
                limit,
            } => {
                if self.bots_inactive()? {
                    return Ok(json!({"delegations": []}));
                }
                let bot_id = bot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|id| krill_proto::bots::BotId::new(id).map_err(|_| invalid()))
                    .transpose()?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListBotDelegations {
                    bot_id,
                    active_only,
                    limit,
                })? {
                    krill_proto::bots::BotRpcResponse::BotDelegations(delegations) => {
                        Ok(json!({"delegations": to_value(delegations)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsDelegationGet { delegation_id } => {
                self.ensure_bots_active()?;
                let delegation_id = validate_bot_token(&delegation_id, 128)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::GetBotDelegation { delegation_id })?
                {
                    krill_proto::bots::BotRpcResponse::BotDelegation(delegation) => {
                        Ok(json!({"delegation": to_value(*delegation)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsDelete {
                bot_id,
                delete_home,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::DeleteBot {
                    bot_id,
                    delete_home,
                })? {
                    krill_proto::bots::BotRpcResponse::Deleted { .. }
                    | krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"deleted": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatOpen {
                bot_id,
                cwd,
                prompt,
                session_id,
                force_new,
                new_chat,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let cwd = validate_opt_bot_token(cwd.as_deref(), 4096)?;
                let prompt = validate_opt_bot_text(
                    prompt.as_deref(),
                    krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES,
                    true,
                    false,
                )?;
                let prompt_is_non_empty = prompt
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty());
                let open_side_chat = new_chat == Some(true);
                let mut fallback_force_new = force_new;
                let mut clear_fallback_cwd = false;
                if !open_side_chat && let Some(target_sid) = session_id {
                    let registry = self.registry.upgrade().ok_or_else(invalid)?;
                    let mgr = registry.bots().map_err(io::Error::other)?;
                    match mgr.open_specific_bot_session_in(
                        &registry,
                        &bot_id,
                        SessionId(target_sid),
                        prompt.as_deref(),
                    ) {
                        Ok((opened_sid, pid)) => {
                            return Ok(json!({
                                "bot_id": bot_id.as_str(),
                                "session_id": opened_sid.0,
                                "pid": pid,
                            }));
                        }
                        Err(crate::bots::runtime::BotStartError::Refused(refusal)) => {
                            return Err(io::Error::other(BotRefusedIoError(refusal)));
                        }
                        Err(crate::bots::runtime::BotStartError::Other(msg))
                            if msg.contains("not resumable")
                                || msg.contains("is not bound to bot") =>
                        {
                            // M-03: Non-resumable or unbound secondary sessions with a non-empty
                            // prompt start a fresh isolated session so live Home PTYs never receive
                            // stray text, whereas empty-prompt opens rejoin or recreate Home.
                            let session_kind = mgr.runtime().session_kind(SessionId(target_sid));
                            if force_new
                                || (session_kind != Some(krill_proto::bots::BotSessionKind::Home)
                                    && prompt_is_non_empty)
                            {
                                fallback_force_new = true;
                            } else {
                                fallback_force_new = false;
                                clear_fallback_cwd = true;
                            }
                        }
                        Err(crate::bots::runtime::BotStartError::Other(msg)) => {
                            return Err(io::Error::other(msg));
                        }
                    }
                }
                let effective_cwd = if clear_fallback_cwd {
                    None
                } else if fallback_force_new && cwd.is_none() {
                    let registry = self.registry.upgrade().ok_or_else(invalid)?;
                    let mgr = registry.bots().map_err(io::Error::other)?;
                    resolve_chat_open_cwd(mgr.store(), &bot_id, None, true)?
                } else {
                    cwd
                };
                let reuse_home = !open_side_chat && !fallback_force_new && effective_cwd.is_none();
                let mut caps = vec![krill_proto::bots::BOTS_STRUCTURED_CAPABILITY.into()];
                if reuse_home {
                    caps.push(krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY.into());
                }
                let request = krill_proto::bots::BotRpcRequest::WithCapabilities {
                    capabilities: caps,
                    request: Box::new(krill_proto::bots::BotRpcRequest::StartBotSession {
                        bot_id,
                        cwd: effective_cwd,
                        prompt,
                    }),
                };
                match self.bot_rpc(request)? {
                    krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    } => Ok(json!({
                        "bot_id": bot_id.as_str(),
                        "session_id": session_id.0,
                        "pid": pid,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatRestart { bot_id, session_id } => {
                self.ensure_bots_active()?;
                if session_id == Some(0) {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RestartBotSession {
                    bot_id,
                    session_id: session_id.map(SessionId),
                })? {
                    krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    } => Ok(json!({
                        "bot_id": bot_id.as_str(),
                        "session_id": session_id.0,
                        "pid": pid,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatRename {
                bot_id,
                session_id,
                title,
            } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let title = validate_bot_text(
                    title.trim(),
                    krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES,
                    false,
                    false,
                )?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RenameBotChat {
                    bot_id,
                    session_id: SessionId(session_id),
                    title,
                })? {
                    krill_proto::bots::BotRpcResponse::Text(new_title) => {
                        Ok(json!({"ok": true, "title": new_title}))
                    }
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"ok": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatRegenerateTitle { bot_id, session_id } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RegenerateBotChatTitle {
                    bot_id,
                    session_id: SessionId(session_id),
                })? {
                    krill_proto::bots::BotRpcResponse::Text(new_title) => {
                        Ok(json!({"ok": true, "title": new_title}))
                    }
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"ok": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatSwitchAgent {
                bot_id,
                session_id,
                target_agent_id,
                model,
                effort,
                permission_mode,
            } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let target_agent_id = validate_bot_token(&target_agent_id, 64)?;
                let model = validate_opt_bot_token(model.as_deref(), 160)?;
                let effort = validate_opt_bot_token(effort.as_deref(), 32)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::SwitchBotSessionAgent {
                    bot_id,
                    session_id: SessionId(session_id),
                    target_agent_id,
                    model,
                    effort,
                    permission_mode,
                })? {
                    krill_proto::bots::BotRpcResponse::BotChatState(snap) => {
                        self.clear_pending_model(SessionId(session_id));
                        composer_status::invalidate_all();
                        let staged = snap.staged_switch.is_some();
                        let mut val = to_value(*snap)?;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("ok".into(), Value::Bool(true));
                            obj.insert("staged".into(), Value::Bool(staged));
                        }
                        Ok(val)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatClear { bot_id, session_id } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ClearBotChat {
                    bot_id,
                    session_id: SessionId(session_id),
                })? {
                    krill_proto::bots::BotRpcResponse::BotChatState(snap) => {
                        self.clear_pending_model(SessionId(session_id));
                        composer_status::invalidate_all();
                        let mut val = to_value(*snap)?;
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("ok".into(), Value::Bool(true));
                            obj.insert("cleared".into(), Value::Bool(true));
                        }
                        Ok(val)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatTakeoverTerminal {
                bot_id,
                session_id,
                force,
            } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::TakeoverBotTerminal {
                    bot_id,
                    session_id: SessionId(session_id),
                    force,
                })? {
                    krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    } => {
                        composer_status::invalidate_all();
                        Ok(json!({
                            "ok": true,
                            "bot_id": bot_id.as_str(),
                            "session_id": session_id.0,
                            "pid": pid,
                            "lifecycle": "pty_takeover",
                            "engine_mode": "pty",
                        }))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatState { bot_id, session_id } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBotChatState {
                    bot_id,
                    session_id: SessionId(session_id),
                })? {
                    krill_proto::bots::BotRpcResponse::BotChatState(snap) => to_value(*snap),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatRespondPrompt {
                bot_id,
                session_id,
                request_id,
                approved,
                answer_text,
                selected_options,
            } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let request_id = validate_bot_token(&request_id, 256)?;
                let answer_text =
                    validate_opt_bot_text(answer_text.as_deref(), 64 * 1024, true, false)?;
                if selected_options.len() > 64 {
                    return Err(invalid());
                }
                let mut clean_options = Vec::with_capacity(selected_options.len());
                for opt in selected_options {
                    clean_options.push(validate_bot_text(&opt, 1024, false, false)?);
                }
                match self.bot_rpc(
                    krill_proto::bots::BotRpcRequest::RespondBotStructuredPrompt {
                        bot_id,
                        session_id: SessionId(session_id),
                        request_id,
                        approved,
                        answer_text,
                        selected_options: clean_options,
                    },
                )? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"ok": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatInterrupt { bot_id, session_id } => {
                self.ensure_bots_active()?;
                if session_id == 0 {
                    return Err(invalid());
                }
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::InterruptBotTurn {
                    bot_id,
                    session_id: SessionId(session_id),
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => {
                        let state_str = self.registry.upgrade().map_or("Done", |reg| {
                            agent_state_label(reg.session_agent_state(SessionId(session_id)))
                        });
                        Ok(json!({
                            "ok": true,
                            "interrupted": true,
                            "session_state": state_str,
                        }))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsChatParallelTurns { .. } => {
                self.ensure_bots_active()?;
                Ok(json!({"turns": []}))
            }
            Action::BotsChatParallelCancel { .. }
            | Action::BotsChatParallelFollowUp { .. }
            | Action::BotsWorkerConfigUpdate { .. } => {
                self.ensure_bots_active()?;
                Err(io::Error::other(
                    "parallel turns removed; use standard chat steer/queue or side chats",
                ))
            }
            Action::BotsItems {
                bot_id,
                status,
                include_closed,
                include_snoozed,
                limit,
                cursor,
                capabilities,
            } => {
                if capabilities.len() > 32 {
                    return Err(invalid());
                }
                let supports_waiting =
                    krill_proto::bots::client_supports_item_waiting(&capabilities);
                let bot_id = parse_opt_bot_id(bot_id.as_deref())?;
                let status_filter = match status.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    Some(raw) => Some(
                        crate::bots::items::BotItemsStatusFilter::parse(raw).ok_or_else(invalid)?,
                    ),
                    None => None,
                };
                let bounded_limit = match limit {
                    Some(0) => return Err(invalid()),
                    Some(n) => usize::try_from(n)
                        .unwrap_or(BOT_PAGE_MAX_LIMIT)
                        .min(BOT_PAGE_MAX_LIMIT),
                    None => BOT_PAGE_DEFAULT_LIMIT,
                };
                let validated_cursor = validate_opt_bot_token(cursor.as_deref(), 128)?;
                if self.bots_inactive()? {
                    return bound_bot_list_payload(
                        &[],
                        "items",
                        0,
                        bounded_limit,
                        0,
                        None,
                        &[("unseen_count", json!(0))],
                    );
                }
                let req_limit = u32::try_from(bounded_limit).unwrap_or(100);
                let mut page = if let Some(filter) = status_filter {
                    let registry = self.registry.upgrade().ok_or_else(invalid)?;
                    let mgr = registry.bots().map_err(io::Error::other)?;
                    mgr.items().list_items_page_filtered(
                        bot_id.as_ref(),
                        Some(filter),
                        include_closed,
                        include_snoozed,
                        Some(req_limit),
                        validated_cursor.as_deref(),
                        unix_ms(),
                    )?
                } else {
                    match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListItemsPage {
                        bot_id,
                        include_closed,
                        include_snoozed,
                        limit: Some(req_limit),
                        cursor: validated_cursor.clone(),
                    })? {
                        krill_proto::bots::BotRpcResponse::ItemsPage(page) => page,
                        _ => return Err(invalid()),
                    }
                };
                if !supports_waiting {
                    krill_proto::bots::downgrade_items_for_legacy_client(&mut page.items);
                }
                let total = page.total_count;
                let unseen = page.unseen_count;
                let next = page.next_cursor;
                let values = page
                    .items
                    .into_iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| invalid())?;
                let page_len = values.len().max(1);
                bound_bot_list_payload(
                    &values,
                    "items",
                    0,
                    page_len,
                    total,
                    next,
                    &[("unseen_count", json!(unseen))],
                )
            }
            Action::BotsItemCreate {
                bot_id,
                title,
                description,
                done_means,
                status,
                links,
                waiting_reason,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let title = validate_bot_text(
                    title.trim(),
                    krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES,
                    false,
                    false,
                )?;
                let description = validate_opt_bot_text(
                    description.as_deref(),
                    krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                let done_means = validate_opt_bot_text(
                    done_means.as_deref(),
                    krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                if waiting_reason.as_ref().is_some_and(|s| s.len() > 1024) {
                    return Err(invalid());
                }
                if links.len() > 32 {
                    return Err(invalid());
                }
                for link in &links {
                    validate_bot_item_link(link)?;
                }
                let params = krill_proto::bots::CreateBotItemParams {
                    bot_id,
                    title,
                    description,
                    done_means,
                    status,
                    links,
                    waiting_reason,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::CreateItem(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Item(item) => {
                        Ok(json!({"item": to_value(*item)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemUpdate {
                item_id,
                title,
                description,
                done_means,
                status,
                comment,
                decisions,
                close_note,
                snoozed_until_ms,
                waiting_reason,
            } => {
                self.ensure_bots_active()?;
                let trimmed_id = validate_bot_token(&item_id, 128)?;
                let title = match title.as_deref() {
                    Some(raw) => Some(validate_bot_text(
                        raw.trim(),
                        krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES,
                        false,
                        false,
                    )?),
                    None => None,
                };
                let description = validate_opt_bot_text(
                    description.as_deref(),
                    krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                let done_means = validate_opt_bot_text(
                    done_means.as_deref(),
                    krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                let comment = validate_opt_bot_text(
                    comment.as_deref(),
                    krill_proto::bots::BOT_ITEM_COMMENT_MAX_BYTES,
                    true,
                    false,
                )?;
                let close_note = validate_opt_bot_text(
                    close_note.as_deref(),
                    krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                if waiting_reason.as_ref().is_some_and(|s| s.len() > 1024) {
                    return Err(invalid());
                }
                validate_bot_decisions(&decisions)?;
                let params = krill_proto::bots::UpdateBotItemParams {
                    item_id: trimmed_id,
                    title,
                    description,
                    done_means,
                    status,
                    comment,
                    decisions,
                    close_note,
                    snoozed_until_ms,
                    waiting_reason,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateItem(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Item(item) => {
                        Ok(json!({"item": to_value(*item)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemAnswer {
                item_id,
                answer_text,
                option_index,
                decision_id,
                request_id,
                skip_remaining,
            } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                let answer_text = validate_opt_bot_text(
                    answer_text.as_deref(),
                    krill_proto::bots::BOT_ITEM_COMMENT_MAX_BYTES,
                    true,
                    false,
                )?;
                if answer_text.is_none() && option_index.is_none() {
                    return Err(invalid());
                }
                let decision_id = validate_opt_bot_token(decision_id.as_deref(), 128)?;
                let request_id = validate_opt_bot_token(request_id.as_deref(), 128)?;
                let req = if skip_remaining {
                    krill_proto::bots::BotRpcRequest::AnswerBotItemWithOptions {
                        item_id,
                        answer_text,
                        option_index,
                        decision_id,
                        request_id,
                        skip_remaining: true,
                    }
                } else {
                    krill_proto::bots::BotRpcRequest::AnswerBotItem {
                        item_id,
                        answer_text,
                        option_index,
                        decision_id,
                        request_id,
                    }
                };
                match self.bot_rpc(req)? {
                    krill_proto::bots::BotRpcResponse::Item(item) => {
                        Ok(json!({"item": to_value(*item)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemsMarkOpened {
                bot_id,
                up_to_event_id,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let up_to_event_id = validate_opt_bot_token(up_to_event_id.as_deref(), 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::MarkBotItemsOpened {
                    bot_id,
                    up_to_event_id,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"ok": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsOffersList {
                bot_id,
                include_resolved,
            } => {
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                if self.bots_inactive()? {
                    return Ok(json!({"offers": []}));
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListBotOffers { bot_id })? {
                    krill_proto::bots::BotRpcResponse::BotOffers(mut offers) => {
                        if !include_resolved {
                            offers.retain(|o| o.created.is_none() && !o.dismissed);
                        }
                        Ok(json!({"offers": to_value(offers)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsOffersResolve { offer_id, created } => {
                self.ensure_bots_active()?;
                let offer_id = validate_bot_token(&offer_id, 128)?;
                let created = parse_opt_bot_id(created.as_deref())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ResolveBotOffer {
                    offer_id,
                    created,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"resolved": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemLink { item_id, link } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                validate_bot_item_link(&link)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::AddItemLink { item_id, link })?
                {
                    krill_proto::bots::BotRpcResponse::Item(item) => {
                        Ok(json!({"item": to_value(*item)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemWorkroom { item_id } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::GetBotItemWorkroom { item_id })?
                {
                    krill_proto::bots::BotRpcResponse::BotItemWorkroom(w) => Ok(json!({
                        "item": to_value(w.item)?,
                        "workroom": to_value(w.workroom)?,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemWorkroomDiff { item_id, path } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                self.bot_item_workroom_diff(&item_id, &path)
            }
            Action::BotsItemFollowUp {
                item_id,
                text,
                request_id,
            } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                let text = validate_bot_text(
                    &text,
                    krill_proto::bots::BOT_ITEM_COMMENT_MAX_BYTES,
                    true,
                    false,
                )?;
                let request_id = validate_opt_bot_token(request_id.as_deref(), 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::FollowUpBotItem {
                    item_id,
                    text,
                    request_id,
                })? {
                    krill_proto::bots::BotRpcResponse::BotItemFollowUp(res) => Ok(json!({
                        "item": to_value(res.item)?,
                        "delivery": res.delivery.as_str(),
                        "routed_to": res.routed_to,
                        "dispatch_id": res.dispatch_id,
                        "reason": res.reason,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemStopWorker {
                item_id,
                request_id,
            } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                let request_id = validate_opt_bot_token(request_id.as_deref(), 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::StopBotItemWorker {
                    item_id,
                    request_id,
                })? {
                    krill_proto::bots::BotRpcResponse::BotItemWorkerStopped(res) => Ok(json!({
                        "item": to_value(res.item)?,
                        "stopped": res.stopped,
                        "dispatch_id": res.dispatch_id,
                        "reason": res.reason,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsItemReroute {
                item_id,
                mode,
                target_item_id,
                request_id,
            } => {
                self.ensure_bots_active()?;
                let item_id = validate_bot_token(&item_id, 128)?;
                let target_item_id = validate_opt_bot_token(target_item_id.as_deref(), 128)?;
                let request_id = validate_opt_bot_token(request_id.as_deref(), 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RerouteBotItem {
                    item_id,
                    mode,
                    target_item_id,
                    request_id,
                })? {
                    krill_proto::bots::BotRpcResponse::BotItemRerouted(res) => Ok(json!({
                        "item": to_value(res.item)?,
                        "rerouted": res.rerouted,
                        "target_item_id": res.target_item_id,
                        "reason": res.reason,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsAccessList {
                bot_id,
                limit,
                cursor,
            } => {
                let bot_id = parse_opt_bot_id(bot_id.as_deref())?;
                let (offset, limit) = parse_bot_page(limit, cursor.as_deref())?;
                if self.bots_inactive()? {
                    return bound_bot_list_payload(&[], "requests", 0, limit, 0, None, &[]);
                }
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::ListAccessRequests { bot_id })?
                {
                    krill_proto::bots::BotRpcResponse::AccessRequests(requests) => {
                        let total = requests.len();
                        let values = requests
                            .into_iter()
                            .map(serde_json::to_value)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| invalid())?;
                        bound_bot_list_payload(&values, "requests", offset, limit, total, None, &[])
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsAccessDecide { token, approve } => {
                self.ensure_bots_active()?;
                let trimmed = validate_bot_token(&token, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::DecideAccessRequest {
                    token: trimmed,
                    approve,
                })? {
                    krill_proto::bots::BotRpcResponse::AccessRequestDecided(request) => {
                        Ok(json!({"request": to_value(request)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsAccessRedeem { code } => {
                self.ensure_bots_active()?;
                let code = validate_bot_token(&code, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RedeemPairingCode { code })? {
                    krill_proto::bots::BotRpcResponse::AccessRequestDecided(request) => {
                        Ok(json!({"request": to_value(request)?}))
                    }
                    krill_proto::bots::BotRpcResponse::Bot(bot) => {
                        Ok(json!({"bot": to_value(*bot)?}))
                    }
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"redeemed": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsReply {
                bot_id,
                link_id,
                text,
                reaction,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let link_id = validate_opt_bot_token(link_id.as_deref(), 256)?;
                let reaction = validate_opt_bot_token(reaction.as_deref(), 64)?;
                let text = validate_bot_text(&text, 32 * 1024, true, true)?;
                if text.trim().is_empty() && reaction.is_none() {
                    return Err(invalid());
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::PostBotReply {
                    bot_id,
                    link_id,
                    text,
                    files: Vec::new(),
                    reaction,
                })? {
                    krill_proto::bots::BotRpcResponse::ReplyPosted { external_ref } => {
                        let delivered = external_ref
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|s| !s.is_empty());
                        if !delivered {
                            return Err(io::Error::new(
                                io::ErrorKind::NotFound,
                                "no external conversation link available for reply",
                            ));
                        }
                        Ok(json!({"posted": true, "external_ref": external_ref}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsConnectorsStatus { bot_id } => {
                let bot_id = parse_opt_bot_id(bot_id.as_deref())?;
                if self.bots_inactive()? {
                    return Ok(json!({"statuses": []}));
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ConnectorStatus { bot_id })? {
                    krill_proto::bots::BotRpcResponse::ConnectorStatuses(statuses) => {
                        Ok(json!({"statuses": to_value(statuses)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsConnectorsTest { bot_id, source } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let source = parse_external_source(&source)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::TestConnector { bot_id, source })?
                {
                    krill_proto::bots::BotRpcResponse::ConnectorTest(result) => {
                        Ok(to_value(result)?)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsConnectorsReload { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = parse_opt_bot_id(bot_id.as_deref())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ReloadConnectors { bot_id })? {
                    krill_proto::bots::BotRpcResponse::ConnectorStatuses(statuses) => {
                        Ok(json!({"ok": true, "statuses": to_value(statuses)?}))
                    }
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"ok": true})),
                    _ => Err(invalid()),
                }
            }
            act @ (Action::BotsConnectorsConfigure { .. }
            | Action::BotsSecretsSet { .. }
            | Action::BotsSecretsDelete { .. }
            | Action::BotsToolsList { .. }
            | Action::BotsToolsSet { .. }
            | Action::BotsComposioDisconnect { .. }) => self.handle_wave2b_connectors_tools(act),
            Action::ChatSubscribe { session, offset } => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let snapshot = registry.resolve_chat_transcript(SessionId(session));
                let watch_path = (!snapshot.transcript_path.is_empty())
                    .then(|| PathBuf::from(&snapshot.transcript_path));
                let push = feed::subscribe_chat(session, offset, watch_path).unwrap_or(false);
                Ok(json!({
                    "subscribed": true,
                    "session": session,
                    "offset": offset,
                    "push": push,
                }))
            }
            Action::ChatUnsubscribe { session } => {
                feed::unsubscribe_chat(session);
                Ok(json!({"unsubscribed": true}))
            }
            Action::BotsGroupsList { limit, cursor } => {
                let (offset, limit) = parse_bot_page(limit, cursor.as_deref())?;
                if self.bots_inactive()? {
                    return bound_bot_list_payload(&[], "groups", 0, limit, 0, None, &[]);
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListGroups)? {
                    krill_proto::bots::BotRpcResponse::Groups(groups) => {
                        let total = groups.len();
                        let values = groups
                            .into_iter()
                            .map(serde_json::to_value)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| invalid())?;
                        bound_bot_list_payload(&values, "groups", offset, limit, total, None, &[])
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsCreate {
                name,
                bot_ids,
                description,
            } => {
                self.ensure_bots_active()?;
                let name = validate_bot_text(
                    name.trim(),
                    krill_proto::bots::BOT_NAME_MAX_BYTES,
                    false,
                    false,
                )?;
                let description = validate_bot_text(
                    &description,
                    krill_proto::bots::BOT_DESCRIPTION_MAX_BYTES,
                    true,
                    true,
                )?;
                if bot_ids.is_empty() || bot_ids.len() > 32 {
                    return Err(invalid());
                }
                let mut ids = Vec::with_capacity(bot_ids.len());
                for id in &bot_ids {
                    ids.push(krill_proto::bots::BotId::new(id).map_err(|_| invalid())?);
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::CreateGroup {
                    name,
                    bot_ids: ids,
                    description,
                })? {
                    krill_proto::bots::BotRpcResponse::Group(group) => {
                        Ok(json!({"group": to_value(group)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsUpdate {
                group_id,
                name,
                description,
                bot_ids,
            } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                let name = match name {
                    Some(raw) => Some(validate_bot_text(
                        raw.trim(),
                        krill_proto::bots::BOT_NAME_MAX_BYTES,
                        false,
                        false,
                    )?),
                    None => None,
                };
                let description = match description {
                    Some(raw) => Some(validate_bot_text(
                        &raw,
                        krill_proto::bots::BOT_DESCRIPTION_MAX_BYTES,
                        true,
                        true,
                    )?),
                    None => None,
                };
                let bot_ids = match bot_ids {
                    Some(raw_ids) => {
                        if raw_ids.is_empty() || raw_ids.len() > 32 {
                            return Err(invalid());
                        }
                        let mut ids = Vec::with_capacity(raw_ids.len());
                        for id in &raw_ids {
                            ids.push(krill_proto::bots::BotId::new(id).map_err(|_| invalid())?);
                        }
                        Some(ids)
                    }
                    None => None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateGroup {
                    group_id,
                    name,
                    description,
                    bot_ids,
                })? {
                    krill_proto::bots::BotRpcResponse::Group(group) => {
                        Ok(json!({"group": to_value(group)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsDelete { group_id } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::DeleteGroup { group_id })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"deleted": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsRead {
                group_id,
                thread_id,
                before_message_id,
                limit,
            } => {
                let group_id = validate_bot_token(&group_id, 128)?;
                let thread_id = validate_opt_bot_token(thread_id.as_deref(), 128)?;
                let before_message_id = validate_opt_bot_token(before_message_id.as_deref(), 128)?;
                let limit = match limit {
                    Some(0) => return Err(invalid()),
                    Some(n) => Some(n.min(200)),
                    None => None,
                };
                self.ensure_bots_active()?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ReadGroupRoom {
                    group_id,
                    thread_id,
                    before_message_id,
                    limit,
                })? {
                    krill_proto::bots::BotRpcResponse::GroupRoom(room) => {
                        self.format_group_room(room, false)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsSend {
                group_id,
                thread_id,
                sender,
                text,
                reply_mode,
                reply_audience,
            } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                let thread_id = validate_opt_bot_token(thread_id.as_deref(), 128)?;
                let sender = validate_opt_bot_token(sender.as_deref(), 64)?
                    .unwrap_or_else(|| "owner".to_owned());
                let text = validate_bot_text(&text, BOT_GROUP_MESSAGE_MAX_BYTES, true, false)?;
                let rpc_req = match reply_audience {
                    Some(audience) => {
                        krill_proto::bots::BotRpcRequest::SendGroupMessageWithAudience {
                            group_id,
                            thread_id,
                            sender,
                            text,
                            audience,
                        }
                    }
                    None => krill_proto::bots::BotRpcRequest::SendGroupMessage {
                        group_id,
                        thread_id,
                        sender,
                        text,
                        reply_mode,
                    },
                };
                match self.bot_rpc(rpc_req)? {
                    krill_proto::bots::BotRpcResponse::GroupMessagePosted {
                        message,
                        dispatched_bots,
                    } => Ok(json!({
                        "message": to_value(message)?,
                        "dispatched_bots": to_value(dispatched_bots)?,
                    })),
                    krill_proto::bots::BotRpcResponse::GroupRoom(room) => {
                        self.format_group_room(room, true)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsSetAudience {
                group_id,
                reply_audience,
            } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::SetGroupReplyAudience {
                    group_id,
                    audience: reply_audience,
                })? {
                    krill_proto::bots::BotRpcResponse::GroupReplyAudienceUpdated {
                        group_id,
                        audience,
                    } => Ok(json!({
                        "group_id": group_id,
                        "reply_audience": to_value(audience)?,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsNewThread { group_id, title } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                let title = validate_opt_bot_text(
                    title.as_deref().map(str::trim),
                    krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES,
                    false,
                    false,
                )?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::NewGroupThread {
                    group_id: group_id.clone(),
                    title,
                })? {
                    krill_proto::bots::BotRpcResponse::GroupView(view) => {
                        let active_tid = view.threads.first().map(|t| t.thread_id.clone());
                        if let Ok(krill_proto::bots::BotRpcResponse::GroupRoom(room)) = self
                            .bot_rpc(krill_proto::bots::BotRpcRequest::ReadGroupRoom {
                                group_id,
                                thread_id: active_tid,
                                before_message_id: None,
                                limit: None,
                            })
                        {
                            self.format_group_room(room, false)
                        } else {
                            bound_group_view_payload(json!({"group": to_value(view)?}))
                        }
                    }
                    krill_proto::bots::BotRpcResponse::Ok => {
                        if let Ok(krill_proto::bots::BotRpcResponse::GroupRoom(room)) = self
                            .bot_rpc(krill_proto::bots::BotRpcRequest::ReadGroupRoom {
                                group_id,
                                thread_id: None,
                                before_message_id: None,
                                limit: None,
                            })
                        {
                            self.format_group_room(room, false)
                        } else {
                            Ok(json!({"created": true}))
                        }
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsClear {
                group_id,
                thread_id,
            } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                let thread_id = validate_opt_bot_token(thread_id.as_deref(), 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ClearGroupThread {
                    group_id,
                    thread_id,
                })? {
                    krill_proto::bots::BotRpcResponse::GroupRoom(room) => {
                        self.format_group_room(room, true)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsStop {
                group_id,
                thread_id,
            } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                let thread_id = validate_opt_bot_token(thread_id.as_deref(), 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::StopGroup {
                    group_id,
                    thread_id,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"stopped": true})),
                    krill_proto::bots::BotRpcResponse::GroupView(view) => {
                        bound_group_view_payload(json!({"stopped": true, "group": to_value(view)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsGroupsStopMember {
                group_id,
                thread_id,
                bot_id,
            } => {
                self.ensure_bots_active()?;
                let group_id = validate_bot_token(&group_id, 128)?;
                let thread_id = validate_opt_bot_token(thread_id.as_deref(), 128)?;
                let bot_id = match bot_id.as_deref() {
                    Some(raw) => Some(krill_proto::bots::BotId::new(raw).map_err(|_| invalid())?),
                    None => None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::StopGroupMember {
                    group_id,
                    thread_id,
                    bot_id,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"stopped": true})),
                    krill_proto::bots::BotRpcResponse::GroupView(view) => {
                        bound_group_view_payload(json!({"stopped": true, "group": to_value(view)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsLookAround { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RunLookAround { bot_id })? {
                    krill_proto::bots::BotRpcResponse::LookAroundResult {
                        bot_id,
                        suggestions,
                    } => {
                        let total = suggestions.len();
                        let values = suggestions
                            .into_iter()
                            .map(serde_json::to_value)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| invalid())?;
                        bound_bot_list_payload(
                            &values,
                            "suggestions",
                            0,
                            BOT_PAGE_MAX_LIMIT,
                            total,
                            None,
                            &[("bot_id", json!(bot_id.as_str()))],
                        )
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSuggestionsList {
                bot_id,
                include_dismissed,
                limit,
                cursor,
            } => {
                let bot_id = parse_opt_bot_id(bot_id.as_deref())?;
                let (offset, limit) = parse_bot_page(limit, cursor.as_deref())?;
                if self.bots_inactive()? {
                    return bound_bot_list_payload(&[], "suggestions", 0, limit, 0, None, &[]);
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListSuggestions {
                    bot_id,
                    include_dismissed,
                })? {
                    krill_proto::bots::BotRpcResponse::Suggestions(suggestions) => {
                        let total = suggestions.len();
                        let values = suggestions
                            .into_iter()
                            .map(serde_json::to_value)
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|_| invalid())?;
                        bound_bot_list_payload(
                            &values,
                            "suggestions",
                            offset,
                            limit,
                            total,
                            None,
                            &[],
                        )
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSuggestionsDismiss {
                bot_id,
                suggestion_id,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let suggestion_id = validate_bot_token(&suggestion_id, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::DismissSuggestion {
                    bot_id,
                    suggestion_id,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"dismissed": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsSuggestionsStart {
                bot_id,
                suggestion_id,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let suggestion_id = validate_bot_token(&suggestion_id, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::StartSuggestion {
                    bot_id,
                    suggestion_id,
                })? {
                    krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    } => Ok(json!({
                        "bot_id": bot_id.as_str(),
                        "session_id": session_id.0,
                        "pid": pid,
                    })),
                    krill_proto::bots::BotRpcResponse::Item(item) => {
                        Ok(json!({"item": to_value(*item)?}))
                    }
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"started": true})),
                    _ => Err(invalid()),
                }
            }
            Action::RepoIconsRead { keys } => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let dashboard = registry.mobile_dashboard_inputs_swr()?;
                let catalog = self.catalog(&dashboard.repositories);
                self.repo_icons
                    .read_batch(&catalog, &keys, self.dir.as_deref())
            }
            Action::BotsAvatarRead { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let mgr = registry.bots().map_err(io::Error::other)?;
                let Some((mime, bytes)) = Self::resolve_mobile_bot_avatar(mgr, &bot)? else {
                    return Ok(json!({
                        "bot_id": bot.id.as_str(),
                        "mime": null,
                        "data_base64": null,
                    }));
                };
                let encoded = super::ws::base64(&bytes, false);
                let data = json!({
                    "bot_id": bot.id.as_str(),
                    "mime": mime,
                    "data_base64": encoded,
                });
                if wrapped_ok_len(&data) >= ipc::MAX_FRAME.saturating_sub(MOBILE_FRAME_HEADROOM) {
                    return Err(io::Error::other("avatar exceeds mobile frame limit"));
                }
                Ok(data)
            }
            Action::BotsAvatarsRead { bot_ids } => self.handle_bots_avatars_read(bot_ids),
            Action::BotsHub {
                limit,
                capabilities,
                since,
            } => self.handle_bots_hub(limit, &capabilities, since.as_deref()),
            Action::BotsWorkspace {
                bot_id,
                include_closed,
                include_snoozed,
                include_rail,
                capabilities,
                since,
            } => self.handle_bots_workspace(
                &bot_id,
                include_closed,
                include_snoozed,
                include_rail,
                &capabilities,
                since.as_deref(),
            ),
            Action::BotsTodo {
                status,
                include_closed,
                include_snoozed,
                limit,
                cursor,
                capabilities,
                since,
            } => self.handle_bots_todo(
                status.as_deref(),
                include_closed,
                include_snoozed,
                limit,
                cursor.as_deref(),
                &capabilities,
                since.as_deref(),
            ),
            Action::BotsSoulGet { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let id_str = bot_id.as_str().to_owned();
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetSoul { bot_id })? {
                    krill_proto::bots::BotRpcResponse::Text(content) => {
                        bound_bot_doc_payload(&id_str, content)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSoulSet { bot_id, content } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                if content.len() > BOT_TEXT_DOC_MAX_BYTES {
                    return Err(io::Error::other(
                        "SOUL.md exceeds the 256 KiB mobile editing limit. Open Krill desktop to edit the full file.",
                    ));
                }
                let content = validate_bot_text(&content, BOT_TEXT_DOC_MAX_BYTES, true, true)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::SetSoul { bot_id, content })? {
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"saved": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryGet { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let id_str = bot_id.as_str().to_owned();
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetMemory { bot_id })? {
                    krill_proto::bots::BotRpcResponse::Text(content) => {
                        bound_bot_doc_payload(&id_str, content)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryUpdate {
                bot_id,
                content,
                allow_deletions,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                if content.len() > BOT_TEXT_DOC_MAX_BYTES {
                    return Err(io::Error::other(
                        "MEMORY.md exceeds the 256 KiB mobile editing limit. Open Krill desktop to edit the full file.",
                    ));
                }
                let content = validate_bot_text(&content, BOT_TEXT_DOC_MAX_BYTES, true, true)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateMemory {
                    bot_id,
                    content,
                    allow_deletions,
                })? {
                    krill_proto::bots::BotRpcResponse::MemoryUpdated {
                        content,
                        restored_facts,
                        removed_count,
                    } => Ok(json!({
                        "content": content,
                        "restored_facts": restored_facts,
                        "removed_count": removed_count,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryForget { bot_id, fact } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let fact = validate_bot_text(fact.trim(), 4096, false, false)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::ForgetMemoryFact { bot_id, fact })?
                {
                    krill_proto::bots::BotRpcResponse::MemoryUpdated {
                        content,
                        restored_facts,
                        removed_count,
                    } => Ok(json!({
                        "content": content,
                        "restored_facts": restored_facts,
                        "removed_count": removed_count,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryHistory { bot_id, limit } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let bounded_limit = limit.map_or(30, |n| n.clamp(1, 100));
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetMemoryHistory {
                    bot_id,
                    limit: Some(bounded_limit),
                })? {
                    krill_proto::bots::BotRpcResponse::MemoryHistory(entries) => {
                        let total = entries.len();
                        let values: Vec<Value> = entries
                            .into_iter()
                            .map(|e| {
                                json!({
                                    "entry_id": e.entry_id,
                                    "bot_id": e.bot_id.as_str(),
                                    "timestamp_ms": e.timestamp_ms,
                                    "actor": e.actor,
                                    "action": e.action,
                                    "added": e.added,
                                    "removed": e.removed,
                                    "undoable": e.undoable,
                                    "undone": e.undone,
                                })
                            })
                            .collect();
                        bound_bot_list_payload(
                            &values,
                            "entries",
                            0,
                            bounded_limit as usize,
                            total,
                            None,
                            &[],
                        )
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryUndo { bot_id, entry_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let entry_id = validate_bot_token(&entry_id, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UndoMemoryChange {
                    bot_id,
                    entry_id,
                })? {
                    krill_proto::bots::BotRpcResponse::MemoryUpdated {
                        content,
                        restored_facts,
                        removed_count,
                    } => Ok(json!({
                        "content": content,
                        "restored_facts": restored_facts,
                        "removed_count": removed_count,
                    })),
                    _ => Err(invalid()),
                }
            }
            act @ (Action::BotsMemoryTopicsList { .. }
            | Action::BotsMemoryTopicsGet { .. }
            | Action::BotsMemoryTopicsSet { .. }
            | Action::BotsMemoryTidyStatus { .. }
            | Action::BotsMemoryTidy { .. }
            | Action::BotsMemoryTidyUndo { .. }) => self.handle_wave2b_memory(act),
            Action::VoiceStatus {} => {
                let info = self.voice_service().status();
                Ok(json!({
                    "available": info.available,
                    "status": info.status.as_str(),
                    "app_version": info.app_version,
                    "engine_ready": info.engine_ready,
                    "engine_error": info.engine_error,
                    "refine_available": info.refine_available,
                    "refine_enabled": info.refine_enabled,
                    "vocab_count": info.vocab_count,
                }))
            }
            Action::VoiceWarm {
                target_kind,
                target_id,
            } => {
                let kind = target_kind
                    .as_deref()
                    .and_then(krill_proto::voice::VoiceTargetKind::parse_str);
                let cwd = match (kind, target_id.as_deref()) {
                    (Some(k), Some(id)) => self
                        .registry
                        .upgrade()
                        .and_then(|reg| reg.voice_target_cwd(k, id)),
                    _ => None,
                };
                let ok = self.voice_service().warm(kind, target_id.as_deref(), cwd);
                Ok(json!({"ok": ok}))
            }
            Action::VoiceTranscribe {
                audio_wav_b64,
                data_b64,
                upload_id,
                chunk_index,
                total_chunks,
                target_kind,
                target_id,
                refine,
                target_lang,
            } => {
                let b64 = data_b64.or(audio_wav_b64).ok_or_else(invalid)?;
                let total = total_chunks.unwrap_or(1);
                let kind = target_kind
                    .as_deref()
                    .and_then(krill_proto::voice::VoiceTargetKind::parse_str);
                let (wav_chunk, passthrough_b64) = if total <= 1 {
                    let trimmed = b64.trim();
                    if trimmed.is_empty()
                        || !trimmed.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(
                                    b,
                                    b'+' | b'/' | b'=' | b'-' | b'_' | b' ' | b'\n' | b'\r'
                                )
                        })
                    {
                        return Err(invalid());
                    }
                    (Vec::new(), Some(trimmed.to_owned()))
                } else {
                    (crate::voice::bridge::base64_decode(&b64)?, None)
                };
                let reply = self
                    .voice_service()
                    .transcribe(crate::voice::TranscribeInput {
                        audio_wav: wav_chunk,
                        audio_wav_b64: passthrough_b64,
                        target_kind: kind,
                        target_id: target_id.as_deref(),
                        refine_override: refine,
                        target_lang: target_lang.as_deref(),
                        upload_id: upload_id.as_deref(),
                        chunk_index: chunk_index.unwrap_or(0),
                        total_chunks: total,
                    })?;
                match reply {
                    krill_proto::voice::VoiceReply::ChunkAccepted {
                        upload_id,
                        received,
                        total,
                    } => Ok(json!({
                        "chunk_accepted": true,
                        "upload_id": upload_id,
                        "received": received,
                        "total": total,
                    })),
                    krill_proto::voice::VoiceReply::Transcribed(res) => Ok(json!({
                        "silence": res.silence,
                        "raw": res.raw,
                        "text": res.text,
                        "refined": res.refined,
                        "refine_error": res.refine_error,
                        "asr_ms": res.asr_ms,
                        "refine_ms": res.refine_ms,
                    })),
                    krill_proto::voice::VoiceReply::Error(msg) => Err(io::Error::other(msg)),
                    _ => Err(invalid()),
                }
            }
            Action::VoiceStreamStart {
                sample_rate,
                target_kind,
                target_id,
                refine,
                target_lang,
            } => {
                let kind = target_kind
                    .as_deref()
                    .and_then(krill_proto::voice::VoiceTargetKind::parse_str);
                let cwd = match (kind, target_id.as_deref()) {
                    (Some(k), Some(id)) => self
                        .registry
                        .upgrade()
                        .and_then(|reg| reg.voice_target_cwd(k, id)),
                    _ => None,
                };
                let (stream_id, live) =
                    self.voice_service()
                        .stream_start(crate::voice::StreamStartInput {
                            target_kind: kind,
                            target_id: target_id.as_deref(),
                            target_cwd: cwd,
                            refine_override: refine,
                            target_lang: target_lang.as_deref(),
                            sample_rate: sample_rate.unwrap_or(16_000),
                        })?;
                Ok(json!({
                    "ok": true,
                    "stream_id": stream_id,
                    "live": live,
                }))
            }
            Action::VoiceStreamFeed {
                stream_id,
                pcm_s16le_b64,
            } => {
                crate::voice::validate_stream_id(&stream_id).map_err(|_| invalid())?;
                let pcm = crate::voice::bridge::base64_decode(&pcm_s16le_b64)?;
                if pcm.len() > krill_proto::voice::MAX_VOICE_AUDIO_CHUNK_BYTES {
                    return Err(invalid());
                }
                self.voice_service().stream_feed(&stream_id, &pcm)?;
                Ok(json!({"ok": true}))
            }
            Action::VoiceStreamFinish {
                stream_id,
                pcm_s16le_b64,
            } => {
                crate::voice::validate_stream_id(&stream_id).map_err(|_| invalid())?;
                let tail = match pcm_s16le_b64.as_deref().map(str::trim) {
                    Some(b64) if !b64.is_empty() => crate::voice::bridge::base64_decode(b64)?,
                    _ => Vec::new(),
                };
                if tail.len() > krill_proto::voice::MAX_VOICE_AUDIO_CHUNK_BYTES {
                    return Err(invalid());
                }
                let res = self.voice_service().stream_finish(&stream_id, &tail)?;
                Ok(json!({
                    "silence": res.silence,
                    "raw": res.raw,
                    "text": res.text,
                    "refined": res.refined,
                    "refine_error": res.refine_error,
                    "asr_ms": res.asr_ms,
                    "refine_ms": res.refine_ms,
                }))
            }
            Action::VoiceStreamCancel { stream_id } => {
                crate::voice::validate_stream_id(&stream_id).map_err(|_| invalid())?;
                self.voice_service().stream_cancel(&stream_id)?;
                Ok(json!({"ok": true}))
            }
            Action::PluginsList {} => Ok(self.snapshot_plugins_summary()),
            Action::PluginsSetEnabled {
                plugin_key,
                enabled,
                approve_fingerprint,
            } => {
                if plugin_key.trim().is_empty() || plugin_key.len() > 130 {
                    return Err(invalid());
                }
                let reg = self.registry.upgrade().ok_or_else(invalid)?;
                match reg.on_plugin_rpc(krill_proto::plugins::rpc::PluginRpcRequest::SetEnabled {
                    plugin_key,
                    enabled,
                    approve_fingerprint,
                }) {
                    krill_proto::plugins::rpc::PluginRpcReply::Snapshot(_) => {
                        Ok(self.snapshot_plugins_summary())
                    }
                    krill_proto::plugins::rpc::PluginRpcReply::Error { message, .. } => {
                        Err(io::Error::new(io::ErrorKind::InvalidInput, message))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::PluginsReload {} => {
                let reg = self.registry.upgrade().ok_or_else(invalid)?;
                match reg.on_plugin_rpc(krill_proto::plugins::rpc::PluginRpcRequest::Reload) {
                    krill_proto::plugins::rpc::PluginRpcReply::Snapshot(_) => {
                        Ok(self.snapshot_plugins_summary())
                    }
                    krill_proto::plugins::rpc::PluginRpcReply::Error { message, .. } => {
                        Err(io::Error::new(io::ErrorKind::InvalidInput, message))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::VoiceFeedback {
                before,
                after,
                target_kind,
                target_id,
            } => {
                if before.len() > krill_proto::voice::MAX_VOICE_TEXT_BYTES
                    || after.len() > krill_proto::voice::MAX_VOICE_TEXT_BYTES
                {
                    return Err(invalid());
                }
                let kind = target_kind
                    .as_deref()
                    .and_then(krill_proto::voice::VoiceTargetKind::parse_str);
                let res =
                    self.voice_service()
                        .feedback(&before, &after, kind, target_id.as_deref());
                Ok(json!({
                    "ok": true,
                    "learned": res.learned,
                    "boosted": res.boosted,
                }))
            }
            Action::VoiceConfigGet {} => {
                let svc = self.voice_service();
                let mut val = to_value(svc.config_get())?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("target_lang".to_owned(), json!(svc.target_lang()));
                }
                Ok(val)
            }
            Action::VoiceConfigSet {
                refine_enabled,
                desktop_shortcut,
                add_pinned,
                remove_pinned,
                ignore_word,
                unignore_word,
                target_lang,
            } => {
                let svc = self.voice_service();
                let cfg = svc.config_set(krill_proto::voice::VoiceConfigPatch {
                    refine_enabled,
                    desktop_shortcut,
                    add_pinned,
                    remove_pinned,
                    ignore_word,
                    unignore_word,
                })?;
                if let Some(lang) = target_lang {
                    svc.set_target_lang(Some(&lang))?;
                }
                let mut val = to_value(cfg)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("target_lang".to_owned(), json!(svc.target_lang()));
                }
                Ok(val)
            }
            Action::PushConfig {} => {
                let device_id = super::push::current_device_id();
                let reply = self.push_service().config(device_id.as_deref())?;
                to_value(reply)
            }
            Action::PushSubscribe {
                endpoint,
                keys,
                prefs,
            } => {
                let device_id = super::push::current_device_id().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "authenticated mobile device required",
                    )
                })?;
                let reply = self
                    .push_service()
                    .subscribe(&device_id, &endpoint, &keys, prefs)?;
                to_value(reply)
            }
            Action::PushUnsubscribe { endpoint } => {
                let device_id = super::push::current_device_id().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "authenticated mobile device required",
                    )
                })?;
                let reply = self
                    .push_service()
                    .unsubscribe(&device_id, endpoint.as_deref())?;
                to_value(reply)
            }
            Action::PushUpdatePrefs { prefs } => {
                let device_id = super::push::current_device_id().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "authenticated mobile device required",
                    )
                })?;
                let reply = self.push_service().update_prefs(&device_id, prefs)?;
                to_value(reply)
            }
            Action::PushTest {} => {
                let device_id = super::push::current_device_id().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "authenticated mobile device required",
                    )
                })?;
                let reply = self.push_service().send_test(&device_id)?;
                to_value(reply)
            }
            Action::UiPrefsGet {} => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let prefs = registry.ui_prefs();
                Ok(json!({
                    "language": prefs.language,
                    "translate_thinking": prefs.translate_thinking,
                }))
            }
            Action::UiPrefsSet {
                language,
                translate_thinking,
            } => {
                let registry = self.registry.upgrade().ok_or_else(invalid)?;
                let mut prefs = registry.ui_prefs();
                if let Some(raw_lang) = language {
                    prefs.language = crate::thinking_translate::parse_rpc_language(&raw_lang)
                        .map_err(|_| invalid())?;
                }
                if let Some(enabled) = translate_thinking {
                    prefs.translate_thinking = enabled;
                }
                let saved = registry.set_ui_prefs(prefs)?;
                *crate::session::lock(&self.snapshot_cache) = None;
                Ok(json!({
                    "language": saved.language,
                    "translate_thinking": saved.translate_thinking,
                }))
            }
        }
    }
    fn ensure_bots_active(&self) -> io::Result<()> {
        if self.bots_inactive()? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no bots configured",
            ));
        }
        Ok(())
    }
    fn snapshot_bots_summary(&self) -> io::Result<Value> {
        if self.bots_inactive()? {
            return Ok(json!({
                "count": 0,
                "needs_you": 0,
                "pending_access": 0,
                "live_sessions": 0,
                "rev": "0",
            }));
        }
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        mgr.ensure_runtime_rehydrated(&registry);
        let ts = unix_ms();
        let bots = mgr.store().list_bots()?;
        let count = bots.len();
        let items_header = mgr.items().snapshot_header_summary(ts)?;
        let needs_you = items_header.needs_you;
        let access_requests = mgr.store().list_access_requests(None)?;
        let pending_access = access_requests
            .iter()
            .filter(|req| req.status == krill_proto::bots::BotAccessRequestStatus::Pending)
            .count();
        let sessions = mgr
            .runtime()
            .list_sessions_for_store(mgr.store(), &registry, None);
        let live_sessions = sessions.iter().filter(|s| s.live).count();
        let statuses = mgr.connector_statuses(None);

        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        let bots_root = mgr.store().root();
        for file in BOT_STATE_FILES {
            ctx.update(file.as_bytes());
            ctx.update(&[0]);
            let hash_small = BOT_STATE_SMALL_CONTENT_FILES.contains(file);
            hash_path_metadata(&mut ctx, &bots_root.join(file), hash_small);
        }
        ctx.update(&(count as u64).to_le_bytes());
        ctx.update(&(needs_you as u64).to_le_bytes());
        ctx.update(&(pending_access as u64).to_le_bytes());
        ctx.update(&(live_sessions as u64).to_le_bytes());
        for bot in &bots {
            ctx.update(bot.id.as_str().as_bytes());
            ctx.update(&bot.updated_at_ms.to_le_bytes());
            ctx.update(&[u8::from(bot.paused)]);
            ctx.update(&(bot.schedules.len() as u64).to_le_bytes());
            hash_path_metadata(
                &mut ctx,
                &mgr.store().bot_home(bot).join("events.json"),
                true,
            );
        }
        for req in &access_requests {
            ctx.update(req.token.as_bytes());
            let status_tag: u8 = match req.status {
                krill_proto::bots::BotAccessRequestStatus::Pending => 0,
                krill_proto::bots::BotAccessRequestStatus::Approved => 1,
                krill_proto::bots::BotAccessRequestStatus::Declined => 2,
            };
            ctx.update(&[status_tag]);
            ctx.update(&req.decided_at.unwrap_or(0).to_le_bytes());
        }
        for session in &sessions {
            ctx.update(&session.session_id.0.to_le_bytes());
            ctx.update(&[u8::from(session.live), u8::from(session.working)]);
            ctx.update(session.engine_mode.as_str().as_bytes());
            ctx.update(&[0]);
            ctx.update(session.lifecycle.as_str().as_bytes());
            ctx.update(&[0]);
            if let Some(agent) = &session.active_agent_id {
                ctx.update(agent.as_bytes());
            }
            ctx.update(&[0]);
            if let Some(staged) = &session.staged_agent_id {
                ctx.update(staged.as_bytes());
            }
            ctx.update(&[0]);
            ctx.update(session.label.as_bytes());
            ctx.update(&[0]);
            if let Some(err) = &session.last_error {
                ctx.update(err.as_bytes());
            }
            ctx.update(&[0]);
        }
        for st in &statuses {
            ctx.update(st.bot_id.as_str().as_bytes());
            ctx.update(st.source.as_str().as_bytes());
            let state_tag: u8 = match st.state {
                krill_proto::bots::ConnectorHealthState::Disabled => 0,
                krill_proto::bots::ConnectorHealthState::Disconnected => 1,
                krill_proto::bots::ConnectorHealthState::Connecting => 2,
                krill_proto::bots::ConnectorHealthState::Connected => 3,
                krill_proto::bots::ConnectorHealthState::Error => 4,
            };
            // `last_sync_ms` is left out on purpose: connectors bump it on every poll, which
            // would change `rev` (and re-fetch every bot screen) at poll cadence.
            ctx.update(&[u8::from(st.enabled), u8::from(st.connected), state_tag]);
            if let Some(err) = &st.last_error {
                ctx.update(err.as_bytes());
            }
            ctx.update(&[0]);
        }
        ctx.update(&(items_header.total_count as u64).to_le_bytes());
        if let Some(item) = &items_header.latest {
            ctx.update(item.uid.as_bytes());
            ctx.update(item.status.as_bytes());
            ctx.update(&item.version.to_le_bytes());
            ctx.update(&item.updated_at_ms.to_le_bytes());
            ctx.update(&item.last_activity_at_ms.to_le_bytes());
        }
        let rev: String = hex(ctx.finish().as_ref()).chars().take(16).collect();
        Ok(json!({
            "count": count,
            "needs_you": needs_you,
            "pending_access": pending_access,
            "live_sessions": live_sessions,
            "rev": rev,
        }))
    }

    fn shrink_bundle_and_etag(data: &mut Value) -> io::Result<(Vec<u8>, String)> {
        // Reserve space for `,"etag":"<16hex>"` (+26 bytes) inserted after the shrink loop.
        // `{"data":<data>,"ok":true}` adds exactly 19 wrapper bytes around serialized `data`.
        const BUNDLE_ETAG_OVERHEAD: usize = 26;
        const OK_WRAPPER_OVERHEAD: usize = 19;
        let max_wrapped =
            ipc::MAX_FRAME.saturating_sub(MOBILE_FRAME_HEADROOM + BUNDLE_ETAG_OVERHEAD);
        // Serialize once per shrink iteration and reuse the final bytes directly for SHA-256 ETag.
        let final_bytes = loop {
            let bytes = serde_json::to_vec(&data).map_err(io::Error::other)?;
            if bytes.len().saturating_add(OK_WRAPPER_OVERHEAD) < max_wrapped {
                break bytes;
            }
            let mut shrank = false;
            if let Some(obj) = data.as_object_mut() {
                for key in [
                    "items",
                    "all_items",
                    "requests",
                    "all_requests",
                    "all_statuses",
                    "suggestions",
                    "offers",
                    "groups",
                    "bots",
                ] {
                    let popped_cursor = if let Some(arr) =
                        obj.get_mut(key).and_then(Value::as_array_mut)
                        && arr.len() > 1
                    {
                        arr.pop();
                        let updated_cursor = match key {
                            "items" => Some((
                                "items_next_cursor",
                                arr.last()
                                    .and_then(item_cursor_from_value)
                                    .map_or(Value::Null, Value::String),
                            )),
                            "bots" => {
                                Some(("bots_next_cursor", Value::String(arr.len().to_string())))
                            }
                            _ => None,
                        };
                        Some(updated_cursor)
                    } else {
                        None
                    };
                    if let Some(updated_cursor) = popped_cursor {
                        if let Some((cursor_key, cursor_val)) = updated_cursor
                            && obj.contains_key(cursor_key)
                        {
                            obj.insert(cursor_key.into(), cursor_val);
                        }
                        obj.insert("truncated".into(), Value::Bool(true));
                        shrank = true;
                        break;
                    }
                }
                if !shrank {
                    for key in ["items", "all_items"] {
                        if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut)
                            && let Some(first) = arr.first_mut()
                            && shrink_bot_list_entry(first)
                        {
                            obj.insert("truncated".into(), Value::Bool(true));
                            shrank = true;
                            break;
                        }
                    }
                }
            }
            if !shrank {
                return Err(io::Error::other("response exceeds mobile frame limit"));
            }
        };
        let etag: String = hex(ring::digest::digest(&ring::digest::SHA256, &final_bytes).as_ref())
            .chars()
            .take(16)
            .collect();
        Ok((final_bytes, etag))
    }

    fn finish_bundle_with_etag(mut data: Value, since: Option<&str>) -> io::Result<Value> {
        let (_, etag) = Self::shrink_bundle_and_etag(&mut data)?;
        if since == Some(etag.as_str()) {
            return Ok(json!({"unchanged": true, "etag": etag}));
        }
        if let Some(obj) = data.as_object_mut() {
            obj.insert("etag".into(), Value::String(etag));
        }
        Ok(data)
    }

    /// Shrinks `data`, computes the SHA-256 `ETag`, and builds the complete wire-ready
    /// `{"ok":true,"data":{...,"etag":"..."}}` string in a single JSON serialization pass.
    fn finish_bundle_to_cached(
        mut data: Value,
        rev: u64,
        next_snooze_ms: Option<u64>,
    ) -> io::Result<CachedBotBundle> {
        let (final_bytes, etag) = Self::shrink_bundle_and_etag(&mut data)?;
        let raw_data = std::str::from_utf8(&final_bytes).map_err(io::Error::other)?;
        let ok_json = if let Some(prefix) = raw_data.strip_suffix('}') {
            let mut out = String::with_capacity(final_bytes.len().saturating_add(48));
            out.push_str("{\"ok\":true,\"data\":");
            out.push_str(prefix);
            if prefix != "{" {
                out.push(',');
            }
            out.push_str("\"etag\":\"");
            out.push_str(&etag);
            out.push_str("\"}}");
            Arc::new(out)
        } else {
            if let Some(obj) = data.as_object_mut() {
                obj.insert("etag".into(), Value::String(etag.clone()));
            }
            Arc::new(
                serde_json::to_string(&json!({"ok":true,"data":data})).map_err(io::Error::other)?,
            )
        };
        let unchanged_json = Arc::new(format!(
            "{{\"ok\":true,\"data\":{{\"etag\":\"{etag}\",\"unchanged\":true}}}}"
        ));
        Ok(CachedBotBundle {
            rev,
            etag,
            ok_json,
            unchanged_json,
            next_snooze_ms,
        })
    }

    fn bundle_response_from_cached(cached: &CachedBotBundle, since: Option<&str>) -> RpcResponse {
        if since == Some(cached.etag.as_str()) {
            RpcResponse::PreSerializedOk(Arc::clone(&cached.unchanged_json))
        } else {
            RpcResponse::PreSerializedOk(Arc::clone(&cached.ok_json))
        }
    }

    fn compute_bot_bundle_rev(
        mgr: &crate::bots::BotsManager,
        registry: &Registry,
        status_bot_id: Option<&krill_proto::bots::BotId>,
        workspace_bot_id: Option<&krill_proto::bots::BotId>,
        ts: u64,
    ) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        mgr.store().metadata_stamp().hash(&mut h);
        let (items_db, items_changes) = mgr.items().cache_stamp();
        items_changes.hash(&mut h);
        crate::agent::control::cache::stamp(items_db).hash(&mut h);
        let mut items_wal = items_db.as_os_str().to_os_string();
        items_wal.push("-wal");
        crate::agent::control::cache::stamp(Path::new(&items_wal)).hash(&mut h);

        let (journal_db, journal_changes) = mgr.journal().cache_stamp();
        journal_changes.hash(&mut h);
        crate::agent::control::cache::stamp(journal_db).hash(&mut h);
        let mut journal_wal = journal_db.as_os_str().to_os_string();
        journal_wal.push("-wal");
        crate::agent::control::cache::stamp(Path::new(&journal_wal)).hash(&mut h);

        mgr.groups().state_revision().hash(&mut h);
        let bots_root = mgr.store().root();
        for file in BOT_GROUP_STATE_FILES {
            crate::agent::control::cache::stamp(&bots_root.join(file)).hash(&mut h);
        }

        registry.live_sessions_fingerprint().hash(&mut h);
        registry.thinking_translator().version().hash(&mut h);
        mgr.runtime().live_state_fingerprint().hash(&mut h);
        mgr.structured().live_state_fingerprint().hash(&mut h);

        let statuses = mgr.connector_statuses(status_bot_id);
        statuses.len().hash(&mut h);
        for st in &statuses {
            st.bot_id.as_str().hash(&mut h);
            st.source.as_str().hash(&mut h);
            st.enabled.hash(&mut h);
            st.connected.hash(&mut h);
            let state_tag: u8 = match st.state {
                krill_proto::bots::ConnectorHealthState::Disabled => 0,
                krill_proto::bots::ConnectorHealthState::Disconnected => 1,
                krill_proto::bots::ConnectorHealthState::Connecting => 2,
                krill_proto::bots::ConnectorHealthState::Connected => 3,
                krill_proto::bots::ConnectorHealthState::Error => 4,
            };
            state_tag.hash(&mut h);
            st.last_error.hash(&mut h);
            st.last_sync_ms.hash(&mut h);
        }

        if let Some(bid) = workspace_bot_id {
            (ts / 60_000).hash(&mut h);
            mgr.active_cron_fingerprint().hash(&mut h);
            crate::agent::control::cache::stamp(&bots_root.join("scheduler-state.json"))
                .hash(&mut h);
            if let Ok(Some(bot)) = mgr.store().get_bot(bid) {
                crate::agent::control::cache::stamp(
                    &mgr.store().bot_home(&bot).join("events.json"),
                )
                .hash(&mut h);
            }
        }
        h.finish()
    }

    fn resolve_mobile_bot_avatar(
        mgr: &crate::bots::BotsManager,
        bot: &krill_proto::bots::BotConfig,
    ) -> io::Result<Option<(String, Vec<u8>)>> {
        let Some(raw) = bot
            .avatar
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
        else {
            return Ok(None);
        };
        if let Some(svg) = krill_proto::bots::mascots::resolve_bot_mascot_svg(
            Some(raw),
            bot.avatar_color.as_deref(),
        ) {
            return Ok(Some(("image/svg+xml".to_owned(), svg.into_bytes())));
        }
        if !krill_proto::bots::mascots::is_upload_avatar(raw) {
            return Ok(None);
        }
        match mgr.store().get_avatar(&bot.id) {
            Ok(avatar) if !avatar.png_bytes.is_empty() => Ok(Some((avatar.mime, avatar.png_bytes))),
            Ok(_) => Ok(None),
            Err(err) => {
                let lower = err.to_string().to_ascii_lowercase();
                if lower.contains("no such file")
                    || lower.contains("cannot find the file")
                    || lower.contains("os error 2")
                {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        }
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_lines,
        reason = "isolated Wave 2B handlers keep Backend::handle stack small"
    )]
    fn handle_wave2b_sched_events_folders(&self, action: Action) -> io::Result<Value> {
        match action {
            Action::BotsSchedulesAdd {
                bot_id,
                name,
                cron,
                prompt,
                enabled,
                timezone,
                once,
                run_at_ms,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let name = validate_bot_text(name.trim(), 120, false, false)?;
                let prompt = validate_bot_text(&prompt, 8192, false, true)?;
                let cron_str = cron.unwrap_or_default().trim().to_owned();
                let is_once = once.unwrap_or(false);
                if is_once && run_at_ms.is_none() && cron_str.is_empty() {
                    return Err(io::Error::other(
                        "one-shot schedule requires run_at_ms or cron",
                    ));
                }
                if !is_once && cron_str.is_empty() {
                    return Err(io::Error::other("recurring schedule requires cron"));
                }
                if run_at_ms == Some(0) {
                    return Err(io::Error::other("run_at_ms must be greater than 0"));
                }
                let tz = match timezone.as_deref().map(str::trim) {
                    Some(s) if !s.is_empty() => Some(validate_bot_token(s, 64)?),
                    _ => None,
                };
                let mut bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                let base_slug: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>()
                    .split('-')
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("-");
                let prefix = if base_slug.is_empty() {
                    "sched".to_owned()
                } else {
                    base_slug.chars().take(32).collect()
                };
                let mut candidate = prefix.clone();
                let mut n = 2u32;
                while bot.schedules.iter().any(|s| s.id == candidate) {
                    candidate = format!("{prefix}-{n}");
                    n = n.saturating_add(1);
                }
                let sched = krill_proto::bots::BotScheduleConfig {
                    id: candidate.clone(),
                    name,
                    cron: cron_str,
                    prompt,
                    enabled: enabled.unwrap_or(true),
                    timezone: tz,
                    once: is_once,
                    run_at_ms,
                    last_fired_ms: None,
                };
                bot.schedules.push(sched);
                let params = krill_proto::bots::UpdateBotParams {
                    bot_id,
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: Some(bot.schedules),
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        Ok(json!({"bot": to_value(*updated)?, "schedule_id": candidate}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSchedulesUpdate {
                bot_id,
                schedule_id,
                name,
                cron,
                prompt,
                enabled,
                timezone,
                clear_timezone,
                once,
                run_at_ms,
                clear_run_at,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let schedule_id = validate_bot_token(&schedule_id, 128)?;
                let mut bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                let Some(sched) = bot.schedules.iter_mut().find(|s| s.id == schedule_id) else {
                    return Err(io::Error::other(format!(
                        "schedule not found: {schedule_id}"
                    )));
                };
                if let Some(new_name) = name {
                    sched.name = validate_bot_text(new_name.trim(), 120, false, false)?;
                }
                if let Some(new_cron) = cron {
                    new_cron.trim().clone_into(&mut sched.cron);
                }
                if let Some(new_prompt) = prompt {
                    sched.prompt = validate_bot_text(&new_prompt, 8192, false, true)?;
                }
                if let Some(en) = enabled {
                    sched.enabled = en;
                }
                if clear_timezone {
                    sched.timezone = None;
                } else if let Some(tz_raw) = timezone {
                    let trimmed = tz_raw.trim();
                    sched.timezone = if trimmed.is_empty() {
                        None
                    } else {
                        Some(validate_bot_token(trimmed, 64)?)
                    };
                }
                if let Some(is_once) = once {
                    sched.once = is_once;
                }
                if clear_run_at {
                    sched.run_at_ms = None;
                } else if let Some(ms) = run_at_ms {
                    if ms == 0 {
                        return Err(io::Error::other("run_at_ms must be greater than 0"));
                    }
                    sched.run_at_ms = Some(ms);
                }
                if sched.once && sched.run_at_ms.is_none() && sched.cron.is_empty() {
                    return Err(io::Error::other(
                        "one-shot schedule requires run_at_ms or cron",
                    ));
                }
                if !sched.once && sched.cron.is_empty() {
                    return Err(io::Error::other("recurring schedule requires cron"));
                }
                let params = krill_proto::bots::UpdateBotParams {
                    bot_id,
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: Some(bot.schedules),
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        Ok(json!({"bot": to_value(*updated)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSchedulesDelete {
                bot_id,
                schedule_id,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let schedule_id = validate_bot_token(&schedule_id, 128)?;
                let mut bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                let before = bot.schedules.len();
                bot.schedules.retain(|s| s.id != schedule_id);
                if bot.schedules.len() == before {
                    return Err(io::Error::other(format!(
                        "schedule not found: {schedule_id}"
                    )));
                }
                let params = krill_proto::bots::UpdateBotParams {
                    bot_id,
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: Some(bot.schedules),
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        Ok(json!({"bot": to_value(*updated)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsEventsList { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBotEvents { bot_id })? {
                    krill_proto::bots::BotRpcResponse::BotEvents(events) => {
                        Ok(json!({"events": to_value(events)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsEventsSet { bot_id, events } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                if events.len() > 64 {
                    return Err(io::Error::other("too many event rules (max 64)"));
                }
                let params = krill_proto::bots::UpdateBotExtrasParams {
                    bot_id,
                    avatar_color: krill_proto::bots::FieldPatch::Unchanged,
                    skills: None,
                    events: Some(events),
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBotExtras(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        let stored_events =
                            match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBotEvents {
                                bot_id: updated.id,
                            }) {
                                Ok(krill_proto::bots::BotRpcResponse::BotEvents(ev)) => ev,
                                _ => Vec::new(),
                            };
                        Ok(json!({"events": to_value(stored_events)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsFoldersList {} => {
                if self.bots_inactive()? {
                    return Ok(json!({"folders": []}));
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListBotFolders)? {
                    krill_proto::bots::BotRpcResponse::BotFolders(folders) => {
                        Ok(json!({"folders": to_value(folders)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsFoldersCreate {
                name,
                color,
                bot_ids,
                group_ids,
            } => {
                self.ensure_bots_active()?;
                let name = validate_bot_text(name.trim(), 80, false, false)?;
                let color = match color.as_deref().map(str::trim) {
                    Some(c) if !c.is_empty() => Some(validate_bot_token(c, 32)?),
                    _ => None,
                };
                let parsed_bots = bot_ids
                    .unwrap_or_default()
                    .into_iter()
                    .map(|id| krill_proto::bots::BotId::new(&id).map_err(|_| invalid()))
                    .collect::<io::Result<Vec<_>>>()?;
                let parsed_groups = group_ids
                    .unwrap_or_default()
                    .into_iter()
                    .map(|id| validate_bot_token(&id, 128))
                    .collect::<io::Result<Vec<_>>>()?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::CreateBotFolder {
                    name,
                    color,
                    bot_ids: parsed_bots,
                    group_ids: parsed_groups,
                })? {
                    krill_proto::bots::BotRpcResponse::BotFolder(folder) => {
                        Ok(json!({"folder": to_value(folder)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsFoldersUpdate {
                folder_id,
                name,
                color,
                clear_color,
                collapsed,
                bot_ids,
                group_ids,
            } => {
                self.ensure_bots_active()?;
                let folder_id = validate_bot_token(&folder_id, 128)?;
                let name = match name {
                    Some(n) => Some(validate_bot_text(n.trim(), 80, false, false)?),
                    None => None,
                };
                let color_patch = if clear_color {
                    krill_proto::bots::FieldPatch::Clear
                } else if let Some(c) = color {
                    let trimmed = c.trim();
                    if trimmed.is_empty() {
                        krill_proto::bots::FieldPatch::Clear
                    } else {
                        krill_proto::bots::FieldPatch::Set(validate_bot_token(trimmed, 32)?)
                    }
                } else {
                    krill_proto::bots::FieldPatch::Unchanged
                };
                let parsed_bots = bot_ids
                    .map(|ids| {
                        ids.into_iter()
                            .map(|id| krill_proto::bots::BotId::new(&id).map_err(|_| invalid()))
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .transpose()?;
                let parsed_groups = group_ids
                    .map(|ids| {
                        ids.into_iter()
                            .map(|id| validate_bot_token(&id, 128))
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .transpose()?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBotFolder {
                    folder_id,
                    name,
                    color: color_patch,
                    collapsed,
                    bot_ids: parsed_bots,
                    group_ids: parsed_groups,
                })? {
                    krill_proto::bots::BotRpcResponse::BotFolder(folder) => {
                        Ok(json!({"folder": to_value(folder)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsFoldersDelete { folder_id } => {
                self.ensure_bots_active()?;
                let folder_id = validate_bot_token(&folder_id, 128)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::DeleteBotFolder { folder_id })?
                {
                    krill_proto::bots::BotRpcResponse::BotFolders(folders) => {
                        Ok(json!({"folders": to_value(folders)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsFoldersReorder { folder_ids } => {
                self.ensure_bots_active()?;
                if folder_ids.len() > krill_proto::bots::MAX_BOT_FOLDERS {
                    return Err(invalid());
                }
                let parsed = folder_ids
                    .into_iter()
                    .map(|id| validate_bot_token(&id, 128))
                    .collect::<io::Result<Vec<_>>>()?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ReorderBotFolders {
                    folder_ids: parsed,
                })? {
                    krill_proto::bots::BotRpcResponse::BotFolders(folders) => {
                        Ok(json!({"folders": to_value(folders)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            _ => Err(invalid()),
        }
    }

    #[inline(never)]
    fn handle_wave2b_connectors_tools(&self, action: Action) -> io::Result<Value> {
        match action {
            Action::BotsConnectorsConfigure { bot_id, connectors } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::SetConnectorConfig {
                    bot_id,
                    connectors,
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        Ok(json!({"bot": to_value(*updated)?}))
                    }
                    krill_proto::bots::BotRpcResponse::Ok => Ok(json!({"ok": true})),
                    _ => Err(invalid()),
                }
            }
            Action::BotsSecretsSet {
                bot_id,
                secret_ref,
                value,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let secret_ref = validate_bot_secret_ref(&secret_ref)?;
                let value = validate_bot_text(&value, 16 * 1024, false, false)?;
                let bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                if !bot_secret_ref_allowed(&bot, &secret_ref) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "secret_ref is not scoped to this bot",
                    ));
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::SetSecret {
                    secret_ref: secret_ref.clone(),
                    value,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => {
                        Ok(json!({"ok": true, "secret_ref": secret_ref}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsSecretsDelete { bot_id, secret_ref } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let secret_ref = validate_bot_secret_ref(&secret_ref)?;
                let bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                if !bot_secret_ref_allowed(&bot, &secret_ref) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "secret_ref is not scoped to this bot",
                    ));
                }
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::DeleteSecret {
                    secret_ref: secret_ref.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => {
                        Ok(json!({"ok": true, "secret_ref": secret_ref}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsToolsList { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let bot = match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetBot {
                    bot_id: bot_id.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Bot(bot) => *bot,
                    _ => return Err(invalid()),
                };
                let relay_status =
                    match self.bot_rpc(krill_proto::bots::BotRpcRequest::ToolRelayStatus)? {
                        krill_proto::bots::BotRpcResponse::ToolRelayStatus(mut status) => {
                            status
                                .connected_tools
                                .retain(|t| t.bot_id.as_ref() == Some(&bot_id));
                            Some(to_value(status)?)
                        }
                        _ => None,
                    };
                let composio_connections = match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::ListComposioConnections { bot_id })
                {
                    Ok(krill_proto::bots::BotRpcResponse::ComposioConnections(conns)) => {
                        to_value(conns)?
                    }
                    _ => json!([]),
                };
                Ok(json!({
                    "mcp_tools": to_value(bot.mcp_tools)?,
                    "relay_status": relay_status,
                    "composio_connections": composio_connections,
                }))
            }
            Action::BotsToolsSet { bot_id, mcp_tools } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                if mcp_tools.len() > 64 {
                    return Err(io::Error::other("too many MCP tools (max 64)"));
                }
                let params = krill_proto::bots::UpdateBotParams {
                    bot_id,
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: None,
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: Some(mcp_tools),
                    can_orchestrate_bots: None,
                };
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                    params,
                )))? {
                    krill_proto::bots::BotRpcResponse::Bot(updated) => {
                        let tools_val = to_value(&updated.mcp_tools)?;
                        Ok(json!({"bot": to_value(*updated)?, "mcp_tools": tools_val}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsComposioDisconnect {
                bot_id,
                connection_id,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let connection_id = validate_bot_token(&connection_id, 128)?;
                match self.bot_rpc(
                    krill_proto::bots::BotRpcRequest::DisconnectComposioAccount {
                        bot_id,
                        connection_id: connection_id.clone(),
                    },
                )? {
                    krill_proto::bots::BotRpcResponse::Ok => {
                        Ok(json!({"ok": true, "connection_id": connection_id}))
                    }
                    _ => Err(invalid()),
                }
            }
            _ => Err(invalid()),
        }
    }

    #[inline(never)]
    fn handle_wave2b_memory(&self, action: Action) -> io::Result<Value> {
        match action {
            Action::BotsMemoryTopicsList { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::ListMemoryTopics { bot_id })? {
                    krill_proto::bots::BotRpcResponse::MemoryTopics(topics) => {
                        Ok(json!({"topics": to_value(topics)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryTopicsGet { bot_id, topic } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let topic = validate_bot_token(&topic, 128)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::GetMemoryTopic {
                    bot_id: bot_id.clone(),
                    topic: topic.clone(),
                })? {
                    krill_proto::bots::BotRpcResponse::Text(content) => {
                        let mut payload = bound_bot_doc_payload(bot_id.as_str(), content)?;
                        if let Some(obj) = payload.as_object_mut() {
                            obj.insert("topic".into(), Value::String(topic));
                        }
                        Ok(payload)
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryTopicsSet {
                bot_id,
                topic,
                content,
            } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let topic = validate_bot_token(&topic, 128)?;
                if content.len() > BOT_TEXT_DOC_MAX_BYTES {
                    return Err(io::Error::other(
                        "Topic memory exceeds the 256 KiB mobile editing limit.",
                    ));
                }
                let content = validate_bot_text(&content, BOT_TEXT_DOC_MAX_BYTES, true, true)?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::SetMemoryTopic {
                    bot_id,
                    topic: topic.clone(),
                    content,
                })? {
                    krill_proto::bots::BotRpcResponse::Ok => {
                        Ok(json!({"saved": true, "topic": topic}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryTidyStatus { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::GetMemoryTidyStatus { bot_id })?
                {
                    krill_proto::bots::BotRpcResponse::MemoryTidyStatus(status) => {
                        Ok(json!({"status": to_value(status)?}))
                    }
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryTidy { bot_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                match self.bot_rpc(krill_proto::bots::BotRpcRequest::RunMemoryTidy { bot_id })? {
                    krill_proto::bots::BotRpcResponse::MemoryTidyResult {
                        bot_id,
                        summary,
                        changes,
                    } => Ok(json!({
                        "bot_id": bot_id.as_str(),
                        "summary": summary,
                        "changes": changes,
                    })),
                    _ => Err(invalid()),
                }
            }
            Action::BotsMemoryTidyUndo { bot_id, tidy_id } => {
                self.ensure_bots_active()?;
                let bot_id = krill_proto::bots::BotId::new(&bot_id).map_err(|_| invalid())?;
                let tidy_id = validate_opt_bot_token(tidy_id.as_deref(), 128)?;
                match self
                    .bot_rpc(krill_proto::bots::BotRpcRequest::UndoMemoryTidy { bot_id, tidy_id })?
                {
                    krill_proto::bots::BotRpcResponse::MemoryUpdated {
                        content,
                        restored_facts,
                        removed_count,
                    } => Ok(json!({
                        "content": content,
                        "restored_facts": restored_facts,
                        "removed_count": removed_count,
                    })),
                    _ => Err(invalid()),
                }
            }
            _ => Err(invalid()),
        }
    }

    fn handle_bots_avatars_read(&self, bot_ids: Vec<String>) -> io::Result<Value> {
        const MAX_AVATAR_BATCH_IDS: usize = 32;
        const MAX_AVATAR_BATCH_BYTES: usize = 256 * 1024;
        if bot_ids.len() > MAX_AVATAR_BATCH_IDS {
            return Err(invalid());
        }
        if self.bots_inactive()? {
            return Ok(json!({"avatars": {}, "remaining": []}));
        }
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        let bots_by_id: HashMap<String, krill_proto::bots::BotConfig> = mgr
            .store()
            .list_bots()?
            .into_iter()
            .map(|b| (b.id.as_str().to_owned(), b))
            .collect();
        let mut seen = HashSet::new();
        let mut avatars = serde_json::Map::new();
        let mut remaining = Vec::new();
        let mut used_bytes = 64usize;
        for raw_id in bot_ids {
            let bot_id = krill_proto::bots::BotId::new(&raw_id).map_err(|_| invalid())?;
            let id_str = bot_id.as_str().to_owned();
            if !seen.insert(id_str.clone()) {
                continue;
            }
            let Some(bot) = bots_by_id.get(&id_str) else {
                avatars.insert(id_str, Value::Null);
                continue;
            };
            match Self::resolve_mobile_bot_avatar(mgr, bot)? {
                Some((mime, bytes)) => {
                    let encoded = super::ws::base64(&bytes, false);
                    let entry_bytes = encoded
                        .len()
                        .saturating_add(id_str.len())
                        .saturating_add(64);
                    if !avatars.is_empty()
                        && used_bytes.saturating_add(entry_bytes) > MAX_AVATAR_BATCH_BYTES
                    {
                        remaining.push(id_str);
                        continue;
                    }
                    used_bytes = used_bytes.saturating_add(entry_bytes);
                    avatars.insert(
                        id_str,
                        json!({
                            "bot_id": bot.id.as_str(),
                            "mime": mime,
                            "data_base64": encoded,
                        }),
                    );
                }
                None => {
                    avatars.insert(id_str, Value::Null);
                }
            }
        }
        Ok(json!({
            "avatars": avatars,
            "remaining": remaining,
        }))
    }

    fn format_group_room(
        &self,
        room: krill_proto::bots::BotGroupRoomView,
        cleared: bool,
    ) -> io::Result<Value> {
        let members = self
            .registry
            .upgrade()
            .and_then(|reg| reg.bots().ok().and_then(|mgr| mgr.store().list_bots().ok()))
            .map(|all_bots| {
                room.group
                    .bot_ids
                    .iter()
                    .filter_map(|bid| {
                        let b = all_bots.iter().find(|bot| &bot.id == bid)?;
                        Some(json!({
                            "id": b.id.as_str(),
                            "name": b.name,
                            "slug": b.slug.as_str(),
                            "paused": b.paused,
                            "avatar": b.avatar,
                            "avatar_color": b.avatar_color,
                            "emoji": b.emoji,
                        }))
                    })
                    .collect::<Vec<_>>()
            });
        format_group_room_payload_with(room, members, cleared)
    }

    fn compute_groups_rev(&self, bots_root: &Path) -> String {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        for file in BOT_GROUP_STATE_FILES {
            ctx.update(file.as_bytes());
            ctx.update(&[0]);
            hash_path_metadata(&mut ctx, &bots_root.join(file), true);
        }
        if let Ok(krill_proto::bots::BotRpcResponse::GroupSummaries(summaries)) =
            self.bot_rpc(krill_proto::bots::BotRpcRequest::ListGroupSummaries)
        {
            for s in &summaries {
                ctx.update(s.group.id.as_bytes());
                ctx.update(&[0]);
                if let Ok(aud_bytes) = serde_json::to_vec(&s.reply_audience) {
                    ctx.update(&aud_bytes);
                }
                ctx.update(&(s.threads.len() as u64).to_le_bytes());
                if let Some(t) = s.threads.first() {
                    ctx.update(t.thread_id.as_bytes());
                    ctx.update(&t.updated_at_ms.to_le_bytes());
                }
                if let Some(m) = &s.latest_message {
                    ctx.update(m.message_id.as_bytes());
                    ctx.update(&m.created_at_ms.to_le_bytes());
                    ctx.update(&[u8::from(m.in_progress)]);
                    ctx.update(&(m.body.len() as u64).to_le_bytes());
                }
                ctx.update(&(s.active_turns.len() as u64).to_le_bytes());
                for turn in &s.active_turns {
                    ctx.update(turn.bot_id.as_str().as_bytes());
                    ctx.update(turn.message_id.as_bytes());
                    ctx.update(&turn.started_at_ms.to_le_bytes());
                }
            }
        }
        hex(ctx.finish().as_ref()).chars().take(16).collect()
    }

    fn list_hub_attention_and_working_items(
        mgr: &crate::bots::BotsManager,
        ts: u64,
        supports_waiting: bool,
    ) -> io::Result<Vec<krill_proto::bots::BotItem>> {
        let mut items_page = mgr.items().list_items_page_filtered_opts(
            None,
            Some(crate::bots::items::BotItemsStatusFilter::Status(
                krill_proto::bots::BotItemStatus::NeedsYou,
            )),
            false,
            false,
            Some(100),
            None,
            ts,
            false,
        )?;
        let working_page = mgr.items().list_items_page_filtered_opts(
            None,
            Some(crate::bots::items::BotItemsStatusFilter::Status(
                krill_proto::bots::BotItemStatus::Working,
            )),
            false,
            false,
            Some(100),
            None,
            ts,
            false,
        )?;
        items_page.items.extend(working_page.items);
        if !supports_waiting {
            krill_proto::bots::downgrade_items_for_legacy_client(&mut items_page.items);
        }
        Ok(items_page.items)
    }

    fn handle_bots_hub_raw(
        &self,
        limit: Option<usize>,
        capabilities: &[String],
        since: Option<&str>,
    ) -> io::Result<RpcResponse> {
        if capabilities.len() > 32 {
            return Err(invalid());
        }
        let (_, bounded_limit) = parse_bot_page(limit, None)?;
        let since = validate_opt_bot_token(since, 64)?;
        if self.bots_inactive()? {
            return Self::finish_bundle_with_etag(
                json!({
                    "bots": [],
                    "bots_next_cursor": null,
                    "items": [],
                    "requests": [],
                    "statuses": [],
                    "groups": [],
                    "folders": [],
                    "groups_rev": "0",
                    "sessions": [],
                }),
                since.as_deref(),
            )
            .map(RpcResponse::Value);
        }
        let supports_waiting = krill_proto::bots::client_supports_item_waiting(capabilities);
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        mgr.ensure_runtime_rehydrated(&registry);
        let ts = unix_ms();
        let rev = Self::compute_bot_bundle_rev(mgr, &registry, None, None, ts);
        let cache_key = (bounded_limit, supports_waiting);
        {
            let guard = crate::session::lock(&self.bots_hub_cache);
            if let Some(cached) = guard.get(&cache_key)
                && cached.rev == rev
                && cached.next_snooze_ms.is_none_or(|ms| ts < ms)
            {
                return Ok(Self::bundle_response_from_cached(cached, since.as_deref()));
            }
        }

        let all_bots = mgr.store().list_bots()?;
        let bots_next_cursor = (all_bots.len() > bounded_limit).then(|| bounded_limit.to_string());
        let bots_slice: Vec<_> = all_bots.into_iter().take(bounded_limit).collect();

        let hub_items = Self::list_hub_attention_and_working_items(mgr, ts, supports_waiting)?;
        let next_snooze_ms = mgr
            .items()
            .earliest_active_snooze_ms(None, ts)
            .ok()
            .flatten();
        let requests: Vec<_> = mgr
            .store()
            .list_access_requests(None)?
            .into_iter()
            .take(50)
            .collect();
        let statuses = mgr.connector_statuses(None);
        let groups: Vec<_> = mgr.store().list_groups()?.into_iter().take(50).collect();
        let folders: Vec<_> = mgr.store().list_folders().unwrap_or_default();
        let groups_rev = self.compute_groups_rev(mgr.store().root());
        let sessions = mgr
            .runtime()
            .list_sessions_for_store(mgr.store(), &registry, None);

        let data = json!({
            "bots": to_value(bots_slice)?,
            "bots_next_cursor": bots_next_cursor,
            "items": to_value(hub_items)?,
            "requests": to_value(requests)?,
            "statuses": to_value(statuses)?,
            "groups": to_value(groups)?,
            "folders": to_value(folders)?,
            "groups_rev": groups_rev,
            "sessions": to_value(sessions)?,
        });
        let cached = Self::finish_bundle_to_cached(data, rev, next_snooze_ms)?;
        let resp = Self::bundle_response_from_cached(&cached, since.as_deref());
        let mut guard = crate::session::lock(&self.bots_hub_cache);
        if guard.len() >= 8 && !guard.contains_key(&cache_key) {
            guard.clear();
        }
        guard.insert(cache_key, cached);
        Ok(resp)
    }

    fn handle_bots_hub(
        &self,
        limit: Option<usize>,
        capabilities: &[String],
        since: Option<&str>,
    ) -> io::Result<Value> {
        match self.handle_bots_hub_raw(limit, capabilities, since)? {
            RpcResponse::Value(v) => Ok(v),
            RpcResponse::PreSerializedOk(raw) => {
                let parsed: Value = serde_json::from_str(&raw).map_err(io::Error::other)?;
                parsed.get("data").cloned().ok_or_else(invalid)
            }
        }
    }

    fn handle_bots_workspace_raw(
        &self,
        bot_id_raw: &str,
        include_closed: bool,
        include_snoozed: bool,
        include_rail: bool,
        capabilities: &[String],
        since: Option<&str>,
    ) -> io::Result<RpcResponse> {
        if capabilities.len() > 32 {
            return Err(invalid());
        }
        let bot_id = krill_proto::bots::BotId::new(bot_id_raw).map_err(|_| invalid())?;
        let since = validate_opt_bot_token(since, 64)?;
        if self.bots_inactive()? {
            return Self::finish_bundle_with_etag(
                json!({
                    "bot": null,
                    "items": [],
                    "items_next_cursor": null,
                    "statuses": [],
                    "suggestions": [],
                    "offers": [],
                    "requests": [],
                    "events": [],
                    "upcoming": null,
                    "sessions": [],
                }),
                since.as_deref(),
            )
            .map(RpcResponse::Value);
        }
        let supports_waiting = krill_proto::bots::client_supports_item_waiting(capabilities);
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        mgr.ensure_runtime_rehydrated(&registry);
        let ts = unix_ms();
        let rev = Self::compute_bot_bundle_rev(
            mgr,
            &registry,
            (!include_rail).then_some(&bot_id),
            Some(&bot_id),
            ts,
        );
        let cache_key = (
            bot_id.as_str().to_owned(),
            include_closed,
            include_snoozed,
            include_rail,
            supports_waiting,
        );
        {
            let guard = crate::session::lock(&self.bots_workspace_cache);
            if let Some(cached) = guard.get(&cache_key)
                && cached.rev == rev
                && cached.next_snooze_ms.is_none_or(|ms| ts < ms)
            {
                return Ok(Self::bundle_response_from_cached(cached, since.as_deref()));
            }
        }

        let all_bots = mgr.store().list_bots()?;
        let bot = all_bots.iter().find(|b| b.id == bot_id).cloned();

        let mut items_page = mgr.items().list_items_page_filtered_opts(
            Some(&bot_id),
            None,
            include_closed,
            include_snoozed,
            Some(25),
            None,
            ts,
            false,
        )?;
        if !supports_waiting {
            krill_proto::bots::downgrade_items_for_legacy_client(&mut items_page.items);
        }
        let next_snooze_ms = if include_snoozed && !include_rail {
            None
        } else {
            mgr.items()
                .earliest_active_snooze_ms((!include_rail).then_some(&bot_id), ts)
                .ok()
                .flatten()
        };
        let statuses = mgr.connector_statuses(Some(&bot_id));
        let suggestions = if bot.is_some() {
            crate::bots::look_around::list_suggestions(mgr.store(), Some(&bot_id), false)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let offers: Vec<_> = if bot.is_some() {
            mgr.store()
                .list_bot_offers(&bot_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|offer| offer.created.is_none() && !offer.dismissed)
                .collect()
        } else {
            Vec::new()
        };
        let requests: Vec<_> = mgr
            .store()
            .list_access_requests(Some(&bot_id))?
            .into_iter()
            .take(50)
            .collect();
        let upcoming_ts = (ts / 60_000).saturating_mul(60_000);
        let upcoming = bot
            .as_ref()
            .map(|b| mgr.bot_upcoming_for(&registry, b, upcoming_ts));
        let sessions = mgr.runtime().list_sessions_for_store(
            mgr.store(),
            &registry,
            (!include_rail).then_some(&bot_id),
        );

        let events = if bot.is_some() {
            mgr.store().get_events(&bot_id).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut data = json!({
            "bot": bot.as_ref().map(serde_json::to_value).transpose().map_err(|_| invalid())?,
            "items": to_value(items_page.items)?,
            "items_next_cursor": items_page.next_cursor,
            "statuses": to_value(statuses)?,
            "suggestions": to_value(suggestions)?,
            "offers": to_value(offers)?,
            "requests": to_value(requests)?,
            "events": to_value(events)?,
            "upcoming": upcoming.as_ref().map(serde_json::to_value).transpose().map_err(|_| invalid())?,
            "sessions": to_value(sessions)?,
        });
        if include_rail && let Some(obj) = data.as_object_mut() {
            let rail_items = Self::list_hub_attention_and_working_items(mgr, ts, supports_waiting)?;
            let all_requests: Vec<_> = mgr
                .store()
                .list_access_requests(None)?
                .into_iter()
                .take(50)
                .collect();
            let all_statuses = mgr.connector_statuses(None);
            let groups: Vec<_> = mgr.store().list_groups()?.into_iter().take(50).collect();
            let folders: Vec<_> = mgr.store().list_folders().unwrap_or_default();
            let rail_bots: Vec<_> = all_bots.into_iter().take(100).collect();
            obj.insert("bots".into(), to_value(rail_bots)?);
            obj.insert("all_items".into(), to_value(rail_items)?);
            obj.insert("all_requests".into(), to_value(all_requests)?);
            obj.insert("all_statuses".into(), to_value(all_statuses)?);
            obj.insert("groups".into(), to_value(groups)?);
            obj.insert("folders".into(), to_value(folders)?);
        }
        let cached = Self::finish_bundle_to_cached(data, rev, next_snooze_ms)?;
        let resp = Self::bundle_response_from_cached(&cached, since.as_deref());
        let mut guard = crate::session::lock(&self.bots_workspace_cache);
        if guard.len() >= 16 && !guard.contains_key(&cache_key) {
            guard.clear();
        }
        guard.insert(cache_key, cached);
        Ok(resp)
    }

    fn handle_bots_workspace(
        &self,
        bot_id_raw: &str,
        include_closed: bool,
        include_snoozed: bool,
        include_rail: bool,
        capabilities: &[String],
        since: Option<&str>,
    ) -> io::Result<Value> {
        match self.handle_bots_workspace_raw(
            bot_id_raw,
            include_closed,
            include_snoozed,
            include_rail,
            capabilities,
            since,
        )? {
            RpcResponse::Value(v) => Ok(v),
            RpcResponse::PreSerializedOk(raw) => {
                let parsed: Value = serde_json::from_str(&raw).map_err(io::Error::other)?;
                parsed.get("data").cloned().ok_or_else(invalid)
            }
        }
    }

    #[expect(clippy::too_many_arguments, reason = "composite mobile todo RPC")]
    fn handle_bots_todo(
        &self,
        status: Option<&str>,
        include_closed: bool,
        include_snoozed: bool,
        limit: Option<u32>,
        cursor: Option<&str>,
        capabilities: &[String],
        since: Option<&str>,
    ) -> io::Result<Value> {
        if capabilities.len() > 32 {
            return Err(invalid());
        }
        let status_filter = match status.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                Some(crate::bots::items::BotItemsStatusFilter::parse(raw).ok_or_else(invalid)?)
            }
            None => None,
        };
        let bounded_limit = match limit {
            Some(0) => return Err(invalid()),
            Some(n) => n.min(u32::try_from(BOT_PAGE_MAX_LIMIT).unwrap_or(100)),
            None => 25,
        };
        let validated_cursor = validate_opt_bot_token(cursor, 128)?;
        let since = validate_opt_bot_token(since, 64)?;
        if self.bots_inactive()? {
            return Self::finish_bundle_with_etag(
                json!({
                    "bots": [],
                    "items": [],
                    "items_next_cursor": null,
                    "requests": [],
                    "suggestions": [],
                    "failed_automations": [],
                }),
                since.as_deref(),
            );
        }
        let supports_waiting = krill_proto::bots::client_supports_item_waiting(capabilities);
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        let ts = unix_ms();

        let all_bots: Vec<_> = mgr.store().list_bots()?.into_iter().take(100).collect();
        let mut items_page = mgr.items().list_items_page_filtered_opts(
            None,
            status_filter,
            include_closed,
            include_snoozed,
            Some(bounded_limit),
            validated_cursor.as_deref(),
            ts,
            false,
        )?;
        if !supports_waiting {
            krill_proto::bots::downgrade_items_for_legacy_client(&mut items_page.items);
        }
        let requests: Vec<_> = mgr
            .store()
            .list_access_requests(None)?
            .into_iter()
            .take(50)
            .collect();
        let suggestions = crate::bots::look_around::list_suggestions(mgr.store(), None, false)
            .unwrap_or_default();
        let mut failed_automations = Vec::new();
        for bot in all_bots.iter().filter(|b| !b.schedules.is_empty()).take(16) {
            let up = mgr.bot_upcoming_for(&registry, bot, ts);
            for run in up.schedules {
                if run.last_refusal.is_some() || run.last_error.is_some() {
                    let name = bot
                        .schedules
                        .iter()
                        .find(|s| s.id == run.id)
                        .map_or_else(|| run.id.clone(), |s| s.name.clone());
                    failed_automations.push(json!({
                        "bot_id": bot.id.as_str(),
                        "schedule_id": run.id,
                        "title": name,
                        "last_error": run.last_error,
                        "last_refusal": run.last_refusal,
                    }));
                }
            }
        }
        Self::finish_bundle_with_etag(
            json!({
                "bots": to_value(all_bots)?,
                "items": to_value(items_page.items)?,
                "items_next_cursor": items_page.next_cursor,
                "requests": to_value(requests)?,
                "suggestions": to_value(suggestions)?,
                "failed_automations": failed_automations,
            }),
            since.as_deref(),
        )
    }
    fn bots_inactive(&self) -> io::Result<bool> {
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        if registry.bots_if_initialized().is_some() {
            return Ok(false);
        }
        Ok(self
            .dir
            .as_deref()
            .is_none_or(|dir| !crate::bots::store::BotStore::index_exists_at(dir)))
    }
    fn bot_rpc(
        &self,
        req: krill_proto::bots::BotRpcRequest,
    ) -> io::Result<krill_proto::bots::BotRpcResponse> {
        const MISSING_BOT_TTL: Duration = Duration::from_secs(30);
        const MISSING_BOT_CAP: usize = 128;

        let get_bot_id = match &req {
            krill_proto::bots::BotRpcRequest::GetBot { bot_id } => Some(bot_id.as_str().to_owned()),
            _ => None,
        };
        if let Some(ref bid) = get_bot_id {
            let guard = crate::session::lock(&self.missing_bots);
            if guard
                .get(bid)
                .is_some_and(|at| at.elapsed() < MISSING_BOT_TTL)
            {
                return Err(io::Error::other(format!("bot not found: {bid}")));
            }
        }
        let deleted_bot_id = match &req {
            krill_proto::bots::BotRpcRequest::DeleteBot { bot_id, .. } => {
                Some(bot_id.as_str().to_owned())
            }
            _ => None,
        };
        let may_create_bots = matches!(
            req,
            krill_proto::bots::BotRpcRequest::CreateBot(_)
                | krill_proto::bots::BotRpcRequest::CreateBotV2(_)
                | krill_proto::bots::BotRpcRequest::ImportBotZip { .. }
                | krill_proto::bots::BotRpcRequest::ImportBotZipV2 { .. }
                | krill_proto::bots::BotRpcRequest::ImportExternalBots { .. }
                | krill_proto::bots::BotRpcRequest::ImportExternalBotCopy { .. }
        );
        let mutates = !req.is_read_only()
            && !matches!(
                req,
                krill_proto::bots::BotRpcRequest::ListAccessRequests { .. }
            );
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        match mgr.handle_rpc(&registry, req) {
            krill_proto::bots::BotRpcResponse::Error(msg) => {
                if let Some(bid) = get_bot_id
                    && msg.starts_with("bot not found")
                {
                    let mut guard = crate::session::lock(&self.missing_bots);
                    if guard.len() >= MISSING_BOT_CAP {
                        guard.retain(|_, at| at.elapsed() < MISSING_BOT_TTL);
                        if guard.len() >= MISSING_BOT_CAP
                            && let Some(oldest) = guard
                                .iter()
                                .min_by_key(|(_, at)| **at)
                                .map(|(k, _)| k.clone())
                        {
                            guard.remove(&oldest);
                        }
                    }
                    guard.insert(bid, Instant::now());
                }
                Err(io::Error::other(msg))
            }
            krill_proto::bots::BotRpcResponse::SessionRefused(refusal) => {
                Err(io::Error::other(BotRefusedIoError(*refusal)))
            }
            resp => {
                if let Some(bid) = deleted_bot_id {
                    crate::session::lock(&self.missing_bots).insert(bid, Instant::now());
                } else if may_create_bots {
                    crate::session::lock(&self.missing_bots).clear();
                } else if let Some(bid) = get_bot_id {
                    crate::session::lock(&self.missing_bots).remove(&bid);
                }
                if mutates {
                    *crate::session::lock(&self.snapshot_cache) = None;
                    crate::session::lock(&self.bots_hub_cache).clear();
                    crate::session::lock(&self.bots_workspace_cache).clear();
                }
                Ok(resp)
            }
        }
    }
    fn drop_dirs(&self) -> io::Result<(&Path, &Path)> {
        Ok((
            self.dir.as_deref().ok_or_else(invalid)?,
            self.drop_inbox.as_deref().ok_or_else(invalid)?,
        ))
    }
    fn session_bracketed_paste(&self, session: u64) -> bool {
        self.registry
            .upgrade()
            .is_some_and(|reg| reg.session_bracketed_paste(SessionId(session)))
    }
    fn ensure_not_agy_auth_screen(&self, session: u64) -> io::Result<()> {
        if let Some(reg) = self.registry.upgrade()
            && let Some(screen) = reg.session_capture(SessionId(session))
            && krill_proto::screen::agy::auth_login_screen(&screen)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Antigravity session requires sign-in (auth_required).",
            ));
        }
        Ok(())
    }

    fn send_prompt(&self, session: u64, text: &str) -> io::Result<()> {
        self.ensure_not_agy_auth_screen(session)?;
        if text.is_empty() {
            return self.input(session, b"\r".to_vec());
        }
        let bracketed = self.session_bracketed_paste(session) || text.contains(['\n', '\r']);
        let payload = if bracketed {
            format_bracketed_paste(text)
        } else {
            sanitize_plain_input(text)
        };
        if payload.len() > krill_proto::input::MAX_INPUT {
            return Err(invalid());
        }
        if let Some(reg) = self.registry.upgrade()
            && let Some(tap) = reg.session_tap(SessionId(session))
        {
            let sid = SessionId(session);
            let _composer_turn = tap.lock_composer_turn();
            if krill_proto::screen::agy::auth_login_screen(&tap.capture().0) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Antigravity session requires sign-in (auth_required).",
                ));
            }
            let agent = reg
                .mobile_session_status_nonblocking(sid)
                .map(|s| s.agent)
                .filter(|a| !a.is_empty())
                .or_else(|| reg.session_agent_profile(sid))
                .unwrap_or_default();
            let canonical = krill_proto::agent::canonical_id(&agent);
            let canonical_opt = (!canonical.is_empty()).then_some(canonical);
            crate::registry::prompt_delivery::clear_orphaned_control_command_if_present(
                &tap,
                canonical_opt,
            )?;
            let should_confirm = !text.trim().is_empty()
                && !text.trim_start().starts_with('/')
                && crate::registry::prompt_delivery::has_structured_composer(canonical);
            let was_already_working = should_confirm && reg.agent_working(sid);
            let agy_baseline = if should_confirm && canonical == "agy" {
                krill_proto::screen::agy::count_queued_matches(&tap.capture().0, text).count
            } else {
                0
            };
            let before_end = tap.pulse().end;
            if !payload.is_empty() {
                tap.write_input(&payload, None)?;
                crate::registry::Registry::wait_for_paste_submit_settle(&tap, before_end);
            }
            tap.write_input(b"\r", None)?;
            if should_confirm {
                let after_ns = tap.last_input_ns();
                let _ = crate::registry::prompt_delivery::confirm_submit_or_nudge_with_working(
                    &tap,
                    Some(canonical),
                    text,
                    after_ns,
                    agy_baseline,
                    was_already_working,
                    &|| reg.agent_working(sid),
                );
            }
            let trimmed = text.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('/') {
                reg.agent_control().clear_rate_limited(sid);
            }
            return Ok(());
        }
        let delay = if bracketed {
            krill_proto::input::PASTE_SUBMIT_DELAY
        } else {
            Duration::from_millis(60)
        };
        self.input_paced(session, &[payload, b"\r".to_vec()], delay)
    }

    fn promote_agy_steer_if_queued(&self, session: u64, combined: &str, baseline: usize) {
        let Some(reg) = self.registry.upgrade() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if let Some(screen) = reg.session_capture(SessionId(session)) {
                if krill_proto::screen::agy::auth_login_screen(&screen) {
                    return;
                }
                if let Some(qm) = krill_proto::screen::agy::queued_submission_confirmed(
                    &screen, combined, baseline,
                ) {
                    if qm.send_immediately_hint {
                        self.input(
                            session,
                            krill_proto::screen::agy::SEND_IMMEDIATELY_KEY.to_vec(),
                        )
                        .ok();
                    }
                    return;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn chat_composer_status(&self, session: u64) -> io::Result<Value> {
        let mut value = self.composer_status(session)?;
        if let Some(registry) = self.registry.upgrade()
            && let Some(obj) = value.as_object_mut()
        {
            let id = SessionId(session);
            let is_working = registry
                .mobile_session_status_nonblocking(id)
                .is_some_and(|status| status.state == control::AgentState::Working)
                || registry
                    .bots_if_configured()
                    .is_some_and(|bots| bots.is_session_busy_for_control(&registry, id));
            let rate_limited = !is_working && registry.agent_control().is_rate_limited(id);
            obj.insert("rate_limited".into(), Value::Bool(rate_limited));
            let live_prompt = registry
                .mobile_session_status_nonblocking(id)
                .filter(|status| {
                    matches!(
                        status.state,
                        control::AgentState::Waiting | control::AgentState::Blocked
                    )
                })
                .and_then(|_| registry.session_capture(id))
                .and_then(|screen| krill_proto::screen::prompt::detect(&screen.rows))
                .and_then(|prompt| serde_json::to_value(prompt).ok());
            obj.insert("live_prompt".into(), live_prompt.unwrap_or(Value::Null));
        }
        Ok(value)
    }

    fn live_prompt_reply(
        &self,
        session: u64,
        expected_prompt: &str,
        yes: Option<bool>,
        choice: Option<usize>,
        multi_selected: Option<Vec<usize>>,
        custom_text: Option<String>,
    ) -> io::Result<Value> {
        let expected = expected_prompt.trim();
        if expected.chars().count() < 3 || expected.len() > 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected prompt text is required.",
            ));
        }
        let registry = self.registry.upgrade().ok_or_else(|| {
            io::Error::other("Confirm in Term — live session verification is unavailable.")
        })?;
        let id = SessionId(session);
        let status = registry
            .mobile_session_status_nonblocking(id)
            .ok_or_else(|| io::Error::other("Session is no longer active."))?;
        if status.state == control::AgentState::Exited
            || registry.agent_control().account_binding_retiring(id)
        {
            return Err(io::Error::other("Session is no longer active."));
        }
        let screen = registry
            .session_capture(id)
            .ok_or_else(|| io::Error::other("Live terminal screen is unavailable."))?;
        if krill_proto::screen::agy::auth_login_screen(&screen) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Antigravity session requires sign-in (auth_required).",
            ));
        }
        let waiting_or_blocked = matches!(
            status.state,
            control::AgentState::Waiting | control::AgentState::Blocked
        );
        if !waiting_or_blocked
            && (expected.chars().count() < 8
                || krill_proto::screen::prompt::detect(&screen.rows).is_none())
        {
            return Err(io::Error::other(
                "Wait for an active prompt before replying.",
            ));
        }
        let reply = if let Some(text) = custom_text {
            let option_index = match choice {
                Some(idx) => idx,
                None => match krill_proto::screen::prompt::detect(&screen.rows) {
                    Some(krill_proto::screen::prompt::PromptKind::NumberedMenu {
                        options, ..
                    }) => options.iter().position(|o| o.is_other).ok_or_else(|| {
                        io::Error::other("No custom input option is visible on screen.")
                    })?,
                    _ => {
                        return Err(io::Error::other(
                            "No custom input option is visible on screen.",
                        ));
                    }
                },
            };
            krill_proto::screen::prompt::PromptReply::Other { option_index, text }
        } else if let Some(yes) = yes {
            krill_proto::screen::prompt::PromptReply::YesNo(yes)
        } else if let Some(selected) = multi_selected {
            krill_proto::screen::prompt::PromptReply::MultiSelect(selected)
        } else if let Some(idx) = choice {
            krill_proto::screen::prompt::PromptReply::Choice(idx)
        } else {
            return Err(invalid());
        };
        let bracketed = registry.session_bracketed_paste(id);
        let steps =
            krill_proto::screen::prompt::verify_and_plan(&screen.rows, expected, &reply, bracketed)
                .map_err(|_| io::Error::other("Live screen prompt changed; confirm in Term."))?;
        self.input_paced(session, &steps, Duration::from_millis(40))?;
        Ok(json!({"sent":true}))
    }
    fn wire(&self) -> io::Result<Wire> {
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let hello = self.hello.clone();
        let (mut socket, server) = krill_proto::os::socket_pair()?;
        socket.set_read_timeout(Some(Duration::from_secs(20)))?;
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
        let worker = thread::Builder::new()
            .name("mobile-rpc".into())
            .stack_size(super::gateway::RPC_STACK)
            .spawn(move || {
                crate::alloc::mobile_thread().ok();
                let out = registry.serve_mobile(server, &hello).ok();
                crate::alloc::purge();
                out
            })?;
        let mut wire = Wire {
            socket: socket.try_clone()?,
            worker: Some(worker),
        };
        let (kind, body) = ipc::read_frame(&mut socket)?.ok_or_else(invalid)?;
        ServerHello::decode(kind, &body)?;
        socket.write_all(
            &krill_proto::daemon::client_hello(ClientRole::App, "mobile-pwa").encode()?,
        )?;
        // wire는 위 clone과 같은 스트림이며 Drop에서 반드시 양쪽 작업을 끝낸다.
        std::mem::swap(&mut wire.socket, &mut socket);
        Ok(wire)
    }
    #[cfg(all(test, unix))]
    pub(super) fn poll_chat_for_feed(
        &self,
        session: u64,
        offset: u64,
    ) -> io::Result<feed::ChatFeedPoll> {
        self.poll_chat_for_feed_with_state(session, offset, None)
    }

    #[cfg(test)]
    pub(super) fn poll_chat_for_feed_with_state(
        &self,
        session: u64,
        offset: u64,
        prev_live_state_fp: Option<u64>,
    ) -> io::Result<feed::ChatFeedPoll> {
        self.poll_chat_for_feed_full(session, offset, prev_live_state_fp, 0, None)
    }

    pub(super) fn poll_chat_for_feed_full(
        &self,
        session: u64,
        offset: u64,
        prev_live_state_fp: Option<u64>,
        prev_translator_version: u64,
        pending_reasoning: Option<&feed::PendingReasoningEnvelope>,
    ) -> io::Result<feed::ChatFeedPoll> {
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let sid = SessionId(session);
        let tr_ver_before = registry.thinking_translator().version();
        let (snapshot, origins, journal_rec) =
            registry.chat_poll_with_journal_and_origins(sid, offset);
        let next_offset = snapshot.next_offset;
        let watch_path = (!snapshot.transcript_path.is_empty())
            .then(|| PathBuf::from(&snapshot.transcript_path));
        let bot_decor =
            collect_bot_chat_decor(&registry, sid, KnownJournal::Loaded(journal_rec.as_ref()));
        let live_state_fp = bot_decor
            .as_ref()
            .and_then(|(_, _, jm)| jm.as_ref().map(JournalChatLiveDecor::fingerprint));
        let live_state_changed = live_state_fp != prev_live_state_fp
            && (live_state_fp.is_some() || prev_live_state_fp.is_some());
        let cur_translator_version = registry.thinking_translator().version();

        if !snapshot.reset
            && snapshot.items.is_empty()
            && next_offset == offset
            && !live_state_changed
        {
            if let Some(env) = pending_reasoning
                && !env.items.is_empty()
                && cur_translator_version != prev_translator_version
            {
                let now = Instant::now();
                let mut patched_items: Vec<Value> = Vec::new();
                let mut patch_page_start: Option<u64> = None;
                let mut remaining_items: Vec<feed::PendingReasoningItem> = Vec::new();
                for item in &env.items {
                    if now.saturating_duration_since(item.enqueued_at)
                        >= feed::PENDING_REASONING_TTL
                    {
                        continue;
                    }
                    if let Some(translated) = registry
                        .thinking_translator()
                        .translate_cached_only(&item.text)
                    {
                        if let Some(existing_start) = patch_page_start
                            && existing_start != item.orig_page_start
                        {
                            // Keep items from a different page_start for the next immediate tick
                            // so every patched item preserves its exact `_pageStart` in chat.js.
                            remaining_items.push(item.clone());
                            continue;
                        }
                        patch_page_start = Some(item.orig_page_start);
                        let mut patched = item.item_json.clone();
                        if let Some(obj) = patched.as_object_mut() {
                            obj.insert("translated_text".into(), translated.into());
                        }
                        patched_items.push(patched);
                    } else {
                        remaining_items.push(item.clone());
                    }
                }
                let has_more_ready = !remaining_items.is_empty() && !patched_items.is_empty();
                let next_pending =
                    (!remaining_items.is_empty()).then(|| feed::PendingReasoningEnvelope {
                        agent: env.agent.clone(),
                        session_id: env.session_id.clone(),
                        transcript_path: env.transcript_path.clone(),
                        generation: env.generation.clone(),
                        translator_version: cur_translator_version,
                        items: remaining_items,
                    });
                if let Some(page_start) = patch_page_start
                    && !patched_items.is_empty()
                {
                    let mut delta = json!({
                        "agent": env.agent,
                        "session_id": env.session_id,
                        "transcript_path": env.transcript_path,
                        "generation": env.generation,
                        "bound": true,
                        "reset": false,
                        "page_start": page_start.min(offset),
                        "next_offset": offset,
                        "reply_mode": "review_in_term",
                        "items": patched_items,
                    });
                    decorate_chat_page_with(
                        &registry,
                        sid,
                        &mut delta,
                        Vec::new(),
                        false,
                        journal_rec.as_ref(),
                        PrecomputedBotDecor::Ready(bot_decor.as_ref()),
                    );
                    return Ok(feed::ChatFeedPoll {
                        delta: Some(delta),
                        next_offset: offset,
                        watch_path,
                        live_state_fp,
                        translator_version: if has_more_ready {
                            prev_translator_version
                        } else {
                            cur_translator_version
                        },
                        pending_reasoning: next_pending,
                        replaced_pending_reasoning: true,
                        rearm_translation_check: has_more_ready,
                    });
                }
                return Ok(feed::ChatFeedPoll {
                    delta: None,
                    next_offset,
                    watch_path,
                    live_state_fp,
                    translator_version: cur_translator_version,
                    pending_reasoning: next_pending,
                    replaced_pending_reasoning: true,
                    rearm_translation_check: false,
                });
            }
            return Ok(feed::ChatFeedPoll {
                delta: None,
                next_offset,
                watch_path,
                live_state_fp,
                translator_version: cur_translator_version,
                pending_reasoning: None,
                replaced_pending_reasoning: false,
                rearm_translation_check: false,
            });
        }
        let is_bot_session = bot_decor.is_some();
        let (mut delta, item_starts) =
            chat_page_value_for_with_origins(snapshot, offset, is_bot_session, Some(&origins))?;
        decorate_chat_page_with(
            &registry,
            sid,
            &mut delta,
            item_starts,
            true,
            journal_rec.as_ref(),
            PrecomputedBotDecor::Ready(bot_decor.as_ref()),
        );
        let new_pending = extract_pending_reasoning_envelope(&registry, &delta, tr_ver_before);
        let has_pending_translation_ready = pending_reasoning.is_some_and(|env| {
            !env.items.is_empty() && cur_translator_version != prev_translator_version
        });
        Ok(feed::ChatFeedPoll {
            delta: Some(delta),
            next_offset,
            watch_path,
            live_state_fp,
            translator_version: if has_pending_translation_ready {
                prev_translator_version
            } else {
                cur_translator_version
            },
            pending_reasoning: new_pending,
            replaced_pending_reasoning: false,
            rearm_translation_check: has_pending_translation_ready,
        })
    }
    fn control(&self, request: &Request) -> io::Result<Reply> {
        Ok(self
            .registry
            .upgrade()
            .ok_or_else(invalid)?
            .handle_control_mobile(request.clone()))
    }
    fn accounts(&self, request: &UsageRequest) -> io::Result<krill_proto::usage::AccountsSnapshot> {
        match self
            .registry
            .upgrade()
            .ok_or_else(invalid)?
            .handle_usage_mobile(request.clone())
        {
            UsageReply::Accounts(data) => Ok(data),
            UsageReply::Failed(e) => Err(io::Error::other(e.to_string())),
            _ => Err(invalid()),
        }
    }
    fn input(&self, session: u64, bytes: Vec<u8>) -> io::Result<()> {
        if let Some(reg) = self.registry.upgrade()
            && let Some(tap) = reg.session_tap(SessionId(session))
        {
            return tap.write_input(&bytes, None);
        }
        self.input_paced(session, &[bytes], Duration::ZERO)
    }
    fn input_paced(&self, session: u64, chunks: &[Vec<u8>], delay: Duration) -> io::Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        let mut wire = self.wire()?;
        wire.socket.write_all(
            &Attach {
                session: SessionId(session),
                // 입력 전용 attach는 로그를 재생하지 않는다. 범위 밖 seq는 현재 끝으로 이동한다.
                stream: Stream::Raw {
                    from: Seq(u64::MAX),
                },
            }
            .encode()?,
        )?;
        loop {
            let (kind, _) = ipc::read_frame(&mut wire.socket)?.ok_or_else(invalid)?;
            if kind == krill_proto::screen::kind::ATTACHED {
                break;
            }
            if kind == krill_proto::screen::kind::REFUSED {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        for (idx, bytes) in chunks.iter().enumerate() {
            if idx > 0 && !delay.is_zero() {
                thread::sleep(delay);
            }
            let input_id = u64::try_from(idx).unwrap_or(0).saturating_add(1);
            wire.socket.write_all(
                &Input {
                    id: InputId(input_id),
                    bytes: bytes.clone(),
                }
                .encode()?,
            )?;
            loop {
                let (kind, body) = ipc::read_frame(&mut wire.socket)?.ok_or_else(invalid)?;
                if kind == krill_proto::input::kind::INPUT_ACK {
                    let ack = InputAck::decode(kind, &body)?;
                    if ack.result != InputResult::Applied {
                        return Err(io::Error::other("input rejected"));
                    }
                    break;
                }
            }
        }
        Ok(())
    }
    fn cwd(&self, session: u64) -> io::Result<PathBuf> {
        self.registry
            .upgrade()
            .ok_or_else(invalid)?
            .mobile_session_cwd(SessionId(session))
    }
    fn save_quick_commands(&self, commands: Vec<QuickCommandEntry>) -> io::Result<Value> {
        if commands.len() > 128 {
            return Err(invalid());
        }
        let normalized: Vec<_> = commands.into_iter().map(normalize_quick_command).collect();
        for entry in &normalized {
            if entry.name.is_empty()
                || entry.name.chars().count() > 120
                || entry.name.len() > 480
                || entry.name.chars().any(char::is_control)
                || entry.text.trim().is_empty()
                || entry.text.len() > 16 * 1024
                || entry
                    .text
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t')
            {
                return Err(invalid());
            }
        }
        let _guard = crate::session::lock(&self.settings_lock);
        let dir = self.dir.as_deref().ok_or_else(invalid)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let path = dir.join("settings.toml");
        let _document_lock = krill_proto::config_document::lock_toml(&path)?;
        let content = krill_proto::config_document::save_toml(
            &path,
            &QuickCommandsFile {
                quick_commands: normalized.clone(),
            },
        )
        .map_err(io::Error::other)?;
        let tmp = dir.join(format!(".settings.{}.tmp", hex(&random()?)));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &path)
        })();
        if let Err(error) = result {
            fs::remove_file(&tmp).ok();
            return Err(error);
        }
        *crate::session::lock(&self.snapshot_cache) = None;
        Ok(json!({"quick_commands":normalized}))
    }

    fn effective_revision(&self, registry: &Registry) -> u64 {
        registry.dashboard_revision()
            ^ self
                .git_revision
                .load(Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ self
                .repo_icons
                .revision()
                .wrapping_mul(0x517C_C1B7_2722_0A95)
    }

    #[cfg(test)]
    fn snapshot_since(&self, since: Option<&str>) -> io::Result<Value> {
        self.snapshot_versioned(since).map(|(value, _)| value)
    }

    fn snapshot_versioned(&self, since: Option<&str>) -> io::Result<(Value, u64)> {
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        // This mutex is a snapshot-only singleflight, independent of registry/session IO.
        let mut cached = crate::session::lock(&self.snapshot_cache);
        let revision = self.effective_revision(&registry);
        let voice_available = self.voice_service().cached_is_ready();
        if let Some(snapshot) = cached.as_ref()
            && snapshot.revision == revision
            && snapshot.voice_available == voice_available
            && snapshot.at.elapsed() < GIT_TTL
            && snapshot.stamps == file_stamps(&snapshot.paths)
        {
            return Ok(if since == Some(snapshot.etag.as_str()) {
                (json!({"unchanged":true,"etag":snapshot.etag}), snapshot.rev)
            } else {
                (snapshot.data.clone(), snapshot.rev)
            });
        }
        // Drop stale terminal bodies before rebuilding (including a viewport clear).
        *cached = None;
        let base_paths = self.snapshot_paths(&Value::Null);
        let before = file_stamps(&base_paths);
        let mut catalog_used = None;
        let mut data = self.snapshot_with_voice(&mut catalog_used, voice_available)?;
        let rev = self.snapshot_rev.fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = serde_json::to_vec(&data).map_err(io::Error::other)?;
        let etag: String = hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref())
            .chars()
            .take(16)
            .collect();
        drop(bytes);
        if let Some(object) = data.as_object_mut() {
            object.insert("etag".into(), etag.clone().into());
        }
        // Validate the dependency identity actually used by this body. A newer
        // catalog or a fresh post-build stamp cannot authenticate an older body.
        if let Some((paths, stamps)) = self.snapshot_dependencies(&data, catalog_used.as_ref())
            && before == file_stamps(&base_paths)
        {
            *cached = Some(DashboardSnapshot {
                revision,
                voice_available,
                paths,
                stamps,
                at: Instant::now(),
                data: data.clone(),
                etag: etag.clone(),
                rev,
            });
        }
        Ok(if since == Some(etag.as_str()) {
            (json!({"unchanged":true,"etag":etag}), rev)
        } else {
            (data, rev)
        })
    }

    fn snapshot_dependencies(
        &self,
        data: &Value,
        used: Option<&Arc<super::workspaces::Catalog>>,
    ) -> Option<SnapshotDependencies> {
        let used = used?;
        let (catalog_paths, catalog_stamps) = crate::session::lock(&self.catalog_cache)
            .as_ref()
            .filter(|cached| Arc::ptr_eq(&cached.catalog, used))
            .map(|cached| (cached.paths.clone(), cached.stamps.clone()))?;
        let mut paths = self.snapshot_paths(data);
        paths.extend(catalog_paths);
        let stamps = file_stamps(&paths);
        stamps.ends_with(&catalog_stamps).then_some((paths, stamps))
    }

    fn snapshot_paths(&self, data: &Value) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(dir) = &self.dir {
            for name in [
                "projects.toml",
                "settings.toml",
                crate::thinking_translate::UI_PREFS_FILE,
                "sidebar.bin",
                "worktree-comments.toml",
                "session-titles.json",
                "orchestration.json",
                "agents.toml",
                "agent-launches",
                "bots",
            ] {
                paths.push(dir.join(name));
            }
            for name in BOT_STATE_FILES {
                paths.push(dir.join("bots").join(name));
            }
            // Use the actual signed rules names as well as user/profile metadata.
            paths.push(dir.join(krill_proto::agent::rules::PUBLIC_KEY_FILE_NAME));
            paths.push(dir.join(krill_proto::agent::rules::RULES_FILE_NAME));
            if let Some(sessions) = data.get("sessions").and_then(Value::as_array) {
                for id in sessions
                    .iter()
                    .filter_map(|session| session.get("id").and_then(Value::as_u64))
                {
                    paths.push(dir.join("agent-launches").join(format!("{id}.json")));
                }
            }
        }
        paths
    }

    fn catalog(
        &self,
        repositories: &[control::RepositoryTrees],
    ) -> Arc<super::workspaces::Catalog> {
        let mut cached = crate::session::lock(&self.catalog_cache);
        if let Some(old) = cached.as_ref()
            && old.repositories == repositories
            && old.at.elapsed() < GIT_TTL
            && old.stamps == file_stamps(&old.paths)
        {
            return Arc::clone(&old.catalog);
        }
        *cached = None;
        let mut paths = self.snapshot_paths(&Value::Null);
        for tree in repositories.iter().flat_map(|repo| &repo.worktrees) {
            let tree = PathBuf::from(std::ffi::OsString::from_vec(tree.clone()));
            let dot = tree.join(".git");
            paths.push(dot.clone());
            let git = if dot.is_dir() {
                dot
            } else {
                fs::read_to_string(&dot)
                    .ok()
                    .and_then(|text| {
                        text.strip_prefix("gitdir:")
                            .map(|git| tree.join(git.trim()))
                    })
                    .unwrap_or(dot)
            };
            paths.push(git.join("HEAD"));
            paths.push(git.join("commondir"));
        }
        let before = file_stamps(&paths);
        let catalog = Arc::new(super::workspaces::Catalog::load(
            self.dir.as_deref(),
            repositories,
        ));
        if before == file_stamps(&paths) {
            *cached = Some(CatalogSnapshot {
                repositories: repositories.to_vec(),
                paths,
                stamps: before,
                at: Instant::now(),
                catalog: Arc::clone(&catalog),
            });
        }
        catalog
    }

    #[cfg(test)]
    fn snapshot(
        &self,
        catalog_used: &mut Option<Arc<super::workspaces::Catalog>>,
    ) -> io::Result<Value> {
        let voice_available = self.voice_service().cached_is_ready();
        self.snapshot_with_voice(catalog_used, voice_available)
    }

    fn snapshot_with_voice(
        &self,
        catalog_used: &mut Option<Arc<super::workspaces::Catalog>>,
        voice_available: bool,
    ) -> io::Result<Value> {
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let dashboard = registry.mobile_dashboard_inputs_swr()?;
        let catalog = self.catalog(&dashboard.repositories);
        *catalog_used = Some(Arc::clone(&catalog));
        let mut sessions = dashboard.sessions;
        let truncated = sessions.len() > 64;
        if truncated {
            let bot_session_ids: HashSet<SessionId> = registry
                .bots_if_configured()
                .map(|mgr| {
                    mgr.ensure_runtime_rehydrated(&registry);
                    mgr.runtime()
                        .list_sessions(&registry, None)
                        .into_iter()
                        .map(|s| s.session_id)
                        .collect()
                })
                .unwrap_or_default();
            prioritize_snapshot_sessions(&mut sessions, &bot_session_ids);
        }
        let rows: Vec<_> = sessions
            .into_iter()
            .take(64)
            .map(|row| {
                let group = session_group(row.info.session, &row.cwd, &catalog.repositories);
                (row.info, row.cwd, row.status, group)
            })
            .collect();
        let git = self.git_summaries_swr(
            rows.iter()
                .filter_map(|(_, cwd, _, group)| git_cwd(cwd, group)),
        );
        let mut cards = Vec::new();
        let mut workspace_titles = std::collections::BTreeMap::new();
        let launch_metadata = registry.agent_control();
        let loaded_agents = launch_metadata.agents().ok();
        let agents_value = format_agents_json(loaded_agents.as_ref());
        let agent_profiles = loaded_agents.unwrap_or_default();
        // 데스크톱 스마트 정렬과 같은 워크트리 순위(승인대기 0 → 작업 중 2 → 완료 3 → 유휴 4).
        let mut ranks: std::collections::BTreeMap<PathBuf, u8> = std::collections::BTreeMap::new();
        // 데스크톱 "잠든 작업 공간 숨기기"의 깨어 있음 판정: 작업 중·대기·완료이거나 에이전트가 살아 있는 세션.
        let mut awake = std::collections::BTreeSet::new();
        for (_, _, status, group) in &rows {
            let Some(path) = group.path.as_deref() else {
                continue;
            };
            if matches!(
                status.state,
                control::AgentState::Working
                    | control::AgentState::Waiting
                    | control::AgentState::Blocked
                    | control::AgentState::Done
            ) || !status.agent.is_empty() && status.state != control::AgentState::Exited
            {
                awake.insert(PathBuf::from(path));
            }
            let rank = match status.state {
                control::AgentState::Waiting | control::AgentState::Blocked => 0,
                control::AgentState::Working => 2,
                control::AgentState::Done => 3,
                _ => 4,
            };
            ranks
                .entry(PathBuf::from(path))
                .and_modify(|r| *r = (*r).min(rank))
                .or_insert(rank);
        }
        let auto_titles = self
            .dir
            .as_deref()
            .map(krill_proto::git::load_session_auto_titles)
            .unwrap_or_default();
        for (info, cwd_bytes, state, group) in rows {
            let stored_launch = launch_metadata.stored(info.session).ok().flatten();
            if let Some(title) = auto_titles.get(&info.session)
                && let Some(path) = &group.path
            {
                workspace_titles
                    .entry(PathBuf::from(path))
                    .or_insert_with(|| title.clone());
            }
            let agent = if state.agent.is_empty() {
                stored_launch
                    .as_ref()
                    .map(|launch| launch.profile.clone())
                    .unwrap_or_default()
            } else {
                state.agent.clone()
            };
            let title = state
                .title
                .as_deref()
                .filter(|title| {
                    !krill_proto::git::is_default_branch_or_worktree_name(title)
                        && !title.eq_ignore_ascii_case("claude code")
                })
                .or_else(|| auto_titles.get(&info.session).map(String::as_str))
                .or(state.title.as_deref());
            let cwd = String::from_utf8_lossy(&cwd_bytes);
            let lines = registry.dashboard_tail(info.session).unwrap_or_default();
            let git = git_cwd(&cwd_bytes, &group)
                .and_then(|path| git.get(&path))
                .unwrap_or(&Value::Null);
            cards.push(json!({"id":info.session.0,"state":card_state(state.state,info.status.is_some()),"agent":agent,"title":title,"foreground":state.foreground,"startup_stall":state.startup_stall,"turn_error":state.turn_error,"cwd":cwd,"lines":lines,"exited":info.status.is_some(),"agent_exited":state.state == control::AgentState::Exited,"branch":git.get("branch"),"added":git.get("added"),"deleted":git.get("deleted"),
                "profile_id":stored_launch.as_ref().map(|s|s.profile.as_str()),
                "account_id":stored_launch.as_ref().and_then(|s|s.account.as_ref()).map(|a|a.id.as_str()),
                "command_context":composer::command_context(stored_launch.as_ref(), &agent_profiles, &agent),
                "repo_key":group.repo_key,"worktree_key":group.worktree_key,
                "group_label":group.label,"group_path":group.path,
                "state_source":state.source,"state_confidence":state.confidence,
                "state_since_unix_ns":state.since_unix_ns.to_string()}));
        }
        let repo_icons = self
            .repo_icons
            .resolve_swr(&catalog.icon_targets(), self.dir.as_deref());
        let capabilities = Self::snapshot_capabilities_json(voice_available);
        let ui_prefs = registry.ui_prefs();
        let mut data = json!({"sessions":cards,"orchestration":self.orchestration()?,
            "bots":self.snapshot_bots_summary()?,
            "plugins":self.snapshot_plugins_summary(),
            "repositories":catalog.repositories_json_with_icons(&repo_icons),"workspaces":catalog.workspaces_json_with_icons(&workspace_titles, &ranks, &awake, &repo_icons),"truncated":truncated,
            "capabilities":capabilities,
            "ui_prefs":{"language":ui_prefs.language,"translate_thinking":ui_prefs.translate_thinking},
            "quick_commands":self.merged_quick_commands_json(),
            "host":self.host,"agents":agents_value});
        bound_snapshot_payload(&mut data);
        Ok(data)
    }
    fn snapshot_capabilities_json(voice_available: bool) -> Value {
        const ENABLED: &[&str] = &[
            "snapshot_groups",
            "session_create",
            "session_close",
            "workspace_create",
            "worktree_create",
            "hybrid_chat",
            "chat_tail",
            "chat_push",
            "chat_interrupt",
            "live_prompt_reply",
            "prompt_steer",
            "quick_commands",
            "command_catalog",
            "mention_files",
            "composer_models",
            "chat_composer",
            "model_set",
            "change_feed",
            "drop",
            "file_attachments",
            "image_viewer",
            "bots",
            "bots_workroom",
            "bots_workroom_diff",
            "bots_item_waiting",
            "bots_parallel",
            "bots_bundle",
            "bots_session_restart",
            "bots_structured",
            "bot_folders",
            "bot_settings_full",
            "bot_events",
            "bot_oneshot_schedules",
            "repo_icons",
            "plugins",
            "web_push",
        ];
        let mut caps = serde_json::Map::with_capacity(ENABLED.len().saturating_add(1));
        for &key in ENABLED {
            caps.insert(key.to_owned(), Value::Bool(true));
        }
        caps.insert("voice_available".to_owned(), Value::Bool(voice_available));
        Value::Object(caps)
    }
    fn snapshot_plugins_summary(&self) -> Value {
        let Some(dir) = self.dir.as_deref() else {
            return json!({"system_enabled":true,"installed_count":0,"active_count":0,"error_count":0,"plugins":[]});
        };
        // Strictly lazy: skip initializing PluginsManager if no lockfile exists yet.
        if !krill_proto::plugins::plugins_lockfile_path(dir).exists() {
            return json!({"system_enabled":true,"installed_count":0,"active_count":0,"error_count":0,"plugins":[]});
        }
        let Some(mgr) = self.registry.upgrade().and_then(|r| r.plugins_manager()) else {
            return json!({"system_enabled":true,"installed_count":0,"active_count":0,"error_count":0,"plugins":[]});
        };
        let snap = mgr.snapshot();
        let active_count = snap
            .plugins
            .iter()
            .filter(|p| {
                snap.system_enabled
                    && p.enabled
                    && p.consent_state
                        == krill_proto::plugins::consent::PluginConsentState::Approved
                    && p.load_error.is_none()
            })
            .count();
        let error_count = snap
            .plugins
            .iter()
            .filter(|p| p.load_error.is_some())
            .count();
        let items: Vec<Value> = snap
            .plugins
            .iter()
            .take(64)
            .map(|p| {
                json!({
                    "key": p.key,
                    "name": p.name,
                    "version": p.version,
                    "execution": p.execution.as_str(),
                    "enabled": p.enabled,
                    "consent_state": p.consent_state,
                    "consent_fingerprint": p.consent_fingerprint,
                    "load_error": p.load_error,
                    "summary": p.summary,
                })
            })
            .collect();
        json!({
            "system_enabled": snap.system_enabled,
            "revision": snap.revision,
            "installed_count": snap.plugins.len(),
            "active_count": active_count,
            "error_count": error_count,
            "plugins": items,
            "keybinding_conflicts": snap.keybinding_conflicts.len(),
        })
    }
    fn merged_quick_commands_json(&self) -> Value {
        let mut arr = match quick_commands_json(self.dir.as_deref()) {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        if let Some(dir) = self.dir.as_deref()
            && krill_proto::plugins::plugins_lockfile_path(dir).exists()
            && let Some(mgr) = self.registry.upgrade().and_then(|r| r.plugins_manager())
        {
            let snap = mgr.snapshot();
            for qc in snap.active_quick_commands.into_iter().take(32) {
                arr.push(json!({
                    "name": qc.name,
                    "text": qc.text,
                    "plugin_key": qc.plugin_key,
                    "plugin_name": qc.plugin_name,
                    "read_only": true,
                }));
            }
        }
        Value::Array(arr)
    }
    fn orchestration(&self) -> io::Result<Value> {
        let store = self
            .registry
            .upgrade()
            .ok_or_else(invalid)?
            .orchestration_snapshot()?;
        Ok(requests::snapshot(&store))
    }
    /// 미캐시(cold) cwd는 `Null`을, 만료된 cwd는 직전 값을 즉시(`0ms`) 반환하고 cwd별로 하나의 백그라운드 조회만 예약한다.
    /// 활성 FS 감시 스냅샷(`git::watch::Hub`)이 clean이면 git 서브프로세스 없이 즉시 재사용한다.
    fn git_summaries_swr(
        &self,
        cwds: impl IntoIterator<Item = PathBuf>,
    ) -> HashMap<PathBuf, Value> {
        let mut found = HashMap::new();
        let mut cold = Vec::new();
        let mut stale = Vec::new();
        {
            let cache = crate::session::lock(&self.git_cache);
            for cwd in cwds {
                if found.contains_key(&cwd) {
                    continue;
                }
                let value = if let Some((at, value)) = cache.get(&cwd) {
                    if at.elapsed() >= GIT_TTL {
                        stale.push(cwd.clone());
                    }
                    value.clone()
                } else {
                    cold.push(cwd.clone());
                    Value::Null
                };
                found.insert(cwd, value);
            }
        }
        cold.extend(stale);
        if !cold.is_empty()
            && let Some(reg) = self.registry.upgrade()
        {
            let mut remaining = Vec::with_capacity(cold.len());
            for cwd in cold {
                if let Some((changes, branch)) = reg.cached_git_changes_if_clean(&cwd) {
                    let (added, deleted) = totals(&changes);
                    let value = json!({"branch":branch,"added":added,"deleted":deleted});
                    cache_git_summary(&self.git_cache, cwd.clone(), value.clone());
                    found.insert(cwd, value);
                } else {
                    remaining.push(cwd);
                }
            }
            cold = remaining;
        }
        {
            let mut inflight = crate::session::lock(&self.git_inflight);
            cold.retain(|cwd| inflight.insert(cwd.clone()));
        }
        if !cold.is_empty() {
            let cache = Arc::clone(&self.git_cache);
            let inflight = Arc::clone(&self.git_inflight);
            let revision = Arc::clone(&self.git_revision);
            let scheduled = cold.clone();
            let spawned = thread::Builder::new()
                .name("mobile-git-swr".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    crate::alloc::mobile_thread().ok();
                    let queue = crate::git::queue().ok();
                    let (done_tx, done_rx) = std::sync::mpsc::channel();
                    let mut remaining = 0usize;
                    for cwd in cold {
                        if let Some(q) = queue {
                            crate::git::changes::query_with_branch_into(
                                q,
                                cwd,
                                Arc::new(AtomicBool::new(false)),
                                done_tx.clone(),
                            );
                            remaining += 1;
                        } else {
                            cache_git_summary(&cache, cwd.clone(), Value::Null);
                            crate::session::lock(&inflight).remove(&cwd);
                            revision.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    drop(done_tx);
                    // 완료된 저장소부터 순서에 상관없이 즉시 캐시·리비전을 밀어 느린 저장소 1개가
                    // 정상 형제 저장소의 갱신을 막지 않게 한다.
                    for _ in 0..remaining {
                        let Ok((cwd, result)) = done_rx.recv() else {
                            break;
                        };
                        let value = result.ok().map_or(Value::Null, |(changes, branch)| {
                            let (added, deleted) = totals(&changes);
                            json!({"branch":branch,"added":added,"deleted":deleted})
                        });
                        cache_git_summary(&cache, cwd.clone(), value);
                        crate::session::lock(&inflight).remove(&cwd);
                        revision.fetch_add(1, Ordering::Relaxed);
                    }
                    crate::alloc::purge();
                });
            if spawned.is_err() {
                let mut inflight = crate::session::lock(&self.git_inflight);
                for cwd in scheduled {
                    inflight.remove(&cwd);
                }
            }
        }
        found
    }
    /// 카드용 git 요약을 cwd별로 모은다. 캐시에 없는 cwd는 큐에 전부 먼저 넣고 나서 받는다
    /// (큐 워커 [`crate::git::MAX_CONCURRENT`]개가 서로 다른 cwd를 동시에 돈다. 같은 키만 직렬).
    #[cfg(all(test, unix))]
    fn git_summaries(&self, cwds: impl IntoIterator<Item = PathBuf>) -> HashMap<PathBuf, Value> {
        let mut found = HashMap::new();
        let mut missing = Vec::new();
        {
            let mut cache = crate::session::lock(&self.git_cache);
            cache.retain(|_, (at, _)| at.elapsed() < GIT_TTL);
            for cwd in cwds {
                if let Some((_, value)) = cache.get(&cwd) {
                    found.insert(cwd, value.clone());
                } else if !missing.contains(&cwd) {
                    missing.push(cwd);
                }
            }
        }
        let queue = crate::git::queue().ok();
        let pending: Vec<_> = missing
            .into_iter()
            .map(|cwd| {
                let rx = queue.map(|q| {
                    crate::git::changes::query_with_branch(
                        q,
                        cwd.clone(),
                        Arc::new(AtomicBool::new(false)),
                    )
                });
                (cwd, rx)
            })
            .collect();
        for (cwd, rx) in pending {
            let value = rx
                .and_then(|rx| rx.recv().ok())
                .and_then(Result::ok)
                .map_or(Value::Null, |(changes, branch)| {
                    let (added, deleted) = totals(&changes);
                    json!({"branch":branch,"added":added,"deleted":deleted})
                });
            cache_git_summary(&self.git_cache, cwd.clone(), value.clone());
            found.insert(cwd, value);
        }
        found
    }
    /// One changed file's patch for the work detail sheet, read from the linked worker's worktree.
    fn bot_item_workroom_diff(&self, item_id: &str, path: &str) -> io::Result<Value> {
        let registry = self.registry.upgrade().ok_or_else(invalid)?;
        let mgr = registry.bots().map_err(io::Error::other)?;
        let root = workroom::workroom_cwd(mgr, &registry, item_id)
            .map_err(io::Error::other)?
            .and_then(|cwd| git_root(&cwd).ok());
        let found = root.map_or(Ok(None), |root| workroom_patch(&root, path))?;
        let diff_status = found.is_none().then_some("no_current_diff");
        let (patch, truncated) = found.unwrap_or_default();
        Ok(json!({"path":path,"patch":patch,"truncated":truncated,"diff_status":diff_status}))
    }
    fn git(&self, session: u64, path: Option<&str>) -> io::Result<Value> {
        let cwd = self.cwd(session)?;
        let root = git_root(&cwd)?;
        let queue = crate::git::queue().map_err(io::Error::other)?;
        let (changes, branch) = crate::git::changes::query_with_branch(
            queue,
            cwd.clone(),
            Arc::new(AtomicBool::new(false)),
        )
        .recv()
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?;
        let (added, deleted) = totals(&changes);
        let files: Vec<_> = changes
            .files
            .iter()
            .map(|file| String::from_utf8_lossy(&file.path).into_owned())
            .collect();
        let patch = if let Some(raw_path) = path {
            let Some(rel_path) = git_relative_path(&root, &cwd, raw_path, &files) else {
                return Ok(
                    json!({"diff_status":"outside_scope","patch":"","files":files,"limited":changes.limited}),
                );
            };
            if !changes.limited && !files.iter().any(|p| p == &rel_path) {
                return Ok(
                    json!({"diff_status":"no_current_diff","patch":"","files":files,"limited":changes.limited}),
                );
            }
            read_patch(&root, &rel_path)?
        } else {
            String::new()
        };
        Ok(
            json!({"branch":branch,"added":added,"deleted":deleted,"files":files,"patch":patch,"limited":changes.limited}),
        )
    }
}
fn parse_opt_bot_id(raw: Option<&str>) -> io::Result<Option<krill_proto::bots::BotId>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(id) => krill_proto::bots::BotId::new(id)
            .map(Some)
            .map_err(|_| invalid()),
    }
}

/// 표시용 lossy UTF-8과 분리해 OS 경로 바이트를 그대로 식별한다.
#[derive(Debug)]
struct SessionGroup {
    repo_key: Option<String>,
    worktree_key: String,
    label: Option<String>,
    path: Option<String>,
}
fn session_group(
    session: SessionId,
    cwd: &[u8],
    repositories: &[control::RepositoryTrees],
) -> SessionGroup {
    if cwd.is_empty() {
        return SessionGroup {
            repo_key: None,
            worktree_key: format!("unknown:{}", session.0),
            label: None,
            path: None,
        };
    }
    let cwd_path = Path::new(std::ffi::OsStr::from_bytes(cwd));
    let matched = repositories
        .iter()
        .flat_map(|repo| {
            repo.worktrees
                .iter()
                .filter(|tree| !tree.is_empty())
                .map(move |tree| (repo, tree))
        })
        .filter_map(|(repo, tree)| {
            let path = Path::new(std::ffi::OsStr::from_bytes(tree));
            cwd_path
                .starts_with(path)
                .then(|| (repo, tree, path.components().count()))
        })
        .max_by_key(|(_, _, depth)| *depth);
    let (repo_key, bytes) = matched.map_or((None, cwd), |(repo, tree, _)| {
        (Some(hex(&repo.repo)), tree.as_slice())
    });
    SessionGroup {
        repo_key,
        worktree_key: hex(bytes),
        label: Some(path_label(bytes)),
        path: Some(String::from_utf8_lossy(bytes).into_owned()),
    }
}
/// 카드 git 요약을 물을 cwd. 저장소 밖(`repo_key` 없음)·cwd 미상은 git을 부르지 않는다(값은 `null`).
fn git_cwd(cwd: &[u8], group: &SessionGroup) -> Option<PathBuf> {
    group
        .repo_key
        .as_ref()
        .map(|_| PathBuf::from(std::ffi::OsStr::from_bytes(cwd)))
}
fn totals(changes: &krill_proto::git::Changes) -> (u64, u64) {
    changes
        .files
        .iter()
        .flat_map(|file| [file.staged, file.unstaged])
        .flatten()
        .fold((0_u64, 0_u64), |(added, deleted), stat| {
            (
                added.saturating_add(stat.added.unwrap_or(0)),
                deleted.saturating_add(stat.deleted.unwrap_or(0)),
            )
        })
}
fn path_label(bytes: &[u8]) -> String {
    let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
fn host_metadata() -> Value {
    #[cfg(windows)]
    let display_name = crate::sys::hostname().ok();
    #[cfg(unix)]
    let display_name = {
        let mut command = Command::new("/bin/hostname");
        bounded_command(&mut command, Duration::from_secs(1), 1024)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
    };
    let platform = match std::env::consts::OS {
        "macos" => Some("macos"),
        "linux" => Some("linux"),
        "windows" => Some("windows"),
        _ => None,
    };
    json!({"display_name":display_name,"platform":platform})
}
struct Wire {
    socket: UnixStream,
    worker: Option<JoinHandle<Option<()>>>,
}
impl Drop for Wire {
    fn drop(&mut self) {
        self.socket.shutdown(Shutdown::Both).ok();
        if let Some(worker) = self.worker.take() {
            worker.join().ok();
        }
    }
}
fn to_value(v: impl serde::Serialize) -> io::Result<Value> {
    serde_json::to_value(v).map_err(io::Error::other)
}

const MAX_PROMPT_PHOTO_BYTES: usize = 512 * 1024;
const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;

fn paste_dir() -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join("krill-paste");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || !crate::os::private_to_me(&meta, 0o077) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

fn decode_photo(mime: &str, data: &str) -> io::Result<(&'static str, Vec<u8>)> {
    let extension = match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => return Err(invalid()),
    };
    let bytes = decode_base64(data)?;
    if bytes.is_empty() || bytes.len() > MAX_PROMPT_PHOTO_BYTES {
        return Err(invalid());
    }
    Ok((extension, bytes))
}

fn write_photo(extension: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let dir = paste_dir()?;
    let path = dir.join(format!("mobile-{}.{extension}", hex(&random()?)));
    let mut file = crate::os::open_no_follow(
        OpenOptions::new().create_new(true).write(true).mode(0o600),
        &path,
    )?;
    file.write_all(bytes)?;
    Ok(path)
}

fn copy_new_0600(from: &Path, to: &Path) -> io::Result<()> {
    let mut input = crate::os::open_no_follow(OpenOptions::new().read(true), from)?;
    let mut out = crate::os::open_no_follow(
        OpenOptions::new().create_new(true).write(true).mode(0o600),
        to,
    )?;
    let copied = io::copy(&mut input, &mut out).and_then(|_| out.sync_all());
    if copied.is_err() {
        fs::remove_file(to).ok();
    }
    copied
}

fn resolve_staged_attachment_in(paste_root: &Path, id: &str) -> io::Result<PathBuf> {
    if !krill_proto::drop::is_id(id) {
        return Err(invalid());
    }
    let item_dir = paste_root.join(format!("mobile-{id}"));
    let dir_meta = match fs::symlink_metadata(&item_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Attachment is no longer available.",
            ));
        }
        Err(err) => return Err(err),
    };
    if !dir_meta.is_dir()
        || dir_meta.file_type().is_symlink()
        || !crate::os::private_to_me(&dir_meta, 0o077)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut entries = fs::read_dir(&item_dir)?;
    let first = entries.next().transpose()?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Attachment is no longer available.",
        )
    })?;
    if entries.next().is_some() {
        return Err(invalid());
    }
    let path = first.path();
    let file_meta = fs::symlink_metadata(&path)?;
    if !file_meta.is_file()
        || file_meta.file_type().is_symlink()
        || !crate::os::private_to_me(&file_meta, 0o077)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(path)
}

fn resolve_staged_attachment(id: &str) -> io::Result<PathBuf> {
    if !krill_proto::drop::is_id(id) {
        return Err(invalid());
    }
    let dir = paste_dir()?;
    resolve_staged_attachment_in(&dir, id)
}

fn prune_stale_attachment_staging(
    paste_root: &Path,
    active_upload: &str,
    max_age: Duration,
    now: std::time::SystemTime,
) {
    let Ok(entries) = fs::read_dir(paste_root) else {
        return;
    };
    let active_partial = format!("mobile-att-{active_upload}.partial");
    let active_tmp = format!(".tmp-mobile-{active_upload}");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == active_partial || name_str == active_tmp {
            continue;
        }
        let is_partial = name_str.starts_with("mobile-att-") && name_str.ends_with(".partial");
        let is_tmp = name_str.starts_with(".tmp-mobile-");
        if !is_partial && !is_tmp {
            continue;
        }
        let entry_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if !now.duration_since(modified).is_ok_and(|age| age >= max_age) {
            continue;
        }
        if is_partial && meta.is_file() {
            fs::remove_file(&entry_path).ok();
        } else if is_tmp && meta.is_dir() {
            fs::remove_dir_all(&entry_path).ok();
        }
    }
}

fn stage_attachment_chunk(
    upload: &str,
    name: &str,
    size: u64,
    offset: u64,
    data: &str,
) -> io::Result<(u64, Option<PathBuf>)> {
    if !krill_proto::drop::is_id(upload) {
        return Err(invalid());
    }
    if size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Attachment file is empty",
        ));
    }
    if size > MAX_ATTACHMENT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "File must be smaller than 20 MB",
        ));
    }
    let composed_name = mention_files::compose_hangul_nfc(name);
    let clean_name = krill_proto::drop::sanitize_name(&composed_name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid file name"))?;
    let bytes = decode_base64(data)?;
    let len = u64::try_from(bytes.len()).map_err(|_| invalid())?;
    if bytes.len() > krill_proto::drop::CHUNK_BYTES
        || offset.checked_add(len).is_none_or(|end| end > size)
    {
        return Err(invalid());
    }
    let dir = paste_dir()?;
    if offset == 0 {
        prune_stale_attachment_staging(
            &dir,
            upload,
            krill_proto::drop::PARTIAL_TTL,
            std::time::SystemTime::now(),
        );
    }
    if let Ok(existing) = resolve_staged_attachment_in(&dir, upload) {
        let existing_len = fs::symlink_metadata(&existing)?.len();
        if existing_len != size {
            return Err(invalid());
        }
        return Ok((size, Some(existing)));
    }
    let partial = dir.join(format!("mobile-att-{upload}.partial"));
    let mut file = crate::os::open_no_follow(
        OpenOptions::new().create(true).append(true).mode(0o600),
        &partial,
    )?;
    let partial_meta = file.metadata()?;
    if !partial_meta.is_file() || !crate::os::private_to_me(&partial_meta, 0o077) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut received = partial_meta.len();
    if received > size {
        return Err(invalid());
    }
    if offset == received && len > 0 {
        file.write_all(&bytes)?;
        received += len;
    }
    if received < size {
        return Ok((received, None));
    }
    file.sync_all()?;
    drop(file);

    let stage_dir = dir.join(format!(".tmp-mobile-{upload}"));
    if let Ok(meta) = fs::symlink_metadata(&stage_dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::remove_dir_all(&stage_dir)?;
    }
    fs::DirBuilder::new().mode(0o700).create(&stage_dir)?;
    let staged_file = stage_dir.join(&clean_name);
    let linked = fs::hard_link(&partial, &staged_file).or_else(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            Err(err)
        } else {
            copy_new_0600(&partial, &staged_file)
        }
    });
    if let Err(err) = linked {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(err);
    }
    let final_dir = dir.join(format!("mobile-{upload}"));
    match fs::rename(&stage_dir, &final_dir) {
        Ok(()) => {
            fs::remove_file(&partial).ok();
            Ok((size, Some(final_dir.join(&clean_name))))
        }
        Err(err) => {
            fs::remove_dir_all(&stage_dir).ok();
            if let Ok(existing) = resolve_staged_attachment_in(&dir, upload)
                && fs::symlink_metadata(&existing)?.len() == size
            {
                fs::remove_file(&partial).ok();
                return Ok((size, Some(existing)));
            }
            Err(err)
        }
    }
}

/// Format a staged mobile attachment path for the host OS shell/agent composer.
///
/// Unix targets use POSIX single-quoting; Windows targets use double quotes matching
/// desktop `format_chat_attachment_path` so cmd.exe, PowerShell, and native Windows
/// agents handle spaces, Korean filenames, and apostrophes cleanly.
fn quote_mobile_attachment_path(path: &Path, is_windows: bool) -> String {
    let raw = path.to_string_lossy();
    if is_windows {
        if !raw.is_empty() && !raw.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'"') {
            return format!("\"{raw}\"");
        }
        return format!("'{}'", raw.replace('\'', "''"));
    }
    krill_proto::agent::hooks::shell_quote(&raw)
}

fn save_photo(mime: &str, data: &str) -> io::Result<PathBuf> {
    let (extension, bytes) = decode_photo(mime, data)?;
    write_photo(extension, &bytes)
}
fn decode_base64(data: &str) -> io::Result<Vec<u8>> {
    if data.len() > 700_000 {
        return Err(invalid());
    }
    let mut bits = 0_u32;
    let mut count = 0;
    let mut out = Vec::new();
    let mut padded = false;
    for byte in data.bytes() {
        if byte == b'=' {
            padded = true;
            continue;
        }
        if padded {
            return Err(invalid());
        }
        let n = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err(invalid()),
        };
        bits = (bits << 6) | u32::from(n);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 255).map_err(|_| invalid())?);
        }
    }
    if count >= 6 || (bits & ((1 << count) - 1)) != 0 {
        return Err(invalid());
    }
    Ok(out)
}
fn cache_git_summary(
    cache: &Mutex<HashMap<PathBuf, (Instant, Value)>>,
    cwd: PathBuf,
    value: Value,
) {
    let mut cache = crate::session::lock(cache);
    cache.insert(cwd, (Instant::now(), value));
    while cache.len() > 64 {
        let oldest = cache
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(path, _)| path.clone());
        if let Some(path) = oldest {
            cache.remove(&path);
        } else {
            break;
        }
    }
}

fn mobile_git_command(cwd: &Path) -> Command {
    let mut command = krill_proto::os::background_command("git");
    command
        .current_dir(krill_proto::os::shell_path(cwd))
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        command.env_remove(key);
    }
    command.arg("--literal-pathspecs");
    command
}

fn git_root(cwd: &Path) -> io::Result<PathBuf> {
    let bytes = bounded_command(
        mobile_git_command(cwd).args(["rev-parse", "--show-toplevel"]),
        Duration::from_secs(5),
        16 * 1024,
    )
    .map_err(|_| io::Error::other("Not a Git repository"))?;
    // Git terminates this path with a newline; spaces in a repository name are significant.
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    #[cfg(windows)]
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    fs::canonicalize(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
}

fn canonical_missing(path: &Path) -> Option<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Some(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let name = path.file_name()?;
            Some(canonical_missing(path.parent()?)?.join(name))
        }
        Err(_) => None,
    }
}

fn git_relative_path(root: &Path, cwd: &Path, raw: &str, files: &[String]) -> Option<String> {
    use std::path::Component;
    let input = Path::new(raw);
    let normalize = |path: &Path| {
        let mut out = PathBuf::new();
        for part in path.components() {
            match part {
                Component::CurDir => (),
                Component::ParentDir => {
                    if !out.pop() {
                        return None;
                    }
                }
                other => out.push(other.as_os_str()),
            }
        }
        Some(out)
    };
    let normalized = normalize(input)?;
    let candidate = if input.is_absolute() {
        normalized
    } else if files.iter().any(|p| Path::new(p) == normalized) {
        root.join(normalized)
    } else {
        let local = normalize(&cwd.join(input))?;
        if local.exists() || !root.join(&normalized).exists() {
            local
        } else {
            root.join(normalized)
        }
    };
    // Resolve parent aliases without following a final symlink: Git diffs the link
    // itself, and untracked_patch must still be able to reject that link.
    let canonical = canonical_missing(candidate.parent()?)?.join(candidate.file_name()?);
    let relative = canonical.strip_prefix(root).ok()?;
    if relative.as_os_str().is_empty() {
        return None;
    }
    relative.to_str().map(|path| {
        if cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path.to_owned()
        }
    })
}

fn read_patch(cwd: &Path, path: &str) -> io::Result<String> {
    let has_head = bounded_command(
        mobile_git_command(cwd).args(["rev-parse", "--verify", "HEAD"]),
        Duration::from_secs(5),
        1024,
    )
    .is_ok();
    let base = if has_head {
        "HEAD"
    } else {
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    };
    let patch = bounded_command(
        mobile_git_command(cwd).args([
            "-c",
            "diff.maxFiles=1",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            base,
            "--",
            path,
        ]),
        Duration::from_secs(5),
        128 * 1024,
    )?;
    if !patch.is_empty() {
        return Ok(String::from_utf8_lossy(&patch).into_owned());
    }
    if bounded_command(
        mobile_git_command(cwd).args(["ls-files", "--error-unmatch", "--", path]),
        Duration::from_secs(5),
        16 * 1024,
    )
    .is_ok()
    {
        return Ok(String::new());
    }
    untracked_patch(cwd, path)
}

/// Patch of one file Git reports as changed in `root`, tracked or new. `None` for anything else, so
/// ignored files and paths outside the repository stay unreadable.
fn workroom_patch(root: &Path, path: &str) -> io::Result<Option<(String, bool)>> {
    if let Some(found) = workroom::tracked_file_patch(root, path) {
        return Ok(Some(found));
    }
    let listed = bounded_command(
        mobile_git_command(root).args([
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            path,
        ]),
        Duration::from_secs(3),
        16 * 1024,
    )
    .unwrap_or_default();
    if path.is_empty() || listed.strip_suffix(b"\0") != Some(path.as_bytes()) {
        return Ok(None);
    }
    match untracked_patch(root, path) {
        Err(e) if e.kind() == io::ErrorKind::FileTooLarge => Ok(Some((String::new(), true))),
        patch => Ok(Some(workroom::bound_patch(&patch?))),
    }
}

fn untracked_patch(root: &Path, path: &str) -> io::Result<String> {
    const LIMIT: u64 = 128 * 1024;
    let too_large = |message: &str| io::Error::new(io::ErrorKind::FileTooLarge, message);
    let target = root.join(path);
    let meta = match fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Ok(String::new());
    }
    if meta.len() > LIMIT {
        return Err(too_large("File exceeds 128 KiB diff limit"));
    }
    let canonical_root = fs::canonicalize(root)?;
    if !fs::canonicalize(&target)?.starts_with(&canonical_root) {
        return Err(io::Error::other("File is outside the repository"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(&target)?;
    if !file.metadata()?.is_file() {
        return Ok(String::new());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > LIMIT {
        return Err(too_large("File exceeds 128 KiB diff limit"));
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(format!("Binary files /dev/null and b/{path} differ\n"));
    };
    if bytes.contains(&0) {
        return Ok(format!("Binary files /dev/null and b/{path} differ\n"));
    }
    let lines = text.split_inclusive('\n').count();
    let filename = format!("b/{path}");
    let filename = if path.chars().any(char::is_control) {
        serde_json::to_string(&filename).map_err(io::Error::other)?
    } else {
        filename
    };
    let mut patch = format!("--- /dev/null\n+++ {filename}\n@@ -0,0 +1,{lines} @@\n");
    for line in text.split_inclusive('\n') {
        patch.push('+');
        patch.push_str(line);
        if !line.ends_with('\n') {
            patch.push_str("\n\\ No newline at end of file\n");
        }
    }
    if u64::try_from(patch.len()).unwrap_or(u64::MAX) > LIMIT {
        return Err(too_large("mobile command output exceeds limit"));
    }
    Ok(patch)
}
fn bounded_command(command: &mut Command, timeout: Duration, limit: usize) -> io::Result<Vec<u8>> {
    let mut child = crate::child::spawn(
        crate::child::own_group(command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )?;
    let result = (|| {
        let mut pipe = crate::child::PipeReader::new(child.stdout.take().ok_or_else(invalid)?)?;
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    out.extend(buffer.iter().take(n).copied());
                    if out.len() > limit {
                        return Err(io::Error::other("mobile command output exceeds limit"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e),
            }
        }
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(out)
                } else {
                    Err(io::Error::other("mobile command failed"))
                };
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    drop(child); // Process owns the child group/Job, including descendants on timeout.
    result
}

/// Bracketed Paste(`\x1b[200~...\x1b[201~`)로 감싸고 내부 ESC(`0x1b`)·ETX(`0x03`) 등 제어 바이트를 제거한다(OWE-944 / MK-241).
fn sanitize_prompt_input(text: &str) -> Vec<u8> {
    text.as_bytes()
        .iter()
        .copied()
        .filter(|&b| matches!(b, b'\n' | b'\r' | b'\t') || (b >= 0x20 && b != 0x7f))
        .collect()
}

fn format_bracketed_paste(text: &str) -> Vec<u8> {
    let sanitized = sanitize_prompt_input(text);
    let mut out = Vec::with_capacity(sanitized.len().saturating_add(12));
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(&sanitized);
    out.extend_from_slice(b"\x1b[201~");
    out
}

fn sanitize_plain_input(text: &str) -> Vec<u8> {
    text.as_bytes()
        .iter()
        .copied()
        .filter(|&b| b == b'\t' || (b >= 0x20 && b != 0x7f))
        .collect()
}

/// 터미널 화면 텍스트에서 현재 선택 포인터(`❯`·`›`·`▸`·`>`)가 위치한 질문 옵션 인덱스(0-based)를 추정한다.
/// 감지할 수 없으면 기본값 `0`을 반환한다.
#[cfg(test)]
fn detect_question_cursor_index(screen_text: &str, option_count: usize) -> usize {
    let max_idx = option_count.max(16);
    let tail: Vec<&str> = screen_text
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(40)
        .collect();
    for line in &tail {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed
            .strip_prefix('❯')
            .or_else(|| trimmed.strip_prefix('›'))
            .or_else(|| trimmed.strip_prefix('▸'))
            .or_else(|| trimmed.strip_prefix('>'))
        else {
            continue;
        };
        let rest = rest.trim_start();
        let rest = rest
            .strip_prefix("[ ]")
            .or_else(|| rest.strip_prefix("[x]"))
            .or_else(|| rest.strip_prefix("[X]"))
            .or_else(|| rest.strip_prefix("[✓]"))
            .or_else(|| rest.strip_prefix("( )"))
            .or_else(|| rest.strip_prefix("(*)"))
            .unwrap_or(rest)
            .trim_start();
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty()
            && let Some(after) = rest.strip_prefix(&digits)
            && (after.starts_with('.') || after.starts_with(')'))
            && let Ok(num) = digits.parse::<usize>()
            && num >= 1
            && num <= max_idx.saturating_add(1)
        {
            return num - 1;
        }
    }
    0
}

#[cfg(test)]
fn step_cursor(steps: &mut Vec<Vec<u8>>, cursor: &mut usize, target: usize) {
    while *cursor < target {
        steps.push(b"\x1b[B".to_vec());
        *cursor += 1;
    }
    while *cursor > target {
        steps.push(b"\x1b[A".to_vec());
        *cursor -= 1;
    }
}

#[cfg(test)]
fn plan_question_keystrokes(
    selected: &[usize],
    option_count: usize,
    multi_select: bool,
    custom_text: Option<&str>,
    bracketed: bool,
) -> io::Result<Vec<Vec<u8>>> {
    plan_question_keystrokes_from(
        selected,
        option_count,
        multi_select,
        custom_text,
        bracketed,
        0,
    )
}

/// 인터랙티브 질문 카드(`AskUserQuestion` 등)의 응답을 현재 TUI 커서 위치(`initial_cursor`) 기준
/// 60ms 간격 키스트로크 시퀀스로 계획한다(OWE-946 / MK-243).
#[cfg(test)]
fn plan_question_keystrokes_from(
    selected: &[usize],
    option_count: usize,
    multi_select: bool,
    custom_text: Option<&str>,
    bracketed: bool,
    initial_cursor: usize,
) -> io::Result<Vec<Vec<u8>>> {
    let capped_options = option_count.min(16);
    let custom = custom_text.map(str::trim).filter(|s| !s.is_empty());
    if let Some(t) = custom
        && t.len() > 4096
    {
        return Err(invalid());
    }
    let mut steps: Vec<Vec<u8>> = Vec::new();
    let mut cursor = initial_cursor.min(capped_options.max(16));

    if multi_select {
        let mut sorted: Vec<usize> = selected
            .iter()
            .copied()
            .filter(|&idx| idx < capped_options.max(16))
            .collect();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.is_empty() && custom.is_none() {
            return Err(invalid());
        }
        for target in sorted {
            step_cursor(&mut steps, &mut cursor, target);
            steps.push(b" ".to_vec());
        }
        if let Some(text) = custom {
            step_cursor(&mut steps, &mut cursor, capped_options);
            steps.push(b" ".to_vec());
            let payload = if bracketed || text.contains(['\n', '\r']) {
                format_bracketed_paste(text)
            } else {
                sanitize_plain_input(text)
            };
            steps.push(payload);
            steps.push(b"\r".to_vec());
        } else {
            steps.push(b"\r".to_vec());
        }
        return Ok(steps);
    }

    if let Some(text) = custom {
        step_cursor(&mut steps, &mut cursor, capped_options);
        if capped_options > 0 {
            steps.push(b"\r".to_vec());
        }
        let payload = if bracketed || text.contains(['\n', '\r']) {
            format_bracketed_paste(text)
        } else {
            sanitize_plain_input(text)
        };
        steps.push(payload);
        steps.push(b"\r".to_vec());
        return Ok(steps);
    }

    let Some(&choice) = selected.first() else {
        return Err(invalid());
    };
    if choice >= 16 || (capped_options > 0 && choice >= capped_options) {
        return Err(invalid());
    }
    step_cursor(&mut steps, &mut cursor, choice);
    steps.push(b"\r".to_vec());
    Ok(steps)
}

/// An agent that exits and leaves its shell behind is a live shell session, not a closed one.
fn card_state(state: control::AgentState, exited: bool) -> control::AgentState {
    if state == control::AgentState::Exited && !exited {
        control::AgentState::Unknown
    } else {
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quick_commands_test_dir() -> PathBuf {
        std::env::temp_dir().join(format!("pwa-quick-commands-{}", hex(&random().unwrap())))
    }

    fn rpc(backend: &Backend, request: &Value) -> Value {
        serde_json::from_str(&backend.request(&request.to_string())).unwrap()
    }

    #[test]
    fn exited_agent_with_a_live_shell_stays_listed() {
        use control::AgentState::{Exited, Unknown, Working};
        assert_eq!(card_state(Exited, false), Unknown);
        assert_eq!(card_state(Exited, true), Exited);
        assert_eq!(card_state(Working, false), Working);
    }

    #[test]
    #[cfg(unix)]
    fn save_quick_commands_preserves_settings_and_creates_private_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = quick_commands_test_dir();
        let mut backend = test_backend();
        backend.dir = Some(dir.clone());
        let commands = json!([{"name":"  orchestration  ","text":"\r\n/krill-orchestration \r\n"}]);
        let expected = json!([{"name":"orchestration","text":"/krill-orchestration "}]);
        let saved = rpc(
            &backend,
            &json!({"action":"save_quick_commands","commands":commands}),
        );
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["data"]["quick_commands"], expected);
        let path = dir.join("settings.toml");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(quick_commands_json(Some(&dir)), expected);

        let preserved = "# user preferences\nterminal_font_size = 15 # keep font\nfuture = { enabled = true }\n\n[[webhooks]]\n# keep webhook\nurl = 'https://example.test/hook'\nevents = ['done']\n";
        fs::write(&path, format!("{preserved}\n[[quick_commands]]\nname = 'old'\ntext = 'old text'\nfuture_command = 42\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let saved = rpc(
            &backend,
            &json!({"action":"save_quick_commands","commands":[{"name":"new","text":"\n  prompt\r\n\tline\rtail \n"}]}),
        );
        assert_eq!(saved["ok"], true);
        assert_eq!(
            saved["data"]["quick_commands"],
            json!([{"name":"new","text":"  prompt\n\tline\ntail "}])
        );
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.starts_with(preserved));
        assert!(content.contains("future_command = 42"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            quick_commands_json(Some(&dir)),
            saved["data"]["quick_commands"]
        );
        let cleared = rpc(
            &backend,
            &json!({"action":"save_quick_commands","commands":[]}),
        );
        assert_eq!(cleared["ok"], true);
        assert_eq!(quick_commands_json(Some(&dir)), json!([]));
        assert!(fs::read_to_string(&path).unwrap().starts_with(preserved));
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["settings.toml", "settings.toml.lock"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn snapshot_quick_commands_refresh_after_mobile_save_and_desktop_edit() {
        let dir = quick_commands_test_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.toml"),
            "[[quick_commands]]\nname = 'desktop'\ntext = '/desktop '\n",
        )
        .unwrap();
        let registry = Arc::new(Registry::new(None, None));
        let mut backend = test_backend();
        backend.dir = Some(dir.clone());
        backend.registry = Arc::downgrade(&registry);
        let first = rpc(&backend, &json!({"action":"snapshot"}));
        assert_eq!(first["ok"], true);
        assert_eq!(first["data"]["capabilities"]["quick_commands"], true);
        assert_eq!(
            first["data"]["quick_commands"],
            json!([{"name":"desktop","text":"/desktop "}])
        );
        assert!(crate::session::lock(&backend.snapshot_cache).is_some());
        let etag = first["data"]["etag"].as_str().unwrap();
        assert_eq!(
            backend.snapshot_since(Some(etag)).unwrap()["unchanged"],
            true
        );

        let saved = rpc(
            &backend,
            &json!({"action":"set_quick_commands","commands":[{"name":"mobile","text":"/mobile "}]}),
        );
        assert_eq!(saved["ok"], true);
        assert!(crate::session::lock(&backend.snapshot_cache).is_none());
        let refreshed = backend.snapshot_since(Some(etag)).unwrap();
        assert_ne!(refreshed["etag"], first["data"]["etag"]);
        assert_eq!(refreshed["quick_commands"], saved["data"]["quick_commands"]);

        let replacement = dir.join("settings.new");
        fs::write(
            &replacement,
            "[[quick_commands]]\nname = 'desktop edit'\ntext = '/desktop-updated '\n",
        )
        .unwrap();
        fs::rename(replacement, dir.join("settings.toml")).unwrap();
        let desktop = backend.snapshot_since(refreshed["etag"].as_str()).unwrap();
        assert_ne!(desktop["etag"], refreshed["etag"]);
        assert_eq!(
            desktop["quick_commands"],
            json!([{"name":"desktop edit","text":"/desktop-updated "}])
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn quick_commands_wait_for_an_external_settings_writer_and_preserve_its_changes() {
        let dir = quick_commands_test_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        fs::write(&path, "terminal_font_size = 15\n").unwrap();
        let guard = krill_proto::config_document::lock_toml(&path).unwrap();
        let mut backend = test_backend();
        backend.dir = Some(dir.clone());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = backend.save_quick_commands(vec![QuickCommandEntry {
                name: "mobile".into(),
                text: "/skill ".into(),
            }]);
            done_tx.send(result).unwrap();
        });
        started_rx.recv().unwrap();
        assert!(matches!(
            done_rx.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        fs::write(&path, "terminal_font_size = 19\nfuture_flag = true\n").unwrap();
        drop(guard);
        done_rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        let saved: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["terminal_font_size"].as_integer(), Some(19));
        assert_eq!(saved["future_flag"].as_bool(), Some(true));
        assert_eq!(saved["quick_commands"][0]["text"].as_str(), Some("/skill "));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_quick_commands_rejects_invalid_requests_without_changing_settings() {
        let dir = quick_commands_test_dir();
        fs::create_dir_all(&dir).unwrap();
        let original = "terminal_font_size = 15\n";
        let path = dir.join("settings.toml");
        fs::write(&path, original).unwrap();
        let mut backend = test_backend();
        backend.dir = Some(dir.clone());
        for commands in [
            json!([{"name":" \t ","text":"valid"}]),
            json!([{"name":"valid","text":" \r\n\t"}]),
            json!([{"name":"invalid\nname","text":"valid"}]),
            json!([{"name":"invalid\u{7f}name","text":"valid"}]),
            json!([{"name":"valid","text":"invalid\u{1b}text"}]),
            json!([{"name":"valid","text":"invalid\u{0}text"}]),
            json!([{"name":"x".repeat(121),"text":"valid"}]),
            json!([{"name":"한".repeat(121),"text":"valid"}]),
            json!([{"name":"valid","text":"x".repeat(16 * 1024 + 1)}]),
            json!(vec![json!({"name":"valid","text":"valid"}); 129]),
            json!([{"name":"missing text"}]),
        ] {
            let response = rpc(
                &backend,
                &json!({"action":"save_quick_commands","commands":commands}),
            );
            assert_eq!(response["ok"], false, "{response}");
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
        let maximum = json!([{"name":"x".repeat(120),"text":"x".repeat(16 * 1024)}]);
        assert_eq!(
            rpc(
                &backend,
                &json!({"action":"save_quick_commands","commands":maximum})
            )["ok"],
            true
        );
        assert_eq!(
            rpc(
                &backend,
                &json!({"action":"set_quick_commands","commands":[{"name":"한".repeat(120),"text":"cargo check"}]})
            )["ok"],
            true
        );
        let maximum_count = json!(vec![json!({"name":"valid","text":"valid"}); 128]);
        assert_eq!(
            rpc(
                &backend,
                &json!({"action":"save_quick_commands","commands":maximum_count})
            )["ok"],
            true
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_quick_commands_normalizes_filters_caps_and_tolerates_missing_or_invalid_files() {
        assert!(load_quick_commands(None).is_empty());
        let dir = quick_commands_test_dir();
        assert!(load_quick_commands(Some(&dir)).is_empty());
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        fs::write(&path, "invalid [").unwrap();
        assert!(load_quick_commands(Some(&dir)).is_empty());
        fs::write(&path, "terminal_font_size = 15\n").unwrap();
        assert!(load_quick_commands(Some(&dir)).is_empty());
        let mut commands = vec![
            QuickCommandEntry {
                name: "  ".into(),
                text: "valid".into(),
            },
            QuickCommandEntry {
                name: "valid".into(),
                text: " \r\n\t".into(),
            },
        ];
        commands.extend((0..130).map(|i| QuickCommandEntry {
            name: format!(" command {i} "),
            text: "\r\n  /skill \r\nnext\rtail \r\n".into(),
        }));
        fs::write(
            &path,
            toml::to_string(&QuickCommandsFile {
                quick_commands: commands,
            })
            .unwrap(),
        )
        .unwrap();
        let loaded = load_quick_commands(Some(&dir));
        assert_eq!(loaded.len(), 128);
        assert_eq!(loaded.first().unwrap().name, "command 0");
        assert_eq!(loaded.first().unwrap().text, "  /skill \nnext\ntail ");
        assert_eq!(loaded.last().unwrap().name, "command 127");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn historical_approval_and_question_requests_fail_closed_before_input() {
        let backend = test_backend();
        // No Registry is present: these errors prove no attach or PTY write was attempted.
        for request in [
            r#"{"action":"approve","session":7,"value":"y"}"#,
            r#"{"action":"approve","session":7,"value":"n"}"#,
            r#"{"action":"answer_question","session":7,"selected":[0],"option_count":2}"#,
            r#"{"action":"answer_question","session":7,"selected":[1],"option_count":2,"multi_select":true,"custom_text":"Other"}"#,
        ] {
            for _ in 0..2 {
                let response: Value = serde_json::from_str(&backend.request(request)).unwrap();
                assert_eq!(response["ok"], false);
                assert!(
                    response["error"]
                        .as_str()
                        .unwrap()
                        .contains("Confirm in Term")
                );
            }
        }
    }

    #[test]
    fn prompt_accepts_one_prepared_photo_and_rejects_bad_preparation_before_input() {
        assert!(
            serde_json::from_str::<Action>(r#"{"action":"prompt","session":7,"text":"plain"}"#)
                .is_ok()
        );
        let request = r#"{"action":"prompt","session":7,"text":"image then text","photo":{"mime":"image/jpeg","data":"Zg=="}}"#;
        let Action::Prompt {
            text,
            photo: Some(photo),
            ..
        } = serde_json::from_str::<Action>(request).unwrap()
        else {
            panic!("prepared photo must survive JSON decoding");
        };
        assert_eq!(text, "image then text");
        assert_eq!(photo.mime, "image/jpeg");
        assert_eq!(photo.data, "Zg==");
        let backend = test_backend();
        for photo in [
            json!({"mime":"text/html","data":"Zg=="}),
            json!({"mime":"image/jpeg","data":"invalid"}),
        ] {
            let response: Value = serde_json::from_str(
                &backend.request(
                    &json!({"action":"prompt","session":7,"text":"keep draft","photo":photo})
                        .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(response["ok"], false);
        }
    }

    #[test]
    fn mobile_chat_small_append_pages_replay_with_original_display_ids() {
        use crate::agent_history::chat::{poll_transcript_file, replay_page};
        use krill_proto::agent_history::VaultAgent;
        let dir = std::env::temp_dir().join(format!("mobile-replay-pages-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        let mut offset = 0;
        let mut observed = Vec::new();
        for index in 0..300 {
            let text = if index == 48 || index == 49 {
                "same text".to_owned()
            } else {
                format!("message {index}")
            };
            writeln!(
                file,
                "{}",
                json!({"type":"user","message":{"role":"user","content":text}})
            )
            .unwrap();
            let snapshot = poll_transcript_file(VaultAgent::Claude, "sid", &path, offset);
            assert_eq!(snapshot.items.len(), 1);
            let end = snapshot.next_offset;
            observed.push((offset, end, chat_page_value(snapshot, offset).unwrap()));
            offset = end;
        }
        for (start, end, original) in &observed {
            // Reading after all appends would return up to 128 records; replay retains
            // the original one-record partition and ID rather than comparing text.
            let current = poll_transcript_file(VaultAgent::Claude, "sid", &path, *start);
            let replay = replay_page(current, *start, *end).unwrap();
            assert_eq!(chat_page_value(replay, *start).unwrap(), *original);
        }
        let a = observed.get(48).unwrap();
        let b = observed.get(49).unwrap();
        assert_eq!(a.2["items"][0]["text"], b.2["items"][0]["text"]);
        assert_ne!(a.2["items"][0]["id"], b.2["items"][0]["id"]);
        let action: Action = serde_json::from_value(json!({
            "action":"chat_poll","session":7,"offset":a.0,"end_offset":a.1
        }))
        .unwrap();
        assert!(matches!(action, Action::ChatPoll { end_offset: Some(end), .. } if end == a.1));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn mobile_chat_page_identity_is_additive_and_replays_without_changing_legacy_snapshot() {
        use krill_proto::agent_history::{ChatItem, ChatPollSnapshot};
        let snapshot = ChatPollSnapshot {
            items: vec![ChatItem {
                text: "stable".into(),
                ..ChatItem::default()
            }],
            next_offset: 64,
            bound: true,
            ..ChatPollSnapshot::default()
        };
        let legacy = serde_json::to_value(&snapshot).unwrap();
        assert!(legacy["items"][0].get("id").is_none());
        let page = chat_page_value(snapshot.clone(), 32).unwrap();
        assert_eq!(page, chat_page_value(snapshot.clone(), 32).unwrap());
        assert_eq!(page["items"][0]["id"], "32:0");
        assert_eq!(page["reply_mode"], "review_in_term");
        let reset = chat_page_value(
            ChatPollSnapshot {
                reset: true,
                ..snapshot
            },
            512,
        )
        .unwrap();
        assert_eq!(reset["page_start"], 0);
        assert_eq!(reset["items"][0]["id"], "0:0");
    }

    #[test]
    fn mobile_chat_page_hides_and_strips_quiet_marker_with_deterministic_replay_ids() {
        use crate::agent_history::chat::{poll_transcript_file, replay_page};
        use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot, VaultAgent};

        let snapshot = ChatPollSnapshot {
            items: vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "Why did it say [[KRILL_QUIET]]".into(),
                    at: "2026-11-28T00:00:01Z".into(),
                    ..ChatItem::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "  [[KRILL_QUIET]]  \n".into(),
                    at: "2026-11-28T00:00:02Z".into(),
                    ..ChatItem::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "All quiet on main.\n[[KRILL_QUIET]]\n[[KRILL_QUIET]]".into(),
                    at: "2026-11-28T00:00:03Z".into(),
                    ..ChatItem::default()
                },
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: "Use `[[KRILL_QUIET]]` when silent.".into(),
                    at: "2026-11-28T00:00:04Z".into(),
                    ..ChatItem::default()
                },
            ],
            next_offset: 128,
            bound: true,
            ..ChatPollSnapshot::default()
        };

        let page = chat_page_value(snapshot.clone(), 32).unwrap();
        assert_eq!(page, chat_page_value(snapshot, 32).unwrap());
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 3, "pure quiet assistant item must be omitted");

        // User prompt mentioning/ending with [[KRILL_QUIET]] is preserved verbatim.
        assert_eq!(items[0]["id"], "32:0");
        assert_eq!(items[0]["text"], "Why did it say [[KRILL_QUIET]]");
        assert_eq!(items[0]["at"], "2026-11-28T00:00:01Z");

        // Prose + trailing quiet keeps original snapshot index 2 and aligned timestamp.
        assert_eq!(items[1]["id"], "32:2");
        assert_eq!(items[1]["text"], "All quiet on main.");
        assert_eq!(items[1]["at"], "2026-11-28T00:00:03Z");

        // Mid-sentence/backtick-wrapped mention is untouched and keeps original index 3.
        assert_eq!(items[2]["id"], "32:3");
        assert_eq!(items[2]["text"], "Use `[[KRILL_QUIET]]` when silent.");
        assert_eq!(items[2]["at"], "2026-11-28T00:00:04Z");

        // End-to-end transcript replay determinism across pages containing quiet replies.
        let dir = std::env::temp_dir().join(format!("mobile-quiet-replay-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        let records = [
            json!({"type":"user","timestamp":"2026-11-28T01:00:00Z","message":{"role":"user","content":"Check inbox [[KRILL_QUIET]]"}}),
            json!({"type":"assistant","timestamp":"2026-11-28T01:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"[[KRILL_QUIET]]"}]}}),
            json!({"type":"assistant","timestamp":"2026-11-28T01:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"Nothing urgent.\n[[KRILL_QUIET]]"}]}}),
        ];
        for rec in &records {
            writeln!(file, "{rec}").unwrap();
        }
        let raw_snap = poll_transcript_file(VaultAgent::Claude, "sid-q", &path, 0);
        // Raw transcript polling must retain [[KRILL_QUIET]] for backend quiet-turn suppression.
        assert_eq!(raw_snap.items.len(), 3);
        assert!(krill_proto::bots::is_quiet_reply(&raw_snap.items[1].text));
        assert!(krill_proto::bots::is_quiet_reply(&raw_snap.items[2].text));
        let end_page1 = raw_snap.next_offset;
        let first_page = chat_page_value(raw_snap, 0).unwrap();
        assert_eq!(first_page["items"].as_array().unwrap().len(), 2);
        assert_eq!(first_page["items"][0]["id"], "0:0");
        assert_eq!(first_page["items"][1]["id"], "0:2");
        assert_eq!(first_page["items"][1]["text"], "Nothing urgent.");

        // Append more turns later and verify replaying [0, end_page1) is byte-identical.
        writeln!(
            file,
            "{}",
            json!({"type":"assistant","timestamp":"2026-11-28T01:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"Later update"}]}})
        )
        .unwrap();
        let current = poll_transcript_file(VaultAgent::Claude, "sid-q", &path, 0);
        let replayed = replay_page(current, 0, end_page1).unwrap();
        assert_eq!(chat_page_value(replayed, 0).unwrap(), first_page);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bracketed_paste_and_question_keystroke_planner_work() {
        assert_eq!(
            format_bracketed_paste("hi\x1b[201~\nthere"),
            b"\x1b[200~hi[201~\nthere\x1b[201~"
        );
        // 단일 선택 2번째(인덱스 1): Down 1번 + Enter
        let single = plan_question_keystrokes(&[1], 3, false, None, true).unwrap();
        assert_eq!(single, vec![b"\x1b[B".to_vec(), b"\r".to_vec()]);

        // TUI에서 이미 2번째(인덱스 1)로 커서가 내려간 상태에서 1번째(인덱스 0)를 고르면 Up 1번 + Enter
        let screen = "Which option?\n  1. First\n❯ 2. Second\n  3. Third\n";
        let detected = detect_question_cursor_index(screen, 3);
        assert_eq!(detected, 1);
        let relative_up =
            plan_question_keystrokes_from(&[0], 3, false, None, true, detected).unwrap();
        assert_eq!(relative_up, vec![b"\x1b[A".to_vec(), b"\r".to_vec()]);

        // 다중 선택 [0, 2]: Space, Down, Down, Space, Enter
        let multi = plan_question_keystrokes(&[2, 0], 3, true, None, true).unwrap();
        assert_eq!(
            multi,
            vec![
                b" ".to_vec(),
                b"\x1b[B".to_vec(),
                b"\x1b[B".to_vec(),
                b" ".to_vec(),
                b"\r".to_vec()
            ]
        );

        // 커스텀 텍스트 입력(옵션 2개 뒤 Other): Down, Down, Enter, Paste, Enter
        let custom = plan_question_keystrokes(&[], 2, false, Some("직접 입력"), true).unwrap();
        assert_eq!(
            custom,
            vec![
                b"\x1b[B".to_vec(),
                b"\x1b[B".to_vec(),
                b"\r".to_vec(),
                b"\x1b[200~\xec\xa7\x81\xec\xa0\x91 \xec\x9e\x85\xeb\xa0\xa5\x1b[201~".to_vec(),
                b"\r".to_vec(),
            ]
        );
    }

    #[test]
    fn snapshot_groups_use_deepest_path_components_and_keep_empty_repositories() {
        let repositories = vec![
            control::RepositoryTrees {
                repo: b"/repo".to_vec(),
                worktrees: vec![b"/repo/a".to_vec(), b"/repo/a/nested".to_vec()],
            },
            control::RepositoryTrees {
                repo: b"/empty".to_vec(),
                worktrees: vec![],
            },
        ];
        let group = session_group(SessionId(1), b"/repo/a/nested/src", &repositories);
        assert_eq!(group.repo_key, Some(hex(b"/repo")));
        assert_eq!(group.worktree_key, hex(b"/repo/a/nested"));
        assert_eq!(group.label.as_deref(), Some("nested"));
        assert_eq!(group.path.as_deref(), Some("/repo/a/nested"));
        let group = session_group(SessionId(2), b"/repo/abc", &repositories);
        assert_eq!(group.repo_key, None);
        assert_eq!(group.worktree_key, hex(b"/repo/abc"));
        let outside = session_group(SessionId(3), b"/outside/sub", &repositories);
        assert_eq!(outside.repo_key, None);
        assert_eq!(outside.path.as_deref(), Some("/outside/sub"));
        let listed =
            super::super::workspaces::Catalog::load(None, &repositories).repositories_json();
        let empty = listed
            .iter()
            .find(|repo| repo["key"] == hex(b"/empty"))
            .unwrap();
        assert_eq!(empty["worktree_keys"], json!([]));
    }

    #[test]
    fn snapshot_group_keys_preserve_non_utf8_bytes_and_unknown_sessions() {
        let first = session_group(SessionId(1), b"/tmp/\xff", &[]);
        let second = session_group(SessionId(2), b"/tmp/\xfe", &[]);
        assert_eq!(first.path, second.path);
        assert_ne!(first.worktree_key, second.worktree_key);
        let first = session_group(SessionId(1), &[], &[]);
        let second = session_group(SessionId(2), &[], &[]);
        assert_ne!(first.worktree_key, second.worktree_key);
        assert!(first.repo_key.is_none());
        assert!(first.path.is_none());
        assert!(first.label.is_none());
    }

    #[test]
    fn snapshot_agents_follow_registry_profiles_in_standard_order() {
        let agents_json = |dir: Option<&Path>| -> Value {
            format_agents_json(
                crate::agent::control::Control::new(dir)
                    .agents()
                    .ok()
                    .as_ref(),
            )
        };
        let ids = |v: Value| -> Vec<String> {
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["id"].as_str().map(str::to_owned))
                .collect()
        };
        let builtin = agents_json(None);
        assert_eq!(builtin[0]["id"], "claude");
        assert_eq!(builtin[0]["name"], "Claude Code");
        assert!(builtin[0]["installed"].is_boolean());
        assert_eq!(
            ids(builtin),
            ["claude", "codex", "agy", "cursor", "opencode"]
        );
        let dir = std::env::temp_dir().join(format!("mk-pwa-agents-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(krill_proto::agent::FILE_NAME),
            "[agent.my-bot]\nname = \"My Bot\"\nlaunch = [\"my-bot\"]\n",
        )
        .unwrap();
        let user = agents_json(Some(&dir));
        assert_eq!(
            user.as_array().unwrap().last(),
            Some(&json!({"id":"my-bot","name":"My Bot","installed":false}))
        );
        fs::write(dir.join(krill_proto::agent::FILE_NAME), "not toml [").unwrap();
        assert_eq!(agents_json(Some(&dir)), json!([]));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mobile_git_paths_untracked_and_unborn_head_have_real_patches() {
        let dir = std::env::temp_dir().join(format!("mk-mobile-git-audit-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(dir.join("sub")).unwrap();
        let root = fs::canonicalize(&dir).unwrap();
        let cwd = root.join("sub");
        assert_eq!(
            git_root(&cwd).unwrap_err().to_string(),
            "Not a Git repository"
        );
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(cwd.join("a.txt"), "one\ntwo").unwrap();
        assert_eq!(git_root(&cwd).unwrap(), root);
        let files = vec!["sub/a.txt".to_owned()];
        for raw in [
            "sub/a.txt".to_owned(),
            "a.txt".into(),
            "./a.txt".into(),
            cwd.join("a.txt").to_string_lossy().into_owned(),
            dir.join("sub/a.txt").to_string_lossy().into_owned(),
        ] {
            assert_eq!(
                git_relative_path(&root, &cwd, &raw, &files).as_deref(),
                Some("sub/a.txt"),
                "{raw}"
            );
        }
        assert!(git_relative_path(&root, &cwd, "../../escape", &files).is_none());
        // A truncated status list still permits a valid cwd-relative path.
        assert_eq!(
            git_relative_path(&root, &cwd, "./a.txt", &[]).as_deref(),
            Some("sub/a.txt")
        );
        let patch = read_patch(&root, "sub/a.txt").unwrap();
        assert!(
            patch.starts_with("--- /dev/null\n+++ b/sub/a.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n"),
            "{patch}"
        );
        assert!(patch.contains("\\ No newline at end of file"));
        assert!(
            Command::new("git")
                .args(["add", "sub/a.txt"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        let staged = read_patch(&root, "sub/a.txt").unwrap();
        assert!(staged.contains("+one"), "{staged}");
        assert!(
            Command::new("git")
                .args([
                    "-c",
                    "user.email=fixture@example.com",
                    "-c",
                    "user.name=Fixture",
                    "commit",
                    "-qm",
                    "fixture"
                ])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(cwd.join("a.txt"), "changed\n").unwrap();
        assert!(read_patch(&root, "sub/a.txt").unwrap().contains("+changed"));
        fs::remove_file(cwd.join("a.txt")).unwrap();
        assert_eq!(
            git_relative_path(&root, &cwd, "./a.txt", &files).as_deref(),
            Some("sub/a.txt")
        );
        assert!(
            read_patch(&root, "sub/a.txt")
                .unwrap()
                .contains("--- a/sub/a.txt")
        );
        fs::write(root.join("binary"), b"a\0b").unwrap();
        assert!(
            read_patch(&root, "binary")
                .unwrap()
                .contains("Binary files")
        );
        fs::write(root.join("large"), vec![b'x'; 128 * 1024 + 1]).unwrap();
        assert!(read_patch(&root, "large").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("binary"), root.join("link")).unwrap();
            assert_eq!(
                git_relative_path(&root, &cwd, root.join("link").to_str().unwrap(), &[]).as_deref(),
                Some("link")
            );
            assert!(read_patch(&root, "link").unwrap().is_empty());
            std::os::unix::fs::symlink(&root, dir.with_extension("alias")).unwrap();
            assert_eq!(
                git_relative_path(
                    &root,
                    &cwd,
                    dir.with_extension("alias")
                        .join("sub/a.txt")
                        .to_str()
                        .unwrap(),
                    &files
                )
                .as_deref(),
                Some("sub/a.txt")
            );
            fs::remove_file(dir.with_extension("alias")).unwrap();
        }
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn mobile_git_cache_stays_bounded_even_for_late_background_results() {
        let backend = test_backend();
        for i in 0..100 {
            cache_git_summary(
                &backend.git_cache,
                PathBuf::from(format!("/fixture/{i}")),
                json!(i),
            );
        }
        let cache = crate::session::lock(&backend.git_cache);
        assert_eq!(cache.len(), 64);
        assert!(cache.contains_key(Path::new("/fixture/99")));
        assert!(!cache.contains_key(Path::new("/fixture/0")));
    }
    fn test_backend() -> Backend {
        Backend::new(
            Weak::new(),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        )
    }

    #[test]
    #[cfg(unix)] // git CLI
    fn card_git_skips_non_repositories_dedups_cwds_and_expires_cache() {
        let outside = session_group(SessionId(1), b"/tmp/not-a-repo", &[]);
        assert_eq!(git_cwd(b"/tmp/not-a-repo", &outside), None);
        assert_eq!(git_cwd(&[], &session_group(SessionId(2), &[], &[])), None);

        let dir = std::env::temp_dir().join(format!("mk-pwa-git-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&["init", "-q", "-b", "card"]);
        fs::write(dir.join("f"), "a\n").unwrap();
        git(&["add", "f"]);
        git(&["commit", "-qm", "f"]);
        fs::write(dir.join("f"), "a\nb\n").unwrap();
        let repositories = vec![control::RepositoryTrees {
            repo: dir.as_os_str().as_bytes().to_vec(),
            worktrees: vec![dir.as_os_str().as_bytes().to_vec()],
        }];
        let inside = session_group(SessionId(3), dir.as_os_str().as_bytes(), &repositories);
        assert_eq!(
            git_cwd(dir.as_os_str().as_bytes(), &inside),
            Some(dir.clone())
        );

        let backend = test_backend();
        let expected = json!({"branch":"card","added":1,"deleted":0});
        let first = backend.git_summaries([dir.clone(), dir.clone()]);
        assert_eq!(first.len(), 1, "same cwd shares one query");
        assert_eq!(first[&dir], expected);
        fs::write(dir.join("f"), "a\nb\nc\n").unwrap();
        assert_eq!(
            backend.git_summaries([dir.clone()])[&dir],
            expected,
            "cached"
        );
        for (at, _) in crate::session::lock(&backend.git_cache).values_mut() {
            *at = Instant::now().checked_sub(GIT_TTL).unwrap();
        }
        assert_eq!(
            backend.git_summaries([dir.clone()])[&dir],
            json!({"branch":"card","added":2,"deleted":0}),
            "expired entry is queried again"
        );
        let missing = dir.join("missing");
        assert_eq!(
            backend.git_summaries([missing.clone()])[&missing],
            Value::Null
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(unix)] // git CLI shell alias gates the shared queue for this cwd.
    fn card_git_swr_returns_cold_and_expired_values_before_background_refresh() {
        let dir = std::env::temp_dir().join(format!("mk-pwa-git-swr-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let output = Command::new("git")
            .args(["init", "-q", "-b", "swr"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let backend = test_backend();
        let expected = json!({"branch":"swr","added":0,"deleted":0});
        let stale = json!({"branch":"old","added":7,"deleted":3});
        for generation in 1..=2 {
            if generation == 2 {
                crate::session::lock(&backend.git_cache).insert(
                    dir.clone(),
                    (Instant::now().checked_sub(GIT_TTL).unwrap(), stale.clone()),
                );
            }
            // Keep the real Git query queued until both immediate responses are checked.
            let gate = crate::git::queue().unwrap().submit(dir.clone(), [
                "-c", "alias.swr-gate=!touch .git/swr-started; while test ! -e .git/swr-release; do sleep 0.01; done",
                "swr-gate",
            ]);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !dir.join(".git/swr-started").exists() {
                assert!(Instant::now() < deadline, "queue gate did not start");
                thread::sleep(Duration::from_millis(5));
            }
            let started = Instant::now();
            let found = backend.git_summaries_swr([dir.clone(), dir.clone()]);
            assert!(started.elapsed() < Duration::from_millis(500));
            assert_eq!(found.len(), 1);
            let immediate = if generation == 1 {
                Value::Null
            } else {
                stale.clone()
            };
            assert_eq!(found[&dir], immediate);
            assert_eq!(backend.git_summaries_swr([dir.clone()])[&dir], immediate);
            assert_eq!(crate::session::lock(&backend.git_inflight).len(), 1);
            assert_eq!(backend.git_revision.load(Ordering::Relaxed), generation - 1);
            fs::remove_file(dir.join(".git/swr-started")).unwrap();
            fs::write(dir.join(".git/swr-release"), "").unwrap();
            assert!(
                gate.recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap()
                    .status
                    .success()
            );
            fs::remove_file(dir.join(".git/swr-release")).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while backend.git_revision.load(Ordering::Relaxed) < generation {
                assert!(
                    Instant::now() < deadline,
                    "background refresh did not complete"
                );
                thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(backend.git_revision.load(Ordering::Relaxed), generation);
            assert!(crate::session::lock(&backend.git_inflight).is_empty());
            assert_eq!(crate::session::lock(&backend.git_cache)[&dir].1, expected);
            assert_eq!(backend.git_summaries_swr([dir.clone()])[&dir], expected);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn slow_repo_does_not_block_healthy_git_summary_push_and_reuses_clean_watch() {
        let root =
            std::env::temp_dir().join(format!("mk-pwa-git-swr-isolation-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();

        let slow = root.join("slow-repo");
        let healthy = root.join("healthy-repo");
        for (repo, branch) in [(&slow, "slow-br"), (&healthy, "healthy-br")] {
            fs::create_dir_all(repo).unwrap();
            let out = Command::new("git")
                .args(["init", "-q", "-b", branch])
                .current_dir(repo)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            fs::write(repo.join("f.txt"), "one\n").unwrap();
            for args in [
                vec!["-c", "user.name=t", "-c", "user.email=t@t", "add", "f.txt"],
                vec![
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    "init",
                ],
            ] {
                let st = Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .unwrap();
                assert!(st.success());
            }
        }

        // 1. Out-of-order completion: submit [slow, healthy] while slow is gated on GitQueue.
        // Healthy must complete and bump git_revision immediately BEFORE slow is released!
        let backend = test_backend();
        let gate = crate::git::queue().unwrap().submit(
            slow.clone(),
            [
                "-c",
                "alias.swr-iso-gate=!touch .git/iso-started; while test ! -e .git/iso-release; do sleep 0.01; done",
                "swr-iso-gate",
            ],
        );
        let wait_started = Instant::now() + Duration::from_secs(5);
        while !slow.join(".git/iso-started").exists() {
            assert!(Instant::now() < wait_started, "slow gate did not start");
            thread::sleep(Duration::from_millis(5));
        }

        let initial = backend.git_summaries_swr([slow.clone(), healthy.clone()]);
        assert_eq!(initial[&slow], Value::Null);
        assert_eq!(initial[&healthy], Value::Null);

        let wait_healthy = Instant::now() + Duration::from_secs(3);
        while crate::session::lock(&backend.git_cache)
            .get(&healthy)
            .is_none()
        {
            assert!(
                Instant::now() < wait_healthy,
                "healthy sibling must complete out-of-order while slow repo is still blocked"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            crate::session::lock(&backend.git_cache)[&healthy].1,
            json!({"branch":"healthy-br","added":0,"deleted":0})
        );
        assert!(
            backend.git_revision.load(Ordering::Relaxed) >= 1,
            "healthy completion must bump git_revision immediately"
        );
        assert!(
            crate::session::lock(&backend.git_inflight).contains(&slow),
            "slow repo should still be in flight while healthy already published"
        );

        fs::write(slow.join(".git/iso-release"), "").unwrap();
        assert!(
            gate.recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .status
                .success()
        );
        let wait_slow = Instant::now() + Duration::from_secs(5);
        while !crate::session::lock(&backend.git_inflight).is_empty() {
            assert!(Instant::now() < wait_slow, "slow repo did not finish");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            crate::session::lock(&backend.git_cache)[&slow].1,
            json!({"branch":"slow-br","added":0,"deleted":0})
        );

        // 2. Clean FS-watcher snapshot reuse via Registry: git_summaries_swr returns fresh data
        // synchronously with zero git_inflight and Request::GitChanges also reuses the snapshot.
        let reg = Arc::new(Registry::new(None, None));
        let watch_req = krill_proto::git::GitWatchRequest {
            repo: healthy.as_os_str().as_bytes().to_vec(),
            visible: true,
            since: 0,
            force: false,
        };
        let wait_watch = Instant::now() + Duration::from_secs(20);
        loop {
            if let control::Reply::GitWatch(krill_proto::git::GitWatchReply::Changed { .. }) =
                reg.handle_control_mobile(control::Request::GitWatch(watch_req.clone()))
            {
                break;
            }
            assert!(Instant::now() < wait_watch, "watch did not settle");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            reg.cached_git_changes_if_clean(&healthy).is_some(),
            "registry must expose clean active watch snapshot"
        );
        let control::Reply::GitChanges(reused_changes) =
            reg.handle_control_mobile(control::Request::GitChanges {
                repo: healthy.as_os_str().as_bytes().to_vec(),
            })
        else {
            panic!("expected GitChanges reply");
        };
        assert!(reused_changes.files.is_empty());
        let watched_backend = Backend::new(
            Arc::downgrade(&reg),
            None,
            ServerHello {
                proto_min: krill_proto::ipc::PROTO_MIN,
                proto_max: krill_proto::ipc::PROTO_MAX,
                features: krill_proto::ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let reused = watched_backend.git_summaries_swr([healthy.clone()]);
        assert_eq!(
            reused[&healthy],
            json!({"branch":"healthy-br","added":0,"deleted":0})
        );
        assert!(
            crate::session::lock(&watched_backend.git_inflight).is_empty(),
            "clean watch reuse must not schedule a redundant background git fetch"
        );
        let _ = reg.handle_control_mobile(control::Request::GitWatch(
            krill_proto::git::GitWatchRequest {
                visible: false,
                ..watch_req
            },
        ));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn host_metadata_reports_only_actual_hostname_and_platform() {
        let host = host_metadata();
        let expected = Command::new(if cfg!(windows) {
            "hostname.exe"
        } else {
            "/bin/hostname"
        })
        .output()
        .unwrap();
        assert_eq!(
            host["display_name"],
            String::from_utf8(expected.stdout).unwrap().trim()
        );
        assert_eq!(host["platform"], std::env::consts::OS);
    }

    #[test]
    fn terminal_actions_reject_phone_supplied_paths_and_programs() {
        for request in [
            r#"{"action":"create_terminal","cwd_session":1,"cwd":"/tmp"}"#,
            r#"{"action":"create_terminal","cwd_session":1,"program":"/bin/sh"}"#,
            r#"{"action":"close_terminal","session":1,"extra":true}"#,
        ] {
            assert!(
                serde_json::from_str::<Action>(request).is_err(),
                "{request}"
            );
        }
        // 생성 출처는 기존 세션 또는 등록 워크스페이스 중 하나다.
        for request in [
            r#"{"action":"create_terminal","cwd_session":1}"#,
            r#"{"action":"create_terminal","workspace":"registered-key"}"#,
        ] {
            assert!(serde_json::from_str::<Action>(request).is_ok(), "{request}");
        }
        for request in [
            r#"{"action":"create_terminal"}"#,
            r#"{"action":"create_terminal","cwd_session":1,"workspace":"key"}"#,
        ] {
            let reply: Value = serde_json::from_str(&test_backend().request(request)).unwrap();
            assert_eq!(reply["ok"], false, "{request}");
        }
    }

    #[test]
    fn terminal_creation_requires_one_registered_workspace_or_session() {
        let backend = test_backend();
        for request in [
            r#"{"action":"create_terminal"}"#,
            r#"{"action":"create_terminal","cwd_session":1,"workspace":"key"}"#,
            r#"{"action":"create_workspace","repository":"key","name":" "}"#,
        ] {
            let reply: Value = serde_json::from_str(&backend.request(request)).unwrap();
            assert_eq!(reply["ok"], false, "{request}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn create_workspace_on_non_git_folder_project_spawns_session_and_records_title() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};

        let dir = std::env::temp_dir().join(format!("mk-pwa-folder-ws-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let state_dir = dir.join("state");
        let folder = dir.join("구글드라이브").join("내 드라이브");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&folder).unwrap();
        let canonical_folder = fs::canonicalize(&folder).unwrap();
        fs::write(
            state_dir.join("projects.toml"),
            format!(
                "[[projects]]\nid = \"gdrive\"\nname = \"구글드라이브\"\npath = {:?}\nkind = \"folder\"\n",
                canonical_folder.to_string_lossy()
            ),
        )
        .unwrap();

        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for message in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&message.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let registry = Arc::new(Registry::new(Some((holder, vec![])), Some(&state_dir)));
        let reader_reg = Arc::clone(&registry);
        let reader = std::thread::spawn(move || reader_reg.run_holder(link));
        let holder_worker = std::thread::spawn(move || {
            let packet = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn { req, id, cwd, .. } = ToHolder::decode(packet.frame()).unwrap()
            else {
                panic!("expected Spawn");
            };
            let (master, _pty) = UnixStream::pair().unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req,
                        id,
                        pid: std::process::id(),
                    }
                    .encode()
                    .unwrap(),
                    &[master.as_fd()],
                )
                .unwrap();
            cwd
        });

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&state_dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let repo_key = hex(canonical_folder.as_os_str().as_bytes());
        let request = json!({
            "action": "create_workspace",
            "repository": repo_key,
            "name": "보험",
        })
        .to_string();
        let reply: Value = serde_json::from_str(&backend.request(&request)).unwrap();
        let spawned_cwd = holder_worker.join().unwrap();
        reader.join().unwrap();

        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["data"]["workspace"], repo_key);
        assert_eq!(
            reply["data"]["path"],
            canonical_folder.to_string_lossy().as_ref()
        );
        assert_eq!(reply["data"]["branch"], "보험");
        assert_eq!(spawned_cwd, canonical_folder.as_os_str().as_bytes());
        let session_id = reply["data"]["session"].as_u64().expect("session spawned");
        let titles = krill_proto::git::load_session_auto_titles(&state_dir);
        assert_eq!(
            titles.get(&SessionId(session_id)).map(String::as_str),
            Some("보험")
        );

        drop(backend);
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(unix)]
    fn snapshot_and_session_reads_populate_from_live_registry_in_process() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};

        let dir = std::env::temp_dir().join(format!("mk-pwa-live-snap-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let state_dir = dir.join("state");
        let repo_dir = dir.join("repo");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&repo_dir).unwrap();
        let canonical_repo = fs::canonicalize(&repo_dir).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&canonical_repo)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            state_dir.join("projects.toml"),
            format!(
                "[[projects]]\nid = \"repo\"\nname = \"Repo\"\npath = {:?}\n",
                canonical_repo.to_string_lossy()
            ),
        )
        .unwrap();
        fs::write(
            state_dir.join(krill_proto::agent::FILE_NAME),
            "[agent.my-bot]\nname = \"My Bot\"\nlaunch = [\"my-bot\"]\n",
        )
        .unwrap();

        let mut child = Command::new("/bin/sleep")
            .arg("60")
            .current_dir(&canonical_repo)
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for message in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&message.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let registry = Arc::new(Registry::new(Some((holder, vec![])), Some(&state_dir)));
        let reader_reg = Arc::clone(&registry);
        let reader = std::thread::spawn(move || reader_reg.run_holder(link));
        let holder_worker = std::thread::spawn(move || {
            let packet = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn { req, id, cwd, .. } = ToHolder::decode(packet.frame()).unwrap()
            else {
                panic!("expected Spawn");
            };
            let (master, pty) = UnixStream::pair().unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req,
                        id,
                        pid: child_pid,
                    }
                    .encode()
                    .unwrap(),
                    &[master.as_fd()],
                )
                .unwrap();
            (cwd, pty)
        });

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&state_dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let repo_key = hex(canonical_repo.as_os_str().as_bytes());
        let create_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "create_terminal",
                    "workspace": repo_key,
                    "agent": "my-bot",
                })
                .to_string(),
            ),
        )
        .unwrap();
        let (spawned_cwd, _pty) = holder_worker.join().unwrap();
        reader.join().unwrap();

        assert_eq!(create_reply["ok"], true, "{create_reply}");
        assert_eq!(spawned_cwd, canonical_repo.as_os_str().as_bytes());
        let session_id = create_reply["data"]["session"]
            .as_u64()
            .expect("session id");

        let snap: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap["ok"], true, "{snap}");
        let sessions = snap["data"]["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], session_id);
        assert_eq!(sessions[0]["exited"], false);
        assert_eq!(sessions[0]["agent"], "my-bot");
        assert_eq!(sessions[0]["profile_id"], "my-bot");
        assert_eq!(
            sessions[0]["cwd"],
            canonical_repo.to_string_lossy().as_ref()
        );
        assert_eq!(sessions[0]["repo_key"], repo_key);

        let repositories = snap["data"]["repositories"].as_array().unwrap();
        assert_eq!(repositories.len(), 1);
        assert_eq!(repositories[0]["key"], repo_key);

        let workspaces = snap["data"]["workspaces"].as_array().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(
            workspaces[0]["path"],
            canonical_repo.to_string_lossy().as_ref()
        );

        let agents = snap["data"]["agents"].as_array().unwrap();
        assert_eq!(
            agents.first().and_then(|a| a.get("id")),
            Some(&json!("claude"))
        );
        assert_eq!(
            agents.first().and_then(|a| a.get("name")),
            Some(&json!("Claude Code"))
        );
        assert!(
            agents
                .first()
                .and_then(|a| a.get("installed"))
                .is_some_and(Value::is_boolean)
        );
        assert_eq!(
            agents.last(),
            Some(&json!({"id":"my-bot","name":"My Bot","installed":false}))
        );

        assert_eq!(backend.cwd(session_id).unwrap(), canonical_repo);
        assert_eq!(
            backend.cwd(session_id + 999).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let context = backend.composer_context(session_id).unwrap();
        assert_eq!(context.cwd, canonical_repo);
        assert_eq!(context.agent, "my-bot");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::lock(&backend.git_inflight).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        drop(backend);
        drop(registry);
        child.kill().ok();
        child.wait().ok();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(unix)]
    fn mobile_interrupt_writes_ctrl_c_only_while_session_is_working() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use krill_proto::hook::{EventId, HookEvent, Input};
        use std::io::Read as _;

        struct Cleanup {
            child: Option<std::process::Child>,
            dir: std::path::PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(child) = self.child.as_mut() {
                    child.kill().ok();
                    child.wait().ok();
                }
                fs::remove_dir_all(&self.dir).ok();
            }
        }

        let dir = std::env::temp_dir().join(format!("mk-pwa-interrupt-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let mut cleanup = Cleanup {
            child: None,
            dir: dir.clone(),
        };
        let state_dir = dir.join("state");
        let repo_dir = dir.join("repo");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&repo_dir).unwrap();
        let canonical_repo = fs::canonicalize(&repo_dir).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&canonical_repo)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            state_dir.join("projects.toml"),
            format!(
                "[[projects]]\nid = \"repo\"\nname = \"Repo\"\npath = {:?}\n",
                canonical_repo.to_string_lossy()
            ),
        )
        .unwrap();

        let child = Command::new("/bin/sleep")
            .arg("60")
            .current_dir(&canonical_repo)
            .spawn()
            .unwrap();
        let child_pid = child.id();
        cleanup.child = Some(child);
        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for message in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&message.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let registry = Arc::new(Registry::new(Some((holder, vec![])), Some(&state_dir)));
        let reader_reg = Arc::clone(&registry);
        let reader = std::thread::spawn(move || reader_reg.run_holder(link));
        let holder_worker = std::thread::spawn(move || {
            let packet = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn { req, id, .. } = ToHolder::decode(packet.frame()).unwrap() else {
                panic!("expected Spawn");
            };
            let (master, pty) = UnixStream::pair().unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req,
                        id,
                        pid: child_pid,
                    }
                    .encode()
                    .unwrap(),
                    &[master.as_fd()],
                )
                .unwrap();
            (holder_link, master, pty)
        });

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&state_dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let repo_key = hex(canonical_repo.as_os_str().as_bytes());
        let create_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "create_terminal",
                    "workspace": repo_key,
                })
                .to_string(),
            ),
        )
        .unwrap();
        let (holder_link, master, mut pty) = holder_worker.join().unwrap();
        drop(master);
        pty.set_nonblocking(true).unwrap();

        let session_id = create_reply["data"]["session"]
            .as_u64()
            .expect("session id");
        let snap: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap["data"]["capabilities"]["chat_interrupt"], true);

        // Unknown / idle sessions must not receive Ctrl+C.
        let mut buf = [0u8; 16];
        let idle_reply: Value = serde_json::from_str(
            &backend.request(&json!({"action": "interrupt", "session": session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(
            idle_reply,
            json!({"ok": true, "data": {"interrupted": false, "session_state": "Unknown"}})
        );
        assert_eq!(
            pty.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let missing_reply: Value = serde_json::from_str(
            &backend
                .request(&json!({"action": "interrupt", "session": session_id + 999}).to_string()),
        )
        .unwrap();
        assert_eq!(
            missing_reply,
            json!({"ok": true, "data": {"interrupted": false, "session_state": "Unknown"}})
        );

        // Working TUI agent session (`claude`) receives single Esc (b"\x1b") and returns
        // {"interrupted": true}, and a rapid follow-up Esc within 50ms is not blocked by PasteGuard.
        registry
            .record_test_hook(
                SessionId(session_id),
                &HookEvent {
                    id: EventId {
                        pid: child_pid,
                        unix_ns: 1_000,
                    },
                    agent: "claude".into(),
                    ppid: child_pid,
                    input: Input::Complete,
                    payload: br#"{"hook_event_name":"UserPromptSubmit"}"#.to_vec(),
                },
            )
            .unwrap();
        let working_reply: Value = serde_json::from_str(
            &backend.request(&json!({"action": "interrupt", "session": session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(
            working_reply,
            json!({"ok": true, "data": {"interrupted": true, "session_state": "Working"}})
        );
        let n = pty.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b");

        let rapid_reply: Value = serde_json::from_str(
            &backend.request(&json!({"action": "interrupt", "session": session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(
            rapid_reply,
            json!({"ok": true, "data": {"interrupted": true, "session_state": "Working"}})
        );
        let n = pty.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x1b");

        // Working non-agent / raw shell session receives Ctrl+C (b"\x03").
        registry
            .record_test_hook(
                SessionId(session_id),
                &HookEvent {
                    id: EventId {
                        pid: child_pid,
                        unix_ns: 1_500,
                    },
                    agent: "zsh".into(),
                    ppid: child_pid,
                    input: Input::Complete,
                    payload: br#"{"hook_event_name":"UserPromptSubmit"}"#.to_vec(),
                },
            )
            .unwrap();
        let shell_reply: Value = serde_json::from_str(
            &backend.request(&json!({"action": "interrupt", "session": session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(
            shell_reply,
            json!({"ok": true, "data": {"interrupted": true, "session_state": "Working"}})
        );
        let n = pty.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"\x03");

        // Late interrupt arriving after Working finished (Done) writes 0 bytes and returns false.
        registry
            .record_test_hook(
                SessionId(session_id),
                &HookEvent {
                    id: EventId {
                        pid: child_pid,
                        unix_ns: 2_000,
                    },
                    agent: "claude".into(),
                    ppid: child_pid,
                    input: Input::Complete,
                    payload: br#"{"hook_event_name":"Stop"}"#.to_vec(),
                },
            )
            .unwrap();
        let late_reply: Value = serde_json::from_str(
            &backend.request(&json!({"action": "interrupt", "session": session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(
            late_reply,
            json!({"ok": true, "data": {"interrupted": false, "session_state": "Done"}})
        );
        assert_eq!(
            pty.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::lock(&backend.git_inflight).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        drop(holder_link);
        reader.join().unwrap();
        drop(backend);
        drop(registry);
    }

    #[test]
    fn photo_decoder_bounds_and_malformed_data() {
        for (encoded, plain) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("8J+MjQ==", "🌍"),
        ] {
            assert_eq!(decode_base64(encoded).unwrap(), plain.as_bytes());
        }
        for encoded in ["Z", "Zh==", "Zm9=", "Z g==", "Zg==a", "☀"] {
            assert!(decode_base64(encoded).is_err(), "{encoded}");
        }
        assert!(decode_base64(&"A".repeat(700_001)).is_err());
        assert!(save_photo("text/html", "Zg==").is_err());
        assert!(save_photo("image/png", "").is_err());
        assert!(save_photo("image/png", &"A".repeat(699_996)).is_err());
    }

    #[test]
    fn workflow_errors_are_bounded_and_json() {
        let backend = test_backend();
        for request in [
            "",
            "{}",
            "{\"action\":\"unknown\"}",
            "{\"action\":\"snapshot\",\"extra\":true}",
        ] {
            let result: Value = serde_json::from_str(&backend.request(request)).unwrap();
            assert_eq!(result["ok"], false);
        }
        assert!(backend.request(&" ".repeat(750_001)).len() < 200);
    }

    #[test]
    #[cfg(unix)] // /bin/sh
    fn subprocess_output_and_time_are_bounded() {
        let mut good = Command::new("/bin/sh");
        good.args(["-c", "printf hello"]);
        assert_eq!(
            bounded_command(&mut good, Duration::from_secs(1), 5).unwrap(),
            b"hello"
        );
        let mut large = Command::new("/bin/sh");
        large.args(["-c", "printf hello"]);
        assert!(bounded_command(&mut large, Duration::from_secs(1), 4).is_err());
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "exec sleep 1"]);
        assert_eq!(
            bounded_command(&mut slow, Duration::from_millis(10), 10)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_subprocess_output_and_time_are_bounded() {
        use std::os::windows::process::CommandExt as _;

        let command = |script: &str| {
            let mut command = Command::new("cmd.exe");
            command.args(["/D", "/C"]).raw_arg(script);
            command
        };
        assert_eq!(
            bounded_command(&mut command("echo hello"), Duration::from_secs(5), 7).unwrap(),
            b"hello\r\n"
        );
        assert!(bounded_command(&mut command("echo hello"), Duration::from_secs(5), 6).is_err());
        assert_eq!(
            bounded_command(
                &mut command("for /L %i in (0,0,1) do @rem waiting"),
                Duration::from_millis(30),
                10
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
    }

    proptest::proptest! {
        #[test]
        fn photo_decoder_never_panics(text in ".{0,2048}") {
            decode_base64(&text).ok();
        }
    }
}

#[cfg(test)]
mod revision_tests {
    use super::*;
    #[test]
    fn git_refresh_changes_the_effective_dashboard_revision() {
        let registry = Registry::new(None, None);
        let backend = Backend::new(
            Weak::new(),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let before = backend.effective_revision(&registry);
        assert_eq!(before, registry.dashboard_revision());
        backend.git_revision.fetch_add(1, Ordering::Relaxed);
        assert_ne!(backend.effective_revision(&registry), before);
        assert_eq!(
            backend.effective_revision(&registry),
            registry.dashboard_revision() ^ 0x9E37_79B9_7F4A_7C15
        );
    }

    #[test]
    fn near_limit_workflow_snapshot_roundtrips_on_rpc_stack() {
        let worker = std::thread::Builder::new().stack_size(super::super::gateway::RPC_STACK).spawn(|| {
            let registry = Arc::new(Registry::new(None, None));
            let backend = Backend::new(Arc::downgrade(&registry), None, ServerHello {
                proto_min: 1, proto_max: 1, features: ipc::FEATURES, build: "stack-fixture".into(), instance_id: 1,
            });
            let sessions: Vec<_> = (1..=64).map(|id| json!({"id":id,"title":"fixture","state":"Working","lines":["one","two","three"]})).collect();
            let data = json!({"sessions":sessions,"padding":"x".repeat(ipc::MAX_FRAME - 20_000),"etag":"stack"});
            *crate::session::lock(&backend.snapshot_cache) = Some(DashboardSnapshot {
                revision: backend.effective_revision(&registry), voice_available: false, paths: Vec::new(), stamps: Vec::new(), at: Instant::now(), data, etag: "stack".into(), rev: 1,
            });
            let reply = backend.request("{\"action\":\"snapshot\"}");
            assert!(reply.len() > ipc::MAX_FRAME - 20_000);
            assert!(reply.len() < ipc::MAX_FRAME - 32);
            let value: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(value["ok"], true);
            assert_eq!(value["data"]["sessions"].as_array().unwrap().len(), 64);
            let encoded = krill_proto::mobile::MobileReply::Workflow(reply.clone()).encode().unwrap();
            let (kind, body) = ipc::read_frame(&mut encoded.as_slice()).unwrap().unwrap();
            assert_eq!(krill_proto::mobile::MobileReply::decode(kind, &body).unwrap(), krill_proto::mobile::MobileReply::Workflow(reply));
            // A large request is rejected against this isolated empty registry;
            // it never reaches a PTY or an external service.
            let request = json!({"action":"prompt","session":1,"text":"x".repeat(749_000)}).to_string();
            assert!(request.len() < 750_000);
            let failure: Value = serde_json::from_str(&backend.request(&request)).unwrap();
            assert_eq!(failure["ok"], false);
        }).unwrap();
        worker.join().unwrap();
    }
    #[test]
    fn unchanged_snapshot_returns_before_opening_any_control_socket() {
        let registry = Arc::new(Registry::new(None, None));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        backend.git_revision.store(7, Ordering::Relaxed);
        *crate::session::lock(&backend.snapshot_cache) = Some(DashboardSnapshot {
            revision: backend.effective_revision(&registry),
            voice_available: false,
            paths: Vec::new(),
            stamps: Vec::new(),
            at: Instant::now(),
            data: json!({"sessions":[],"etag":"same"}),
            etag: "same".into(),
            rev: 1,
        });
        assert_eq!(
            backend.snapshot_since(Some("same")).unwrap(),
            json!({"unchanged":true,"etag":"same"})
        );
    }

    #[test]
    fn catalog_stamp_reuses_unchanged_source_and_observes_atomic_preferences_edit() {
        let dir = std::env::temp_dir().join(format!("catalog-stamp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("projects.toml"), "").unwrap();
        let backend = Backend::new(
            Weak::new(),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let first = backend.catalog(&[]);
        let same = backend.catalog(&[]);
        assert!(Arc::ptr_eq(&first, &same));
        assert!(
            backend
                .snapshot_dependencies(&Value::Null, Some(&first))
                .is_some()
        );
        let replacement = dir.join("projects.new");
        fs::write(&replacement, "\n").unwrap();
        fs::rename(replacement, dir.join("projects.toml")).unwrap();
        // A body built with the old catalog must not adopt the new file stamps.
        assert!(
            backend
                .snapshot_dependencies(&Value::Null, Some(&first))
                .is_none()
        );
        assert!(!Arc::ptr_eq(&first, &backend.catalog(&[])));
        assert!(
            backend
                .snapshot_dependencies(&Value::Null, Some(&first))
                .is_none()
        );
        *crate::session::lock(&backend.catalog_cache) = None;
        assert!(
            backend
                .snapshot_dependencies(&Value::Null, Some(&same))
                .is_none()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sanitize_mobile_rpc_error_preserves_safe_messages_and_hides_internals() {
        for safe in [
            "This historical request cannot be verified against the current question. Confirm in Term.",
            "invalid mobile authentication or frame",
            "Not a Git repository",
            "File exceeds 128 KiB diff limit",
            "This file is no longer on the PC",
            "Session not found",
            "File is larger than 2 GiB",
            "Invalid file name",
            "This request is no longer pending.",
        ] {
            assert_eq!(sanitize_mobile_rpc_error(&io::Error::other(safe)), safe);
        }

        for leaked in [
            io::Error::new(io::ErrorKind::BrokenPipe, "Broken pipe (os error 32)"),
            io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "Connection refused (os error 61)",
            ),
            io::Error::other("unexpected control reply: Denied"),
            io::Error::other("unexpected daemon reply"),
            io::Error::other("bad request"),
            io::Error::other("failed connecting /Users/owen/.krill/daemon.sock"),
            io::Error::other("Session 41205: could not resume with selected account"),
            io::Error::other("Usage API rejected the sign-in (HTTP 401)"),
            io::Error::other(r"\\server\share\krill\bots.db"),
            io::Error::other("sqlite failure: no such table: bot_items"),
            io::Error::other("vault master key decrypt failed (secrets.enc)"),
        ] {
            assert_eq!(sanitize_mobile_rpc_error(&leaked), RPC_GENERIC_ERROR);
        }
    }

    #[test]
    fn sanitize_tap_reason_hides_raw_io_and_preserves_wait_guidance() {
        assert_eq!(
            sanitize_tap_reason(&io::Error::new(io::ErrorKind::NotFound, "no /Users/foo")),
            "Session is no longer active."
        );
        assert_eq!(
            sanitize_tap_reason(&io::Error::other(
                "Wait for the running agent to become idle"
            )),
            "Wait for the running agent to become idle"
        );
        assert_eq!(
            sanitize_tap_reason(&io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Broken pipe (os error 32)"
            )),
            "Could not connect to the live agent session."
        );
    }

    #[test]
    fn snapshot_bounds_oversized_payload_below_ipc_and_e2ee_limits() {
        use super::super::e2ee::{Channel, Endpoint, MAX_PLAINTEXT};

        let huge_line = "x".repeat(8192);
        let huge_title = "t".repeat(4096);
        let mut sessions: Vec<Value> = (1..=64)
            .map(|id| {
                json!({
                    "id": id,
                    "state": "working",
                    "agent": "claude",
                    "title": huge_title,
                    "foreground": "claude",
                    "startup_stall": null,
                    "cwd": "/tmp/repo",
                    "lines": [huge_line, huge_line, huge_line],
                    "exited": false,
                    "branch": "main",
                    "added": 1,
                    "deleted": 0,
                    "profile_id": "claude",
                    "account_id": null,
                    "command_context": {"commands": vec![huge_line.clone(); 4]},
                    "repo_key": "repo",
                    "worktree_key": "wt",
                    "group_label": "repo",
                    "group_path": "/tmp/repo",
                    "state_source": "hook",
                    "state_confidence": "high",
                    "state_since_unix_ns": "0",
                })
            })
            .collect();
        let mut data = json!({
            "sessions": sessions,
            "orchestration": {"runs":[],"tasks":[],"gates":[],"questions":[]},
            "repositories": [],
            "workspaces": [],
            "truncated": false,
            "capabilities": {"change_feed": true},
            "quick_commands": [],
            "host": "test",
            "agents": [],
        });
        assert!(json_byte_len(&data) > ipc::MAX_FRAME);

        bound_snapshot_payload(&mut data);
        let wrapped = json!({"ok": true, "data": data});
        let raw = serde_json::to_vec(&wrapped).unwrap();
        assert!(
            raw.len() < ipc::MAX_FRAME.saturating_sub(32),
            "bounded snapshot rpc len {} exceeded IPC budget",
            raw.len()
        );
        let ipc_frame = ipc::encode_frame(6, &raw).unwrap();
        assert!(ipc_frame.len() <= MAX_PLAINTEXT);
        let mut daemon = Channel::new(&[1u8; 32], &[2u8; 64], Endpoint::Daemon).unwrap();
        let mut client = Channel::new(&[1u8; 32], &[2u8; 64], Endpoint::Client).unwrap();
        let sealed = daemon.seal(&ipc_frame).unwrap();
        assert_eq!(client.open(&sealed).unwrap(), ipc_frame);

        // Even when cards remain >1MB without lines/context, cards are trimmed and `truncated` flips true.
        sessions = (1..=64)
            .map(|id| {
                json!({
                    "id": id,
                    "blob": "b".repeat(32 * 1024),
                    "lines": [],
                })
            })
            .collect();
        let mut hard = json!({
            "sessions": sessions,
            "orchestration": {"runs":[],"tasks":[],"gates":[],"questions":[]},
            "repositories": [],
            "workspaces": [],
            "truncated": false,
            "quick_commands": [],
            "agents": [],
        });
        bound_snapshot_payload(&mut hard);
        assert_eq!(hard["truncated"], true);
        let wrapped_hard = serde_json::to_vec(&json!({"ok": true, "data": hard})).unwrap();
        assert!(wrapped_hard.len() < ipc::MAX_FRAME.saturating_sub(32));
    }

    #[test]
    #[cfg(unix)]
    fn snapshot_swr_returns_without_blocking_on_cold_agy_session() {
        use crate::holder::{Holder, link::Link};
        use crate::os::OwnedFd;
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::os::fd::AsFd as _;
        use std::os::unix::ffi::OsStrExt as _;

        struct Cleanup {
            dir: PathBuf,
            child: Option<std::process::Child>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(mut c) = self.child.take() {
                    c.kill().ok();
                    c.wait().ok();
                }
                fs::remove_dir_all(&self.dir).ok();
            }
        }
        let dir = std::env::temp_dir().join(format!("pwa-agy-swr-{}", hex(&random().unwrap())));
        let state_dir = dir.join("state");
        let repo = dir.join("repo");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let repo = fs::canonicalize(&repo).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            state_dir.join("projects.toml"),
            format!(
                "[[projects]]\nid = \"repo\"\nname = \"Repo\"\npath = {:?}\n",
                repo.to_string_lossy()
            ),
        )
        .unwrap();
        let mut cleanup = Cleanup { dir, child: None };
        let child = Command::new("/bin/sleep")
            .arg("60")
            .current_dir(&repo)
            .spawn()
            .unwrap();
        let child_pid = child.id();
        cleanup.child = Some(child);

        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for message in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&message.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let registry = Arc::new(Registry::new(Some((holder, vec![])), Some(&state_dir)));
        let reader_reg = Arc::clone(&registry);
        let reader = thread::spawn(move || reader_reg.run_holder(link));
        let holder_worker = thread::spawn(move || {
            let packet = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn { req, id, .. } = ToHolder::decode(packet.frame()).unwrap() else {
                panic!("expected Spawn");
            };
            let (master, pty) = UnixStream::pair().unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req,
                        id,
                        pid: child_pid,
                    }
                    .encode()
                    .unwrap(),
                    &[master.as_fd()],
                )
                .unwrap();
            (holder_link, master, pty)
        });

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&state_dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let repo_key = hex(repo.as_os_str().as_bytes());
        let create_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "create_terminal",
                    "workspace": repo_key,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            create_reply["ok"], true,
            "create_terminal failed: {create_reply}"
        );
        let (holder_link, master, _pty) = holder_worker.join().unwrap();
        drop(master);
        let session_id = create_reply["data"]["session"].as_u64().unwrap();

        registry
            .agent_control()
            .remember_session(
                SessionId(session_id),
                &control::AgentLaunch {
                    profile: "agy".into(),
                    permission: krill_proto::agent::Permission::Yolo,
                },
                None,
                repo.as_os_str().as_bytes().to_vec(),
                None,
            )
            .unwrap();

        let rev_before = registry.dashboard_revision();
        let started = Instant::now();
        let snap: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "snapshot SWR blocked for {:?}",
            started.elapsed()
        );
        assert_eq!(snap["ok"], true);
        assert_eq!(snap["data"]["sessions"][0]["agent"], "agy");

        // When background SWR discovery changes title/binding, dashboard_revision must advance.
        crate::agent_history::vault::bump_agy_swr_revision();
        assert_ne!(registry.dashboard_revision(), rev_before);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::lock(&backend.git_inflight).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        drop(holder_link);
        reader.join().ok();
        drop(backend);
        drop(registry);
    }

    #[test]
    fn mobile_pwa_bot_workflow_rpcs_are_lazy_safe_and_preserve_fail_closed_approvals() {
        use krill_proto::bots::{
            BotConnectorConfig, BotItemStatus, BotRpcRequest, BotRpcResponse, CreateBotItemParams,
            CreateBotParams, ExternalSource,
        };

        let dir = std::env::temp_dir().join(format!("mk-pwa-bots-rpc-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );

        // Strictly lazy when no bots exist: read-only workflow actions and snapshot() do NOT initialize BotsManager,
        // and write actions fail fast with NotFound without initializing BotsManager.
        let snap_empty: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap_empty["ok"], true, "{snap_empty}");
        assert_eq!(
            snap_empty["data"]["bots"],
            json!({"count": 0, "needs_you": 0, "pending_access": 0, "live_sessions": 0, "rev": "0"})
        );
        let empty_bots: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.list"}"#)).unwrap();
        assert_eq!(empty_bots["ok"], true);
        assert_eq!(empty_bots["data"]["bots"], json!([]));
        assert_eq!(empty_bots["data"]["truncated"], false);
        assert_eq!(empty_bots["data"]["next_cursor"], Value::Null);
        let empty_items: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.items"}"#)).unwrap();
        assert_eq!(empty_items["ok"], true);
        assert_eq!(empty_items["data"]["items"], json!([]));
        let empty_groups: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.groups.list"}"#)).unwrap();
        assert_eq!(empty_groups["ok"], true);
        assert_eq!(empty_groups["data"]["groups"], json!([]));
        let empty_suggestions: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.suggestions.list"}"#))
                .unwrap();
        assert_eq!(empty_suggestions["ok"], true);
        assert_eq!(empty_suggestions["data"]["suggestions"], json!([]));
        let empty_statuses: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.connectors.status"}"#))
                .unwrap();
        assert_eq!(
            empty_statuses,
            json!({"ok": true, "data": {"statuses": []}})
        );
        let templates_resp: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.templates"}"#)).unwrap();
        assert_eq!(templates_resp["ok"], true);
        assert!(
            !templates_resp["data"]["templates"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        for inactive_write in [
            r#"{"action":"bots.chat.open","bot_id":"b1"}"#,
            r#"{"action":"bots.item.create","bot_id":"b1","title":"Task"}"#,
            r#"{"action":"bots.item.update","item_id":"item-1","status":"done"}"#,
            r#"{"action":"bots.item.answer","item_id":"item-1","answer_text":"yes"}"#,
            r#"{"action":"bots.item.link","item_id":"item-1","link":{"url":"https://example.com"}}"#,
            r#"{"action":"bots.access.decide","token":"tok-1","approve":true}"#,
            r#"{"action":"bots.access.redeem","code":"PAIR-1"}"#,
            r#"{"action":"bots.reply","bot_id":"b1","text":"hi"}"#,
            r#"{"action":"bots.groups.create","name":"Team","bot_ids":["b1"]}"#,
            r#"{"action":"bots.groups.send","group_id":"grp-1","text":"hi"}"#,
            r#"{"action":"bots.groups.new_thread","group_id":"grp-1"}"#,
            r#"{"action":"bots.groups.clear","group_id":"grp-1"}"#,
            r#"{"action":"bots.groups.stop","group_id":"grp-1"}"#,
            r#"{"action":"bots.look_around","bot_id":"b1"}"#,
            r#"{"action":"bots.suggestions.dismiss","bot_id":"b1","suggestion_id":"sug-1"}"#,
            r#"{"action":"bots.suggestions.start","bot_id":"b1","suggestion_id":"sug-1"}"#,
            r#"{"action":"bots.soul.set","bot_id":"b1","content":"hello"}"#,
            r#"{"action":"bots.memory.update","bot_id":"b1","content":"fact"}"#,
        ] {
            let res: Value = serde_json::from_str(&backend.request(inactive_write)).unwrap();
            assert_eq!(res["ok"], false, "{inactive_write}");
            assert_eq!(
                res["error"], "no bots configured",
                "{inactive_write}: {res}"
            );
        }
        assert!(registry.bots_if_initialized().is_none());

        // Seed a bot, an item, a pending access request, and an enabled connector.
        let mgr = registry.bots().unwrap();
        let created = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Mobile Triage Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Triages PRs from phone".to_owned(),
                emoji: Some("M".to_owned()),
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("unexpected create bot reply: {other:?}"),
        };

        let mut connectors = BotConnectorConfig::default();
        connectors.telegram.enabled = true;
        assert!(matches!(
            mgr.handle_rpc(
                &registry,
                BotRpcRequest::SetConnectorConfig {
                    bot_id: created.id.clone(),
                    connectors: Box::new(connectors),
                }
            ),
            BotRpcResponse::Bot(_)
        ));

        let item = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: created.id.clone(),
                title: "Verify release checksum".to_owned(),
                description: None,
                done_means: None,
                status: Some(BotItemStatus::NeedsYou),
                links: Vec::new(),
                waiting_reason: None,
            })),
        ) {
            BotRpcResponse::Item(i) => *i,
            other => panic!("unexpected create item reply: {other:?}"),
        };

        let decision = mgr
            .store()
            .check_or_request_access(
                &created.id,
                ExternalSource::Telegram,
                "777",
                "Bob",
                "chat-777",
                1_500,
            )
            .unwrap();
        let access_token = match decision {
            crate::bots::connectors::AccessDecision::Pending(req) => req.token,
            other => panic!("expected pending access request, got {other:?}"),
        };

        // 0. snapshot() reports live bot summary
        let snap_active: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap_active["ok"], true, "{snap_active}");
        assert_eq!(snap_active["data"]["bots"]["count"], 1);
        assert_eq!(snap_active["data"]["bots"]["needs_you"], 1);
        assert_eq!(snap_active["data"]["bots"]["pending_access"], 1);
        assert_eq!(snap_active["data"]["bots"]["live_sessions"], 0);
        let active_rev = snap_active["data"]["bots"]["rev"].as_str().unwrap_or("");
        assert_eq!(active_rev.len(), 16, "{snap_active}");
        assert_ne!(active_rev, "0");

        // 1. bots.list
        let list_resp: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.list"}"#)).unwrap();
        assert_eq!(list_resp["ok"], true, "{list_resp}");
        assert_eq!(list_resp["data"]["bots"].as_array().unwrap().len(), 1);
        assert_eq!(list_resp["data"]["bots"][0]["name"], "Mobile Triage Bot");

        // 2. bots.items + bots.item.create + bots.item.link
        let items_resp: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.items","bot_id":created.id.as_str(),"include_closed":false})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(items_resp["ok"], true, "{items_resp}");
        assert_eq!(items_resp["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(items_resp["data"]["items"][0]["uid"], item.uid);

        let created_item_resp: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": created.id.as_str(),
                    "title": "Follow up on mobile UX",
                    "status": "planned"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created_item_resp["ok"], true, "{created_item_resp}");
        let item2_uid = created_item_resp["data"]["item"]["uid"]
            .as_str()
            .unwrap()
            .to_owned();

        let linked_resp: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.link",
                    "item_id": item2_uid,
                    "link": {"url": "https://example.com/pr/42"}
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(linked_resp["ok"], true, "{linked_resp}");
        assert_eq!(
            linked_resp["data"]["item"]["links"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // 3. bots.item.update
        let upd_resp: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.update",
                    "item_id": item.uid,
                    "status": "done",
                    "comment": "Verified on mobile",
                    "close_note": "SHA-256 matches"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(upd_resp["ok"], true, "{upd_resp}");
        assert_eq!(upd_resp["data"]["item"]["status"], "done");

        // Open items list shows only item2; include_closed=true returns both.
        let open_items: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.items","bot_id":created.id.as_str(),"include_closed":false})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(open_items["data"]["items"].as_array().unwrap().len(), 1);
        let all_items: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.items","bot_id":created.id.as_str(),"include_closed":true})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(all_items["data"]["items"].as_array().unwrap().len(), 2);

        // 4. bots.access.list + bots.access.decide
        let access_list: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.access.list","bot_id":created.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(access_list["ok"], true, "{access_list}");
        assert_eq!(access_list["data"]["requests"].as_array().unwrap().len(), 1);

        let decided: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.access.decide",
                    "token": access_token,
                    "approve": true
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(decided["ok"], true, "{decided}");
        assert_eq!(decided["data"]["request"]["status"], "approved");

        // 5. bots.reply fails closed when bot has no external conversation link.
        let reply_resp: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.reply",
                    "bot_id": created.id.as_str(),
                    "text": "Ack from phone"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(reply_resp["ok"], false, "{reply_resp}");
        assert!(
            reply_resp["error"]
                .as_str()
                .unwrap()
                .contains("no external conversation link"),
            "{reply_resp}"
        );

        // 5b. bots.groups.{create,list} + bots.soul.{get,set} + bots.memory.{get,update}
        let grp_create: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.groups.create",
                    "name": "Mobile Sync",
                    "bot_ids": [created.id.as_str()],
                    "description": "Coordinate releases"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_create["ok"], true, "{grp_create}");
        assert_eq!(grp_create["data"]["group"]["name"], "Mobile Sync");

        let grp_list: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.groups.list"}"#)).unwrap();
        assert_eq!(grp_list["ok"], true, "{grp_list}");
        assert_eq!(grp_list["data"]["groups"].as_array().unwrap().len(), 1);

        let soul_set: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.soul.set",
                    "bot_id": created.id.as_str(),
                    "content": "# Soul\nBe concise.\n"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(soul_set["ok"], true, "{soul_set}");
        let soul_get: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.soul.get", "bot_id": created.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(soul_get["ok"], true, "{soul_get}");
        assert!(
            soul_get["data"]["content"]
                .as_str()
                .unwrap()
                .contains("Be concise.")
        );

        let mem_upd: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.memory.update",
                    "bot_id": created.id.as_str(),
                    "content": "- Mobile PWA verified\n",
                    "allow_deletions": false
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(mem_upd["ok"], true, "{mem_upd}");
        let mem_get: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.memory.get", "bot_id": created.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(mem_get["ok"], true, "{mem_get}");
        assert!(
            mem_get["data"]["content"]
                .as_str()
                .unwrap()
                .contains("Mobile PWA verified")
        );

        // 5c. Validation limits aligned with krill-proto constants.
        for bad_req in [
            json!({
                "action": "bots.item.update",
                "item_id": item2_uid,
                "comment": "x".repeat(krill_proto::bots::BOT_ITEM_COMMENT_MAX_BYTES + 1)
            }),
            json!({
                "action": "bots.item.create",
                "bot_id": created.id.as_str(),
                "title": "t".repeat(krill_proto::bots::BOT_ITEM_TITLE_MAX_BYTES + 1)
            }),
            json!({
                "action": "bots.item.create",
                "bot_id": created.id.as_str(),
                "title": "Valid",
                "description": "d".repeat(krill_proto::bots::BOT_ITEM_DESCRIPTION_MAX_BYTES + 1)
            }),
            json!({
                "action": "bots.item.answer",
                "item_id": item2_uid
            }),
            json!({
                "action": "bots.groups.create",
                "name": "",
                "bot_ids": [created.id.as_str()]
            }),
            json!({
                "action": "bots.access.redeem",
                "code": "bad\ncode"
            }),
        ] {
            let res: Value = serde_json::from_str(&backend.request(&bad_req.to_string())).unwrap();
            assert_eq!(res["ok"], false, "{bad_req}");
        }

        // 6. bots.connectors.status (missing token reported cleanly as error/not_set_up)
        let status_resp: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.connectors.status","bot_id":created.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(status_resp["ok"], true, "{status_resp}");
        let statuses = status_resp["data"]["statuses"].as_array().unwrap();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0]["source"], "telegram");
        assert_eq!(statuses[0]["error_category"], "not_set_up");

        // 7. Fail-closed invariants for legacy approve / answer_question remain strictly preserved.
        for legacy in [
            r#"{"action":"approve","session":1,"value":"y"}"#,
            r#"{"action":"answer_question","session":1,"selected":[0]}"#,
        ] {
            let res: Value = serde_json::from_str(&backend.request(legacy)).unwrap();
            assert_eq!(res["ok"], false);
            assert!(
                res["error"].as_str().unwrap().contains("Confirm in Term"),
                "{res}"
            );
        }

        // Unknown fields rejected cleanly.
        let bad: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.list","extra":123}"#))
                .unwrap();
        assert_eq!(bad["ok"], false);

        // 8. End-to-end v2 BotsManager flows: CreateBotV2, ListItemsPage, AnswerBotItem, Group threads/send/stop, Avatar & Suggestions.
        let v2_created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "Release Guard",
                    "agent_id": "claude",
                    "slug": "release-guard",
                    "avatar_color": "#0ea5e9",
                    "skills": ["verify-krill"]
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(v2_created["ok"], true, "{v2_created}");
        let v2_id = v2_created["data"]["bot"]["id"].as_str().unwrap().to_owned();
        assert_eq!(v2_created["data"]["bot"]["slug"], "release-guard");

        // Newly created bot without emoji receives a default mascot SVG tinted with avatar_color.
        let av_mascot: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.avatar.read", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(av_mascot["ok"], true, "{av_mascot}");
        assert_eq!(av_mascot["data"]["mime"], "image/svg+xml");
        assert!(
            av_mascot["data"]["data_base64"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "default mascot bot should return SVG avatar payload: {av_mascot}"
        );
        let av_missing_bot: Value = serde_json::from_str(
            &backend.request(r#"{"action":"bots.avatar.read","bot_id":"no_such_bot"}"#),
        )
        .unwrap();
        assert_eq!(av_missing_bot["ok"], false, "{av_missing_bot}");

        let icon_png = include_bytes!("assets/icon-192.png").to_vec();
        assert!(matches!(
            mgr.handle_rpc(
                &registry,
                BotRpcRequest::UploadBotAvatar {
                    bot_id: krill_proto::bots::BotId::new(&v2_id).unwrap(),
                    png_bytes: icon_png,
                }
            ),
            BotRpcResponse::BotAvatar(_)
        ));
        let av_present: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.avatar.read", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(av_present["ok"], true, "{av_present}");
        assert_eq!(av_present["data"]["mime"], "image/png");
        assert!(
            av_present["data"]["data_base64"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );

        // Switching back to a mascot overrides any stale avatar.png on disk; clearing returns null.
        let switch_mascot: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.update", "bot_id": v2_id, "avatar": "mascot:Q1"}).to_string(),
        ))
        .unwrap();
        assert_eq!(switch_mascot["ok"], true, "{switch_mascot}");
        let av_switched: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.avatar.read", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(av_switched["ok"], true, "{av_switched}");
        assert_eq!(av_switched["data"]["mime"], "image/svg+xml");

        // Clearing avatar on an emoji-less bot falls back to its stable default mascot SVG (never stale PNG).
        let cleared: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.update", "bot_id": v2_id, "clear_avatar": true}).to_string(),
        ))
        .unwrap();
        assert_eq!(cleared["ok"], true, "{cleared}");
        let av_cleared: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.avatar.read", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(av_cleared["ok"], true, "{av_cleared}");
        assert_eq!(av_cleared["data"]["mime"], "image/svg+xml");

        // Setting an emoji avatar returns null image payload (never stale avatar.png on disk).
        let emoji_av: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.update", "bot_id": v2_id, "avatar": "🦀"}).to_string(),
        ))
        .unwrap();
        assert_eq!(emoji_av["ok"], true, "{emoji_av}");
        let av_emoji: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.avatar.read", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(av_emoji["ok"], true, "{av_emoji}");
        assert_eq!(av_emoji["data"]["mime"], Value::Null);
        assert_eq!(av_emoji["data"]["data_base64"], Value::Null);

        let item_a: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": v2_id,
                    "title": "Approve release tag",
                    "status": "needs_you"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(item_a["ok"], true, "{item_a}");
        let item_a_uid = item_a["data"]["item"]["uid"].as_str().unwrap().to_owned();
        let item_b: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": v2_id,
                    "title": "Publish checksums",
                    "status": "planned"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(item_b["ok"], true, "{item_b}");

        let page1: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.items",
                    "bot_id": v2_id,
                    "include_closed": false,
                    "limit": 1
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(page1["ok"], true, "{page1}");
        assert_eq!(page1["data"]["items"].as_array().unwrap().len(), 1);
        let cursor1 = page1["data"]["next_cursor"].as_str().unwrap().to_owned();
        let page2: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.items",
                    "bot_id": v2_id,
                    "include_closed": false,
                    "limit": 1,
                    "cursor": cursor1
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(page2["ok"], true, "{page2}");
        assert_eq!(page2["data"]["items"].as_array().unwrap().len(), 1);
        assert_ne!(
            page1["data"]["items"][0]["uid"],
            page2["data"]["items"][0]["uid"]
        );

        // D-10 + M-07: bots.items supports optional status filtering ("needs_you" / "planned").
        let planned_only: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.items",
                    "bot_id": v2_id,
                    "status": "planned"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(planned_only["ok"], true, "{planned_only}");
        let planned_items = planned_only["data"]["items"].as_array().unwrap();
        assert_eq!(planned_items.len(), 1);
        assert_eq!(planned_items[0]["status"], "planned");

        let ask_upd: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.update",
                    "item_id": item_a_uid,
                    "decisions": [{"question": "Ship now?", "options": ["Ship", "Hold"], "recommended": 0}]
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ask_upd["ok"], true, "{ask_upd}");
        let answered: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.answer",
                    "item_id": item_a_uid,
                    "option_index": 0,
                    "answer_text": "Ship"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(answered["ok"], true, "{answered}");

        let grp_id = grp_create["data"]["group"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let new_th: Value = serde_json::from_str(
            &backend.request(
                &json!({"action": "bots.groups.new_thread", "group_id": grp_id, "title": "Standup"})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(new_th["ok"], true, "{new_th}");
        let th_id = new_th["data"]["group"]["threads"][0]["thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let grp_send: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.groups.send",
                    "group_id": grp_id,
                    "thread_id": th_id,
                    "text": "Status check",
                    "reply_mode": "mentions"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_send["ok"], true, "{grp_send}");
        let grp_read: Value = serde_json::from_str(
            &backend.request(
                &json!({"action": "bots.groups.read", "group_id": grp_id, "thread_id": th_id, "limit": 10})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_read["ok"], true, "{grp_read}");
        assert_eq!(
            grp_read["data"]["group"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let grp_stop: Value = serde_json::from_str(
            &backend.request(
                &json!({"action": "bots.groups.stop", "group_id": grp_id, "thread_id": th_id})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_stop["ok"], true, "{grp_stop}");
        let grp_clear: Value = serde_json::from_str(
            &backend.request(
                &json!({"action": "bots.groups.clear", "group_id": grp_id, "thread_id": th_id})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_clear["ok"], true, "{grp_clear}");
        assert_eq!(grp_clear["data"]["cleared"], true, "{grp_clear}");
        let cleared_tid = grp_clear["data"]["group"]["active_thread_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(cleared_tid, th_id);
        let grp_send_clear: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.groups.send",
                    "group_id": grp_id,
                    "thread_id": cleared_tid,
                    "text": "/clear"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_send_clear["ok"], true, "{grp_send_clear}");
        assert_eq!(grp_send_clear["data"]["cleared"], true, "{grp_send_clear}");
        assert_ne!(
            grp_send_clear["data"]["group"]["active_thread_id"].as_str(),
            Some(cleared_tid.as_str())
        );

        let sugs: Value = serde_json::from_str(
            &backend
                .request(&json!({"action": "bots.suggestions.list", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(sugs["ok"], true, "{sugs}");

        // Live bot sessions list + invalid stop rejection
        let bot_sessions: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.sessions.list", "bot_id": v2_id}).to_string()),
        )
        .unwrap();
        assert_eq!(bot_sessions["ok"], true, "{bot_sessions}");
        assert!(bot_sessions["data"]["sessions"].is_array());
        let bad_stop: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.sessions.stop", "bot_id": v2_id, "session_id": 0}).to_string(),
        ))
        .unwrap();
        assert_eq!(bad_stop["ok"], false, "{bad_stop}");

        // Schedule toggle + paused RunScheduleNow structured refusal
        let sched = krill_proto::bots::BotScheduleConfig {
            id: "nightly".into(),
            name: "Nightly check".into(),
            cron: "0 9 * * *".into(),
            prompt: "Check status".into(),
            enabled: true,
            timezone: None,
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        };
        let add_sched = mgr.handle_rpc(
            &registry,
            krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                krill_proto::bots::UpdateBotParams {
                    bot_id: krill_proto::bots::BotId::new(&v2_id).unwrap(),
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: Some(vec![sched]),
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
            )),
        );
        assert!(matches!(
            add_sched,
            krill_proto::bots::BotRpcResponse::Bot(_)
        ));
        let toggled: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.schedule.toggle",
                    "bot_id": v2_id,
                    "schedule_id": "nightly",
                    "enabled": false
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(toggled["ok"], true, "{toggled}");
        assert_eq!(toggled["data"]["bot"]["schedules"][0]["enabled"], false);
        let run_refused: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.schedule.run",
                    "bot_id": v2_id,
                    "schedule_id": "nightly"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(run_refused["ok"], false, "{run_refused}");
        assert_eq!(run_refused["data"]["refusal"]["code"], "bot_paused");

        mgr.shutdown();
        drop(backend);
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn live_prompt_reply_and_steer_mode_validation_contracts() {
        let steer: Action = serde_json::from_str(
            r#"{"action":"prompt","session":7,"text":"focus","mode":"steer"}"#,
        )
        .unwrap();
        assert!(matches!(
            steer,
            Action::Prompt {
                session: 7,
                mode: PromptMode::Steer,
                ..
            }
        ));

        let reply: Action = serde_json::from_str(
            r#"{"action":"live_prompt_reply","session":7,"expected_prompt":"Deploy target","choice":1}"#,
        )
        .unwrap();
        assert!(matches!(
            reply,
            Action::LivePromptReply {
                session: 7,
                choice: Some(1),
                ..
            }
        ));

        let backend = Backend::new(
            Weak::new(),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let res: Value = serde_json::from_str(&backend.request(
            r#"{"action":"live_prompt_reply","session":7,"expected_prompt":"Deploy","choice":0}"#,
        ))
        .unwrap();
        assert_eq!(res["ok"], false);
        assert!(
            res["error"].as_str().unwrap().contains("Confirm in Term"),
            "{res}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn chat_composer_and_live_prompt_reply_verify_real_pty_screen_and_guard_prompt() {
        use crate::holder::{Holder, link::Link};
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use krill_proto::hook::{EventId, HookEvent, Input};

        struct Cleanup {
            child: Option<std::process::Child>,
            dir: std::path::PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(child) = self.child.as_mut() {
                    child.kill().ok();
                    child.wait().ok();
                }
                fs::remove_dir_all(&self.dir).ok();
            }
        }

        let dir = std::env::temp_dir().join(format!("mk-pwa-live-prompt-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let mut cleanup = Cleanup {
            child: None,
            dir: dir.clone(),
        };
        let state_dir = dir.join("state");
        let repo_dir = dir.join("repo");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&repo_dir).unwrap();
        let canonical_repo = fs::canonicalize(&repo_dir).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&canonical_repo)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            state_dir.join("projects.toml"),
            format!(
                "[[projects]]\nid = \"repo\"\nname = \"Repo\"\npath = {:?}\n",
                canonical_repo.to_string_lossy()
            ),
        )
        .unwrap();

        let child = Command::new("/bin/sleep")
            .arg("60")
            .current_dir(&canonical_repo)
            .spawn()
            .unwrap();
        let child_pid = child.id();
        cleanup.child = Some(child);
        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for message in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&message.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let registry = Arc::new(Registry::new(Some((holder, vec![])), Some(&state_dir)));
        let reader_reg = Arc::clone(&registry);
        let reader = std::thread::spawn(move || reader_reg.run_holder(link));
        let holder_worker = std::thread::spawn(move || {
            let packet = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn { req, id, .. } = ToHolder::decode(packet.frame()).unwrap() else {
                panic!("expected Spawn");
            };
            let open_pty = rustix_openpty::openpty(None, None).unwrap();
            let mut mode = rustix::termios::tcgetattr(&open_pty.user).unwrap();
            mode.make_raw();
            rustix::termios::tcsetattr(
                &open_pty.user,
                rustix::termios::OptionalActions::Now,
                &mode,
            )
            .unwrap();
            rustix::fs::fcntl_setfl(
                &open_pty.user,
                rustix::fs::fcntl_getfl(&open_pty.user).unwrap() | rustix::fs::OFlags::NONBLOCK,
            )
            .unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned {
                        req,
                        id,
                        pid: child_pid,
                    }
                    .encode()
                    .unwrap(),
                    &[open_pty.controller.as_fd()],
                )
                .unwrap();
            let pty = fs::File::from(open_pty.user);
            (holder_link, open_pty.controller, pty)
        });

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&state_dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let repo_key = hex(canonical_repo.as_os_str().as_bytes());
        let create_reply: Value = serde_json::from_str(
            &backend
                .request(&json!({"action": "create_terminal", "workspace": repo_key}).to_string()),
        )
        .unwrap();
        let (holder_link, master, mut pty) = holder_worker.join().unwrap();
        drop(master);

        let session_id = create_reply["data"]["session"]
            .as_u64()
            .expect("session id");
        let snap: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap["data"]["capabilities"]["live_prompt_reply"], true);
        assert_eq!(snap["data"]["capabilities"]["prompt_steer"], true);

        registry
            .record_test_hook(
                SessionId(session_id),
                &HookEvent {
                    id: EventId {
                        pid: child_pid,
                        unix_ns: 1_000,
                    },
                    agent: "claude".into(),
                    ppid: child_pid,
                    input: Input::Complete,
                    payload: br#"{"hook_event_name":"PermissionRequest","tool_name":"Bash"}"#
                        .to_vec(),
                },
            )
            .unwrap();

        pty.write_all(b"Allow Bash: cargo check?\r\n\xe2\x9d\xaf 1. Yes\r\n  2. No\r\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut live_prompt_seen = false;
        while Instant::now() < deadline {
            if let Some(screen) = registry.session_capture(SessionId(session_id))
                && krill_proto::screen::prompt::detect(&screen.rows).is_some()
            {
                live_prompt_seen = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(live_prompt_seen, "PTY menu did not reach screen buffer");

        registry
            .agent_control()
            .mark_rate_limited(SessionId(session_id));
        let composer: Value = serde_json::from_str(
            &backend.request(&json!({"action":"chat_composer","session":session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(composer["ok"], true, "{composer}");
        assert_eq!(composer["data"]["rate_limited"], true);
        assert_eq!(composer["data"]["live_prompt"]["kind"], "numbered_menu");
        assert_eq!(composer["data"]["live_prompt"]["options"][1]["label"], "No");

        // While actively Working, chat_composer must report rate_limited=false without
        // destroying the underlying flag if the session halts before another hook arrives.
        registry.set_agent_state_for_test(SessionId(session_id), control::AgentState::Working);
        let working_composer: Value = serde_json::from_str(
            &backend.request(&json!({"action":"chat_composer","session":session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(working_composer["ok"], true, "{working_composer}");
        assert_eq!(working_composer["data"]["rate_limited"], false);
        assert!(
            registry
                .agent_control()
                .is_rate_limited(SessionId(session_id))
        );
        registry.set_agent_state_for_test(SessionId(session_id), control::AgentState::Waiting);
        let waiting_composer: Value = serde_json::from_str(
            &backend.request(&json!({"action":"chat_composer","session":session_id}).to_string()),
        )
        .unwrap();
        assert_eq!(waiting_composer["data"]["rate_limited"], true);

        // Sending a chat prompt while Waiting/Blocked must fail closed.
        let blocked: Value = serde_json::from_str(&backend.request(
            &json!({"action":"prompt","session":session_id,"text":"new prompt"}).to_string(),
        ))
        .unwrap();
        assert_eq!(blocked["ok"], false);
        assert!(
            blocked["error"].as_str().unwrap().contains("active prompt"),
            "{blocked}"
        );

        // Mismatched expected_prompt fails closed without writing to PTY.
        let mismatch: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "live_prompt_reply",
                    "session": session_id,
                    "expected_prompt": "something else entirely",
                    "choice": 1
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(mismatch["ok"], false);
        let mut pty_buf = [0u8; 64];
        assert_eq!(
            pty.read(&mut pty_buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        // Matching expected_prompt writes Down Arrow + CR to PTY.
        let matched: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "live_prompt_reply",
                    "session": session_id,
                    "expected_prompt": "Allow Bash: cargo check?",
                    "choice": 1
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(matched["ok"], true, "{matched}");
        let mut sent = Vec::new();
        let read_deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < read_deadline {
            match pty.read(&mut pty_buf) {
                Ok(n) if n > 0 => sent.extend_from_slice(&pty_buf[..n]),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !sent.is_empty() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("unexpected PTY read error: {e}"),
            }
        }
        assert_eq!(sent, b"\x1b[B\r");

        // Transition to Working -> steer prompt succeeds.
        registry
            .record_test_hook(
                SessionId(session_id),
                &HookEvent {
                    id: EventId {
                        pid: child_pid,
                        unix_ns: 2_000,
                    },
                    agent: "claude".into(),
                    ppid: child_pid,
                    input: Input::Complete,
                    payload: br#"{"hook_event_name":"UserPromptSubmit"}"#.to_vec(),
                },
            )
            .unwrap();
        let steer_res: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"prompt","session":session_id,"text":"keep tests minimal","mode":"steer"})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(steer_res["ok"], true, "{steer_res}");

        let read_pty = |pty: &mut fs::File| -> Vec<u8> {
            let mut out = Vec::new();
            let mut buf = [0u8; 256];
            let deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < deadline {
                match pty.read(&mut buf) {
                    Ok(n) if n > 0 => out.extend_from_slice(&buf[..n]),
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if !out.is_empty() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("unexpected PTY read error: {e}"),
                }
            }
            out
        };
        assert_eq!(read_pty(&mut pty), b"keep tests minimal\r");

        // Multiline mobile prompts on a non-bracketed live PTY must preserve newlines inside
        // bracketed paste framing (never flatten with " | ") and still strip control bytes.
        let multiline_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "prompt",
                    "session": session_id,
                    "text": "line1\nline2\x1b[31m\x03\nline3"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(multiline_res["ok"], true, "{multiline_res}");
        assert_eq!(
            read_pty(&mut pty),
            b"\x1b[200~line1\nline2[31m\nline3\x1b[201~\r"
        );

        let inflight_deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::lock(&backend.git_inflight).is_empty()
            && Instant::now() < inflight_deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        drop(holder_link);
        reader.join().ok();
        drop(backend);
        drop(registry);
    }

    #[test]
    fn live_prompt_reply_action_deserializes_exact_client_payloads() {
        let yes_no: Action = serde_json::from_str(
            &json!({
                "action": "live_prompt_reply",
                "session": 1,
                "expected_prompt": "Allow?",
                "yes": true
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            yes_no,
            Action::LivePromptReply {
                session: 1,
                yes: Some(true),
                choice: None,
                custom_text: None,
                ..
            }
        ));

        let other: Action = serde_json::from_str(
            &json!({
                "action": "live_prompt_reply",
                "session": 1,
                "expected_prompt": "Pick deployment mode",
                "choice": 1,
                "custom_text": "Canary 10%"
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            other,
            Action::LivePromptReply {
                session: 1,
                yes: None,
                choice: Some(1),
                custom_text: Some(ref text),
                ..
            } if text == "Canary 10%"
        ));

        let sub: Action = serde_json::from_str(
            &json!({"action": "chat_subscribe", "session": 42, "offset": 128}).to_string(),
        )
        .unwrap();
        assert!(matches!(
            sub,
            Action::ChatSubscribe {
                session: 42,
                offset: 128
            }
        ));

        let unsub: Action =
            serde_json::from_str(&json!({"action": "chat_unsubscribe", "session": 42}).to_string())
                .unwrap();
        assert!(matches!(unsub, Action::ChatUnsubscribe { session: 42 }));
    }

    #[test]
    fn prompt_accepts_up_to_four_photos_and_rejects_five() {
        let one = |i: u8| {
            json!({
                "mime": "image/png",
                "data": hex(&[i]),
            })
        };
        let valid: Action = serde_json::from_str(
            &json!({
                "action": "prompt",
                "session": 1,
                "text": "check screenshots",
                "photos": [one(1), one(2), one(3), one(4)]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            valid,
            Action::Prompt {
                session: 1,
                photo: None,
                ref photos,
                ..
            } if photos.len() == 4
        ));

        let registry = Arc::new(Registry::new(None, None));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let too_many: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "prompt",
                    "session": 1,
                    "text": "too many",
                    "photos": [one(1), one(2), one(3), one(4), one(5)]
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(too_many["ok"], false);
        assert!(
            too_many["error"]
                .as_str()
                .is_some_and(|e| e.contains("Maximum 4 photos"))
        );
    }

    #[test]
    fn mobile_pwa_bot_pagination_and_v2_action_parsing() {
        let oversized_items: Vec<Value> = (0..120)
            .map(|idx| {
                json!({
                    "uid": format!("item-{idx}"),
                    "title": format!("Item {idx}"),
                    "description": "x".repeat(16 * 1024),
                    "events": [{"id": idx, "text": "e".repeat(4096)}],
                })
            })
            .collect();
        let bounded = bound_bot_list_payload(
            &oversized_items,
            "items",
            0,
            100,
            120,
            None,
            &[("unseen_count", json!(3))],
        )
        .unwrap();
        assert_eq!(bounded["truncated"], true);
        assert!(bounded["next_cursor"].as_str().is_some());
        let wrapped = serde_json::to_vec(&json!({"ok": true, "data": bounded})).unwrap();
        assert!(wrapped.len() < ipc::MAX_FRAME.saturating_sub(32));

        // Verify serde parsing of all new v2 Action variants.
        for payload in [
            r#"{"action":"bots.create","name":"Triage","agent_id":"claude","slug":"triage","skills":["rust"]}"#,
            r#"{"action":"bots.models","agent_id":"antigravity"}"#,
            r#"{"action":"bots.sessions.list","bot_id":"b1"}"#,
            r#"{"action":"bots.sessions.stop","bot_id":"b1","session_id":7}"#,
            r#"{"action":"bots.schedule.run","bot_id":"b1","schedule_id":"nightly"}"#,
            r#"{"action":"bots.schedule.toggle","bot_id":"b1","schedule_id":"nightly","enabled":false}"#,
            r#"{"action":"bots.update","bot_id":"b1","agent_id":"antigravity","model":"gemini-3.8-flash-low","clear_effort":true}"#,
            r#"{"action":"handoff","session":1,"agent":"antigravity"}"#,
            r#"{"action":"bots.chat.open","bot_id":"b1","prompt":"check inbox"}"#,
            r#"{"action":"bots.items","limit":25,"cursor":"10","include_snoozed":true}"#,
            r#"{"action":"bots.items","status":"needs_you","limit":25}"#,
            r#"{"action":"bots.item.answer","item_id":"item-1","option_index":0,"answer_text":"Go"}"#,
            r#"{"action":"bots.groups.read","group_id":"grp-1","thread_id":"thr-1","limit":20}"#,
            r#"{"action":"bots.groups.send","group_id":"grp-1","text":"@b1 hello","reply_mode":"mentions"}"#,
            r#"{"action":"bots.groups.new_thread","group_id":"grp-1","title":"Triage"}"#,
            r#"{"action":"bots.groups.clear","group_id":"grp-1","thread_id":"thr-1"}"#,
            r#"{"action":"bots.groups.stop","group_id":"grp-1"}"#,
            r#"{"action":"bots.look_around","bot_id":"b1"}"#,
            r#"{"action":"bots.suggestions.list","bot_id":"b1","include_dismissed":false}"#,
            r#"{"action":"bots.suggestions.dismiss","bot_id":"b1","suggestion_id":"sug-1"}"#,
            r#"{"action":"bots.suggestions.start","bot_id":"b1","suggestion_id":"sug-1"}"#,
            r#"{"action":"bots.avatar.read","bot_id":"b1"}"#,
            r#"{"action":"repo_icons.read","keys":["616263"]}"#,
            r#"{"action":"bots.access.redeem","code":"KRILL-1234"}"#,
        ] {
            let parsed: Result<Action, _> = serde_json::from_str(payload);
            assert!(parsed.is_ok(), "failed parsing {payload}: {parsed:?}");
        }
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"bots.item.answer","item_id":"i","unknown":1}"#
            )
            .is_err()
        );

        // D-33(c): bound_group_view_payload enforces budget WITH "truncated" field present.
        let huge_msgs: Vec<Value> = (0..60)
            .map(|i| json!({"message_id": format!("m-{i}"), "body": "x".repeat(20_000)}))
            .collect();
        let bounded_grp = bound_group_view_payload(json!({
            "group": { "messages": huge_msgs }
        }))
        .unwrap();
        assert_eq!(bounded_grp["truncated"], true);
        assert!(
            wrapped_ok_len(&bounded_grp) < ipc::MAX_FRAME.saturating_sub(MOBILE_FRAME_HEADROOM)
        );
    }

    #[test]
    fn snapshot_and_repo_icons_read_resolve_icons_without_blocking_or_leaking_paths() {
        let base = std::env::temp_dir().join(format!("mk-pwa-repo-icons-{}", std::process::id()));
        fs::remove_dir_all(&base).ok();
        let state_dir = base.join("state");
        let repo = base.join("krill-demo");
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(repo.join("public")).unwrap();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"#;
        let fav = repo.join("public/favicon.svg");
        fs::write(&fav, svg).unwrap();
        fs::write(
            state_dir.join("projects.toml"),
            format!(
                r#"[[projects]]
id = "demo"
path = "{}"
display_name = "krill-demo"
kind = "git"
[projects.repo_icon]
kind = "image"
value = "{}"
"#,
                repo.display().to_string().replace('\\', "\\\\"),
                fav.display().to_string().replace('\\', "\\\\"),
            ),
        )
        .unwrap();

        let registry = Arc::new(Registry::new(None, Some(&state_dir)));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&state_dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );

        let rev_before = backend.effective_revision(&registry);
        // 1. Cold snapshot returns immediately with capability advertised and never leaks local icon path.
        let first_raw = backend.request(r#"{"action":"snapshot"}"#);
        let first: Value = serde_json::from_str(&first_raw).unwrap();
        assert_eq!(first["ok"], true);
        assert_eq!(first["data"]["capabilities"]["repo_icons"], true);
        assert_eq!(first["data"]["capabilities"]["image_viewer"], true);
        let first_repo = &first["data"]["repositories"][0];
        assert!(
            first_repo["icon"].is_null(),
            "cold snapshot must not block or emit raw local file paths: {first_repo}"
        );
        let repo_key = first_repo["key"].as_str().unwrap().to_owned();

        // 2. Background SWR probe resolves the favicon and bumps effective_revision.
        let deadline = Instant::now() + Duration::from_secs(5);
        while (!backend.repo_icons.is_idle() || backend.repo_icons.revision() == 0)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(backend.repo_icons.is_idle());
        assert_ne!(backend.effective_revision(&registry), rev_before);

        // 3. Warm snapshot emits compact content hash (no raw path, no inline base64).
        let second_raw = backend.request(r#"{"action":"snapshot"}"#);
        let second: Value = serde_json::from_str(&second_raw).unwrap();
        assert_eq!(second["ok"], true);
        let second_icon = &second["data"]["repositories"][0]["icon"];
        assert_eq!(second_icon["kind"], "image");
        let hash = second_icon["hash"].as_str().unwrap();
        assert_eq!(hash.len(), 16);
        assert!(second_icon.get("value").is_none());
        assert!(!second_raw.contains("favicon.svg"));

        // 4. Batch RPC serves the SVG payload for the registered key and ignores unknown keys.
        let read_raw = backend
            .request(&json!({"action": "repo_icons.read", "keys": [repo_key, "0000"]}).to_string());
        let read: Value = serde_json::from_str(&read_raw).unwrap();
        assert_eq!(read["ok"], true);
        assert_eq!(read["data"]["truncated"], false);
        let entry = &read["data"]["icons"][&repo_key];
        assert_eq!(entry["hash"], hash);
        assert_eq!(entry["mime"], "image/svg+xml");
        assert_eq!(
            entry["data_base64"].as_str().unwrap(),
            crate::mobile::ws::base64(svg, false)
        );
        assert!(read["data"]["icons"].get("0000").is_none());

        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn voice_mobile_rpc_actions_roundtrip_and_persist_config() {
        let dir = std::env::temp_dir().join(format!("krill-pwa-voice-rpc-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let backend = Backend::new(
            Weak::new(),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: 0,
                build: "test".to_owned(),
                instance_id: 1,
            },
        );
        // Unknown fields rejected by deny_unknown_fields
        assert!(serde_json::from_str::<Action>(r#"{"action":"voice.status","extra":1}"#).is_err());
        // voice.status returns structured payload
        let st: Value =
            serde_json::from_str(&backend.request(r#"{"action":"voice.status"}"#)).unwrap();
        assert_eq!(st["ok"], true);
        assert!(st["data"]["status"].is_string());
        assert_eq!(st["data"]["refine_enabled"], true);

        // voice.config_set persists refine_enabled + pinned word + target_lang and voice.config_get reads it back
        let set: Value = serde_json::from_str(&backend.request(
            r#"{"action":"voice.config_set","refine_enabled":false,"add_pinned":"Pipito","target_lang":"ja_JP"}"#,
        ))
        .unwrap();
        assert_eq!(set["ok"], true);
        assert_eq!(set["data"]["refine_enabled"], false);
        assert_eq!(set["data"]["pinned_vocab"], json!(["Pipito"]));
        assert_eq!(set["data"]["target_lang"], "ja-JP");

        let get: Value =
            serde_json::from_str(&backend.request(r#"{"action":"voice.config_get"}"#)).unwrap();
        assert_eq!(get["ok"], true);
        assert_eq!(get["data"]["refine_enabled"], false);
        assert_eq!(get["data"]["pinned_vocab"], json!(["Pipito"]));
        assert_eq!(get["data"]["target_lang"], "ja-JP");

        // voice.warm returns ok:true without blocking
        let warm: Value = serde_json::from_str(
            &backend.request(r#"{"action":"voice.warm","target_kind":"session","target_id":"7"}"#),
        )
        .unwrap();
        assert_eq!(warm["ok"], true);
        assert_eq!(warm["data"]["ok"], true);

        // voice.feedback boosts corrected word into auto_vocab
        let fb: Value = serde_json::from_str(
            &backend.request(
                r#"{"action":"voice.feedback","before":"크릴 데몬","after":"krilld","target_kind":"session","target_id":"7"}"#,
            ),
        )
        .unwrap();
        assert_eq!(fb["ok"], true);
        assert!(
            fb["data"]["boosted"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "krilld")
        );

        // voice.transcribe accepts first chunk of multi-chunk upload
        let chunk: Value = serde_json::from_str(
            &backend.request(
                r#"{"action":"voice.transcribe","upload_id":"u1","chunk_index":0,"total_chunks":2,"data_b64":"UklGRg==","target_kind":"bot_chat","target_id":"b1"}"#,
            ),
        )
        .unwrap();
        assert_eq!(chunk["ok"], true);
        assert_eq!(chunk["data"]["chunk_accepted"], true);
        assert_eq!(chunk["data"]["received"], 1);
        assert_eq!(chunk["data"]["total"], 2);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sanitize_prompt_input_strips_escape_and_control_bytes() {
        assert_eq!(
            sanitize_prompt_input("hi\x1b[201~\nthere\x03\x7f\t\r"),
            b"hi[201~\nthere\t\r"
        );
        assert_eq!(sanitize_prompt_input("\x03\x1b\x00\x7f"), b"");
    }

    #[test]
    fn prompt_photos_enforce_combined_512kib_budget() {
        let registry = Arc::new(Registry::new(None, None));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        // Each photo is 260 KiB raw (354,988 B base64), individually <= 512 KiB,
        // combined 520 KiB > 512 KiB while total JSON stays under 750,000 B.
        let one_photo = "A".repeat(354_988);
        let req = json!({
            "action": "prompt",
            "session": 1,
            "text": "two large photos",
            "photos": [
                {"mime": "image/jpeg", "data": one_photo},
                {"mime": "image/jpeg", "data": one_photo},
            ]
        })
        .to_string();
        assert!(req.len() < 750_000, "req len = {}", req.len());
        let resp: Value = serde_json::from_str(&backend.request(&req)).unwrap();
        assert_eq!(resp["ok"], false);
        assert!(
            resp["error"]
                .as_str()
                .is_some_and(|e| e.contains("Photos are too large to send together")),
            "unexpected error: {resp}"
        );
    }

    #[test]
    fn bound_bot_list_payload_oversized_non_items_entry_clears_next_cursor() {
        let oversized = vec![
            json!({"id": "b0", "name": "ok"}),
            json!({"id": "b1", "name": "x".repeat(ipc::MAX_FRAME)}),
            json!({"id": "b2", "name": "after"}),
        ];
        let bounded = bound_bot_list_payload(&oversized, "bots", 1, 25, 3, None, &[]).unwrap();
        assert_eq!(bounded["truncated"], true);
        assert_eq!(bounded["bots"].as_array().unwrap().len(), 0);
        assert!(
            bounded["next_cursor"].is_null(),
            "next_cursor must not loop back to slice_start: {bounded}"
        );
    }

    #[test]
    fn mobile_bots_item_waiting_capability_and_legacy_downgrade() {
        let dir = std::env::temp_dir().join(format!(
            "krill-pwa-bot-waiting-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let mgr = registry.bots().unwrap();
        let bot = match mgr.handle_rpc(
            &registry,
            krill_proto::bots::BotRpcRequest::CreateBot(Box::new(
                krill_proto::bots::CreateBotParams {
                    name: "Mobile Wait Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
            )),
        ) {
            krill_proto::bots::BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };

        // Snapshot advertises bots_item_waiting capability.
        let snap: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap["ok"], true, "{snap}");
        assert_eq!(snap["data"]["capabilities"]["bots_item_waiting"], true);

        // Create a waiting item via mobile RPC.
        let created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": bot.id.as_str(),
                    "title": "Deploy staging",
                    "status": "waiting",
                    "waiting_reason": "CI on PR #42"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");
        assert_eq!(created["data"]["item"]["status"], "waiting");
        assert_eq!(created["data"]["item"]["waiting_reason"], "CI on PR #42");

        // Legacy mobile client (omitting capabilities) receives downgraded working item.
        let legacy_list: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.items",
                    "bot_id": bot.id.as_str(),
                    "include_closed": false
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(legacy_list["ok"], true, "{legacy_list}");
        assert_eq!(legacy_list["data"]["items"][0]["status"], "working");
        assert!(
            legacy_list["data"]["items"][0]
                .get("waiting_reason")
                .is_none()
        );

        // Updated mobile PWA advertising bots.item-waiting.v1 receives Waiting intact.
        let modern_list: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.items",
                    "bot_id": bot.id.as_str(),
                    "status": "waiting",
                    "include_closed": false,
                    "capabilities": [krill_proto::bots::BOTS_ITEM_WAITING_CAPABILITY]
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(modern_list["ok"], true, "{modern_list}");
        assert_eq!(modern_list["data"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(modern_list["data"]["items"][0]["status"], "waiting");
        assert_eq!(
            modern_list["data"]["items"][0]["waiting_reason"],
            "CI on PR #42"
        );
        assert!(modern_list["data"]["items"][0]["waiting_since_ms"].is_u64());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mobile_bots_composite_bundles_etag_and_avatar_batch() {
        let dir = std::env::temp_dir().join(format!(
            "krill-pwa-bot-bundles-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        // Inactive bots directory returns empty bundles + valid etag + unchanged on repeat.
        let empty_hub: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.hub"}"#)).unwrap();
        assert_eq!(empty_hub["ok"], true, "{empty_hub}");
        assert_eq!(empty_hub["data"]["bots"].as_array().unwrap().len(), 0);
        let empty_etag = empty_hub["data"]["etag"].as_str().unwrap().to_owned();
        let empty_hub_again: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","since":empty_etag}).to_string()),
        )
        .unwrap();
        assert_eq!(empty_hub_again["data"]["unchanged"], true);

        // Create two bots (one agy, one claude), upload an avatar, create an item.
        let mgr = registry.bots().unwrap();
        let create = |name: &str, agent: &str| match mgr.handle_rpc(
            &registry,
            krill_proto::bots::BotRpcRequest::CreateBot(Box::new(
                krill_proto::bots::CreateBotParams {
                    name: name.to_owned(),
                    agent_id: agent.to_owned(),
                    description: format!("{agent} helper"),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
            )),
        ) {
            krill_proto::bots::BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };
        let b1 = create("Agy Helper", "agy");
        let b2 = create("Claude Helper", "claude");
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 128, 255, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        mgr.store().upload_avatar(&b1.id, &png, 1_000).unwrap();

        let created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": b1.id.as_str(),
                    "title": "Confirm release",
                    "status": "needs_you"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");

        // Snapshot advertises bots_bundle and accurate needs_you count via count_needs_you.
        let snap: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap["data"]["capabilities"]["bots_bundle"], true);
        assert_eq!(snap["data"]["bots"]["count"], 2);
        assert_eq!(snap["data"]["bots"]["needs_you"], 1);

        // bots.hub returns bots, items, sessions, groups, statuses, requests + etag.
        let hub: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.hub","limit":50}"#)).unwrap();
        assert_eq!(hub["ok"], true, "{hub}");
        assert_eq!(hub["data"]["bots"].as_array().unwrap().len(), 2);
        assert_eq!(hub["data"]["items"].as_array().unwrap().len(), 1);
        let hub_etag = hub["data"]["etag"].as_str().unwrap().to_owned();
        let hub_304: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","limit":50,"since":hub_etag}).to_string()),
        )
        .unwrap();
        assert_eq!(hub_304["data"]["unchanged"], true);

        // bots.workspace returns single bot + rail when requested, and honors ETag.
        let ws: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.workspace",
                    "bot_id": b1.id.as_str(),
                    "include_rail": true
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws["ok"], true, "{ws}");
        assert_eq!(ws["data"]["bot"]["id"], b1.id.as_str());
        assert_eq!(ws["data"]["bot"]["agent_id"], "agy");
        assert_eq!(ws["data"]["bots"].as_array().unwrap().len(), 2);
        assert_eq!(ws["data"]["items"].as_array().unwrap().len(), 1);
        let ws_etag = ws["data"]["etag"].as_str().unwrap().to_owned();
        let ws_304: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.workspace",
                    "bot_id": b1.id.as_str(),
                    "include_rail": true,
                    "since": ws_etag
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws_304["data"]["unchanged"], true);

        // bots.workspace with include_rail: false omits rail lists for compact payloads.
        let ws_slim: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.workspace",
                    "bot_id": b2.id.as_str(),
                    "include_rail": false
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws_slim["ok"], true, "{ws_slim}");
        assert!(ws_slim["data"].get("bots").is_none());

        // bots.todo returns filtered items + failed_automations + etag.
        let todo: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.todo",
                    "status": "needs_you",
                    "limit": 25
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(todo["ok"], true, "{todo}");
        assert_eq!(todo["data"]["items"].as_array().unwrap().len(), 1);
        assert!(todo["data"]["failed_automations"].is_array());
        let todo_etag = todo["data"]["etag"].as_str().unwrap().to_owned();
        let todo_304: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.todo",
                    "status": "needs_you",
                    "limit": 25,
                    "since": todo_etag
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(todo_304["data"]["unchanged"], true);

        // bots.avatars.read batches uploaded PNG, bundled mascot SVG, and emoji-only (null) cleanly.
        let b3 = match mgr.handle_rpc(
            &registry,
            krill_proto::bots::BotRpcRequest::CreateBot(Box::new(
                krill_proto::bots::CreateBotParams {
                    name: "Emoji Helper".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: "emoji only".to_owned(),
                    emoji: Some("🦀".to_owned()),
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
            )),
        ) {
            krill_proto::bots::BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };
        let avs: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.avatars.read",
                    "bot_ids": [b1.id.as_str(), b2.id.as_str(), b3.id.as_str()]
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(avs["ok"], true, "{avs}");
        assert_eq!(avs["data"]["avatars"][b1.id.as_str()]["mime"], "image/png");
        assert_eq!(
            avs["data"]["avatars"][b2.id.as_str()]["mime"],
            "image/svg+xml"
        );
        assert!(
            avs["data"]["avatars"][b2.id.as_str()]["data_base64"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(avs["data"]["avatars"][b3.id.as_str()].is_null());
        assert_eq!(avs["data"]["remaining"].as_array().unwrap().len(), 0);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn finish_bundle_with_etag_respects_frame_limit_across_26_byte_etag_boundary() {
        let limit = ipc::MAX_FRAME - MOBILE_FRAME_HEADROOM;
        for k in 1..=26 {
            let target_pre_etag = limit - k;
            let base = json!({
                "items": [
                    {"uid": "u1", "last_activity_at_ms": 1000, "title": "first"},
                    {"uid": "u2", "last_activity_at_ms": 900, "title": ""}
                ],
                "items_next_cursor": null
            });
            let base_len = wrapped_ok_len(&base);
            assert!(target_pre_etag > base_len);
            let pad = "a".repeat(target_pre_etag - base_len);
            let payload = json!({
                "items": [
                    {"uid": "u1", "last_activity_at_ms": 1000, "title": "first"},
                    {"uid": "u2", "last_activity_at_ms": 900, "title": pad}
                ],
                "items_next_cursor": null
            });
            assert_eq!(wrapped_ok_len(&payload), target_pre_etag);
            let finished = Backend::finish_bundle_with_etag(payload, None).unwrap();
            assert!(
                wrapped_ok_len(&finished) < limit,
                "k={k}: wrapped len {} exceeded limit {limit}",
                wrapped_ok_len(&finished)
            );
            assert!(finished["etag"].is_string());
        }
    }

    #[test]
    fn finish_bundle_with_etag_rewinds_items_and_bots_next_cursors_when_popping() {
        let big = "x".repeat(ipc::MAX_FRAME / 2);
        // Oversized items bundle with null initial cursor must rewind items_next_cursor to last retained item.
        let items_null = json!({
            "items": [
                {"uid": "item-1", "last_activity_at_ms": 300, "title": big.clone()},
                {"uid": "item-2", "last_activity_at_ms": 200, "title": big.clone()},
                {"uid": "item-3", "last_activity_at_ms": 100, "title": big.clone()}
            ],
            "items_next_cursor": null
        });
        let res = Backend::finish_bundle_with_etag(items_null, None).unwrap();
        assert_eq!(res["truncated"], true);
        assert_eq!(res["items"].as_array().unwrap().len(), 1);
        assert_eq!(res["items_next_cursor"], "300|item-1");

        // Oversized items bundle with non-null initial cursor must also rewind to last retained item.
        let items_nonnull = json!({
            "items": [
                {"uid": "item-a", "last_activity_at_ms": 500, "title": big.clone()},
                {"uid": "item-b", "last_activity_at_ms": 400, "title": big.clone()}
            ],
            "items_next_cursor": "400|item-b"
        });
        let res = Backend::finish_bundle_with_etag(items_nonnull, None).unwrap();
        assert_eq!(res["truncated"], true);
        assert_eq!(res["items"].as_array().unwrap().len(), 1);
        assert_eq!(res["items_next_cursor"], "500|item-a");

        // Oversized bots.hub bundle must rewind bots_next_cursor to retained bots.len().
        let bots_bundle = json!({
            "bots": [
                {"id": "b1", "name": big.clone()},
                {"id": "b2", "name": big.clone()},
                {"id": "b3", "name": big}
            ],
            "bots_next_cursor": null
        });
        let res = Backend::finish_bundle_with_etag(bots_bundle, None).unwrap();
        assert_eq!(res["truncated"], true);
        assert_eq!(res["bots"].as_array().unwrap().len(), 1);
        assert_eq!(res["bots_next_cursor"], "1");
    }

    #[test]
    #[cfg(unix)]
    fn action_photo_does_not_leak_temp_file_on_agy_auth_screen() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("mk-photo-auth-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&dir)));
        reg.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let id = SessionId(777);
        let mut peer = reg
            .insert_mock_live_session_for_test(id, dir.clone())
            .unwrap();
        peer.write_all(b"You are not logged into Antigravity.\r\nClick here to authenticate.\r\n")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if reg
                .session_capture(id)
                .is_some_and(|s| krill_proto::screen::agy::auth_login_screen(&s))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            reg.session_capture(id)
                .is_some_and(|s| krill_proto::screen::agy::auth_login_screen(&s)),
            "mock session must display agy auth screen"
        );

        let paste_dir = std::env::temp_dir().join("krill-paste");
        let before: HashSet<_> = fs::read_dir(&paste_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();

        // 1x1 valid PNG bytes + unique per-test probe trailer so parallel tests sharing
        // `$TMPDIR/krill-paste` (`attach_put` `.partial` files or other `photo` tests) never race.
        let mut probe_bytes = decode_base64(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
        )
        .unwrap();
        probe_bytes.extend_from_slice(
            format!("agy-auth-probe-{}-{}", std::process::id(), unix_ms()).as_bytes(),
        );
        let png_b64 = crate::mobile::ws::base64(&probe_bytes, false);
        let reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "photo",
                    "session": id.0,
                    "mime": "image/png",
                    "data": png_b64,
                    "prompt": "check"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(reply["ok"], false, "expected auth_required error: {reply}");
        assert!(
            reply["error"]
                .as_str()
                .unwrap_or_default()
                .contains("auth_required")
        );

        let after: HashSet<_> = fs::read_dir(&paste_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .collect();
        let leaked: Vec<_> = after
            .difference(&before)
            .filter(|name| {
                let s = name.to_string_lossy();
                s.starts_with("mobile-")
                    && Path::new(s.as_ref())
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                    && fs::read(paste_dir.join(name)).ok().as_deref()
                        == Some(probe_bytes.as_slice())
            })
            .collect();
        assert!(leaked.is_empty(), "leaked temp photo files: {leaked:?}");
        drop(peer);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(unix)]
    fn action_chat_clear_and_prompt_clear_retire_binding() {
        let dir = std::env::temp_dir().join(format!("mk-chat-clear-rpc-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&dir)));
        reg.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let id = SessionId(778);
        let _peer = reg
            .insert_mock_live_session_for_test(id, dir.clone())
            .unwrap();
        let old_tp = dir.join("old.jsonl");
        fs::write(&old_tp, "{}\n").unwrap();
        let launch_path = dir.join("agent-launches").join("778.json");
        fs::create_dir_all(launch_path.parent().unwrap()).unwrap();
        fs::write(
            &launch_path,
            serde_json::to_vec(&json!({
                "profile": "agy",
                "permission": "yolo",
                "session_id": "conv-old-rpc",
                "transcript_path": old_tp.to_string_lossy(),
                "cwd": dir.to_string_lossy().as_bytes(),
                "hibernation_blocked": false,
                "launched_at": 1_700_000_000u64,
            }))
            .unwrap(),
        )
        .unwrap();

        let reply: Value = serde_json::from_str(
            &backend.request(&json!({"action": "chat_clear", "session": id.0}).to_string()),
        )
        .unwrap();
        assert_eq!(reply["ok"], true, "chat_clear should succeed: {reply}");
        assert_eq!(reply["data"]["cleared"], true);
        let cleared_at_ms = reply["data"]["cleared_at_ms"]
            .as_u64()
            .expect("chat_clear must return cleared_at_ms");
        assert_eq!(reg.chat_cleared_at_ms(id), Some(cleared_at_ms));

        let poll_latest: Value = serde_json::from_str(
            &backend.request(
                &json!({"action": "chat_poll", "session": id.0, "offset": 0, "latest": true})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            poll_latest["ok"], true,
            "latest chat_poll should succeed: {poll_latest}"
        );
        assert_eq!(poll_latest["data"]["bound"], false);
        assert_eq!(
            poll_latest["data"]["cleared_at_ms"].as_u64(),
            Some(cleared_at_ms),
            "latest chat_poll must include cleared_at_ms: {poll_latest}"
        );

        let poll: Value = serde_json::from_str(
            &backend
                .request(&json!({"action": "chat_poll", "session": id.0, "offset": 0}).to_string()),
        )
        .unwrap();
        assert_eq!(poll["ok"], true, "chat_poll should succeed: {poll}");
        assert_eq!(poll["data"]["bound"], false);
        assert_eq!(poll["data"]["items"].as_array().map(Vec::len), Some(0));
        assert_eq!(
            poll["data"]["cleared_at_ms"].as_u64(),
            Some(cleared_at_ms),
            "incremental chat_poll must include cleared_at_ms: {poll}"
        );

        // When a new conversation starts and `poll_chat_for_feed` produces a delta,
        // the delta must also carry `cleared_at_ms`.
        let new_tp = dir.join("new.jsonl");
        fs::write(
            &new_tp,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hello after clear\"}}\n",
        )
        .unwrap();
        fs::write(
            &launch_path,
            serde_json::to_vec(&json!({
                "profile": "claude",
                "permission": "yolo",
                "session_id": "conv-new-rpc",
                "transcript_path": new_tp.to_string_lossy(),
                "cwd": dir.to_string_lossy().as_bytes(),
                "hibernation_blocked": false,
                "launched_at": 1_700_000_000u64,
            }))
            .unwrap(),
        )
        .unwrap();
        let feed_poll = backend.poll_chat_for_feed(id.0, 0).expect("feed poll");
        let delta = feed_poll.delta.expect("expected chat feed delta");
        assert_eq!(
            delta["cleared_at_ms"].as_u64(),
            Some(cleared_at_ms),
            "chat feed delta must include cleared_at_ms: {delta}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mob_1_and_mob_14_prompt_and_photo_route_bound_bot_sessions_through_serialized_delivery() {
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::bots::{
            BotRpcRequest, BotRpcResponse, BotSessionKind, CreateBotParams, MemorySnapshot,
        };

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-mob1-mob14-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        let mgr = registry.bots().unwrap();
        let bot = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Serialized Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Tests MOB-1 & MOB-14".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("unexpected create bot reply: {other:?}"),
        };

        let sid = SessionId(777);
        crate::session::lock(mgr.runtime().sessions_for_test()).insert(
            sid,
            BotSessionBinding {
                bot_id: bot.id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: 0,
                label: "Home".to_owned(),
                label_source: crate::bots::runtime::BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: unix_ms(),
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "mob1-test".into(),
                instance_id: 1,
            },
        );

        // MOB-1: Action::Prompt routes through BotRuntime::deliver_owner_prompt, returning
        // the bot-specific actionable error instead of falling through to raw PTY/invalid.
        let prompt_res: Value =
            serde_json::from_str(&backend.request(
                &json!({"action":"prompt","session":sid.0,"text":"hello bot"}).to_string(),
            ))
            .unwrap();
        assert_eq!(prompt_res["ok"], false, "{prompt_res}");
        assert!(
            prompt_res["error"]
                .as_str()
                .is_some_and(|e| e.contains("bot session is not running")),
            "MOB-1: expected serialized bot delivery error, got: {prompt_res}"
        );

        // MOB-14: Action::Photo with prompt ALSO routes through serialized bot delivery.
        let tiny_png_b64 = crate::mobile::ws::base64(
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc```\x00\x00\x00\x04\x00\x01\xf6\x178U\x00\x00\x00\x00IEND\xaeB`\x82",
            false,
        );
        let photo_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "photo",
                    "session": sid.0,
                    "mime": "image/png",
                    "data": tiny_png_b64,
                    "prompt": "inspect this"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(photo_res["ok"], false, "{photo_res}");
        assert!(
            photo_res["error"]
                .as_str()
                .is_some_and(|e| e.contains("bot session is not running")),
            "MOB-14: expected serialized bot delivery error for photo+prompt, got: {photo_res}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mob_2_bots_sessions_rpc_exposes_kind_and_sorts_home_first() {
        use crate::bots::runtime::BotSessionBinding;
        use krill_proto::bots::{
            BotRpcRequest, BotRpcResponse, BotSessionKind, CreateBotParams, MemorySnapshot,
        };

        let dir =
            std::env::temp_dir().join(format!("mk-pwa-mob2-{}-{}", std::process::id(), unix_ms()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        let mgr = registry.bots().unwrap();
        let bot = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Kind Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Tests MOB-2".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("unexpected create bot reply: {other:?}"),
        };

        {
            let now = unix_ms();
            let mut map = crate::session::lock(mgr.runtime().sessions_for_test());
            map.insert(
                SessionId(201),
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Group,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 0,
                    label: "Eng Group".to_owned(),
                    label_source: crate::bots::runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: now.saturating_add(1_000),
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
            map.insert(
                SessionId(202),
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Home,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 0,
                    label: "Home".to_owned(),
                    label_source: crate::bots::runtime::BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: now,
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "mob2-test".into(),
                instance_id: 1,
            },
        );
        let resp: Value =
            serde_json::from_str(&backend.request(
                &json!({"action":"bots.sessions.list","bot_id":bot.id.as_str()}).to_string(),
            ))
            .unwrap();
        assert_eq!(resp["ok"], true, "{resp}");
        let sessions = resp["data"]["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0]["session_id"], 202);
        assert_eq!(sessions[0]["kind"], "home");
        assert_eq!(sessions[1]["session_id"], 201);
        assert_eq!(sessions[1]["kind"], "group");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mob_7_chat_page_value_stays_strictly_below_max_frame() {
        use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};

        let make_item = |text: String| ChatItem {
            kind: ChatItemKind::Assistant,
            text,
            ..Default::default()
        };

        // Case 1: Many items totaling > 1.5 MiB drop oldest items from front and mark has_earlier.
        let mut many_items = Vec::new();
        for i in 0..160 {
            many_items.push(make_item(format!("msg-{i}: {}", "a".repeat(12_000))));
        }
        let val_many = chat_page_value(
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "s-many".into(),
                transcript_path: "/tmp/t.jsonl".into(),
                next_offset: 2_000_000,
                reset: false,
                bound: true,
                items: many_items,
                context_usage: None,
            },
            0,
        )
        .unwrap();
        assert!(
            wrapped_ok_len(&val_many) <= CHAT_PAGE_MAX_BYTES,
            "MOB-7: bounded multi-item page must fit below MAX_FRAME-1024, got {}",
            wrapped_ok_len(&val_many)
        );
        assert_eq!(val_many["has_earlier"], true);
        let kept = val_many["items"].as_array().unwrap();
        assert!(!kept.is_empty());
        assert!(
            kept.last()
                .and_then(|v| v["text"].as_str())
                .is_some_and(|s| s.starts_with("msg-159:")),
            "newest item must be preserved when trimming oldest front items"
        );

        // Case 2: Single giant 1.5 MiB item truncates strings safely below MAX_FRAME-1024.
        let val_single = chat_page_value(
            ChatPollSnapshot {
                agent: "claude".into(),
                session_id: "s-one".into(),
                transcript_path: "/tmp/t2.jsonl".into(),
                next_offset: 1_600_000,
                reset: false,
                bound: true,
                items: vec![make_item("z".repeat(1_500_000))],
                context_usage: None,
            },
            0,
        )
        .unwrap();
        assert!(
            wrapped_ok_len(&val_single) <= CHAT_PAGE_MAX_BYTES,
            "MOB-7: single giant item must truncate below MAX_FRAME-1024, got {}",
            wrapped_ok_len(&val_single)
        );
        assert_eq!(val_single["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn mob_9_bots_create_canonicalizes_agent_and_returns_readable_validation_errors() {
        let dir =
            std::env::temp_dir().join(format!("mk-pwa-mob9-{}-{}", std::process::id(), unix_ms()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "mob9-test".into(),
                instance_id: 1,
            },
        );

        // Non-canonical agent_id alias ("antigravity") is canonicalized to "agy".
        let created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "Alias Bot",
                    "agent_id": "antigravity",
                    "description": ""
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");
        assert_eq!(created["data"]["bot"]["agent_id"], "agy");

        // Name exceeding 64 UTF-8 bytes returns readable BotValidationError, NOT generic framing error.
        let long_name = "한".repeat(25); // 75 UTF-8 bytes > 64
        let long_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": long_name,
                    "agent_id": "claude",
                    "description": ""
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(long_res["ok"], false, "{long_res}");
        let err = long_res["error"].as_str().unwrap_or("");
        assert!(
            err.contains("64 bytes"),
            "MOB-9: expected readable 64-byte validation error, got: {err}"
        );
        assert!(!err.contains("invalid mobile authentication or frame"));

        // Windows reserved slug returns readable validation error.
        let reserved: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "Reserved",
                    "slug": "con",
                    "agent_id": "claude",
                    "description": ""
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(reserved["ok"], false, "{reserved}");
        assert!(
            reserved["error"]
                .as_str()
                .is_some_and(|e| e.contains("reserved")),
            "MOB-9: expected reserved slug error, got: {reserved}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mob_11_prioritize_snapshot_sessions_preserves_live_bot_sessions_beyond_64_cap() {
        use crate::registry::MobileSessionRow;

        let make_status = |state: control::AgentState| control::AgentStatus {
            state,
            source: None,
            confidence: control::Confidence::Low,
            agent: String::new(),
            since_unix_ns: 0,
            foreground: None,
            title: None,
            subagents: Vec::new(),
            root_shell: None,
            startup_stall: None,
            turn_error: None,
        };
        let mut rows = Vec::new();
        for i in 1..=65u64 {
            rows.push(MobileSessionRow {
                info: control::Info {
                    session: SessionId(i),
                    pid: 1000 + u32::try_from(i).unwrap(),
                    status: Some(0),
                },
                cwd: b"/tmp/old".to_vec(),
                status: make_status(control::AgentState::Exited),
            });
        }
        for i in 66..=69u64 {
            rows.push(MobileSessionRow {
                info: control::Info {
                    session: SessionId(i),
                    pid: 1000 + u32::try_from(i).unwrap(),
                    status: None,
                },
                cwd: b"/tmp/live".to_vec(),
                status: make_status(control::AgentState::Done),
            });
        }
        // Session 70: newly created live bot session.
        rows.push(MobileSessionRow {
            info: control::Info {
                session: SessionId(70),
                pid: 2070,
                status: None,
            },
            cwd: b"/tmp/bot".to_vec(),
            status: make_status(control::AgentState::Done),
        });
        let bot_ids: HashSet<SessionId> = [SessionId(70)].into_iter().collect();
        prioritize_snapshot_sessions(&mut rows, &bot_ids);
        let kept: Vec<u64> = rows
            .into_iter()
            .take(64)
            .map(|r| r.info.session.0)
            .collect();
        assert_eq!(kept.len(), 64);
        assert_eq!(kept[0], 70, "MOB-11: live bot session must rank first");
        assert!(kept.contains(&69) && kept.contains(&66));
    }

    #[test]
    fn attach_put_stages_pdf_hwp_hwpx_normalizes_korean_and_validates_inputs() {
        let backend = Backend::new(
            Weak::new(),
            None,
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let id = krill_proto::drop::new_id().unwrap();
        let paste_root = paste_dir().unwrap();
        let staged_dir = paste_root.join(format!("mobile-{id}"));
        let partial_file = paste_root.join(format!("mobile-att-{id}.partial"));
        fs::remove_dir_all(&staged_dir).ok();
        fs::remove_file(&partial_file).ok();

        let payload: Vec<u8> = (0..(krill_proto::drop::CHUNK_BYTES + 1234))
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let nfd_name = "../../\u{1107}\u{1169}\u{1100}\u{1169}\u{1109}\u{1165}.hwp";

        // Chunk 1
        let c1: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "attach_put",
                    "upload": id,
                    "name": nfd_name,
                    "size": payload.len(),
                    "offset": 0,
                    "data": crate::mobile::ws::base64(&payload[..krill_proto::drop::CHUNK_BYTES], false),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(c1["ok"], true, "{c1}");
        assert_eq!(c1["data"]["received"], krill_proto::drop::CHUNK_BYTES);
        assert!(c1["data"].get("attachment_id").is_none());

        // Chunk 2 (final)
        let c2: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "attach_put",
                    "upload": id,
                    "name": nfd_name,
                    "size": payload.len(),
                    "offset": krill_proto::drop::CHUNK_BYTES,
                    "data": crate::mobile::ws::base64(&payload[krill_proto::drop::CHUNK_BYTES..], false),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(c2["ok"], true, "{c2}");
        assert_eq!(c2["data"]["received"], payload.len());
        assert_eq!(c2["data"]["attachment_id"], id);
        assert!(
            !partial_file.exists(),
            "partial file must be removed after publish"
        );

        let resolved = resolve_staged_attachment(&id).unwrap();
        assert_eq!(
            resolved.file_name().and_then(|n| n.to_str()),
            Some("보고서.hwp")
        );
        assert_eq!(fs::read(&resolved).unwrap(), payload);

        // Idempotent retry of final chunk returns the same result.
        let replay: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "attach_put",
                    "upload": id,
                    "name": nfd_name,
                    "size": payload.len(),
                    "offset": krill_proto::drop::CHUNK_BYTES,
                    "data": crate::mobile::ws::base64(&payload[krill_proto::drop::CHUNK_BYTES..], false),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(replay["ok"], true, "{replay}");
        assert_eq!(replay["data"]["received"], payload.len());
        assert_eq!(replay["data"]["attachment_id"], id);

        // Reject 0-byte, oversized (>20 MiB), bad ID, traversal-only filename, and insert without session.
        let bad_id = krill_proto::drop::new_id().unwrap();
        for bad in [
            json!({"action":"attach_put","upload":bad_id,"name":"a.pdf","size":0,"offset":0,"data":""}),
            json!({"action":"attach_put","upload":bad_id,"name":"a.pdf","size":MAX_ATTACHMENT_BYTES + 1,"offset":0,"data":"AA=="}),
            json!({"action":"attach_put","upload":"../escape","name":"a.pdf","size":1,"offset":0,"data":"AA=="}),
            json!({"action":"attach_put","upload":bad_id.to_uppercase(),"name":"a.pdf","size":1,"offset":0,"data":"AA=="}),
            json!({"action":"attach_put","upload":bad_id,"name":"..","size":1,"offset":0,"data":"AA=="}),
            json!({"action":"attach_put","upload":bad_id,"name":"a.hwpx","size":1,"offset":0,"data":"AA==","insert":true}),
        ] {
            let reply: Value = serde_json::from_str(&backend.request(&bad.to_string())).unwrap();
            assert_eq!(reply["ok"], false, "must reject invalid attach_put: {bad}");
        }

        // Action::Prompt rejects bad attachment ID, missing ID, duplicate ID, and >4 total attachments.
        for bad_prompt in [
            json!({"action":"prompt","session":1,"text":"","attachments":["../bad"]}),
            json!({"action":"prompt","session":1,"text":"","attachments":[krill_proto::drop::new_id().unwrap()]}),
            json!({"action":"prompt","session":1,"text":"","attachments":[id, id]}),
            json!({
                "action":"prompt",
                "session":1,
                "text":"too many",
                "photos":[
                    {"mime":"image/png","data":"Zg=="},
                    {"mime":"image/png","data":"Zg=="},
                    {"mime":"image/png","data":"Zg=="},
                    {"mime":"image/png","data":"Zg=="}
                ],
                "attachments":[id]
            }),
        ] {
            let reply: Value =
                serde_json::from_str(&backend.request(&bad_prompt.to_string())).unwrap();
            assert_eq!(
                reply["ok"], false,
                "must reject bad prompt attachments: {bad_prompt}"
            );
        }

        fs::remove_dir_all(&staged_dir).ok();
    }

    #[test]
    #[cfg(unix)]
    fn attach_put_insert_prompt_attachments_and_photo_prompt_deliver_to_pty() {
        let dir = std::env::temp_dir().join(format!(
            "mk-attach-pty-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&dir)));
        reg.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            },
        );
        let id = SessionId(789);
        let mut peer = reg
            .insert_mock_live_session_for_test(id, dir.clone())
            .unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        let read_available = |sock: &mut krill_proto::os::net::UnixStream| -> String {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        sock.set_read_timeout(Some(Duration::from_millis(60)))
                            .unwrap();
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        break;
                    }
                    Err(e) => panic!("unexpected peer read error: {e}"),
                }
            }
            sock.set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            String::from_utf8_lossy(&buf).into_owned()
        };

        // 1. Mobile Terminal direct insert (`insert: true`) with Korean `.pdf`
        let term_att_id = krill_proto::drop::new_id().unwrap();
        let pdf_bytes = b"%PDF-1.4\n%test";
        let ins_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "attach_put",
                    "upload": term_att_id,
                    "name": "계약서.pdf",
                    "size": pdf_bytes.len(),
                    "offset": 0,
                    "data": crate::mobile::ws::base64(pdf_bytes, false),
                    "session": id.0,
                    "insert": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ins_reply["ok"], true, "{ins_reply}");
        assert_eq!(ins_reply["data"]["attached"], true);
        assert_eq!(ins_reply["data"]["attachment_id"], term_att_id);
        let term_got = read_available(&mut peer);
        assert!(
            term_got.contains(&format!("mobile-{term_att_id}/계약서.pdf"))
                && term_got.ends_with(' '),
            "expected quoted Korean PDF path + trailing space, got: {term_got:?}"
        );

        // 2. Mobile Chat staged `.hwpx` submitted with empty `text` via Action::Prompt
        let chat_att_id = krill_proto::drop::new_id().unwrap();
        let hwpx_bytes = b"PK\x03\x04hwpx-body";
        let stage_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "attach_put",
                    "upload": chat_att_id,
                    "name": "공고문.hwpx",
                    "size": hwpx_bytes.len(),
                    "offset": 0,
                    "data": crate::mobile::ws::base64(hwpx_bytes, false),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(stage_reply["ok"], true, "{stage_reply}");
        let prompt_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "prompt",
                    "session": id.0,
                    "text": "",
                    "attachments": [chat_att_id],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(prompt_reply["ok"], true, "{prompt_reply}");
        let chat_got = read_available(&mut peer);
        assert!(
            chat_got.contains(&format!("mobile-{chat_att_id}/공고문.hwpx"))
                && chat_got.ends_with('\r'),
            "expected quoted Korean HWPX path + CR submit, got: {chat_got:?}"
        );

        // 3. Action::Photo with `prompt` delivers via `send_prompt` (quoted path + prompt + CR).
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let photo_reply: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "photo",
                    "session": id.0,
                    "mime": "image/png",
                    "data": png_b64,
                    "prompt": "스크린샷 확인해줘",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(photo_reply["ok"], true, "{photo_reply}");
        let photo_path = photo_reply["data"]["path"].as_str().unwrap().to_owned();
        let photo_got = read_available(&mut peer);
        assert!(
            photo_got.contains(&photo_path)
                && photo_got.contains("스크린샷 확인해줘")
                && photo_got.ends_with('\r'),
            "expected photo path + prompt + CR via send_prompt, got: {photo_got:?}"
        );

        let paste_root = paste_dir().unwrap();
        fs::remove_dir_all(paste_root.join(format!("mobile-{term_att_id}"))).ok();
        fs::remove_dir_all(paste_root.join(format!("mobile-{chat_att_id}"))).ok();
        fs::remove_file(&photo_path).ok();
        drop(peer);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prune_stale_attachment_staging_removes_expired_and_preserves_fresh_and_active() {
        let root = std::env::temp_dir().join(format!(
            "krill-att-prune-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&root).ok();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();

        let active_id = krill_proto::drop::new_id().unwrap();
        let stale_id = krill_proto::drop::new_id().unwrap();
        let published_id = krill_proto::drop::new_id().unwrap();

        let active_partial = root.join(format!("mobile-att-{active_id}.partial"));
        let active_tmp = root.join(format!(".tmp-mobile-{active_id}"));
        let stale_partial = root.join(format!("mobile-att-{stale_id}.partial"));
        let stale_tmp = root.join(format!(".tmp-mobile-{stale_id}"));
        let published_dir = root.join(format!("mobile-{published_id}"));
        let published_file = published_dir.join("보고서.pdf");

        fs::write(&active_partial, b"active").unwrap();
        fs::create_dir_all(&active_tmp).unwrap();
        fs::write(&stale_partial, b"stale").unwrap();
        fs::create_dir_all(&stale_tmp).unwrap();
        fs::write(stale_tmp.join("partial.hwp"), b"stale-tmp").unwrap();
        fs::create_dir_all(&published_dir).unwrap();
        fs::write(&published_file, b"keep-published").unwrap();

        #[cfg(unix)]
        let symlink_target = {
            let target = root.join("outside-target");
            fs::write(&target, b"do-not-delete").unwrap();
            let link = root.join(format!(
                "mobile-att-{}.partial",
                krill_proto::drop::new_id().unwrap()
            ));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            target
        };

        // 1. Fresh entries are preserved when `now` is current time.
        prune_stale_attachment_staging(
            &root,
            &active_id,
            krill_proto::drop::PARTIAL_TTL,
            std::time::SystemTime::now(),
        );
        assert!(stale_partial.exists(), "fresh partial must be preserved");
        assert!(stale_tmp.exists(), "fresh temp dir must be preserved");

        // 2. Once older than PARTIAL_TTL, stale partial & temp dirs are pruned while active,
        // published, and symlink targets stay untouched.
        let future =
            std::time::SystemTime::now() + krill_proto::drop::PARTIAL_TTL + Duration::from_secs(60);
        prune_stale_attachment_staging(&root, &active_id, krill_proto::drop::PARTIAL_TTL, future);
        assert!(!stale_partial.exists(), "expired partial must be pruned");
        assert!(!stale_tmp.exists(), "expired temp dir must be pruned");
        assert!(
            active_partial.exists(),
            "active upload partial must survive"
        );
        assert!(active_tmp.exists(), "active upload temp dir must survive");
        assert!(published_file.exists(), "published attachment must survive");
        #[cfg(unix)]
        assert!(
            symlink_target.exists(),
            "symlink targets must never be followed or deleted"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn quote_mobile_attachment_path_uses_windows_double_quotes_and_posix_single_quotes() {
        let win_korean = Path::new(r"C:\Users\owen\Temp\krill-paste\mobile-1\한글 문서.hwp");
        assert_eq!(
            quote_mobile_attachment_path(win_korean, true),
            r#""C:\Users\owen\Temp\krill-paste\mobile-1\한글 문서.hwp""#
        );

        let win_apostrophe = Path::new(r"C:\Users\O'Brien\Temp\보고서 (최종) 100%.pdf");
        assert_eq!(
            quote_mobile_attachment_path(win_apostrophe, true),
            r#""C:\Users\O'Brien\Temp\보고서 (최종) 100%.pdf""#
        );

        let unix_korean = Path::new("/tmp/krill-paste/mobile-1/한글 문서.hwp");
        assert_eq!(
            quote_mobile_attachment_path(unix_korean, false),
            "'/tmp/krill-paste/mobile-1/한글 문서.hwp'"
        );

        let unix_apostrophe = Path::new("/tmp/krill-paste/O'Brien/보고서.pdf");
        assert_eq!(
            quote_mobile_attachment_path(unix_apostrophe, false),
            r#"'/tmp/krill-paste/O'"'"'Brien/보고서.pdf'"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn bot_1_model_4_model_2_mob_5_mob_6c_backend_fixes() {
        use std::io::Write as _;

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-backend-fixes-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&dir)));
        reg.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "backend-fixes-test".into(),
                instance_id: 1,
            },
        );

        let sid = SessionId(9301);
        let mut peer = reg
            .insert_mock_live_session_for_test(sid, dir.clone())
            .unwrap();
        reg.set_agent_state_for_test(sid, control::AgentState::Done);

        // BOT-1: Active session emits `agent_exited: false`; exited agent emits `agent_exited: true`.
        let snap_active: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        assert_eq!(snap_active["ok"], true, "{snap_active}");
        let card_active = snap_active["data"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == sid.0)
            .expect("session card in snapshot");
        assert_eq!(card_active["agent_exited"], false);

        // MOB-6C: Waiting state WITHOUT live prompt on screen must allow PromptMode::Steer.
        reg.set_agent_state_for_test(sid, control::AgentState::Waiting);
        let steer_ok: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "prompt",
                    "session": sid.0,
                    "text": "keep going",
                    "mode": "steer",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            steer_ok["ok"], true,
            "MOB-6C: steer must succeed when Waiting has no live prompt on screen: {steer_ok}"
        );

        // MOB-6C: Waiting state WITH an interactive prompt detected on screen must block Steer.
        let prompt_screen =
            "\x1b[2J\x1b[HDo you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\nEsc to cancel\r\n";
        peer.write_all(prompt_screen.as_bytes()).unwrap();
        let tap = reg.session_tap(sid).unwrap();
        tap.wait_timeout(Duration::from_secs(1), |p| p.end > 0);
        std::thread::sleep(Duration::from_millis(30));
        let steer_blocked: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "prompt",
                    "session": sid.0,
                    "text": "blocked steer",
                    "mode": "steer",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            steer_blocked["ok"], false,
            "MOB-6C: steer must reject when live interactive prompt is on screen: {steer_blocked}"
        );

        // BOT-1 + MODEL-4 + BOT-9: AgentState::Exited reports `agent_exited: true` and
        // `mobile_composer_tap` + `sanitize_tap_reason` report `"Session has exited."`.
        reg.set_agent_state_for_test(sid, control::AgentState::Exited);
        *crate::session::lock(&backend.snapshot_cache) = None;
        let snap_exited: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        let card_exited = snap_exited["data"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == sid.0)
            .expect("exited card in snapshot");
        assert_eq!(card_exited["exited"], false);
        assert_eq!(card_exited["agent_exited"], true);

        let tap_err = reg.mobile_composer_tap(sid).unwrap_err();
        assert_eq!(tap_err.to_string(), "Session has exited.");
        assert_eq!(sanitize_tap_reason(&tap_err), "Session has exited.");

        // MODEL-2: `/clear` on exited session must be rejected BEFORE writing `/clear\r`.
        let clear_exited: Value =
            serde_json::from_str(&backend.request(
                &json!({"action": "prompt", "session": sid.0, "text": "/clear"}).to_string(),
            ))
            .unwrap();
        assert_eq!(clear_exited["ok"], false, "{clear_exited}");
        assert_eq!(clear_exited["error"], "Session has exited.");

        // MOB-5: Action::ChatClear clears any pending queued model change.
        let set_effort_parsed: Action = serde_json::from_str(
            r#"{"action":"set_effort","session":9301,"effort":"high","model":"gemini-4-argon"}"#,
        )
        .unwrap();
        assert!(matches!(
            set_effort_parsed,
            Action::SetEffort {
                session: 9301,
                ref effort,
                model: Some(ref m),
            } if effort == "high" && m == "gemini-4-argon"
        ));
        let clear_res: Value = serde_json::from_str(
            &backend.request(&json!({"action": "chat_clear", "session": sid.0}).to_string()),
        )
        .unwrap();
        assert_eq!(clear_res["ok"], true, "{clear_res}");
        assert!(
            crate::session::lock(&backend.pending_models)
                .get(&sid)
                .is_none()
        );

        drop(peer);
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn bot_5_and_bot_7_specific_chat_open_and_cold_rehydration() {
        use crate::bots::runtime::{BotChatLabelSource, BotSessionBinding};
        use krill_proto::bots::{
            BotRpcRequest, BotRpcResponse, BotSessionKind, CreateBotParams, MemorySnapshot,
            UpdateBotParams,
        };

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-bot5-bot7-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        // Seed a bot and persist a binding to disk via Registry #1.
        let reg1 = Arc::new(Registry::new(None, Some(&dir)));
        let mgr1 = reg1.bots().unwrap();
        let bot = match mgr1.handle_rpc(
            &reg1,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "RehydrateBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "BOT-5 & BOT-7 test".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("unexpected create bot reply: {other:?}"),
        };
        let chat_sid = SessionId(9401);
        // Make chat_sid resumable on disk so rehydration keeps it.
        fs::create_dir_all(dir.join("sessions").join(format!("{}.noindex", chat_sid.0))).unwrap();
        {
            crate::session::lock(mgr1.runtime().sessions_for_test()).insert(
                chat_sid,
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Chat,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 0,
                    label: "Secondary Chat".to_owned(),
                    label_source: BotChatLabelSource::User,
                    first_prompt: Some("secondary".to_owned()),
                    created_at_ms: unix_ms(),
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
            // Persist bindings by touching a rename (no-op label update) or via store.
            mgr1.runtime()
                .rename_chat(mgr1.store(), &bot.id, chat_sid, "Secondary Chat")
                .unwrap();
        }
        drop(reg1);

        // Fresh Registry #2 simulates cold daemon startup BEFORE any BotRpcRequest.
        let reg2 = Arc::new(Registry::new(None, Some(&dir)));
        let backend2 = Backend::new(
            Arc::downgrade(&reg2),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "bot5-bot7-test".into(),
                instance_id: 2,
            },
        );

        // BOT-7: `bots.hub` and `bots.workspace` rehydrate persisted bindings on cold startup.
        let hub: Value =
            serde_json::from_str(&backend2.request(r#"{"action":"bots.hub"}"#)).unwrap();
        assert_eq!(hub["ok"], true, "{hub}");
        let hub_sessions = hub["data"]["sessions"].as_array().unwrap();
        assert!(
            hub_sessions
                .iter()
                .any(|s| s["session_id"] == chat_sid.0 && s["kind"] == "chat"),
            "BOT-7: cold bots.hub must rehydrate persisted bot sessions: {hub}"
        );

        let ws: Value =
            serde_json::from_str(&backend2.request(
                &json!({"action": "bots.workspace", "bot_id": bot.id.as_str()}).to_string(),
            ))
            .unwrap();
        assert_eq!(ws["ok"], true, "{ws}");
        assert!(
            ws["data"]["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["session_id"] == chat_sid.0),
            "BOT-7: cold bots.workspace must include rehydrated sessions: {ws}"
        );

        // BOT-5: `bots.chat.open` with `session_id` returns live secondary Chat directly without
        // hijacking Home, and refuses paused bots cleanly with `bot_paused`.
        let live_chat_sid = SessionId(9402);
        let _peer = reg2
            .insert_mock_live_session_for_test(live_chat_sid, dir.clone())
            .unwrap();
        {
            let mgr2 = reg2.bots().unwrap();
            crate::session::lock(mgr2.runtime().sessions_for_test()).insert(
                live_chat_sid,
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Chat,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: std::process::id(),
                    label: "Live Secondary".to_owned(),
                    label_source: BotChatLabelSource::User,
                    first_prompt: None,
                    created_at_ms: unix_ms(),
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }
        let opened_live: Value = serde_json::from_str(
            &backend2.request(
                &json!({
                    "action": "bots.chat.open",
                    "bot_id": bot.id.as_str(),
                    "session_id": live_chat_sid.0,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(opened_live["ok"], true, "{opened_live}");
        assert_eq!(opened_live["data"]["session_id"], live_chat_sid.0);

        // Pause bot -> opening dormant secondary session returns structured `bot_paused` refusal.
        let mgr2 = reg2.bots().unwrap();
        mgr2.store()
            .update_bot(
                UpdateBotParams {
                    bot_id: bot.id.clone(),
                    name: None,
                    description: None,
                    emoji: krill_proto::bots::FieldPatch::Unchanged,
                    avatar: krill_proto::bots::FieldPatch::Unchanged,
                    agent_id: None,
                    model: krill_proto::bots::FieldPatch::Unchanged,
                    effort: krill_proto::bots::FieldPatch::Unchanged,
                    permission_mode: None,
                    workspace: krill_proto::bots::FieldPatch::Unchanged,
                    paused: Some(true),
                    first_run_completed: None,
                    notifications: None,
                    schedules: None,
                    look_around: None,
                    memory_tidy: None,
                    mcp_tools: None,
                    can_orchestrate_bots: None,
                },
                unix_ms(),
            )
            .unwrap();
        let paused_open: Value = serde_json::from_str(
            &backend2.request(
                &json!({
                    "action": "bots.chat.open",
                    "bot_id": bot.id.as_str(),
                    "session_id": chat_sid.0,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(paused_open["ok"], false, "{paused_open}");
        assert_eq!(
            paused_open["data"]["refusal"]["code"], "bot_paused",
            "BOT-5: paused bot must return structured bot_paused refusal: {paused_open}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bots_update_rpc_sets_and_clears_linked_project_workspace() {
        let dir =
            std::env::temp_dir().join(format!("krill-pwa-linked-proj-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&dir)));
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "linked-proj-test".into(),
                instance_id: 1,
            },
        );

        let created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "YuntalkDev",
                    "agent_id": "claude",
                    "workspace": "/tmp/yuntalk",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");
        assert_eq!(created["data"]["bot"]["workspace"], "/tmp/yuntalk");
        let bot_id = created["data"]["bot"]["id"].as_str().unwrap().to_owned();

        let updated: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.update",
                    "bot_id": bot_id,
                    "workspace": "/tmp/krill",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(updated["ok"], true, "{updated}");
        assert_eq!(updated["data"]["bot"]["workspace"], "/tmp/krill");

        let cleared: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.update",
                    "bot_id": bot_id,
                    "clear_workspace": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(cleared["ok"], true, "{cleared}");
        assert!(cleared["data"]["bot"]["workspace"].is_null(), "{cleared}");

        let invalid_ws: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.update",
                    "bot_id": bot_id,
                    "workspace": "/tmp/bad\nproj",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(invalid_ws["ok"], false, "{invalid_ws}");

        drop(reg);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mobile_bot_ux_rpcs_skip_remaining_offers_force_new_groups_and_rev() {
        use crate::bots::runtime::{BotChatLabelSource, BotSessionBinding};
        use krill_proto::bots::{
            BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView,
            BotGroupTurnInfo, BotId, BotItemDecision, BotItemStatus, BotRpcRequest, BotRpcResponse,
            BotSessionKind, CreateBotItemParams, CreateBotParams, MemorySnapshot,
            UpdateBotItemParams,
        };

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-bot-ux-rpc-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "bot-ux-test".into(),
                instance_id: 1,
            },
        );

        // Lazy-inactive check: read-only bots.offers.list returns [] without initializing BotsManager;
        // all new write actions fail with "no bots configured".
        let empty_offers: Value = serde_json::from_str(
            &backend.request(r#"{"action":"bots.offers.list","bot_id":"b1"}"#),
        )
        .unwrap();
        assert_eq!(empty_offers, json!({"ok": true, "data": {"offers": []}}));
        for inactive_write in [
            r#"{"action":"bots.offers.resolve","offer_id":"off-1"}"#,
            r#"{"action":"bots.items.mark_opened","bot_id":"b1"}"#,
            r#"{"action":"bots.delete","bot_id":"b1"}"#,
            r#"{"action":"bots.chat.rename","bot_id":"b1","session_id":7,"title":"Renamed"}"#,
            r#"{"action":"bots.chat.regenerate_title","bot_id":"b1","session_id":7}"#,
            r#"{"action":"bots.connectors.test","bot_id":"b1","source":"telegram"}"#,
            r#"{"action":"bots.connectors.reload"}"#,
        ] {
            let res: Value = serde_json::from_str(&backend.request(inactive_write)).unwrap();
            assert_eq!(res["ok"], false, "{inactive_write}");
            assert_eq!(
                res["error"], "no bots configured",
                "{inactive_write}: {res}"
            );
        }
        assert!(registry.bots_if_initialized().is_none());

        // Seed two bots.
        let mgr = registry.bots().unwrap();
        let make_bot = |name: &str, workspace: Option<String>| match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: name.to_owned(),
                agent_id: "claude".to_owned(),
                description: "test bot".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(bot) => *bot,
            other => panic!("expected Bot, got {other:?}"),
        };
        let bot1 = make_bot("Alpha", None);
        let ws_dir = dir.join("custom-ws");
        fs::create_dir_all(&ws_dir).unwrap();
        let bot2 = make_bot("Beta", Some(ws_dir.to_string_lossy().into_owned()));

        // 1. skip_remaining routing on multi-question item.
        let item_uid = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateItem(Box::new(CreateBotItemParams {
                bot_id: bot1.id.clone(),
                title: "Multi-question deploy".into(),
                description: Some("Need two answers".into()),
                done_means: None,
                status: Some(BotItemStatus::NeedsYou),
                links: Vec::new(),
                waiting_reason: None,
            })),
        ) {
            BotRpcResponse::Item(item) => item.uid,
            other => panic!("expected Item, got {other:?}"),
        };
        let updated = mgr.handle_rpc(
            &registry,
            BotRpcRequest::UpdateItem(Box::new(UpdateBotItemParams {
                item_id: item_uid.clone(),
                title: None,
                description: None,
                done_means: None,
                status: Some(BotItemStatus::NeedsYou),
                comment: Some("Please choose both".into()),
                decisions: vec![
                    BotItemDecision {
                        question: "Target env?".into(),
                        options: vec!["Staging".into(), "Prod".into()],
                        recommended: Some(0),
                        multi: false,
                    },
                    BotItemDecision {
                        question: "Run migrations?".into(),
                        options: vec!["Yes".into(), "No".into()],
                        recommended: Some(0),
                        multi: false,
                    },
                ],
                close_note: None,
                snoozed_until_ms: krill_proto::bots::FieldPatch::Unchanged,
                waiting_reason: None,
            })),
        );
        assert!(matches!(updated, BotRpcResponse::Item(_)), "{updated:?}");
        // Without skip_remaining: answering Q1 keeps item in needs_you.
        let ans_partial: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.answer",
                    "item_id": item_uid,
                    "answer_text": "Target env? → Staging",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ans_partial["ok"], true, "{ans_partial}");
        assert_eq!(ans_partial["data"]["item"]["status"], "needs_you");

        // With skip_remaining: true -> routes to AnswerBotItemWithOptions and transitions to working.
        let ans_skip: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.answer",
                    "item_id": item_uid,
                    "answer_text": "Target env? → Prod",
                    "skip_remaining": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ans_skip["ok"], true, "{ans_skip}");
        assert_eq!(ans_skip["data"]["item"]["status"], "working");

        // 2. Offers: list filtering, workspace bundle inclusion, resolve (dismiss + accept).
        let offer1 = mgr
            .store()
            .offer_bot(&bot1.id, None, "Gamma", "Track release notes", unix_ms())
            .unwrap();
        let offer2 = mgr
            .store()
            .offer_bot(&bot1.id, None, "Delta", "Watch CI", unix_ms() + 1)
            .unwrap();
        let offers_pending: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.offers.list", "bot_id": bot1.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(offers_pending["ok"], true, "{offers_pending}");
        assert_eq!(
            offers_pending["data"]["offers"].as_array().unwrap().len(),
            2
        );

        let ws_with_offers: Value =
            serde_json::from_str(&backend.request(
                &json!({"action": "bots.workspace", "bot_id": bot1.id.as_str()}).to_string(),
            ))
            .unwrap();
        assert_eq!(ws_with_offers["ok"], true, "{ws_with_offers}");
        assert_eq!(
            ws_with_offers["data"]["offers"].as_array().unwrap().len(),
            2
        );

        let resolve_dismiss: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.offers.resolve", "offer_id": offer1.offer_id}).to_string(),
        ))
        .unwrap();
        assert_eq!(
            resolve_dismiss,
            json!({"ok": true, "data": {"resolved": true}})
        );

        let resolve_created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.offers.resolve",
                    "offer_id": offer2.offer_id,
                    "created": bot2.id.as_str(),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            resolve_created,
            json!({"ok": true, "data": {"resolved": true}})
        );

        let offers_after_pending: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.offers.list", "bot_id": bot1.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(
            offers_after_pending["data"]["offers"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let offers_after_all: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.offers.list",
                    "bot_id": bot1.id.as_str(),
                    "include_resolved": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            offers_after_all["data"]["offers"].as_array().unwrap().len(),
            2
        );
        let ws_after_resolve: Value =
            serde_json::from_str(&backend.request(
                &json!({"action": "bots.workspace", "bot_id": bot1.id.as_str()}).to_string(),
            ))
            .unwrap();
        assert_eq!(
            ws_after_resolve["data"]["offers"].as_array().unwrap().len(),
            0
        );

        // 3. force_new cwd resolution skips dormant Home by passing explicit cwd.
        assert_eq!(
            resolve_chat_open_cwd(mgr.store(), &bot1.id, None, false).unwrap(),
            None
        );
        assert_eq!(
            resolve_chat_open_cwd(mgr.store(), &bot1.id, None, true).unwrap(),
            Some(mgr.store().bot_home(&bot1).to_string_lossy().into_owned())
        );
        assert_eq!(
            resolve_chat_open_cwd(mgr.store(), &bot2.id, None, true).unwrap(),
            Some(ws_dir.to_string_lossy().into_owned())
        );
        assert_eq!(
            resolve_chat_open_cwd(mgr.store(), &bot1.id, Some("/custom/dir".into()), true).unwrap(),
            Some("/custom/dir".into())
        );
        let missing_force_new: Value =
            serde_json::from_str(&backend.request(
                r#"{"action":"bots.chat.open","bot_id":"nonexistent-bot","force_new":true}"#,
            ))
            .unwrap();
        assert_eq!(missing_force_new["ok"], false, "{missing_force_new}");

        // 4. bots.items.mark_opened
        let mark_opened: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.items.mark_opened", "bot_id": bot1.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(mark_opened, json!({"ok": true, "data": {"ok": true}}));

        // 5. bots.chat.rename, bots.chat.regenerate_title, bots.delete
        let chat_sid = SessionId(9501);
        crate::session::lock(mgr.runtime().sessions_for_test()).insert(
            chat_sid,
            BotSessionBinding {
                bot_id: bot1.id.clone(),
                link_id: None,
                kind: BotSessionKind::Chat,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: std::process::id(),
                label: "Initial".to_owned(),
                label_source: BotChatLabelSource::Default,
                first_prompt: Some("Investigate mobile sync latency".to_owned()),
                created_at_ms: unix_ms(),
                owner_turn_pending: false,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
        let renamed: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.rename",
                    "bot_id": bot1.id.as_str(),
                    "session_id": chat_sid.0,
                    "title": "Sync Audit",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            renamed,
            json!({"ok": true, "data": {"ok": true, "title": "Sync Audit"}})
        );
        let regen: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.regenerate_title",
                    "bot_id": bot1.id.as_str(),
                    "session_id": chat_sid.0,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(regen["ok"], true, "{regen}");
        assert_eq!(regen["data"]["ok"], true);
        assert!(
            regen["data"]["title"]
                .as_str()
                .is_some_and(|t| !t.is_empty()),
            "{regen}"
        );

        // 6. bots.groups.read always returns ReadGroupRoom fields + active_run compat bool.
        let grp_created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.groups.create",
                    "name": "Ops Room",
                    "bot_ids": [bot1.id.as_str()],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp_created["ok"], true, "{grp_created}");
        let grp_id = grp_created["data"]["group"]["id"].as_str().unwrap();
        let grp_read: Value = serde_json::from_str(
            &backend
                .request(&json!({"action": "bots.groups.read", "group_id": grp_id}).to_string()),
        )
        .unwrap();
        assert_eq!(grp_read["ok"], true, "{grp_read}");
        let room = &grp_read["data"]["group"];
        assert!(room.get("group").is_some(), "{grp_read}");
        assert!(room.get("threads").is_some(), "{grp_read}");
        assert!(room.get("messages").is_some(), "{grp_read}");
        assert!(room.get("has_earlier").is_some(), "{grp_read}");
        assert!(room.get("active_turns").is_some(), "{grp_read}");
        assert!(room.get("reply_audience").is_some(), "{grp_read}");
        assert!(room.get("active_thread_id").is_some(), "{grp_read}");
        assert_eq!(room["active_run"], false, "{grp_read}");

        // Direct unit check of format_group_room_payload active_run derivation.
        let base_room = BotGroupRoomView {
            group: BotGroupChat {
                id: "g1".into(),
                name: "Room".into(),
                description: String::new(),
                bot_ids: vec![BotId::new("b1").unwrap()],
                created_at_ms: 1,
                updated_at_ms: 1,
            },
            reply_audience: BotGroupReplyAudience::Mentions,
            threads: Vec::new(),
            active_thread_id: Some("t1".into()),
            messages: Vec::new(),
            has_earlier: false,
            active_turns: Vec::new(),
        };
        assert_eq!(
            format_group_room_payload(base_room.clone()).unwrap()["group"]["active_run"],
            false
        );
        let mut with_turn = base_room.clone();
        with_turn.active_turns.push(BotGroupTurnInfo {
            group_id: "g1".into(),
            thread_id: "t1".into(),
            bot_id: BotId::new("b1").unwrap(),
            session_id: SessionId(1),
            message_id: "m1".into(),
            started_at_ms: 1,
        });
        assert_eq!(
            format_group_room_payload(with_turn).unwrap()["group"]["active_run"],
            true
        );
        let mut with_in_progress = base_room;
        with_in_progress.messages.push(BotGroupMessage {
            message_id: "m2".into(),
            group_id: "g1".into(),
            thread_id: "t1".into(),
            sender_id: "b1".into(),
            sender_name: "Alpha".into(),
            body: "working".into(),
            mentions: Vec::new(),
            created_at_ms: 1,
            in_progress: true,
        });
        assert_eq!(
            format_group_room_payload(with_in_progress).unwrap()["group"]["active_run"],
            true
        );

        // 7. bots.connectors.test & bots.connectors.reload
        let conn_test: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.connectors.test",
                    "bot_id": bot1.id.as_str(),
                    "source": "telegram",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(conn_test["ok"], true, "{conn_test}");
        assert_eq!(conn_test["data"]["source"], "telegram");
        assert!(conn_test["data"]["ok"].is_boolean());
        assert!(conn_test["data"]["detail"].is_string());

        let conn_reload: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.connectors.reload", "bot_id": bot1.id.as_str()}).to_string(),
        ))
        .unwrap();
        assert_eq!(conn_reload["ok"], true, "{conn_reload}");
        assert_eq!(conn_reload["data"]["ok"], true);
        assert!(conn_reload["data"]["statuses"].is_array());

        // 8. MOB-7: snapshot_paths includes groups/suggestions/offers and rev changes when they change.
        let paths = backend.snapshot_paths(&Value::Null);
        assert!(paths.iter().any(|p| p.ends_with("bots/groups.json")));
        assert!(paths.iter().any(|p| p.ends_with("bots/suggestions.json")));
        assert!(paths.iter().any(|p| p.ends_with("bots/offers.json")));

        let snap1: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        let rev1 = snap1["data"]["bots"]["rev"].as_str().unwrap().to_owned();
        assert_eq!(rev1.len(), 16);

        // Mutating offers.json must invalidate snapshot cache and change rev.
        let _offer3 = mgr
            .store()
            .offer_bot(&bot1.id, None, "Epsilon", "Monitor queues", unix_ms() + 2)
            .unwrap();
        let snap2: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        let rev2 = snap2["data"]["bots"]["rev"].as_str().unwrap().to_owned();
        assert_ne!(rev2, rev1, "offers.json mutation must change bots.rev");

        // Mutating groups.json must invalidate snapshot cache and change rev.
        let _grp2: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.groups.create",
                    "name": "Triage Room 2",
                    "bot_ids": [bot1.id.as_str()],
                })
                .to_string(),
            ),
        )
        .unwrap();
        let snap3: Value =
            serde_json::from_str(&backend.request(r#"{"action":"snapshot"}"#)).unwrap();
        let rev3 = snap3["data"]["bots"]["rev"].as_str().unwrap().to_owned();
        assert_ne!(rev3, rev2, "groups.json mutation must change bots.rev");

        // Delete bot2 and confirm it's removed.
        let deleted: Value = serde_json::from_str(
            &backend
                .request(&json!({"action": "bots.delete", "bot_id": bot2.id.as_str()}).to_string()),
        )
        .unwrap();
        assert_eq!(deleted, json!({"ok": true, "data": {"deleted": true}}));
        assert!(mgr.store().get_bot(&bot2.id).unwrap().is_none());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mobile_bot_ux_rpc_actions_deserialization_and_role_classification() {
        use krill_proto::bots::{BotId, BotRpcRequest, ExternalSource};

        // 1. Deserialize every new and updated action with defaults and explicit fields.
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.item.answer","item_id":"item-1","option_index":0}"#,
        )
        .unwrap()
        {
            Action::BotsItemAnswer { skip_remaining, .. } => assert!(!skip_remaining),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.item.answer","item_id":"item-1","option_index":0,"skip_remaining":true}"#,
        )
        .unwrap()
        {
            Action::BotsItemAnswer { skip_remaining, .. } => assert!(skip_remaining),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(r#"{"action":"bots.chat.open","bot_id":"b1"}"#)
            .unwrap()
        {
            Action::BotsChatOpen { force_new, .. } => assert!(!force_new),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.chat.open","bot_id":"b1","force_new":true}"#,
        )
        .unwrap()
        {
            Action::BotsChatOpen { force_new, .. } => assert!(force_new),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(r#"{"action":"bots.offers.list","bot_id":"b1"}"#)
            .unwrap()
        {
            Action::BotsOffersList {
                bot_id,
                include_resolved,
            } => {
                assert_eq!(bot_id, "b1");
                assert!(!include_resolved);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.offers.list","bot_id":"b1","include_resolved":true}"#,
        )
        .unwrap()
        {
            Action::BotsOffersList {
                include_resolved, ..
            } => assert!(include_resolved),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.offers.resolve","offer_id":"off-1"}"#,
        )
        .unwrap()
        {
            Action::BotsOffersResolve { offer_id, created } => {
                assert_eq!(offer_id, "off-1");
                assert!(created.is_none());
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.offers.resolve","offer_id":"off-1","created":"b2"}"#,
        )
        .unwrap()
        {
            Action::BotsOffersResolve { created, .. } => {
                assert_eq!(created.as_deref(), Some("b2"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(r#"{"action":"bots.items.mark_opened","bot_id":"b1"}"#)
            .unwrap()
        {
            Action::BotsItemsMarkOpened {
                bot_id,
                up_to_event_id,
            } => {
                assert_eq!(bot_id, "b1");
                assert!(up_to_event_id.is_none());
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.items.mark_opened","bot_id":"b1","up_to_event_id":"ev-42"}"#,
        )
        .unwrap()
        {
            Action::BotsItemsMarkOpened { up_to_event_id, .. } => {
                assert_eq!(up_to_event_id.as_deref(), Some("ev-42"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(r#"{"action":"bots.delete","bot_id":"b1"}"#).unwrap() {
            Action::BotsDelete {
                bot_id,
                delete_home,
            } => {
                assert_eq!(bot_id, "b1");
                assert!(!delete_home);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.delete","bot_id":"b1","delete_home":true}"#,
        )
        .unwrap()
        {
            Action::BotsDelete { delete_home, .. } => assert!(delete_home),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.chat.rename","bot_id":"b1","session_id":9,"title":"Release"}"#,
        )
        .unwrap()
        {
            Action::BotsChatRename {
                bot_id,
                session_id,
                title,
            } => {
                assert_eq!(bot_id, "b1");
                assert_eq!(session_id, 9);
                assert_eq!(title, "Release");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.chat.regenerate_title","bot_id":"b1","session_id":9}"#,
        )
        .unwrap()
        {
            Action::BotsChatRegenerateTitle { bot_id, session_id } => {
                assert_eq!(bot_id, "b1");
                assert_eq!(session_id, 9);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(
            r#"{"action":"bots.connectors.test","bot_id":"b1","source":"telegram"}"#,
        )
        .unwrap()
        {
            Action::BotsConnectorsTest { bot_id, source } => {
                assert_eq!(bot_id, "b1");
                assert_eq!(source, "telegram");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(r#"{"action":"bots.connectors.reload"}"#).unwrap() {
            Action::BotsConnectorsReload { bot_id } => assert!(bot_id.is_none()),
            other => panic!("unexpected variant: {other:?}"),
        }
        match serde_json::from_str::<Action>(r#"{"action":"bots.connectors.reload","bot_id":"b1"}"#)
            .unwrap()
        {
            Action::BotsConnectorsReload { bot_id } => assert_eq!(bot_id.as_deref(), Some("b1")),
            other => panic!("unexpected variant: {other:?}"),
        }
        // Unknown fields must still be rejected by deny_unknown_fields.
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"bots.offers.list","bot_id":"b1","extra":1}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"bots.delete","bot_id":"b1","extra":true}"#
            )
            .is_err()
        );

        // ExternalSource parsing accepts both serde snake_case and canonical as_str().
        assert_eq!(
            parse_external_source("telegram").unwrap(),
            ExternalSource::Telegram
        );
        assert_eq!(
            parse_external_source("github").unwrap(),
            ExternalSource::GitHub
        );
        assert_eq!(
            parse_external_source("git_hub").unwrap(),
            ExternalSource::GitHub
        );
        assert!(parse_external_source("unknown").is_err());

        // 2. Observer / read-only role classification of every mapped BotRpcRequest.
        let bid = BotId::new("b1").unwrap();
        assert!(
            BotRpcRequest::ListBotOffers {
                bot_id: bid.clone()
            }
            .is_read_only()
        );
        assert!(
            BotRpcRequest::ReadGroupRoom {
                group_id: "g1".into(),
                thread_id: None,
                before_message_id: None,
                limit: None,
            }
            .is_read_only()
        );
        for write_req in [
            BotRpcRequest::AnswerBotItemWithOptions {
                item_id: "i1".into(),
                answer_text: Some("yes".into()),
                option_index: None,
                decision_id: None,
                request_id: None,
                skip_remaining: true,
            },
            BotRpcRequest::ResolveBotOffer {
                offer_id: "off-1".into(),
                created: None,
            },
            BotRpcRequest::StartBotSession {
                bot_id: bid.clone(),
                cwd: Some("/tmp".into()),
                prompt: None,
            },
            BotRpcRequest::MarkBotItemsOpened {
                bot_id: bid.clone(),
                up_to_event_id: None,
            },
            BotRpcRequest::DeleteBot {
                bot_id: bid.clone(),
                delete_home: false,
            },
            BotRpcRequest::RenameBotChat {
                bot_id: bid.clone(),
                session_id: SessionId(1),
                title: "Title".into(),
            },
            BotRpcRequest::RegenerateBotChatTitle {
                bot_id: bid.clone(),
                session_id: SessionId(1),
            },
            BotRpcRequest::TestConnector {
                bot_id: bid.clone(),
                source: ExternalSource::Telegram,
            },
            BotRpcRequest::ReloadConnectors {
                bot_id: Some(bid.clone()),
            },
        ] {
            assert!(
                !write_req.is_read_only(),
                "write RPC must not be classified read-only for Observer: {write_req:?}"
            );
        }
    }

    #[test]
    fn a2z_pr_d_h01_h03_h05_h09_h10_mobile_rpc_regressions() {
        use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};

        // H-01: strip [Krill: your other chats active in the last 48 h, ...] and drop preamble-only items.
        // H-03: parse [Owner answered item #N: ...] into structured bot_decision_answer item.
        let snap = ChatPollSnapshot {
            agent: "agy".into(),
            session_id: String::new(),
            transcript_path: "/tmp/t.jsonl".into(),
            bound: true,
            reset: true,
            next_offset: 120,
            context_usage: None,
            items: vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "[Krill: your other chats active in the last 48 h, newest first. krill bot chats lists them.]\n<<<\nchat:2 \"Other\" 1m ago\n>>>\n\n---\n\n실제 질문".into(),
                    at: "2026-12-09T10:00:00Z".into(),
                    ..ChatItem::default()
                },
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "[Krill: your other chats active in the last 48 h, newest first.]\n<<<\nchat:2\n>>>".into(),
                    at: "2026-12-09T10:00:01Z".into(),
                    ..ChatItem::default()
                },
                ChatItem {
                    kind: ChatItemKind::User,
                    text: "[Owner answered item #7: 배포 승인]\nDecision: 카나리 10%".into(),
                    at: "2026-12-09T10:00:02Z".into(),
                    ..ChatItem::default()
                },
            ],
        };
        let page = chat_page_value_for(snap, 0, true).unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(
            items.len(),
            2,
            "preamble-only item must be dropped: {items:?}"
        );
        assert_eq!(items[0]["kind"], "user");
        assert_eq!(items[0]["text"], "실제 질문");
        assert_eq!(items[1]["kind"], "bot_decision_answer");
        assert_eq!(items[1]["item_num"], "7");
        assert_eq!(items[1]["title"], "배포 승인");
        assert_eq!(items[1]["text"], "카나리 10%");

        let purpose = "PR 리뷰 및 테스트 실패 요약";
        let kickoff = krill_proto::bots::soul_onboarding_kickoff("리뷰봇", purpose);
        let preamble_and_kickoff = format!(
            "You are 리뷰봇, a bot that runs in Krill.\n\nExplain a feature when it comes up.\n\n---\n\n{kickoff}"
        );
        let onboard_snap = ChatPollSnapshot {
            bound: true,
            agent: "claude".into(),
            session_id: "s-onboard".into(),
            transcript_path: "/tmp/onboard.jsonl".into(),
            reset: true,
            next_offset: 20,
            context_usage: None,
            items: vec![
                ChatItem {
                    kind: ChatItemKind::User,
                    text: kickoff,
                    at: "2026-12-09T10:01:00Z".into(),
                    ..ChatItem::default()
                },
                ChatItem {
                    kind: ChatItemKind::User,
                    text: preamble_and_kickoff,
                    at: "2026-12-09T10:01:01Z".into(),
                    ..ChatItem::default()
                },
            ],
        };
        let onboard_page = chat_page_value_for(onboard_snap, 0, true).unwrap();
        let onboard_items = onboard_page["items"].as_array().unwrap();
        assert_eq!(onboard_items.len(), 2);
        assert_eq!(onboard_items[0]["text"], purpose);
        assert_eq!(onboard_items[1]["text"], purpose);

        // H-05: 310 KiB doc (>256 KiB, <1 MiB) marks truncated & readonly_too_large and caps content <= 256 KiB.
        let big = "a".repeat(310_000);
        let doc = bound_bot_doc_payload("b1", big.clone()).unwrap();
        assert_eq!(doc["truncated"], true);
        assert_eq!(doc["readonly_too_large"], true);
        assert_eq!(doc["max_bytes"], BOT_TEXT_DOC_MAX_BYTES);
        assert!(doc["content"].as_str().unwrap().len() <= BOT_TEXT_DOC_MAX_BYTES);

        // Live backend tests for H-05 save rejection, H-09 group update/delete, H-10 memory forget/history/undo.
        let dir =
            std::env::temp_dir().join(format!("krill-a2z-pr-d-mobile-rpc-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let reg = Arc::new(Registry::new(None, Some(&dir)));
        reg.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "pr-d-test".into(),
                instance_id: 1,
            },
        );
        let create_a: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"감사봇","agent_id":"agy"}).to_string(),
        ))
        .unwrap();
        assert_eq!(create_a["ok"], true, "create bot A failed: {create_a}");
        let bot_a = create_a["data"]["bot"]["id"].as_str().unwrap().to_owned();
        let create_b: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"보조봇","agent_id":"claude"}).to_string(),
        ))
        .unwrap();
        assert_eq!(create_b["ok"], true, "create bot B failed: {create_b}");
        let bot_b = create_b["data"]["bot"]["id"].as_str().unwrap().to_owned();

        // H-05: >256 KiB bots.soul.set / bots.memory.update returns clean RPC error (not invalid frame).
        let soul_err: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.soul.set","bot_id":&bot_a,"content":&big}).to_string(),
        ))
        .unwrap();
        assert_eq!(soul_err["ok"], false);
        assert!(
            soul_err["error"].as_str().unwrap().contains("256 KiB"),
            "unexpected soul overflow error: {soul_err}"
        );
        let mem_err: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.memory.update","bot_id":&bot_a,"content":&big}).to_string(),
        ))
        .unwrap();
        assert_eq!(mem_err["ok"], false);
        assert!(
            mem_err["error"].as_str().unwrap().contains("256 KiB"),
            "unexpected memory overflow error: {mem_err}"
        );

        // H-09: bots.groups.update & bots.groups.delete
        let grp_create: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.groups.create","name":"팀A","bot_ids":[&bot_a]}).to_string(),
        ))
        .unwrap();
        assert_eq!(grp_create["ok"], true, "{grp_create}");
        let gid = grp_create["data"]["group"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let grp_upd: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.groups.update","group_id":&gid,"name":"팀B","description":"수정됨","bot_ids":[&bot_a,&bot_b]}).to_string(),
        ))
        .unwrap();
        assert_eq!(grp_upd["ok"], true, "{grp_upd}");
        assert_eq!(grp_upd["data"]["group"]["name"], "팀B");
        assert_eq!(
            grp_upd["data"]["group"]["bot_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let grp_del: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.groups.delete","group_id":&gid}).to_string()),
        )
        .unwrap();
        assert_eq!(grp_del["ok"], true, "{grp_del}");
        assert_eq!(grp_del["data"]["deleted"], true);

        // H-10(a): bots.memory.update -> history -> forget -> undo
        let m_upd: Value = serde_json::from_str(&backend.request(
            &json!({
                "action":"bots.memory.update",
                "bot_id":&bot_a,
                "content":"# Memory\n\n- 2026-12-09 배포 환경은 프로덕션\n- 2026-12-09 언어는 한국어\n",
                "allow_deletions": true
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(m_upd["ok"], true, "{m_upd}");
        let m_hist: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.memory.history","bot_id":&bot_a,"limit":10}).to_string(),
        ))
        .unwrap();
        assert_eq!(m_hist["ok"], true, "{m_hist}");
        let entries = m_hist["data"]["entries"].as_array().unwrap();
        assert!(
            !entries.is_empty(),
            "memory history must record update: {m_hist}"
        );
        let m_forget: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.memory.forget","bot_id":&bot_a,"fact":"언어는 한국어"})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(m_forget["ok"], true, "{m_forget}");
        assert!(
            !m_forget["data"]["content"]
                .as_str()
                .unwrap()
                .contains("언어는 한국어")
        );
        let hist2: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.memory.history","bot_id":&bot_a,"limit":10}).to_string(),
        ))
        .unwrap();
        let forget_entry_id = hist2["data"]["entries"][0]["entry_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let m_undo: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.memory.undo","bot_id":&bot_a,"entry_id":&forget_entry_id})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(m_undo["ok"], true, "{m_undo}");
        assert!(
            m_undo["data"]["content"]
                .as_str()
                .unwrap()
                .contains("언어는 한국어"),
            "undo must restore forgotten fact: {m_undo}"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn m02_m07_m08_m15_m17_mobile_group_hub_and_workspace_regressions() {
        let dir = std::env::temp_dir().join(format!("krill-pwa-m-audit-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&dir)));
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "m-audit".into(),
                instance_id: 92,
            },
        );

        let b1: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"QA/Dev","agent_id":"claude"}).to_string(),
        ))
        .unwrap();
        assert_eq!(b1["ok"], true, "{b1}");
        let bot_a = b1["data"]["bot"]["id"].as_str().unwrap().to_owned();
        let slug_a = b1["data"]["bot"]["slug"].as_str().unwrap().to_owned();

        let b2: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"Release Bot","agent_id":"codex"}).to_string(),
        ))
        .unwrap();
        assert_eq!(b2["ok"], true, "{b2}");
        let bot_b = b2["data"]["bot"]["id"].as_str().unwrap().to_owned();

        let grp: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.groups.create","name":"Ops Room","bot_ids":[&bot_a, &bot_b]})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(grp["ok"], true, "{grp}");
        let gid = grp["data"]["group"]["id"].as_str().unwrap().to_owned();

        // M-02: bots.hub includes groups_rev and invalidates ETag when a group message lands.
        let hub1: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","limit":50}).to_string()),
        )
        .unwrap();
        assert_eq!(hub1["ok"], true, "{hub1}");
        let etag1 = hub1["data"]["etag"].as_str().unwrap().to_owned();
        let grev1 = hub1["data"]["groups_rev"].as_str().unwrap().to_owned();
        assert!(!grev1.is_empty());

        // M-07: bots.groups.set_audience persists single-bot audience.
        let set_aud: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action":"bots.groups.set_audience",
                    "group_id":&gid,
                    "reply_audience":{"bot":{"bot_id":&bot_a}}
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(set_aud["ok"], true, "{set_aud}");
        assert_eq!(set_aud["data"]["reply_audience"]["bot"]["bot_id"], bot_a);

        // M-15: bots.groups.send accepts 25,000-byte body (>20KB old cap, <=32KB) and rejects >32KB.
        let big_ok_text = "x".repeat(25_000);
        let send_big: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action":"bots.groups.send",
                    "group_id":&gid,
                    "text":big_ok_text,
                    "reply_mode":"mentions"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(send_big["ok"], true, "{send_big}");

        let too_big_text = "y".repeat(33_000);
        let send_too_big: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action":"bots.groups.send",
                    "group_id":&gid,
                    "text":too_big_text,
                    "reply_mode":"mentions"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(send_too_big["ok"], false, "{send_too_big}");

        // M-02: after group mutation, bots.hub with old ETag must NOT return unchanged: true.
        let hub2: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","limit":50,"since":&etag1}).to_string()),
        )
        .unwrap();
        assert_eq!(hub2["ok"], true, "{hub2}");
        assert_ne!(
            hub2["data"]["unchanged"], true,
            "M-02: bots.hub must invalidate ETag after group message: {hub2}"
        );
        assert_ne!(hub2["data"]["groups_rev"].as_str(), Some(grev1.as_str()));

        // M-08: bots.groups.read includes member metadata (id/name/slug/paused).
        let read: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.groups.read","group_id":&gid}).to_string()),
        )
        .unwrap();
        assert_eq!(read["ok"], true, "{read}");
        let members = read["data"]["group"]["members"].as_array().unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(members[0]["id"], bot_a);
        assert_eq!(members[0]["name"], "QA/Dev");
        assert_eq!(members[0]["slug"], slug_a);

        // M-15: bots.groups.new_thread returns full BotGroupRoomView shape with active_thread_id,
        // reply_audience, active_run, and members.
        let new_th: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.groups.new_thread","group_id":&gid,"title":"Release"})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(new_th["ok"], true, "{new_th}");
        assert!(new_th["data"]["group"]["active_thread_id"].is_string());
        assert!(new_th["data"]["group"]["active_run"].is_boolean());
        assert!(new_th["data"]["group"]["active_turns"].is_array());
        assert!(new_th["data"]["group"]["members"].is_array());

        // M-15: bots.groups.clear returns cleared:true + active_run + members.
        let cleared: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.groups.clear","group_id":&gid}).to_string()),
        )
        .unwrap();
        assert_eq!(cleared["ok"], true, "{cleared}");
        assert_eq!(cleared["data"]["cleared"], true);
        assert!(cleared["data"]["group"]["active_run"].is_boolean());
        assert!(cleared["data"]["group"]["members"].is_array());

        // M-15: bound_group_view_payload marks has_earlier = true when trimming leading messages.
        let huge = "m".repeat(ipc::MAX_FRAME / 2);
        let trimmed = bound_group_view_payload(json!({
            "group": {
                "has_earlier": false,
                "messages": [
                    {"message_id": "m1", "body": huge},
                    {"message_id": "m2", "body": huge},
                    {"message_id": "m3", "body": "latest"}
                ]
            }
        }))
        .unwrap();
        assert_eq!(trimmed["truncated"], true);
        assert_eq!(trimmed["group"]["has_earlier"], true);

        // M-17: bots.workspace with include_rail:true returns all_requests and all_statuses.
        let ws: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.workspace","bot_id":&bot_a,"include_rail":true}).to_string(),
        ))
        .unwrap();
        assert_eq!(ws["ok"], true, "{ws}");
        assert!(ws["data"]["all_requests"].is_array(), "{ws}");
        assert!(ws["data"]["all_statuses"].is_array(), "{ws}");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn m13_sanitize_mobile_rpc_error_redacts_paths_and_preserves_actionable_bot_errors() {
        // Local paths are redacted in-place instead of discarding the actionable reason.
        let ws_err = io::Error::other("Workspace folder '/Users/owen/missing-repo' does not exist");
        let sanitized = sanitize_mobile_rpc_error(&ws_err);
        assert!(!sanitized.contains("/Users/owen"), "{sanitized}");
        assert!(sanitized.contains("[path]"), "{sanitized}");
        assert!(sanitized.contains("does not exist"), "{sanitized}");

        let win_err = io::Error::other(r"Cannot open C:\Users\owen\bot\soul.md: invalid");
        let win_sanitized = sanitize_mobile_rpc_error(&win_err);
        assert!(!win_sanitized.contains(r"C:\Users"), "{win_sanitized}");
        assert!(win_sanitized.contains("[path]"), "{win_sanitized}");

        // Connector/API HTTP status errors (non-Usage-API) stay actionable.
        let conn_err = io::Error::other("Slack API rejected token (HTTP 401)");
        assert_eq!(
            sanitize_mobile_rpc_error(&conn_err),
            "Slack API rejected token (HTTP 401)"
        );

        // Bare OS-style not found gets a clear desktop message.
        assert_eq!(
            sanitize_mobile_rpc_error(&io::Error::other("no such file or directory")),
            "File or folder not found on desktop."
        );

        // Internal leaks remain blocked by RPC_GENERIC_ERROR.
        assert_eq!(
            sanitize_mobile_rpc_error(&io::Error::other(
                "Usage API rejected the sign-in (HTTP 401)"
            )),
            RPC_GENERIC_ERROR
        );
        assert_eq!(
            sanitize_mobile_rpc_error(&io::Error::other(
                "failed connecting /Users/owen/.krill/daemon.sock"
            )),
            RPC_GENERIC_ERROR
        );
    }

    #[test]
    fn bots_hub_and_workspace_rail_include_working_items_without_snoozed_or_closed() {
        use krill_proto::bots::{BotRpcRequest, BotRpcResponse, CreateBotParams};

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-working-items-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "working-items-test".into(),
                instance_id: 1,
            },
        );
        let mgr = registry.bots().unwrap();
        let make_bot = |name: &str| match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: name.to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };
        let b1 = make_bot("Alpha");
        let b2 = make_bot("Worker");

        for (bid, title, status) in [
            (b1.id.as_str(), "Needs owner", "needs_you"),
            (b2.id.as_str(), "Active background job", "working"),
            (b2.id.as_str(), "Completed job", "done"),
        ] {
            let res: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "bots.item.create",
                        "bot_id": bid,
                        "title": title,
                        "status": status,
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(res["ok"], true, "{res}");
        }
        let snoozed_created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": b2.id.as_str(),
                    "title": "Snoozed background job",
                    "status": "working",
                })
                .to_string(),
            ),
        )
        .unwrap();
        let snoozed_uid = snoozed_created["data"]["item"]["uid"]
            .as_str()
            .unwrap()
            .to_owned();
        let snoozed_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.update",
                    "item_id": snoozed_uid,
                    "snoozed_until_ms": { "set": unix_ms().saturating_add(3_600_000) },
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(snoozed_res["ok"], true, "{snoozed_res}");

        let hub: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.hub","limit":50}"#)).unwrap();
        assert_eq!(hub["ok"], true, "{hub}");
        let hub_titles: Vec<&str> = hub["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|it| it["title"].as_str())
            .collect();
        assert_eq!(hub_titles.len(), 2, "{hub}");
        assert!(hub_titles.contains(&"Needs owner"), "{hub}");
        assert!(hub_titles.contains(&"Active background job"), "{hub}");

        let ws: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.workspace",
                    "bot_id": b1.id.as_str(),
                    "include_rail": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws["ok"], true, "{ws}");
        let rail_titles: Vec<&str> = ws["data"]["all_items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|it| it["title"].as_str())
            .collect();
        assert_eq!(rail_titles.len(), 2, "{ws}");
        assert!(rail_titles.contains(&"Needs owner"), "{ws}");
        assert!(rail_titles.contains(&"Active background job"), "{ws}");

        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn bots_chat_open_isolates_non_resumable_or_unbound_prompts_and_rejoins_home_when_empty() {
        use crate::bots::runtime::{BotChatLabelSource, BotSessionBinding};
        use krill_proto::bots::{BotSessionKind, CreateBotParams, MemorySnapshot};

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-chat-open-isolation-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let reg = Arc::new(Registry::new(None, Some(&dir)));
        reg.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&reg),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "chat-open-isolation-test".into(),
                instance_id: 1,
            },
        );
        let mgr = reg.bots().unwrap();
        let bot = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "IsoBot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        mgr.ensure_runtime_rehydrated(&reg);

        let home_sid = SessionId(9501);
        let dead_chat_sid = SessionId(9502);
        let _home_peer = reg
            .insert_mock_live_session_for_test(home_sid, dir.clone())
            .unwrap();
        {
            let mut map = crate::session::lock(mgr.runtime().sessions_for_test());
            map.insert(
                home_sid,
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Home,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: std::process::id(),
                    label: "Home".to_owned(),
                    label_source: BotChatLabelSource::Default,
                    first_prompt: None,
                    created_at_ms: unix_ms(),
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
            map.insert(
                dead_chat_sid,
                BotSessionBinding {
                    bot_id: bot.id.clone(),
                    link_id: None,
                    kind: BotSessionKind::Chat,
                    memory_snapshot: MemorySnapshot::capture(""),
                    chat_offset: 0,
                    explicit_reply_posted: false,
                    launch_token: None,
                    pid: 0,
                    label: "Exited Secondary".to_owned(),
                    label_source: BotChatLabelSource::User,
                    first_prompt: None,
                    created_at_ms: unix_ms(),
                    owner_turn_pending: false,
                    last_prompt: None,
                    status_message_id: None,
                    rate_limit_pause: None,
                },
            );
        }

        // Empty-prompt open on non-resumable secondary or unbound session rejoins live Home (clearing cwd).
        for target_sid in [dead_chat_sid.0, 99_999] {
            let rejoined: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "bots.chat.open",
                        "bot_id": bot.id.as_str(),
                        "session_id": target_sid,
                        "cwd": dir.to_string_lossy(),
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(rejoined["ok"], true, "{rejoined}");
            assert_eq!(rejoined["data"]["session_id"], home_sid.0, "{rejoined}");
        }

        // Non-empty prompt on non-resumable secondary or unbound session forces a fresh isolated session
        // (`reuse_home = false`, hitting `host_unsupported` no-holder spawn refusal instead of injecting into live Home).
        for target_sid in [dead_chat_sid.0, 99_999] {
            let isolated: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "bots.chat.open",
                        "bot_id": bot.id.as_str(),
                        "session_id": target_sid,
                        "prompt": "must not enter live home",
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(isolated["ok"], false, "{isolated}");
            assert_eq!(
                isolated["data"]["refusal"]["code"], "host_unsupported",
                "secondary/unbound prompt must spawn a fresh session rather than reusing live Home: {isolated}"
            );
            let home_last_prompt = crate::session::lock(mgr.runtime().sessions_for_test())
                .get(&home_sid)
                .and_then(|b| b.last_prompt.clone());
            assert_eq!(home_last_prompt, None);
        }

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wave2b_folders_schedules_events_secrets_tools_topics_and_tidy() {
        let dir = std::env::temp_dir().join(format!(
            "krill-mobile-wave2b-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "wave2b-test".into(),
                instance_id: 1,
            },
        );

        // Snapshot advertises new Wave 2B capabilities.
        let snap: Value =
            serde_json::from_str(&backend.request(&json!({"action":"snapshot"}).to_string()))
                .unwrap();
        assert_eq!(snap["ok"], true, "{snap}");
        let caps = &snap["data"]["capabilities"];
        assert_eq!(caps["bots_session_restart"], true);
        assert_eq!(caps["bot_folders"], true);
        assert_eq!(caps["bot_settings_full"], true);
        assert_eq!(caps["bot_events"], true);
        assert_eq!(caps["bot_oneshot_schedules"], true);
        assert!(matches!(
            serde_json::from_str::<Action>(r#"{"action":"bots.chat.restart","bot_id":"b1","session_id":9}"#).unwrap(),
            Action::BotsChatRestart { bot_id, session_id } if bot_id == "b1" && session_id == Some(9)
        ));

        // Create a bot to exercise all RPCs against.
        let created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "Wave2B Bot",
                    "description": "Test bot",
                    "agent_id": "claude",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");
        let bot_id = created["data"]["bot"]["id"].as_str().unwrap().to_owned();

        // deny_unknown_fields rejects unknown parameters on new actions.
        let bad: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.folders.create", "name": "Ops", "bogus": 1}).to_string(),
        ))
        .unwrap();
        assert_eq!(bad["ok"], false, "{bad}");

        // Folders CRUD + reorder + hub inclusion.
        let f_create: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.folders.create",
                    "name": "Ops",
                    "color": "#5e6ad2",
                    "bot_ids": [bot_id],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(f_create["ok"], true, "{f_create}");
        let folder_id = f_create["data"]["folder"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let f_create2: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.folders.create", "name": "Dev"}).to_string()),
        )
        .unwrap();
        assert_eq!(f_create2["ok"], true, "{f_create2}");
        let folder2_id = f_create2["data"]["folder"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let f_upd: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.folders.update",
                    "folder_id": folder_id,
                    "name": "Operations",
                    "collapsed": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(f_upd["ok"], true, "{f_upd}");
        assert_eq!(f_upd["data"]["folder"]["name"], "Operations");
        assert_eq!(f_upd["data"]["folder"]["collapsed"], true);

        let f_reord: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.folders.reorder",
                    "folder_ids": [folder2_id, folder_id],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(f_reord["ok"], true, "{f_reord}");
        assert_eq!(f_reord["data"]["folders"][0]["id"], folder2_id);

        let hub: Value =
            serde_json::from_str(&backend.request(&json!({"action": "bots.hub"}).to_string()))
                .unwrap();
        assert_eq!(hub["ok"], true, "{hub}");
        assert_eq!(hub["data"]["folders"].as_array().unwrap().len(), 2);

        let f_list: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.folders.list"}).to_string()),
        )
        .unwrap();
        assert_eq!(f_list["ok"], true, "{f_list}");
        assert_eq!(f_list["data"]["folders"].as_array().unwrap().len(), 2);

        let f_del: Value = serde_json::from_str(&backend.request(
            &json!({"action": "bots.folders.delete", "folder_id": folder2_id}).to_string(),
        ))
        .unwrap();
        assert_eq!(f_del["ok"], true, "{f_del}");
        assert_eq!(f_del["data"]["folders"].as_array().unwrap().len(), 1);

        // One-shot & recurring schedules CRUD.
        let future_ms = unix_ms() + 3_600_000;
        let s_add: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.schedules.add",
                    "bot_id": bot_id,
                    "name": "One Shot Reminder",
                    "prompt": "Ping me once",
                    "once": true,
                    "run_at_ms": future_ms,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(s_add["ok"], true, "{s_add}");
        let sched_id = s_add["data"]["schedule_id"].as_str().unwrap().to_owned();
        assert_eq!(s_add["data"]["bot"]["schedules"][0]["once"], true);
        assert_eq!(s_add["data"]["bot"]["schedules"][0]["run_at_ms"], future_ms);

        let s_upd: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.schedules.update",
                    "bot_id": bot_id,
                    "schedule_id": sched_id,
                    "name": "Updated Reminder",
                    "enabled": false,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(s_upd["ok"], true, "{s_upd}");
        assert_eq!(
            s_upd["data"]["bot"]["schedules"][0]["name"],
            "Updated Reminder"
        );
        assert_eq!(s_upd["data"]["bot"]["schedules"][0]["enabled"], false);

        let s_del: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.schedules.delete",
                    "bot_id": bot_id,
                    "schedule_id": sched_id,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(s_del["ok"], true, "{s_del}");
        assert_eq!(
            s_del["data"]["bot"]["schedules"].as_array().unwrap().len(),
            0
        );

        // Event rules list/set + workspace inclusion.
        let ev_set: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.events.set",
                    "bot_id": bot_id,
                    "events": [{
                        "id": "gh-pr",
                        "source": "github",
                        "event": "pull_request.opened",
                        "prompt": "Review PR",
                        "enabled": true,
                    }],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ev_set["ok"], true, "{ev_set}");
        assert_eq!(ev_set["data"]["events"][0]["id"], "gh-pr");

        let ev_list: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.events.list", "bot_id": bot_id}).to_string()),
        )
        .unwrap();
        assert_eq!(ev_list["ok"], true, "{ev_list}");
        assert_eq!(ev_list["data"]["events"].as_array().unwrap().len(), 1);

        let ws: Value = serde_json::from_str(
            &backend.request(
                &json!({"action": "bots.workspace", "bot_id": bot_id, "include_rail": true})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws["ok"], true, "{ws}");
        assert_eq!(ws["data"]["events"].as_array().unwrap().len(), 1);
        assert_eq!(ws["data"]["folders"].as_array().unwrap().len(), 1);

        // Secrets scoping + never echo secret value.
        let bad_secret: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.secrets.set",
                    "bot_id": bot_id,
                    "secret_ref": "other-bot:token",
                    "value": "example-test-placeholder",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(bad_secret["ok"], false, "{bad_secret}");

        let ok_ref = format!("{bot_id}:telegram_token");
        let probe_value = "example-test-placeholder";
        let set_raw = backend.request(
            &json!({
                "action": "bots.secrets.set",
                "bot_id": bot_id,
                "secret_ref": ok_ref,
                "value": probe_value,
            })
            .to_string(),
        );
        assert!(
            !set_raw.contains(probe_value),
            "secret value must never be echoed: {set_raw}"
        );
        let set_resp: Value = serde_json::from_str(&set_raw).unwrap();
        // Either succeeds (keychain/vault available) or fails cleanly without echoing.
        if set_resp["ok"] == true {
            let del_resp: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "bots.secrets.delete",
                        "bot_id": bot_id,
                        "secret_ref": ok_ref,
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(del_resp["ok"], true, "{del_resp}");
        }

        // MCP tools list & set.
        let tools_set: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.tools.set",
                    "bot_id": bot_id,
                    "mcp_tools": [{
                        "id": "docs",
                        "name": "Docs Server",
                        "endpoint_url": "https://example.com/mcp",
                        "enabled": true,
                    }],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(tools_set["ok"], true, "{tools_set}");
        let tools_list: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.tools.list", "bot_id": bot_id}).to_string()),
        )
        .unwrap();
        assert_eq!(tools_list["ok"], true, "{tools_list}");
        assert_eq!(tools_list["data"]["mcp_tools"][0]["id"], "docs");
        assert!(tools_list["data"]["composio_connections"].is_array());

        // Topic memory CRUD.
        let t_set: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.memory.topics.set",
                    "bot_id": bot_id,
                    "topic": "deploy-notes",
                    "content": "- Always verify staging first\n",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(t_set["ok"], true, "{t_set}");

        let t_list: Value =
            serde_json::from_str(&backend.request(
                &json!({"action": "bots.memory.topics.list", "bot_id": bot_id}).to_string(),
            ))
            .unwrap();
        assert_eq!(t_list["ok"], true, "{t_list}");
        assert_eq!(t_list["data"]["topics"][0]["topic"], "deploy-notes");

        let t_get: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.memory.topics.get",
                    "bot_id": bot_id,
                    "topic": "deploy-notes",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(t_get["ok"], true, "{t_get}");
        assert!(
            t_get["data"]["content"]
                .as_str()
                .unwrap()
                .contains("Always verify staging first")
        );

        // Memory tidy status / run / undo.
        let mem_upd: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.memory.update",
                    "bot_id": bot_id,
                    "content": "- dup fact\n- dup fact\n- unique fact\n",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(mem_upd["ok"], true, "{mem_upd}");

        let tidy_status: Value =
            serde_json::from_str(&backend.request(
                &json!({"action": "bots.memory.tidy.status", "bot_id": bot_id}).to_string(),
            ))
            .unwrap();
        assert_eq!(tidy_status["ok"], true, "{tidy_status}");
        assert!(tidy_status["data"]["status"].is_object());

        let tidy_run: Value = serde_json::from_str(
            &backend.request(&json!({"action": "bots.memory.tidy", "bot_id": bot_id}).to_string()),
        )
        .unwrap();
        assert_eq!(tidy_run["ok"], true, "{tidy_run}");

        let tidy_status2: Value =
            serde_json::from_str(&backend.request(
                &json!({"action": "bots.memory.tidy.status", "bot_id": bot_id}).to_string(),
            ))
            .unwrap();
        assert_eq!(tidy_status2["ok"], true, "{tidy_status2}");
        if tidy_status2["data"]["status"]["undoable"] == true {
            let undo_res: Value = serde_json::from_str(&backend.request(
                &json!({"action": "bots.memory.tidy.undo", "bot_id": bot_id}).to_string(),
            ))
            .unwrap();
            assert_eq!(undo_res["ok"], true, "{undo_res}");
        }

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(unix)]
    fn mobile_legacy_parallel_actions_and_new_chat_open_contract() {
        use krill_proto::bots::{BotRpcRequest, BotRpcResponse, BotSessionKind, CreateBotParams};

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-orca-parity-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        let mgr = registry.bots().unwrap();
        let bot = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "SideChatBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Tests legacy parallel and new_chat contract".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("unexpected create bot reply: {other:?}"),
        };

        let sid = SessionId(778);
        let _home_peer = registry
            .insert_mock_live_session_for_test(sid, dir.clone())
            .unwrap();
        registry.set_agent_state_for_test(sid, krill_proto::control::AgentState::Done);
        mgr.runtime().register_live_session_for_test(
            sid,
            bot.id.clone(),
            BotSessionKind::Home,
            None,
        );

        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "orca-parity-test".into(),
                instance_id: 1,
            },
        );

        let listed: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.parallel_turns",
                    "bot_id": bot.id.as_str(),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(listed["ok"], true, "{listed}");
        assert_eq!(listed["data"]["turns"], json!([]));

        for payload in [
            json!({
                "action": "bots.chat.parallel_cancel",
                "bot_id": bot.id.as_str(),
                "turn_id": "pt-1",
            }),
            json!({
                "action": "bots.chat.parallel_followup",
                "bot_id": bot.id.as_str(),
                "turn_id": "pt-1",
                "prompt": "follow up",
            }),
            json!({
                "action": "bots.worker_config.update",
                "bot_id": bot.id.as_str(),
                "parallel_turns_enabled": false,
            }),
        ] {
            let res: Value = serde_json::from_str(&backend.request(&payload.to_string())).unwrap();
            assert_eq!(res["ok"], false, "{res}");
        }

        // Passing `new_chat: true` bypasses `BOTS_REUSE_HOME_CAPABILITY` instead of returning Home.
        // In v0.5.20, opening a new bot chat without a prompt creates a fresh `AtRest` side chat
        // (`pid == 0`, distinct `session_id`) with zero child processes spawned.
        let side: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.open",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid.0,
                    "new_chat": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(
            side["ok"], true,
            "v0.5.20 new_chat without prompt opens a fresh AtRest side chat: {side}"
        );
        assert_ne!(
            side["data"]["session_id"].as_u64(),
            Some(sid.0),
            "new_chat must create an isolated side chat rather than reusing Home: {side}"
        );
        assert_eq!(
            side["data"]["pid"].as_u64(),
            Some(0),
            "AtRest side chat must not spawn a child process: {side}"
        );

        mgr.shutdown();
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn v0520_mobile_structured_actions_and_composer_sync_roundtrip() {
        use crate::bots::structured::{
            LiveOptionApply, StructuredDriver, StructuredEvent, StructuredPendingPrompt,
            StructuredSendOutcome,
        };
        use krill_proto::bots::CreateBotParams;

        struct MobileMockDriver {
            idle: AtomicBool,
            models: Mutex<Vec<String>>,
            efforts: Mutex<Vec<String>>,
            responses: Mutex<Vec<(String, bool)>>,
            interrupted: AtomicBool,
        }

        impl StructuredDriver for MobileMockDriver {
            fn provider(&self) -> &'static str {
                "claude"
            }
            fn pid(&self) -> u32 {
                5544
            }
            fn native_session_id(&self) -> Option<String> {
                Some("mobile-claude-uuid".to_owned())
            }
            fn is_idle(&self) -> bool {
                self.idle.load(Ordering::Relaxed)
            }
            fn send_prompt(
                &self,
                submission_id: &str,
                _prompt: &str,
                _steer: bool,
            ) -> io::Result<StructuredSendOutcome> {
                self.idle.store(false, Ordering::Relaxed);
                Ok(StructuredSendOutcome::Accepted {
                    turn_id: Some(format!("mt-{submission_id}")),
                    steered: false,
                })
            }
            fn set_model(&self, model: &str) -> io::Result<LiveOptionApply> {
                self.models.lock().unwrap().push(model.to_owned());
                Ok(LiveOptionApply::Applied {
                    model: Some(model.to_owned()),
                    effort: None,
                })
            }
            fn set_effort(&self, effort: &str) -> io::Result<LiveOptionApply> {
                self.efforts.lock().unwrap().push(effort.to_owned());
                Ok(LiveOptionApply::Applied {
                    model: None,
                    effort: Some(effort.to_owned()),
                })
            }
            fn set_permission_mode(&self, _mode: krill_proto::agent::Permission) -> io::Result<()> {
                Ok(())
            }
            fn respond_prompt(
                &self,
                request_id: &str,
                approved: bool,
                _answer: Option<&str>,
                _options: &[String],
            ) -> io::Result<()> {
                self.responses
                    .lock()
                    .unwrap()
                    .push((request_id.to_owned(), approved));
                Ok(())
            }
            fn interrupt(&self) -> io::Result<()> {
                self.interrupted.store(true, Ordering::Relaxed);
                Ok(())
            }
            fn shutdown(&self, _timeout: Duration) {}
        }

        let dir = std::env::temp_dir().join(format!(
            "krill-mobile-v0520-roundtrip-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "v0520-test".into(),
                instance_id: 1,
            },
        );
        let mgr = registry.bots().unwrap();
        let bot = mgr
            .store()
            .create_bot(
                CreateBotParams {
                    name: "Mobile Structured Bot".into(),
                    description: "v0.5.20".into(),
                    emoji: None,
                    avatar: None,
                    agent_id: "claude".into(),
                    model: Some("claude-sonnet-4-6".into()),
                    effort: Some("medium".into()),
                    permission_mode: Some(krill_proto::agent::Permission::Manual),
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                unix_ms(),
            )
            .unwrap();

        // 1. Capabilities expose bots_structured + model_set.
        let mut catalog_used = None;
        let snap = backend.snapshot(&mut catalog_used).unwrap();
        assert_eq!(snap["capabilities"]["bots_structured"], true);
        assert_eq!(snap["capabilities"]["model_set"], true);

        // 2. bots.chat.open opens AtRest (pid == 0).
        let opened: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.open",
                    "bot_id": bot.id.as_str(),
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(opened["ok"], true, "{opened}");
        assert_eq!(opened["data"]["pid"], 0);
        let sid = opened["data"]["session_id"].as_u64().unwrap();

        // 3. bots.chat.state reports AtRest structured snapshot.
        let state_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.state",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(state_res["ok"], true, "{state_res}");
        assert_eq!(state_res["data"]["engine_mode"], "structured");
        assert_eq!(state_res["data"]["lifecycle"], "at_rest");
        assert_eq!(state_res["data"]["active_agent_id"], "claude");

        // 4. Attach mock live driver -> test composer_models, composer_status, set_model, set_effort + BotStore sync.
        let drv = Arc::new(MobileMockDriver {
            idle: AtomicBool::new(true),
            models: Mutex::new(Vec::new()),
            efforts: Mutex::new(Vec::new()),
            responses: Mutex::new(Vec::new()),
            interrupted: AtomicBool::new(false),
        });
        mgr.structured().attach_driver(
            SessionId(sid),
            "claude",
            None,
            Arc::clone(&drv) as Arc<dyn StructuredDriver>,
        );
        let sink = mgr
            .structured()
            .session_event_sink(SessionId(sid), "claude".to_owned(), None);
        sink(StructuredEvent::SessionInitialized {
            session_id: SessionId(sid),
            provider: "claude".to_owned(),
            native_id: "mobile-claude-uuid".to_owned(),
            account_home: None,
            models: Vec::new(),
            capabilities: Vec::new(),
        });

        let models_res: Value = serde_json::from_str(
            &backend.request(&json!({"action": "composer_models", "session": sid}).to_string()),
        )
        .unwrap();
        assert_eq!(models_res["ok"], true, "{models_res}");
        assert_eq!(models_res["data"]["supported"], true);
        assert_eq!(models_res["data"]["engine_mode"], "structured");

        let set_model_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_model",
                    "session": sid,
                    "model": "claude-opus-4-6",
                    "effort": "high",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(set_model_res["ok"], true, "{set_model_res}");
        assert_eq!(set_model_res["data"]["applied"], true);
        assert_eq!(set_model_res["data"]["staged"], false);
        assert_eq!(drv.models.lock().unwrap().as_slice(), &["claude-opus-4-6"]);
        assert_eq!(drv.efforts.lock().unwrap().as_slice(), &["high"]);
        assert_eq!(
            mgr.store()
                .get_bot(&bot.id)
                .unwrap()
                .unwrap()
                .model
                .as_deref(),
            Some("claude-opus-4-6")
        );

        let set_effort_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_effort",
                    "session": sid,
                    "effort": "low",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(set_effort_res["ok"], true, "{set_effort_res}");
        assert_eq!(set_effort_res["data"]["applied"], true);
        assert_eq!(
            mgr.store()
                .get_bot(&bot.id)
                .unwrap()
                .unwrap()
                .effort
                .as_deref(),
            Some("low")
        );

        let status_res: Value = serde_json::from_str(
            &backend.request(&json!({"action": "chat_composer", "session": sid}).to_string()),
        )
        .unwrap();
        assert_eq!(status_res["ok"], true, "{status_res}");
        assert_eq!(status_res["data"]["supported"], true);
        assert_eq!(status_res["data"]["effort_supported"], true);
        assert_eq!(status_res["data"]["model"], "claude-opus-4-6");
        assert_eq!(status_res["data"]["effort"], "low");
        assert_eq!(status_res["data"]["engine_mode"], "structured");

        // 5. While busy: set_model stages, takeover_terminal(force: false) refuses cleanly,
        //    respond_prompt & interrupt succeed!
        drv.idle.store(false, Ordering::Relaxed);
        sink(StructuredEvent::PermissionRequested {
            session_id: SessionId(sid),
            req: StructuredPendingPrompt {
                request_id: "m-req-1".to_owned(),
                kind: "permission".to_owned(),
                title: "Confirm".to_owned(),
                text: "Proceed?".to_owned(),
                tool_name: "Bash".to_owned(),
                options: Vec::new(),
                multi_select: false,
            },
        });
        let staged_model: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_model",
                    "session": sid,
                    "model": "claude-haiku-4-5",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(staged_model["ok"], true, "{staged_model}");
        assert_eq!(staged_model["data"]["staged"], true);

        let takeover_busy: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.takeover_terminal",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid,
                    "force": false,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(takeover_busy["ok"], false, "{takeover_busy}");
        let busy_err = takeover_busy["error"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase();
        assert!(
            busy_err.contains("busy") || busy_err.contains("active") || busy_err.contains("force"),
            "expected busy refusal message: {takeover_busy}"
        );

        let respond_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.respond_prompt",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid,
                    "request_id": "m-req-1",
                    "approved": true,
                    "answer_text": "yes",
                    "selected_options": ["allow"],
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(respond_res["ok"], true, "{respond_res}");
        assert_eq!(drv.responses.lock().unwrap().len(), 1);

        let interrupt_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.interrupt",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(interrupt_res["ok"], true, "{interrupt_res}");
        assert_eq!(interrupt_res["data"]["interrupted"], true);
        assert!(drv.interrupted.load(Ordering::Relaxed));

        // 6. Idle switch_agent + clear + chat_poll roundtrip.
        drv.idle.store(true, Ordering::Relaxed);
        let switch_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.switch_agent",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid,
                    "target_agent_id": "codex",
                    "model": "gpt-5.4",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(switch_res["ok"], true, "{switch_res}");
        assert_eq!(switch_res["data"]["active_agent_id"], "codex");
        assert_eq!(switch_res["data"]["staged"], false);

        let clear_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.clear",
                    "bot_id": bot.id.as_str(),
                    "session_id": sid,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(clear_res["ok"], true, "{clear_res}");
        assert_eq!(clear_res["data"]["cleared"], true);
        assert_eq!(clear_res["data"]["lifecycle"], "at_rest");

        let poll_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "chat_poll",
                    "session": sid,
                    "latest": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(poll_res["ok"], true, "{poll_res}");
        assert_eq!(poll_res["data"]["engine_mode"], "structured");
        assert_eq!(poll_res["data"]["lifecycle"], "at_rest");
        assert!(
            poll_res["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["tool_name"] == "krill:divider:context_clear"),
            "chat_poll latest must return context_clear divider: {poll_res}"
        );

        mgr.shutdown();
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn web_push_capability_and_all_five_rpc_roundtrips_plus_device_revocation() {
        use super::super::push::test_support::{
            decrypt_aes128gcm_for_test, generate_test_subscriber_keys, spawn_mock_push_server,
        };
        use super::super::push::{
            PushCategory, PushNotification, WebPushService, with_current_device,
        };

        let dir = std::env::temp_dir().join(format!(
            "krill-pwa-push-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let push_svc = Arc::new(WebPushService::new_for_test(Some(&dir), true));
        registry.init_web_push_for_test(Arc::clone(&push_svc));
        let hello = ServerHello {
            proto_min: 1,
            proto_max: 1,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 1,
        };
        registry.start_mobile(hello.clone()).unwrap();
        let backend = Backend::new(Arc::downgrade(&registry), Some(&dir), hello);

        // 1. Snapshot advertises `capabilities.web_push: true`.
        let mut catalog_used = None;
        let snap = backend.snapshot(&mut catalog_used).unwrap();
        assert_eq!(snap["capabilities"]["web_push"], true);

        // 2. Mutating push.* actions fail closed when no authenticated mobile device_id is bound.
        let (ua_priv, ua_pub, auth_secret, sub_keys) = generate_test_subscriber_keys();
        let (base_url, captured, server) = spawn_mock_push_server(vec![201]);
        let endpoint = format!("{base_url}/push/rpc-dev");
        let unauth_sub: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "push.subscribe",
                    "endpoint": endpoint,
                    "keys": { "p256dh": sub_keys.p256dh, "auth": sub_keys.auth }
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(unauth_sub["ok"], false, "{unauth_sub}");

        // 3. Authenticated device_id executes all 5 push.* RPCs cleanly.
        with_current_device("dev-mobile-1", || {
            let cfg0: Value = serde_json::from_str(
                &backend.request(&json!({"action": "push.config"}).to_string()),
            )
            .unwrap();
            assert_eq!(cfg0["ok"], true, "{cfg0}");
            assert_eq!(cfg0["data"]["ok"], true);
            assert_eq!(cfg0["data"]["supported"], true);
            assert_eq!(cfg0["data"]["subscribed"], false);
            assert_eq!(cfg0["data"]["endpoint_host"], Value::Null);
            assert_eq!(cfg0["data"]["subscription_count"], 0);
            assert_eq!(cfg0["data"]["prefs"]["bot_reply"], true);
            assert_eq!(cfg0["data"]["prefs"]["bot_needs"], true);
            assert_eq!(cfg0["data"]["prefs"]["bot_permission"], true);
            assert_eq!(cfg0["data"]["prefs"]["bot_access"], true);
            assert_eq!(cfg0["data"]["prefs"]["session_waiting"], true);
            assert_eq!(cfg0["data"]["prefs"]["session_done"], true);
            assert!(
                cfg0["data"]["vapid_public_key"]
                    .as_str()
                    .is_some_and(|k| k.len() == 87)
            );

            let sub_res: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "push.subscribe",
                        "endpoint": endpoint,
                        "keys": { "p256dh": sub_keys.p256dh, "auth": sub_keys.auth }
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(sub_res["ok"], true, "{sub_res}");
            assert_eq!(sub_res["data"]["ok"], true);
            assert_eq!(sub_res["data"]["subscribed"], true);
            assert!(
                sub_res["data"]["endpoint_host"]
                    .as_str()
                    .is_some_and(|h| h.starts_with("127.0.0.1:"))
            );

            let prefs_res: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "push.update_prefs",
                        "prefs": {
                            "bot_reply": false,
                            "bot_needs": true,
                            "bot_permission": true,
                            "bot_access": true,
                            "session_waiting": true,
                            "session_done": false
                        }
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(prefs_res["ok"], true, "{prefs_res}");
            assert_eq!(prefs_res["data"]["ok"], true);
            assert_eq!(prefs_res["data"]["prefs"]["bot_reply"], false);
            assert_eq!(prefs_res["data"]["prefs"]["session_done"], false);

            let test_res: Value =
                serde_json::from_str(&backend.request(&json!({"action": "push.test"}).to_string()))
                    .unwrap();
            assert_eq!(test_res["ok"], true, "{test_res}");
            assert_eq!(test_res["data"]["ok"], true);
            assert_eq!(test_res["data"]["delivered"], 1);
            assert_eq!(test_res["data"]["failed"], 0);
            assert_eq!(test_res["data"]["status_code"], 201);

            let unsub_res: Value =
                serde_json::from_str(&backend.request(
                    &json!({"action": "push.unsubscribe", "endpoint": endpoint}).to_string(),
                ))
                .unwrap();
            assert_eq!(unsub_res["ok"], true, "{unsub_res}");
            assert_eq!(unsub_res["data"]["ok"], true);
            assert_eq!(unsub_res["data"]["subscribed"], false);

            let cfg1: Value = serde_json::from_str(
                &backend.request(&json!({"action": "push.config"}).to_string()),
            )
            .unwrap();
            assert_eq!(cfg1["data"]["subscribed"], false);
            assert_eq!(cfg1["data"]["subscription_count"], 0);

            // Re-subscribe so we can verify Gateway::RevokeDevice prunes it automatically!
            let (_p2, _pu2, _a2, keys2) = generate_test_subscriber_keys();
            let sub2: Value = serde_json::from_str(
                &backend.request(
                    &json!({
                        "action": "push.subscribe",
                        "endpoint": "https://web.push.apple.com/revoke-me",
                        "keys": { "p256dh": keys2.p256dh, "auth": keys2.auth }
                    })
                    .to_string(),
                ),
            )
            .unwrap();
            assert_eq!(sub2["ok"], true, "{sub2}");
        });

        server.join().unwrap();
        let reqs = captured.lock().unwrap().clone();
        assert_eq!(reqs.len(), 1);
        let plain = decrypt_aes128gcm_for_test(&reqs[0].body, ua_priv, &ua_pub, &auth_secret);
        let parsed: PushNotification = serde_json::from_slice(&plain).unwrap();
        assert_eq!(parsed.category, PushCategory::Test);
        assert_eq!(parsed.title, "Krill");

        // 4. Gateway device revocation removes the paired device's Web Push subscription.
        let gw = Arc::clone(registry.mobile_gateway().unwrap());
        let _ = gw.request(krill_proto::mobile::MobileRequest::RevokeDevice {
            device_id: Some("dev-mobile-1".to_owned()),
            all: false,
        });
        assert!(
            !push_svc.config(Some("dev-mobile-1")).unwrap().subscribed,
            "Gateway::RevokeDevice must prune revoked device's Web Push subscription"
        );

        push_svc.shutdown();
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn v0522_mobile_structured_feed_clear_composer_and_at_rest_regressions() {
        use crate::bots::structured::{
            LiveOptionApply, StructuredDriver, StructuredEvent, StructuredPendingPrompt,
            StructuredSendOutcome,
        };
        use krill_proto::agent::Permission;
        use krill_proto::bots::{
            BOTS_REUSE_HOME_CAPABILITY, BOTS_STRUCTURED_CAPABILITY, BotEngineMode, BotRpcRequest,
            BotRpcResponse, BotSessionLifecycle, CreateBotParams, StagedBotSwitch,
        };
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FeedMockDriver {
            idle: AtomicBool,
        }
        impl StructuredDriver for FeedMockDriver {
            fn provider(&self) -> &'static str {
                "claude"
            }
            fn pid(&self) -> u32 {
                7777
            }
            fn is_idle(&self) -> bool {
                self.idle.load(Ordering::Relaxed)
            }
            fn send_prompt(&self, _: &str, _: &str, _: bool) -> io::Result<StructuredSendOutcome> {
                Ok(StructuredSendOutcome::Accepted {
                    turn_id: None,
                    steered: false,
                })
            }
            fn set_model(&self, m: &str) -> io::Result<LiveOptionApply> {
                Ok(LiveOptionApply::Applied {
                    model: Some(m.to_owned()),
                    effort: None,
                })
            }
            fn set_effort(&self, e: &str) -> io::Result<LiveOptionApply> {
                Ok(LiveOptionApply::Applied {
                    model: None,
                    effort: Some(e.to_owned()),
                })
            }
            fn set_permission_mode(&self, _: Permission) -> io::Result<()> {
                Ok(())
            }
            fn respond_prompt(
                &self,
                _: &str,
                _: bool,
                _: Option<&str>,
                _: &[String],
            ) -> io::Result<()> {
                Ok(())
            }
            fn interrupt(&self) -> io::Result<()> {
                Ok(())
            }
            fn shutdown(&self, _: std::time::Duration) {}
        }

        let dir = std::env::temp_dir().join(format!(
            "krill-pwa-v0522-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let hello = ServerHello {
            proto_min: 1,
            proto_max: 1,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 1,
        };
        registry.start_mobile(hello.clone()).unwrap();
        let backend = Backend::new(Arc::downgrade(&registry), Some(&dir), hello);
        let mgr = registry.bots().unwrap();

        // 1. Create Claude structured bot + session.
        let BotRpcResponse::Bot(claude_bot) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Claude Feed".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Structured".to_owned(),
                emoji: None,
                avatar: None,
                model: Some("claude-sonnet-4-6".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some(Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected Bot");
        };
        let BotRpcResponse::SessionStarted { session_id, .. } = mgr.handle_rpc(
            &registry,
            BotRpcRequest::WithCapabilities {
                capabilities: vec![
                    BOTS_STRUCTURED_CAPABILITY.into(),
                    BOTS_REUSE_HOME_CAPABILITY.into(),
                ],
                request: Box::new(BotRpcRequest::StartBotSession {
                    bot_id: claude_bot.id.clone(),
                    cwd: None,
                    prompt: None,
                }),
            },
        ) else {
            panic!("expected SessionStarted");
        };
        let sid = session_id.0;

        // 2. `#104-#2`: Structured `/clear` MUST NOT inject `cleared_at_ms` into `chat_poll` or
        //    `poll_chat_for_feed` so full history above `krill:divider:context_clear` is preserved!
        let clear_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.clear",
                    "bot_id": claude_bot.id.as_str(),
                    "session_id": sid,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(clear_res["ok"], true, "{clear_res}");
        let poll_after_clear: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "chat_poll",
                    "session": sid,
                    "latest": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(poll_after_clear["ok"], true);
        assert!(
            poll_after_clear["data"].get("cleared_at_ms").is_none(),
            "journal-backed structured session must NOT emit cleared_at_ms: {poll_after_clear}"
        );
        let offset_after_clear = poll_after_clear["data"]["next_offset"].as_u64().unwrap();

        // 3. `#103-#6`: `poll_chat_for_feed_with_state` emits deltas on `StreamDelta`,
        //    `PermissionRequested`, and `TurnFinished` even with 0 new SQLite items!
        let drv = Arc::new(FeedMockDriver {
            idle: AtomicBool::new(false),
        });
        mgr.structured()
            .attach_driver(session_id, "claude", None, Arc::clone(&drv) as _);
        let sink = mgr
            .structured()
            .session_event_sink(session_id, "claude".to_owned(), None);
        sink(StructuredEvent::StreamDelta {
            session_id,
            turn_id: "t1".to_owned(),
            is_reasoning: false,
            text_delta: "Streaming token...".to_owned(),
        });
        let fp1 = backend
            .poll_chat_for_feed_with_state(sid, offset_after_clear, None)
            .unwrap();
        let d1 = fp1
            .delta
            .expect("must emit delta when streaming_text changes even with 0 new items");
        assert_eq!(d1["streaming_text"], "Streaming token...");
        assert_eq!(d1["working"], true);
        assert_eq!(d1["lifecycle"], "live");
        assert_eq!(d1["engine_mode"], "structured");
        assert!(d1.get("cleared_at_ms").is_none());

        // Same fingerprint with no new items returns `delta: None`.
        let fp_same = backend
            .poll_chat_for_feed_with_state(sid, fp1.next_offset, fp1.live_state_fp)
            .unwrap();
        assert!(fp_same.delta.is_none());

        // Emitting a pending prompt changes fingerprint -> emits delta carrying `pending_prompt`!
        sink(StructuredEvent::PermissionRequested {
            session_id,
            req: StructuredPendingPrompt {
                request_id: "req-feed-1".to_owned(),
                kind: "permission".to_owned(),
                title: "Run Bash".to_owned(),
                text: "echo hi".to_owned(),
                tool_name: "Bash".to_owned(),
                options: Vec::new(),
                multi_select: false,
            },
        });
        let fp2 = backend
            .poll_chat_for_feed_with_state(sid, fp1.next_offset, fp1.live_state_fp)
            .unwrap();
        let d2 = fp2.delta.expect("pending_prompt change must emit delta");
        assert_eq!(d2["pending_prompt"]["request_id"], "req-feed-1");

        // 4. `#103-#19`: Mid-turn `set_model` resets cross-provider `staged_switch.agent_id` to
        //    active provider (`"claude"`), and idle `set_model` without effort clears stale effort!
        mgr.journal()
            .set_staged_switch(
                session_id,
                Some(&StagedBotSwitch {
                    agent_id: "codex".to_owned(),
                    model: Some("gpt-5.4".to_owned()),
                    effort: Some("low".to_owned()),
                    permission_mode: None,
                    model_label: None,
                }),
                unix_ms(),
            )
            .unwrap();
        let mid_turn_model: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_model",
                    "session": sid,
                    "model": "claude-opus-4-6",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(mid_turn_model["ok"], true, "{mid_turn_model}");
        assert_eq!(mid_turn_model["data"]["staged"], true);
        assert_eq!(
            mid_turn_model["data"]["staged_switch"]["agent_id"], "claude",
            "mid-turn set_model must reset staged_switch.agent_id to active provider"
        );
        assert!(
            mid_turn_model["data"]["staged_switch"]["effort"].is_null(),
            "mid-turn model change without explicit effort must clear stale cross-provider effort"
        );

        // Idle model switch without effort clears effort on the active session as well as BotStore.
        drv.idle.store(true, Ordering::Relaxed);
        mgr.journal()
            .update_session_options(
                session_id,
                krill_proto::bots::FieldPatch::Set("claude-sonnet-4-6".to_owned()),
                krill_proto::bots::FieldPatch::Set("high".to_owned()),
                None,
                krill_proto::bots::FieldPatch::Unchanged,
                unix_ms(),
            )
            .unwrap();
        let idle_switch: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_model",
                    "session": sid,
                    "model": "claude-haiku-4-5",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(idle_switch["ok"], true, "{idle_switch}");
        assert!(idle_switch["data"]["effort"].is_null());
        assert_eq!(
            mgr.journal()
                .get_session(session_id)
                .unwrap()
                .unwrap()
                .effort,
            None,
            "idle model change without explicit effort must clear stale effort on active session"
        );

        // 5. `#103-#13`: `composer_status::read` skips scanning binary SQLite `bot-chats.db`!
        let fake_snap = krill_proto::agent_history::ChatPollSnapshot {
            bound: true,
            agent: "claude".to_owned(),
            session_id: format!("bot-chat-journal:{sid}"),
            transcript_path: dir
                .join("bots")
                .join("bot-chats.db")
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        };
        let ctx = backend.composer_context(sid).unwrap();
        let raw_status = super::composer_status::read(&fake_snap, &ctx).unwrap();
        assert!(
            raw_status["model"].is_null(),
            "composer_status::read must skip binary SQLite journal files: {raw_status}"
        );

        // 6. `#106-#6`: `AtRest` PTY-fallback (`agy`) bot session succeeds on `set_model` &
        //    `set_effort` via journal + BotStore instead of failing on `pid == 0`!
        let BotRpcResponse::Bot(agy_bot) = mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "Speedwagon".to_owned(),
                agent_id: "agy".to_owned(),
                description: "PTY fallback".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: Some(Permission::Yolo),
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) else {
            panic!("expected agy Bot");
        };
        let agy_sid = mgr
            .create_at_rest_bot_session(
                &registry,
                &agy_bot,
                None,
                krill_proto::bots::BotSessionKind::Home,
                None,
                None,
                unix_ms(),
            )
            .unwrap();
        let agy_rec = mgr.journal().get_session(agy_sid).unwrap().unwrap();
        assert_eq!(agy_rec.engine_mode, BotEngineMode::Structured);
        assert_eq!(agy_rec.lifecycle, BotSessionLifecycle::AtRest);

        let agy_model_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_model",
                    "session": agy_sid.0,
                    "model": "gemini-4-carbon",
                    "effort": "high",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(agy_model_res["ok"], true, "{agy_model_res}");
        assert_eq!(agy_model_res["data"]["applied"], true);
        let agy_effort_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "set_effort",
                    "session": agy_sid.0,
                    "effort": "medium",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(agy_effort_res["ok"], true, "{agy_effort_res}");
        assert_eq!(agy_effort_res["data"]["applied"], true);
        let agy_rec_after = mgr.journal().get_session(agy_sid).unwrap().unwrap();
        assert_eq!(agy_rec_after.model.as_deref(), Some("gemini-4-carbon"));
        assert_eq!(agy_rec_after.effort.as_deref(), Some("medium"));
        let agy_bot_after = mgr.store().get_bot(&agy_bot.id).unwrap().unwrap();
        assert_eq!(agy_bot_after.model.as_deref(), Some("gemini-4-carbon"));
        assert_eq!(agy_bot_after.effort.as_deref(), Some("medium"));

        // 7. `#103-#5` via mobile RPC `bots.chat.open` on AtRest session keeps exact SessionId.
        let open_res: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.open",
                    "bot_id": agy_bot.id.as_str(),
                    "session_id": agy_sid.0,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(open_res["ok"], true, "{open_res}");
        assert_eq!(open_res["data"]["session_id"], agy_sid.0);

        mgr.shutdown();
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bots_hub_and_workspace_etag_cache_hits_and_invalidates_on_mutations() {
        use krill_proto::bots::{
            BotItemActor, BotItemStatus, BotRpcRequest, BotRpcResponse, CreateBotItemParams,
            CreateBotParams,
        };

        let dir = std::env::temp_dir().join(format!(
            "mk-pwa-etag-cache-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "etag-cache-test".into(),
                instance_id: 1,
            },
        );
        let mgr = registry.bots().unwrap();
        let bot = match mgr.handle_rpc(
            &registry,
            BotRpcRequest::CreateBot(Box::new(CreateBotParams {
                name: "CacheBot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            })),
        ) {
            BotRpcResponse::Bot(b) => *b,
            other => panic!("expected Bot, got {other:?}"),
        };

        // 1. Cold bots.hub populates cache; repeat with since=etag returns unchanged from cache.
        let hub1: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.hub","limit":50}"#)).unwrap();
        assert_eq!(hub1["ok"], true, "{hub1}");
        let etag1 = hub1["data"]["etag"].as_str().unwrap().to_owned();
        assert_eq!(etag1.len(), 16);
        assert_eq!(crate::session::lock(&backend.bots_hub_cache).len(), 1);

        let hub_hit: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","limit":50,"since":&etag1}).to_string()),
        )
        .unwrap();
        assert_eq!(hub_hit["ok"], true, "{hub_hit}");
        assert_eq!(hub_hit["data"]["unchanged"], true);
        assert_eq!(hub_hit["data"]["etag"], etag1);

        // Full fetch without since hits cached ok_json and preserves identical ETag & data.
        let hub1_again: Value =
            serde_json::from_str(&backend.request(r#"{"action":"bots.hub","limit":50}"#)).unwrap();
        assert_eq!(hub1_again["data"]["etag"], etag1);
        assert_eq!(hub1_again["data"]["bots"], hub1["data"]["bots"]);

        // 2. Cold bots.workspace populates cache; repeat with since=ws_etag returns unchanged.
        let ws1: Value = serde_json::from_str(
            &backend.request(
                &json!({"action":"bots.workspace","bot_id":bot.id.as_str(),"include_rail":true})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws1["ok"], true, "{ws1}");
        let ws_etag1 = ws1["data"]["etag"].as_str().unwrap().to_owned();
        assert_eq!(crate::session::lock(&backend.bots_workspace_cache).len(), 1);

        let ws_hit: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action":"bots.workspace",
                    "bot_id":bot.id.as_str(),
                    "include_rail":true,
                    "since":&ws_etag1
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(ws_hit["data"]["unchanged"], true);
        assert_eq!(ws_hit["data"]["etag"], ws_etag1);

        // 3. Direct DB mutation (bypassing Backend::bot_rpc!) still invalidates both caches via rev!
        mgr.items()
            .create_item(
                &CreateBotItemParams {
                    bot_id: bot.id.clone(),
                    title: "Direct DB item".to_owned(),
                    description: None,
                    done_means: None,
                    status: Some(BotItemStatus::NeedsYou),
                    links: Vec::new(),
                    waiting_reason: None,
                },
                &BotItemActor::Owner {
                    device: Some("owen".to_owned()),
                },
                unix_ms(),
            )
            .unwrap();

        let hub2: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","limit":50,"since":&etag1}).to_string()),
        )
        .unwrap();
        assert_eq!(hub2["ok"], true, "{hub2}");
        assert_ne!(hub2["data"]["unchanged"], Value::Bool(true), "{hub2}");
        let etag2 = hub2["data"]["etag"].as_str().unwrap().to_owned();
        assert_ne!(etag2, etag1);
        assert_eq!(hub2["data"]["items"].as_array().unwrap().len(), 1);

        let ws2: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action":"bots.workspace",
                    "bot_id":bot.id.as_str(),
                    "include_rail":true,
                    "since":&ws_etag1
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_ne!(ws2["data"]["unchanged"], Value::Bool(true), "{ws2}");
        let ws_etag2 = ws2["data"]["etag"].as_str().unwrap().to_owned();
        assert_ne!(ws_etag2, ws_etag1);
        assert_eq!(ws2["data"]["items"].as_array().unwrap().len(), 1);

        // 4. Bot RPC mutation (bots.update) invalidates both hub & workspace caches.
        let upd: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action":"bots.update",
                    "bot_id":bot.id.as_str(),
                    "name":"RenamedBot"
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(upd["ok"], true, "{upd}");
        let hub3: Value = serde_json::from_str(
            &backend.request(&json!({"action":"bots.hub","limit":50,"since":&etag2}).to_string()),
        )
        .unwrap();
        assert_ne!(hub3["data"]["unchanged"], Value::Bool(true), "{hub3}");
        assert_eq!(hub3["data"]["bots"][0]["name"], "RenamedBot");

        mgr.shutdown();
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn snapshot_capabilities_voice_available_and_voice_status_reflect_pipito_readiness() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicBool;

        let dir = std::env::temp_dir().join(format!(
            "krill-pwa-voice-cap-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let bridge_path = dir.join("bridge.json");

        let registry = Arc::new(Registry::new(None, Some(dir.as_path())));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(dir.as_path()),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: 0,
                build: "test".to_owned(),
                instance_id: 1,
            },
        );
        let voice_svc = Arc::new(crate::voice::VoiceService::with_bridge_override(
            Some(&dir),
            Some(bridge_path.clone()),
        ));
        backend.set_voice_service_for_test(voice_svc);

        // 1. Missing bridge.json -> capabilities.voice_available == false, voice.status available == false.
        let snap0 = backend.snapshot_since(None).unwrap();
        assert_eq!(snap0["capabilities"]["voice_available"], false);
        let etag0 = snap0["etag"].as_str().unwrap().to_owned();

        let st0: Value =
            serde_json::from_str(&backend.request(r#"{"action":"voice.status"}"#)).unwrap();
        assert_eq!(st0["ok"], true);
        assert_eq!(st0["data"]["available"], false);
        assert_eq!(st0["data"]["status"], "not_installed");

        // 2. Start a lightweight local mock Pipito HTTP bridge switching from Loading -> Ready.
        let engine_ready = Arc::new(AtomicBool::new(false));
        let engine_ready_bg = Arc::clone(&engine_ready);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        let mut req = Vec::new();
                        let mut buf = [0u8; 512];
                        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if let Some(slice) = buf.get(..n) {
                                        req.extend_from_slice(slice);
                                    }
                                    if req.len() >= 4096 {
                                        break;
                                    }
                                }
                            }
                        }
                        let ready = engine_ready_bg.load(Ordering::Acquire);
                        let body = format!(
                            r#"{{"ok":true,"version":1,"app_version":"1.5.0","engine_ready":{ready},"engine_error":null,"refine_available":true}}"#
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        stream.write_all(resp.as_bytes()).ok();
                        stream.flush().ok();
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        fs::write(
            &bridge_path,
            json!({
                "version": 1,
                "pid": std::process::id(),
                "port": port,
                "token": "mock-pwa-voice-token",
                "started_at_ms": 1_763_900_000_000_u64,
            })
            .to_string(),
        )
        .unwrap();

        // Loading state -> available == false, snapshot voice_available == false.
        let st_loading: Value =
            serde_json::from_str(&backend.request(r#"{"action":"voice.status"}"#)).unwrap();
        assert_eq!(st_loading["ok"], true);
        assert_eq!(st_loading["data"]["status"], "loading");
        assert_eq!(st_loading["data"]["available"], false);
        let snap_loading = backend.snapshot_since(Some(&etag0)).unwrap();
        assert_eq!(snap_loading["unchanged"], true);

        // Ready state -> voice.status returns available == true and warms cache -> snapshot invalidates etag even within GIT_TTL!
        engine_ready.store(true, Ordering::Release);
        let st_ready: Value =
            serde_json::from_str(&backend.request(r#"{"action":"voice.status"}"#)).unwrap();
        assert_eq!(st_ready["ok"], true);
        assert_eq!(st_ready["data"]["status"], "ready");
        assert_eq!(st_ready["data"]["available"], true);

        let snap_ready = backend.snapshot_since(Some(&etag0)).unwrap();
        assert_ne!(
            snap_ready["unchanged"],
            Value::Bool(true),
            "voice_available transition false->true must invalidate cached snapshot"
        );
        assert_eq!(snap_ready["capabilities"]["voice_available"], true);
        let etag_ready = snap_ready["etag"].as_str().unwrap().to_owned();
        assert_ne!(etag_ready, etag0);

        // Deleting bridge.json (Pipito quit) -> snapshot immediately flips voice_available back to false & changes etag!
        fs::remove_file(&bridge_path).unwrap();
        let snap_gone = backend.snapshot_since(Some(&etag_ready)).unwrap();
        assert_ne!(
            snap_gone["unchanged"],
            Value::Bool(true),
            "voice_available transition true->false must invalidate cached snapshot"
        );
        assert_eq!(snap_gone["capabilities"]["voice_available"], false);
        let etag_gone = snap_gone["etag"].as_str().unwrap().to_owned();
        assert_ne!(etag_gone, etag_ready);

        stop.store(true, Ordering::Relaxed);
        handle.join().ok();
        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ui_prefs_rpc_snapshot_and_thinking_translation_fields_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "krill-pwa-ui-prefs-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(dir.as_path())));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(dir.as_path()),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: 0,
                build: "test".to_owned(),
                instance_id: 1,
            },
        );

        // 1. ui.prefs_set updates prefs, persists ui_prefs.json, and invalidates snapshot ETag.
        // Start from explicit English so the test is independent of host LANG.
        let set_en: Value = serde_json::from_str(
            &backend
                .request(r#"{"action":"ui.prefs_set","language":"en","translate_thinking":true}"#),
        )
        .unwrap();
        assert_eq!(set_en["ok"], true, "{set_en}");
        assert_eq!(set_en["data"]["language"], "en");

        let snap0 = backend.snapshot_since(None).unwrap();
        let etag0 = snap0["etag"].as_str().unwrap().to_owned();
        assert_eq!(snap0["ui_prefs"]["language"], "en");
        assert_eq!(snap0["ui_prefs"]["translate_thinking"], true);

        let set_ko: Value =
            serde_json::from_str(&backend.request(
                r#"{"action":"ui.prefs_set","language":"ko-KR","translate_thinking":true}"#,
            ))
            .unwrap();
        assert_eq!(set_ko["ok"], true, "{set_ko}");
        assert_eq!(set_ko["data"]["language"], "ko");
        assert_eq!(set_ko["data"]["translate_thinking"], true);

        let got: Value =
            serde_json::from_str(&backend.request(r#"{"action":"ui.prefs_get"}"#)).unwrap();
        assert_eq!(got["ok"], true);
        assert_eq!(got["data"]["language"], "ko");
        assert_eq!(got["data"]["translate_thinking"], true);

        let snap1 = backend.snapshot_since(Some(&etag0)).unwrap();
        assert_ne!(snap1["unchanged"], Value::Bool(true));
        assert_eq!(snap1["ui_prefs"]["language"], "ko");
        assert_eq!(snap1["ui_prefs"]["translate_thinking"], true);
        let etag1 = snap1["etag"].as_str().unwrap().to_owned();

        // Partial update keeps language intact and flips translate_thinking.
        let set_off: Value = serde_json::from_str(
            &backend.request(r#"{"action":"ui.prefs_set","translate_thinking":false}"#),
        )
        .unwrap();
        assert_eq!(set_off["ok"], true);
        assert_eq!(set_off["data"]["language"], "ko");
        assert_eq!(set_off["data"]["translate_thinking"], false);

        let snap2 = backend.snapshot_since(Some(&etag1)).unwrap();
        assert_ne!(snap2["unchanged"], Value::Bool(true));
        assert_eq!(snap2["ui_prefs"]["translate_thinking"], false);

        // Unsupported language rejected.
        let bad_lang: Value =
            serde_json::from_str(&backend.request(r#"{"action":"ui.prefs_set","language":"fr"}"#))
                .unwrap();
        assert_eq!(bad_lang["ok"], false);

        // 2. Re-enable Korean translation and verify chat_poll (latest & incremental) emits `translated_text`
        // on reasoning items and omits it when disabled.
        let _ = backend
            .request(r#"{"action":"ui.prefs_set","language":"ko","translate_thinking":true}"#);
        let reasoning_src =
            "Inspecting the mobile RPC pipeline to verify Korean thinking translations appear.";
        let reasoning_ko =
            "모바일 RPC 파이프라인을 점검해 한국어 생각 번역이 표시되는지 확인합니다.";
        registry
            .thinking_translator()
            .insert_cached_for_test(reasoning_src, reasoning_ko);

        let transcript = dir.join("claude-mobile-reason.jsonl");
        let line = json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": reasoning_src },
                    { "type": "text", "text": "All checked." }
                ]
            }
        });
        fs::write(&transcript, format!("{line}\n")).unwrap();
        let sid = SessionId(808);
        registry
            .agent_control()
            .remember_session(
                sid,
                &control::AgentLaunch {
                    profile: "claude".to_owned(),
                    permission: krill_proto::agent::Permission::Manual,
                },
                Some("claude-mobile-reason-1".to_owned()),
                dir.to_string_lossy().as_bytes().to_vec(),
                None,
            )
            .unwrap();
        registry.agent_control().bind_discovered_session(
            sid,
            "claude-mobile-reason-1",
            Some(&transcript),
        );

        let latest_res: Value = serde_json::from_str(
            &backend
                .request(&json!({"action":"chat_poll","session":sid.0,"latest":true}).to_string()),
        )
        .unwrap();
        assert_eq!(latest_res["ok"], true, "{latest_res}");
        let items = latest_res["data"]["items"].as_array().unwrap();
        let reasoning_json = items
            .iter()
            .find(|i| i["kind"] == "reasoning")
            .expect("reasoning item in latest chat_poll");
        assert_eq!(reasoning_json["translated_text"], reasoning_ko);
        let assistant_json = items
            .iter()
            .find(|i| i["kind"] == "assistant")
            .expect("assistant item");
        assert!(assistant_json.get("translated_text").is_none());

        // Turn off translate_thinking -> `translated_text` omitted cleanly.
        let _ = backend.request(r#"{"action":"ui.prefs_set","translate_thinking":false}"#);
        let off_res: Value = serde_json::from_str(
            &backend.request(&json!({"action":"chat_poll","session":sid.0,"offset":0}).to_string()),
        )
        .unwrap();
        assert_eq!(off_res["ok"], true);
        let reasoning_off = off_res["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "reasoning")
            .unwrap();
        assert!(reasoning_off.get("translated_text").is_none());

        // 3. JournalChatLiveDecor fingerprint updates when `streaming_reasoning_translated` changes.
        let decor_none = JournalChatLiveDecor {
            engine_mode: krill_proto::bots::BotEngineMode::Structured,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            provider: "claude".to_owned(),
            working: true,
            runtime_fence: 1,
            streaming_text: String::new(),
            streaming_reasoning: reasoning_src.to_owned(),
            streaming_reasoning_translated: None,
            pending_prompt: None,
        };
        let fp_none = decor_none.fingerprint();
        let decor_some = JournalChatLiveDecor {
            streaming_reasoning_translated: Some(reasoning_ko.to_owned()),
            ..decor_none
        };
        assert_ne!(fp_none, decor_some.fingerprint());

        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bound_chat_page_updates_page_start_from_remaining_first_item_and_preserves_immutable_ids() {
        use crate::agent_history::chat::ChatItemOrigin;
        use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};

        let big_text = "x".repeat(260 * 1024);
        let mut items = Vec::new();
        let mut origins = Vec::new();
        for idx in 0..6_u64 {
            let record_off = (idx + 1) * 10_000;
            items.push(ChatItem {
                kind: ChatItemKind::Assistant,
                text: format!("item-{idx}: {big_text}"),
                ..ChatItem::default()
            });
            origins.push(ChatItemOrigin {
                id: format!("{record_off}:0"),
                start_offset: record_off,
            });
        }
        let snap = ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "s-bound-start".into(),
            transcript_path: "/tmp/s-bound-start.jsonl".into(),
            next_offset: 90_000,
            reset: false,
            bound: true,
            items,
            context_usage: None,
        };
        let (mut value, mut starts) =
            chat_page_value_for_with_origins(snap, 10_000, false, Some(&origins)).unwrap();
        assert_eq!(value["page_start"], 10_000);
        assert_eq!(value["items"][0]["id"], "10000:0");
        assert_eq!(value["items"][5]["id"], "60000:0");

        bound_chat_page_value_with_starts(&mut value, &mut starts);
        assert!(wrapped_ok_len(&value) <= CHAT_PAGE_MAX_BYTES);
        assert_eq!(value["has_earlier"], true);
        let kept = value["items"].as_array().unwrap();
        assert!(!kept.is_empty());
        assert!(kept.len() < 6);
        let first_id = kept[0]["id"].as_str().unwrap();
        let expected_start: u64 = first_id.split(':').next().unwrap().parse().unwrap();
        assert_eq!(
            value["page_start"].as_u64(),
            Some(expected_start),
            "draining front items must advance page_start to remaining items[0] offset"
        );
        assert_eq!(starts.first().copied(), Some(expected_start));
    }

    #[test]
    fn pwa_rpc_negative_caches_missing_bot_ids_and_clears_on_create() {
        let dir = std::env::temp_dir().join(format!(
            "krilld-pwa-missing-bot-cache-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(dir.as_path())));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(dir.as_path()),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: 0,
                build: "test".to_owned(),
                instance_id: 1,
            },
        );

        // Create one bot so Bots subsystem is active.
        let created: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"CacheTest","agent_id":"claude"}).to_string(),
        ))
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");

        // Querying a nonexistent bot populates `missing_bots` negative cache.
        let miss1: Value = serde_json::from_str(
            &backend.request(r#"{"action":"bots.avatar.read","bot_id":"ghost_bot"}"#),
        )
        .unwrap();
        assert_eq!(miss1["ok"], false);
        assert!(
            crate::session::lock(&backend.missing_bots).contains_key("ghost_bot"),
            "missing bot ID must be recorded in negative cache"
        );

        // Repeat lookup hits negative cache cleanly and still returns ok: false.
        let miss2: Value = serde_json::from_str(
            &backend.request(r#"{"action":"bots.tools.list","bot_id":"ghost_bot"}"#),
        )
        .unwrap();
        assert_eq!(miss2["ok"], false);

        // Creating another bot clears negative cache cleanly.
        let created2: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"CacheTest2","agent_id":"claude"}).to_string(),
        ))
        .unwrap();
        assert_eq!(created2["ok"], true, "{created2}");
        assert!(crate::session::lock(&backend.missing_bots).is_empty());

        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    /// The phone tests replay these replies, so they must keep the shapes the daemon sends.
    #[test]
    fn pwa_rpc_workroom_mobile_fixtures_match_daemon_types() {
        let fixtures: HashMap<String, Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/bot_workroom_mobile_fixtures.json"
        ))
        .expect("bot_workroom_mobile_fixtures.json must parse");
        for (name, fixture) in fixtures {
            let reply = &fixture["response"];
            serde_json::from_value::<Option<krill_proto::bots::BotWorkroomDetails>>(
                reply["workroom"].clone(),
            )
            .unwrap_or_else(|err| panic!("{name} workroom: {err}"));
            serde_json::from_value::<Option<Vec<krill_proto::bots::BotItemEvent>>>(
                reply["item"]["events"].clone(),
            )
            .unwrap_or_else(|err| panic!("{name} events: {err}"));
        }
    }

    #[test]
    fn pwa_rpc_workroom_contract_fixture_and_prompt_reply_fields() {
        let contract: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/bot_workroom_contract.json"
        ))
        .expect("bot_workroom_contract.json must parse");
        let caps = Backend::snapshot_capabilities_json(false);
        assert_eq!(caps[contract["capability_flag"].as_str().unwrap()], true);

        let dir =
            std::env::temp_dir().join(format!("krill-pwa-workroom-test-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let repo = dir.join("wt-pwa");
        fs::create_dir_all(&repo).unwrap();
        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@krill.dev"]);
        run_git(&["config", "user.name", "Test"]);
        fs::write(repo.join("app.js"), "console.log(1);\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);
        run_git(&["checkout", "-b", "feat/pwa-wr"]);
        fs::write(repo.join("app.js"), "console.log(1);\nconsole.log(2);\n").unwrap();
        run_git(&["add", "app.js"]);
        run_git(&["commit", "-m", "update app"]);

        let registry = Arc::new(Registry::new(None, Some(dir.as_path())));
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(dir.as_path()),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: 0,
                build: "test".to_owned(),
                instance_id: 1,
            },
        );

        let created_bot: Value = serde_json::from_str(&backend.request(
            &json!({"action":"bots.create","name":"PwaWorkroom","agent_id":"claude"}).to_string(),
        ))
        .unwrap();
        assert_eq!(created_bot["ok"], true, "{created_bot}");
        let bot_id = created_bot["data"]["bot"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let created_item: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.create",
                    "bot_id": bot_id,
                    "title": "PWA workroom item",
                    "status": "waiting",
                    "waiting_reason": "owner review",
                    "links": [{"dispatch": "dispatch:disp-pwa-1"}]
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created_item["ok"], true, "{created_item}");
        let item_id = created_item["data"]["item"]["uid"]
            .as_str()
            .unwrap()
            .to_owned();

        let mut orch = krill_proto::orchestration::OrchestrationStore::default();
        orch.dispatches.push(krill_proto::orchestration::Dispatch {
            id: "disp-pwa-1".to_owned(),
            run_id: "run-pwa".to_owned(),
            task_id: None,
            worker_name: "worker-pwa".to_owned(),
            agent: "codex".to_owned(),
            session_id: None,
            depth: 1,
            cwd: repo.to_string_lossy().into_owned(),
            prompt: "work".to_owned(),
            status: krill_proto::orchestration::DispatchStatus::Active,
            summary: None,
            archived_output: None,
            started_at_ms: 1,
            ended_at_ms: None,
            release_state: krill_proto::orchestration::DispatchReleaseState::Active,
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::Created,
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        });
        orch.save(&dir).unwrap();

        // 1. bots.item.workroom matches contract fixture keys strictly (no bot_id required).
        let wr: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": contract["actions"]["workroom"]["action"],
                    "item_id": item_id,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(wr["ok"], true, "{wr}");
        let wr_data = wr["data"].as_object().unwrap();
        for key in contract["actions"]["workroom"]["data_keys"]
            .as_array()
            .unwrap()
        {
            assert!(
                wr_data.contains_key(key.as_str().unwrap()),
                "missing data key {key} in {wr}"
            );
        }
        let details = &wr["data"]["workroom"];
        for key in contract["actions"]["workroom"]["workroom_keys"]
            .as_array()
            .unwrap()
        {
            assert!(
                details
                    .as_object()
                    .unwrap()
                    .contains_key(key.as_str().unwrap()),
                "missing workroom key {key} in {details}"
            );
        }
        assert_eq!(details["dispatch_id"], "disp-pwa-1");
        assert_eq!(details["worker_name"], "worker-pwa");
        assert_eq!(details["worker_state"], "active");
        assert_eq!(details["branch"], "feat/pwa-wr");
        assert_eq!(details["total_added"], 1);
        assert_eq!(details["total_removed"], 0);
        assert_eq!(details["can_stop"], true);
        assert_eq!(details["can_followup"], true);
        assert_eq!(details["paused"], false);
        let file0 = &details["changed_files"][0];
        for key in contract["actions"]["workroom"]["changed_file_keys"]
            .as_array()
            .unwrap()
        {
            assert!(
                file0
                    .as_object()
                    .unwrap()
                    .contains_key(key.as_str().unwrap()),
                "missing changed_file key {key} in {file0}"
            );
        }
        assert_eq!(file0["path"], "app.js");
        assert_eq!(details["worker_summary"], Value::Null);
        assert_eq!(details["session_id"], Value::Null);
        assert_eq!(details["started_at_ms"], 1);
        assert_eq!(details["ended_at_ms"], Value::Null);

        // bots.item.workroom.diff: committed work and new files open; ignored files, paths outside
        // the worktree and unchanged files do not.
        let diff_contract = &contract["actions"]["workroom_diff"];
        assert_eq!(
            caps[diff_contract["capability_flag"].as_str().unwrap()],
            true
        );
        fs::write(repo.join(".gitignore"), "secret.env\n").unwrap();
        fs::write(repo.join("secret.env"), "TOKEN=1\n").unwrap();
        fs::write(repo.join("new file.md"), "hello\n").unwrap();
        let diff =
            |path: &str| -> Value {
                let raw: Value = serde_json::from_str(&backend.request(
                &json!({"action": diff_contract["action"], "item_id": item_id, "path": path})
                    .to_string(),
            ))
            .unwrap();
                assert_eq!(raw["ok"], true, "{raw}");
                let mut keys: Vec<&str> = raw["data"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                keys.sort_unstable();
                assert_eq!(json!(keys), diff_contract["data_keys"]);
                raw["data"].clone()
            };
        let committed = diff("app.js");
        assert!(
            committed["patch"]
                .as_str()
                .unwrap()
                .contains("+console.log(2);"),
            "{committed}"
        );
        assert_eq!(committed["diff_status"], Value::Null);
        assert_eq!(committed["truncated"], false);
        // A bracketed name is not a pattern, even next to a file that pattern would match.
        fs::write(repo.join("[ab].md"), "bracket\n").unwrap();
        fs::write(repo.join("a.md"), "other\n").unwrap();
        for (name, line) in [("new file.md", "+hello"), ("[ab].md", "+bracket")] {
            let patch = diff(name);
            assert!(patch["patch"].as_str().unwrap().contains(line), "{patch}");
        }
        // Too large to show: by size, or only once every line carries its "+".
        fs::write(repo.join("huge.log"), "x".repeat(200 * 1024)).unwrap();
        fs::write(repo.join("lines.log"), "x\n".repeat(60 * 1024)).unwrap();
        for name in ["huge.log", "lines.log"] {
            assert_eq!(diff(name)["truncated"], true, "{name}");
        }
        for refused in [
            "secret.env",
            "../wt-pwa/app.js",
            "/etc/hosts",
            "nope.js",
            "",
        ] {
            let out = diff(refused);
            assert_eq!(out["patch"], "", "{refused}: {out}");
            assert_eq!(out["diff_status"], "no_current_diff", "{refused}: {out}");
        }

        // Excluded v1 fields must not be present.
        for excluded in contract["excluded_v1_fields"].as_array().unwrap() {
            assert!(
                details.get(excluded.as_str().unwrap()).is_none(),
                "excluded v1 field {excluded} leaked in {details}"
            );
        }

        // 2. bots.item.followup matches contract keys.
        let fu: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": contract["actions"]["followup"]["action"],
                    "item_id": item_id,
                    "text": "Continue with edge cases",
                    "request_id": "fu-1",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(fu["ok"], true, "{fu}");
        let fu_data = fu["data"].as_object().unwrap();
        for key in contract["actions"]["followup"]["data_keys"]
            .as_array()
            .unwrap()
        {
            assert!(
                fu_data.contains_key(key.as_str().unwrap()),
                "missing followup key {key} in {fu}"
            );
        }
        assert_eq!(fu["data"]["item"]["status"], "working");
        assert_eq!(fu["data"]["delivery"], "delivered");
        assert_eq!(fu["data"]["routed_to"], "bot_home");
        assert_eq!(fu["data"]["dispatch_id"], "disp-pwa-1");

        // bots.item.reroute: a refusal is an answer with its reason, a wrong mode is an error.
        assert_eq!(caps["bots_parallel"], true);
        let reroute = |mode: &str| -> Value {
            let request = json!({"action": "bots.item.reroute", "item_id": item_id, "mode": mode});
            serde_json::from_str(&backend.request(&request.to_string())).unwrap()
        };
        for mode in ["merge_into", "split_parallel"] {
            let refused = reroute(mode);
            assert_eq!(refused["ok"], true, "{refused}");
            let data = &refused["data"];
            assert_eq!(data["item"]["uid"], item_id);
            assert_eq!(data["rerouted"], false);
            assert_eq!(data["target_item_id"], Value::Null);
            assert_eq!(data["reason"], "item is handled by an orchestration worker");
        }
        assert_eq!(reroute("sideways")["ok"], false);

        // 3. bots.item.stop_worker stops active worker cleanly.
        let st: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": contract["actions"]["stop_worker"]["action"],
                    "item_id": item_id,
                    "request_id": "stop-1",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(st["ok"], true, "{st}");
        let st_data = st["data"].as_object().unwrap();
        for key in contract["actions"]["stop_worker"]["data_keys"]
            .as_array()
            .unwrap()
        {
            assert!(
                st_data.contains_key(key.as_str().unwrap()),
                "missing stop_worker key {key} in {st}"
            );
        }
        assert_eq!(st["data"]["stopped"], true);

        // Repeat stop is harmless no-op (stopped: false).
        let st2: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.item.stop_worker",
                    "item_id": item_id,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(st2["ok"], true, "{st2}");
        assert_eq!(st2["data"]["stopped"], false);

        // 4. Excluded `bots.chat_send` must fail deserialization; `prompt` accepts reply fields.
        assert!(
            serde_json::from_str::<Action>(
                r#"{"action":"bots.chat_send","bot_id":"b1","text":"hi"}"#
            )
            .is_err()
        );
        let prompt_reply: Action = serde_json::from_str(
            r#"{"action":"prompt","session":7,"text":"hi","reply_to_item_id":"b1#3","reply_to_excerpt":"ctx"}"#,
        )
        .unwrap();
        assert!(matches!(
            prompt_reply,
            Action::Prompt {
                reply_to_item_id: Some(ref rid),
                reply_to_excerpt: Some(ref ex),
                ..
            } if rid == "b1#3" && ex == "ctx"
        ));

        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn structured_composer_catalog_preserves_reason_on_empty_and_reuses_host_default_cache() {
        let dir = std::env::temp_dir().join(format!(
            "krill-composer-structured-reason-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "composer-reason-test".into(),
                instance_id: 1,
            },
        );
        let mgr = registry.bots().unwrap();
        let bot = mgr
            .store()
            .create_bot(
                krill_proto::bots::CreateBotParams {
                    name: "Reason Bot".into(),
                    description: "structured catalog reason".into(),
                    emoji: None,
                    avatar: None,
                    agent_id: "claude".into(),
                    model: Some("claude-sonnet-4-6".into()),
                    effort: Some("medium".into()),
                    permission_mode: Some(krill_proto::agent::Permission::Yolo),
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                unix_ms(),
            )
            .unwrap();
        let opened: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.chat.open",
                    "bot_id": bot.id.as_str(),
                })
                .to_string(),
            ),
        )
        .unwrap();
        let sid = opened["data"]["session_id"].as_u64().unwrap();

        // Switch Claude -> Antigravity (AtRest, Yolo).
        let switched = mgr.handle_rpc(
            &registry,
            krill_proto::bots::BotRpcRequest::SwitchBotSessionAgent {
                bot_id: bot.id.clone(),
                session_id: SessionId(sid),
                target_agent_id: "agy".to_owned(),
                model: None,
                effort: None,
                permission_mode: Some(krill_proto::agent::Permission::Yolo),
            },
        );
        assert!(
            matches!(switched, krill_proto::bots::BotRpcResponse::BotChatState(_)),
            "switch to agy failed: {switched:?}"
        );

        let home = krill_proto::os::home_dir().unwrap_or_else(std::env::temp_dir);
        let host_agy = home.join(".gemini/antigravity-cli");
        mgr.journal()
            .update_session_options(
                SessionId(sid),
                krill_proto::bots::FieldPatch::Unchanged,
                krill_proto::bots::FieldPatch::Unchanged,
                None,
                krill_proto::bots::FieldPatch::Set(host_agy.to_string_lossy().into_owned()),
                unix_ms(),
            )
            .unwrap();

        // 1. With empty cached models and an isolated provider that reports empty items + reason,
        //    `composer_catalog_with_live` MUST preserve `reason` instead of wiping it.
        let empty_ctx = composer::Context::test_context(home.clone(), dir.clone(), "unknown-prov");
        let live = backend.live(sid);
        let empty_catalog = backend.composer_catalog_with_live(&empty_ctx, sid, &live);
        assert_eq!(empty_catalog["supported"], true);
        assert!(
            empty_catalog["items"].as_array().unwrap().is_empty(),
            "{empty_catalog}"
        );
        assert!(
            empty_catalog
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            "reason must be preserved when items are empty: {empty_catalog}"
        );

        // 2. Live driver cache populated under `account_home = None` (host default) must be reused
        //    by a structured session whose `rec.account_home` is `<home>/.gemini/antigravity-cli`.
        let sink = mgr
            .structured()
            .session_event_sink(SessionId(sid), "agy".to_owned(), None);
        sink(
            crate::bots::structured::StructuredEvent::SessionInitialized {
                session_id: SessionId(sid),
                provider: "agy".to_owned(),
                native_id: "agy-native-1".to_owned(),
                account_home: None,
                models: vec![crate::bots::structured::StructuredModelOption {
                    id: "gemini-4-argon".to_owned(),
                    display_name: "Gemini 4 Argon".to_owned(),
                    resolved_model: None,
                    supports_effort: true,
                    supported_effort_levels: vec!["low".to_owned(), "high".to_owned()],
                    supports_fast_mode: false,
                    supports_auto_mode: false,
                    disabled: false,
                }],
                capabilities: Vec::new(),
            },
        );
        let cached = mgr
            .structured()
            .cached_models("agy", Some(host_agy.as_path()));
        assert!(
            cached
                .as_ref()
                .is_some_and(|list| list.iter().any(|m| m.id == "gemini-4-argon")),
            "host default agy account_home must hit None cache key: {cached:?}"
        );

        let filled_catalog = backend.composer_catalog_with_live(&empty_ctx, sid, &live);
        assert_eq!(filled_catalog["supported"], true);
        assert!(filled_catalog.get("reason").is_none());
        assert!(filled_catalog.get("loading").is_none());
        assert!(
            filled_catalog["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == "gemini-4-argon"),
            "{filled_catalog}"
        );

        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bots_orchestrate_toggle_and_delegation_rpcs_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "krill-bots-orchestrate-phase2-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let registry = Arc::new(Registry::new(None, Some(&dir)));
        registry.bind_self_arc();
        let backend = Backend::new(
            Arc::downgrade(&registry),
            Some(&dir),
            ServerHello {
                proto_min: 1,
                proto_max: 1,
                features: ipc::FEATURES,
                build: "bots-orchestrate-phase2".into(),
                instance_id: 1,
            },
        );

        let created: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "LeadBot",
                    "agent_id": "claude",
                    "can_orchestrate_bots": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(created["ok"], true, "{created}");
        let lead_id = created["data"]["bot"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["data"]["bot"]["can_orchestrate_bots"], true);

        let target: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.create",
                    "name": "WorkerBot",
                    "agent_id": "claude",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(target["ok"], true, "{target}");
        let worker_id = target["data"]["bot"]["id"].as_str().unwrap().to_owned();
        assert!(
            !target["data"]["bot"]["can_orchestrate_bots"]
                .as_bool()
                .unwrap_or(false),
            "{target}"
        );

        // Toggle off and back on via bots.update.
        let disabled: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.update",
                    "bot_id": lead_id,
                    "can_orchestrate_bots": false,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(disabled["ok"], true, "{disabled}");
        assert!(
            !disabled["data"]["bot"]["can_orchestrate_bots"]
                .as_bool()
                .unwrap_or(false),
            "{disabled}"
        );

        let enabled: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.update",
                    "bot_id": lead_id,
                    "can_orchestrate_bots": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(enabled["ok"], true, "{enabled}");
        assert_eq!(enabled["data"]["bot"]["can_orchestrate_bots"], true);

        // Insert a persisted delegation record and verify list + get RPCs.
        let mgr = registry.bots().unwrap();
        let rec = krill_proto::bots::BotDelegation {
            delegation_id: "del-mobile-1".to_owned(),
            from_bot_id: Some(krill_proto::bots::BotId::new(&lead_id).unwrap()),
            from_session_id: None,
            to_bot_id: krill_proto::bots::BotId::new(&worker_id).unwrap(),
            target_session_id: Some(SessionId(42)),
            target_item_uid: Some("item-u1".to_owned()),
            target_item_number: Some(7),
            title: Some("Verify deploy".to_owned()),
            prompt: "check status".to_owned(),
            depth: 1,
            chain: vec![krill_proto::bots::BotId::new(&lead_id).unwrap()],
            status: krill_proto::bots::BotDelegationStatus::Completed,
            result_summary: Some("all green".to_owned()),
            error: None,
            created_at_ms: unix_ms(),
            updated_at_ms: unix_ms(),
            completed_at_ms: Some(unix_ms()),
        };
        mgr.delegations().insert(rec).unwrap();

        let listed: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.delegations.list",
                    "bot_id": lead_id,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(listed["ok"], true, "{listed}");
        let arr = listed["data"]["delegations"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["delegation_id"], "del-mobile-1");
        assert_eq!(arr[0]["status"], "completed");
        assert_eq!(arr[0]["result_summary"], "all green");
        assert_eq!(arr[0]["target_session_id"], 42);

        let got: Value = serde_json::from_str(
            &backend.request(
                &json!({
                    "action": "bots.delegation.get",
                    "delegation_id": "del-mobile-1",
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(got["ok"], true, "{got}");
        assert_eq!(got["data"]["delegation"]["title"], "Verify deploy");
        assert_eq!(got["data"]["delegation"]["target_item_number"], 7);

        drop(registry);
        fs::remove_dir_all(&dir).ok();
    }
}
