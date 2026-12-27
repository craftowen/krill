//! Daemon-managed persistent chat turn log fallback for bot runtimes without native
//! `VaultAgent` transcript parsers (`cursor`, `grok`, `omp`, `gemini`, `openclaude`, custom CLIs)
//! (`DAEMON-3`).
//!
//! Each session writes newline-delimited JSON records to `<state_dir>/bots/chat-logs/<sid>.jsonl`
//! (mode `0600`, symlink-guarded). `agent_history::chat` consults this log whenever a session's
//! runtime has no native `VaultAgent` parser so Chat View resolves `bound: true` with persisted
//! user/assistant turns across tab re-entry, session resume, and daemon restart.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use krill_proto::SessionId;
use krill_proto::agent_history::{
    ChatItem, ChatItemKind, ChatPollSnapshot, MAX_CHAT_ITEMS, MAX_CHAT_TEXT, MAX_TEXT, VaultAgent,
};
use serde::{Deserialize, Serialize};

use crate::session::lock;

/// Prefix for synthetic `ChatPollSnapshot.session_id` values backed by daemon bot chat logs.
pub const BOT_CHAT_LOG_SESSION_PREFIX: &str = "krill-bot-log-";

const CHAT_LOGS_DIR: &str = "chat-logs";
const MAX_BOT_CHAT_LOG_BYTES: u64 = 8 * 1024 * 1024;
const BOT_CHAT_LOG_KEEP_BYTES: u64 = 4 * 1024 * 1024;
const MAX_POLL_BYTES: u64 = 512 * 1024;
const MAX_CHAT_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_RECORD_TEXT_BYTES: usize = 64 * 1024;

static CHAT_LOG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BotChatLogRecord {
    role: String,
    text: String,
    #[serde(default)]
    ts: u64,
}

/// Returns `true` when `agent_id` has no native `VaultAgent` transcript parser and therefore
/// relies on the daemon-managed bot chat turn log for Chat View persistence (`DAEMON-3`).
#[must_use]
pub fn uses_daemon_chat_log(agent_id: &str) -> bool {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    if VaultAgent::parse(trimmed).is_some() {
        return false;
    }
    let tail = trimmed.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let stem = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|ext| {
            let split_at = tail.len().checked_sub(ext.len()).filter(|&n| n > 0)?;
            let (head, suffix) = tail.split_at_checked(split_at)?;
            suffix.eq_ignore_ascii_case(ext).then_some(head)
        })
        .unwrap_or(tail);
    if stem.eq_ignore_ascii_case("claude-code") {
        return false;
    }
    VaultAgent::parse(stem).is_none()
}

/// Returns the deterministic fallback log path `<state_dir>/bots/chat-logs/<sid>.jsonl`.
#[must_use]
pub fn log_path(state_dir: &Path, session_id: SessionId) -> PathBuf {
    state_dir
        .join("bots")
        .join(CHAT_LOGS_DIR)
        .join(format!("{}.jsonl", session_id.0))
}

/// Returns the deterministic fallback log path from a `bots_root` (`<state_dir>/bots`).
#[must_use]
pub fn log_path_in_bots_root(bots_root: &Path, session_id: SessionId) -> PathBuf {
    bots_root
        .join(CHAT_LOGS_DIR)
        .join(format!("{}.jsonl", session_id.0))
}

/// Formats the synthetic `ChatPollSnapshot.session_id` for a daemon bot chat log.
#[must_use]
pub fn synthetic_session_id(session_id: SessionId) -> String {
    format!("{BOT_CHAT_LOG_SESSION_PREFIX}{}", session_id.0)
}

/// Returns `true` if `session_id` identifies a daemon bot chat log snapshot.
#[must_use]
pub fn is_bot_chat_log_session_id(session_id: &str) -> bool {
    session_id.starts_with(BOT_CHAT_LOG_SESSION_PREFIX)
}

fn ensure_not_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing symlink in bot chat log path",
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn create_dir_0700(path: &Path) -> io::Result<()> {
    ensure_not_symlink(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

fn bounded_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("").to_owned()
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    bytes.get(start..end).unwrap_or(&[])
}

fn parse_bot_chat_log_line(line: &[u8]) -> Option<ChatItem> {
    let trimmed = trim_ascii_whitespace(line);
    if trimmed.is_empty() {
        return None;
    }
    let rec = serde_json::from_slice::<BotChatLogRecord>(trimmed).ok()?;
    let kind = match rec.role.as_str() {
        "user" => ChatItemKind::User,
        "assistant" => ChatItemKind::Assistant,
        _ => return None,
    };
    let text = bounded_utf8(rec.text.trim(), MAX_CHAT_TEXT);
    if text.is_empty() {
        return None;
    }
    let at = if rec.ts > 0 {
        rec.ts.to_string()
    } else {
        String::new()
    };
    let mut item = ChatItem {
        kind,
        text,
        at,
        ..ChatItem::default()
    };
    if kind == ChatItemKind::User {
        crate::agent_history::chat::take_leading_image_paths(&mut item);
    }
    if item.text.is_empty() && item.file_path.is_empty() {
        return None;
    }
    Some(item)
}

fn read_tail_on_newline(path: &Path, keep_bytes: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(keep_bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(keep_bytes).read_to_end(&mut tail)?;
    if start > 0 {
        if let Some(nl) = tail.iter().position(|&b| b == b'\n') {
            tail.drain(..nl.saturating_add(1));
        } else {
            tail.clear();
        }
    }
    Ok(tail)
}

/// Appends a single `"user"` or `"assistant"` turn into `<bots_root>/chat-logs/<sid>.jsonl`.
pub fn append_turn_in_bots_root(
    bots_root: &Path,
    session_id: SessionId,
    role: &str,
    raw_text: &str,
    timestamp_ms: u64,
) -> io::Result<()> {
    append_turn_in_bots_root_with_limits(
        bots_root,
        session_id,
        role,
        raw_text,
        timestamp_ms,
        MAX_BOT_CHAT_LOG_BYTES,
        BOT_CHAT_LOG_KEEP_BYTES,
    )
}

fn append_turn_in_bots_root_with_limits(
    bots_root: &Path,
    session_id: SessionId,
    role: &str,
    raw_text: &str,
    timestamp_ms: u64,
    max_bytes: u64,
    keep_bytes: u64,
) -> io::Result<()> {
    let cleaned = if role == "assistant" {
        if krill_proto::bots::is_quiet_reply(raw_text) {
            krill_proto::bots::strip_quiet_marker(raw_text)
                .unwrap_or("")
                .trim()
        } else {
            raw_text.trim()
        }
    } else {
        raw_text.trim()
    };
    if cleaned.is_empty() {
        return Ok(());
    }
    let _guard = lock(&CHAT_LOG_LOCK);
    ensure_not_symlink(bots_root)?;
    let dir = bots_root.join(CHAT_LOGS_DIR);
    create_dir_0700(&dir)?;
    let path = dir.join(format!("{}.jsonl", session_id.0));
    ensure_not_symlink(&path)?;
    let record = BotChatLogRecord {
        role: role.to_owned(),
        text: bounded_utf8(cleaned, MAX_RECORD_TEXT_BYTES),
        ts: timestamp_ms,
    };
    let mut line = serde_json::to_vec(&record).map_err(io::Error::other)?;
    line.push(b'\n');
    let line_len = u64::try_from(line.len()).unwrap_or(u64::MAX);

    if let Ok(meta) = fs::metadata(&path)
        && (meta.len() >= max_bytes || meta.len().saturating_add(line_len) > max_bytes)
    {
        let mut rotated = read_tail_on_newline(&path, keep_bytes)?;
        if !rotated.is_empty() && rotated.last() != Some(&b'\n') {
            rotated.push(b'\n');
        }
        rotated.extend_from_slice(&line);
        return krill_proto::os::write_atomic_0600(&path, &rotated);
    }

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    file.write_all(&line)?;
    Ok(())
}

/// Appends a turn only when `agent_id` has no native `VaultAgent` transcript parser.
pub fn record_turn_if_non_vault(
    bots_root: Option<&Path>,
    agent_id: &str,
    session_id: SessionId,
    role: &str,
    text: &str,
    timestamp_ms: u64,
) {
    let Some(root) = bots_root else {
        return;
    };
    if !uses_daemon_chat_log(agent_id) {
        return;
    }
    if let Err(err) = append_turn_in_bots_root(root, session_id, role, text, timestamp_ms) {
        tracing::debug!(
            session = session_id.0,
            role,
            err_kind = ?err.kind(),
            "failed to append bot chat log turn"
        );
    }
}

/// Copies `old_session`'s fallback chat log to `new_session` during `Registry::resume` so
/// Chat View keeps all previous turns across session resurrection (`DAEMON-3`).
pub fn inherit_log(
    state_dir: &Path,
    old_session: SessionId,
    new_session: SessionId,
) -> io::Result<()> {
    inherit_log_with_limits(
        state_dir,
        old_session,
        new_session,
        MAX_BOT_CHAT_LOG_BYTES,
        BOT_CHAT_LOG_KEEP_BYTES,
    )
}

fn inherit_log_with_limits(
    state_dir: &Path,
    old_session: SessionId,
    new_session: SessionId,
    max_bytes: u64,
    keep_bytes: u64,
) -> io::Result<()> {
    if old_session == new_session {
        return Ok(());
    }
    let _guard = lock(&CHAT_LOG_LOCK);
    let bots_root = state_dir.join("bots");
    let src = log_path_in_bots_root(&bots_root, old_session);
    let Ok(meta) = fs::symlink_metadata(&src) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() || meta.len() == 0 {
        return Ok(());
    }
    let dst = log_path_in_bots_root(&bots_root, new_session);
    ensure_not_symlink(&dst)?;
    if dst.exists() {
        return Ok(());
    }
    let bytes = if meta.len() > max_bytes {
        read_tail_on_newline(&src, keep_bytes)?
    } else {
        fs::read(&src)?
    };
    if bytes.is_empty() {
        return Ok(());
    }
    krill_proto::os::write_atomic_0600(&dst, &bytes)
}

/// Removes the daemon-managed bot chat log for `session_id` (on explicit reset/delete/clear).
pub fn remove_log(state_dir: &Path, session_id: SessionId) {
    let _guard = lock(&CHAT_LOG_LOCK);
    let path = log_path(state_dir, session_id);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
        fs::remove_file(&path).ok();
    }
}

/// Resolves whether a non-empty regular bot chat log exists for `session_id` without reading items.
#[must_use]
pub fn resolve_bot_chat_log(
    agent: &str,
    session_id: SessionId,
    path: &Path,
) -> Option<ChatPollSnapshot> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    Some(ChatPollSnapshot {
        agent: bounded_utf8(agent, MAX_TEXT),
        session_id: bounded_utf8(&synthetic_session_id(session_id), MAX_TEXT),
        transcript_path: bounded_utf8(&path.to_string_lossy(), MAX_TEXT),
        next_offset: 0,
        reset: false,
        bound: true,
        items: Vec::new(),
        context_usage: None,
    })
}

/// Incrementally polls a daemon-managed bot chat log JSONL file from byte `offset`
/// (optionally bounded to `end_offset` for `replay_page`).
#[must_use]
pub fn poll_bot_chat_log(
    agent: &str,
    session_id: &str,
    path: &Path,
    offset: u64,
    end_offset: Option<u64>,
) -> Option<ChatPollSnapshot> {
    poll_bot_chat_log_with_origins(agent, session_id, path, offset, end_offset)
        .map(|(snap, _)| snap)
}

/// Like [`poll_bot_chat_log`], also returning per-item immutable [`crate::agent_history::chat::ChatItemOrigin`]s.
#[must_use]
pub(crate) fn poll_bot_chat_log_with_origins(
    agent: &str,
    session_id: &str,
    path: &Path,
    offset: u64,
    end_offset: Option<u64>,
) -> Option<(
    ChatPollSnapshot,
    Vec<crate::agent_history::chat::ChatItemOrigin>,
)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let file_len = meta.len();
    let agent_s = bounded_utf8(agent, MAX_TEXT);
    let sid_s = bounded_utf8(session_id, MAX_TEXT);
    let tp_s = bounded_utf8(&path.to_string_lossy(), MAX_TEXT);

    let effective_limit = end_offset.map_or(file_len, |end| end.min(file_len));
    if offset > effective_limit {
        return Some((
            ChatPollSnapshot {
                agent: agent_s,
                session_id: sid_s,
                transcript_path: tp_s,
                next_offset: 0,
                reset: true,
                bound: true,
                items: Vec::new(),
                context_usage: None,
            },
            Vec::new(),
        ));
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let readable = effective_limit.saturating_sub(offset);
    let mut reader = BufReader::with_capacity(8192, file.take(readable));
    let mut pos = offset;
    let mut items: Vec<ChatItem> = Vec::new();
    let mut origins: Vec<crate::agent_history::chat::ChatItemOrigin> = Vec::new();
    let mut bytes_read = 0_u64;
    let mut wire_bytes = 0_usize;
    let mut line: Vec<u8> = Vec::new();
    let max_line = usize::try_from(MAX_POLL_BYTES).unwrap_or(512 * 1024);

    while pos < effective_limit && bytes_read < MAX_POLL_BYTES && items.len() < MAX_CHAT_ITEMS {
        line.clear();
        let n = match (&mut reader)
            .take(MAX_POLL_BYTES)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let n_u64 = u64::try_from(n).unwrap_or(0);
        // Only consume complete newline-terminated lines (avoid splitting a concurrent append).
        if line.last() != Some(&b'\n') {
            if n < max_line {
                break;
            }
            // Oversized single line: scan to the next newline (bounded) so polling never wedges.
            let mut skipped = n_u64;
            let mut found_newline = false;
            while skipped < MAX_BOT_CHAT_LOG_BYTES {
                let buf = match reader.fill_buf() {
                    Ok([]) | Err(_) => break,
                    Ok(b) => b,
                };
                let newline = buf.iter().position(|&b| b == b'\n');
                let step = newline.map_or(buf.len(), |i| i + 1);
                reader.consume(step);
                skipped = skipped.saturating_add(u64::try_from(step).unwrap_or(0));
                if newline.is_some() {
                    found_newline = true;
                    break;
                }
            }
            if !found_newline {
                break;
            }
            pos = pos.saturating_add(skipped);
            bytes_read = bytes_read.saturating_add(skipped);
            continue;
        }
        let record_offset = pos;
        if let Some(item) = parse_bot_chat_log_line(&line) {
            let est = crate::agent_history::chat::estimated_chat_item_wire_bytes(&item);
            if !items.is_empty() && wire_bytes.saturating_add(est) > MAX_CHAT_RESPONSE_BYTES {
                break;
            }
            wire_bytes = wire_bytes.saturating_add(est);
            items.push(item);
            origins.push(crate::agent_history::chat::ChatItemOrigin {
                id: format!("{record_offset}:0"),
                start_offset: record_offset,
            });
        }
        pos = pos.saturating_add(n_u64);
        bytes_read = bytes_read.saturating_add(n_u64);
    }

    Some((
        ChatPollSnapshot {
            agent: agent_s,
            session_id: sid_s,
            transcript_path: tp_s,
            next_offset: pos,
            reset: false,
            bound: true,
            items,
            context_usage: None,
        },
        origins,
    ))
}

/// Reads a bounded tail page backwards from a daemon-managed bot chat log JSONL file
/// (matching JSONL `latest_page` semantics: returns `(page, start_offset)`).
pub fn latest_bot_chat_log_page(
    agent_label: &str,
    session_id: &str,
    path: &Path,
    before: Option<u64>,
) -> io::Result<(ChatPollSnapshot, u64)> {
    let (snap, start, _) =
        latest_bot_chat_log_page_with_origins(agent_label, session_id, path, before)?;
    Ok((snap, start))
}

/// Like [`latest_bot_chat_log_page`], also returning per-item immutable [`crate::agent_history::chat::ChatItemOrigin`]s.
pub(crate) fn latest_bot_chat_log_page_with_origins(
    agent_label: &str,
    session_id: &str,
    path: &Path,
    before: Option<u64>,
) -> io::Result<(
    ChatPollSnapshot,
    u64,
    Vec<crate::agent_history::chat::ChatItemOrigin>,
)> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bot chat log must be a regular file",
        ));
    }
    let mut file = File::open(path)?;
    let end = before.unwrap_or(u64::MAX).min(file.metadata()?.len());
    let scan_start = end.saturating_sub(MAX_POLL_BYTES);
    file.seek(SeekFrom::Start(scan_start))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(end.saturating_sub(scan_start))
        .read_to_end(&mut bytes)?;

    let leading = if scan_start > 0 {
        bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    } else {
        0
    };
    let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut start = scan_start.saturating_add(u64::try_from(complete.max(leading)).unwrap_or(0));

    if leading >= complete && scan_start > 0 {
        let floor = end.saturating_sub(MAX_BOT_CHAT_LOG_BYTES);
        let mut cursor = scan_start;
        let mut found = false;
        while cursor > floor {
            let chunk_start = cursor.saturating_sub(MAX_POLL_BYTES).max(floor);
            file.seek(SeekFrom::Start(chunk_start))?;
            let mut chunk = Vec::new();
            (&mut file)
                .take(cursor.saturating_sub(chunk_start))
                .read_to_end(&mut chunk)?;
            if let Some(index) = chunk.iter().rposition(|b| *b == b'\n') {
                start = chunk_start.saturating_add(u64::try_from(index + 1).unwrap_or(0));
                found = true;
                break;
            }
            cursor = chunk_start;
        }
        if !found {
            start = floor;
        }
    }
    if leading >= complete {
        let (page, origins) =
            poll_bot_chat_log_with_origins(agent_label, session_id, path, start, Some(end))
                .ok_or_else(|| io::Error::other("bot chat log unavailable"))?;
        return Ok((page, start, origins));
    }

    let window_end = scan_start.saturating_add(u64::try_from(complete).unwrap_or(0));
    let mut count = 0_usize;
    let mut page_bytes = 0_usize;
    let mut accepted: Vec<(u64, ChatItem)> = Vec::new();
    for line in bytes
        .get(leading..complete)
        .unwrap_or_default()
        .split_inclusive(|b| *b == b'\n')
        .rev()
    {
        let item = parse_bot_chat_log_line(line);
        let line_count = usize::from(item.is_some());
        let line_bytes = item.as_ref().map_or(
            0,
            crate::agent_history::chat::estimated_chat_item_wire_bytes,
        );
        if count > 0
            && line_count > 0
            && (count.saturating_add(line_count) > MAX_CHAT_ITEMS
                || page_bytes.saturating_add(line_bytes) > MAX_CHAT_RESPONSE_BYTES)
        {
            break;
        }
        let line_len = u64::try_from(line.len()).unwrap_or(0);
        count = count.saturating_add(line_count);
        page_bytes = page_bytes.saturating_add(line_bytes);
        start = start.saturating_sub(line_len);
        if let Some(chat_item) = item {
            accepted.push((start, chat_item));
        }
        if count >= MAX_CHAT_ITEMS || page_bytes >= MAX_CHAT_RESPONSE_BYTES {
            break;
        }
    }
    accepted.reverse();
    let mut items = Vec::with_capacity(accepted.len());
    let mut origins = Vec::with_capacity(accepted.len());
    for (record_offset, chat_item) in accepted {
        items.push(chat_item);
        origins.push(crate::agent_history::chat::ChatItemOrigin {
            id: format!("{record_offset}:0"),
            start_offset: record_offset,
        });
    }

    Ok((
        ChatPollSnapshot {
            agent: bounded_utf8(agent_label, MAX_TEXT),
            session_id: bounded_utf8(session_id, MAX_TEXT),
            transcript_path: bounded_utf8(&path.to_string_lossy(), MAX_TEXT),
            next_offset: window_end,
            reset: false,
            bound: true,
            items,
            context_usage: None,
        },
        start,
        origins,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn daemon3_non_vault_runtimes_persist_poll_replay_and_inherit_turns() {
        // Native VaultAgent runtimes use native transcripts; non-VaultAgent runtimes use chat_log.
        for native in ["claude", "codex", "agy", "opencode", "pi", "claude-code"] {
            assert!(
                !uses_daemon_chat_log(native),
                "{native} should use native VaultAgent transcript"
            );
        }
        for fallback in ["cursor", "grok", "omp", "gemini", "openclaude"] {
            assert!(
                uses_daemon_chat_log(fallback),
                "{fallback} must use daemon-managed bot chat log fallback"
            );
        }

        let dir = std::env::temp_dir().join(format!("daemon3-chatlog-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let bots_root = dir.join("bots");
        fs::create_dir_all(&bots_root).unwrap();

        let sid = SessionId(301);
        record_turn_if_non_vault(
            Some(&bots_root),
            "cursor",
            sid,
            "user",
            "Check today's metrics",
            1_000,
        );
        record_turn_if_non_vault(
            Some(&bots_root),
            "cursor",
            sid,
            "assistant",
            "All metrics green.\n[[KRILL_QUIET]]",
            2_000,
        );

        let stored = crate::agent::control::StoredLaunch {
            profile: "cursor".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: bots_root.to_string_lossy().as_bytes().to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: Some(1),
        };
        let empty = (BTreeSet::new(), BTreeSet::new());

        // Resolve reports bound: true with synthetic session id.
        let (resolved, _) = crate::agent_history::chat::resolve_session_bounded_for(
            Some(&dir),
            Some(sid),
            Some(&stored),
            &[],
            None,
            &empty,
        );
        assert!(resolved.bound);
        assert!(is_bot_chat_log_session_id(&resolved.session_id));

        // First poll returns both turns and non-zero offset.
        let (snap1, _) = crate::agent_history::chat::poll_session_bounded_for(
            Some(&dir),
            Some(sid),
            Some(&stored),
            &[],
            0,
            None,
            &empty,
        );
        assert!(snap1.bound);
        assert_eq!(snap1.items.len(), 2);
        assert_eq!(snap1.items[0].kind, ChatItemKind::User);
        assert_eq!(snap1.items[0].text, "Check today's metrics");
        assert_eq!(snap1.items[1].kind, ChatItemKind::Assistant);
        assert_eq!(snap1.items[1].text, "All metrics green.");
        assert!(snap1.next_offset > 0);

        // Incremental poll from next_offset after appending a new turn returns only the new turn.
        record_turn_if_non_vault(
            Some(&bots_root),
            "cursor",
            sid,
            "user",
            "Follow-up question",
            3_000,
        );
        let (snap2, _) = crate::agent_history::chat::poll_session_bounded_for(
            Some(&dir),
            Some(sid),
            Some(&stored),
            &[],
            snap1.next_offset,
            None,
            &empty,
        );
        assert!(snap2.bound);
        assert_eq!(snap2.items.len(), 1);
        assert_eq!(snap2.items[0].text, "Follow-up question");

        // replay_page reproduces the exact first page cleanly for Mobile pagination.
        let replayed =
            crate::agent_history::chat::replay_page(snap1.clone(), 0, snap1.next_offset).unwrap();
        assert_eq!(replayed.items.len(), 2);
        assert_eq!(replayed.next_offset, snap1.next_offset);

        // inherit_log preserves history across Registry::resume (S1 -> S2).
        let resumed_sid = SessionId(302);
        inherit_log(&dir, sid, resumed_sid).unwrap();
        let (resumed_snap, _) = crate::agent_history::chat::poll_session_bounded_for(
            Some(&dir),
            Some(resumed_sid),
            Some(&stored),
            &[],
            0,
            None,
            &empty,
        );
        assert!(resumed_snap.bound);
        assert_eq!(resumed_snap.items.len(), 3);

        remove_log(&dir, sid);
        assert!(!log_path(&dir, sid).exists());
        assert!(log_path(&dir, resumed_sid).exists());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon3_latest_page_paginates_backwards_and_matches_replay() {
        let dir =
            std::env::temp_dir().join(format!("daemon3-chatlog-latest-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let bots_root = dir.join("bots");
        fs::create_dir_all(&bots_root).unwrap();

        let sid = SessionId(305);
        for i in 0..200_u64 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            append_turn_in_bots_root(&bots_root, sid, role, &format!("turn-{i:03}"), 1_000 + i)
                .unwrap();
        }
        let path = log_path(&dir, sid);
        let full_len = fs::metadata(&path).unwrap().len();
        // Append an unflushed trailing partial line; latest_page must leave it for poll.
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(br#"{"role":"user","text":"partial"#).unwrap();
        }

        let seed = resolve_bot_chat_log("cursor", sid, &path).unwrap();
        let (tail, start) = crate::agent_history::chat::latest_page(seed.clone(), None).unwrap();
        assert!(tail.bound && !tail.reset);
        assert_eq!(tail.next_offset, full_len);
        assert_eq!(tail.items.len(), MAX_CHAT_ITEMS);
        assert_eq!(tail.items.first().unwrap().text, "turn-072");
        assert_eq!(tail.items.last().unwrap().text, "turn-199");
        assert_eq!(tail.items.last().unwrap().at, "1199");
        assert!(start > 0);

        let replayed =
            crate::agent_history::chat::replay_page(seed.clone(), start, tail.next_offset).unwrap();
        assert_eq!(replayed.items, tail.items);

        let (earlier, earlier_start) =
            crate::agent_history::chat::latest_page(seed.clone(), Some(start)).unwrap();
        assert_eq!(earlier_start, 0);
        assert_eq!(earlier.next_offset, start);
        assert_eq!(earlier.items.len(), 72);
        assert_eq!(earlier.items.first().unwrap().text, "turn-000");
        assert_eq!(earlier.items.last().unwrap().text, "turn-071");

        let replayed_earlier =
            crate::agent_history::chat::replay_page(seed, earlier_start, earlier.next_offset)
                .unwrap();
        assert_eq!(replayed_earlier.items, earlier.items);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon17_invalid_utf8_timestamps_leading_images_and_rotation() {
        let dir = std::env::temp_dir().join(format!("daemon17-chatlog-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let bots_root = dir.join("bots");
        fs::create_dir_all(bots_root.join(CHAT_LOGS_DIR)).unwrap();

        // 1. Corrupt invalid UTF-8 line must not wedge poll_bot_chat_log or latest_bot_chat_log_page.
        let sid = SessionId(401);
        let path = log_path(&dir, sid);
        let mut raw = Vec::new();
        raw.extend_from_slice(
            br#"{"role":"user","text":"@'/tmp/My Shot.png' inspect this","ts":1700000001000}"#,
        );
        raw.push(b'\n');
        raw.extend_from_slice(&[0xff, 0xfe, b'{', b'b', b'a', b'd', b'\n']);
        raw.extend_from_slice(br#"{"role":"assistant","text":"looks good","ts":0}"#);
        raw.push(b'\n');
        fs::write(&path, &raw).unwrap();

        let synth = synthetic_session_id(sid);
        let polled = poll_bot_chat_log("cursor", &synth, &path, 0, None).unwrap();
        assert!(polled.bound && !polled.reset);
        assert_eq!(polled.next_offset, raw.len() as u64);
        assert_eq!(polled.items.len(), 2);
        assert_eq!(polled.items[0].kind, ChatItemKind::User);
        assert_eq!(polled.items[0].text, "inspect this");
        assert_eq!(polled.items[0].file_path, "/tmp/My Shot.png");
        assert_eq!(polled.items[0].at, "1700000001000");
        assert_eq!(polled.items[1].kind, ChatItemKind::Assistant);
        assert_eq!(polled.items[1].text, "looks good");
        assert!(polled.items[1].at.is_empty());

        let (latest, start) = latest_bot_chat_log_page("cursor", &synth, &path, None).unwrap();
        assert_eq!(start, 0);
        assert_eq!(latest.items, polled.items);

        // 2. Atomic rotation trims to newest ~half on a newline boundary and preserves new turns.
        let rot_sid = SessionId(402);
        let max_bytes = 1024_u64;
        let keep_bytes = 512_u64;
        for i in 0..40_u64 {
            append_turn_in_bots_root_with_limits(
                &bots_root,
                rot_sid,
                "user",
                &format!("rot-msg-{i:03}-{}", "x".repeat(40)),
                2_000 + i,
                max_bytes,
                keep_bytes,
            )
            .unwrap();
        }
        let rot_path = log_path(&dir, rot_sid);
        let rot_len = fs::metadata(&rot_path).unwrap().len();
        assert!(
            rot_len <= max_bytes,
            "rotated log must stay within cap: {rot_len}"
        );
        let rot_snap =
            poll_bot_chat_log("cursor", &synthetic_session_id(rot_sid), &rot_path, 0, None)
                .unwrap();
        assert!(!rot_snap.items.is_empty());
        assert!(
            rot_snap
                .items
                .last()
                .unwrap()
                .text
                .starts_with("rot-msg-039-"),
            "newest turn must never be dropped: {:?}",
            rot_snap.items.last()
        );
        assert!(
            !rot_snap
                .items
                .first()
                .unwrap()
                .text
                .starts_with("rot-msg-000-"),
            "oldest turns should have been trimmed"
        );

        // 3. inherit_log trims oversized source logs to newest ~keep_bytes on a newline boundary.
        let inherited_sid = SessionId(403);
        inherit_log_with_limits(&dir, rot_sid, inherited_sid, rot_len - 1, 256).unwrap();
        let inh_path = log_path(&dir, inherited_sid);
        assert!(inh_path.exists());
        assert!(fs::metadata(&inh_path).unwrap().len() <= 256);
        let inh_snap = poll_bot_chat_log(
            "cursor",
            &synthetic_session_id(inherited_sid),
            &inh_path,
            0,
            None,
        )
        .unwrap();
        assert!(
            inh_snap
                .items
                .last()
                .unwrap()
                .text
                .starts_with("rot-msg-039-"),
            "inherited trimmed log must retain newest turn"
        );

        fs::remove_dir_all(&dir).ok();
    }
}
