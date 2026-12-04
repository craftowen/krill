//! Conversation fork-from-response and turn rewind primitives (Orca parity).
//!
//! - Claude JSONL fork: copies and truncates a transcript through the requested turn/message UUID
//!   into a new UUID conversation file in the same Claude project directory, preserving a valid
//!   `parentUuid` chain with symlink-safe atomic `0600` writes.
//! - Generic fork: builds a clean truncated conversation handoff summary through the requested
//!   turn for providers without native JSONL UUID cloning (Codex, Agy, `OpenCode`, Pi, Bot chats).
//! - Turn rewind: safely backs up and truncates Claude JSONL (or bot chat logs) in place, or
//!   produces a clean rewound handoff snapshot for opaque stores, and records rewind metadata.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::agent_history::{ChatItem, ChatItemKind};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum transcript size accepted for fork/rewind in-memory processing (64 MiB).
const MAX_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum byte length of a generated generic handoff context block.
const MAX_HANDOFF_BYTES: usize = 16 * 1024;
/// Per-message character cap inside a generic fork/rewind handoff summary.
const MAX_HANDOFF_MSG_CHARS: usize = 2_000;

/// Result of forking a Claude JSONL transcript into a new UUID conversation file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClaudeForkResult {
    pub forked_path: PathBuf,
    pub forked_conversation_id: String,
    pub retained_turns: u32,
    pub kept_records: usize,
    pub through_uuid: Option<String>,
}

/// Result of building a generic conversation fork handoff context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GenericForkResult {
    pub forked_conversation_id: String,
    pub handoff_text: String,
    pub handoff_path: Option<PathBuf>,
    pub retained_turns: u32,
}

/// Persisted metadata recorded after a conversation rewind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RewindMetadata {
    pub session_id: String,
    pub agent: String,
    pub source_path: String,
    pub backup_path: Option<String>,
    pub turn_index: u32,
    pub message_id: Option<String>,
    pub retained_turns: u32,
    pub rewound_at_ms: u64,
    pub through_uuid: Option<String>,
}

/// Result of rewinding a conversation transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RewindResult {
    pub retained_turns: u32,
    pub backup_path: Option<PathBuf>,
    pub metadata_path: Option<PathBuf>,
    pub through_uuid: Option<String>,
}

/// Generates a random RFC 4122 UUID v4 string using OS entropy.
pub(crate) fn generate_uuid_v4() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("system RNG failed"))?;
    let [
        b0,
        b1,
        b2,
        b3,
        b4,
        b5,
        mut b6,
        b7,
        mut b8,
        b9,
        b10,
        b11,
        b12,
        b13,
        b14,
        b15,
    ] = bytes;
    b6 = (b6 & 0x0f) | 0x40;
    b8 = (b8 & 0x3f) | 0x80;
    Ok(format!(
        "{b0:02x}{b1:02x}{b2:02x}{b3:02x}-{b4:02x}{b5:02x}-{b6:02x}{b7:02x}-{b8:02x}{b9:02x}-{b10:02x}{b11:02x}{b12:02x}{b13:02x}{b14:02x}{b15:02x}"
    ))
}

/// Validates a UUID v4 / standard hyphenated UUID string (hex digits, 8-4-4-4-12).
pub(crate) fn is_valid_uuid(id: &str) -> bool {
    let mut parts = id.split('-');
    [8usize, 4, 4, 4, 12].into_iter().all(|len| {
        parts
            .next()
            .is_some_and(|p| p.len() == len && p.bytes().all(|b| b.is_ascii_hexdigit()))
    }) && parts.next().is_none()
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn sanitize_filename_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(96)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "session".to_owned()
    } else {
        cleaned
    }
}

fn ensure_regular_non_symlink(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript path must be a regular non-symlink file",
        ));
    }
    if let Some(parent) = path.parent() {
        let pmeta = fs::symlink_metadata(parent)?;
        if pmeta.file_type().is_symlink() || !pmeta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "transcript parent must be a real directory",
            ));
        }
    }
    Ok(())
}

fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "destination directory must not be a symlink",
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

fn read_regular_bounded(path: &Path) -> io::Result<Vec<u8>> {
    ensure_regular_non_symlink(path)?;
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_TRANSCRIPT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "transcript exceeds maximum fork/rewind size",
        ));
    }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_TRANSCRIPT_BYTES.saturating_add(1))
        .read_to_end(&mut buf)?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > MAX_TRANSCRIPT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "transcript grew past size limit while reading",
        ));
    }
    Ok(buf)
}

/// Atomically writes `bytes` to `target` with `0o600` permissions on Unix, rejecting symlinks.
pub(crate) fn write_file_atomic_0600(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    let pmeta = fs::symlink_metadata(parent)?;
    if pmeta.file_type().is_symlink() || !pmeta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target parent must be a real directory",
        ));
    }
    if let Ok(existing) = fs::symlink_metadata(target)
        && (existing.file_type().is_symlink() || !existing.file_type().is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink or non-file target",
        ));
    }

    let suffix = generate_uuid_v4()?;
    let tmp_path = parent.join(format!(".krill-tmp-{suffix}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let write_res = (|| -> io::Result<()> {
        let mut tmp_file = opts.open(&tmp_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        fs::remove_file(&tmp_path).ok();
        return Err(err);
    }

    #[cfg(windows)]
    {
        // On Windows `fs::rename` does not overwrite an existing file in older runtimes.
        if fs::rename(&tmp_path, target).is_err() {
            if let Ok(meta) = fs::symlink_metadata(target)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_file()
            {
                fs::remove_file(target).ok();
            }
            if let Err(err) = fs::rename(&tmp_path, target) {
                fs::remove_file(&tmp_path).ok();
                return Err(err);
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if let Err(err) = fs::rename(&tmp_path, target) {
            fs::remove_file(&tmp_path).ok();
            return Err(err);
        }
        Ok(())
    }
}

/// Returns `true` when a Claude JSONL record opens a user-visible conversation turn
/// (matching [`super::chat::is_claude_user_turn_record`]: excluding meta records, sidechains,
/// compact summaries, pure `tool_result` replies, injected runtime context blocks, and empty text).
fn is_claude_user_turn_opener(v: &Value) -> bool {
    super::chat::is_claude_user_turn_record(v)
}

/// Collects every `tool_use_id` referenced by a `tool_result` block inside `records`.
fn collect_matched_tool_result_ids(records: &[(Value, Option<u32>)]) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for (val, _) in records {
        let msg = val.get("message").unwrap_or(val);
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            if block
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("tool_result"))
                && let Some(id) = block
                    .get("tool_use_id")
                    .or_else(|| block.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                ids.insert(id.to_owned());
            }
        }
    }
    ids
}

/// Strips `tool_use` blocks from an assistant record whose `id` has no matching `tool_result` in
/// `matched_tool_results`. Returns `true` when stripping leaves the record's `content` empty so
/// the caller should drop the record altogether.
fn strip_unmatched_tool_use_blocks(
    record: &mut Value,
    matched_tool_results: &BTreeSet<String>,
) -> bool {
    let msg = if record.get("message").and_then(Value::as_object).is_some() {
        record.get_mut("message")
    } else {
        Some(record)
    };
    let Some(blocks) = msg
        .and_then(|m| m.get_mut("content"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let orig_len = blocks.len();
    blocks.retain(|block| {
        if !block
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("tool_use"))
        {
            return true;
        }
        block
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty() && matched_tool_results.contains(id))
    });
    blocks.len() != orig_len && blocks.is_empty()
}

fn claude_record_matches_id(v: &Value, message_id: &str) -> bool {
    if message_id.is_empty() {
        return false;
    }
    if v.get("uuid").and_then(Value::as_str) == Some(message_id) {
        return true;
    }
    if v.get("message")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        == Some(message_id)
    {
        return true;
    }
    false
}

struct TruncatedClaude {
    jsonl_bytes: Vec<u8>,
    retained_turns: u32,
    kept_records: usize,
    through_uuid: Option<String>,
}

fn truncate_claude_jsonl_bytes(
    raw: &[u8],
    turn_index: u32,
    message_id: Option<&str>,
    new_session_id: Option<&str>,
) -> io::Result<TruncatedClaude> {
    let mut parsed: Vec<(Value, Option<u32>)> = Vec::new();
    let mut current_turn: Option<u32> = None;

    for raw_line in raw.split(|&b| b == b'\n') {
        let trimmed = raw_line
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .and_then(|start| {
                raw_line
                    .iter()
                    .rposition(|b| !b.is_ascii_whitespace())
                    .and_then(|end| raw_line.get(start..=end))
            })
            .unwrap_or(&[]);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<Value>(trimmed) else {
            continue;
        };
        if is_claude_user_turn_opener(&val) {
            current_turn = Some(match current_turn {
                None => 0,
                Some(t) => t.saturating_add(1),
            });
        }
        parsed.push((val, current_turn));
    }

    if parsed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Claude transcript contains no valid JSONL records",
        ));
    }

    let msg_id = message_id.map(str::trim).filter(|s| !s.is_empty());
    let cut_len = if let Some(id) = msg_id {
        let Some(last_match) = parsed
            .iter()
            .rposition(|(v, _)| claude_record_matches_id(v, id))
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("message_id not found in Claude transcript: {id}"),
            ));
        };
        last_match.saturating_add(1)
    } else {
        if let Some(max_turn) = current_turn {
            if turn_index > max_turn {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("turn_index {turn_index} out of range (max {max_turn})"),
                ));
            }
        } else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Claude transcript contains no user turns to rewind or fork",
            ));
        }
        // Keep preamble (turn == None) plus all records belonging to turns 0..=turn_index.
        let mut count = 0usize;
        for (_, turn) in &parsed {
            match turn {
                None => count = count.saturating_add(1),
                Some(t) if *t <= turn_index => count = count.saturating_add(1),
                Some(_) => break,
            }
        }
        count
    };

    let kept_slice = parsed.get(..cut_len).unwrap_or(&[]);
    let matched_tool_results = collect_matched_tool_result_ids(kept_slice);
    let mut kept_records: Vec<Value> = kept_slice.iter().map(|(v, _)| v.clone()).collect();
    let mut keep_flags = vec![true; kept_records.len()];
    // Strip trailing dangling assistant `tool_use` blocks that have no matching `tool_result`
    // in `kept_slice` so `claude --resume` never fails with an API HTTP 400.
    for idx in (0..kept_records.len()).rev() {
        let Some(rec) = kept_records.get_mut(idx) else {
            continue;
        };
        let rec_type = rec
            .get("type")
            .or_else(|| rec.get("role"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if rec_type == "user" {
            break;
        }
        if rec_type == "assistant"
            && strip_unmatched_tool_use_blocks(rec, &matched_tool_results)
            && let Some(flag) = keep_flags.get_mut(idx)
        {
            *flag = false;
        }
    }
    let filtered_records: Vec<Value> = kept_records
        .into_iter()
        .zip(keep_flags)
        .filter_map(|(rec, keep)| keep.then_some(rec))
        .collect();
    if filtered_records.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Claude transcript truncation left no valid records",
        ));
    }

    let kept_count = filtered_records.len();
    let mut kept_uuids: BTreeSet<String> = BTreeSet::new();
    let mut last_uuid: Option<String> = None;
    let mut retained_turns: u32 = 0;
    let mut out = Vec::with_capacity(
        raw.len()
            .min(usize::try_from(MAX_TRANSCRIPT_BYTES).unwrap_or(usize::MAX)),
    );

    for mut record in filtered_records {
        if is_claude_user_turn_opener(&record) {
            retained_turns = retained_turns.saturating_add(1);
        }
        if let Some(obj) = record.as_object_mut() {
            if let Some(sid) = new_session_id
                && (obj.contains_key("sessionId")
                    || matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("user" | "assistant" | "system" | "progress")
                    ))
            {
                obj.insert("sessionId".to_owned(), Value::String(sid.to_owned()));
            }
            if let Some(parent) = obj.get("parentUuid").and_then(Value::as_str)
                && !parent.is_empty()
                && !kept_uuids.contains(parent)
            {
                let repaired = match &last_uuid {
                    Some(prev) => Value::String(prev.clone()),
                    None => Value::Null,
                };
                obj.insert("parentUuid".to_owned(), repaired);
            }
            if let Some(uuid) = obj
                .get("uuid")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let owned = uuid.to_owned();
                kept_uuids.insert(owned.clone());
                last_uuid = Some(owned);
            }
        }
        let serialized = serde_json::to_vec(&record).map_err(io::Error::other)?;
        out.extend_from_slice(&serialized);
        out.push(b'\n');
    }

    Ok(TruncatedClaude {
        jsonl_bytes: out,
        retained_turns,
        kept_records: kept_count,
        through_uuid: last_uuid,
    })
}

/// Forks a Claude JSONL conversation transcript up to and including `turn_index` (or `message_id`)
/// into a new UUID JSONL file in the same project directory.
pub(crate) fn fork_claude_jsonl(
    source_path: &Path,
    turn_index: u32,
    message_id: Option<&str>,
    explicit_new_uuid: Option<&str>,
) -> io::Result<ClaudeForkResult> {
    let raw = read_regular_bounded(source_path)?;
    let parent = source_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Claude transcript has no parent directory",
        )
    })?;
    let new_uuid = match explicit_new_uuid {
        Some(id) if is_valid_uuid(id) => id.to_owned(),
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "explicit fork UUID is invalid",
            ));
        }
        None => generate_uuid_v4()?,
    };
    let truncated = truncate_claude_jsonl_bytes(&raw, turn_index, message_id, Some(&new_uuid))?;
    let forked_path = parent.join(format!("{new_uuid}.jsonl"));
    write_file_atomic_0600(&forked_path, &truncated.jsonl_bytes)?;
    Ok(ClaudeForkResult {
        forked_path,
        forked_conversation_id: new_uuid,
        retained_turns: truncated.retained_turns,
        kept_records: truncated.kept_records,
        through_uuid: truncated.through_uuid,
    })
}

/// Validates that a Claude JSONL transcript exists, is a bounded regular non-symlink file, and
/// contains the target `message_id` or `turn_index` without modifying disk.
pub(crate) fn validate_claude_rewind(
    source_path: &Path,
    turn_index: u32,
    message_id: Option<&str>,
) -> io::Result<()> {
    let raw = read_regular_bounded(source_path)?;
    if source_path.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Claude transcript has no parent directory",
        ));
    }
    let _ = truncate_claude_jsonl_bytes(&raw, turn_index, message_id, None)?;
    Ok(())
}

/// Safely backs up and rewinds a Claude JSONL transcript in place up to `turn_index` (or `message_id`),
/// recording rewind metadata under `<state_dir>/rewinds/` when `state_dir` is available.
pub(crate) fn rewind_claude_jsonl(
    source_path: &Path,
    state_dir: Option<&Path>,
    session_id: &str,
    turn_index: u32,
    message_id: Option<&str>,
) -> io::Result<RewindResult> {
    let raw = read_regular_bounded(source_path)?;
    let parent = source_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Claude transcript has no parent directory",
        )
    })?;
    let truncated = truncate_claude_jsonl_bytes(&raw, turn_index, message_id, None)?;
    let now_ms = now_epoch_ms();
    let stem = source_path.file_name().map_or_else(
        || "transcript.jsonl".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let backup_path = parent.join(format!("{stem}.rewind-{now_ms}.bak"));
    write_file_atomic_0600(&backup_path, &raw)?;
    write_file_atomic_0600(source_path, &truncated.jsonl_bytes)?;

    let metadata = RewindMetadata {
        session_id: session_id.to_owned(),
        agent: "claude".to_owned(),
        source_path: source_path.to_string_lossy().into_owned(),
        backup_path: Some(backup_path.to_string_lossy().into_owned()),
        turn_index,
        message_id: message_id.map(str::to_owned),
        retained_turns: truncated.retained_turns,
        rewound_at_ms: now_ms,
        through_uuid: truncated.through_uuid.clone(),
    };
    let metadata_path = write_rewind_metadata(state_dir, session_id, &metadata)?;
    Ok(RewindResult {
        retained_turns: truncated.retained_turns,
        backup_path: Some(backup_path),
        metadata_path,
        through_uuid: truncated.through_uuid,
    })
}

fn bot_log_record_matches_id(v: &Value, message_id: &str) -> bool {
    if message_id.is_empty() {
        return false;
    }
    v.get("uuid").and_then(Value::as_str) == Some(message_id)
        || v.get("id").and_then(Value::as_str) == Some(message_id)
        || v.get("message")
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            == Some(message_id)
}

fn truncate_bot_chat_log_bytes(
    raw: &[u8],
    turn_index: u32,
    message_id: Option<&str>,
) -> io::Result<(Vec<Vec<u8>>, u32)> {
    let mut parsed: Vec<(Vec<u8>, Value, bool, Option<u32>)> = Vec::new();
    let mut current_turn: Option<u32> = None;

    for raw_line in raw.split(|&b| b == b'\n') {
        let trimmed = raw_line
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .and_then(|start| {
                raw_line
                    .iter()
                    .rposition(|b| !b.is_ascii_whitespace())
                    .and_then(|end| raw_line.get(start..=end))
            })
            .unwrap_or(&[]);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<Value>(trimmed) else {
            continue;
        };
        let is_user = val
            .get("kind")
            .or_else(|| val.get("role"))
            .and_then(Value::as_str)
            .is_some_and(|k| k.eq_ignore_ascii_case("user"));
        if is_user {
            current_turn = Some(match current_turn {
                None => 0,
                Some(t) => t.saturating_add(1),
            });
        }
        parsed.push((trimmed.to_vec(), val, is_user, current_turn));
    }

    if parsed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bot chat log contains no valid JSONL records",
        ));
    }

    let msg_id = message_id.map(str::trim).filter(|s| !s.is_empty());
    let cut_len = if let Some(id) = msg_id {
        if let Some(raw_idx) = id.strip_prefix("idx:") {
            let idx = raw_idx.parse::<usize>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("invalid idx message_id for bot chat log: {id}"),
                )
            })?;
            if idx >= parsed.len() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("message_id index out of range in bot chat log: {id}"),
                ));
            }
            idx.saturating_add(1)
        } else {
            let Some(last_match) = parsed
                .iter()
                .rposition(|(_, val, _, _)| bot_log_record_matches_id(val, id))
            else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("message_id not found in bot chat log: {id}"),
                ));
            };
            last_match.saturating_add(1)
        }
    } else {
        let Some(max_turn) = current_turn else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "bot chat log contains no user turns to rewind",
            ));
        };
        if turn_index > max_turn {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("turn_index {turn_index} out of range (max {max_turn})"),
            ));
        }
        let mut count = 0usize;
        for (_, _, _, turn) in &parsed {
            match turn {
                None => count = count.saturating_add(1),
                Some(t) if *t <= turn_index => count = count.saturating_add(1),
                Some(_) => break,
            }
        }
        count
    };

    let kept_slice = parsed.get(..cut_len).unwrap_or(&[]);
    let mut kept_lines = Vec::with_capacity(kept_slice.len());
    let mut retained_turns = 0u32;
    for (line, _, is_user, _) in kept_slice {
        if *is_user {
            retained_turns = retained_turns.saturating_add(1);
        }
        kept_lines.push(line.clone());
    }
    Ok((kept_lines, retained_turns))
}

/// Validates that a daemon-managed bot chat log can be rewound to `turn_index` / `message_id`
/// without modifying disk.
pub(crate) fn validate_bot_chat_log_rewind(
    source_path: &Path,
    turn_index: u32,
    message_id: Option<&str>,
) -> io::Result<()> {
    let raw = read_regular_bounded(source_path)?;
    if source_path.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bot chat log has no parent directory",
        ));
    }
    let _ = truncate_bot_chat_log_bytes(&raw, turn_index, message_id)?;
    Ok(())
}

/// Safely backs up and rewinds a daemon-managed bot chat JSONL log in place up to `turn_index`
/// (or `message_id`).
pub(crate) fn rewind_bot_chat_log(
    source_path: &Path,
    state_dir: Option<&Path>,
    session_id: &str,
    turn_index: u32,
    message_id: Option<&str>,
) -> io::Result<RewindResult> {
    let raw = read_regular_bounded(source_path)?;
    let parent = source_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "bot chat log has no parent directory",
        )
    })?;
    let (kept_lines, retained_turns) = truncate_bot_chat_log_bytes(&raw, turn_index, message_id)?;

    let now_ms = now_epoch_ms();
    let stem = source_path.file_name().map_or_else(
        || "chat.jsonl".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let backup_path = parent.join(format!("{stem}.rewind-{now_ms}.bak"));
    write_file_atomic_0600(&backup_path, &raw)?;

    let mut out = Vec::new();
    for line in &kept_lines {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    write_file_atomic_0600(source_path, &out)?;

    let metadata = RewindMetadata {
        session_id: session_id.to_owned(),
        agent: "bot".to_owned(),
        source_path: source_path.to_string_lossy().into_owned(),
        backup_path: Some(backup_path.to_string_lossy().into_owned()),
        turn_index,
        message_id: message_id.map(str::to_owned),
        retained_turns,
        rewound_at_ms: now_ms,
        through_uuid: None,
    };
    let metadata_path = write_rewind_metadata(state_dir, session_id, &metadata)?;
    Ok(RewindResult {
        retained_turns,
        backup_path: Some(backup_path),
        metadata_path,
        through_uuid: None,
    })
}

/// Truncates a normalized `ChatItem` sequence through `turn_index` (or `message_id`) and formats
/// a clean handoff summary for providers without native JSONL UUID cloning.
pub(crate) fn build_generic_fork_handoff(
    agent: &str,
    items: &[ChatItem],
    turn_index: u32,
    message_id: Option<&str>,
    state_dir: Option<&Path>,
) -> io::Result<GenericForkResult> {
    let (handoff_text, retained_turns) =
        format_truncated_handoff(agent, items, turn_index, message_id)?;
    let forked_conversation_id = format!("fork-{}", generate_uuid_v4()?);
    let handoff_path = if let Some(dir) = state_dir {
        let handoffs_dir = dir.join("fork-handoffs");
        ensure_dir_0700(&handoffs_dir)?;
        let path = handoffs_dir.join(format!(
            "{}.md",
            sanitize_filename_component(&forked_conversation_id)
        ));
        write_file_atomic_0600(&path, handoff_text.as_bytes())?;
        Some(path)
    } else {
        None
    };
    Ok(GenericForkResult {
        forked_conversation_id,
        handoff_text,
        handoff_path,
        retained_turns,
    })
}

fn write_rewind_metadata(
    state_dir: Option<&Path>,
    session_id: &str,
    metadata: &RewindMetadata,
) -> io::Result<Option<PathBuf>> {
    let Some(dir) = state_dir else {
        return Ok(None);
    };
    let rewinds_dir = dir.join("rewinds");
    ensure_dir_0700(&rewinds_dir)?;
    let path = rewinds_dir.join(format!("{}.json", sanitize_filename_component(session_id)));
    let bytes = serde_json::to_vec_pretty(metadata).map_err(io::Error::other)?;
    write_file_atomic_0600(&path, &bytes)?;
    Ok(Some(path))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut out = String::new();
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
        count = count.saturating_add(1);
    }
    out
}

fn format_truncated_handoff(
    agent: &str,
    items: &[ChatItem],
    turn_index: u32,
    message_id: Option<&str>,
) -> io::Result<(String, u32)> {
    let msg_id = message_id.map(str::trim).filter(|s| !s.is_empty());
    let explicit_cut = if let Some(id) = msg_id {
        if let Some(raw_idx) = id.strip_prefix("idx:") {
            let idx = raw_idx.parse::<usize>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("invalid idx message_id in conversation history: {id}"),
                )
            })?;
            if idx >= items.len() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("message_id index out of range in conversation history: {id}"),
                ));
            }
            Some(idx.saturating_add(1))
        } else {
            let Some(pos) = items
                .iter()
                .rposition(|item| !item.tool_id.is_empty() && item.tool_id == id)
            else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("message_id not found in conversation history: {id}"),
                ));
            };
            Some(pos.saturating_add(1))
        }
    } else {
        None
    };

    let total_turns: u32 = items
        .iter()
        .filter(|item| item.kind == ChatItemKind::User)
        .fold(0u32, |acc, _| acc.saturating_add(1));
    if explicit_cut.is_none() {
        if total_turns == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "conversation history contains no user turns to fork",
            ));
        }
        if turn_index >= total_turns {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "turn_index {turn_index} out of range (max {})",
                    total_turns.saturating_sub(1)
                ),
            ));
        }
    }

    let mut kept: Vec<&ChatItem> = Vec::new();
    let mut current_turn: Option<u32> = None;
    let mut retained_turns: u32 = 0;

    let slice = explicit_cut.and_then(|n| items.get(..n)).unwrap_or(items);
    for item in slice {
        if item.kind == ChatItemKind::User {
            let next = match current_turn {
                None => 0,
                Some(t) => t.saturating_add(1),
            };
            if explicit_cut.is_none() && next > turn_index {
                break;
            }
            current_turn = Some(next);
            retained_turns = retained_turns.saturating_add(1);
        }
        if matches!(item.kind, ChatItemKind::User | ChatItemKind::Assistant)
            && !item.text.trim().is_empty()
        {
            kept.push(item);
        }
    }

    let mut body =
        format!("[Forked conversation context ({agent}), retained {retained_turns} turn(s)]\n");
    for item in kept {
        let role = match item.kind {
            ChatItemKind::User => "User",
            ChatItemKind::Assistant => "Assistant",
            _ => continue,
        };
        let chunk = format!(
            "\n{role}:\n{}\n",
            truncate_chars(&item.text, MAX_HANDOFF_MSG_CHARS)
        );
        if body.len().saturating_add(chunk.len()) > MAX_HANDOFF_BYTES {
            body.push_str("\n[...truncated for handoff size limit...]\n");
            break;
        }
        body.push_str(&chunk);
    }
    Ok((body, retained_turns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(prefix: &str) -> Self {
            let unique = generate_uuid_v4().unwrap();
            let path = std::env::temp_dir().join(format!("krill-{prefix}-{unique}"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn sample_claude_jsonl() -> String {
        let lines = [
            json!({
                "type": "file-history-snapshot",
                "messageId": "snap-0",
                "snapshot": {}
            }),
            json!({
                "type": "user",
                "uuid": "u-1",
                "parentUuid": null,
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "First question"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-1",
                "parentUuid": "u-1",
                "sessionId": "orig-sid",
                "message": {"id": "msg-a1", "role": "assistant", "content": [{"type": "text", "text": "First answer"}]}
            }),
            json!({
                "type": "user",
                "uuid": "u-2",
                "parentUuid": "a-1",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "Second question"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-2a",
                "parentUuid": "u-2",
                "sessionId": "orig-sid",
                "message": {"id": "msg-a2", "role": "assistant", "content": [{"type": "tool_use", "id": "tu-1", "name": "Read", "input": {}}]}
            }),
            json!({
                "type": "user",
                "uuid": "tr-2",
                "parentUuid": "a-2a",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu-1", "content": "file contents"}]}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-2b",
                "parentUuid": "tr-2",
                "sessionId": "orig-sid",
                "message": {"id": "msg-a2b", "role": "assistant", "content": [{"type": "text", "text": "Second answer"}]}
            }),
            json!({
                "type": "user",
                "uuid": "u-3",
                "parentUuid": "a-2b",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "Third question"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-3",
                "parentUuid": "u-3",
                "sessionId": "orig-sid",
                "message": {"id": "msg-a3", "role": "assistant", "content": [{"type": "text", "text": "Third answer"}]}
            }),
        ];
        let mut out = String::new();
        for l in lines {
            out.push_str(&l.to_string());
            out.push('\n');
        }
        out
    }

    #[test]
    fn claude_jsonl_fork_truncates_at_turn_and_preserves_parent_uuid_chain() {
        let dir = TestDir::new("fork-claude");
        let src = dir.path().join("orig-sid.jsonl");
        fs::write(&src, sample_claude_jsonl()).unwrap();

        // Fork at turn 1 (0-indexed: includes turn 0 and turn 1 including tool_result + a-2b, excludes turn 2 u-3/a-3).
        let res = fork_claude_jsonl(&src, 1, None, None).unwrap();
        assert!(is_valid_uuid(&res.forked_conversation_id));
        assert_eq!(res.retained_turns, 2);
        assert_eq!(res.kept_records, 7);
        assert_eq!(res.through_uuid.as_deref(), Some("a-2b"));
        assert!(res.forked_path.is_file());
        assert_eq!(res.forked_path.parent(), Some(dir.path()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&res.forked_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let forked_text = fs::read_to_string(&res.forked_path).unwrap();
        let records: Vec<Value> = forked_text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(records.len(), 7);

        let mut seen = BTreeSet::new();
        for rec in &records {
            if let Some(sid) = rec.get("sessionId").and_then(Value::as_str) {
                assert_eq!(sid, res.forked_conversation_id);
            }
            if let Some(parent) = rec.get("parentUuid").and_then(Value::as_str) {
                assert!(
                    seen.contains(parent),
                    "dangling parentUuid {parent} not in kept chain"
                );
            }
            if let Some(u) = rec.get("uuid").and_then(Value::as_str) {
                seen.insert(u.to_owned());
            }
        }
        assert!(!seen.contains("u-3"));
        assert!(!seen.contains("a-3"));
    }

    #[test]
    fn claude_jsonl_fork_by_message_id_and_orphan_parent_repair() {
        let dir = TestDir::new("fork-claude");
        let src = dir.path().join("orphan.jsonl");
        let lines = [
            json!({
                "type": "user",
                "uuid": "u-1",
                "parentUuid": "missing-deleted-parent",
                "sessionId": "old",
                "message": {"role": "user", "content": "Hello"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-1",
                "parentUuid": "missing-intermediate",
                "sessionId": "old",
                "message": {"id": "m-1", "role": "assistant", "content": [{"type": "text", "text": "Hi"}]}
            }),
            json!({
                "type": "user",
                "uuid": "u-2",
                "parentUuid": "a-1",
                "sessionId": "old",
                "message": {"role": "user", "content": "Next"}
            }),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&src, body).unwrap();

        let res = fork_claude_jsonl(&src, 99, Some("m-1"), None).unwrap();
        assert_eq!(res.kept_records, 2);
        assert_eq!(res.retained_turns, 1);
        let text = fs::read_to_string(&res.forked_path).unwrap();
        let recs: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // First record had missing parent -> repaired to null.
        assert_eq!(recs.first().unwrap().get("parentUuid"), Some(&Value::Null));
        // Second record had missing intermediate parent -> repaired to "u-1".
        assert_eq!(
            recs.get(1)
                .unwrap()
                .get("parentUuid")
                .and_then(Value::as_str),
            Some("u-1")
        );
    }

    #[test]
    fn claude_jsonl_rewind_backs_up_original_truncates_and_records_metadata() {
        let dir = TestDir::new("fork-claude");
        let state = TestDir::new("fork-state");
        let src = dir.path().join("orig-sid.jsonl");
        let original = sample_claude_jsonl();
        fs::write(&src, &original).unwrap();

        let res = rewind_claude_jsonl(&src, Some(state.path()), "orig-sid", 0, None).unwrap();
        assert_eq!(res.retained_turns, 1);
        assert_eq!(res.through_uuid.as_deref(), Some("a-1"));

        // Backup contains exact original bytes.
        let backup = res.backup_path.as_ref().unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), original);

        // Source file now only retains turn 0 (snapshot + u-1 + a-1 = 3 lines).
        let rewound_lines: Vec<Value> = fs::read_to_string(&src)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rewound_lines.len(), 3);
        assert_eq!(
            rewound_lines
                .last()
                .unwrap()
                .get("uuid")
                .and_then(Value::as_str),
            Some("a-1")
        );

        // Metadata JSON recorded cleanly.
        let meta_path = res.metadata_path.as_ref().unwrap();
        let meta: RewindMetadata =
            serde_json::from_str(&fs::read_to_string(meta_path).unwrap()).unwrap();
        assert_eq!(meta.retained_turns, 1);
        assert_eq!(meta.turn_index, 0);
        assert_eq!(meta.through_uuid.as_deref(), Some("a-1"));
    }

    #[cfg(unix)]
    #[test]
    fn claude_fork_and_rewind_reject_symlinks() {
        let dir = TestDir::new("fork-claude");
        let real = dir.path().join("real.jsonl");
        fs::write(&real, sample_claude_jsonl()).unwrap();
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(fork_claude_jsonl(&link, 0, None, None).is_err());
        assert!(rewind_claude_jsonl(&link, None, "orig-sid", 0, None).is_err());
    }

    #[test]
    fn generic_fork_handoff_truncates_through_target_turn() {
        let state = TestDir::new("fork-state");
        let items = vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "Turn 0 prompt".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Turn 0 reply".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::User,
                text: "Turn 1 prompt".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Turn 1 reply".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::User,
                text: "Turn 2 prompt".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Turn 2 reply".into(),
                ..Default::default()
            },
        ];

        let fork =
            build_generic_fork_handoff("codex", &items, 1, None, Some(state.path())).unwrap();
        assert_eq!(fork.retained_turns, 2);
        assert!(fork.handoff_text.contains("Turn 0 prompt"));
        assert!(fork.handoff_text.contains("Turn 1 reply"));
        assert!(!fork.handoff_text.contains("Turn 2 prompt"));
        assert!(fork.handoff_path.as_ref().unwrap().is_file());
    }

    #[test]
    fn missing_message_id_returns_not_found_without_falling_back_to_turn_index() {
        let dir = TestDir::new("fork-missing-id");
        let src = dir.path().join("orig-sid.jsonl");
        let original = sample_claude_jsonl();
        fs::write(&src, &original).unwrap();

        let fork_err = fork_claude_jsonl(&src, 0, Some("does-not-exist"), None).unwrap_err();
        assert_eq!(fork_err.kind(), io::ErrorKind::NotFound);

        let validate_err = validate_claude_rewind(&src, 0, Some("does-not-exist")).unwrap_err();
        assert_eq!(validate_err.kind(), io::ErrorKind::NotFound);

        let rewind_err =
            rewind_claude_jsonl(&src, None, "orig-sid", 0, Some("does-not-exist")).unwrap_err();
        assert_eq!(rewind_err.kind(), io::ErrorKind::NotFound);
        // Transcript must remain untouched on error.
        assert_eq!(fs::read_to_string(&src).unwrap(), original);

        // Out-of-range turn_index also returns NotFound.
        let range_err = validate_claude_rewind(&src, 99, None).unwrap_err();
        assert_eq!(range_err.kind(), io::ErrorKind::NotFound);

        // Generic handoff rejects unknown message_id without silent fallback.
        let items = vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: "Hello".into(),
                ..Default::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: "World".into(),
                ..Default::default()
            },
        ];
        let generic_err =
            build_generic_fork_handoff("codex", &items, 0, Some("missing-id"), None).unwrap_err();
        assert_eq!(generic_err.kind(), io::ErrorKind::NotFound);

        let generic_idx_err =
            build_generic_fork_handoff("codex", &items, 0, Some("idx:99"), None).unwrap_err();
        assert_eq!(generic_idx_err.kind(), io::ErrorKind::NotFound);

        // Bot chat log rejects unknown message_id without silent fallback.
        let bot_log = dir.path().join("bot.jsonl");
        fs::write(
            &bot_log,
            "{\"role\":\"user\",\"text\":\"hi\",\"ts\":1}\n{\"role\":\"assistant\",\"text\":\"ok\",\"ts\":2}\n",
        )
        .unwrap();
        let bot_err = rewind_bot_chat_log(&bot_log, None, "krill-bot-log-1", 0, Some("missing-id"))
            .unwrap_err();
        assert_eq!(bot_err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn claude_fork_and_rewind_ignore_injected_user_context_for_turn_index() {
        let dir = TestDir::new("fork-injected");
        let src = dir.path().join("orig-sid.jsonl");
        let lines = [
            json!({
                "type": "user",
                "uuid": "inj-1",
                "parentUuid": null,
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "<local-command-caveat>Caveat: local command</local-command-caveat>"}
            }),
            json!({
                "type": "user",
                "uuid": "inj-2",
                "parentUuid": "inj-1",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "<command-name>/status</command-name>"}
            }),
            json!({
                "type": "user",
                "uuid": "inj-3",
                "parentUuid": "inj-2",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "<local-command-stdout>OK</local-command-stdout>"}
            }),
            json!({
                "type": "user",
                "uuid": "inj-4",
                "parentUuid": "inj-3",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "<system-reminder>internal policy</system-reminder>"}
            }),
            json!({
                "type": "user",
                "uuid": "u-1",
                "parentUuid": "inj-4",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "Real turn 0 question"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-1",
                "parentUuid": "u-1",
                "sessionId": "orig-sid",
                "message": {"id": "msg-a1", "role": "assistant", "content": [{"type": "text", "text": "Real turn 0 answer"}]}
            }),
            json!({
                "type": "user",
                "uuid": "inj-5",
                "parentUuid": "a-1",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": [{"type": "text", "text": "<system-reminder>only injected</system-reminder>"}]}
            }),
            json!({
                "type": "user",
                "uuid": "u-2",
                "parentUuid": "inj-5",
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "Real turn 1 question"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-2",
                "parentUuid": "u-2",
                "sessionId": "orig-sid",
                "message": {"id": "msg-a2", "role": "assistant", "content": [{"type": "text", "text": "Real turn 1 answer"}]}
            }),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&src, body).unwrap();

        // Turn 0 must land on real user turn u-1 (through a-1 + mid-turn inj-5), NOT inj-1.
        let fork0 = fork_claude_jsonl(&src, 0, None, None).unwrap();
        assert_eq!(fork0.retained_turns, 1);
        let text0 = fs::read_to_string(&fork0.forked_path).unwrap();
        assert!(text0.contains("Real turn 0 question"));
        assert!(text0.contains("Real turn 0 answer"));
        assert!(!text0.contains("Real turn 1 question"));

        // Turn 1 includes both real turns.
        let fork1 = fork_claude_jsonl(&src, 1, None, None).unwrap();
        assert_eq!(fork1.retained_turns, 2);
        assert_eq!(fork1.through_uuid.as_deref(), Some("a-2"));

        // Turn 2 is out of range (only 2 real user turns exist).
        let err = validate_claude_rewind(&src, 2, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn claude_truncate_strips_trailing_unmatched_tool_use_blocks() {
        let dir = TestDir::new("fork-tool-use");

        // Case 1: truncating at message_id `a-2a` whose content is ONLY an unmatched `tool_use`
        // drops `a-2a` completely and updates `through_uuid` to `u-2`.
        let src1 = dir.path().join("only-tool.jsonl");
        fs::write(&src1, sample_claude_jsonl()).unwrap();
        let res1 = fork_claude_jsonl(&src1, 1, Some("a-2a"), None).unwrap();
        assert_eq!(res1.through_uuid.as_deref(), Some("u-2"));
        assert_eq!(res1.retained_turns, 2);
        let recs1: Vec<Value> = fs::read_to_string(&res1.forked_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(recs1.len(), res1.kept_records);
        assert_eq!(
            recs1
                .last()
                .and_then(|v| v.get("uuid"))
                .and_then(Value::as_str),
            Some("u-2")
        );
        assert!(
            !fs::read_to_string(&res1.forked_path)
                .unwrap()
                .contains("\"tool_use\""),
            "unmatched trailing tool_use must be stripped"
        );

        // Case 2: assistant record has BOTH text and an unmatched `tool_use` at the end of a turn;
        // the `tool_use` block is stripped while the text block and `a-1` UUID are preserved.
        let src2 = dir.path().join("mixed-tool.jsonl");
        let lines = [
            json!({
                "type": "user",
                "uuid": "u-1",
                "parentUuid": null,
                "sessionId": "orig-sid",
                "message": {"role": "user", "content": "Inspect Cargo.toml"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-1",
                "parentUuid": "u-1",
                "sessionId": "orig-sid",
                "message": {
                    "id": "msg-a1",
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "Checking Cargo.toml now."},
                        {"type": "tool_use", "id": "tu-dangling", "name": "Read", "input": {"path": "Cargo.toml"}}
                    ]
                }
            }),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&src2, body).unwrap();

        let res2 = fork_claude_jsonl(&src2, 0, None, None).unwrap();
        assert_eq!(res2.kept_records, 2);
        assert_eq!(res2.through_uuid.as_deref(), Some("a-1"));
        let recs2: Vec<Value> = fs::read_to_string(&res2.forked_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let last_blocks = recs2
            .last()
            .and_then(|v| v.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(last_blocks.len(), 1);
        assert_eq!(
            last_blocks
                .first()
                .and_then(|b| b.get("type"))
                .and_then(Value::as_str),
            Some("text")
        );
        assert_eq!(
            last_blocks
                .first()
                .and_then(|b| b.get("text"))
                .and_then(Value::as_str),
            Some("Checking Cargo.toml now.")
        );
    }
}
