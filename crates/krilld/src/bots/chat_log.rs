//! Daemon-managed persistent chat turn log fallback for bot runtimes without native
//! `VaultAgent` transcript parsers (`cursor`, `grok`, `omp`, `gemini`, `openclaude`, custom CLIs)
//! (`DAEMON-3`).
//!
//! Each session writes newline-delimited JSON records to `<state_dir>/bots/chat-logs/<sid>.jsonl`
//! (mode `0600`, symlink-guarded). `agent_history::chat` consults this log whenever a session's
//! runtime has no native `VaultAgent` parser so Chat View resolves `bound: true` with persisted
//! user/assistant turns across tab re-entry, session resume, and daemon restart.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Seek as _, SeekFrom, Write as _};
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

/// Appends a single `"user"` or `"assistant"` turn into `<bots_root>/chat-logs/<sid>.jsonl`.
pub fn append_turn_in_bots_root(
    bots_root: &Path,
    session_id: SessionId,
    role: &str,
    raw_text: &str,
    timestamp_ms: u64,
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
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= MAX_BOT_CHAT_LOG_BYTES
    {
        return Ok(());
    }
    let record = BotChatLogRecord {
        role: role.to_owned(),
        text: bounded_utf8(cleaned, MAX_RECORD_TEXT_BYTES),
        ts: timestamp_ms,
    };
    let mut line = serde_json::to_vec(&record).map_err(io::Error::other)?;
    line.push(b'\n');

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
    let bytes = fs::read(&src)?;
    if bytes.len() as u64 > MAX_BOT_CHAT_LOG_BYTES {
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
        return Some(ChatPollSnapshot {
            agent: agent_s,
            session_id: sid_s,
            transcript_path: tp_s,
            next_offset: 0,
            reset: true,
            bound: true,
            items: Vec::new(),
            context_usage: None,
        });
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = BufReader::new(file);
    let mut pos = offset;
    let mut items: Vec<ChatItem> = Vec::new();
    let mut bytes_read = 0_u64;
    let mut wire_bytes = 0_usize;
    let mut line = String::new();

    while pos < effective_limit && bytes_read < MAX_POLL_BYTES && items.len() < MAX_CHAT_ITEMS {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let n_u64 = u64::try_from(n).unwrap_or(u64::MAX);
        // Only consume complete newline-terminated lines (avoid splitting a concurrent append).
        if !line.ends_with('\n') && end_offset.is_none() {
            break;
        }
        if pos.saturating_add(n_u64) > effective_limit {
            break;
        }
        if let Ok(rec) = serde_json::from_str::<BotChatLogRecord>(line.trim()) {
            let kind = match rec.role.as_str() {
                "user" => Some(ChatItemKind::User),
                "assistant" => Some(ChatItemKind::Assistant),
                _ => None,
            };
            if let Some(kind) = kind {
                let text = bounded_utf8(rec.text.trim(), MAX_CHAT_TEXT);
                if !text.is_empty() {
                    let est = text.len().saturating_add(64);
                    if !items.is_empty() && wire_bytes.saturating_add(est) > MAX_CHAT_RESPONSE_BYTES
                    {
                        break;
                    }
                    wire_bytes = wire_bytes.saturating_add(est);
                    items.push(ChatItem {
                        kind,
                        text,
                        ..ChatItem::default()
                    });
                }
            }
        }
        pos = pos.saturating_add(n_u64);
        bytes_read = bytes_read.saturating_add(n_u64);
    }

    Some(ChatPollSnapshot {
        agent: agent_s,
        session_id: sid_s,
        transcript_path: tp_s,
        next_offset: pos,
        reset: false,
        bound: true,
        items,
        context_usage: None,
    })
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
}
