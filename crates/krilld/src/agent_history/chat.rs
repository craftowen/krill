//! Zero-State 증분 트랜스크립트 리더(OWE-945 / MK-242).
//!
//! 상주 DB나 워커 스레드 없이 요청 시 `offset` 바이트부터 트랜스크립트 파일을 읽어
//! 5대 에이전트(`claude`·`codex`·`agy`·`opencode`·`pi`)의 대화를 단일 `ChatItem` 스키마
//! (`User`·`Assistant`·`Reasoning`·`ToolCall`·`ToolResult`·`Question`·`Permission`)로 정규화한다.

#[cfg(test)]
mod opaque_replay_tests;

use crate::session::lock;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use krill_proto::agent_history::{
    ChatItem, ChatItemKind, ChatPollSnapshot, ChatQuestionOption, ContextUsageSnapshot,
    MAX_CHAT_ITEMS, MAX_CHAT_TEXT, MAX_QUESTION_OPTIONS, MAX_TEXT, VaultAgent, is_claude_mem_cwd,
    is_claude_mem_project_dir,
};
use serde_json::Value;

use crate::agent::control::StoredLaunch;

use super::vault::{
    VaultRoots, agy_candidate_dirs, collect_roots, extract_agy_user_request,
    extract_agy_workspace_from_record, is_injected_user_context, msys_or_cygwin_to_windows,
    normalize_path, opencode_candidate_bases, pi_file_matches_id, pi_session_dirs,
    strip_injected_user_blocks, strip_windows_verbatim,
};

/// Daemon-internal per-item stable origin locator returned alongside [`ChatPollSnapshot`]
/// without modifying `krill-proto` wire types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatItemOrigin {
    /// Immutable display ID (`"{record_byte_offset}:{sub_index}"` for JSONL files,
    /// `"{seq}"` for SQLite bot chat journal rows).
    pub(crate) id: String,
    /// Exact byte/cursor boundary of this item's start so `bound_chat_page_value` can advance
    /// `page_start` accurately when front items are drained for frame size budget.
    pub(crate) start_offset: u64,
}

/// 폴링 1회당 읽는 최대 바이트(512 KiB).
const MAX_POLL_BYTES: u64 = 512 * 1024;
const MAX_SKIP_BYTES: u64 = 64 * 1024 * 1024;
/// Cumulative serialized byte budget for one `ChatPollSnapshot` page, staying well below
/// `krill_proto::ipc::MAX_FRAME` (1 MiB) so large histories paginate instead of hitting `EMSGSIZE`.
const MAX_CHAT_RESPONSE_BYTES: usize = 512 * 1024;

pub(crate) fn estimated_chat_item_wire_bytes(item: &ChatItem) -> usize {
    let options_bytes: usize = item
        .options
        .iter()
        .map(|opt| opt.label.len() + opt.description.len() + 16)
        .sum();
    // JSON workflow envelopes escape quotes/backslashes/newlines (+1) and control chars (+5).
    // Counting escape expansion keeps escaped payloads safely under ipc::MAX_FRAME (1 MiB)
    // without inflating plain-text items above the 48-byte base overhead.
    let json_escape_extra: usize = item
        .text
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' => 1,
            0x00..=0x1f => 5,
            _ => 0,
        })
        .sum();
    let translated_bytes = item.translated_text.as_deref().map_or(0, |t| {
        let extra: usize = t
            .bytes()
            .map(|b| match b {
                b'"' | b'\\' | b'\n' | b'\r' | b'\t' => 1,
                0x00..=0x1f => 5,
                _ => 0,
            })
            .sum();
        t.len() + extra + 24
    });
    item.text.len()
        + json_escape_extra
        + translated_bytes
        + item.title.len()
        + item.tool_name.len()
        + item.tool_id.len()
        + item.file_path.len()
        + options_bytes
        + 48
}

/// Applies non-blocking Korean thinking translations to `ChatItemKind::Reasoning` entries.
pub(crate) fn apply_reasoning_translations(
    translator: &crate::thinking_translate::ThinkingTranslator,
    session_id: Option<krill_proto::SessionId>,
    items: &mut [ChatItem],
) -> bool {
    translator.enrich_chat_items(session_id, items)
}

fn cap_single_record_items(items: &mut Vec<ChatItem>, max_bytes: usize) -> usize {
    let mut used = 0usize;
    let mut keep = 0usize;
    for item in items.iter() {
        let size = estimated_chat_item_wire_bytes(item);
        if keep > 0 && used.saturating_add(size) > max_bytes {
            break;
        }
        used = used.saturating_add(size);
        keep += 1;
    }
    items.truncate(keep);
    used
}
// OpenCode JSON end fingerprints and SQLite proof tokens fit JS-safe integers.
// Tokens are opaque: only byte/raw-row cursors have numeric ordering.
const OPENCODE_END: u64 = 1 << 52;

const SCAN_DEADLINE: Duration = if cfg!(test) {
    Duration::from_secs(10)
} else {
    Duration::from_millis(100)
};

/// Global per-resolution work budget shared by recursive directory walks.
struct ScanBudget {
    remaining: usize,
    deadline: Instant,
    exhausted: bool,
}
impl ScanBudget {
    fn new() -> Self {
        Self {
            remaining: 2048,
            deadline: Instant::now() + SCAN_DEADLINE,
            exhausted: false,
        }
    }
    fn take(&mut self) -> bool {
        if self.remaining == 0 || Instant::now() >= self.deadline {
            self.exhausted = true;
            return false;
        }
        self.remaining -= 1;
        true
    }
}

fn read_json_bounded(path: &Path, remaining: &mut u64) -> std::io::Result<Value> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(std::io::Error::other("chat JSON must be a regular file"));
    }
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > *remaining {
        *remaining = 0;
        return Err(std::io::Error::other("chat JSON byte budget exceeded"));
    }
    let mut bytes = Vec::new();
    file.take(len.saturating_add(1).min(remaining.saturating_add(1)))
        .read_to_end(&mut bytes)?;
    let read = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    *remaining = remaining.saturating_sub(read);
    if read > len {
        return Err(std::io::Error::other("chat JSON changed while reading"));
    }
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

#[cfg(test)]
pub(crate) fn poll_session_in(
    roots: &VaultRoots,
    stored: Option<&StoredLaunch>,
    fallback_cwd: &[u8],
    offset: u64,
) -> ChatPollSnapshot {
    let empty_claimed = (BTreeSet::new(), BTreeSet::new());
    poll_session_in_bounded(roots, stored, fallback_cwd, offset, None, &empty_claimed).0
}

/// Resolves a session's transcript identity (`agent`, `session_id`, `transcript_path`, `bound`)
/// without reading or parsing 512 KiB of transcript content from offset 0, consulting the
/// daemon-managed bot chat turn log (`<state_dir>/bots/chat-logs/<sid>.jsonl`, `DAEMON-3`)
/// when `stored` has no native `VaultAgent`.
pub(crate) fn resolve_session_bounded_for(
    state_dir: Option<&Path>,
    krill_session_id: Option<krill_proto::SessionId>,
    stored: Option<&StoredLaunch>,
    fallback_cwd: &[u8],
    min_birth_secs: Option<u64>,
    claimed: &(BTreeSet<String>, BTreeSet<PathBuf>),
) -> (ChatPollSnapshot, Option<(PathBuf, String)>) {
    let fallback_log = |agent_label: &str| {
        let dir = state_dir?;
        let sid = krill_session_id?;
        let path = crate::bots::chat_log::log_path(dir, sid);
        crate::bots::chat_log::resolve_bot_chat_log(agent_label, sid, &path)
    };
    let Some(stored) = stored else {
        if let Some(snap) = fallback_log("") {
            return (snap, None);
        }
        return (ChatPollSnapshot::default(), None);
    };
    let Some(agent) = agent_for_session(stored) else {
        if let Some(snap) = fallback_log(&stored.profile) {
            return (snap, None);
        }
        return (
            ChatPollSnapshot {
                agent: bounded(&stored.profile, MAX_TEXT),
                ..ChatPollSnapshot::default()
            },
            None,
        );
    };
    if let Some((path, session_id)) = resolve_direct_bound_transcript(agent, stored) {
        let snapshot = ChatPollSnapshot {
            agent: bounded(agent.profile(), MAX_TEXT),
            session_id: bounded(&session_id, MAX_TEXT),
            transcript_path: bounded(&path.to_string_lossy(), MAX_TEXT),
            next_offset: 0,
            reset: false,
            bound: true,
            items: Vec::new(),
            context_usage: None,
        };
        return (snapshot, Some((path, session_id)));
    }
    let roots = collect_roots(state_dir);
    let cwd_bytes = if stored.cwd.is_empty() {
        fallback_cwd
    } else {
        stored.cwd.as_slice()
    };
    let cwd_str = String::from_utf8_lossy(cwd_bytes);
    let filter = CwdFallbackFilter {
        min_birth_secs,
        claimed_ids: &claimed.0,
        claimed_paths: &claimed.1,
    };
    let resolved = resolve_transcript(&roots, agent, stored, &cwd_str, &filter);
    let Some((path, session_id)) = resolved else {
        return (
            ChatPollSnapshot {
                agent: bounded(agent.profile(), MAX_TEXT),
                session_id: bounded(stored.session_id.as_deref().unwrap_or(""), MAX_TEXT),
                transcript_path: bounded(stored.transcript_path.as_deref().unwrap_or(""), MAX_TEXT),
                next_offset: 0,
                reset: false,
                bound: false,
                items: Vec::new(),
                context_usage: None,
            },
            None,
        );
    };
    let snapshot = ChatPollSnapshot {
        agent: bounded(agent.profile(), MAX_TEXT),
        session_id: bounded(&session_id, MAX_TEXT),
        transcript_path: bounded(&path.to_string_lossy(), MAX_TEXT),
        next_offset: 0,
        reset: false,
        bound: true,
        items: Vec::new(),
        context_usage: None,
    };
    (snapshot, Some((path, session_id)))
}

/// 세션의 `StoredLaunch`, 시작 시각 하한(`min_birth_secs`), 다른 세션이 이미 점유한 트랜스크립트(`claimed`)를
/// 바탕으로 트랜스크립트를 증분 폴링하고, 해석된 `(path, session_id)`도 함께 반환한다.
/// 네이티브 `VaultAgent`가 없는 봇 런타임(`cursor`, `grok`, `omp`, `gemini`, `openclaude`)은
/// 데몬 관리 봇 채팅 턴 로그(`<state_dir>/bots/chat-logs/<sid>.jsonl`, `DAEMON-3`)를 폴백으로 읽는다.
#[cfg(test)]
pub(crate) fn poll_session_bounded_for(
    state_dir: Option<&Path>,
    krill_session_id: Option<krill_proto::SessionId>,
    stored: Option<&StoredLaunch>,
    fallback_cwd: &[u8],
    offset: u64,
    min_birth_secs: Option<u64>,
    claimed: &(BTreeSet<String>, BTreeSet<PathBuf>),
) -> (ChatPollSnapshot, Option<(PathBuf, String)>) {
    let (snap, _, resolved) = poll_session_bounded_for_with_origins(
        state_dir,
        krill_session_id,
        stored,
        fallback_cwd,
        offset,
        min_birth_secs,
        claimed,
    );
    (snap, resolved)
}

pub(crate) fn poll_session_bounded_for_with_origins(
    state_dir: Option<&Path>,
    krill_session_id: Option<krill_proto::SessionId>,
    stored: Option<&StoredLaunch>,
    fallback_cwd: &[u8],
    offset: u64,
    min_birth_secs: Option<u64>,
    claimed: &(BTreeSet<String>, BTreeSet<PathBuf>),
) -> (
    ChatPollSnapshot,
    Vec<ChatItemOrigin>,
    Option<(PathBuf, String)>,
) {
    let needs_fallback = stored.is_none_or(|s| agent_for_session(s).is_none());
    if needs_fallback && let (Some(dir), Some(sid)) = (state_dir, krill_session_id) {
        let agent_label = stored.map_or("", |s| s.profile.as_str());
        let path = crate::bots::chat_log::log_path(dir, sid);
        let synthetic_sid = crate::bots::chat_log::synthetic_session_id(sid);
        if let Some((snap, origins)) = crate::bots::chat_log::poll_bot_chat_log_with_origins(
            agent_label,
            &synthetic_sid,
            &path,
            offset,
            None,
        ) {
            return (snap, origins, None);
        }
    }
    if let Some(stored) = stored
        && let Some(agent) = agent_for_session(stored)
        && let Some((path, session_id)) = resolve_direct_bound_transcript(agent, stored)
    {
        let (snapshot, origins) =
            poll_transcript_file_until_with_origins(agent, &session_id, &path, offset, None);
        return (snapshot, origins, Some((path, session_id)));
    }
    let roots = collect_roots(state_dir);
    poll_session_in_bounded_with_origins(
        &roots,
        stored,
        fallback_cwd,
        offset,
        min_birth_secs,
        claimed,
    )
}

#[cfg(test)]
pub(crate) fn poll_session_in_bounded(
    roots: &VaultRoots,
    stored: Option<&StoredLaunch>,
    fallback_cwd: &[u8],
    offset: u64,
    min_birth_secs: Option<u64>,
    claimed: &(BTreeSet<String>, BTreeSet<PathBuf>),
) -> (ChatPollSnapshot, Option<(PathBuf, String)>) {
    let (snap, _, resolved) = poll_session_in_bounded_with_origins(
        roots,
        stored,
        fallback_cwd,
        offset,
        min_birth_secs,
        claimed,
    );
    (snap, resolved)
}

pub(crate) fn poll_session_in_bounded_with_origins(
    roots: &VaultRoots,
    stored: Option<&StoredLaunch>,
    fallback_cwd: &[u8],
    offset: u64,
    min_birth_secs: Option<u64>,
    claimed: &(BTreeSet<String>, BTreeSet<PathBuf>),
) -> (
    ChatPollSnapshot,
    Vec<ChatItemOrigin>,
    Option<(PathBuf, String)>,
) {
    let Some(stored) = stored else {
        return (ChatPollSnapshot::default(), Vec::new(), None);
    };
    let Some(agent) = agent_for_session(stored) else {
        return (
            ChatPollSnapshot {
                agent: bounded(&stored.profile, MAX_TEXT),
                reset: offset > 0,
                ..ChatPollSnapshot::default()
            },
            Vec::new(),
            None,
        );
    };
    let cwd_bytes = if stored.cwd.is_empty() {
        fallback_cwd
    } else {
        stored.cwd.as_slice()
    };
    let cwd_str = String::from_utf8_lossy(cwd_bytes);
    let filter = CwdFallbackFilter {
        min_birth_secs,
        claimed_ids: &claimed.0,
        claimed_paths: &claimed.1,
    };
    let (resolved, budget_exhausted) =
        resolve_transcript_with_status(roots, agent, stored, &cwd_str, &filter);
    let Some((path, session_id)) = resolved else {
        // Reserve `reset: true` for an authoritative rebind to a new `session_id` whose file
        // has not been written yet (`transcript_path: None` and clean scan). Transient misses
        // (existing `transcript_path` mid-rename, `ScanBudget` timeout, or CWD-only miss)
        // preserve the caller's offset with `reset: false`.
        let rebound_without_file = !budget_exhausted
            && offset > 0
            && stored.transcript_path.is_none()
            && stored
                .session_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        return (
            ChatPollSnapshot {
                agent: bounded(agent.profile(), MAX_TEXT),
                session_id: bounded(stored.session_id.as_deref().unwrap_or(""), MAX_TEXT),
                transcript_path: bounded(stored.transcript_path.as_deref().unwrap_or(""), MAX_TEXT),
                next_offset: if rebound_without_file { 0 } else { offset },
                reset: rebound_without_file,
                bound: false,
                items: Vec::new(),
                context_usage: None,
            },
            Vec::new(),
            None,
        );
    };
    let (snapshot, origins) =
        poll_transcript_file_until_with_origins(agent, &session_id, &path, offset, None);
    (snapshot, origins, Some((path, session_id)))
}

fn parse_agent_profile(profile: &str) -> Option<VaultAgent> {
    if let Some(agent) = VaultAgent::parse(profile) {
        return Some(agent);
    }
    let tail = profile
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    let stem = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|ext| {
            let split_at = tail.len().checked_sub(ext.len()).filter(|&n| n > 0)?;
            let (head, suffix) = tail.split_at_checked(split_at)?;
            suffix.eq_ignore_ascii_case(ext).then_some(head)
        })
        .unwrap_or(tail);
    if stem.eq_ignore_ascii_case("claude-code") {
        return Some(VaultAgent::Claude);
    }
    VaultAgent::parse(stem)
}

fn agent_for_session(stored: &StoredLaunch) -> Option<VaultAgent> {
    parse_agent_profile(&stored.profile)
}

/// 트랜스크립트 파일 하나를 `offset` 바이트부터 증분 정규화해 읽는다.
#[cfg(test)]
pub(crate) fn poll_transcript_file(
    agent: VaultAgent,
    session_id: &str,
    path: &Path,
    offset: u64,
) -> ChatPollSnapshot {
    poll_transcript_file_until(agent, session_id, path, offset, None)
}

/// Replays an observed mobile page without reading records appended beyond its end.
/// The registry has already resolved the transcript; client offsets cannot select a path.
#[cfg(test)]
pub(crate) fn replay_page(
    snapshot: ChatPollSnapshot,
    offset: u64,
    end_offset: u64,
) -> std::io::Result<ChatPollSnapshot> {
    replay_page_with_origins(snapshot, offset, end_offset).map(|(snap, _)| snap)
}

pub(crate) fn replay_page_with_origins(
    snapshot: ChatPollSnapshot,
    offset: u64,
    end_offset: u64,
) -> std::io::Result<(ChatPollSnapshot, Vec<ChatItemOrigin>)> {
    if snapshot.reset || !snapshot.bound {
        return Ok((snapshot, Vec::new()));
    }
    if crate::bots::chat_log::is_bot_chat_log_session_id(&snapshot.session_id) {
        if end_offset <= offset {
            return Err(std::io::Error::other("invalid chat page boundary"));
        }
        let path = Path::new(&snapshot.transcript_path);
        return crate::bots::chat_log::poll_bot_chat_log_with_origins(
            &snapshot.agent,
            &snapshot.session_id,
            path,
            offset,
            Some(end_offset),
        )
        .ok_or_else(|| std::io::Error::other("bot chat log unavailable"));
    }
    let agent = VaultAgent::parse(&snapshot.agent)
        .ok_or_else(|| std::io::Error::other("unknown chat transcript agent"))?;
    let path = Path::new(&snapshot.transcript_path);
    let database = agent == VaultAgent::OpenCode && path.extension().is_some_and(|e| e == "db");
    // SQLite validates decoded proof positions in its read transaction. Its end
    // token may be numerically smaller than the start after an append.
    if end_offset == offset || (!database && end_offset < offset) {
        return Err(std::io::Error::other("invalid chat page boundary"));
    }
    if agent == VaultAgent::OpenCode && path.extension().is_some_and(|e| e == "json" || e == "db") {
        let snap = poll_opencode_session(
            &snapshot.agent,
            &snapshot.session_id,
            path,
            &snapshot.transcript_path,
            offset,
            Some(end_offset),
        );
        return Ok((snap, Vec::new()));
    }
    Ok(poll_transcript_file_until_with_origins(
        agent,
        &snapshot.session_id,
        path,
        offset,
        Some(end_offset),
    ))
}

struct AcceptedTailLine {
    bytes: u64,
    codex_record: Option<bool>,
    agy_media: Vec<String>,
    items: Vec<ChatItem>,
}

fn oldest_needs_boundary_partner(accepted: &[AcceptedTailLine]) -> bool {
    let Some(oldest) = accepted.iter().rev().find(|l| !l.items.is_empty()) else {
        return false;
    };
    let is_codex_event = oldest.codex_record == Some(true)
        && oldest.items.first().is_some_and(|item| {
            matches!(
                item.kind,
                ChatItemKind::User | ChatItemKind::Assistant | ChatItemKind::Reasoning
            )
        });
    let is_claude_image_only = matches!(
        oldest.items.as_slice(),
        [only] if only.kind == ChatItemKind::User && only.text.is_empty()
    );
    is_codex_event || is_claude_image_only
}

fn line_is_boundary_partner(
    accepted: &[AcceptedTailLine],
    codex_record: Option<bool>,
    line_items: &[ChatItem],
    count: usize,
    page_bytes: usize,
    line_bytes: usize,
) -> bool {
    let Some(oldest) = accepted.iter().rev().find(|l| !l.items.is_empty()) else {
        return false;
    };
    let Some(prev_last) = line_items.last() else {
        return false;
    };
    if oldest.codex_record == Some(true)
        && codex_record == Some(false)
        && let Some(first) = oldest.items.first()
        && matches!(
            first.kind,
            ChatItemKind::User | ChatItemKind::Assistant | ChatItemKind::Reasoning
        )
        && prev_last.kind == first.kind
        && prev_last.text == first.text
    {
        let merged_count = count.saturating_sub(1).saturating_add(line_items.len());
        let first_bytes = estimated_chat_item_wire_bytes(first);
        let merged_bytes = page_bytes
            .saturating_sub(first_bytes)
            .saturating_add(line_bytes);
        return merged_count <= MAX_CHAT_ITEMS
            && (count <= 1 || merged_bytes <= MAX_CHAT_RESPONSE_BYTES);
    }
    if let [only] = oldest.items.as_slice()
        && only.kind == ChatItemKind::User
        && only.text.is_empty()
        && prev_last.kind == ChatItemKind::User
    {
        let merged_count = count.saturating_sub(1).saturating_add(line_items.len());
        let only_bytes = estimated_chat_item_wire_bytes(only);
        let merged_bytes = page_bytes
            .saturating_sub(only_bytes)
            .saturating_add(line_bytes)
            .saturating_add(only.file_path.len())
            .saturating_add(1);
        return merged_count <= MAX_CHAT_ITEMS
            && (count <= 1 || merged_bytes <= MAX_CHAT_RESPONSE_BYTES);
    }
    false
}

/// A bounded tail window for mobile's first paint, or the page before its oldest row.
/// The resolved snapshot supplies the path; the client only supplies a byte boundary.
pub(crate) fn latest_page(
    snapshot: ChatPollSnapshot,
    before: Option<u64>,
) -> std::io::Result<(ChatPollSnapshot, u64)> {
    let (snap, start, _) = latest_page_with_origins(snapshot, before)?;
    Ok((snap, start))
}

pub(crate) fn latest_page_with_origins(
    snapshot: ChatPollSnapshot,
    before: Option<u64>,
) -> std::io::Result<(ChatPollSnapshot, u64, Vec<ChatItemOrigin>)> {
    if !snapshot.bound {
        return Ok((snapshot, 0, Vec::new()));
    }
    if crate::bots::chat_log::is_bot_chat_log_session_id(&snapshot.session_id) {
        let path = Path::new(&snapshot.transcript_path);
        return crate::bots::chat_log::latest_bot_chat_log_page_with_origins(
            &snapshot.agent,
            &snapshot.session_id,
            path,
            before,
        );
    }
    let agent = VaultAgent::parse(&snapshot.agent)
        .ok_or_else(|| std::io::Error::other("unknown chat transcript agent"))?;
    let path = Path::new(&snapshot.transcript_path);
    if agent == VaultAgent::OpenCode && path.extension().is_some_and(|e| e == "db") {
        let (snap, start) = latest_opencode_database(&snapshot, before)?;
        return Ok((snap, start, Vec::new()));
    }
    if agent == VaultAgent::OpenCode && path.extension().is_some_and(|e| e == "json" || e == "db") {
        let mut page = load_opencode_session(
            &snapshot.agent,
            &snapshot.session_id,
            path,
            &snapshot.transcript_path,
        );
        if !page.bound {
            return Ok((page, 0, Vec::new()));
        }
        let end = before.map_or(page.items.len(), |n| {
            usize::try_from(n)
                .unwrap_or(usize::MAX)
                .min(page.items.len())
        });
        let mut start = end;
        let mut used_bytes = 0usize;
        let mut count = 0usize;
        while start > 0 && count < MAX_CHAT_ITEMS {
            let Some(item) = page.items.get(start - 1) else {
                break;
            };
            let item_bytes = estimated_chat_item_wire_bytes(item);
            if count > 0 && used_bytes.saturating_add(item_bytes) > MAX_CHAT_RESPONSE_BYTES {
                break;
            }
            used_bytes = used_bytes.saturating_add(item_bytes);
            count += 1;
            start -= 1;
        }
        page.items = page.items.get(start..end).unwrap_or_default().to_vec();
        let origins: Vec<ChatItemOrigin> = (start..end)
            .map(|idx| {
                let off = u64::try_from(idx).unwrap_or(0);
                ChatItemOrigin {
                    id: format!("{off}:0"),
                    start_offset: off,
                }
            })
            .collect();
        if before.is_some() {
            page.next_offset = u64::try_from(end).unwrap_or(0);
        }
        return Ok((page, u64::try_from(start).unwrap_or(0), origins));
    }
    let mut file = File::open(path)?;
    let end = before.unwrap_or(u64::MAX).min(file.metadata()?.len());
    let scan_start = end.saturating_sub(MAX_POLL_BYTES);
    file.seek(SeekFrom::Start(scan_start))?;
    let mut bytes = Vec::new();
    (&mut file).take(end - scan_start).read_to_end(&mut bytes)?;
    // Drop a leading fragment and a trailing unflushed record. Never parse half a JSONL row.
    let leading = if scan_start > 0 {
        bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    } else {
        0
    };
    let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut start = scan_start + u64::try_from(complete.max(leading)).unwrap_or(0);
    // A giant final record may occupy the entire window. Find its beginning in
    // bounded chunks so the next historical request can pass it.
    if leading >= complete && scan_start > 0 {
        let floor = end.saturating_sub(MAX_SKIP_BYTES);
        let mut cursor = scan_start;
        let mut found = false;
        while cursor > floor {
            let chunk_start = cursor.saturating_sub(MAX_POLL_BYTES).max(floor);
            file.seek(SeekFrom::Start(chunk_start))?;
            let mut chunk = Vec::new();
            (&mut file)
                .take(cursor - chunk_start)
                .read_to_end(&mut chunk)?;
            if let Some(index) = chunk.iter().rposition(|b| *b == b'\n') {
                start = chunk_start + u64::try_from(index + 1).unwrap_or(0);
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
        let (page, origins) = poll_transcript_file_until_with_origins(
            agent,
            &snapshot.session_id,
            path,
            start,
            Some(end),
        );
        return Ok((page, start, origins));
    }
    let max_boundary_lookback = 16usize;
    let mut count = 0usize;
    let mut page_bytes = 0usize;
    let mut accepted: Vec<AcceptedTailLine> = Vec::new();
    let mut closing = false;
    let mut zero_lookback = 0usize;
    let mut pending_zero: Vec<AcceptedTailLine> = Vec::new();
    let mut latest_context_usage: Option<(ContextUsageSnapshot, bool)> = None;
    let mut observed_model: Option<String> = None;
    let mut max_windows = MaxModelWindows::default();
    let mut pending_nameless_usages: Vec<ContextUsageSnapshot> = Vec::new();
    let mut rev_lines = bytes
        .get(leading..complete)
        .unwrap_or_default()
        .split_inclusive(|b| *b == b'\n')
        .rev();
    for line in rev_lines.by_ref() {
        let mut line_items = Vec::new();
        let mut codex_record = None;
        let mut agy_media = Vec::new();
        let trimmed = trim_ascii_whitespace(line);
        if !trimmed.is_empty()
            && let Ok(value) = serde_json::from_slice::<Value>(trimmed)
        {
            let rec_model = extract_record_model(agent, &value);
            if observed_model.is_none() {
                observed_model.clone_from(&rec_model);
            }
            if let Some((usage, explicit_win)) = extract_context_usage_with_flag(agent, &value) {
                if !usage.model.is_empty() {
                    max_windows.observe(&usage);
                } else if !explicit_win {
                    pending_nameless_usages.push(usage.clone());
                }
                if latest_context_usage.is_none() {
                    latest_context_usage = Some((usage, explicit_win));
                }
            }
            if let Some(ref m) = rec_model
                && !pending_nameless_usages.is_empty()
            {
                for mut u in pending_nameless_usages.drain(..) {
                    fill_missing_usage_model(&mut u, Some(m));
                    max_windows.observe(&u);
                }
            }
            if agent == VaultAgent::Codex {
                codex_record = match value.get("type").and_then(Value::as_str) {
                    Some("response_item") => Some(false),
                    Some("event_msg") => Some(true),
                    _ => None,
                };
            } else if agent == VaultAgent::Agy {
                agy_media = agy_media_image_paths(&value);
            }
            parse_line_into_items(agent, &value, &mut line_items);
        }
        let line_bytes: usize = line_items.iter().map(estimated_chat_item_wire_bytes).sum();
        let line_len = u64::try_from(line.len()).unwrap_or(0);
        if closing {
            if line_items.is_empty() {
                if zero_lookback >= max_boundary_lookback {
                    break;
                }
                zero_lookback += 1;
                pending_zero.push(AcceptedTailLine {
                    bytes: line_len,
                    codex_record,
                    agy_media,
                    items: line_items,
                });
                continue;
            }
            if line_is_boundary_partner(
                &accepted,
                codex_record,
                &line_items,
                count,
                page_bytes,
                line_bytes,
            ) {
                for zero_line in pending_zero.drain(..) {
                    start = start.saturating_sub(zero_line.bytes);
                    accepted.push(zero_line);
                }
                start = start.saturating_sub(line_len);
                accepted.push(AcceptedTailLine {
                    bytes: line_len,
                    codex_record,
                    agy_media,
                    items: line_items,
                });
            }
            break;
        }
        if count > 0
            && !line_items.is_empty()
            && (count.saturating_add(line_items.len()) > MAX_CHAT_ITEMS
                || page_bytes.saturating_add(line_bytes) > MAX_CHAT_RESPONSE_BYTES)
        {
            if line_is_boundary_partner(
                &accepted,
                codex_record,
                &line_items,
                count,
                page_bytes,
                line_bytes,
            ) {
                start = start.saturating_sub(line_len);
                accepted.push(AcceptedTailLine {
                    bytes: line_len,
                    codex_record,
                    agy_media,
                    items: line_items,
                });
            }
            break;
        }
        count = count.saturating_add(line_items.len());
        page_bytes = page_bytes.saturating_add(line_bytes);
        start = start.saturating_sub(line_len);
        accepted.push(AcceptedTailLine {
            bytes: line_len,
            codex_record,
            agy_media,
            items: line_items,
        });
        if count >= MAX_CHAT_ITEMS || page_bytes >= MAX_CHAT_RESPONSE_BYTES {
            if oldest_needs_boundary_partner(&accepted) {
                closing = true;
            } else {
                break;
            }
        }
    }
    accepted.reverse();
    let mut consumed = start;
    let mut out_bytes = 0usize;
    let mut items: Vec<ChatItem> = Vec::new();
    let mut origins: Vec<ChatItemOrigin> = Vec::new();
    let mut previous_codex_record = None;
    for AcceptedTailLine {
        bytes: n_u64,
        codex_record,
        agy_media,
        items: mut line_items,
    } in accepted
    {
        let record_offset = consumed;
        let mut sub_indices: Vec<usize> = (0..line_items.len()).collect();
        // Claude names a prompt's pasted images in the next record: fold them into that prompt.
        if let [only] = line_items.as_slice()
            && only.kind == ChatItemKind::User
            && only.text.is_empty()
            && let Some(previous) = items.last_mut()
            && previous.kind == ChatItemKind::User
        {
            let paths: Vec<String> = only.file_path.lines().map(str::to_owned).collect();
            add_image_paths(previous, &paths);
            line_items.clear();
            sub_indices.clear();
        }
        if previous_codex_record
            .zip(codex_record)
            .is_some_and(|(a, b)| a != b)
            && let Some(previous) = items.last_mut()
            && let Some(current) = line_items.first()
            && matches!(
                current.kind,
                ChatItemKind::User | ChatItemKind::Assistant | ChatItemKind::Reasoning
            )
            && previous.kind == current.kind
            && previous.text == current.text
        {
            let paths: Vec<String> = current.file_path.lines().map(str::to_owned).collect();
            add_image_paths(previous, &paths);
            line_items.remove(0);
            if !sub_indices.is_empty() {
                sub_indices.remove(0);
            }
            previous_codex_record = None;
        } else if !line_items.is_empty() {
            previous_codex_record = codex_record;
        }
        let mut line_bytes: usize = line_items.iter().map(estimated_chat_item_wire_bytes).sum();
        if !line_items.is_empty()
            && !items.is_empty()
            && (items.len().saturating_add(line_items.len()) > MAX_CHAT_ITEMS
                || out_bytes.saturating_add(line_bytes) > MAX_CHAT_RESPONSE_BYTES)
        {
            break;
        }
        if items.is_empty() && line_bytes > MAX_CHAT_RESPONSE_BYTES {
            line_bytes = cap_single_record_items(&mut line_items, MAX_CHAT_RESPONSE_BYTES);
            sub_indices.truncate(line_items.len());
        }
        consumed = consumed.saturating_add(n_u64);
        out_bytes = out_bytes.saturating_add(line_bytes);
        for sub_idx in sub_indices {
            origins.push(ChatItemOrigin {
                id: format!("{record_offset}:{sub_idx}"),
                start_offset: record_offset,
            });
        }
        items.extend(line_items);
        if !agy_media.is_empty() {
            apply_agy_media_fallback(&mut items, &agy_media);
        }
        if items.len() > MAX_CHAT_ITEMS || out_bytes >= MAX_CHAT_RESPONSE_BYTES {
            break;
        }
    }
    if latest_context_usage.as_ref().is_some_and(|(_, exp)| !*exp)
        || observed_model.is_none()
        || !pending_nameless_usages.is_empty()
    {
        for line in rev_lines {
            let trimmed = trim_ascii_whitespace(line);
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(trimmed) else {
                continue;
            };
            let rec_model = extract_record_model(agent, &value);
            if observed_model.is_none() {
                observed_model.clone_from(&rec_model);
            }
            if let Some((usage, explicit_win)) = extract_context_usage_with_flag(agent, &value) {
                if !usage.model.is_empty() {
                    max_windows.observe(&usage);
                } else if !explicit_win {
                    pending_nameless_usages.push(usage);
                }
            }
            if let Some(ref m) = rec_model
                && !pending_nameless_usages.is_empty()
            {
                for mut u in pending_nameless_usages.drain(..) {
                    fill_missing_usage_model(&mut u, Some(m));
                    max_windows.observe(&u);
                }
            }
            if observed_model.is_some()
                && pending_nameless_usages.is_empty()
                && latest_context_usage.as_ref().is_none_or(|(_, exp)| *exp)
            {
                break;
            }
        }
    }
    for mut u in pending_nameless_usages {
        fill_missing_usage_model(&mut u, observed_model.as_deref());
        max_windows.observe(&u);
    }
    let latest_context_usage = latest_context_usage.map(|(mut usage, explicit_win)| {
        fill_missing_usage_model(&mut usage, observed_model.as_deref());
        max_windows.observe(&usage);
        max_windows.apply_if_inferred(&mut usage, explicit_win);
        usage
    });
    let page = ChatPollSnapshot {
        agent: bounded(agent.profile(), MAX_TEXT),
        session_id: bounded(&snapshot.session_id, MAX_TEXT),
        transcript_path: bounded(&path.to_string_lossy(), MAX_TEXT),
        next_offset: consumed,
        reset: false,
        bound: true,
        items,
        context_usage: latest_context_usage,
    };
    Ok((page, start, origins))
}

#[cfg(test)]
fn poll_transcript_file_until(
    agent: VaultAgent,
    session_id: &str,
    path: &Path,
    offset: u64,
    end_offset: Option<u64>,
) -> ChatPollSnapshot {
    poll_transcript_file_until_with_origins(agent, session_id, path, offset, end_offset).0
}

fn poll_transcript_file_until_with_origins(
    agent: VaultAgent,
    session_id: &str,
    path: &Path,
    offset: u64,
    end_offset: Option<u64>,
) -> (ChatPollSnapshot, Vec<ChatItemOrigin>) {
    let path_str = bounded(&path.to_string_lossy(), MAX_TEXT);
    let agent_str = bounded(agent.profile(), MAX_TEXT);
    let sid_str = bounded(session_id, MAX_TEXT);

    if agent == VaultAgent::OpenCode && path.extension().is_some_and(|e| e == "json" || e == "db") {
        let snap = poll_opencode_session(&agent_str, &sid_str, path, &path_str, offset, end_offset);
        return (snap, Vec::new());
    }

    let Ok(meta) = fs::metadata(path) else {
        return (
            ChatPollSnapshot {
                agent: agent_str,
                session_id: sid_str,
                transcript_path: path_str,
                next_offset: offset,
                reset: false,
                bound: false,
                items: Vec::new(),
                context_usage: None,
            },
            Vec::new(),
        );
    };
    let meta_len = meta.len();
    let (pre_start, pre_reset) = if offset > meta_len {
        (0, true)
    } else {
        (offset, false)
    };
    let pre_readable = end_offset.map_or(meta_len.saturating_sub(pre_start), |end| {
        end.min(meta_len).saturating_sub(pre_start)
    });
    if pre_readable == 0 {
        return (
            ChatPollSnapshot {
                agent: agent_str,
                session_id: sid_str,
                transcript_path: path_str,
                next_offset: pre_start,
                reset: pre_reset,
                bound: true,
                items: Vec::new(),
                context_usage: None,
            },
            Vec::new(),
        );
    }

    let Ok(mut file) = File::open(path) else {
        return (
            ChatPollSnapshot {
                agent: agent_str,
                session_id: sid_str,
                transcript_path: path_str,
                next_offset: offset,
                reset: false,
                bound: false,
                items: Vec::new(),
                context_usage: None,
            },
            Vec::new(),
        );
    };
    let file_len = file.metadata().map_or(meta_len, |m| m.len());
    let (start_offset, reset) = if offset > file_len {
        (0, true)
    } else {
        (offset, false)
    };
    if file.seek(SeekFrom::Start(start_offset)).is_err() {
        return (
            ChatPollSnapshot {
                agent: agent_str,
                session_id: sid_str,
                transcript_path: path_str,
                next_offset: start_offset,
                reset,
                bound: true,
                items: Vec::new(),
                context_usage: None,
            },
            Vec::new(),
        );
    }

    // Limit the underlying reader itself so even read-ahead and oversized-line scanning
    // cannot cross a historical page's observed end. Ordinary polling keeps its byte cap.
    let readable = end_offset.map_or(u64::MAX, |end| end.saturating_sub(start_offset));
    let mut reader = BufReader::with_capacity(8192, file.take(readable));
    let mut line = Vec::new();
    let mut consumed = start_offset;
    let mut batch_bytes = 0_u64;
    let mut page_bytes = 0_usize;
    let mut items: Vec<ChatItem> = Vec::new();
    let mut origins: Vec<ChatItemOrigin> = Vec::new();
    let mut previous_codex_record = None;
    let mut latest_context_usage: Option<(ContextUsageSnapshot, bool)> = None;
    let mut observed_model: Option<String> = None;
    let mut max_windows = MaxModelWindows::default();
    let max_line = usize::try_from(MAX_POLL_BYTES).unwrap_or(512 * 1024);

    while batch_bytes < MAX_POLL_BYTES {
        line.clear();
        let record_offset = consumed;
        let n = match (&mut reader)
            .take(MAX_POLL_BYTES)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut n_u64 = u64::try_from(n).unwrap_or(0);
        if line.last() == Some(&b'\n') {
            batch_bytes = batch_bytes.saturating_add(n_u64);
        } else {
            if n < max_line {
                // 에이전트가 아직 줄바꿈 전까지 flush 중인 부분 줄이면 오프셋을 전진하지 않는다.
                break;
            }
            // 단일 JSONL 줄이 512 KiB(MAX_POLL_BYTES)를 초과한 경우:
            // 8 KiB 고정 버퍼로 줄 끝(`\n`)까지 스캔해 오프셋 고착(무한 루프)을 방지한다.
            // 대부분은 붙여 넣은 스크린샷의 base64라, 그것만 걸러 낸 나머지가 상한 안이면 그대로 읽는다.
            let mut filter = InlineImageFilter::default();
            let mut reduced = Vec::new();
            filter.feed(&line, &mut reduced, max_line);
            let mut skipped = n_u64;
            let mut found_newline = false;
            while skipped < MAX_SKIP_BYTES {
                let buf = match reader.fill_buf() {
                    Ok([]) | Err(_) => break,
                    Ok(b) => b,
                };
                let newline = buf.iter().position(|&b| b == b'\n');
                let step = newline.map_or(buf.len(), |pos| pos + 1);
                filter.feed(buf.get(..step).unwrap_or(buf), &mut reduced, max_line);
                reader.consume(step);
                skipped = skipped.saturating_add(u64::try_from(step).unwrap_or(0));
                if newline.is_some() {
                    found_newline = true;
                    break;
                }
            }
            if !found_newline {
                // 거대 줄조차 아직 `\n`이 디스크에 기록되지 않았으면 다음 폴링에서 다시 읽는다.
                break;
            }
            if !items.is_empty() && items.len() >= MAX_CHAT_ITEMS {
                break;
            }
            if filter.overflow {
                consumed = consumed.saturating_add(skipped);
                batch_bytes = batch_bytes.saturating_add(64 * 1024);
                items.push(ChatItem {
                    kind: ChatItemKind::ToolResult,
                    text: "Skipped oversized entry".into(),
                    ..Default::default()
                });
                origins.push(ChatItemOrigin {
                    id: format!("{record_offset}:0"),
                    start_offset: record_offset,
                });
                if items.len() >= MAX_CHAT_ITEMS {
                    break;
                }
                continue;
            }
            // Charge the batch what is parsed, not the dropped image bytes, so the meta record
            // naming this prompt's images usually lands in the same poll and folds in.
            // ponytail: a batch can still end between the two; that prompt then shows its images
            // as a separate bubble.
            batch_bytes = batch_bytes.saturating_add(u64::try_from(reduced.len()).unwrap_or(0));
            line = reduced;
            n_u64 = skipped;
        }
        let trimmed = trim_ascii_whitespace(&line);
        if trimmed.is_empty() {
            consumed = consumed.saturating_add(n_u64);
            continue;
        }
        let Ok(val) = serde_json::from_slice::<Value>(trimmed) else {
            consumed = consumed.saturating_add(n_u64);
            continue;
        };
        if let Some(model) = extract_record_model(agent, &val) {
            observed_model = Some(model);
        }
        if let Some((mut usage, explicit_win)) = extract_context_usage_with_flag(agent, &val) {
            fill_missing_usage_model(&mut usage, observed_model.as_deref());
            max_windows.observe(&usage);
            max_windows.apply_if_inferred(&mut usage, explicit_win);
            latest_context_usage = Some((usage, explicit_win));
        }
        let codex_record = if agent == VaultAgent::Codex {
            match val.get("type").and_then(Value::as_str) {
                Some("response_item") => Some(false),
                Some("event_msg") => Some(true),
                _ => None,
            }
        } else {
            None
        };
        let mut line_items = Vec::new();
        parse_line_into_items(agent, &val, &mut line_items);
        let mut sub_indices: Vec<usize> = (0..line_items.len()).collect();
        let agy_media = if agent == VaultAgent::Agy {
            agy_media_image_paths(&val)
        } else {
            Vec::new()
        };
        // Claude names a prompt's pasted images in the next record: fold them into that prompt.
        if let [only] = line_items.as_slice()
            && only.kind == ChatItemKind::User
            && only.text.is_empty()
            && let Some(previous) = items.last_mut()
            && previous.kind == ChatItemKind::User
        {
            let paths: Vec<String> = only.file_path.lines().map(str::to_owned).collect();
            add_image_paths(previous, &paths);
            line_items.clear();
            sub_indices.clear();
        }
        // Only Codex's two representations of the same adjacent event may merge.
        // Separate records with the same text must remain separate messages.
        if previous_codex_record
            .zip(codex_record)
            .is_some_and(|(a, b)| a != b)
            && let Some(previous) = items.last_mut()
            && let Some(current) = line_items.first()
            && matches!(
                current.kind,
                ChatItemKind::User | ChatItemKind::Assistant | ChatItemKind::Reasoning
            )
            && previous.kind == current.kind
            && previous.text == current.text
        {
            let paths: Vec<String> = current.file_path.lines().map(str::to_owned).collect();
            add_image_paths(previous, &paths);
            line_items.remove(0);
            if !sub_indices.is_empty() {
                sub_indices.remove(0);
            }
            previous_codex_record = None;
        } else if !line_items.is_empty() {
            previous_codex_record = codex_record;
        }
        let mut line_bytes: usize = line_items.iter().map(estimated_chat_item_wire_bytes).sum();
        if !line_items.is_empty()
            && !items.is_empty()
            && (items.len().saturating_add(line_items.len()) > MAX_CHAT_ITEMS
                || page_bytes.saturating_add(line_bytes) > MAX_CHAT_RESPONSE_BYTES)
        {
            break;
        }
        if items.is_empty() && line_bytes > MAX_CHAT_RESPONSE_BYTES {
            line_bytes = cap_single_record_items(&mut line_items, MAX_CHAT_RESPONSE_BYTES);
            sub_indices.truncate(line_items.len());
        }
        consumed = consumed.saturating_add(n_u64);
        page_bytes = page_bytes.saturating_add(line_bytes);
        for sub_idx in sub_indices {
            origins.push(ChatItemOrigin {
                id: format!("{record_offset}:{sub_idx}"),
                start_offset: record_offset,
            });
        }
        items.extend(line_items);
        if !agy_media.is_empty() {
            apply_agy_media_fallback(&mut items, &agy_media);
        }
        if items.len() > MAX_CHAT_ITEMS || page_bytes >= MAX_CHAT_RESPONSE_BYTES {
            break;
        }
    }

    let latest_context_usage = latest_context_usage.map(|(mut usage, explicit_win)| {
        fill_missing_usage_model(&mut usage, observed_model.as_deref());
        max_windows.observe(&usage);
        max_windows.apply_if_inferred(&mut usage, explicit_win);
        usage
    });
    (
        ChatPollSnapshot {
            agent: agent_str,
            session_id: sid_str,
            transcript_path: path_str,
            next_offset: consumed,
            reset,
            bound: true,
            items,
            context_usage: latest_context_usage,
        },
        origins,
    )
}

fn opencode_storage_root(path: &Path) -> Option<&Path> {
    let parent = path.parent()?;
    let grandparent = parent.parent()?;
    if grandparent
        .file_name()
        .is_some_and(|name| name == "session")
    {
        grandparent.parent()
    } else {
        Some(grandparent)
    }
}

fn sorted_json_files(dir: &Path) -> Vec<PathBuf> {
    if !fs::symlink_metadata(dir)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
    {
        return Vec::new();
    }
    let mut paths: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| !kind.is_symlink() && kind.is_file())
        })
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
}

fn poll_opencode_session(
    agent: &str,
    sid: &str,
    path: &Path,
    path_str: &str,
    offset: u64,
    limit: Option<u64>,
) -> ChatPollSnapshot {
    if path.extension().is_some_and(|e| e == "db") {
        return poll_opencode_database(agent, sid, path, path_str, offset, limit);
    }
    let mut page = load_opencode_session(agent, sid, path, path_str);
    if !page.bound {
        page.reset = offset > 0;
        return page;
    }
    let end_cursor = page.next_offset;
    let total = page.items.len();
    if offset == end_cursor && limit.is_none() {
        page.items.clear();
        return page;
    }
    if let Some(lim) = limit
        && lim >= OPENCODE_END
        && lim != end_cursor
    {
        page.items.clear();
        page.next_offset = 0;
        page.reset = true;
        page.bound = false;
        return page;
    }
    let stale = offset >= OPENCODE_END;
    let json_append_start = if stale && limit.is_none() {
        opencode_json_proof(path, sid, offset).and_then(|(prev_count, prev_digest)| {
            let prefix = page.items.get(..prev_count)?;
            (items_prefix_digest(prefix) == prev_digest).then_some(prev_count)
        })
    } else {
        None
    };
    let requested = usize::try_from(offset).unwrap_or(usize::MAX);
    let reset = if json_append_start.is_some() {
        false
    } else {
        stale || requested > total
    };
    if reset && limit.is_some() {
        page.items.clear();
        page.next_offset = 0;
        page.reset = true;
        page.bound = false;
        return page;
    }
    let start = if let Some(prev_count) = json_append_start {
        prev_count
    } else if reset {
        0
    } else {
        requested
    };
    let slice_limit = limit
        .filter(|n| *n < OPENCODE_END)
        .map_or(total, |n| {
            usize::try_from(n).unwrap_or(usize::MAX).min(total)
        })
        .min(start.saturating_add(MAX_CHAT_ITEMS));
    let mut end = start;
    let mut used_bytes = 0usize;
    while end < slice_limit {
        let Some(item) = page.items.get(end) else {
            break;
        };
        let item_bytes = estimated_chat_item_wire_bytes(item);
        if end > start && used_bytes.saturating_add(item_bytes) > MAX_CHAT_RESPONSE_BYTES {
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        end += 1;
    }
    let reached_end = end >= total && limit.is_none_or(|n| n >= OPENCODE_END);
    if reached_end && limit.is_none() {
        let full_digest = items_prefix_digest(&page.items);
        store_opencode_json_proof(path, sid, end_cursor, total, full_digest);
    }
    page.items = page.items.get(start..end).unwrap_or_default().to_vec();
    page.next_offset = if reached_end {
        end_cursor
    } else {
        u64::try_from(end).unwrap_or(0)
    };
    page.reset = reset;
    page
}

const MAX_PROOF_SESSIONS: usize = 128;
const MAX_PROOFS_PER_SESSION: usize = 16;
const MAX_JSON_PROOFS_PER_SESSION: usize = 8;

fn items_prefix_digest(items: &[ChatItem]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};

    let mut hasher = Sha256::new();
    let hash_str = |h: &mut Sha256, s: &str| {
        let len = u64::try_from(s.len()).unwrap_or(u64::MAX);
        h.update(len.to_le_bytes());
        h.update(s.as_bytes());
    };
    let count = u64::try_from(items.len()).unwrap_or(u64::MAX);
    hasher.update(count.to_le_bytes());
    for item in items {
        let kind_tag: u8 = match item.kind {
            ChatItemKind::User => 1,
            ChatItemKind::Assistant => 2,
            ChatItemKind::Reasoning => 3,
            ChatItemKind::ToolCall => 4,
            ChatItemKind::ToolResult => 5,
            ChatItemKind::Question => 6,
            ChatItemKind::Permission => 7,
        };
        hasher.update([
            kind_tag,
            u8::from(item.is_error),
            u8::from(item.multi_select),
        ]);
        hash_str(&mut hasher, &item.text);
        hash_str(&mut hasher, &item.title);
        hash_str(&mut hasher, &item.tool_name);
        hash_str(&mut hasher, &item.tool_id);
        hash_str(&mut hasher, &item.file_path);
        hash_str(&mut hasher, &item.at);
        let opt_len = u64::try_from(item.options.len()).unwrap_or(u64::MAX);
        hasher.update(opt_len.to_le_bytes());
        for opt in &item.options {
            hash_str(&mut hasher, &opt.label);
            hash_str(&mut hasher, &opt.description);
        }
    }
    hasher.finalize().into()
}

struct JsonSessionProof {
    cursor: u64,
    item_count: usize,
    digest: [u8; 32],
}

struct JsonSessionBucket {
    path: PathBuf,
    sid: String,
    entries: std::collections::VecDeque<JsonSessionProof>,
}

#[derive(Default)]
struct OpenCodeJsonProofs {
    sessions: std::collections::VecDeque<JsonSessionBucket>,
}

fn opencode_json_proofs() -> &'static Mutex<OpenCodeJsonProofs> {
    static CACHE: OnceLock<Mutex<OpenCodeJsonProofs>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn opencode_json_proof(path: &Path, sid: &str, cursor: u64) -> Option<(usize, [u8; 32])> {
    let mut cache = opencode_json_proofs().lock().ok()?;
    let idx = cache
        .sessions
        .iter()
        .position(|bucket| bucket.path == path && bucket.sid == sid)?;
    let bucket = cache.sessions.remove(idx)?;
    let found = bucket
        .entries
        .iter()
        .find(|entry| entry.cursor == cursor)
        .map(|entry| (entry.item_count, entry.digest));
    cache.sessions.push_back(bucket);
    found
}

fn store_opencode_json_proof(
    path: &Path,
    sid: &str,
    cursor: u64,
    item_count: usize,
    digest: [u8; 32],
) {
    let Ok(mut cache) = opencode_json_proofs().lock() else {
        return;
    };
    let mut bucket = if let Some(idx) = cache
        .sessions
        .iter()
        .position(|bucket| bucket.path == path && bucket.sid == sid)
        && let Some(existing) = cache.sessions.remove(idx)
    {
        existing
    } else {
        if cache.sessions.len() >= MAX_PROOF_SESSIONS {
            cache.sessions.pop_front();
        }
        JsonSessionBucket {
            path: path.into(),
            sid: sid.into(),
            entries: std::collections::VecDeque::new(),
        }
    };
    if let Some(existing) = bucket.entries.iter_mut().find(|e| e.cursor == cursor) {
        existing.item_count = item_count;
        existing.digest = digest;
    } else {
        if bucket.entries.len() >= MAX_JSON_PROOFS_PER_SESSION {
            bucket.entries.pop_front();
        }
        bucket.entries.push_back(JsonSessionProof {
            cursor,
            item_count,
            digest,
        });
    }
    cache.sessions.push_back(bucket);
}

// Live database cursors reference bounded, process-local SHA-256 prefix proofs.
// Historical boundaries remain raw row indexes. Eviction/restart fails closed with a
// reset; no open connection or transcript content is retained. Each proof is checked
// against content AND ordering in the same SQLite read transaction as the next page.
// Proofs are bucketed per `(path, sid)` with LRU session eviction so one busy session
// streaming hundreds of updates cannot evict another idle session's live cursor.
const DB_PARTIAL: u64 = 1 << 51;
const DB_TOKEN_MASK: u64 = DB_PARTIAL - 1;

struct DatabaseProof {
    token: u64,
    rows: u64,
    digest: [u8; 32],
}

struct DatabaseSessionBucket {
    path: PathBuf,
    sid: String,
    entries: std::collections::VecDeque<DatabaseProof>,
}

#[derive(Default)]
struct DatabaseProofs {
    next: u64,
    /// Ordered oldest-to-most-recently-used by `(path, sid)`.
    sessions: std::collections::VecDeque<DatabaseSessionBucket>,
}

fn database_proofs() -> &'static Mutex<DatabaseProofs> {
    static CACHE: OnceLock<Mutex<DatabaseProofs>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn database_proof(path: &Path, sid: &str, token: u64) -> Option<(u64, [u8; 32])> {
    let mut cache = database_proofs().lock().ok()?;
    let idx = cache
        .sessions
        .iter()
        .position(|bucket| bucket.path == path && bucket.sid == sid)?;
    let bucket = cache.sessions.remove(idx)?;
    let found = bucket
        .entries
        .iter()
        .find(|entry| entry.token == token)
        .map(|entry| (entry.rows, entry.digest));
    cache.sessions.push_back(bucket);
    found
}

fn database_cursor(path: &Path, sid: &str, rows: u64, digest: [u8; 32], end: bool) -> Option<u64> {
    let mut cache = database_proofs().lock().ok()?;
    let tag = if end { OPENCODE_END } else { DB_PARTIAL };
    let mut bucket = if let Some(idx) = cache
        .sessions
        .iter()
        .position(|bucket| bucket.path == path && bucket.sid == sid)
        && let Some(existing) = cache.sessions.remove(idx)
    {
        existing
    } else {
        if cache.sessions.len() >= MAX_PROOF_SESSIONS {
            cache.sessions.pop_front();
        }
        DatabaseSessionBucket {
            path: path.into(),
            sid: sid.into(),
            entries: std::collections::VecDeque::new(),
        }
    };
    if let Some(entry) = bucket.entries.iter().find(|entry| {
        entry.rows == rows
            && entry.digest == digest
            && entry.token & OPENCODE_END == tag & OPENCODE_END
    }) {
        let token = entry.token;
        cache.sessions.push_back(bucket);
        return Some(token);
    }
    if cache.next == 0 {
        // Process restarts invalidate old proofs. A random starting nonce also prevents
        // old client cursors from aliasing freshly issued entries after a daemon restart.
        use ring::rand::SecureRandom as _;
        let mut seed = [0; 8];
        if ring::rand::SystemRandom::new().fill(&mut seed).is_err() {
            cache.sessions.push_back(bucket);
            return None;
        }
        cache.next = u64::from_le_bytes(seed) & (DB_TOKEN_MASK >> 1);
    }
    let Some(next) = cache.next.checked_add(1) else {
        cache.sessions.push_back(bucket);
        return None;
    };
    if next > DB_TOKEN_MASK {
        cache.sessions.push_back(bucket);
        return None;
    }
    cache.next = next;
    let token = tag | cache.next;
    if bucket.entries.len() >= MAX_PROOFS_PER_SESSION {
        bucket.entries.pop_front();
    }
    bucket.entries.push_back(DatabaseProof {
        token,
        rows,
        digest,
    });
    cache.sessions.push_back(bucket);
    Some(token)
}

fn poll_opencode_database(
    agent: &str,
    sid: &str,
    path: &Path,
    path_str: &str,
    offset: u64,
    limit: Option<u64>,
) -> ChatPollSnapshot {
    let mut page = ChatPollSnapshot {
        agent: agent.into(),
        session_id: sid.into(),
        transcript_path: path_str.into(),
        ..Default::default()
    };
    let proof = database_proof(path, sid, offset);
    if limit.is_some() && offset >= DB_PARTIAL && proof.is_none() {
        page.reset = true;
        return page;
    }
    let mut start = proof.map_or(offset, |(rows, _)| rows);
    let mut reset = offset > 0 && limit.is_none() && proof.is_none();
    if reset {
        start = 0;
    }
    let end_proof = limit
        .filter(|end| *end >= DB_PARTIAL)
        .and_then(|end| database_proof(path, sid, end));
    if limit.is_some_and(|end| end >= DB_PARTIAL) && end_proof.is_none() {
        page.reset = true;
        return page;
    }
    if limit.is_some_and(|end| end_proof.map_or(end, |(rows, _)| rows) <= start) {
        page.reset = true;
        return page;
    }
    let Ok(mut batch) = super::opencode_sqlite::read_page_verified(
        path,
        sid,
        start,
        end_proof.map(|(rows, _)| rows),
    ) else {
        if limit.is_some() {
            page.reset = offset > 0;
        } else {
            page.reset = false;
            page.next_offset = offset;
        }
        return page;
    };
    if batch.truncated || batch.skipped {
        page.reset = offset > 0;
        return page;
    }
    let Some(session) = batch.sessions.first() else {
        page.reset = offset > 0;
        return page;
    };
    let total = session.message_count;
    reset |= start > total || proof.is_some_and(|(_, digest)| digest != session.prefix_digest);
    if end_proof.is_some_and(|(_, digest)| session.verified_end != Some(digest)) {
        page.reset = true;
        return page;
    }
    if reset {
        if limit.is_some() {
            page.reset = true;
            return page;
        }
        start = 0;
        let Ok(fresh) = super::opencode_sqlite::read_page(path, sid, 0) else {
            page.reset = true;
            return page;
        };
        batch = fresh;
    }
    if batch.truncated || batch.skipped {
        page.reset = offset > 0;
        return page;
    }
    let Some(session) = batch.sessions.into_iter().next() else {
        page.reset = offset > 0;
        return page;
    };
    let total = session.message_count;
    let mut consumed = start;
    let end = limit
        .filter(|n| *n < DB_PARTIAL)
        .or_else(|| end_proof.map(|(rows, _)| rows))
        .unwrap_or(total)
        .min(total);
    let mut remaining = MAX_SKIP_BYTES;
    let mut page_bytes = 0usize;
    let mut digest = session.prefix_digest;
    let mut max_windows = MaxModelWindows::default();
    let mut observed_model: Option<String> = None;
    for (record, proof) in session.messages.into_iter().zip(session.message_digests) {
        if consumed >= end {
            break;
        }
        let mut items = Vec::new();
        if let Some(model) = extract_record_model(VaultAgent::OpenCode, &record) {
            observed_model = Some(model);
        }
        if let Some((mut usage, explicit_win)) =
            extract_context_usage_with_flag(VaultAgent::OpenCode, &record)
        {
            fill_missing_usage_model(&mut usage, observed_model.as_deref());
            max_windows.observe(&usage);
            max_windows.apply_if_inferred(&mut usage, explicit_win);
            page.context_usage = Some(usage);
        }
        parse_opencode_message_record(&record, None, &mut items, &mut remaining, None);
        let mut record_bytes: usize = items.iter().map(estimated_chat_item_wire_bytes).sum();
        // Keep whole messages on either side of the page boundary while staying within
        // both the item count and IPC wire-frame byte budgets.
        if !items.is_empty()
            && !page.items.is_empty()
            && (page.items.len().saturating_add(items.len()) > MAX_CHAT_ITEMS
                || page_bytes.saturating_add(record_bytes) > MAX_CHAT_RESPONSE_BYTES)
        {
            break;
        }
        if page.items.is_empty() && record_bytes > MAX_CHAT_RESPONSE_BYTES {
            record_bytes = cap_single_record_items(&mut items, MAX_CHAT_RESPONSE_BYTES);
        }
        page_bytes = page_bytes.saturating_add(record_bytes);
        page.items.extend(items);
        consumed = consumed.saturating_add(1);
        digest = proof;
        if page_bytes >= MAX_CHAT_RESPONSE_BYTES {
            break;
        }
    }
    page.next_offset = if limit.is_some() && consumed == end {
        // A verified historical boundary is immutable, even if it used to be the
        // live end and new rows now follow it. Preserve its exact observed token.
        limit.unwrap_or(consumed)
    } else if limit.is_some_and(|n| n < DB_PARTIAL) {
        consumed
    } else {
        let Some(cursor) = database_cursor(path, sid, consumed, digest, consumed >= total) else {
            page.reset = offset > 0;
            return page;
        };
        cursor
    };
    page.bound = true;
    page.reset = reset;
    page
}

fn latest_opencode_database(
    snapshot: &ChatPollSnapshot,
    before: Option<u64>,
) -> std::io::Result<(ChatPollSnapshot, u64)> {
    let path = Path::new(&snapshot.transcript_path);
    let total = super::opencode_sqlite::message_count(path, &snapshot.session_id)
        .map_err(std::io::Error::other)?
        .ok_or_else(|| std::io::Error::other("missing OpenCode session"))?;
    let proof = before
        .filter(|end| *end >= DB_PARTIAL)
        .map(|end| {
            database_proof(path, &snapshot.session_id, end)
                .ok_or_else(|| std::io::Error::other("expired OpenCode database boundary"))
        })
        .transpose()?;
    let end = proof
        .map(|(rows, _)| rows)
        .or(before)
        .unwrap_or(total)
        .min(total);
    let start = end.saturating_sub(u64::try_from(MAX_CHAT_ITEMS).unwrap_or(128));
    let batch = super::opencode_sqlite::read_page_verified(
        path,
        &snapshot.session_id,
        start,
        proof.map(|(rows, _)| rows),
    )
    .map_err(std::io::Error::other)?;
    if batch.truncated || batch.skipped {
        return Err(std::io::Error::other("incomplete OpenCode database page"));
    }
    let session = batch
        .sessions
        .into_iter()
        .next()
        .ok_or_else(|| std::io::Error::other("missing OpenCode session"))?;
    if session.message_count != total
        || proof.is_some_and(|(_, digest)| session.verified_end != Some(digest))
    {
        return Err(std::io::Error::other(
            "OpenCode database changed during history read; retry",
        ));
    }
    let take = usize::try_from(end.saturating_sub(start)).unwrap_or(0);
    let mut records = Vec::new();
    let mut count = 0usize;
    let mut page_bytes = 0usize;
    let mut remaining = MAX_SKIP_BYTES;
    let mut latest_usage: Option<(ContextUsageSnapshot, bool)> = None;
    let mut max_windows = MaxModelWindows::default();
    let mut observed_model: Option<String> = None;
    let mut rev_records = session
        .messages
        .into_iter()
        .take(take)
        .collect::<Vec<_>>()
        .into_iter()
        .rev();
    for record in rev_records.by_ref() {
        if observed_model.is_none() {
            observed_model = extract_record_model(VaultAgent::OpenCode, &record);
        }
        if let Some((usage, explicit_win)) =
            extract_context_usage_with_flag(VaultAgent::OpenCode, &record)
        {
            max_windows.observe(&usage);
            if latest_usage.is_none() {
                latest_usage = Some((usage, explicit_win));
            }
        }
        let mut items = Vec::new();
        parse_opencode_message_record(&record, None, &mut items, &mut remaining, None);
        let mut record_bytes: usize = items.iter().map(estimated_chat_item_wire_bytes).sum();
        if count > 0
            && (count.saturating_add(items.len()) > MAX_CHAT_ITEMS
                || page_bytes.saturating_add(record_bytes) > MAX_CHAT_RESPONSE_BYTES)
        {
            break;
        }
        if count == 0 && record_bytes > MAX_CHAT_RESPONSE_BYTES {
            record_bytes = cap_single_record_items(&mut items, MAX_CHAT_RESPONSE_BYTES);
        }
        count = count.saturating_add(items.len());
        page_bytes = page_bytes.saturating_add(record_bytes);
        records.push(items);
        if count >= MAX_CHAT_ITEMS || page_bytes >= MAX_CHAT_RESPONSE_BYTES {
            break;
        }
    }
    for record in rev_records {
        if observed_model.is_none() {
            observed_model = extract_record_model(VaultAgent::OpenCode, &record);
        }
        if let Some((usage, _)) = extract_context_usage_with_flag(VaultAgent::OpenCode, &record) {
            max_windows.observe(&usage);
        }
    }
    let start = end.saturating_sub(u64::try_from(records.len()).unwrap_or(0));
    let mut page = snapshot.clone();
    page.items = records.into_iter().rev().flatten().collect();
    if let Some((mut usage, explicit_win)) = latest_usage {
        fill_missing_usage_model(&mut usage, observed_model.as_deref());
        max_windows.observe(&usage);
        max_windows.apply_if_inferred(&mut usage, explicit_win);
        page.context_usage = Some(usage);
    }
    page.next_offset = if before.is_some() {
        if proof.is_some() {
            before.unwrap_or(end)
        } else {
            end
        }
    } else {
        let digest = session
            .message_digests
            .last()
            .copied()
            .unwrap_or(session.prefix_digest);
        database_cursor(path, &snapshot.session_id, total, digest, true)
            .ok_or_else(|| std::io::Error::other("OpenCode cursor cache unavailable"))?
    };
    page.reset = false;
    page.bound = true;
    Ok((page, start))
}

fn load_opencode_session(agent: &str, sid: &str, path: &Path, path_str: &str) -> ChatPollSnapshot {
    let mut page = ChatPollSnapshot {
        agent: agent.to_owned(),
        session_id: sid.to_owned(),
        transcript_path: path_str.to_owned(),
        ..ChatPollSnapshot::default()
    };
    let mut remaining = MAX_POLL_BYTES;
    let Ok(embedded) = read_json_bounded(path, &mut remaining) else {
        return page;
    };
    let storage_root = opencode_storage_root(path);
    if page.session_id.is_empty() {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .clone_into(&mut page.session_id);
    }
    let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
    crate::agent::control::cache::stamp(path).hash(&mut fingerprint);
    // The session document is bounded individually; external messages share a 64 MiB budget.
    remaining = MAX_SKIP_BYTES;
    parse_opencode_value(
        &embedded,
        storage_root,
        &mut page.items,
        &mut remaining,
        Some(&mut fingerprint),
    );
    let mut max_windows = MaxModelWindows::default();
    let mut observed_model: Option<String> = None;
    if let Some(root) = storage_root
        && crate::agent::control::valid_session_id(&page.session_id)
    {
        for message in sorted_json_files(&root.join("message").join(&page.session_id)) {
            message.hash(&mut fingerprint);
            crate::agent::control::cache::stamp(&message).hash(&mut fingerprint);
            let Ok(value) = read_json_bounded(&message, &mut remaining) else {
                return page;
            };
            if let Some(model) = extract_record_model(VaultAgent::OpenCode, &value) {
                observed_model = Some(model);
            }
            if let Some((mut usage, explicit_win)) =
                extract_context_usage_with_flag(VaultAgent::OpenCode, &value)
            {
                fill_missing_usage_model(&mut usage, observed_model.as_deref());
                max_windows.observe(&usage);
                max_windows.apply_if_inferred(&mut usage, explicit_win);
                page.context_usage = Some(usage);
            }
            parse_opencode_message_record(
                &value,
                storage_root,
                &mut page.items,
                &mut remaining,
                Some(&mut fingerprint),
            );
        }
    }
    if remaining == 0 {
        page.items.clear();
        return page;
    }
    page.next_offset = OPENCODE_END | (fingerprint.finish() & (OPENCODE_END - 1));
    page.bound = true;
    page
}

/// Appends do not change identity; replacement/rebinding changes the generation.
pub(crate) fn generation(snapshot: &ChatPollSnapshot) -> String {
    let created = fs::metadata(&snapshot.transcript_path)
        .and_then(|meta| meta.created())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    format!(
        "{}:{}:{created}",
        snapshot.session_id, snapshot.transcript_path
    )
}

struct CwdFallbackFilter<'a> {
    min_birth_secs: Option<u64>,
    claimed_ids: &'a BTreeSet<String>,
    claimed_paths: &'a BTreeSet<PathBuf>,
}

impl CwdFallbackFilter<'_> {
    fn allows(&self, path: &Path, sid: &str) -> bool {
        if !sid.is_empty() && self.claimed_ids.contains(sid) {
            return false;
        }
        if self.claimed_paths.contains(path) {
            return false;
        }
        if let Some(min_birth) = self.min_birth_secs
            && let Some(birth) = file_birth_or_mtime(path)
            && birth < min_birth.saturating_sub(2)
        {
            return false;
        }
        true
    }

    /// Codex files each rollout under its local creation date. A `YYYY[-MM[-DD]]` period that
    /// ended two days before the session started (one for any time zone, one of margin)
    /// cannot hold its transcript. Only folder names decide; file names and times never prune.
    fn predates_codex_period(&self, period: &str) -> bool {
        let Some(min_birth) = self.min_birth_secs else {
            return false;
        };
        let mut parts = period.split('-').map(str::parse::<i64>);
        let end = match (parts.next(), parts.next(), parts.next()) {
            (Some(Ok(y)), None | Some(Ok(12)), None) => format!("{:04}-01-01T00:00:00Z", y + 1),
            (Some(Ok(y)), Some(Ok(m)), None) => format!("{y:04}-{:02}-01T00:00:00Z", m + 1),
            (Some(Ok(y)), Some(Ok(m)), Some(Ok(d))) => format!("{y:04}-{m:02}-{d:02}T23:59:59Z"),
            _ => return false,
        };
        krill_proto::time::parse_rfc3339_epoch(&end)
            .and_then(|end| u64::try_from(end).ok())
            .is_some_and(|end| end.saturating_add(2 * 86_400) < min_birth)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TranscriptCacheKey {
    agent: VaultAgent,
    roots: VaultRoots,
    profile: String,
    session_id: Option<String>,
    transcript_path: Option<String>,
    account_dir: Option<String>,
    cwd: String,
    min_birth_secs: Option<u64>,
    claimed_ids: Vec<String>,
    claimed_paths: Vec<PathBuf>,
}

type TranscriptPathCache = HashMap<TranscriptCacheKey, (Instant, Option<(PathBuf, String)>)>;

fn transcript_path_cache() -> &'static Mutex<TranscriptPathCache> {
    static CACHE: OnceLock<Mutex<TranscriptPathCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// Drops cached negative (`None`) transcript lookup results so a freshly flushed Turn-1
/// transcript is discovered immediately on `Stop` or reply extraction without waiting for the
/// 500ms negative cache TTL (`D-02`).
pub(crate) fn invalidate_negative_transcript_cache() {
    lock(transcript_path_cache()).retain(|_, (_, result)| result.is_some());
}

/// Fast path for sessions that already hold a valid, existing bound transcript file on disk
/// (avoids `collect_roots`, cache key construction, and directory scanning).
fn resolve_direct_bound_transcript(
    agent: VaultAgent,
    stored: &StoredLaunch,
) -> Option<(PathBuf, String)> {
    let tp = stored.transcript_path.as_deref()?;
    if !crate::agent::control::valid_transcript_path(tp)
        || crate::agent::control::is_agy_conversation_db_path(tp)
    {
        return None;
    }
    let sid = stored.session_id.as_deref().unwrap_or("").trim();
    let p = Path::new(tp);
    if crate::agent::control::is_agy_compact_transcript_path(tp)
        && let Some(full) = p.parent().map(|d| d.join("transcript_full.jsonl"))
        && full.is_file()
    {
        let inferred_sid = if sid.is_empty() {
            super::vault::agy_root_and_id_from_path(&full)
                .map(|(_, id)| id)
                .unwrap_or_default()
        } else {
            sid.to_owned()
        };
        return Some((full, inferred_sid));
    }
    if !p.is_file() {
        return None;
    }
    if agent == VaultAgent::OpenCode && p.extension().is_some_and(|e| e == "db") && sid.is_empty() {
        return None;
    }
    let inferred_sid = if sid.is_empty() {
        if agent == VaultAgent::Agy
            && let Some((_, conv_id)) = super::vault::agy_root_and_id_from_path(p)
        {
            conv_id
        } else {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if agent == VaultAgent::Pi {
                stem.rsplit_once('_')
                    .map_or(stem, |(_, suffix)| suffix)
                    .to_owned()
            } else {
                stem.to_owned()
            }
        }
    } else {
        sid.to_owned()
    };
    Some((p.to_path_buf(), inferred_sid))
}

fn resolve_transcript(
    roots: &VaultRoots,
    agent: VaultAgent,
    stored: &StoredLaunch,
    cwd: &str,
    filter: &CwdFallbackFilter<'_>,
) -> Option<(PathBuf, String)> {
    resolve_transcript_with_status(roots, agent, stored, cwd, filter).0
}

fn resolve_transcript_with_status(
    roots: &VaultRoots,
    agent: VaultAgent,
    stored: &StoredLaunch,
    cwd: &str,
    filter: &CwdFallbackFilter<'_>,
) -> (Option<(PathBuf, String)>, bool) {
    if let Some(direct) = resolve_direct_bound_transcript(agent, stored) {
        return (Some(direct), false);
    }
    let key = TranscriptCacheKey {
        agent,
        roots: roots.clone(),
        profile: stored.profile.clone(),
        session_id: stored.session_id.clone(),
        transcript_path: stored.transcript_path.clone(),
        account_dir: stored.account.as_ref().map(|a| a.dir.clone()),
        cwd: cwd.to_owned(),
        min_birth_secs: filter.min_birth_secs,
        claimed_ids: filter.claimed_ids.iter().cloned().collect(),
        claimed_paths: filter.claimed_paths.iter().cloned().collect(),
    };
    let cache = transcript_path_cache();
    let prev_positive = {
        let guard = lock(cache);
        if let Some((at, result)) = guard.get(&key) {
            let ttl = if result.is_some() {
                Duration::from_secs(3)
            } else {
                Duration::from_millis(500)
            };
            if at.elapsed() < ttl && result.as_ref().is_none_or(|(path, _)| path.is_file()) {
                return (result.clone(), false);
            }
            result.clone().filter(|(path, _)| path.is_file())
        } else {
            None
        }
    };
    let mut budget = ScanBudget::new();
    let result = resolve_transcript_uncached(roots, agent, stored, cwd, filter, &mut budget);
    if result.is_none() && budget.exhausted {
        if let Some(prev) = prev_positive {
            let mut cached = lock(cache);
            cached.insert(key, (Instant::now(), Some(prev.clone())));
            return (Some(prev), false);
        }
        return (None, true);
    }
    let mut cached = lock(cache);
    cached.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(3));
    if cached.len() >= 256 {
        cached.clear();
    }
    cached.insert(key, (Instant::now(), result.clone()));
    (result, false)
}

fn resolve_transcript_uncached(
    roots: &VaultRoots,
    agent: VaultAgent,
    stored: &StoredLaunch,
    cwd: &str,
    filter: &CwdFallbackFilter<'_>,
    budget: &mut ScanBudget,
) -> Option<(PathBuf, String)> {
    let mut sid = stored.session_id.as_deref().unwrap_or("").trim().to_owned();
    let mut agy_bound_root: Option<PathBuf> = None;
    let mut opencode_bound_db: Option<PathBuf> = None;
    if let Some(tp) = stored.transcript_path.as_deref()
        && crate::agent::control::valid_transcript_path(tp)
    {
        let p = Path::new(tp);
        if crate::agent::control::is_agy_conversation_db_path(tp) {
            if let Some((root, db_sid)) = super::vault::agy_root_and_id_from_path(p) {
                if sid.is_empty() {
                    sid = db_sid;
                }
                agy_bound_root = Some(root);
            }
        } else if crate::agent::control::is_agy_compact_transcript_path(tp)
            && let Some(full) = p.parent().map(|d| d.join("transcript_full.jsonl"))
            && full.is_file()
        {
            let inferred_sid = if sid.is_empty() {
                super::vault::agy_root_and_id_from_path(&full)
                    .map(|(_, id)| id)
                    .unwrap_or_default()
            } else {
                sid
            };
            return Some((full, inferred_sid));
        } else if p.is_file() {
            if agent == VaultAgent::OpenCode
                && p.extension().is_some_and(|e| e == "db")
                && sid.is_empty()
            {
                opencode_bound_db = Some(p.to_path_buf());
            } else {
                let inferred_sid = if sid.is_empty() {
                    if agent == VaultAgent::Agy
                        && let Some((_, conv_id)) = super::vault::agy_root_and_id_from_path(p)
                    {
                        conv_id
                    } else {
                        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                        if agent == VaultAgent::Pi {
                            stem.rsplit_once('_')
                                .map_or(stem, |(_, suffix)| suffix)
                                .to_owned()
                        } else {
                            stem.to_owned()
                        }
                    }
                } else {
                    sid
                };
                return Some((p.to_path_buf(), inferred_sid));
            }
        }
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(root) = agy_bound_root {
        search_dirs.push(root);
    }
    if let Some(db_path) = opencode_bound_db {
        search_dirs.push(db_path);
    }
    if let Some(acc) = &stored.account
        && !acc.dir.is_empty()
    {
        let p = PathBuf::from(&acc.dir);
        if p.is_absolute() {
            search_dirs.push(p);
        }
    }
    let default_roots = match agent {
        VaultAgent::Claude => &roots.claude,
        VaultAgent::Codex => &roots.codex,
        VaultAgent::Agy => &roots.agy,
        VaultAgent::OpenCode => &roots.opencode,
        VaultAgent::Pi => &roots.pi,
    };
    for r in default_roots {
        if !search_dirs.contains(r) {
            search_dirs.push(r.clone());
        }
    }

    let norm_cwd = normalize_path(cwd);
    // Claude and Pi each keep one folder per cwd. Look there first so a large directory never hides the session.
    let mut claude_dirs: Vec<PathBuf> = if agent == VaultAgent::Claude {
        search_dirs
            .iter()
            .flat_map(|root| claude_project_dirs(root, cwd))
            .collect()
    } else {
        Vec::new()
    };
    if claude_dirs.len() > 1 {
        let mut seen = Vec::with_capacity(claude_dirs.len());
        claude_dirs.retain(|d| {
            if seen.contains(d) {
                false
            } else {
                seen.push(d.clone());
                true
            }
        });
    }
    let mut pi_dirs: Vec<PathBuf> = if agent == VaultAgent::Pi {
        search_dirs
            .iter()
            .flat_map(|root| pi_project_dirs(root, cwd))
            .collect()
    } else {
        Vec::new()
    };
    if pi_dirs.len() > 1 {
        let mut seen = Vec::with_capacity(pi_dirs.len());
        pi_dirs.retain(|d| {
            if seen.contains(d) {
                false
            } else {
                seen.push(d.clone());
                true
            }
        });
    }
    if !sid.is_empty() {
        for dir in &claude_dirs {
            let cand = dir.join(format!("{sid}.jsonl"));
            if cand.is_file() {
                return Some((cand, sid));
            }
        }
        for dir in &pi_dirs {
            if let Some(found) = find_pi_file_in_dir(dir, &sid) {
                return Some((found, sid));
            }
        }
    }

    if !sid.is_empty() {
        for root in &search_dirs {
            if let Some(found) = find_transcript_by_id(root, agent, &sid, budget) {
                return Some((found, sid));
            }
        }
    }

    // 이미 session_id가 알려진 세션은 첫 프롬프트 전까지 파일이 없더라도 같은 폴더의 다른 대화를 묶지 않는다.
    if !sid.is_empty() {
        return None;
    }
    if !norm_cwd.is_empty() {
        if let Some((_, path, found_sid)) = claude_dirs
            .iter()
            .chain(pi_dirs.iter())
            .filter_map(|dir| newest_claude_in_dir(dir, &norm_cwd, filter))
            .max_by_key(|found| found.0)
        {
            return Some((path, found_sid));
        }
        let mut best: Option<(u64, PathBuf, String)> = None;
        for root in &search_dirs {
            if let Some(cand) =
                find_newest_transcript_by_cwd(root, agent, &norm_cwd, filter, budget)
                && best.as_ref().is_none_or(|b| cand.0 > b.0)
            {
                best = Some(cand);
            }
        }
        if budget.exhausted {
            return None;
        }
        if let Some((_, path, found_sid)) = best {
            return Some((path, found_sid));
        }
    }
    None
}

/// Claude Code's project folder: the cwd with every UTF-16 unit outside `[A-Za-z0-9]` replaced by `-`.
/// Very long paths get a hashed name instead, so a miss falls back to the bounded scan.
fn split_win_drive_path(s: &str) -> Option<(u8, &str)> {
    let [drive, b':', ..] = s.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let rest = s.get(2..)?.trim_start_matches(['/', '\\']);
    Some((*drive, rest))
}

fn is_windows_norm_path(norm: &str) -> bool {
    norm.starts_with("//")
        || matches!(
            norm.as_bytes(),
            [drive, b':', b'/', ..] if drive.is_ascii_alphabetic()
        )
}

fn is_win_drive_bare(s: &str) -> Option<u8> {
    match s.as_bytes() {
        [drive, b':'] if drive.is_ascii_alphabetic() => Some(*drive),
        _ => None,
    }
}

fn comparable_win_path(norm: &str) -> Option<String> {
    if let Some(msys) = msys_or_cygwin_to_windows(norm) {
        return Some(normalize_path(&msys));
    }
    if let Some(drive) = is_win_drive_bare(norm) {
        return Some(format!("{}:/", char::from(drive.to_ascii_lowercase())));
    }
    is_windows_norm_path(norm).then(|| norm.to_owned())
}

fn cwds_match(lhs: &str, rhs: &str) -> bool {
    let a = normalize_path(lhs);
    let b = normalize_path(rhs);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    if (is_windows_norm_path(&a)
        || is_windows_norm_path(&b)
        || is_win_drive_bare(&a).is_some()
        || is_win_drive_bare(&b).is_some()
        || cfg!(windows))
        && let (Some(wa), Some(wb)) = (comparable_win_path(&a), comparable_win_path(&b))
    {
        return wa == wb;
    }
    false
}

fn encode_claude_project_name(cwd: &str) -> String {
    cwd.encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(b) if b.is_ascii_alphanumeric() => char::from(b),
            _ => '-',
        })
        .collect()
}

fn push_win_drive_variants(raw_variants: &mut Vec<String>, drive: u8, rest: &str) {
    let drive_upper = char::from(drive.to_ascii_uppercase());
    let drive_lower = char::from(drive.to_ascii_lowercase());
    if rest.is_empty() {
        for cand in [
            format!("{drive_upper}:\\"),
            format!("{drive_lower}:\\"),
            format!("{drive_upper}:"),
            format!("{drive_lower}:"),
            format!("/{drive_lower}"),
            format!("/{drive_upper}"),
            format!("/cygdrive/{drive_lower}"),
        ] {
            raw_variants.push(cand);
        }
    } else {
        let win_rest = rest.replace('/', "\\");
        let posix_rest = rest.replace('\\', "/");
        for cand in [
            format!("{drive_upper}:\\{win_rest}"),
            format!("{drive_lower}:\\{win_rest}"),
            format!("/{drive_lower}/{posix_rest}"),
            format!("/{drive_upper}/{posix_rest}"),
            format!("/cygdrive/{drive_lower}/{posix_rest}"),
        ] {
            raw_variants.push(cand);
        }
    }
}

fn claude_project_name_candidates(cwd: &str) -> (Vec<String>, bool) {
    let stripped = strip_windows_verbatim(cwd);
    let trimmed = stripped.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return (Vec::new(), false);
    }
    let mut raw_variants = vec![trimmed.to_owned()];
    if let Ok(canon) = fs::canonicalize(trimmed)
        && let Some(canon_str) = canon.to_str()
    {
        let stripped_canon = strip_windows_verbatim(canon_str);
        let trimmed_canon = stripped_canon.trim().trim_end_matches(['/', '\\']);
        if !trimmed_canon.is_empty() && trimmed_canon != trimmed {
            raw_variants.push(trimmed_canon.to_owned());
        }
    }
    let mut win_or_msys = false;

    if let Some((drive, rest)) = split_win_drive_path(trimmed) {
        win_or_msys = true;
        push_win_drive_variants(&mut raw_variants, drive, rest);
    } else if let Some(win) = msys_or_cygwin_to_windows(trimmed)
        && let Some((drive, rest)) = split_win_drive_path(&win)
    {
        win_or_msys = true;
        push_win_drive_variants(&mut raw_variants, drive, rest);
    }

    let mut names = Vec::new();
    for raw in raw_variants {
        let encoded = encode_claude_project_name(&raw);
        if !encoded.is_empty() && !names.contains(&encoded) {
            names.push(encoded);
        }
    }
    (names, win_or_msys)
}

fn claude_project_dirs(root: &Path, cwd: &str) -> Vec<PathBuf> {
    let (names, win_or_msys) = claude_project_name_candidates(cwd);
    if names.is_empty() {
        return Vec::new();
    }
    let projects = root.join("projects");
    let mut dirs = Vec::new();
    for name in &names {
        let dir = projects.join(name);
        if dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if dirs.is_empty()
        && (win_or_msys || cfg!(windows))
        && let Ok(entries) = fs::read_dir(&projects)
    {
        for entry in entries.take(2048).flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            if names.iter().any(|cand| cand.eq_ignore_ascii_case(name_str)) {
                let p = entry.path();
                if !dirs.contains(&p) {
                    dirs.push(p);
                }
            }
        }
    }
    dirs
}

/// Pi's session folder: strip leading `/` or `\`, replace `/`, `\`, `:` with `-`, wrap in `--...--`.
fn encode_pi_project_name(cwd: &str) -> String {
    let stripped = cwd
        .trim()
        .trim_start_matches(['/', '\\'])
        .trim_end_matches(['/', '\\']);
    if stripped.is_empty() {
        return String::new();
    }
    let encoded: String = stripped
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{encoded}--")
}

fn pi_project_name_candidates(cwd: &str) -> (Vec<String>, bool) {
    let stripped = strip_windows_verbatim(cwd);
    let trimmed = stripped.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return (Vec::new(), false);
    }
    let mut raw_variants = vec![trimmed.to_owned()];
    if let Ok(canon) = fs::canonicalize(trimmed)
        && let Some(canon_str) = canon.to_str()
    {
        let stripped_canon = strip_windows_verbatim(canon_str);
        let trimmed_canon = stripped_canon.trim().trim_end_matches(['/', '\\']);
        if !trimmed_canon.is_empty() && trimmed_canon != trimmed {
            raw_variants.push(trimmed_canon.to_owned());
        }
    }
    let mut win_or_msys = false;

    if let Some((drive, rest)) = split_win_drive_path(trimmed) {
        win_or_msys = true;
        push_win_drive_variants(&mut raw_variants, drive, rest);
    } else if let Some(win) = msys_or_cygwin_to_windows(trimmed)
        && let Some((drive, rest)) = split_win_drive_path(&win)
    {
        win_or_msys = true;
        push_win_drive_variants(&mut raw_variants, drive, rest);
    }

    let mut names = Vec::new();
    for raw in raw_variants {
        let encoded = encode_pi_project_name(&raw);
        if !encoded.is_empty() && !names.contains(&encoded) {
            names.push(encoded);
        }
    }
    (names, win_or_msys)
}

fn pi_project_dirs(root: &Path, cwd: &str) -> Vec<PathBuf> {
    let (names, win_or_msys) = pi_project_name_candidates(cwd);
    if names.is_empty() {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    for base in pi_session_dirs(root) {
        for name in &names {
            let dir = base.join(name);
            if dir.is_dir() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        if dirs.is_empty()
            && (win_or_msys || cfg!(windows))
            && let Ok(entries) = fs::read_dir(&base)
        {
            for entry in entries.take(2048).flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let file_name = entry.file_name();
                let Some(name_str) = file_name.to_str() else {
                    continue;
                };
                if names.iter().any(|cand| cand.eq_ignore_ascii_case(name_str)) {
                    let p = entry.path();
                    if !dirs.contains(&p) {
                        dirs.push(p);
                    }
                }
            }
        }
    }
    dirs
}

fn find_pi_file_in_dir(dir: &Path, sid: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut matched: Vec<PathBuf> = entries
        .take(4096)
        .flatten()
        .filter_map(|entry| {
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() || !ft.is_file() {
                return None;
            }
            let name = entry.file_name();
            pi_file_matches_id(&name.to_string_lossy(), sid).then(|| entry.path())
        })
        .collect();
    matched.sort_unstable();
    matched.pop()
}

#[cfg(test)]
fn claude_project_dir(root: &Path, cwd: &str) -> Option<PathBuf> {
    claude_project_dirs(root, cwd).into_iter().next()
}

/// Newest transcript in one Claude project folder whose recorded cwd matches. Only metadata is read for
/// every file; the first lines are peeked newest-first, so one folder with thousands of sessions stays cheap.
fn newest_claude_in_dir(
    dir: &Path,
    norm_cwd: &str,
    filter: &CwdFallbackFilter<'_>,
) -> Option<(u64, PathBuf, String)> {
    let mut files: Vec<(u64, PathBuf)> = fs::read_dir(dir)
        .ok()?
        .take(65_536)
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            if Path::new(&name).extension().is_none_or(|e| e != "jsonl") {
                return None;
            }
            let path = entry.path();
            let meta = if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
                fs::metadata(&path).ok()?
            } else {
                entry.metadata().ok()?
            };
            let mtime = meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some((mtime, path))
        })
        .collect();
    files.sort_unstable_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(64).find_map(|(mtime, p)| {
        let (sid, file_cwd) = peek_jsonl_id_and_cwd(&p)?;
        (cwds_match(norm_cwd, &file_cwd) && filter.allows(&p, &sid)).then_some((mtime, p, sid))
    })
}

fn find_transcript_by_id(
    root: &Path,
    agent: VaultAgent,
    sid: &str,
    budget: &mut ScanBudget,
) -> Option<PathBuf> {
    match agent {
        VaultAgent::Claude => {
            let projects = root.join("projects");
            let file_name = format!("{sid}.jsonl");
            let entries = fs::read_dir(projects).ok()?;
            for entry in entries.take(512).flatten() {
                if !budget.take() {
                    break;
                }
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    let cand = entry.path().join(&file_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
            None
        }
        VaultAgent::Codex => find_codex_by_id(&root.join("sessions"), sid, 4, budget),
        VaultAgent::Agy => {
            for cand in agy_candidate_dirs(root, true) {
                let conv_dir = cand.join("brain").join(sid);
                let logs = conv_dir.join(".system_generated/logs");
                for p in [
                    logs.join("transcript_full.jsonl"),
                    logs.join("transcript.jsonl"),
                    conv_dir.join("transcript.jsonl"),
                    cand.join("sessions").join(format!("{sid}.jsonl")),
                ] {
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
            None
        }
        VaultAgent::OpenCode => {
            for path in super::opencode_sqlite::candidates(root) {
                if super::opencode_sqlite::read(&path, Some(sid), false)
                    .is_ok_and(|batch| !batch.sessions.is_empty())
                {
                    return Some(path);
                }
            }
            for base in opencode_candidate_bases(root) {
                for ext in ["jsonl", "json"] {
                    let direct = base.join(format!("{sid}.{ext}"));
                    if direct.is_file() {
                        return Some(direct);
                    }
                }
                if let Ok(groups) = fs::read_dir(&base) {
                    for group in groups.take(256).flatten() {
                        if !budget.take() {
                            break;
                        }
                        if group.file_type().is_ok_and(|k| k.is_dir()) {
                            for ext in ["jsonl", "json"] {
                                let nested = group.path().join(format!("{sid}.{ext}"));
                                if nested.is_file() {
                                    return Some(nested);
                                }
                            }
                        }
                    }
                }
            }
            None
        }
        VaultAgent::Pi => {
            for base in pi_session_dirs(root) {
                let Ok(entries) = fs::read_dir(&base) else {
                    continue;
                };
                for entry in entries.take(1024).flatten() {
                    if !budget.take() {
                        break;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    if ft.is_file() {
                        if pi_file_matches_id(&entry.file_name().to_string_lossy(), sid) {
                            return Some(entry.path());
                        }
                    } else if ft.is_dir()
                        && let Some(found) = find_pi_file_in_dir(&entry.path(), sid)
                    {
                        return Some(found);
                    }
                }
            }
            None
        }
    }
}

fn find_codex_by_id(
    dir: &Path,
    sid: &str,
    depth: usize,
    budget: &mut ScanBudget,
) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    let mut entries: Vec<_> = entries.take(65_536).flatten().collect();
    entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.file_name()));
    for entry in entries {
        if !budget.take() {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            if let Some(found) = find_codex_by_id(&path, sid, depth - 1, budget) {
                return Some(found);
            }
        } else if ft.is_file() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.ends_with(".jsonl") && name_str.contains(sid) {
                return Some(path);
            }
        }
    }
    None
}

fn find_newest_transcript_by_cwd(
    root: &Path,
    agent: VaultAgent,
    norm_cwd: &str,
    filter: &CwdFallbackFilter<'_>,
    budget: &mut ScanBudget,
) -> Option<(u64, PathBuf, String)> {
    let mut best: Option<(u64, PathBuf, String)> = None;
    match agent {
        VaultAgent::Claude => {
            let Ok(projects) = fs::read_dir(root.join("projects")) else {
                return None;
            };
            for proj in projects.take(512).flatten() {
                if !budget.take() {
                    break;
                }
                if !proj.file_type().is_ok_and(|t| t.is_dir())
                    || (!is_claude_mem_cwd(norm_cwd)
                        && is_claude_mem_project_dir(&proj.file_name().to_string_lossy()))
                {
                    continue;
                }
                if let Some((mtime, p, sid)) = newest_claude_in_dir(&proj.path(), norm_cwd, filter)
                    && best.as_ref().is_none_or(|b| mtime > b.0)
                {
                    best = Some((mtime, p, sid));
                }
            }
        }
        VaultAgent::Codex => {
            walk_codex_for_cwd(
                &root.join("sessions"),
                4,
                Some(""),
                norm_cwd,
                filter,
                &mut best,
                budget,
            );
        }
        VaultAgent::Agy => {
            for cand in agy_candidate_dirs(root, true) {
                scan_agy_brain_for_cwd(&cand, norm_cwd, filter, &mut best, budget);
                if let Ok(files) = fs::read_dir(cand.join("sessions")) {
                    for file in files.take(128).flatten() {
                        if !budget.take() {
                            break;
                        }
                        let p = file.path();
                        if p.extension().is_some_and(|e| e == "jsonl")
                            && let Some(mtime) = file_mtime(&p)
                            && best.as_ref().is_none_or(|b| mtime > b.0)
                            && let Some((sid, file_cwd)) = peek_jsonl_id_and_cwd(&p)
                            && cwds_match(norm_cwd, &file_cwd)
                            && filter.allows(&p, &sid)
                        {
                            best = Some((mtime, p, sid));
                        }
                    }
                }
            }
        }
        VaultAgent::OpenCode => {
            for path in super::opencode_sqlite::candidates(root) {
                if !budget.take() {
                    break;
                }
                if let Ok(batch) = super::opencode_sqlite::read(&path, None, false) {
                    for session in batch.sessions {
                        if cwds_match(norm_cwd, &session.cwd)
                            && !filter.claimed_ids.contains(&session.id)
                            && filter
                                .min_birth_secs
                                .is_none_or(|birth| session.created >= birth.saturating_sub(2))
                            && best.as_ref().is_none_or(|b| session.modified > b.0)
                        {
                            best = Some((session.modified, path.clone(), session.id));
                        }
                    }
                }
            }
            for base in opencode_candidate_bases(root) {
                if !fs::symlink_metadata(&base)
                    .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
                {
                    continue;
                }
                let Ok(entries) = fs::read_dir(&base) else {
                    continue;
                };
                for entry in entries.take(256).flatten() {
                    if !budget.take() {
                        break;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    let p = entry.path();
                    if ft.is_file() {
                        consider_opencode_session_file(&p, norm_cwd, filter, &mut best);
                    } else if ft.is_dir()
                        && let Ok(nested) = fs::read_dir(&p)
                    {
                        for child in nested.take(128).flatten() {
                            if !budget.take() {
                                break;
                            }
                            if child
                                .file_type()
                                .is_ok_and(|kind| !kind.is_symlink() && kind.is_file())
                            {
                                consider_opencode_session_file(
                                    &child.path(),
                                    norm_cwd,
                                    filter,
                                    &mut best,
                                );
                            }
                        }
                    }
                }
            }
        }
        VaultAgent::Pi => {
            for base in pi_session_dirs(root) {
                let Ok(entries) = fs::read_dir(&base) else {
                    continue;
                };
                for entry in entries.take(512).flatten() {
                    if !budget.take() {
                        break;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    let p = entry.path();
                    if ft.is_dir() {
                        if let Some((mtime, found, sid)) =
                            newest_claude_in_dir(&p, norm_cwd, filter)
                            && best.as_ref().is_none_or(|b| mtime > b.0)
                        {
                            best = Some((mtime, found, sid));
                        }
                    } else if ft.is_file()
                        && p.extension().is_some_and(|e| e == "jsonl")
                        && let Some(mtime) = file_mtime(&p)
                        && best.as_ref().is_none_or(|b| mtime > b.0)
                        && let Some((sid, file_cwd)) = peek_jsonl_id_and_cwd(&p)
                        && cwds_match(norm_cwd, &file_cwd)
                        && filter.allows(&p, &sid)
                    {
                        best = Some((mtime, p, sid));
                    }
                }
            }
        }
    }
    best
}

/// Codex keeps rollouts under `sessions/YYYY/MM/DD`. Walk newest-first: NTFS lists names
/// ascending, so the shared budget used to run out in old days before reaching today.
/// `period` is the canonical date so far (`""`, `YYYY`, `YYYY-MM`); `None` below other names.
fn walk_codex_for_cwd(
    dir: &Path,
    depth: usize,
    period: Option<&str>,
    norm_cwd: &str,
    filter: &CwdFallbackFilter<'_>,
    best: &mut Option<(u64, PathBuf, String)>,
    budget: &mut ScanBudget,
) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.take(65_536).flatten().collect();
    entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.file_name()));
    for entry in entries {
        if !budget.take() {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            let digits = if depth == 4 { 4 } else { 2 };
            let child = entry
                .file_name()
                .to_str()
                .filter(|name| name.len() == digits && name.bytes().all(|b| b.is_ascii_digit()))
                .zip(period)
                .map(|(name, period)| {
                    if period.is_empty() {
                        name.to_owned()
                    } else {
                        format!("{period}-{name}")
                    }
                });
            if child
                .as_deref()
                .is_some_and(|child| filter.predates_codex_period(child))
            {
                continue;
            }
            walk_codex_for_cwd(
                &p,
                depth - 1,
                child.as_deref(),
                norm_cwd,
                filter,
                best,
                budget,
            );
        } else if ft.is_file()
            && p.extension().is_some_and(|e| e == "jsonl")
            && let Some(mtime) = file_mtime(&p)
            && best.as_ref().is_none_or(|b| mtime > b.0)
            && let Some((sid, file_cwd)) = peek_jsonl_id_and_cwd(&p)
            && cwds_match(norm_cwd, &file_cwd)
            && filter.allows(&p, &sid)
        {
            *best = Some((mtime, p, sid));
        }
    }
}

fn scan_agy_brain_for_cwd(
    cand: &Path,
    norm_cwd: &str,
    filter: &CwdFallbackFilter<'_>,
    best: &mut Option<(u64, PathBuf, String)>,
    budget: &mut ScanBudget,
) {
    let Ok(brain_dir) = fs::read_dir(cand.join("brain")) else {
        return;
    };
    let mut transcripts: Vec<(u64, PathBuf, String)> = Vec::new();
    for entry in brain_dir.take(1024).flatten() {
        if !budget.take() {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let conv_id = entry.file_name().to_string_lossy().into_owned();
        let conv_dir = entry.path();
        let logs = conv_dir.join(".system_generated/logs");
        let Some(p) = [
            logs.join("transcript_full.jsonl"),
            logs.join("transcript.jsonl"),
            conv_dir.join("transcript.jsonl"),
        ]
        .into_iter()
        .find(|p| p.is_file()) else {
            continue;
        };
        if !filter.allows(&p, &conv_id) {
            continue;
        }
        let Some(mtime) = file_mtime(&p) else {
            continue;
        };
        if best.as_ref().is_some_and(|b| mtime <= b.0) {
            continue;
        }
        transcripts.push((mtime, p, conv_id));
    }
    if transcripts.is_empty() {
        return;
    }
    transcripts.sort_by_key(|a| std::cmp::Reverse(a.0));
    let (by_id, by_display) = read_agy_history_tail(&cand.join("history.jsonl"));
    for (mtime, p, conv_id) in transcripts.into_iter().take(32) {
        if best.as_ref().is_some_and(|b| mtime <= b.0) {
            break;
        }
        if by_id.get(&conv_id).is_some_and(|w| cwds_match(norm_cwd, w))
            || peek_agy_transcript_cwd(&p, &by_display).is_some_and(|w| cwds_match(norm_cwd, &w))
        {
            *best = Some((mtime, p, conv_id));
            break;
        }
    }
}

fn read_agy_history_tail(path: &Path) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut by_id = BTreeMap::new();
    let mut by_display = BTreeMap::new();
    let Ok(mut file) = File::open(path) else {
        return (by_id, by_display);
    };
    if let Ok(len) = file.metadata().map(|m| m.len())
        && len > 128 * 1024
    {
        file.seek(SeekFrom::Start(len - 128 * 1024)).ok();
    }
    let mut reader = BufReader::with_capacity(8192, file.take(128 * 1024));
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).ok().unwrap_or(0) > 0 {
        if let Ok(v) = serde_json::from_slice::<Value>(&line)
            && let Some(ws) = v
                .get("workspace")
                .or_else(|| v.get("cwd"))
                .and_then(Value::as_str)
            && !ws.trim().is_empty()
        {
            let norm = normalize_path(ws.trim());
            if let Some(cid) = v
                .get("conversationId")
                .or_else(|| v.get("id"))
                .and_then(Value::as_str)
                && !cid.trim().is_empty()
            {
                by_id.insert(cid.trim().to_owned(), norm.clone());
            }
            if let Some(disp) = v
                .get("display")
                .or_else(|| v.get("title"))
                .and_then(Value::as_str)
                && !disp.trim().is_empty()
            {
                by_display.insert(disp.trim().to_owned(), norm);
            }
        }
        line.clear();
    }
    (by_id, by_display)
}

fn peek_agy_transcript_cwd(path: &Path, by_display: &BTreeMap<String, String>) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(8192, file.take(64 * 1024));
    let mut line = Vec::new();
    for _ in 0..16 {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some(cwd) = extract_agy_workspace_from_record(&v) {
            return Some(cwd);
        }
        if let Some(content) = v
            .get("content")
            .or_else(|| v.get("text"))
            .and_then(Value::as_str)
        {
            let req = extract_agy_user_request(content);
            if !req.is_empty()
                && let Some(ws) = by_display.get(req.trim())
            {
                return Some(ws.clone());
            }
        }
    }
    None
}

fn consider_opencode_session_file(
    p: &Path,
    norm_cwd: &str,
    filter: &CwdFallbackFilter<'_>,
    best: &mut Option<(u64, PathBuf, String)>,
) {
    if p.extension().is_some_and(|e| e == "jsonl" || e == "json")
        && let Some(mtime) = file_mtime(p)
        && best.as_ref().is_none_or(|b| mtime > b.0)
        && let Some((sid, file_cwd)) = peek_opencode_session_id_and_cwd(p)
        && cwds_match(norm_cwd, &file_cwd)
        && filter.allows(p, &sid)
    {
        *best = Some((mtime, p.to_path_buf(), sid));
    }
}

fn peek_opencode_session_id_and_cwd(path: &Path) -> Option<(String, String)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    if path.extension().is_some_and(|e| e == "json") {
        let mut remaining = MAX_POLL_BYTES;
        if let Ok(v) = read_json_bounded(path, &mut remaining)
            && v.is_object()
        {
            if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let sid = v
                .get("sessionId")
                .or_else(|| v.get("conversationId"))
                .or_else(|| v.get("id"))
                .or_else(|| v.get("payload").and_then(|p| p.get("id")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(
                    || {
                        path.file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_owned()
                    },
                    str::to_owned,
                );
            let cwd = v
                .get("cwd")
                .or_else(|| v.get("directory"))
                .or_else(|| v.get("workspace"))
                .or_else(|| v.get("path"))
                .or_else(|| v.get("project").and_then(|p| p.get("worktree")))
                .or_else(|| v.get("payload").and_then(|p| p.get("cwd")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)?;
            return Some((sid, cwd));
        }
    }
    peek_jsonl_id_and_cwd(path)
}

fn peek_jsonl_id_and_cwd(path: &Path) -> Option<(String, String)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(8192, file.take(256 * 1024));
    let mut line = Vec::new();
    let mut sid = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned();
    let mut cwd = String::new();
    for _ in 0..64 {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let is_session_header = matches!(
            v.get("type").and_then(Value::as_str),
            Some("session" | "session_meta")
        );
        if let Some(s) = v
            .get("sessionId")
            .or_else(|| v.get("conversationId"))
            .or_else(|| {
                if is_session_header || sid.is_empty() {
                    v.get("id")
                        .or_else(|| v.get("payload").and_then(|p| p.get("id")))
                } else {
                    None
                }
            })
            .and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            s.trim().clone_into(&mut sid);
        }
        if let Some(c) = v
            .get("cwd")
            .or_else(|| v.get("directory"))
            .or_else(|| v.get("workspace"))
            .or_else(|| v.get("payload").and_then(|p| p.get("cwd")))
            .and_then(Value::as_str)
            && !c.trim().is_empty()
        {
            c.trim().clone_into(&mut cwd);
            break;
        }
        if let Some(extracted) = extract_agy_workspace_from_record(&v) {
            cwd = extracted;
            break;
        }
    }
    if cwd.is_empty() {
        None
    } else {
        Some((sid, cwd))
    }
}

fn file_mtime(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn file_birth_or_mtime(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    meta.created()
        .or_else(|_| meta.modified())
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn parse_line_into_items(agent: VaultAgent, v: &Value, out: &mut Vec<ChatItem>) {
    let start = out.len();
    match agent {
        VaultAgent::Claude => parse_claude_line(v, out),
        VaultAgent::Codex => parse_codex_line(v, out),
        VaultAgent::Agy => parse_agy_line(v, out),
        VaultAgent::OpenCode => {
            let mut remaining = MAX_POLL_BYTES;
            parse_opencode_value(v, None, out, &mut remaining, None);
        }
        VaultAgent::Pi => parse_pi_line(v, out),
    }
    for item in out
        .iter_mut()
        .skip(start)
        .filter(|item| item.kind == ChatItemKind::User)
    {
        take_leading_image_paths(item);
    }
    let at = record_time(v);
    if !at.is_empty() {
        for item in out.iter_mut().skip(start) {
            if item.at.is_empty() {
                item.at.clone_from(&at);
            }
        }
    }
}

/// 한 레코드의 시각. Claude·Codex는 `timestamp`, Agy는 `created_at`, `OpenCode`는 `time.created`다.
fn record_time(v: &Value) -> String {
    for val in [
        v.get("timestamp"),
        v.get("created_at"),
        v.get("time").and_then(|t| t.get("created")),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return bounded(trimmed, 64);
            }
        } else if let Some(num) = val.as_u64() {
            return bounded(&num.to_string(), 64);
        } else if let Some(num) = val.as_i64().filter(|&n| n >= 0) {
            return bounded(&num.to_string(), 64);
        }
    }
    String::new()
}

/// Looks up the default context window size (in tokens) for a model identifier.
#[must_use]
pub(crate) fn model_context_window_tokens(model: &str) -> u64 {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return 0;
    }
    if lower.contains("[1m]")
        || lower.ends_with("-1m")
        || lower.ends_with(":1m")
        || lower.contains("1m-context")
        || lower.contains("1m context")
        || lower.contains("opus-4-7")
        || lower.contains("opus-4.7")
        || lower.contains("opus 4.7")
        || lower.contains("opus-5")
        || lower.contains("opus 5")
        || lower.contains("sonnet-5")
        || lower.contains("sonnet 5")
        || lower.contains("fable-5")
        || lower.contains("fable 5")
        || lower.contains("haiku-5")
        || lower.contains("haiku 5")
    {
        return 1_000_000;
    }
    if lower.contains("claude")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
    {
        return 200_000;
    }
    if lower.contains("gemini") || lower.contains("carbon") {
        return 1_000_000;
    }
    if lower.contains("gpt-4.1") {
        return 1_000_000;
    }
    if lower.contains("gpt-5") {
        return 400_000;
    }
    if lower.contains("gpt-4o") || lower.contains("deepseek") || lower.contains("qwen") {
        return 128_000;
    }
    if lower.contains("codex")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        return 200_000;
    }
    0
}

fn json_u64_opt(v: &Value, key: &str) -> Option<u64> {
    let val = v.get(key)?;
    if let Some(n) = val.as_u64() {
        Some(n)
    } else if let Some(n) = val.as_i64().filter(|&n| n >= 0) {
        u64::try_from(n).ok()
    } else {
        None
    }
}

fn json_u64(v: &Value, key: &str) -> u64 {
    json_u64_opt(v, key).unwrap_or(0)
}

fn parse_record_timestamp_ms(v: &Value) -> u64 {
    let candidates = [
        v.get("timestamp"),
        v.get("created_at"),
        v.get("time").and_then(|t| t.get("completed")),
        v.get("time").and_then(|t| t.get("created")),
        v.get("message").and_then(|m| m.get("timestamp")),
    ];
    for val in candidates.into_iter().flatten() {
        if let Some(n) = val.as_u64() {
            return if n < 10_000_000_000 {
                n.saturating_mul(1_000)
            } else {
                n
            };
        }
        if let Some(n) = val.as_i64().filter(|&n| n > 0)
            && let Ok(u) = u64::try_from(n)
        {
            return if u < 10_000_000_000 {
                u.saturating_mul(1_000)
            } else {
                u
            };
        }
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if let Ok(n) = trimmed.parse::<u64>() {
                return if n < 10_000_000_000 {
                    n.saturating_mul(1_000)
                } else {
                    n
                };
            }
            if let Some(secs) = krill_proto::time::parse_rfc3339_epoch(trimmed)
                && let Ok(u) = u64::try_from(secs)
            {
                return u.saturating_mul(1_000);
            }
        }
    }
    0
}

fn extract_record_model(agent: VaultAgent, v: &Value) -> Option<String> {
    let raw = match agent {
        VaultAgent::Claude => v
            .get("message")
            .and_then(|m| m.get("model"))
            .or_else(|| v.get("model"))
            .and_then(Value::as_str),
        VaultAgent::Codex => v
            .get("payload")
            .and_then(|p| {
                p.get("model")
                    .or_else(|| p.get("info").and_then(|i| i.get("model")))
            })
            .or_else(|| v.get("model"))
            .and_then(Value::as_str),
        VaultAgent::OpenCode => v
            .get("modelID")
            .and_then(Value::as_str)
            .or_else(|| v.get("model").and_then(Value::as_str))
            .or_else(|| {
                v.get("model")
                    .and_then(|m| m.get("modelID"))
                    .and_then(Value::as_str)
            }),
        VaultAgent::Pi => v
            .get("message")
            .and_then(|m| m.get("model"))
            .or_else(|| v.get("modelId"))
            .or_else(|| v.get("model"))
            .and_then(Value::as_str),
        VaultAgent::Agy => v
            .get("model")
            .or_else(|| v.get("modelVersion"))
            .and_then(Value::as_str),
    };
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('<'))
        .map(|s| bounded(s, MAX_TEXT))
}

#[derive(Default)]
struct MaxModelWindows {
    by_model: BTreeMap<String, u64>,
}

impl MaxModelWindows {
    fn observe(&mut self, usage: &ContextUsageSnapshot) {
        if !usage.model.is_empty() && usage.context_window_tokens > 0 {
            let entry = self.by_model.entry(usage.model.clone()).or_insert(0);
            if usage.context_window_tokens > *entry {
                *entry = usage.context_window_tokens;
            }
        }
    }

    fn apply_if_inferred(&self, usage: &mut ContextUsageSnapshot, explicit_window: bool) {
        if !explicit_window
            && let Some(&max_win) = self.by_model.get(&usage.model)
            && max_win > usage.context_window_tokens
        {
            usage.context_window_tokens = max_win;
        }
    }
}

fn fill_missing_usage_model(usage: &mut ContextUsageSnapshot, observed_model: Option<&str>) {
    if usage.model.is_empty()
        && let Some(model) = observed_model
    {
        usage.model = bounded(model, MAX_TEXT);
    }
    if usage.context_window_tokens == 0 && !usage.model.is_empty() {
        usage.context_window_tokens = model_context_window_tokens(&usage.model);
        widen_overflowed_window(usage);
    }
}

/// A turn cannot read more than its window, so usage past a model-name guess proves a larger
/// window. Claude transcripts name a bare model (e.g. `claude-sonnet-4-5`) even when the
/// account runs it at 1M.
fn widen_overflowed_window(usage: &mut ContextUsageSnapshot) {
    let used = usage.used_tokens();
    if usage.context_window_tokens != 0 && used > usage.context_window_tokens {
        usage.context_window_tokens = used.max(1_000_000);
    }
}

/// Extracts real-time turn context usage from a single provider transcript record.
#[cfg(all(test, unix))]
#[must_use]
pub(crate) fn extract_context_usage_from_record(
    agent: VaultAgent,
    v: &Value,
) -> Option<ContextUsageSnapshot> {
    extract_context_usage_with_flag(agent, v).map(|(usage, _)| usage)
}

fn extract_context_usage_with_flag(
    agent: VaultAgent,
    v: &Value,
) -> Option<(ContextUsageSnapshot, bool)> {
    let (mut usage, explicit_window) = extract_context_usage_raw(agent, v)?;
    if !explicit_window {
        widen_overflowed_window(&mut usage);
    }
    Some((usage, explicit_window))
}

fn extract_context_usage_raw(agent: VaultAgent, v: &Value) -> Option<(ContextUsageSnapshot, bool)> {
    let captured_at_ms = parse_record_timestamp_ms(v);
    match agent {
        VaultAgent::Claude => {
            if ["isSidechain", "isCompactSummary"]
                .iter()
                .any(|k| v.get(*k).and_then(Value::as_bool) == Some(true))
            {
                return None;
            }
            let msg = v.get("message").unwrap_or(v);
            let usage = msg.get("usage")?;
            let model = extract_record_model(agent, v).unwrap_or_default();
            let explicit_window = json_u64_opt(usage, "context_window")
                .or_else(|| json_u64_opt(v, "context_window"))
                .filter(|&w| w > 0);
            let window = explicit_window.unwrap_or_else(|| model_context_window_tokens(&model));
            let snap = ContextUsageSnapshot {
                input_tokens: json_u64(usage, "input_tokens"),
                cache_creation_input_tokens: json_u64(usage, "cache_creation_input_tokens"),
                cache_read_input_tokens: json_u64(usage, "cache_read_input_tokens"),
                output_tokens: json_u64(usage, "output_tokens"),
                context_window_tokens: window,
                model,
                captured_at_ms,
            };
            snap.has_usage()
                .then_some((snap, explicit_window.is_some()))
        }
        VaultAgent::Codex => {
            let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
            if rec_type == "event_msg"
                && let Some(payload) = v.get("payload")
                && payload.get("type").and_then(Value::as_str) == Some("token_count")
            {
                let info = payload.get("info")?;
                let usage = info.get("last_token_usage")?;
                let raw_input = json_u64(usage, "input_tokens");
                let cached = json_u64(usage, "cached_input_tokens")
                    .max(json_u64(usage, "cache_read_input_tokens"));
                let cache_create = json_u64(usage, "cache_creation_input_tokens");
                let model = extract_record_model(agent, v).unwrap_or_default();
                let explicit_window = json_u64_opt(info, "model_context_window")
                    .or_else(|| json_u64_opt(payload, "model_context_window"))
                    .filter(|&w| w > 0);
                let window = explicit_window.unwrap_or_else(|| model_context_window_tokens(&model));
                // In OpenAI/Codex usage payloads, `input_tokens` already includes `cached_input_tokens`.
                let snap = ContextUsageSnapshot {
                    input_tokens: raw_input.saturating_sub(cached),
                    cache_creation_input_tokens: cache_create,
                    cache_read_input_tokens: cached,
                    output_tokens: json_u64(usage, "output_tokens"),
                    context_window_tokens: window,
                    model,
                    captured_at_ms,
                };
                return snap
                    .has_usage()
                    .then_some((snap, explicit_window.is_some()));
            }
            let usage = v
                .get("usage")
                .or_else(|| v.get("payload").and_then(|p| p.get("usage")))?;
            let raw_input = json_u64(usage, "input_tokens");
            let cached = json_u64(usage, "cached_input_tokens")
                .max(json_u64(usage, "cache_read_input_tokens"));
            let model = extract_record_model(agent, v).unwrap_or_default();
            let explicit_window = json_u64_opt(usage, "model_context_window").filter(|&w| w > 0);
            let window = explicit_window.unwrap_or_else(|| model_context_window_tokens(&model));
            let snap = ContextUsageSnapshot {
                input_tokens: raw_input.saturating_sub(cached),
                cache_creation_input_tokens: json_u64(usage, "cache_creation_input_tokens"),
                cache_read_input_tokens: cached,
                output_tokens: json_u64(usage, "output_tokens"),
                context_window_tokens: window,
                model,
                captured_at_ms,
            };
            snap.has_usage()
                .then_some((snap, explicit_window.is_some()))
        }
        VaultAgent::OpenCode => {
            let tokens = v.get("tokens")?;
            let cache = tokens.get("cache");
            let model = extract_record_model(agent, v).unwrap_or_default();
            let explicit_window = json_u64_opt(tokens, "context_window").filter(|&w| w > 0);
            let window = explicit_window.unwrap_or_else(|| model_context_window_tokens(&model));
            let snap = ContextUsageSnapshot {
                input_tokens: json_u64(tokens, "input"),
                cache_creation_input_tokens: cache
                    .map_or(0, |c| json_u64(c, "write"))
                    .max(json_u64(tokens, "cache_creation_input_tokens")),
                cache_read_input_tokens: cache
                    .map_or(0, |c| json_u64(c, "read"))
                    .max(json_u64(tokens, "cache_read_input_tokens")),
                output_tokens: json_u64(tokens, "output"),
                context_window_tokens: window,
                model,
                captured_at_ms,
            };
            snap.has_usage()
                .then_some((snap, explicit_window.is_some()))
        }
        VaultAgent::Pi => {
            let msg = v.get("message").unwrap_or(v);
            let usage = msg.get("usage")?;
            let model = extract_record_model(agent, v).unwrap_or_default();
            let explicit_window = json_u64_opt(usage, "contextWindow")
                .or_else(|| json_u64_opt(usage, "context_window"))
                .filter(|&w| w > 0);
            let window = explicit_window.unwrap_or_else(|| model_context_window_tokens(&model));
            let snap = ContextUsageSnapshot {
                input_tokens: json_u64(usage, "input").max(json_u64(usage, "input_tokens")),
                cache_creation_input_tokens: json_u64(usage, "cacheWrite")
                    .max(json_u64(usage, "cache_creation_input_tokens")),
                cache_read_input_tokens: json_u64(usage, "cacheRead")
                    .max(json_u64(usage, "cache_read_input_tokens")),
                output_tokens: json_u64(usage, "output").max(json_u64(usage, "output_tokens")),
                context_window_tokens: window,
                model,
                captured_at_ms,
            };
            snap.has_usage()
                .then_some((snap, explicit_window.is_some()))
        }
        VaultAgent::Agy => {
            let usage = v
                .get("usageMetadata")
                .or_else(|| v.get("usage"))
                .or_else(|| v.get("token_usage"))
                .unwrap_or(v);
            let model = extract_record_model(agent, v).unwrap_or_default();
            let explicit_window = json_u64_opt(usage, "context_window")
                .or_else(|| json_u64_opt(v, "context_window"))
                .filter(|&w| w > 0);
            let window = explicit_window.unwrap_or_else(|| model_context_window_tokens(&model));
            let (input_tokens, cache_creation, cache_read, output_tokens) =
                if usage.get("promptTokenCount").is_some() {
                    let prompt = json_u64(usage, "promptTokenCount");
                    let cached = json_u64(usage, "cachedContentTokenCount");
                    (
                        prompt.saturating_sub(cached),
                        0,
                        cached,
                        json_u64(usage, "candidatesTokenCount"),
                    )
                } else {
                    (
                        json_u64(usage, "input_tokens"),
                        json_u64(usage, "cache_creation_input_tokens"),
                        json_u64(usage, "cache_read_input_tokens")
                            .max(json_u64(usage, "cache_read_tokens")),
                        json_u64(usage, "output_tokens"),
                    )
                };
            let snap = ContextUsageSnapshot {
                input_tokens,
                cache_creation_input_tokens: cache_creation,
                cache_read_input_tokens: cache_read,
                output_tokens,
                context_window_tokens: window,
                model,
                captured_at_ms,
            };
            snap.has_usage()
                .then_some((snap, explicit_window.is_some()))
        }
    }
}

/// Returns `true` when a Claude JSONL record opens a user-visible conversation turn under the
/// exact filtering rules of [`parse_claude_line`] (excluding `isMeta`, `isSidechain`,
/// `isCompactSummary`, pure `tool_result` records, injected runtime context such as
/// `<command-name>` / `<local-command-stdout>` / `<local-command-caveat>` / `<system-reminder>`,
/// and records whose cleaned user text and image paths are empty).
pub(crate) fn is_claude_user_turn_record(v: &Value) -> bool {
    if ["isMeta", "isSidechain", "isCompactSummary"]
        .iter()
        .any(|k| v.get(*k).and_then(Value::as_bool) == Some(true))
    {
        return false;
    }
    let rec_type = v
        .get("type")
        .or_else(|| v.get("role"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if rec_type != "user" {
        return false;
    }
    let msg = v.get("message").unwrap_or(v);
    let mut items = Vec::new();
    parse_content_blocks(ChatItemKind::User, msg, &mut items);
    items.iter().any(|item| item.kind == ChatItemKind::User)
}

fn parse_claude_line(v: &Value, out: &mut Vec<ChatItem>) {
    // 압축 요약(`isCompactSummary`)은 모델용 컨텍스트라 Claude Code 화면에도 나오지 않는다.
    if ["isSidechain", "isCompactSummary"]
        .iter()
        .any(|k| v.get(*k).and_then(Value::as_bool) == Some(true))
    {
        return;
    }
    let rec_type = v
        .get("type")
        .or_else(|| v.get("role"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let msg = v.get("message").unwrap_or(v);
    if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
        // Claude Code follows a prompt with pasted images by a meta record naming each file
        // (`[Image: source: …]`). Only those paths are kept; the poll folds them into the prompt.
        if rec_type == "user" {
            let paths = content_image_paths(msg);
            if !paths.is_empty() {
                let mut item = ChatItem::default();
                add_image_paths(&mut item, &paths);
                push_item(out, item);
            }
        }
        return;
    }
    match rec_type {
        "user" => parse_content_blocks(ChatItemKind::User, msg, out),
        "assistant" => parse_content_blocks(ChatItemKind::Assistant, msg, out),
        "thinking" | "reasoning" => {
            if let Some(t) = v
                .get("thinking")
                .or_else(|| v.get("text"))
                .or_else(|| v.get("content"))
                .and_then(Value::as_str)
            {
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::Reasoning,
                        text: bounded(t.trim(), MAX_CHAT_TEXT),
                        ..ChatItem::default()
                    },
                );
            }
        }
        _ => {}
    }
}

fn parse_codex_line(v: &Value, out: &mut Vec<ChatItem>) {
    let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
    if rec_type == "response_item"
        && let Some(payload) = v.get("payload")
    {
        let p_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match p_type {
            "reasoning" => {
                let mut parts = Vec::new();
                if let Some(summary) = payload.get("summary").and_then(Value::as_array) {
                    for s in summary {
                        if let Some(t) = s
                            .get("text")
                            .or_else(|| s.get("summary_text"))
                            .and_then(Value::as_str)
                            && !t.trim().is_empty()
                        {
                            parts.push(t.trim().to_owned());
                        }
                    }
                }
                if parts.is_empty()
                    && let Some(t) = payload.get("text").and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    parts.push(t.trim().to_owned());
                }
                if !parts.is_empty() {
                    push_item(
                        out,
                        ChatItem {
                            kind: ChatItemKind::Reasoning,
                            text: bounded(&parts.join("\n"), MAX_CHAT_TEXT),
                            ..ChatItem::default()
                        },
                    );
                }
            }
            "message" => {
                let role = payload
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user");
                if role == "developer" || role == "system" {
                    return;
                }
                let kind = if role == "assistant" {
                    ChatItemKind::Assistant
                } else {
                    ChatItemKind::User
                };
                parse_content_blocks(kind, payload, out);
            }
            "function_call" | "custom_tool_call" => {
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let raw_args = payload.get("arguments").or_else(|| payload.get("input"));
                let parsed_args = match raw_args {
                    Some(Value::String(s)) => serde_json::from_str::<Value>(s)
                        .unwrap_or_else(|_| Value::String(s.clone())),
                    Some(other) => other.clone(),
                    None => Value::Null,
                };
                emit_tool_or_special(name, call_id, &parsed_args, out);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let output = payload.get("output").map(value_summary).unwrap_or_default();
                let is_error = output.starts_with("Process exited with code ")
                    && !output.starts_with("Process exited with code 0");
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::ToolResult,
                        tool_id: bounded(call_id, MAX_TEXT),
                        text: bounded(&output, MAX_CHAT_TEXT),
                        is_error,
                        ..ChatItem::default()
                    },
                );
            }
            _ => {}
        }
        return;
    }

    if rec_type == "event_msg"
        && let Some(payload) = v.get("payload")
    {
        let p_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match p_type {
            "user_message" | "agent_message" => {
                let kind = if p_type == "user_message" {
                    ChatItemKind::User
                } else {
                    ChatItemKind::Assistant
                };
                if let Some(msg) = payload
                    .get("message")
                    .or_else(|| payload.get("text"))
                    .and_then(Value::as_str)
                {
                    let cleaned = clean_user_or_assistant_text(kind, msg);
                    if !cleaned.is_empty() {
                        push_item(
                            out,
                            ChatItem {
                                kind,
                                text: bounded(&cleaned, MAX_CHAT_TEXT),
                                ..ChatItem::default()
                            },
                        );
                    }
                }
            }
            "agent_reasoning" => {
                if let Some(msg) = payload
                    .get("text")
                    .or_else(|| payload.get("message"))
                    .and_then(Value::as_str)
                {
                    push_item(
                        out,
                        ChatItem {
                            kind: ChatItemKind::Reasoning,
                            text: bounded(msg.trim(), MAX_CHAT_TEXT),
                            ..ChatItem::default()
                        },
                    );
                }
            }
            "exec_approval_request" | "apply_patch_approval_request" => {
                let cmd = payload
                    .get("command")
                    .or_else(|| payload.get("reason"))
                    .map(value_summary)
                    .unwrap_or_default();
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::Permission,
                        title: bounded(p_type, MAX_TEXT),
                        text: bounded(&cmd, MAX_CHAT_TEXT),
                        ..ChatItem::default()
                    },
                );
            }
            _ => {}
        }
        return;
    }

    if let Some(role) = v.get("role").and_then(Value::as_str) {
        if role == "developer" || role == "system" {
            return;
        }
        let kind = if role == "assistant" {
            ChatItemKind::Assistant
        } else {
            ChatItemKind::User
        };
        parse_content_blocks(kind, v, out);
    }
}

fn parse_agy_line(v: &Value, out: &mut Vec<ChatItem>) {
    let source = v.get("source").and_then(Value::as_str);
    let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
    let role = v.get("role").and_then(Value::as_str).unwrap_or("");
    let content = v
        .get("content")
        .or_else(|| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if source.is_some_and(|s| s.eq_ignore_ascii_case("SYSTEM"))
        && !content.contains("<USER_REQUEST>")
    {
        return;
    }
    let source = source.unwrap_or("");

    if let Some(thinking) = v
        .get("thinking")
        .or_else(|| v.get("thought"))
        .and_then(Value::as_str)
        && !thinking.trim().is_empty()
    {
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: bounded(thinking.trim(), MAX_CHAT_TEXT),
                ..ChatItem::default()
            },
        );
    }

    if matches!(source, "USER_EXPLICIT" | "USER")
        || matches!(rec_type, "USER_INPUT" | "REQUEST")
        || role == "user"
    {
        let req = extract_agy_user_request(content);
        let cleaned = clean_user_or_assistant_text(ChatItemKind::User, &req);
        if !cleaned.is_empty() {
            push_item(
                out,
                ChatItem {
                    kind: ChatItemKind::User,
                    text: bounded(&cleaned, MAX_CHAT_TEXT),
                    ..ChatItem::default()
                },
            );
        }
    } else if matches!(rec_type, "TOOL_RESULT" | "FUNCTION_RESPONSE" | "GENERIC") || role == "tool"
    {
        let tool_id = v
            .get("tool_call_id")
            .or_else(|| v.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let output = v
            .get("output")
            .or_else(|| v.get("content"))
            .or_else(|| v.get("error"))
            .map(value_summary)
            .unwrap_or_default();
        let has_error_value = v.get("error").is_some_and(|err| match err {
            Value::Null | Value::Bool(false) => false,
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        });
        let is_error = v.get("is_error").and_then(Value::as_bool) == Some(true)
            || v.get("status").and_then(Value::as_str) == Some("ERROR")
            || has_error_value;
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_id: bounded(tool_id, MAX_TEXT),
                text: bounded(&output, MAX_CHAT_TEXT),
                is_error,
                ..ChatItem::default()
            },
        );
    } else if (source == "MODEL" || rec_type == "PLANNER_RESPONSE" || role == "assistant")
        && !content.trim().is_empty()
    {
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: bounded(content.trim(), MAX_CHAT_TEXT),
                ..ChatItem::default()
            },
        );
    }

    for key in ["tool_calls", "function_calls", "toolCalls"] {
        if let Some(calls) = v.get(key).and_then(Value::as_array) {
            for call in calls {
                let name = call
                    .get("name")
                    .or_else(|| call.get("tool_name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                let args = call
                    .get("args")
                    .or_else(|| call.get("arguments"))
                    .or_else(|| call.get("input"))
                    .unwrap_or(&Value::Null);
                emit_tool_or_special(name, id, args, out);
            }
        }
    }
}

fn parse_opencode_value(
    v: &Value,
    storage_root: Option<&Path>,
    out: &mut Vec<ChatItem>,
    remaining: &mut u64,
    mut fingerprint: Option<&mut std::collections::hash_map::DefaultHasher>,
) {
    if let Some(arr) = v.get("messages").and_then(Value::as_array) {
        for item in arr {
            parse_opencode_message_record(
                item,
                storage_root,
                out,
                remaining,
                fingerprint.as_deref_mut(),
            );
        }
        return;
    }
    if v.get("role").is_some() || v.get("parts").is_some() || v.get("content").is_some() {
        parse_opencode_message_record(v, storage_root, out, remaining, fingerprint);
    }
}

fn parse_opencode_message_record(
    v: &Value,
    storage_root: Option<&Path>,
    out: &mut Vec<ChatItem>,
    remaining: &mut u64,
    fingerprint: Option<&mut std::collections::hash_map::DefaultHasher>,
) {
    let start = out.len();
    parse_opencode_message_record_inner(v, storage_root, out, remaining, fingerprint);
    let at = record_time(v);
    for item in out.iter_mut().skip(start) {
        if item.kind == ChatItemKind::User {
            take_leading_image_paths(item);
        }
        if item.at.is_empty() && !at.is_empty() {
            item.at.clone_from(&at);
        }
    }
}

fn parse_opencode_message_record_inner(
    v: &Value,
    storage_root: Option<&Path>,
    out: &mut Vec<ChatItem>,
    remaining: &mut u64,
    fingerprint: Option<&mut std::collections::hash_map::DefaultHasher>,
) {
    let role = v.get("role").and_then(Value::as_str).unwrap_or("user");
    if role == "developer" || role == "system" || role == "agent-switched" {
        return;
    }
    if role == "idle" {
        if v.get("outcome").and_then(Value::as_str) == Some("failed")
            && let Some(err) = v
                .get("error")
                .and_then(|e| {
                    e.as_str()
                        .or_else(|| e.get("message").and_then(Value::as_str))
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            push_item(
                out,
                ChatItem {
                    kind: ChatItemKind::Assistant,
                    text: bounded(err, MAX_CHAT_TEXT),
                    is_error: true,
                    ..ChatItem::default()
                },
            );
        }
        return;
    }
    let default_kind = if role == "assistant" {
        ChatItemKind::Assistant
    } else {
        ChatItemKind::User
    };
    if let Some(content_arr) = v.get("content").and_then(Value::as_array) {
        for block in content_arr {
            if block.is_object() {
                parse_opencode_part(default_kind, block, out);
            } else if let Some(s) = block.as_str() {
                let cleaned = clean_user_or_assistant_text(default_kind, s);
                if !cleaned.is_empty() {
                    push_item(
                        out,
                        ChatItem {
                            kind: default_kind,
                            text: bounded(&cleaned, MAX_CHAT_TEXT),
                            ..ChatItem::default()
                        },
                    );
                }
            }
        }
    } else {
        parse_content_blocks(default_kind, v, out);
    }
    if let Some(parts) = v.get("parts").and_then(Value::as_array) {
        for part in parts {
            parse_opencode_part(default_kind, part, out);
        }
    }
    if let (Some(sr), Some(msg_id)) = (storage_root, v.get("id").and_then(Value::as_str))
        && crate::agent::control::valid_session_id(msg_id)
    {
        let part_files = sorted_json_files(&sr.join("part").join(msg_id));
        if let Some(fp) = fingerprint {
            msg_id.hash(fp);
            part_files.len().hash(fp);
            for pf in &part_files {
                pf.hash(fp);
                crate::agent::control::cache::stamp(pf).hash(fp);
            }
        }
        for pf in part_files {
            if let Ok(pv) = read_json_bounded(&pf, remaining) {
                parse_opencode_part(default_kind, &pv, out);
            }
        }
    }
}

fn parse_opencode_part(default_kind: ChatItemKind, part: &Value, out: &mut Vec<ChatItem>) {
    let p_type = part.get("type").and_then(Value::as_str).unwrap_or("text");
    match p_type {
        "reasoning" | "thinking" => {
            if let Some(t) = part
                .get("text")
                .or_else(|| part.get("content"))
                .and_then(Value::as_str)
            {
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::Reasoning,
                        text: bounded(t.trim(), MAX_CHAT_TEXT),
                        ..ChatItem::default()
                    },
                );
            }
        }
        "tool" | "tool-invocation" | "tool_use" => {
            let name = part
                .get("tool")
                .or_else(|| part.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let id = part
                .get("callID")
                .or_else(|| part.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let state = part.get("state").unwrap_or(part);
            let input = state
                .get("input")
                .or_else(|| part.get("input"))
                .unwrap_or(&Value::Null);
            emit_tool_or_special(name, id, input, out);
            let result_text = state
                .get("output")
                .and_then(Value::as_str)
                .or_else(|| state.get("content").and_then(Value::as_str))
                .or_else(|| {
                    state.get("error").and_then(|e| {
                        e.as_str()
                            .or_else(|| e.get("message").and_then(Value::as_str))
                    })
                });
            if let Some(output) = result_text
                && !output.trim().is_empty()
            {
                let is_err = state.get("status").and_then(Value::as_str) == Some("error")
                    || (state.get("output").is_none()
                        && state.get("content").is_none()
                        && state.get("error").is_some());
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::ToolResult,
                        tool_name: bounded(name, MAX_TEXT),
                        tool_id: bounded(id, MAX_TEXT),
                        text: bounded(output.trim(), MAX_CHAT_TEXT),
                        is_error: is_err,
                        ..ChatItem::default()
                    },
                );
            }
        }
        _ => {
            if let Some(t) = part
                .get("text")
                .or_else(|| part.get("content"))
                .and_then(Value::as_str)
            {
                let cleaned = clean_user_or_assistant_text(default_kind, t);
                if !cleaned.is_empty() {
                    push_item(
                        out,
                        ChatItem {
                            kind: default_kind,
                            text: bounded(&cleaned, MAX_CHAT_TEXT),
                            ..ChatItem::default()
                        },
                    );
                }
            }
        }
    }
}

fn parse_pi_line(v: &Value, out: &mut Vec<ChatItem>) {
    let rec_type = v.get("type").and_then(Value::as_str).unwrap_or("");
    match rec_type {
        "message" => {
            let Some(msg) = v.get("message") else {
                return;
            };
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            match role {
                "user" => parse_content_blocks(ChatItemKind::User, msg, out),
                "assistant" => parse_pi_assistant_message(msg, out),
                "toolResult" | "tool_result" => parse_pi_tool_result(msg, out),
                "bashExecution" => parse_pi_bash_execution(msg, out),
                "custom" if msg.get("display").and_then(Value::as_bool) == Some(true) => {
                    parse_content_blocks(ChatItemKind::User, msg, out);
                }
                _ => {}
            }
        }
        "custom_message" if v.get("display").and_then(Value::as_bool) == Some(true) => {
            parse_content_blocks(ChatItemKind::User, v, out);
        }
        _ => {}
    }
}

fn parse_pi_assistant_message(msg: &Value, out: &mut Vec<ChatItem>) {
    let before = out.len();
    if let Some(content) = msg.get("content") {
        if let Some(s) = content.as_str() {
            let cleaned = clean_user_or_assistant_text(ChatItemKind::Assistant, s);
            if !cleaned.is_empty() {
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: bounded(&cleaned, MAX_CHAT_TEXT),
                        ..ChatItem::default()
                    },
                );
            }
        } else if let Some(arr) = content.as_array() {
            for block in arr {
                if let Some(s) = block.as_str() {
                    let cleaned = clean_user_or_assistant_text(ChatItemKind::Assistant, s);
                    if !cleaned.is_empty() {
                        push_item(
                            out,
                            ChatItem {
                                kind: ChatItemKind::Assistant,
                                text: bounded(&cleaned, MAX_CHAT_TEXT),
                                ..ChatItem::default()
                            },
                        );
                    }
                    continue;
                }
                let b_type = block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                match b_type.as_str() {
                    "thinking" | "reasoning" => {
                        if let Some(t) = block
                            .get("thinking")
                            .or_else(|| block.get("text"))
                            .or_else(|| block.get("content"))
                            .and_then(Value::as_str)
                        {
                            push_item(
                                out,
                                ChatItem {
                                    kind: ChatItemKind::Reasoning,
                                    text: bounded(t.trim(), MAX_CHAT_TEXT),
                                    ..ChatItem::default()
                                },
                            );
                        }
                    }
                    "toolcall" | "tool_call" | "tool_use" => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                        let args = block
                            .get("arguments")
                            .or_else(|| block.get("input"))
                            .or_else(|| block.get("args"))
                            .unwrap_or(&Value::Null);
                        emit_tool_or_special(name, id, args, out);
                    }
                    "image" => {}
                    _ => {
                        if let Some(t) = block
                            .get("text")
                            .or_else(|| block.get("content"))
                            .and_then(Value::as_str)
                        {
                            let cleaned = clean_user_or_assistant_text(ChatItemKind::Assistant, t);
                            if !cleaned.is_empty() {
                                push_item(
                                    out,
                                    ChatItem {
                                        kind: ChatItemKind::Assistant,
                                        text: bounded(&cleaned, MAX_CHAT_TEXT),
                                        ..ChatItem::default()
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    if out.len() == before
        && msg.get("stopReason").and_then(Value::as_str) == Some("error")
        && let Some(err) = msg.get("errorMessage").and_then(Value::as_str)
        && !err.trim().is_empty()
    {
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: bounded(err.trim(), MAX_CHAT_TEXT),
                is_error: true,
                ..ChatItem::default()
            },
        );
    }
}

fn parse_pi_tool_result(msg: &Value, out: &mut Vec<ChatItem>) {
    let tool_id = msg
        .get("toolCallId")
        .or_else(|| msg.get("tool_call_id"))
        .or_else(|| msg.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_name = msg
        .get("toolName")
        .or_else(|| msg.get("tool_name"))
        .or_else(|| msg.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_error = msg
        .get("isError")
        .or_else(|| msg.get("is_error"))
        .and_then(Value::as_bool)
        == Some(true);
    let text = match msg.get("content") {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Array(arr)) => {
            let mut parts = Vec::new();
            let mut saw_image = false;
            for item in arr {
                if let Some(s) = item.as_str() {
                    if !s.trim().is_empty() {
                        parts.push(s.trim().to_owned());
                    }
                } else if item
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("image"))
                {
                    saw_image = true;
                } else if let Some(t) = item
                    .get("text")
                    .or_else(|| item.get("content"))
                    .and_then(Value::as_str)
                    && !t.trim().is_empty()
                {
                    parts.push(t.trim().to_owned());
                }
            }
            if parts.is_empty() && saw_image {
                "[image]".to_owned()
            } else {
                parts.join("\n")
            }
        }
        Some(other) => value_summary(other),
        None => String::new(),
    };
    push_item(
        out,
        ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_name: bounded(tool_name, MAX_TEXT),
            tool_id: bounded(tool_id, MAX_TEXT),
            text: bounded(&text, MAX_CHAT_TEXT),
            is_error,
            ..ChatItem::default()
        },
    );
}

fn parse_pi_bash_execution(msg: &Value, out: &mut Vec<ChatItem>) {
    let command = msg
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !command.is_empty() {
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_name: "bash".to_owned(),
                text: bounded(command, MAX_CHAT_TEXT),
                ..ChatItem::default()
            },
        );
    }
    let output = msg
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let cancelled = msg.get("cancelled").and_then(Value::as_bool) == Some(true);
    let exit_nonzero = msg
        .get("exitCode")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0);
    if !output.is_empty() || cancelled || exit_nonzero {
        let text = if output.is_empty() && cancelled {
            "Cancelled"
        } else {
            output
        };
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::ToolResult,
                tool_name: "bash".to_owned(),
                text: bounded(text, MAX_CHAT_TEXT),
                is_error: cancelled || exit_nonzero,
                ..ChatItem::default()
            },
        );
    }
}

/// Image paths named by a record's text content (a string or text blocks).
fn content_image_paths(record: &Value) -> Vec<String> {
    let Some(content) = record.get("content") else {
        return Vec::new();
    };
    if let Some(s) = content.as_str() {
        return user_image_paths(s);
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| {
            block
                .as_str()
                .or_else(|| block.get("text").and_then(Value::as_str))
        })
        .flat_map(user_image_paths)
        .collect()
}

fn parse_content_blocks(default_kind: ChatItemKind, record: &Value, out: &mut Vec<ChatItem>) {
    let start = out.len();
    parse_content_blocks_inner(default_kind, record, out);
    if default_kind != ChatItemKind::User {
        return;
    }
    let paths = content_image_paths(record);
    if paths.is_empty() {
        return;
    }
    if let Some(user) = out
        .get_mut(start..)
        .and_then(|added| added.iter_mut().find(|i| i.kind == ChatItemKind::User))
    {
        add_image_paths(user, &paths);
    } else {
        let mut item = ChatItem::default();
        add_image_paths(&mut item, &paths);
        push_item(out, item);
    }
}

fn parse_content_blocks_inner(default_kind: ChatItemKind, record: &Value, out: &mut Vec<ChatItem>) {
    let Some(content) = record
        .get("content")
        .or_else(|| record.get("text"))
        .or_else(|| record.get("message"))
    else {
        return;
    };
    if let Some(s) = content.as_str() {
        let cleaned = clean_user_or_assistant_text(default_kind, s);
        if !cleaned.is_empty() {
            push_item(
                out,
                ChatItem {
                    kind: default_kind,
                    text: bounded(&cleaned, MAX_CHAT_TEXT),
                    ..ChatItem::default()
                },
            );
        }
        return;
    }
    let Some(arr) = content.as_array() else {
        return;
    };
    for block in arr {
        if let Some(s) = block.as_str() {
            let cleaned = clean_user_or_assistant_text(default_kind, s);
            if !cleaned.is_empty() {
                push_item(
                    out,
                    ChatItem {
                        kind: default_kind,
                        text: bounded(&cleaned, MAX_CHAT_TEXT),
                        ..ChatItem::default()
                    },
                );
            }
            continue;
        }
        let b_type = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        match b_type.as_str() {
            "thinking" | "reasoning" => {
                if let Some(t) = block
                    .get("thinking")
                    .or_else(|| block.get("text"))
                    .or_else(|| block.get("content"))
                    .and_then(Value::as_str)
                {
                    push_item(
                        out,
                        ChatItem {
                            kind: ChatItemKind::Reasoning,
                            text: bounded(t.trim(), MAX_CHAT_TEXT),
                            ..ChatItem::default()
                        },
                    );
                }
            }
            "tool_use" => {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                let input = block.get("input").unwrap_or(&Value::Null);
                emit_tool_or_special(name, id, input, out);
            }
            "tool_result" => {
                let id = block
                    .get("tool_use_id")
                    .or_else(|| block.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let is_error = block.get("is_error").and_then(Value::as_bool) == Some(true);
                let text = block.get("content").map(value_summary).unwrap_or_default();
                push_item(
                    out,
                    ChatItem {
                        kind: ChatItemKind::ToolResult,
                        tool_id: bounded(id, MAX_TEXT),
                        text: bounded(&text, MAX_CHAT_TEXT),
                        is_error,
                        ..ChatItem::default()
                    },
                );
            }
            _ => {
                if let Some(t) = block
                    .get("text")
                    .or_else(|| block.get("content"))
                    .and_then(Value::as_str)
                {
                    let cleaned = clean_user_or_assistant_text(default_kind, t);
                    if !cleaned.is_empty() {
                        push_item(
                            out,
                            ChatItem {
                                kind: default_kind,
                                text: bounded(&cleaned, MAX_CHAT_TEXT),
                                ..ChatItem::default()
                            },
                        );
                    }
                }
            }
        }
    }
}

fn emit_tool_or_special(name: &str, tool_id: &str, input: &Value, out: &mut Vec<ChatItem>) {
    let lower: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect();

    if matches!(
        lower.as_str(),
        "askuserquestion" | "askquestion" | "requestuserinput" | "question"
    ) {
        if !emit_questions(name, tool_id, input, out) {
            let text = value_summary(input);
            push_item(
                out,
                ChatItem {
                    kind: ChatItemKind::Question,
                    tool_name: bounded(name, MAX_TEXT),
                    tool_id: bounded(tool_id, MAX_TEXT),
                    text: bounded(&text, MAX_CHAT_TEXT),
                    ..ChatItem::default()
                },
            );
        }
        return;
    }

    if matches!(
        lower.as_str(),
        "askpermission" | "requestpermission" | "exitplanmode"
    ) || input
        .get("sandbox_permissions")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "require_escalated")
    {
        let reason = input
            .get("Reason")
            .or_else(|| input.get("reason"))
            .or_else(|| input.get("justification"))
            .or_else(|| input.get("plan"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let target = input
            .get("Target")
            .or_else(|| input.get("cmd"))
            .or_else(|| input.get("command"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let summary = if !reason.is_empty() && !target.is_empty() {
            format!("{reason} ({target})")
        } else if !reason.is_empty() {
            reason.to_owned()
        } else if !target.is_empty() {
            target.to_owned()
        } else {
            value_summary(input)
        };
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::Permission,
                title: bounded(name, MAX_TEXT),
                tool_name: bounded(name, MAX_TEXT),
                tool_id: bounded(tool_id, MAX_TEXT),
                text: bounded(&summary, MAX_CHAT_TEXT),
                ..ChatItem::default()
            },
        );
        return;
    }

    let file_path = extract_tool_file_path(input);
    let title = input
        .get("description")
        .or_else(|| input.get("Description"))
        .or_else(|| input.get("toolSummary"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    let summary = extract_tool_summary(name, input, &file_path);
    push_item(
        out,
        ChatItem {
            kind: ChatItemKind::ToolCall,
            title: bounded(title.trim(), MAX_TEXT),
            tool_name: bounded(name, MAX_TEXT),
            tool_id: bounded(tool_id, MAX_TEXT),
            file_path: bounded(&file_path, MAX_TEXT),
            text: bounded(&summary, MAX_CHAT_TEXT),
            ..ChatItem::default()
        },
    );
}

fn emit_questions(name: &str, tool_id: &str, input: &Value, out: &mut Vec<ChatItem>) -> bool {
    let list = input
        .get("questions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![input.clone()]);
    let mut emitted = false;
    for q in list {
        let question_text = q
            .get("question")
            .or_else(|| q.get("prompt"))
            .or_else(|| q.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let header = q
            .get("header")
            .or_else(|| q.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let multi_select = q
            .get("multiSelect")
            .or_else(|| q.get("multi_select"))
            .or_else(|| q.get("is_multi_select"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut options = Vec::new();
        if let Some(opts) = q.get("options").and_then(Value::as_array) {
            for opt in opts.iter().take(MAX_QUESTION_OPTIONS) {
                if let Some(s) = opt.as_str() {
                    if !s.trim().is_empty() {
                        options.push(ChatQuestionOption {
                            label: bounded(s.trim(), MAX_TEXT),
                            description: String::new(),
                        });
                    }
                } else if let Some(label) = opt
                    .get("label")
                    .or_else(|| opt.get("title"))
                    .or_else(|| opt.get("value"))
                    .and_then(Value::as_str)
                    && !label.trim().is_empty()
                {
                    let desc = opt
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    options.push(ChatQuestionOption {
                        label: bounded(label.trim(), MAX_TEXT),
                        description: bounded(desc, MAX_TEXT),
                    });
                }
            }
        }
        if question_text.is_empty() && options.is_empty() {
            continue;
        }
        emitted = true;
        push_item(
            out,
            ChatItem {
                kind: ChatItemKind::Question,
                title: bounded(header, MAX_TEXT),
                tool_name: bounded(name, MAX_TEXT),
                tool_id: bounded(tool_id, MAX_TEXT),
                text: bounded(question_text, MAX_CHAT_TEXT),
                multi_select,
                options,
                ..ChatItem::default()
            },
        );
    }
    emitted
}

fn extract_tool_file_path(input: &Value) -> String {
    for key in [
        "file_path",
        "filePath",
        "path",
        "file",
        "target_file",
        "TargetFile",
        "AbsolutePath",
    ] {
        if let Some(p) = input.get(key).and_then(Value::as_str) {
            let trimmed = p.trim().trim_matches('"').trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    let patch_text = input
        .as_str()
        .or_else(|| input.get("patch").and_then(Value::as_str))
        .unwrap_or("");
    for line in patch_text.lines() {
        for prefix in ["*** Update File: ", "*** Add File: ", "*** Delete File: "] {
            if let Some(rest) = line.strip_prefix(prefix)
                && !rest.trim().is_empty()
            {
                return rest.trim().to_owned();
            }
        }
    }
    String::new()
}
fn push_diff_hunk(out: &mut String, start_line: usize, old: &str, new: &str) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    out.push_str("@@ -");
    out.push_str(&start_line.to_string());
    out.push(',');
    out.push_str(&old_lines.len().to_string());
    out.push_str(" +");
    out.push_str(&start_line.to_string());
    out.push(',');
    out.push_str(&new_lines.len().to_string());
    out.push_str(" @@\n");
    for line in old_lines {
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    for line in new_lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
}

fn extract_tool_diff(tool_name: &str, input: &Value, file_path: &str) -> Option<String> {
    let lower: String = tool_name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect();
    let is_file_edit_tool = matches!(
        lower.as_str(),
        "edit"
            | "multiedit"
            | "write"
            | "notebookedit"
            | "editfile"
            | "writefile"
            | "writetofile"
            | "applypatch"
            | "replacefilecontent"
            | "multireplacefilecontent"
    );

    if let Some(raw_patch) = input
        .as_str()
        .filter(|s| s.contains("*** Begin Patch") || s.contains("@@") || s.contains("--- "))
        .or_else(|| {
            input
                .get("patch")
                .or_else(|| input.get("diff"))
                .or_else(|| input.get("Patch"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(raw_patch.to_owned());
    }

    if !is_file_edit_tool {
        return None;
    }

    let display_path = if file_path.is_empty() {
        "file"
    } else {
        file_path
    };

    if let Some(chunks) = input
        .get("edits")
        .or_else(|| input.get("ReplacementChunks"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        let mut out = format!("--- a/{display_path}\n+++ b/{display_path}\n");
        let mut any_hunk = false;
        for chunk in chunks {
            let old = chunk
                .get("old_string")
                .or_else(|| chunk.get("oldString"))
                .or_else(|| chunk.get("oldText"))
                .or_else(|| chunk.get("TargetContent"))
                .or_else(|| chunk.get("old"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let new = chunk
                .get("new_string")
                .or_else(|| chunk.get("newString"))
                .or_else(|| chunk.get("newText"))
                .or_else(|| chunk.get("ReplacementContent"))
                .or_else(|| chunk.get("new"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if old.is_empty() && new.is_empty() {
                continue;
            }
            let start = chunk
                .get("StartLine")
                .or_else(|| chunk.get("start_line"))
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0)
                .unwrap_or(1);
            push_diff_hunk(&mut out, start, old, new);
            any_hunk = true;
        }
        if any_hunk {
            return Some(out.trim_end().to_owned());
        }
    }

    let old = input
        .get("old_string")
        .or_else(|| input.get("oldString"))
        .or_else(|| input.get("oldText"))
        .or_else(|| input.get("TargetContent"))
        .and_then(Value::as_str);
    let new = input
        .get("new_string")
        .or_else(|| input.get("newString"))
        .or_else(|| input.get("newText"))
        .or_else(|| input.get("ReplacementContent"))
        .and_then(Value::as_str);
    if old.is_some() || new.is_some() {
        let mut out = format!("--- a/{display_path}\n+++ b/{display_path}\n");
        let start = input
            .get("StartLine")
            .or_else(|| input.get("start_line"))
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
            .unwrap_or(1);
        push_diff_hunk(&mut out, start, old.unwrap_or(""), new.unwrap_or(""));
        return Some(out.trim_end().to_owned());
    }

    if let Some(content) = input
        .get("content")
        .or_else(|| input.get("CodeContent"))
        .or_else(|| input.get("new_source"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let mut out = format!("--- a/{display_path}\n+++ b/{display_path}\n");
        push_diff_hunk(&mut out, 1, "", content);
        return Some(out.trim_end().to_owned());
    }

    None
}

fn extract_tool_summary(tool_name: &str, input: &Value, file_path: &str) -> String {
    if let Some(diff) = extract_tool_diff(tool_name, input, file_path) {
        return diff;
    }
    for key in [
        "command",
        "cmd",
        "CommandLine",
        "query",
        "Query",
        "pattern",
        "Pattern",
        "DirectoryPath",
        "SearchDirectory",
        "SearchPath",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            let trimmed = s.trim().trim_matches('"').trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    if !file_path.is_empty() {
        return file_path.to_owned();
    }
    value_summary(input)
}

fn is_image_content_block(val: &Value) -> bool {
    val.get("type").and_then(Value::as_str).is_some_and(|t| {
        t.eq_ignore_ascii_case("image")
            || t.eq_ignore_ascii_case("input_image")
            || t.eq_ignore_ascii_case("image_url")
    })
}

fn value_summary(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_owned(),
        Value::Array(arr) => {
            let mut parts = Vec::new();
            let mut saw_image = false;
            for item in arr {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                } else if is_image_content_block(item) {
                    saw_image = true;
                } else if let Some(t) = item
                    .get("text")
                    .or_else(|| item.get("content"))
                    .and_then(Value::as_str)
                {
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                }
            }
            if parts.is_empty() {
                if saw_image {
                    "[image]".to_owned()
                } else {
                    val.to_string()
                }
            } else {
                parts.join("\n")
            }
        }
        _ => val.to_string(),
    }
}

fn clean_user_or_assistant_text(kind: ChatItemKind, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if kind == ChatItemKind::User {
        let unwrapped = krill_proto::git::unwrap_claude_pasted_content(trimmed);
        let stripped = strip_injected_user_blocks(unwrapped.as_ref());
        if is_injected_user_context(&stripped) {
            return String::new();
        }
        if let Some(after_preamble) = krill_proto::bots::strip_launch_preamble(&stripped) {
            let after_unwrapped = krill_proto::git::unwrap_claude_pasted_content(after_preamble);
            let cleaned = after_unwrapped.trim();
            if cleaned.is_empty() || is_injected_user_context(cleaned) {
                return String::new();
            }
            return krill_proto::bots::parse_soul_onboarding_purpose(cleaned)
                .unwrap_or(cleaned)
                .to_owned();
        }
        if let Some(purpose) = krill_proto::bots::parse_soul_onboarding_purpose(&stripped) {
            return purpose.to_owned();
        }
        return stripped;
    }
    trimmed.to_owned()
}

fn push_item(out: &mut Vec<ChatItem>, item: ChatItem) {
    if item.text.is_empty()
        && item.options.is_empty()
        && item.tool_name.is_empty()
        && item.file_path.is_empty()
    {
        return;
    }
    out.push(item);
}

/// Drops inline base64 image payloads (`"data":"…"`, `"image_url":"…"`) from an oversized
/// JSONL record so the prompt text around a pasted screenshot still fits the line cap.
#[derive(Default)]
struct InlineImageFilter {
    skipping: bool,
    escaped: bool,
    overflow: bool,
}

fn trim_trailing_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(0, |i| i + 1);
    bytes.get(..end).unwrap_or(&[])
}

fn ends_with_inline_image_key_open(out: &[u8]) -> bool {
    let Some(before_quote) = out.strip_suffix(b"\"") else {
        return false;
    };
    let trimmed_after_colon = trim_trailing_ascii_whitespace(before_quote);
    let Some(before_colon) = trimmed_after_colon.strip_suffix(b":") else {
        return false;
    };
    let trimmed_before_colon = trim_trailing_ascii_whitespace(before_colon);
    trimmed_before_colon.ends_with(br#""data""#)
        || trimmed_before_colon.ends_with(br#""image_url""#)
}

impl InlineImageFilter {
    fn feed(&mut self, chunk: &[u8], out: &mut Vec<u8>, cap: usize) {
        for &b in chunk {
            if self.overflow {
                return;
            }
            if self.skipping {
                if self.escaped {
                    self.escaped = false;
                    continue;
                }
                match b {
                    b'\\' => {
                        self.escaped = true;
                        continue;
                    }
                    b'"' => self.skipping = false,
                    _ => continue,
                }
            }
            if out.len() >= cap {
                self.overflow = true;
                return;
            }
            out.push(b);
            if b == b'"' && ends_with_inline_image_key_open(out) {
                self.skipping = true;
            }
        }
    }
}

/// Image paths a user record names: Claude's `[Image: source: <path>]` notes and Codex's
/// `<image name=[Image #1] path="<path>">` wrappers.
fn user_image_paths(text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("[Image: source: ") {
        let after = rest.get(at + "[Image: source: ".len()..).unwrap_or("");
        let end = after.find(']').unwrap_or(after.len());
        let raw = after.get(..end).unwrap_or("");
        // Claude appends `, original WxH, displayed at …` when it resized the picture.
        let path = raw
            .find(", original ")
            .map_or(raw, |cut| raw.get(..cut).unwrap_or(raw));
        if !path.trim().is_empty() {
            paths.push(path.trim().to_owned());
        }
        rest = after.get(end..).unwrap_or("");
    }
    let mut rest = text;
    while let Some(at) = rest.find("<image ") {
        let tag = rest.get(at..).unwrap_or("");
        let tag_end = tag.find('>').unwrap_or(tag.len());
        let head = tag.get(..tag_end).unwrap_or("");
        if let Some(p) = head.find("path=\"") {
            let value = head.get(p + "path=\"".len()..).unwrap_or("");
            let value = value
                .get(..value.find('"').unwrap_or(value.len()))
                .unwrap_or("");
            if !value.trim().is_empty() {
                paths.push(value.trim().to_owned());
            }
        }
        rest = tag.get(tag_end..).unwrap_or("");
    }
    paths
}

fn parse_double_quoted_token(s: &str) -> Option<(String, &str)> {
    let inner = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = inner.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                let (_, next_ch) = chars.next()?;
                if matches!(next_ch, '"' | '\\') {
                    out.push(next_ch);
                } else {
                    out.push('\\');
                    out.push(next_ch);
                }
            }
            '"' => {
                let after = inner.get(idx.saturating_add(1)..).unwrap_or("");
                if after.is_empty() || after.starts_with(char::is_whitespace) {
                    return Some((out, after));
                }
                return None;
            }
            _ => out.push(ch),
        }
    }
    None
}

fn parse_single_quoted_token(s: &str) -> Option<(String, &str)> {
    let mut rem = s.strip_prefix('\'')?;
    let mut out = String::new();
    loop {
        let q = rem.find('\'')?;
        out.push_str(rem.get(..q).unwrap_or(""));
        rem = rem.get(q.saturating_add(1)..).unwrap_or("");
        if let Some(next) = rem.strip_prefix("\\''") {
            out.push('\'');
            rem = next;
            continue;
        }
        if rem.is_empty() || rem.starts_with(char::is_whitespace) {
            return Some((out, rem));
        }
        return None;
    }
}

/// Extracts leading absolute image file paths (unquoted, single-quoted with POSIX `'\''`,
/// double-quoted with `\"` / `\\`, and optional leading `@`) from `text`, returning
/// `(paths, remaining_text)`.
pub(crate) fn strip_leading_image_paths(text: &str) -> (Vec<String>, String) {
    const IMAGE_EXTENSIONS: [&str; 9] = [
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic",
    ];
    let is_image_file = |token: &str| {
        let absolute =
            token.starts_with('/') || token.get(1..3).is_some_and(|s| s == ":\\" || s == ":/");
        absolute
            && Path::new(token)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| IMAGE_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
    };
    let mut rest = text;
    let mut paths = Vec::new();
    loop {
        let s = rest.trim_start();
        let candidate = s.strip_prefix('@').unwrap_or(s);
        let (token, after) = if candidate.starts_with('\'') {
            let Some(parsed) = parse_single_quoted_token(candidate) else {
                break;
            };
            parsed
        } else if candidate.starts_with('"') {
            let Some(parsed) = parse_double_quoted_token(candidate) else {
                break;
            };
            parsed
        } else {
            let end = candidate
                .find(char::is_whitespace)
                .unwrap_or(candidate.len());
            (
                candidate.get(..end).unwrap_or("").to_owned(),
                candidate.get(end..).unwrap_or(""),
            )
        };
        if !is_image_file(&token) {
            break;
        }
        paths.push(token);
        rest = after;
    }
    if paths.is_empty() {
        return (Vec::new(), text.to_owned());
    }
    (paths, rest.trim().to_owned())
}

/// Krill sends attachments as shell-quoted paths ahead of the prompt. When the agent keeps them
/// as text, they become the prompt's images instead of raw temp paths in the bubble.
pub(crate) fn take_leading_image_paths(item: &mut ChatItem) {
    let (paths, remaining) = strip_leading_image_paths(&item.text);
    if paths.is_empty() {
        return;
    }
    item.text = remaining;
    add_image_paths(item, &paths);
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_uri_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%')
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_nibble(hi), hex_nibble(lo))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        if let Some(&b) = bytes.get(i) {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Extracts local image paths from Antigravity `GENERIC` `media: [{"uri": "file://..."}]` records.
fn agy_media_image_paths(v: &Value) -> Vec<String> {
    let Some(media) = v.get("media").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in media {
        let Some(uri) = entry.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw_uri_path) = uri.trim().strip_prefix("file://") else {
            continue;
        };
        let stripped_host = raw_uri_path
            .strip_prefix("localhost/")
            .map_or(raw_uri_path, |_| {
                raw_uri_path
                    .get("localhost".len()..)
                    .unwrap_or(raw_uri_path)
            });
        let decoded = percent_decode_uri_path(stripped_host);
        let path_str = if cfg!(windows)
            && decoded.starts_with('/')
            && matches!(
                decoded.as_bytes().get(1..3),
                Some(&[drive, b':']) if drive.is_ascii_alphabetic()
            ) {
            decoded.strip_prefix('/').unwrap_or(&decoded)
        } else {
            decoded.as_str()
        };
        if !path_str.is_empty() && Path::new(path_str).is_absolute() {
            out.push(path_str.to_owned());
        }
    }
    out
}

/// When an earlier Antigravity `USER_INPUT` points at a temp paste image (e.g. `$TMPDIR/krill-paste`)
/// that has since been purged from disk, substitutes the surviving `.system_generated/logs/media/`
/// copy captured by `read_file` in the same turn. Existing original files are left untouched.
fn apply_agy_media_fallback(items: &mut [ChatItem], media_paths: &[String]) {
    let surviving: Vec<&str> = media_paths
        .iter()
        .map(String::as_str)
        .filter(|p| Path::new(p).is_file())
        .collect();
    if surviving.is_empty() {
        return;
    }
    let Some(user) = items
        .iter_mut()
        .rev()
        .find(|item| item.kind == ChatItemKind::User && !item.file_path.is_empty())
    else {
        return;
    };
    let mut media_iter = surviving.into_iter();
    let mut changed = false;
    let mut updated = Vec::new();
    for line in user.file_path.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if Path::new(trimmed).is_file() {
            updated.push(trimmed.to_owned());
        } else if let Some(fallback) = media_iter.next() {
            updated.push(fallback.to_owned());
            changed = true;
        } else {
            updated.push(trimmed.to_owned());
        }
    }
    if changed {
        user.file_path.clear();
        add_image_paths(user, &updated);
    }
}

/// Adds `paths` to a user item's `file_path` (one path per line), skipping repeats.
fn add_image_paths(item: &mut ChatItem, paths: &[String]) {
    if item.file_path.len() > MAX_TEXT {
        item.file_path = bounded(&item.file_path, MAX_TEXT);
    }
    for path in paths {
        if item.file_path.lines().any(|existing| existing == path) {
            continue;
        }
        let sep = usize::from(!item.file_path.is_empty());
        if item
            .file_path
            .len()
            .saturating_add(sep)
            .saturating_add(path.len())
            > MAX_TEXT
        {
            break;
        }
        if sep > 0 {
            item.file_path.push('\n');
        }
        item.file_path.push_str(path);
    }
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

fn bounded(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut out = String::new();
    for ch in s.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use krill_proto::os::ffi::OsStrExt as _;
    use std::fmt::Write as _;
    use std::io::Write as _;

    fn audit_fixture(name: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("krill-chat-audit-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        (dir, path)
    }
    fn claude_record(text: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({"type":"assistant","message":{"content":text}})
        )
    }
    #[test]
    fn mobile_history_consumes_progress_after_the_item_limit() {
        let (dir, path) = audit_fixture("progress");
        let mut text = String::new();
        for i in 0..128 {
            text.push_str(&claude_record(&format!("old {i}")));
        }
        text.push_str("{\"type\":\"progress\"}\n\n");
        let end = u64::try_from(text.len()).unwrap();
        for i in 0..128 {
            text.push_str(&claude_record(&format!("new {i}")));
        }
        fs::write(&path, text).unwrap();
        let resolved = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        let (_, start) = latest_page(resolved.clone(), None).unwrap();
        assert_eq!(start, end);
        let (older, first) = latest_page(resolved.clone(), Some(start)).unwrap();
        assert_eq!(first, 0);
        assert_eq!(older.items.len(), 128);
        assert_eq!(older.next_offset, end);
        assert_eq!(replay_page(resolved, 0, end).unwrap(), older);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn mobile_history_keeps_multicard_records_atomic_even_above_the_page_limit() {
        let (dir, path) = audit_fixture("multicard");
        let prefix = claude_record("old").repeat(127);
        let cards: Vec<_> = (0..140)
            .map(|i| serde_json::json!({"type":"text","text":format!("card {i}")}))
            .collect();
        let multi = format!(
            "{}\n",
            serde_json::json!({"type":"assistant","message":{"content":cards}})
        );
        fs::write(&path, format!("{prefix}{multi}")).unwrap();
        let first = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        assert_eq!(first.items.len(), 127);
        assert_eq!(first.next_offset, u64::try_from(prefix.len()).unwrap());
        let second = poll_transcript_file(VaultAgent::Claude, "sid", &path, first.next_offset);
        assert_eq!(second.items.len(), 140);
        assert_eq!(second.items.last().unwrap().text, "card 139");
        assert_eq!(second.next_offset, fs::metadata(&path).unwrap().len());
        let (latest, start) = latest_page(first, None).unwrap();
        assert_eq!(latest, second);
        assert_eq!(start, u64::try_from(prefix.len()).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn mobile_history_can_pass_a_giant_final_record() {
        let (dir, path) = audit_fixture("giant");
        let old = claude_record("old");
        let giant = claude_record(&"x".repeat(700_000));
        fs::write(&path, format!("{old}{giant}{}", claude_record("last"))).unwrap();
        let resolved = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        let (_, start) = latest_page(resolved.clone(), None).unwrap();
        let (skip, before) = latest_page(resolved.clone(), Some(start)).unwrap();
        assert_eq!(skip.next_offset, start);
        assert_eq!(before, u64::try_from(old.len()).unwrap());
        let (first, zero) = latest_page(resolved, Some(before)).unwrap();
        assert_eq!(zero, 0);
        assert_eq!(first.items[0].text, "old");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn mobile_opencode_nested_and_flat_storage_page_all_sorted_messages_and_parts() {
        for nested in [false, true] {
            let (dir, _) = audit_fixture(if nested { "oc-nested" } else { "oc-flat" });
            let storage = dir.join("storage");
            let session_dir = storage.join(if nested { "session/project" } else { "session" });
            fs::create_dir_all(&session_dir).unwrap();
            let path = session_dir.join("sid.json");
            fs::write(&path, "{}").unwrap();
            fs::create_dir_all(storage.join("message/sid")).unwrap();
            for i in (0..150).rev() {
                let id = format!("msg_{i:04}");
                fs::write(storage.join(format!("message/sid/{id}.json")),
                    serde_json::to_vec(&serde_json::json!({"id":id,"role":"assistant","content":format!("message {i}")})).unwrap()).unwrap();
            }
            let parts = storage.join("part/msg_0149");
            fs::create_dir_all(&parts).unwrap();
            for i in (0..40).rev() {
                fs::write(
                    parts.join(format!("part_{i:04}.json")),
                    serde_json::to_vec(
                        &serde_json::json!({"type":"text","text":format!("part {i}")}),
                    )
                    .unwrap(),
                )
                .unwrap();
            }
            assert_eq!(opencode_storage_root(&path), Some(storage.as_path()));
            let resolved = poll_transcript_file(VaultAgent::OpenCode, "sid", &path, 0);
            let (latest, start) = latest_page(resolved.clone(), None).unwrap();
            assert_eq!(start, 62);
            assert_eq!(latest.items.len(), 128);
            assert_eq!(latest.items.last().unwrap().text, "part 39");
            let (older, zero) = latest_page(resolved.clone(), Some(start)).unwrap();
            assert_eq!(zero, 0);
            assert_eq!(older.items.len(), 62);
            assert_eq!(older.next_offset, start);
            assert_eq!(older.items.first().unwrap().text, "message 0");
            assert_eq!(replay_page(resolved, 0, start).unwrap(), older);
            let forward = poll_transcript_file(VaultAgent::OpenCode, "sid", &path, 128);
            assert_eq!(forward.items.len(), 62);
            assert!(
                poll_transcript_file(VaultAgent::OpenCode, "sid", &path, forward.next_offset)
                    .items
                    .is_empty()
            );
            fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn unsupported_profiles_stay_unbound_and_explicit_ids_never_fall_back() {
        let (dir, path) = audit_fixture("binding");
        fs::write(&path, claude_record("old conversation")).unwrap();
        for profile in [
            "pi", "custom", "shell", "claude", "codex", "agy", "opencode",
        ] {
            let stored = StoredLaunch {
                profile: profile.into(),
                permission: krill_proto::agent::Permission::Manual,
                session_id: Some("not-written-yet".into()),
                transcript_path: None,
                cwd: dir.as_os_str().as_bytes().to_vec(),
                hibernation_blocked: false,
                account: None,
                bot_instructions: None,
                launched_at: None,
            };
            let roots = VaultRoots {
                claude: vec![dir.clone()],
                codex: vec![dir.clone()],
                agy: vec![dir.clone()],
                opencode: vec![dir.clone()],
                pi: vec![dir.clone()],
            };
            let snapshot = poll_session_in(&roots, Some(&stored), &[], 0);
            assert!(!snapshot.bound, "{profile}");
            if ["custom", "shell"].contains(&profile) {
                assert!(agent_for_session(&stored).is_none());
            } else {
                assert!(agent_for_session(&stored).is_some(), "{profile}");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn mobile_latest_window_pages_back_without_gaps_and_leaves_partial_record_for_poll() {
        let dir = std::env::temp_dir().join(format!("chat-latest-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let mut text = String::new();
        for index in 0..1050 {
            writeln!(text, "{}", serde_json::json!({"type":"assistant","message":{"role":"assistant","content":format!("message {index} {}", "x".repeat(1024))}})).unwrap();
        }
        let complete_end = u64::try_from(text.len()).unwrap();
        let partial = r#"{"type":"user","message":{"role":"user","content":"next"}}"#;
        text.push_str(partial);
        fs::write(&path, text).unwrap();
        let resolved = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        let (latest, mut start) = latest_page(resolved.clone(), None).unwrap();
        assert_eq!(latest.items.len(), MAX_CHAT_ITEMS);
        assert!(
            latest
                .items
                .last()
                .unwrap()
                .text
                .starts_with("message 1049 ")
        );
        assert_eq!(latest.next_offset, complete_end);
        assert!(start > MAX_POLL_BYTES);
        assert_eq!(
            replay_page(resolved.clone(), start, complete_end).unwrap(),
            latest
        );
        let mut all = latest.items.clone();
        while start > 0 {
            let (earlier, next_start) = latest_page(resolved.clone(), Some(start)).unwrap();
            assert_eq!(earlier.next_offset, start);
            assert!(next_start < start);
            let mut items = earlier.items;
            items.extend(all);
            all = items;
            start = next_start;
        }
        assert_eq!(all.len(), 1050);
        for (index, item) in all.iter().enumerate() {
            assert!(item.text.starts_with(&format!("message {index} ")));
        }
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let appended = poll_transcript_file(VaultAgent::Claude, "sid", &path, complete_end);
        assert_eq!(appended.items.len(), 1);
        assert_eq!(appended.items[0].text, "next");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn mobile_latest_opencode_json_uses_last_messages() {
        let dir = std::env::temp_dir().join(format!("chat-latest-json-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let messages: Vec<_> = (0..300)
            .map(|i| serde_json::json!({"role":"assistant","content":format!("message {i}")}))
            .collect();
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"messages":messages})).unwrap(),
        )
        .unwrap();
        let resolved = poll_transcript_file(VaultAgent::OpenCode, "sid", &path, 0);
        let (latest, start) = latest_page(resolved, None).unwrap();
        assert_eq!(start, 172);
        assert_eq!(latest.items.len(), MAX_CHAT_ITEMS);
        assert_eq!(latest.items.last().unwrap().text, "message 299");
        assert!(latest.next_offset < 1_u64 << 53);
        assert_eq!(
            latest.items.first().unwrap().text,
            format!("message {}", 300 - MAX_CHAT_ITEMS)
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn mobile_replay_stops_at_observed_end_even_inside_a_record() {
        let dir = std::env::temp_dir().join(format!("chat-replay-end-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let line =
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"same text\"}}\n";
        fs::write(&path, line).unwrap();
        let observed = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(line.as_bytes()).unwrap();
        let current = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        assert_eq!(current.items.len(), 2);
        assert_eq!(current.items[0].text, current.items[1].text);
        let replay = replay_page(current.clone(), 0, observed.next_offset).unwrap();
        assert_eq!(replay, observed);
        let partial = replay_page(current.clone(), 0, observed.next_offset - 1).unwrap();
        assert_eq!(partial.next_offset, 0);
        assert!(partial.items.is_empty());
        assert!(replay_page(current.clone(), 0, 0).is_err());
        assert!(replay_page(current, observed.next_offset, observed.next_offset).is_err());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn bounded_history_pages_can_be_replayed_and_generation_survives_append() {
        let dir = std::env::temp_dir().join(format!("chat-pages-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.jsonl");
        let mut lines = String::new();
        for index in 0..300 {
            writeln!(lines, "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"message {index}\"}}}}").unwrap();
        }
        fs::write(&path, lines).unwrap();
        let first = poll_transcript_file(VaultAgent::Claude, "sid", &path, 0);
        assert_eq!(first.items.len(), MAX_CHAT_ITEMS);
        let second = poll_transcript_file(VaultAgent::Claude, "sid", &path, first.next_offset);
        let third = poll_transcript_file(VaultAgent::Claude, "sid", &path, second.next_offset);
        assert_eq!(
            first.items.len() + second.items.len() + third.items.len(),
            300
        );
        assert_eq!(
            first,
            poll_transcript_file(VaultAgent::Claude, "sid", &path, 0)
        );
        assert_eq!(
            second,
            poll_transcript_file(VaultAgent::Claude, "sid", &path, first.next_offset)
        );
        let identity = generation(&first);
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(
            file,
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"new\"}}}}"
        )
        .unwrap();
        assert_eq!(generation(&first), identity);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn claude_incremental_poll_and_truncation_reset_work() {
        let dir = std::env::temp_dir().join(format!("owe945-claude-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let proj = dir.join("projects/demo");
        fs::create_dir_all(&proj).unwrap();
        let path = proj.join("sid-claude-1.jsonl");

        let line1 = r#"{"type":"user","sessionId":"sid-claude-1","cwd":"/tmp/demo","message":{"role":"user","content":"안녕 클로드"}}"#;
        let line2 = r#"{"type":"assistant","sessionId":"sid-claude-1","cwd":"/tmp/demo","message":{"role":"assistant","content":[{"type":"thinking","thinking":"생각 중"},{"type":"text","text":"반가워요"},{"type":"tool_use","id":"toolu_1","name":"Edit","input":{"file_path":"/tmp/demo/src/lib.rs","description":"Update lib"}}]}}"#;
        fs::write(&path, format!("{line1}\n{line2}\n")).unwrap();

        let snap1 = poll_transcript_file(VaultAgent::Claude, "sid-claude-1", &path, 0);
        assert!(snap1.bound);
        assert!(!snap1.reset);
        assert!(snap1.next_offset > 0);
        assert_eq!(snap1.items.len(), 4);
        assert_eq!(snap1.items[0].kind, ChatItemKind::User);
        assert_eq!(snap1.items[0].text, "안녕 클로드");
        assert_eq!(snap1.items[1].kind, ChatItemKind::Reasoning);
        assert_eq!(snap1.items[2].kind, ChatItemKind::Assistant);
        assert_eq!(snap1.items[3].kind, ChatItemKind::ToolCall);
        assert_eq!(snap1.items[3].file_path, "/tmp/demo/src/lib.rs");

        // 같은 오프셋으로 다시 폴링하면 새 아이템이 없다.
        let snap_empty =
            poll_transcript_file(VaultAgent::Claude, "sid-claude-1", &path, snap1.next_offset);
        assert!(snap_empty.items.is_empty());
        assert_eq!(snap_empty.next_offset, snap1.next_offset);

        // tool_result와 AskUserQuestion 추가 후 증분 폴링
        let line3 = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}}"#;
        let line4 = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_q","name":"AskUserQuestion","input":{"questions":[{"header":"배포","question":"어느 환경으로 배포할까요?","multiSelect":false,"options":[{"label":"Staging","description":"테스트 서버"},{"label":"Prod","description":"운영 서버"}]}]}}]}}"#;
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{line3}\n{line4}").unwrap();
        drop(f);

        let snap2 =
            poll_transcript_file(VaultAgent::Claude, "sid-claude-1", &path, snap1.next_offset);
        assert_eq!(snap2.items.len(), 2);
        assert_eq!(snap2.items[0].kind, ChatItemKind::ToolResult);
        assert_eq!(snap2.items[1].kind, ChatItemKind::Question);
        assert_eq!(snap2.items[1].title, "배포");
        assert_eq!(snap2.items[1].options.len(), 2);
        assert_eq!(snap2.items[1].options[0].label, "Staging");

        // 512 KiB(MAX_POLL_BYTES)를 초과하는 거대 단일 JSONL 줄이 끼어 있어도 오프셋이 고착되지 않고 다음 줄을 읽는다.
        let huge_blob = "A".repeat(600 * 1024);
        let huge_line = format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_big","content":"{huge_blob}"}}]}}}}"#
        );
        let line_after_huge =
            r#"{"type":"assistant","message":{"role":"assistant","content":"거대 줄 통과 완료"}}"#;
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{huge_line}\n{line_after_huge}").unwrap();
        drop(f);
        let snap_huge =
            poll_transcript_file(VaultAgent::Claude, "sid-claude-1", &path, snap2.next_offset);
        assert!(snap_huge.next_offset > snap2.next_offset + 600 * 1024);
        assert_eq!(snap_huge.items.len(), 2);
        assert_eq!(snap_huge.items[0].kind, ChatItemKind::ToolResult);
        assert_eq!(snap_huge.items[0].text, "Skipped oversized entry");
        assert_eq!(snap_huge.items[1].kind, ChatItemKind::Assistant);
        assert_eq!(snap_huge.items[1].text, "거대 줄 통과 완료");

        // 파일이 절단(/clear 등)되면 reset=true와 함께 처음부터 다시 읽는다.
        fs::write(&path, format!("{line1}\n")).unwrap();
        let snap_reset = poll_transcript_file(
            VaultAgent::Claude,
            "sid-claude-1",
            &path,
            snap_huge.next_offset,
        );
        assert!(snap_reset.reset);
        assert_eq!(snap_reset.items.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn record_time_is_copied_to_every_item_of_the_record() {
        let mut out = Vec::new();
        let claude: Value = serde_json::from_str(
            r#"{"type":"assistant","timestamp":"2026-10-24T03:48:40.000Z","message":{"role":"assistant","content":[{"type":"text","text":"완료"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
        )
        .unwrap();
        parse_line_into_items(VaultAgent::Claude, &claude, &mut out);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|item| item.at == "2026-10-24T03:48:40.000Z"));

        let opencode: Value = serde_json::from_str(
            r#"{"role":"user","time":{"created":1792813690000},"content":"안녕"}"#,
        )
        .unwrap();
        parse_line_into_items(VaultAgent::OpenCode, &opencode, &mut out);
        assert_eq!(out.last().unwrap().at, "1792813690000");

        let untimed: Value = serde_json::from_str(
            r#"{"type":"user","message":{"role":"user","content":"시각 없음"}}"#,
        )
        .unwrap();
        parse_line_into_items(VaultAgent::Claude, &untimed, &mut out);
        assert!(out.last().unwrap().at.is_empty());
    }

    #[test]
    fn codex_agy_and_opencode_normalize_into_unified_chat_items() {
        let dir = std::env::temp_dir().join(format!("owe945-multi-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        // Codex JSONL
        let codex_path = dir.join("rollout-codex.jsonl");
        let codex_lines = [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"버그 고쳐줘"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"버그 고쳐줘"}}"#,
            r#"{"type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"원인 분석"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"apply_patch","call_id":"call_1","input":"*** Begin Patch\n*** Update File: crates/krilld/src/lib.rs\n*** End Patch"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"Success"}}"#,
            r#"{"type":"event_msg","payload":{"type":"exec_approval_request","command":"cargo test"}}"#,
        ];
        fs::write(&codex_path, format!("{}\n", codex_lines.join("\n"))).unwrap();
        let codex_snap = poll_transcript_file(VaultAgent::Codex, "codex-1", &codex_path, 0);
        // 중복 user_message는 합쳐져 총 5개 아이템이어야 한다.
        assert_eq!(codex_snap.items.len(), 5);
        assert_eq!(codex_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(codex_snap.items[1].kind, ChatItemKind::Reasoning);
        assert_eq!(codex_snap.items[2].kind, ChatItemKind::ToolCall);
        assert_eq!(codex_snap.items[2].file_path, "crates/krilld/src/lib.rs");
        assert_eq!(codex_snap.items[3].kind, ChatItemKind::ToolResult);
        assert_eq!(codex_snap.items[4].kind, ChatItemKind::Permission);
        fs::write(
            &codex_path,
            format!("{0}\n{1}\n{0}\n{1}\n", codex_lines[0], codex_lines[1]),
        )
        .unwrap();
        let repeated = poll_transcript_file(VaultAgent::Codex, "codex-1", &codex_path, 0);
        assert_eq!(repeated.items.len(), 2);
        assert_eq!(repeated.items[0].text, repeated.items[1].text);

        // Agy JSONL
        let agy_path = dir.join("agy.jsonl");
        let agy_lines = [
            r#"{"source":"USER_EXPLICIT","content":"<USER_REQUEST>UI 개선해줘</USER_REQUEST>"}"#,
            r#"{"source":"MODEL","thinking":"레이아웃 검토","content":"개선안을 준비했습니다.","tool_calls":[{"id":"tc_1","name":"ask_question","args":{"questions":[{"question":"테마를 선택하세요","is_multi_select":true,"options":["Dark","Light"]}]}}]}"#,
        ];
        fs::write(&agy_path, format!("{}\n", agy_lines.join("\n"))).unwrap();
        let agy_snap = poll_transcript_file(VaultAgent::Agy, "agy-1", &agy_path, 0);
        assert_eq!(agy_snap.items.len(), 4);
        assert_eq!(agy_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(agy_snap.items[0].text, "UI 개선해줘");
        assert_eq!(agy_snap.items[1].kind, ChatItemKind::Reasoning);
        assert_eq!(agy_snap.items[2].kind, ChatItemKind::Assistant);
        assert_eq!(agy_snap.items[3].kind, ChatItemKind::Question);
        assert!(agy_snap.items[3].multi_select);
        assert_eq!(agy_snap.items[3].options.len(), 2);

        // OpenCode JSON
        let oc_path = dir.join("ses_oc.json");
        fs::write(
            &oc_path,
            r#"{"id":"ses_oc","directory":"/tmp/demo","messages":[{"role":"user","content":"빌드 실행"},{"role":"assistant","parts":[{"type":"reasoning","text":"빌드 확인"},{"type":"tool","tool":"bash","callID":"c1","state":{"input":{"command":"cargo check"},"output":"Finished","status":"completed"}},{"type":"text","text":"빌드 완료"}]}]}"#,
        )
        .unwrap();
        let oc_snap = poll_transcript_file(VaultAgent::OpenCode, "ses_oc", &oc_path, 0);
        assert_eq!(oc_snap.items.len(), 5);
        assert_eq!(oc_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(oc_snap.items[1].kind, ChatItemKind::Reasoning);
        assert_eq!(oc_snap.items[2].kind, ChatItemKind::ToolCall);
        assert_eq!(oc_snap.items[3].kind, ChatItemKind::ToolResult);
        assert_eq!(oc_snap.items[4].kind, ChatItemKind::Assistant);

        // 동일 offset으로 다시 폴링하면 빈 배열 반환
        let oc_again = poll_transcript_file(
            VaultAgent::OpenCode,
            "ses_oc",
            &oc_path,
            oc_snap.next_offset,
        );
        assert!(oc_again.items.is_empty());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn agy_brain_transcript_binds_by_cwd_and_normalizes_generic_tool_results() {
        let dir = std::env::temp_dir().join(format!("owe945-agy-brain-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let logs = dir.join("brain/conv-agy-77/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\n모바일 사용성 개선해라\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"원인 파악","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\"","Cwd":"\"/tmp/agy-demo\"","toolSummary":"\"Run tests\""}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","content":"The command exited with code 0."}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"수정을 마쳤습니다."}"#,
        ];
        fs::write(&transcript, format!("{}\n", lines.join("\n"))).unwrap();

        let roots = VaultRoots {
            agy: vec![dir.clone()],
            ..VaultRoots::default()
        };
        let stored = StoredLaunch {
            profile: "Antigravity".to_owned(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: b"/tmp/agy-demo".to_vec(),
            hibernation_blocked: true,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let snap = poll_session_in(&roots, Some(&stored), b"/tmp/agy-demo", 0);
        assert!(snap.bound);
        assert_eq!(snap.session_id, "conv-agy-77");
        assert_eq!(snap.items.len(), 5);
        assert_eq!(snap.items[0].kind, ChatItemKind::User);
        assert_eq!(snap.items[0].text, "모바일 사용성 개선해라");
        assert_eq!(snap.items[1].kind, ChatItemKind::Reasoning);
        assert_eq!(snap.items[2].kind, ChatItemKind::ToolCall);
        assert_eq!(snap.items[2].title, "Run tests");
        assert_eq!(snap.items[2].text, "cargo test");
        assert_eq!(snap.items[3].kind, ChatItemKind::ToolResult);
        assert_eq!(snap.items[3].text, "The command exited with code 0.");
        assert_eq!(snap.items[4].kind, ChatItemKind::Assistant);
        assert_eq!(snap.items[4].text, "수정을 마쳤습니다.");

        // Both transcript.jsonl and transcript_full.jsonl exist: resolve_transcript prefers
        // transcript_full.jsonl (matching agy's hook payload) even if stored bound transcript.jsonl.
        let transcript_full = logs.join("transcript_full.jsonl");
        fs::write(&transcript_full, format!("{}\n", lines.join("\n"))).unwrap();
        let stored_compact = StoredLaunch {
            session_id: Some("conv-agy-77".to_owned()),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            ..stored
        };
        let snap_full = poll_session_in(&roots, Some(&stored_compact), b"/tmp/agy-demo", 0);
        assert!(snap_full.bound);
        assert_eq!(
            snap_full.transcript_path,
            transcript_full.to_string_lossy().as_ref()
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn agy_and_runtime_injected_metadata_and_system_steps_are_filtered_from_chat() {
        let dir = std::env::temp_dir().join(format!("chat-agy-filter-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let agy_path = dir.join("agy-filtered.jsonl");
        let agy_lines = [
            // 1. source: "SYSTEM" without <USER_REQUEST> -> completely filtered
            r#"{"step_index":0,"source":"SYSTEM","type":"USER_INPUT","content":"<system_instruction>Internal runtime rule</system_instruction>"}"#,
            r#"{"step_index":1,"source":"system","type":"GENERIC","content":"Internal system event"}"#,
            // 2. <CONTEXT_SUMMARY> + <ADDITIONAL_METADATA> without <USER_REQUEST> -> completely filtered
            r#"{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<CONTEXT_SUMMARY>\n이전 대화 압축 요약\n</CONTEXT_SUMMARY>\n<ADDITIONAL_METADATA>\n{\"timestamp\":\"2026-11-14T00:00:00Z\"}\n</ADDITIONAL_METADATA>"}"#,
            // 3. [plan review] inside <USER_REQUEST> and standalone -> completely filtered
            r#"{"step_index":3,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>[plan review]\nPlease review the attached plan.</USER_REQUEST>"}"#,
            r#"{"step_index":4,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"[plan review]"}"#,
            // 4. <ADDITIONAL_METADATA> / <USER_SETTINGS_CHANGE> / <EPHEMERAL_MESSAGE> standalone -> filtered
            r#"{"step_index":5,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<ADDITIONAL_METADATA>{\"k\":1}</ADDITIONAL_METADATA>"}"#,
            r#"{"step_index":6,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_SETTINGS_CHANGE>{\"model\":\"x\"}</USER_SETTINGS_CHANGE>"}"#,
            r#"{"step_index":7,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<EPHEMERAL_MESSAGE>ephemeral</EPHEMERAL_MESSAGE>"}"#,
            // 5. Real user request with trailing metadata blocks -> keeps ONLY "실제 질문"
            r#"{"step_index":8,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>실제 질문</USER_REQUEST>\n<ADDITIONAL_METADATA>{\"cwd\":\"/tmp\"}</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>{\"mode\":\"fast\"}</USER_SETTINGS_CHANGE>"}"#,
            // 6. Assistant message mentioning XML tags stays intact
            r#"{"step_index":9,"source":"MODEL","type":"PLANNER_RESPONSE","content":"<system-reminder> 태그는 내부 알림입니다."}"#,
        ];
        fs::write(&agy_path, format!("{}\n", agy_lines.join("\n"))).unwrap();
        let agy_snap = poll_transcript_file(VaultAgent::Agy, "agy-filtered", &agy_path, 0);
        assert_eq!(agy_snap.items.len(), 2);
        assert_eq!(agy_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(agy_snap.items[0].text, "실제 질문");
        assert_eq!(agy_snap.items[1].kind, ChatItemKind::Assistant);
        assert_eq!(
            agy_snap.items[1].text,
            "<system-reminder> 태그는 내부 알림입니다."
        );

        // Claude/Codex mixed <system-reminder> and standalone <system-reminder> / <turn_aborted>
        let claude_path = dir.join("claude-reminders.jsonl");
        let claude_lines = [
            r#"{"type":"user","message":{"role":"user","content":"<system-reminder>\nStandalone hook note\n</system-reminder>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<system-reminder>Before hint</system-reminder>\n앞쪽 리마인더 제거 후 질문"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"뒤쪽 리마인더 제거 전 질문\n<system-reminder>After hint</system-reminder>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<turn_aborted>\nInterrupted\n</turn_aborted>"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"Caveat: The messages below were generated by the user while running local commands. Do not respond."}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<local-command-stderr>err</local-command-stderr>"}}"#,
        ];
        fs::write(&claude_path, format!("{}\n", claude_lines.join("\n"))).unwrap();
        let claude_snap = poll_transcript_file(VaultAgent::Claude, "claude-rem", &claude_path, 0);
        assert_eq!(claude_snap.items.len(), 2);
        assert_eq!(claude_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(claude_snap.items[0].text, "앞쪽 리마인더 제거 후 질문");
        assert_eq!(claude_snap.items[1].kind, ChatItemKind::User);
        assert_eq!(claude_snap.items[1].text, "뒤쪽 리마인더 제거 전 질문");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn add_image_paths_caps_at_max_text_and_roundtrips_wire() {
        use krill_proto::screen::Msg as _;

        let mut item = ChatItem {
            kind: ChatItemKind::User,
            text: "check these screenshots".into(),
            ..ChatItem::default()
        };
        let paths: Vec<String> = (0..100)
            .map(|i| format!("/tmp/krill-paste/{}/image_{i:03}.png", "nested".repeat(12)))
            .collect();
        add_image_paths(&mut item, &paths);
        assert!(
            item.file_path.len() <= MAX_TEXT,
            "file_path len {} exceeded MAX_TEXT ({MAX_TEXT})",
            item.file_path.len()
        );
        let kept: Vec<&str> = item.file_path.lines().collect();
        assert!(!kept.is_empty());
        for (idx, line) in kept.iter().enumerate() {
            assert_eq!(*line, paths[idx], "stopped path must remain complete");
        }
        assert!(kept.len() < paths.len());

        let snap = ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "sid".into(),
            transcript_path: "/tmp/sid.jsonl".into(),
            bound: true,
            items: vec![item],
            ..ChatPollSnapshot::default()
        };
        let reply = krill_proto::control::Reply::AgentHistory(
            krill_proto::agent_history::Response::ChatPolled(snap),
        );
        let frame = reply.encode().expect("encode ChatPolled");
        let decoded =
            krill_proto::control::Reply::decode(frame[4], frame.get(5..).expect("ipc body"))
                .expect("decode ChatPolled must succeed within MAX_TEXT");
        assert_eq!(decoded, reply);
    }

    #[test]
    fn latest_page_handles_unflushed_giant_tail_and_giant_plus_partial_without_stalling() {
        // Subcase A: complete record followed by an unflushed >512 KiB tail with no trailing `\n`.
        let (dir_a, path_a) = audit_fixture("giant-unflushed");
        let old = claude_record("before unflushed");
        let unflushed = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":\"{}\"}}",
            "z".repeat(650_000)
        );
        fs::write(&path_a, format!("{old}{unflushed}")).unwrap();
        let file_len_a = fs::metadata(&path_a).unwrap().len();
        let resolved_a = poll_transcript_file(VaultAgent::Claude, "sid", &path_a, 0);
        let (_, start_a) = latest_page(resolved_a.clone(), None).unwrap();
        assert!(
            start_a < file_len_a,
            "unflushed giant tail must strictly reduce start ({start_a} vs {file_len_a})"
        );
        assert_eq!(start_a, u64::try_from(old.len()).unwrap());
        let (earlier_a, zero_a) = latest_page(resolved_a, Some(start_a)).unwrap();
        assert_eq!(zero_a, 0);
        assert_eq!(earlier_a.items.len(), 1);
        assert_eq!(earlier_a.items[0].text, "before unflushed");
        fs::remove_dir_all(dir_a).ok();

        // Subcase B: complete >512 KiB record followed by a partial trailing line.
        let (dir_b, path_b) = audit_fixture("giant-plus-partial");
        let old_b = claude_record("before giant");
        let giant_b = claude_record(&"y".repeat(650_000));
        let partial_b = r#"{"type":"user","message":{"content":"streaming""#;
        fs::write(&path_b, format!("{old_b}{giant_b}{partial_b}")).unwrap();
        let resolved_b = poll_transcript_file(VaultAgent::Claude, "sid", &path_b, 0);
        let (latest_b, start_b) = latest_page(resolved_b.clone(), None).unwrap();
        assert_eq!(start_b, u64::try_from(old_b.len()).unwrap());
        assert_eq!(latest_b.items.len(), 1);
        assert_eq!(latest_b.items[0].text, "Skipped oversized entry");
        let (earlier_b, zero_b) = latest_page(resolved_b, Some(start_b)).unwrap();
        assert_eq!(zero_b, 0);
        assert_eq!(earlier_b.items.len(), 1);
        assert_eq!(earlier_b.items[0].text, "before giant");
        fs::remove_dir_all(dir_b).ok();
    }

    #[test]
    fn opencode_json_chat_rejects_path_traversal_and_symlinks() {
        let (dir, _) = audit_fixture("oc-traversal");
        let storage = dir.join("storage");
        let session_dir = storage.join("session/global");
        let msg_dir = storage.join("message/ses_safe");
        let ok_part_dir = storage.join("part/msg_ok");
        let secret_dir = dir.join("secret");
        for d in [&session_dir, &msg_dir, &ok_part_dir, &secret_dir] {
            fs::create_dir_all(d).unwrap();
        }
        let secret_file = secret_dir.join("pwn.json");
        fs::write(&secret_file, r#"{"type":"text","text":"SECRET_TRAVERSAL"}"#).unwrap();
        let session_file = session_dir.join("ses_safe.json");
        fs::write(&session_file, "{}").unwrap();
        fs::write(
            msg_dir.join("msg_001.json"),
            r#"{"id":"../../secret","role":"assistant","content":"safe body"}"#,
        )
        .unwrap();
        fs::write(
            msg_dir.join("msg_002.json"),
            r#"{"id":"msg_ok","role":"assistant"}"#,
        )
        .unwrap();
        fs::write(
            ok_part_dir.join("part_001.json"),
            r#"{"type":"text","text":"visible part"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&secret_file, ok_part_dir.join("part_002.json")).unwrap();

        let snap = poll_transcript_file(VaultAgent::OpenCode, "ses_safe", &session_file, 0);
        assert!(snap.bound);
        let texts: Vec<&str> = snap.items.iter().map(|i| i.text.as_str()).collect();
        assert!(texts.contains(&"safe body"), "{texts:?}");
        assert!(texts.contains(&"visible part"), "{texts:?}");
        assert!(
            !texts.iter().any(|t| t.contains("SECRET_TRAVERSAL")),
            "traversal/symlink leaked into chat items: {texts:?}"
        );
        fs::remove_dir_all(dir).ok();
    }
}

#[cfg(test)]
mod cross_platform_tests {
    use super::*;

    #[test]
    fn windows_and_msys_claude_path_matching_resolves_transcript() {
        let dir = std::env::temp_dir().join(format!("chat-win-msys-claude-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();

        // Case 1: Win32 cwd (`D:\work\App`), stored profile `"claude.exe"`, MSYS cwd inside transcript (`/d/work/App`),
        // and Claude folder named `D--work-App` with >16 metadata lines and >32KB snapshot before first `cwd` record.
        let root1 = dir.join("c1");
        let proj1 = root1.join("projects/D--work-App");
        fs::create_dir_all(&proj1).unwrap();
        let deep_file = proj1.join("sid-deep.jsonl");
        let mut lines = Vec::new();
        for i in 0..20 {
            lines.push(format!(r#"{{"type":"mode","index":{i}}}"#));
        }
        let big_pad = "x".repeat(40 * 1024);
        lines.push(format!(
            r#"{{"type":"file-history-snapshot","snapshot":{{"pad":"{big_pad}"}}}}"#
        ));
        lines.push(
            r#"{"type":"user","sessionId":"sid-deep","cwd":"/d/work/App","message":{"role":"user","content":"hello from windows msys"}}"#
                .to_owned(),
        );
        fs::write(&deep_file, format!("{}\n", lines.join("\n"))).unwrap();

        assert_eq!(
            peek_jsonl_id_and_cwd(&deep_file),
            Some(("sid-deep".to_owned(), "/d/work/App".to_owned()))
        );

        let roots1 = VaultRoots {
            claude: vec![root1.clone()],
            ..VaultRoots::default()
        };
        let stored_exe = crate::agent::control::StoredLaunch {
            profile: "claude.exe".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let snap1 = poll_session_in(&roots1, Some(&stored_exe), br"D:\work\App", 0);
        assert!(
            snap1.bound,
            "D:\\work\\App + claude.exe must bind MSYS transcript"
        );
        assert_eq!(snap1.items.len(), 1);
        assert_eq!(snap1.items[0].text, "hello from windows msys");
        assert!(claude_project_dir(&root1, r"D:\work\App").is_some());

        // Case 2: Verbatim Windows cwd `\\?\D:\work\App` matching lowercase `projects/d--work-App` or MSYS `projects/-d-work-App`.
        let root2 = dir.join("c2");
        let proj2 = root2.join("projects/-d-work-App");
        fs::create_dir_all(&proj2).unwrap();
        fs::write(
            proj2.join("sid-msys-dir.jsonl"),
            "{\"type\":\"user\",\"sessionId\":\"sid-msys-dir\",\"cwd\":\"/d/work/App\",\"message\":{\"role\":\"user\",\"content\":\"msys dir hit\"}}\n",
        )
        .unwrap();
        let roots2 = VaultRoots {
            claude: vec![root2],
            ..VaultRoots::default()
        };
        let stored_claude = crate::agent::control::StoredLaunch {
            profile: "claude".into(),
            ..stored_exe.clone()
        };
        let snap2 = poll_session_in(&roots2, Some(&stored_claude), br"\\?\D:\work\App", 0);
        assert!(
            snap2.bound,
            "\\\\?\\D:\\work\\App must resolve projects/-d-work-App"
        );
        assert_eq!(snap2.items[0].text, "msys dir hit");

        // Case 3: Reverse MSYS session cwd `/d/work/App` matching Windows `projects/D--work-App`,
        // AND drive root `D:\` matching `projects/D--` or `projects/D-`.
        let root3 = dir.join("c3");
        let proj3 = root3.join("projects/D--work-App");
        let proj_drive = root3.join("projects/D--");
        fs::create_dir_all(&proj3).unwrap();
        fs::create_dir_all(&proj_drive).unwrap();
        fs::write(
            proj3.join("sid-win-dir.jsonl"),
            "{\"type\":\"user\",\"sessionId\":\"sid-win-dir\",\"cwd\":\"D:\\\\work\\\\App\",\"message\":{\"role\":\"user\",\"content\":\"win dir from msys\"}}\n",
        )
        .unwrap();
        fs::write(
            proj_drive.join("sid-drive-root.jsonl"),
            "{\"type\":\"user\",\"sessionId\":\"sid-drive-root\",\"cwd\":\"D:\\\\\",\"message\":{\"role\":\"user\",\"content\":\"drive root hit\"}}\n",
        )
        .unwrap();
        let roots3 = VaultRoots {
            claude: vec![root3],
            ..VaultRoots::default()
        };
        let snap3 = poll_session_in(&roots3, Some(&stored_claude), b"/d/work/App", 0);
        assert!(snap3.bound);
        assert_eq!(snap3.items[0].text, "win dir from msys");
        let snap_drive = poll_session_in(&roots3, Some(&stored_claude), br"D:\", 0);
        assert!(snap_drive.bound);
        assert_eq!(snap_drive.items[0].text, "drive root hit");

        // Case 4: Fallback projects scan (>256 older `.jsonl` files must not hide the newest transcript by mtime).
        let root4 = dir.join("c4");
        let proj4 = root4.join("projects/custom-alias-dir");
        fs::create_dir_all(&proj4).unwrap();
        let old_time =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let new_time = old_time + std::time::Duration::from_secs(600);
        for i in 0..270 {
            let p = proj4.join(format!("{i:04}-empty.jsonl"));
            let f = File::create(&p).unwrap();
            f.set_times(fs::FileTimes::new().set_modified(old_time))
                .unwrap();
        }
        let newest_p = proj4.join("zzz-newest.jsonl");
        fs::write(
            &newest_p,
            "{\"type\":\"user\",\"sessionId\":\"sid-fallback-newest\",\"cwd\":\"D:\\\\work\\\\FallbackProj\",\"message\":{\"role\":\"user\",\"content\":\"newest past 256\"}}\n",
        )
        .unwrap();
        File::options()
            .write(true)
            .open(&newest_p)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(new_time))
            .unwrap();
        let roots4 = VaultRoots {
            claude: vec![root4.clone()],
            ..VaultRoots::default()
        };
        let snap4 = poll_session_in(&roots4, Some(&stored_claude), br"D:\work\FallbackProj", 0);
        assert!(
            snap4.bound,
            "fallback projects scan must sort by mtime instead of missing transcripts after 256 older files"
        );
        assert_eq!(snap4.items[0].text, "newest past 256");

        let empty_ids = BTreeSet::new();
        let empty_paths = BTreeSet::new();
        let filter = CwdFallbackFilter {
            min_birth_secs: None,
            claimed_ids: &empty_ids,
            claimed_paths: &empty_paths,
        };
        let mut expired_budget = ScanBudget {
            remaining: 2048,
            deadline: Instant::now(),
            exhausted: false,
        };
        assert_eq!(
            resolve_transcript_uncached(
                &roots4,
                VaultAgent::Claude,
                &stored_claude,
                r"D:\work\FallbackProj",
                &filter,
                &mut expired_budget,
            ),
            None
        );
        assert!(expired_budget.exhausted);

        let mut exact_budget = ScanBudget {
            remaining: 1,
            deadline: Instant::now() + Duration::from_secs(10),
            exhausted: false,
        };
        assert_eq!(
            resolve_transcript_uncached(
                &roots4,
                VaultAgent::Claude,
                &stored_claude,
                r"D:\work\FallbackProj",
                &filter,
                &mut exact_budget,
            ),
            Some((newest_p.clone(), "sid-fallback-newest".into()))
        );
        assert_eq!(exact_budget.remaining, 0);
        assert!(!exact_budget.exhausted);

        fs::create_dir_all(root4.join("projects/aaa-decoy")).unwrap();
        let mut truncated_budget = ScanBudget {
            remaining: 1,
            deadline: Instant::now() + Duration::from_secs(10),
            exhausted: false,
        };
        assert_eq!(
            resolve_transcript_uncached(
                &roots4,
                VaultAgent::Claude,
                &stored_claude,
                r"D:\work\FallbackProj",
                &filter,
                &mut truncated_budget,
            ),
            None
        );
        assert!(truncated_budget.exhausted);

        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(all(test, unix))]
mod performance_tests {
    use super::*;
    #[test]
    fn opencode_oversized_json_is_not_read_or_acknowledged_as_complete() {
        let dir = std::env::temp_dir().join(format!("chat-opencode-bound-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_POLL_BYTES + 1).unwrap();
        let result = poll_transcript_file(VaultAgent::OpenCode, "session", &path, 13);
        assert!(!result.bound);
        assert!(result.reset);
        assert_eq!(result.next_offset, 0);
        assert!(result.items.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_same_size_rewrite_invalidates_synthetic_cursor() {
        let dir =
            std::env::temp_dir().join(format!("chat-opencode-rewrite-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        fs::write(&path, r#"{"messages":[{"role":"user","content":"first"}]}"#).unwrap();
        let first = poll_transcript_file(VaultAgent::OpenCode, "session", &path, 0);
        let unchanged =
            poll_transcript_file(VaultAgent::OpenCode, "session", &path, first.next_offset);
        assert!(unchanged.items.is_empty());
        let replacement = dir.join("replace.json");
        fs::write(
            &replacement,
            r#"{"messages":[{"role":"user","content":"other"}]}"#,
        )
        .unwrap();
        fs::rename(replacement, &path).unwrap();
        let changed =
            poll_transcript_file(VaultAgent::OpenCode, "session", &path, first.next_offset);
        assert!(changed.reset);
        assert_eq!(changed.items[0].text, "other");
        assert_ne!(changed.next_offset, first.next_offset);
        assert!(changed.next_offset < (1_u64 << 53));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn transcript_resolution_cache_is_scoped_to_account_and_stored_binding() {
        let dir = std::env::temp_dir().join(format!("chat-path-scope-{}", std::process::id()));
        let roots = VaultRoots {
            claude: vec![dir.clone()],
            ..VaultRoots::default()
        };
        let mut stored = StoredLaunch {
            profile: "claude".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some("first".into()),
            transcript_path: None,
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let empty_ids = BTreeSet::new();
        let empty_paths = BTreeSet::new();
        let filter = CwdFallbackFilter {
            min_birth_secs: None,
            claimed_ids: &empty_ids,
            claimed_paths: &empty_paths,
        };
        assert!(resolve_transcript(&roots, VaultAgent::Claude, &stored, "", &filter).is_none());
        fs::create_dir_all(dir.join("projects/demo")).unwrap();
        let path = dir.join("projects/demo/other.jsonl");
        fs::write(&path, "{}\n").unwrap();
        stored.session_id = Some("other".into());
        assert_eq!(
            resolve_transcript(&roots, VaultAgent::Claude, &stored, "", &filter),
            Some((path, "other".into()))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn claude_cwd_fallback_reads_the_encoded_project_folder_past_the_scan_budget() {
        let dir = std::env::temp_dir().join(format!("chat-claude-dir-{}", std::process::id()));
        let roots = VaultRoots {
            claude: vec![dir.clone()],
            ..VaultRoots::default()
        };
        // More decoys than the bounded `projects/` scan visits, so only the direct lookup can find it.
        for index in 0..300 {
            fs::create_dir_all(dir.join(format!("projects/-decoy-{index:03}"))).unwrap();
        }
        let cwd = "/work/한 repo.v2";
        let project = dir.join("projects/-work---repo-v2");
        fs::create_dir_all(&project).unwrap();
        assert_eq!(claude_project_dir(&dir, cwd), Some(project.clone()));
        let line = |sid: &str| format!("{}\n", serde_json::json!({"sessionId":sid,"cwd":cwd}));
        fs::write(project.join("older.jsonl"), line("older")).unwrap();
        fs::write(project.join("newer.jsonl"), line("newer")).unwrap();
        File::options()
            .write(true)
            .open(project.join("older.jsonl"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let mut stored = StoredLaunch {
            profile: "claude".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let empty_ids = BTreeSet::new();
        let empty_paths = BTreeSet::new();
        let filter = CwdFallbackFilter {
            min_birth_secs: None,
            claimed_ids: &empty_ids,
            claimed_paths: &empty_paths,
        };
        let mut budget = ScanBudget::new();
        assert_eq!(
            resolve_transcript_uncached(
                &roots,
                VaultAgent::Claude,
                &stored,
                cwd,
                &filter,
                &mut budget
            ),
            Some((project.join("newer.jsonl"), "newer".into()))
        );
        stored.session_id = Some("older".into());
        assert_eq!(
            resolve_transcript_uncached(
                &roots,
                VaultAgent::Claude,
                &stored,
                cwd,
                &filter,
                &mut budget
            ),
            Some((project.join("older.jsonl"), "older".into()))
        );
        // A launched session whose file does not exist yet never borrows another conversation in the folder.
        stored.session_id = Some("not-written-yet".into());
        assert_eq!(
            resolve_transcript_uncached(
                &roots,
                VaultAgent::Claude,
                &stored,
                cwd,
                &filter,
                &mut budget
            ),
            None
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn codex_cwd_fallback_skips_old_date_folders_and_ignores_name_order_within_a_day() {
        use std::os::macos::fs::FileTimesExt as _;
        let dir = std::env::temp_dir().join(format!("chat-codex-newest-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let roots = VaultRoots {
            codex: vec![dir.clone()],
            ..VaultRoots::default()
        };
        // A Windows workspace with Hangul, written as Codex records it in `session_meta`.
        let cwd = r"C:\Users\user\orca\workspaces\onetab.bundle\간단작업";
        let rollout = |day: &Path, time: &str, id: &str| {
            fs::create_dir_all(day).unwrap();
            let path = day.join(format!("rollout-{time}-{id}.jsonl"));
            let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}});
            fs::write(&path, format!("{meta}\n")).unwrap();
            path
        };
        // More same-cwd history than the whole scan budget. Walked first (NTFS lists names
        // ascending), it used to exhaust the budget, and an exhausted scan answers nothing.
        for day in 1..=30 {
            for n in 0..70 {
                rollout(
                    &dir.join(format!("sessions/2025/01/{day:02}")),
                    &format!("2025-01-{day:02}T00-00-{n:02}"),
                    &format!("old-{day}-{n}"),
                );
            }
        }
        // A future folder never ages into pruning. Within it, a copied file sorts after the
        // live rollout but was born before the session: name order must not hide the live one.
        let day = dir.join("sessions/2999/01/01");
        let copied = rollout(&day, "2999-01-01T09-00-00", "copied-before-launch");
        File::options()
            .write(true)
            .open(&copied)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_created(std::time::SystemTime::now() - Duration::from_secs(3600)),
            )
            .unwrap();
        let live = rollout(&day, "2999-01-01T08-30-00", "live");
        let stored = StoredLaunch {
            profile: "codex".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: cwd.as_bytes().to_vec(),
            hibernation_blocked: true,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let empty_ids = BTreeSet::new();
        let empty_paths = BTreeSet::new();
        let filter = CwdFallbackFilter {
            min_birth_secs: Some(UNIX_EPOCH.elapsed().unwrap().as_secs() - 60),
            claimed_ids: &empty_ids,
            claimed_paths: &empty_paths,
        };
        let mut budget = ScanBudget::new();
        assert_eq!(
            resolve_transcript_uncached(
                &roots,
                VaultAgent::Codex,
                &stored,
                cwd,
                &filter,
                &mut budget
            ),
            Some((live.clone(), "live".into()))
        );
        // 2025 ended long before the session, so its folders were never opened.
        assert!(budget.remaining > 2000);

        let mut stored_by_id = stored;
        stored_by_id.session_id = Some("live".into());
        let mut id_budget = ScanBudget::new();
        assert_eq!(
            resolve_transcript_uncached(
                &roots,
                VaultAgent::Codex,
                &stored_by_id,
                cwd,
                &filter,
                &mut id_budget
            ),
            Some((live, "live".into()))
        );
        assert!(id_budget.remaining > 2000);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pasted_image_paths_ride_on_the_user_prompt_even_when_the_record_is_oversized() {
        let dir = std::env::temp_dir().join(format!("chat-image-paths-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        // A retina screenshot's base64 alone is past the 512 KiB line cap.
        let base64 = "A".repeat(900 * 1024);
        let claude_path = dir.join("claude-images.jsonl");
        let claude_lines = [
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"text","text":"[Image #1] 왜 이렇게 뜨냐?"}},{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{base64}"}}}}]}}}}"#
            ),
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"[Image: source: /tmp/krill-paste/a.png]"},{"type":"text","text":"[Image: source: /tmp/claude/images/2.png, original 5200x2742, displayed at 2000x1055.]"}]}}"#.to_owned(),
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"봤습니다"}]}}"#.to_owned(),
        ];
        fs::write(&claude_path, format!("{}\n", claude_lines.join("\n"))).unwrap();
        let mut items = Vec::new();
        let mut offset = 0;
        // The oversized record ends its poll batch; keep reading like the app does.
        for _ in 0..4 {
            let snap = poll_transcript_file(VaultAgent::Claude, "claude-img", &claude_path, offset);
            items.extend(snap.items);
            offset = snap.next_offset;
        }
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].kind, ChatItemKind::User);
        assert_eq!(items[0].text, "[Image #1] 왜 이렇게 뜨냐?");
        assert_eq!(
            items[0].file_path,
            "/tmp/krill-paste/a.png\n/tmp/claude/images/2.png"
        );
        assert_eq!(items[1].text, "봤습니다");

        let mut raw = ChatItem {
            text: "/var/folders/x/T/krill-paste/clipboard-1.png '/Users/me/스크린샷 1.PNG' 이거 봐 /tmp/c.png".into(),
            ..ChatItem::default()
        };
        take_leading_image_paths(&mut raw);
        assert_eq!(raw.text, "이거 봐 /tmp/c.png");
        assert_eq!(
            raw.file_path,
            "/var/folders/x/T/krill-paste/clipboard-1.png\n/Users/me/스크린샷 1.PNG"
        );

        let codex_path = dir.join("rollout-codex-images.jsonl");
        let codex_lines = [
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<image name=[Image #1] path=\"/tmp/b.png\">"},{"type":"input_image","image_url":"data:image/png;base64,AAA"},{"type":"input_text","text":"</image>"},{"type":"input_text","text":"이거 봐"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"이거 봐"}}"#,
        ];
        fs::write(&codex_path, format!("{}\n", codex_lines.join("\n"))).unwrap();
        let snap = poll_transcript_file(VaultAgent::Codex, "codex-img", &codex_path, 0);
        assert_eq!(snap.items.len(), 1, "{:?}", snap.items);
        assert_eq!(snap.items[0].text, "이거 봐");
        assert_eq!(snap.items[0].file_path, "/tmp/b.png");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_and_claude_system_injected_user_blocks_are_filtered_from_chat_items() {
        let dir = std::env::temp_dir().join(format!("chat-filter-injected-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let codex_path = dir.join("rollout-codex.jsonl");
        let codex_lines = [
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"<permissions instructions>\nFilesystem sandboxing...\n</permissions instructions>"}]}}"#,
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /Users/macmini/Krill\n\n<INSTRUCTIONS>\n# AGENTS.md — Krill\n</INSTRUCTIONS>"},{"type":"input_text","text":"<environment_context>\n  <cwd>/Users/macmini/Krill</cwd>\n</environment_context>"}]}}"##,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<image name=[Image #1] path=\"/tmp/a.png\">"},{"type":"input_image","image_url":"data:image/png;base64,AAA"},{"type":"input_text","text":"</image>"},{"type":"input_text","text":"실제 유저 질문입니다"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<skill>\n<name>krill</name>\n<path>/tmp/SKILL.md</path>\n</skill>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<subagent_notification>\n{\"agent_id\":\"123\"}\n</subagent_notification>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"답변입니다"}]}}"#,
        ];
        fs::write(&codex_path, format!("{}\n", codex_lines.join("\n"))).unwrap();
        let codex_snap = poll_transcript_file(VaultAgent::Codex, "codex-sys", &codex_path, 0);
        assert_eq!(codex_snap.items.len(), 2);
        assert_eq!(codex_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(codex_snap.items[0].text, "실제 유저 질문입니다");
        assert_eq!(codex_snap.items[1].kind, ChatItemKind::Assistant);
        assert_eq!(codex_snap.items[1].text, "답변입니다");

        let claude_path = dir.join("claude-meta.jsonl");
        let claude_lines = [
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base instructions for this skill: ..."}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>a1</task-id>\n</task-notification>"}}"#,
            r#"{"type":"user","isVisibleInTranscriptOnly":true,"isCompactSummary":true,"message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context."}}"#,
            r#"{"type":"user","message":{"role":"user","content":"클로드 실제 프롬프트"}}"#,
        ];
        fs::write(&claude_path, format!("{}\n", claude_lines.join("\n"))).unwrap();
        let claude_snap = poll_transcript_file(VaultAgent::Claude, "claude-sys", &claude_path, 0);
        assert_eq!(claude_snap.items.len(), 1);
        assert_eq!(claude_snap.items[0].kind, ChatItemKind::User);
        assert_eq!(claude_snap.items[0].text, "클로드 실제 프롬프트");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_agy_session_does_not_bind_older_or_claimed_transcript_in_same_cwd() {
        let dir = std::env::temp_dir().join(format!("chat-agy-isolation-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let logs = dir.join("brain/conv-old-session/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\n이전 세션 메시지\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"검토","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"ls\"","Cwd":"\"/tmp/agy-iso\""}}]}"#,
        ];
        fs::write(&transcript, format!("{}\n", lines.join("\n"))).unwrap();

        let roots = VaultRoots {
            agy: vec![dir.clone()],
            ..VaultRoots::default()
        };
        let stored = StoredLaunch {
            profile: "agy".to_owned(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: b"/tmp/agy-iso".to_vec(),
            hibernation_blocked: true,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };

        // 1) 이미 다른 세션이 선점(claimed)한 대화 ID면 바인딩하지 않는다.
        let mut claimed_ids = BTreeSet::new();
        claimed_ids.insert("conv-old-session".to_owned());
        let claimed = (claimed_ids, BTreeSet::new());
        let (snap_claimed, resolved_claimed) =
            poll_session_in_bounded(&roots, Some(&stored), b"/tmp/agy-iso", 0, None, &claimed);
        assert!(!snap_claimed.bound);
        assert!(snap_claimed.items.is_empty());
        assert!(resolved_claimed.is_none());

        // 2) 새 세션 시작 시각(min_birth_secs)이 기존 트랜스크립트 생성 시각보다 미래면 바인딩하지 않는다.
        let future_launch = file_birth_or_mtime(&transcript).unwrap_or(0) + 60;
        let empty_claimed = (BTreeSet::new(), BTreeSet::new());
        let (snap_new, resolved_new) = poll_session_in_bounded(
            &roots,
            Some(&stored),
            b"/tmp/agy-iso",
            0,
            Some(future_launch),
            &empty_claimed,
        );
        assert!(!snap_new.bound);
        assert!(snap_new.items.is_empty());
        assert!(resolved_new.is_none());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn agy_created_at_and_edit_write_patch_diffs_are_preserved() {
        let mut out = Vec::new();
        let agy_str: Value = serde_json::from_str(
            r#"{"source":"MODEL","created_at":"2026-11-21T12:00:00Z","tool_calls":[{"id":"t1","name":"replace_file_content","args":{"TargetFile":"src/lib.rs","TargetContent":"let x = 1;","ReplacementContent":"let x = 2;\nlet y = 3;","StartLine":10}}]}"#,
        )
        .unwrap();
        parse_line_into_items(VaultAgent::Agy, &agy_str, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].at, "2026-11-21T12:00:00Z");
        assert_eq!(out[0].file_path, "src/lib.rs");
        assert!(out[0].text.contains("--- a/src/lib.rs"));
        assert!(out[0].text.contains("+++ b/src/lib.rs"));
        assert!(out[0].text.contains("@@ -10,1 +10,2 @@"));
        assert!(out[0].text.contains("-let x = 1;"));
        assert!(out[0].text.contains("+let x = 2;"));
        assert!(out[0].text.contains("+let y = 3;"));

        let mut out_num = Vec::new();
        let agy_epoch: Value = serde_json::from_str(
            r#"{"source":"USER_EXPLICIT","created_at":1795230000,"content":"hi"}"#,
        )
        .unwrap();
        parse_line_into_items(VaultAgent::Agy, &agy_epoch, &mut out_num);
        assert_eq!(out_num[0].at, "1795230000");

        let mut claude_out = Vec::new();
        let claude_tools: Value = serde_json::from_str(
            r#"{"type":"assistant","timestamp":"2026-11-21T12:01:00Z","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"e1","name":"Edit","input":{"file_path":"a.rs","old_string":"old1","new_string":"new1"}},
                {"type":"tool_use","id":"e2","name":"MultiEdit","input":{"file_path":"b.rs","edits":[{"old_string":"a","new_string":"b"},{"old_string":"c","new_string":"d"}]}},
                {"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"c.rs","content":"fn main() {}\n"}}
            ]}}"#,
        )
        .unwrap();
        parse_line_into_items(VaultAgent::Claude, &claude_tools, &mut claude_out);
        assert_eq!(claude_out.len(), 3);
        assert!(claude_out[0].text.contains("--- a/a.rs"));
        assert!(claude_out[0].text.contains("-old1"));
        assert!(claude_out[0].text.contains("+new1"));
        assert!(claude_out[1].text.contains("--- a/b.rs"));
        assert!(claude_out[1].text.contains("-c"));
        assert!(claude_out[1].text.contains("+d"));
        assert!(claude_out[2].text.contains("+++ b/c.rs"));
        assert!(claude_out[2].text.contains("+fn main() {}"));
    }

    #[test]
    fn cwd_fallback_filter_keeps_allowing_transcript_after_launch_metadata_rewrite() {
        let root = std::env::temp_dir().join(format!(
            "krill-chat-launched-at-rewrite-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let control = crate::agent::control::Control::new(Some(&root));
        let sid = krill_proto::SessionId(404);
        control
            .remember_session(
                sid,
                &krill_proto::control::AgentLaunch {
                    profile: "claude".into(),
                    permission: krill_proto::agent::Permission::Manual,
                },
                None,
                b"/work".to_vec(),
                None,
            )
            .unwrap();
        let transcript = root.join("transcript.jsonl");
        fs::write(&transcript, "{\"sessionId\":\"conv-1\"}\n").unwrap();
        let birth = file_birth_or_mtime(&transcript).unwrap();
        // Backdate original launch to 60s before transcript creation, then trigger atomic rewrites.
        let orig_launch = birth.saturating_sub(60);
        let launch_file = root.join("agent-launches/404.json");
        let mut raw: Value = serde_json::from_slice(&fs::read(&launch_file).unwrap()).unwrap();
        raw["launched_at"] = serde_json::json!(orig_launch);
        fs::write(&launch_file, serde_json::to_vec(&raw).unwrap()).unwrap();

        control
            .remember_bot_instructions(sid, "system instructions")
            .unwrap();
        control.record_hook_session(
            sid,
            br#"{"hook_event_name":"PreToolUse","tool_name":"Task"}"#,
        );

        let empty_ids = BTreeSet::new();
        let empty_paths = BTreeSet::new();
        let filter = CwdFallbackFilter {
            min_birth_secs: control.launched_at(sid),
            claimed_ids: &empty_ids,
            claimed_paths: &empty_paths,
        };
        assert_eq!(filter.min_birth_secs, Some(orig_launch));
        assert!(
            filter.allows(&transcript, "conv-1"),
            "atomic metadata rewrite must not advance min_birth_secs past transcript birth"
        );
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn opencode_json_and_sqlite_pages_respect_ipc_frame_byte_budget() {
        use krill_proto::agent_history::Response;
        use krill_proto::control::Reply;
        use krill_proto::screen::Msg as _;

        let root = std::env::temp_dir().join(format!("r2d06-oc-budget-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let storage = root.join("opencode/storage");
        let sess_dir = storage.join("session/proj-a");
        let msg_dir = storage.join("message/ses_big");
        fs::create_dir_all(&sess_dir).unwrap();
        fs::create_dir_all(&msg_dir).unwrap();
        let json_path = sess_dir.join("ses_big.json");

        // 100 external message files x ~15 KiB = ~1.5 MiB (> ipc::MAX_FRAME = 1 MiB)
        let big_text = "A".repeat(15_000);
        fs::write(
            &json_path,
            serde_json::to_vec(&serde_json::json!({
                "id": "ses_big",
                "directory": "/tmp/big-proj"
            }))
            .unwrap(),
        )
        .unwrap();
        for i in 0..100 {
            fs::write(
                msg_dir.join(format!("msg-{i:03}.json")),
                serde_json::to_vec(&serde_json::json!({
                    "id": format!("msg-{i:03}"),
                    "role": if i % 2 == 0 { "user" } else { "assistant" },
                    "content": format!("item-{i:03}-{big_text}")
                }))
                .unwrap(),
            )
            .unwrap();
        }

        let mut collected = Vec::new();
        let mut offset = 0u64;
        let mut pages = 0usize;
        loop {
            let page = poll_transcript_file(VaultAgent::OpenCode, "ses_big", &json_path, offset);
            assert!(page.bound);
            let encoded = Reply::AgentHistory(Response::ChatPolled(page.clone()))
                .encode()
                .expect("OpenCode JSON page must encode under ipc::MAX_FRAME");
            assert!(encoded.len() < krill_proto::ipc::MAX_FRAME);
            pages += 1;
            collected.extend(page.items);
            if page.next_offset >= OPENCODE_END {
                break;
            }
            assert!(page.next_offset > offset, "cursor must strictly advance");
            offset = page.next_offset;
            assert!(pages < 20, "pagination must terminate");
        }
        assert!(
            pages >= 2,
            "1.5 MiB transcript must paginate across multiple frames"
        );
        assert_eq!(collected.len(), 100);

        // latest_page must also fit under ipc::MAX_FRAME
        let base_snap = ChatPollSnapshot {
            agent: "opencode".into(),
            session_id: "ses_big".into(),
            transcript_path: json_path.display().to_string(),
            bound: true,
            ..Default::default()
        };
        let (tail, start) = latest_page(base_snap, None).unwrap();
        assert!(start > 0);
        let tail_encoded = Reply::AgentHistory(Response::ChatPolled(tail))
            .encode()
            .expect("OpenCode JSON latest_page must fit under ipc::MAX_FRAME");
        assert!(tail_encoded.len() < krill_proto::ipc::MAX_FRAME);

        // Now verify SQLite backend with 90 x 15 KiB messages (> 1.3 MiB)
        let db_path = root.join("opencode/opencode.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, directory, title, time_created, time_updated) VALUES ('ses_db_big', '/tmp/big-proj', 'Big DB', 1000, 2000)",
            [],
        )
        .unwrap();
        for i in 0..90_i64 {
            let mid = format!("m-{i:03}");
            let pid = format!("p-{i:03}");
            let mdata =
                serde_json::json!({ "role": if i % 2 == 0 { "user" } else { "assistant" } })
                    .to_string();
            let pdata =
                serde_json::json!({ "type": "text", "text": format!("db-{i:03}-{big_text}") })
                    .to_string();
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, 'ses_db_big', ?2, ?3)",
                rusqlite::params![mid, 1000 + i, mdata],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part (id, message_id, session_id, time_created, data) VALUES (?1, ?2, 'ses_db_big', ?3, ?4)",
                rusqlite::params![pid, mid, 1000 + i, pdata],
            )
            .unwrap();
        }
        drop(conn);

        let mut db_collected = Vec::new();
        let mut db_offset = 0u64;
        let mut db_pages = 0usize;
        loop {
            let page =
                poll_transcript_file(VaultAgent::OpenCode, "ses_db_big", &db_path, db_offset);
            assert!(page.bound);
            let encoded = Reply::AgentHistory(Response::ChatPolled(page.clone()))
                .encode()
                .expect("OpenCode SQLite page must encode under ipc::MAX_FRAME");
            assert!(encoded.len() < krill_proto::ipc::MAX_FRAME);
            db_pages += 1;
            db_collected.extend(page.items);
            if page.next_offset >= OPENCODE_END {
                break;
            }
            assert_ne!(page.next_offset, db_offset);
            db_offset = page.next_offset;
            assert!(db_pages < 20, "SQLite pagination must terminate");
        }
        assert!(db_pages >= 2);
        assert_eq!(db_collected.len(), 90);

        let db_snap = ChatPollSnapshot {
            agent: "opencode".into(),
            session_id: "ses_db_big".into(),
            transcript_path: db_path.display().to_string(),
            bound: true,
            ..Default::default()
        };
        let (db_tail, db_start) = latest_page(db_snap, None).unwrap();
        assert!(db_start > 0);
        assert!(
            Reply::AgentHistory(Response::ChatPolled(db_tail))
                .encode()
                .is_ok()
        );

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn opencode_cwd_fallback_finds_pretty_printed_nested_project_json_and_skips_symlinks() {
        let root = std::env::temp_dir().join(format!("r2d07-oc-cwd-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let oc_root = root.join("opencode");
        let proj_dir = oc_root.join("storage/session/proj-hash-1");
        fs::create_dir_all(&proj_dir).unwrap();
        let target_cwd = root.join("my-workspace");
        fs::create_dir_all(&target_cwd).unwrap();

        let pretty_session = proj_dir.join("ses_pretty_07.json");
        fs::write(
            &pretty_session,
            serde_json::to_string_pretty(&serde_json::json!({
                "id": "ses_pretty_07",
                "directory": target_cwd.display().to_string(),
                "messages": []
            }))
            .unwrap(),
        )
        .unwrap();

        #[cfg(unix)]
        {
            let outside = root.join("outside.json");
            fs::write(
                &outside,
                serde_json::to_string_pretty(&serde_json::json!({
                    "id": "ses_symlink_trap",
                    "directory": target_cwd.display().to_string()
                }))
                .unwrap(),
            )
            .unwrap();
            std::os::unix::fs::symlink(&outside, proj_dir.join("ses_symlink_trap.json")).unwrap();
        }

        let roots = VaultRoots {
            opencode: vec![oc_root],
            ..VaultRoots::default()
        };
        let stored = StoredLaunch {
            profile: "opencode".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: None,
            cwd: target_cwd.as_os_str().as_encoded_bytes().to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let snap = poll_session_in(&roots, Some(&stored), &[], 0);
        assert!(
            snap.bound,
            "nested pretty-printed OpenCode JSON must bind by CWD"
        );
        assert_eq!(snap.session_id, "ses_pretty_07");
        assert_eq!(Path::new(&snap.transcript_path), pretty_session);

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn opencode_json_fingerprint_tracks_embedded_and_mismatched_stem_part_updates() {
        let root = std::env::temp_dir().join(format!("r2d15-oc-fp-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let storage = root.join("storage");
        let sess_dir = storage.join("session/proj-1");
        let msg_dir = storage.join("message/ses_fp15");
        let emb_part_dir = storage.join("part/msg-embedded-id");
        let ext_part_dir = storage.join("part/msg-real-json-id");
        for d in [&sess_dir, &msg_dir, &emb_part_dir, &ext_part_dir] {
            fs::create_dir_all(d).unwrap();
        }

        let session_path = sess_dir.join("ses_fp15.json");
        fs::write(
            &session_path,
            serde_json::json!({
                "id": "ses_fp15",
                "directory": "/tmp/fp15",
                "messages": [
                    { "id": "msg-embedded-id", "role": "user" }
                ]
            })
            .to_string(),
        )
        .unwrap();
        // External message filename stem ("0001") deliberately differs from JSON "id" ("msg-real-json-id").
        fs::write(
            msg_dir.join("0001.json"),
            serde_json::json!({ "id": "msg-real-json-id", "role": "assistant" }).to_string(),
        )
        .unwrap();
        fs::write(
            emb_part_dir.join("p1.json"),
            r#"{"type":"text","text":"embedded-v1"}"#,
        )
        .unwrap();
        fs::write(
            ext_part_dir.join("p1.json"),
            r#"{"type":"text","text":"external-v1"}"#,
        )
        .unwrap();

        let snap1 = poll_transcript_file(VaultAgent::OpenCode, "ses_fp15", &session_path, 0);
        assert!(snap1.bound);
        assert_eq!(snap1.items.len(), 2);
        assert_eq!(snap1.items[0].text, "embedded-v1");
        assert_eq!(snap1.items[1].text, "external-v1");

        // Update embedded message's external part file (changing length so stamp changes immediately).
        fs::write(
            emb_part_dir.join("p1.json"),
            r#"{"type":"text","text":"embedded-v2-updated"}"#,
        )
        .unwrap();
        let snap2 = poll_transcript_file(
            VaultAgent::OpenCode,
            "ses_fp15",
            &session_path,
            snap1.next_offset,
        );
        assert_ne!(
            snap2.next_offset, snap1.next_offset,
            "embedded part update must invalidate OpenCode fingerprint"
        );
        assert!(snap2.reset);
        assert_eq!(snap2.items[0].text, "embedded-v2-updated");

        // Update external message's part file whose directory matches JSON "id" (not file stem).
        fs::write(
            ext_part_dir.join("p1.json"),
            r#"{"type":"text","text":"external-v2-updated-longer"}"#,
        )
        .unwrap();
        let snap3 = poll_transcript_file(
            VaultAgent::OpenCode,
            "ses_fp15",
            &session_path,
            snap2.next_offset,
        );
        assert_ne!(
            snap3.next_offset, snap2.next_offset,
            "mismatched-stem external part update must invalidate OpenCode fingerprint"
        );
        assert!(snap3.reset);
        assert_eq!(snap3.items[1].text, "external-v2-updated-longer");

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn jsonl_latest_page_respects_response_byte_budget_without_losing_messages() {
        let root = std::env::temp_dir().join(format!("r3d02-jsonl-budget-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("claude.jsonl");

        // 128 user lines of 4,050 ASCII chars each: total file < MAX_POLL_BYTES (512 KiB),
        // item count == MAX_CHAT_ITEMS (128), but estimated wire bytes = 128 * (4050 + 48) > 512 KiB.
        let mut raw = String::new();
        for i in 0..128usize {
            let prefix = format!("msg-{i:03}-");
            let pad = "a".repeat(4050 - prefix.len());
            let line = serde_json::json!({
                "type": "user",
                "content": format!("{prefix}{pad}")
            })
            .to_string();
            raw.push_str(&line);
            raw.push('\n');
        }
        assert!(
            (raw.len() as u64) <= MAX_POLL_BYTES,
            "test fixture must fit inside one MAX_POLL_BYTES window"
        );
        fs::write(&path, &raw).unwrap();

        let snap = ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "r3d02-sess".into(),
            transcript_path: path.to_string_lossy().into_owned(),
            next_offset: 0,
            reset: false,
            bound: true,
            items: Vec::new(),
            context_usage: None,
        };

        let (page1, start1) = latest_page(snap.clone(), None).unwrap();
        assert_eq!(
            page1.next_offset,
            raw.len() as u64,
            "initial page must reach EOF without omitting tail messages"
        );
        assert_eq!(page1.items.len(), 127);
        assert!(page1.items.first().unwrap().text.starts_with("msg-001-"));
        assert!(page1.items.last().unwrap().text.starts_with("msg-127-"));
        assert!(start1 > 0);
        let page1_bytes: usize = page1.items.iter().map(estimated_chat_item_wire_bytes).sum();
        assert!(page1_bytes <= MAX_CHAT_RESPONSE_BYTES);

        let (page2, start2) = latest_page(snap, Some(start1)).unwrap();
        assert_eq!(start2, 0);
        assert_eq!(page2.next_offset, start1);
        assert_eq!(page2.items.len(), 1);
        assert!(page2.items[0].text.starts_with("msg-000-"));

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn latest_page_single_pass_tail_window_matches_multi_page_and_codex_dedup() {
        let root = std::env::temp_dir().join(format!(
            "krill-latest-single-pass-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("large-claude.jsonl");
        let mut raw = String::new();
        // Exceed MAX_POLL_BYTES (512 KiB) so latest_page operates on a mid-file tail window.
        for i in 0..700usize {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            let pad = "x".repeat(900);
            let line = serde_json::json!({
                "type": role,
                "message": { "role": role, "content": format!("turn-{i:04}-{pad}") }
            })
            .to_string();
            raw.push_str(&line);
            raw.push('\n');
        }
        assert!((raw.len() as u64) > MAX_POLL_BYTES);
        fs::write(&path, &raw).unwrap();

        let snap = ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "large-sess".into(),
            transcript_path: path.to_string_lossy().into_owned(),
            next_offset: 0,
            reset: false,
            bound: true,
            items: Vec::new(),
            context_usage: None,
        };
        let (tail, start) = latest_page(snap, None).unwrap();
        assert_eq!(tail.next_offset, raw.len() as u64);
        assert_eq!(tail.items.len(), MAX_CHAT_ITEMS);
        assert!(tail.items.last().unwrap().text.starts_with("turn-0699-"));
        assert!(tail.items.first().unwrap().text.starts_with("turn-0572-"));
        assert!(start > 0);
        // Re-reading from `start` via forward poll reproduces the exact same tail items.
        let forward = poll_transcript_file_until(
            VaultAgent::Claude,
            "large-sess",
            &path,
            start,
            Some(tail.next_offset),
        );
        assert_eq!(forward.items.len(), tail.items.len());
        assert_eq!(
            forward.items.first().unwrap().text,
            tail.items.first().unwrap().text
        );
        assert_eq!(
            forward.items.last().unwrap().text,
            tail.items.last().unwrap().text
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn agy_41932_like_transcript_paginates_within_frame_budget_and_falls_back_to_media_dir() {
        let root = std::env::temp_dir().join(format!(
            "krill-agy-41932-fixture-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let logs_dir = root.join("brain/conv-41932-synth/.system_generated/logs");
        let media_dir = logs_dir.join("media");
        fs::create_dir_all(&media_dir).unwrap();
        let media_jpg = media_dir.join("step_2_media_0.jpg");
        fs::write(&media_jpg, b"\xff\xd8\xff\xe0synthetic-jpeg").unwrap();
        let existing_paste = root.join("existing-paste.png");
        fs::write(&existing_paste, b"\x89PNG\r\n\x1a\nsynthetic-png").unwrap();

        let missing_paste = root.join("missing-krill-paste/clipboard-gone.png");
        let transcript = logs_dir.join("transcript_full.jsonl");
        let mut raw = String::new();

        // Turn 1: user message whose temp krill-paste path was purged, followed by Antigravity's
        // GENERIC media record capturing step_2_media_0.jpg so media fallback must resolve it.
        let user1 = serde_json::json!({
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-11-26T04:00:00Z",
            "content": format!("{} pi does not respond", missing_paste.display())
        });
        raw.push_str(&user1.to_string());
        raw.push('\n');
        let media_rec = serde_json::json!({
            "source": "TOOL",
            "type": "GENERIC",
            "created_at": "2026-11-26T04:00:01Z",
            "tool_call_id": "call-img",
            "output": "read image",
            "media": [
                { "uri": format!("file://{}", media_jpg.display()), "mimeType": "image/jpeg" }
            ]
        });
        raw.push_str(&media_rec.to_string());
        raw.push('\n');

        // Turn 2: user message whose pasted image still exists on disk (must stay untouched).
        let user2 = serde_json::json!({
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-11-26T04:00:05Z",
            "content": format!("{} second image still present", existing_paste.display())
        });
        raw.push_str(&user2.to_string());
        raw.push('\n');

        // Many tool call/result records with heavy JSON escaping (quotes + newlines) resembling 41932.
        let escaped_chunk = format!("line \"quoted\" \\\n{}", "x\"\\n".repeat(1_200));
        for idx in 0..160usize {
            let call = serde_json::json!({
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-26T04:01:00Z",
                "tool_calls": [
                    {
                        "id": format!("call-{idx}"),
                        "name": "read_file",
                        "args": { "Path": format!("/repo/src/mod_{idx}.rs") }
                    }
                ]
            });
            let result = serde_json::json!({
                "source": "TOOL",
                "type": "GENERIC",
                "created_at": "2026-11-26T04:01:01Z",
                "tool_call_id": format!("call-{idx}"),
                "output": format!("step-{idx}: {escaped_chunk}")
            });
            raw.push_str(&call.to_string());
            raw.push('\n');
            raw.push_str(&result.to_string());
            raw.push('\n');
        }

        // Final assistant reply.
        let final_reply = serde_json::json!({
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-26T04:10:00Z",
            "content": "clippy and test binary compilation passed."
        });
        raw.push_str(&final_reply.to_string());
        raw.push('\n');
        fs::write(&transcript, &raw).unwrap();

        let seed = ChatPollSnapshot {
            agent: "agy".into(),
            session_id: "conv-41932-synth".into(),
            transcript_path: transcript.to_string_lossy().into_owned(),
            next_offset: 0,
            reset: false,
            bound: true,
            items: Vec::new(),
            context_usage: None,
        };

        // Walk backwards with latest_page from EOF down to 0, verifying every page fits MAX_FRAME
        // in both postcard and workflow JSON envelopes.
        let mut end = None;
        let mut pages = Vec::new();
        loop {
            let (page, start) = latest_page(seed.clone(), end).unwrap();
            let postcard_bytes = postcard::to_allocvec(&krill_proto::control::Reply::AgentHistory(
                krill_proto::agent_history::Response::ChatPolled(page.clone()),
            ))
            .unwrap();
            assert!(
                postcard_bytes.len() <= krill_proto::ipc::MAX_FRAME,
                "postcard page exceeded MAX_FRAME: {}",
                postcard_bytes.len()
            );
            let json_bytes = serde_json::to_vec(&serde_json::json!({
                "ok": true,
                "data": {
                    "agent": page.agent,
                    "session_id": page.session_id,
                    "transcript_path": page.transcript_path,
                    "next_offset": page.next_offset,
                    "page_start": start,
                    "has_earlier": start > 0,
                    "reset": page.reset,
                    "bound": page.bound,
                    "items": page.items,
                }
            }))
            .unwrap();
            assert!(
                json_bytes.len() <= krill_proto::ipc::MAX_FRAME,
                "workflow JSON page exceeded MAX_FRAME: {}",
                json_bytes.len()
            );
            pages.push((start, page));
            if start == 0 {
                break;
            }
            end = Some(start);
        }

        assert!(
            pages.len() >= 2,
            "large 41932-like fixture should span multiple pages"
        );
        // Latest page reaches EOF and contains the final assistant reply.
        assert_eq!(pages[0].1.next_offset, raw.len() as u64);
        assert_eq!(
            pages[0].1.items.last().unwrap().text,
            "clippy and test binary compilation passed."
        );
        // Earliest page contains both user prompts with proper image paths.
        let earliest_items = &pages.last().unwrap().1.items;
        let u1 = earliest_items
            .iter()
            .find(|i| i.kind == ChatItemKind::User && i.text.contains("pi does not respond"))
            .expect("first user message present");
        assert_eq!(
            u1.file_path,
            media_jpg.to_string_lossy(),
            "missing temp krill-paste image must fall back to .system_generated/logs/media/"
        );
        let u2 = earliest_items
            .iter()
            .find(|i| i.kind == ChatItemKind::User && i.text.contains("second image still present"))
            .expect("second user message present");
        assert_eq!(
            u2.file_path,
            existing_paste.to_string_lossy(),
            "existing pasted image path must be preserved untouched"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn pi_chat_poll_resolves_by_id_and_cwd_and_normalizes_all_message_types() {
        let dir = std::env::temp_dir().join(format!("krill-chat-pi-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let cwd = "/tmp/Application Support/dev.krill.app/bots/bot-8";
        let encoded_dir = dir
            .join("sessions")
            .join("--tmp-Application Support-dev.krill.app-bots-bot-8--");
        fs::create_dir_all(&encoded_dir).unwrap();
        let sid = "01a2128b-fe27-74a3-a39e-05d7f6d9ffb7";
        let transcript = encoded_dir.join(format!("2026-11-25T11-51-34-183Z_{sid}.jsonl"));

        let initial_lines = [
            serde_json::json!({
                "type": "session",
                "version": 3,
                "id": sid,
                "timestamp": "2026-11-25T11:51:34.183Z",
                "cwd": cwd
            }),
            serde_json::json!({
                "type": "model_change",
                "id": "m1",
                "parentId": null,
                "timestamp": "2026-11-25T11:51:34.276Z",
                "provider": "opengateway",
                "modelId": "deepseek/deepseek-v4.1-flash-ultrafast"
            }),
            serde_json::json!({
                "type": "thinking_level_change",
                "id": "t1",
                "parentId": "m1",
                "timestamp": "2026-11-25T11:51:34.276Z",
                "thinkingLevel": "medium"
            }),
            serde_json::json!({
                "type": "message",
                "id": "sys1",
                "parentId": "t1",
                "timestamp": "2026-11-25T11:51:38.000Z",
                "message": { "role": "system", "content": "hidden system prompt" }
            }),
            serde_json::json!({
                "type": "message",
                "id": "u1",
                "parentId": "sys1",
                "timestamp": "2026-11-25T11:51:38.500Z",
                "message": {
                    "role": "user",
                    "content": [{ "type": "text", "text": "ㅎㅇ" }]
                }
            }),
            serde_json::json!({
                "type": "message",
                "id": "a1",
                "parentId": "u1",
                "timestamp": "2026-11-25T11:51:39.000Z",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "thinking", "thinking": "", "redacted": true },
                        { "type": "thinking", "thinking": "Greeting the owner." },
                        { "type": "text", "text": "안녕하세요, 스피드웨건이에요." },
                        {
                            "type": "toolCall",
                            "id": "call_edit_1",
                            "name": "edit",
                            "arguments": {
                                "path": "src/main.rs",
                                "edits": [{ "oldText": "old_fn()", "newText": "new_fn()" }]
                            }
                        }
                    ]
                }
            }),
            serde_json::json!({
                "type": "message",
                "id": "tr1",
                "parentId": "a1",
                "timestamp": "2026-11-25T11:51:39.500Z",
                "message": {
                    "role": "toolResult",
                    "toolCallId": "call_edit_1",
                    "toolName": "edit",
                    "content": [
                        { "type": "text", "text": "Applied edit" },
                        { "type": "image", "data": "AAAA_RAW_BASE64_SHOULD_NOT_LEAK", "mimeType": "image/png" }
                    ],
                    "isError": false
                }
            }),
            serde_json::json!({
                "type": "message",
                "id": "tr2",
                "parentId": "tr1",
                "timestamp": "2026-11-25T11:51:39.600Z",
                "message": {
                    "role": "toolResult",
                    "toolCallId": "call_img_1",
                    "toolName": "read",
                    "content": [
                        { "type": "image", "data": "BBBB_RAW_BASE64_SHOULD_NOT_LEAK", "mimeType": "image/png" }
                    ],
                    "isError": false
                }
            }),
            serde_json::json!({
                "type": "message",
                "id": "b1",
                "parentId": "tr2",
                "timestamp": "2026-11-25T11:51:40.000Z",
                "message": {
                    "role": "bashExecution",
                    "command": "echo ok",
                    "output": "ok",
                    "exitCode": 0,
                    "cancelled": false
                }
            }),
            serde_json::json!({
                "type": "message",
                "id": "err1",
                "parentId": "b1",
                "timestamp": "2026-11-25T11:51:41.000Z",
                "message": {
                    "role": "assistant",
                    "content": [],
                    "stopReason": "error",
                    "errorMessage": "provider rate limit"
                }
            }),
        ];
        let mut raw = String::new();
        for line in &initial_lines {
            raw.push_str(&line.to_string());
            raw.push('\n');
        }
        fs::write(&transcript, &raw).unwrap();

        let roots = VaultRoots {
            pi: vec![dir.clone()],
            ..VaultRoots::default()
        };
        let stored_by_id = StoredLaunch {
            profile: "pi".to_owned(),
            permission: krill_proto::agent::Permission::Yolo,
            session_id: Some(sid.to_owned()),
            transcript_path: None,
            cwd: cwd.as_bytes().to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let snap = poll_session_in(&roots, Some(&stored_by_id), b"", 0);
        assert!(snap.bound);
        assert_eq!(snap.agent, "pi");
        assert_eq!(snap.session_id, sid);
        assert_eq!(snap.transcript_path, transcript.to_string_lossy());
        assert_eq!(snap.items.len(), 9);
        assert_eq!(snap.items[0].kind, ChatItemKind::User);
        assert_eq!(snap.items[0].text, "ㅎㅇ");
        assert_eq!(snap.items[0].at, "2026-11-25T11:51:38.500Z");
        assert_eq!(snap.items[1].kind, ChatItemKind::Reasoning);
        assert_eq!(snap.items[1].text, "Greeting the owner.");
        assert_eq!(snap.items[2].kind, ChatItemKind::Assistant);
        assert_eq!(snap.items[2].text, "안녕하세요, 스피드웨건이에요.");
        assert_eq!(snap.items[3].kind, ChatItemKind::ToolCall);
        assert_eq!(snap.items[3].tool_name, "edit");
        assert_eq!(snap.items[3].file_path, "src/main.rs");
        assert!(snap.items[3].text.contains("-old_fn()"));
        assert!(snap.items[3].text.contains("+new_fn()"));
        assert_eq!(snap.items[4].kind, ChatItemKind::ToolResult);
        assert_eq!(snap.items[4].tool_name, "edit");
        assert_eq!(snap.items[4].tool_id, "call_edit_1");
        assert_eq!(snap.items[4].text, "Applied edit");
        assert!(!snap.items[4].text.contains("BASE64"));
        assert_eq!(snap.items[5].kind, ChatItemKind::ToolResult);
        assert_eq!(snap.items[5].text, "[image]");
        assert_eq!(snap.items[6].kind, ChatItemKind::ToolCall);
        assert_eq!(snap.items[6].tool_name, "bash");
        assert_eq!(snap.items[6].text, "echo ok");
        assert_eq!(snap.items[7].kind, ChatItemKind::ToolResult);
        assert_eq!(snap.items[7].text, "ok");
        assert!(!snap.items[7].is_error);
        assert_eq!(snap.items[8].kind, ChatItemKind::Assistant);
        assert_eq!(snap.items[8].text, "provider rate limit");
        assert!(snap.items[8].is_error);

        // Incremental poll after appending a second turn must return only the new items.
        let follow_up = format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "message",
                "id": "u2",
                "parentId": "err1",
                "timestamp": "2026-11-25T11:52:00.000Z",
                "message": { "role": "user", "content": "다음 질문" }
            }),
            serde_json::json!({
                "type": "message",
                "id": "a2",
                "parentId": "u2",
                "timestamp": "2026-11-25T11:52:01.000Z",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "바로 답해드릴게요." }]
                }
            })
        );
        raw.push_str(&follow_up);
        fs::write(&transcript, &raw).unwrap();
        let delta = poll_session_in(&roots, Some(&stored_by_id), b"", snap.next_offset);
        assert!(delta.bound && !delta.reset);
        assert_eq!(delta.items.len(), 2);
        assert_eq!(delta.items[0].kind, ChatItemKind::User);
        assert_eq!(delta.items[0].text, "다음 질문");
        assert_eq!(delta.items[1].kind, ChatItemKind::Assistant);
        assert_eq!(delta.items[1].text, "바로 답해드릴게요.");

        // Direct transcript_path binding without session_id strips timestamp prefix cleanly.
        let stored_by_path = StoredLaunch {
            session_id: None,
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            ..stored_by_id.clone()
        };
        let by_path = poll_session_in(&roots, Some(&stored_by_path), b"", 0);
        assert!(by_path.bound);
        assert_eq!(by_path.session_id, sid);
        assert_eq!(by_path.items.len(), 11);

        // Fallback resolution by cwd without session_id or transcript_path.
        let stored_by_cwd = StoredLaunch {
            session_id: None,
            ..stored_by_id
        };
        let by_cwd = poll_session_in(&roots, Some(&stored_by_cwd), b"", 0);
        assert!(by_cwd.bound);
        assert_eq!(by_cwd.session_id, sid);
        assert_eq!(by_cwd.items.len(), 11);

        // Mobile history paging works on Pi JSONL transcripts too.
        let (latest, start) = latest_page(by_cwd.clone(), None).unwrap();
        assert_eq!(start, 0);
        assert_eq!(latest.items.len(), 11);
        let replayed = replay_page(by_cwd, 0, latest.next_offset).unwrap();
        assert_eq!(replayed.items.len(), 11);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon14_codex_dedup_survives_zero_item_records_and_latest_page_boundary_partners() {
        let dir =
            std::env::temp_dir().join(format!("daemon14-codex-claude-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        // 1. Intervening zero-item records (turn_context, token_count, task_started) must not break Codex dedup.
        let codex_path = dir.join("codex-intervening.jsonl");
        let mut codex_lines = vec![
            // Prefix turns before the boundary pair so the boundary pair sits right at MAX_CHAT_ITEMS.
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"older turn"}]}}"#
                .to_owned(),
            // Boundary pair: response_item + zero-item records + event_msg.
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<image name=[Image #1] path=\"/tmp/boundary.png\">"},{"type":"input_text","text":"</image>"},{"type":"input_text","text":"boundary prompt"}]}}"#
                .to_owned(),
            r#"{"type":"turn_context","payload":{"cwd":"/repo"}}"#.to_owned(),
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total":10}}}"#
                .to_owned(),
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#.to_owned(),
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"boundary prompt"}}"#
                .to_owned(),
        ];
        // Add MAX_CHAT_ITEMS - 1 distinct tail turns so `event_msg` lands right on the reverse-scan cap!
        for i in 0..(MAX_CHAT_ITEMS - 1) {
            codex_lines.push(format!(
                r#"{{"type":"event_msg","payload":{{"type":"agent_message","message":"tail-{i:03}"}}}}"#
            ));
        }
        fs::write(&codex_path, format!("{}\n", codex_lines.join("\n"))).unwrap();

        // Forward poll deduplicates the pair despite intervening zero-item records.
        let mut all_forward = Vec::new();
        let mut offset = 0;
        loop {
            let snap = poll_transcript_file(VaultAgent::Codex, "codex-d14", &codex_path, offset);
            if snap.items.is_empty() {
                break;
            }
            all_forward.extend(snap.items);
            offset = snap.next_offset;
        }
        assert_eq!(
            all_forward
                .iter()
                .filter(|i| i.text == "boundary prompt")
                .count(),
            1,
            "intervening zero-item records must not cause duplicate Codex message"
        );
        let boundary_item = all_forward
            .iter()
            .find(|i| i.text == "boundary prompt")
            .unwrap();
        assert_eq!(boundary_item.file_path, "/tmp/boundary.png");

        // Reverse scan `latest_page` must pull in the preceding `response_item` + intervening zero-item
        // records so `boundary prompt` is deduplicated and keeps its image path without duplicating across pages.
        let seed = ChatPollSnapshot {
            agent: "codex".into(),
            session_id: "codex-d14".into(),
            transcript_path: codex_path.to_string_lossy().into_owned(),
            bound: true,
            ..ChatPollSnapshot::default()
        };
        let (tail, start) = latest_page(seed.clone(), None).unwrap();
        assert_eq!(tail.items.len(), MAX_CHAT_ITEMS);
        assert_eq!(tail.items.first().unwrap().text, "boundary prompt");
        assert_eq!(tail.items.first().unwrap().file_path, "/tmp/boundary.png");
        assert_eq!(
            tail.items.last().unwrap().text,
            format!("tail-{:03}", MAX_CHAT_ITEMS - 2)
        );
        let (earlier, earlier_start) = latest_page(seed, Some(start)).unwrap();
        assert_eq!(earlier_start, 0);
        assert_eq!(earlier.items.len(), 1);
        assert_eq!(earlier.items[0].text, "older turn");

        // 2. Claude empty-text User image meta record right at MAX_CHAT_ITEMS pulls in its preceding User prompt.
        let claude_path = dir.join("claude-boundary.jsonl");
        let mut claude_lines = Vec::new();
        claude_lines.push(
            r#"{"type":"assistant","message":{"role":"assistant","content":"before-image-turn"}}"#
                .to_owned(),
        );
        claude_lines.push(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"look at screenshot"}]}}"#
                .to_owned(),
        );
        claude_lines.push(
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"[Image: source: /tmp/claude-shot.png]"}]}}"#
                .to_owned(),
        );
        for i in 0..(MAX_CHAT_ITEMS - 1) {
            claude_lines.push(format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"reply-{i:03}"}}]}}}}"#
            ));
        }
        fs::write(&claude_path, format!("{}\n", claude_lines.join("\n"))).unwrap();

        let claude_seed = ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "claude-d14".into(),
            transcript_path: claude_path.to_string_lossy().into_owned(),
            bound: true,
            ..ChatPollSnapshot::default()
        };
        let (claude_tail, claude_start) = latest_page(claude_seed.clone(), None).unwrap();
        assert_eq!(claude_tail.items.len(), MAX_CHAT_ITEMS);
        assert_eq!(claude_tail.items[0].kind, ChatItemKind::User);
        assert_eq!(claude_tail.items[0].text, "look at screenshot");
        assert_eq!(claude_tail.items[0].file_path, "/tmp/claude-shot.png");
        let (claude_prev, prev_start) = latest_page(claude_seed, Some(claude_start)).unwrap();
        assert_eq!(prev_start, 0);
        assert_eq!(claude_prev.items.len(), 1);
        assert_eq!(claude_prev.items[0].text, "before-image-turn");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon15_resolve_transcript_infers_agy_conv_id_and_falls_through_opencode_db() {
        let dir = std::env::temp_dir().join(format!("daemon15-resolve-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();

        // 1. Agy transcript_full.jsonl without stored session_id must resolve conversation UUID, not "transcript_full".
        let agy_root = dir.join("agy");
        let agy_conv = "conv-uuid-1501";
        let agy_logs = agy_root
            .join("brain")
            .join(agy_conv)
            .join(".system_generated/logs");
        fs::create_dir_all(&agy_logs).unwrap();
        let agy_full = agy_logs.join("transcript_full.jsonl");
        fs::write(
            &agy_full,
            r#"{"source":"USER_EXPLICIT","type":"USER_INPUT","content":"hello agy"}"#,
        )
        .unwrap();

        let stored_agy = StoredLaunch {
            profile: "agy".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: Some(agy_full.to_string_lossy().into_owned()),
            cwd: b"/ws/agy".to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let roots = VaultRoots {
            agy: vec![agy_root],
            ..VaultRoots::default()
        };
        let agy_snap = poll_session_in(&roots, Some(&stored_agy), b"", 0);
        assert!(agy_snap.bound);
        assert_eq!(agy_snap.session_id, agy_conv);

        // 2. OpenCode opencode.db with empty session_id must NOT infer "opencode"; falls through to CWD lookup.
        let oc_root = dir.join("opencode");
        fs::create_dir_all(&oc_root).unwrap();
        let oc_db = oc_root.join("opencode.db");
        let oc_cwd = dir.join("ws-opencode").to_string_lossy().into_owned();
        let db = rusqlite::Connection::open(&oc_db).unwrap();
        db.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY,directory TEXT,title TEXT,time_created INTEGER,time_updated INTEGER);
             CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,data TEXT,time_created INTEGER);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO session VALUES('ses_real_oc_15',?1,'Real OC',1000,2000)",
            [&oc_cwd],
        )
        .unwrap();
        db.execute(
            "INSERT INTO message VALUES('m1','ses_real_oc_15','{\"role\":\"user\",\"content\":\"hi oc\"}',1500)",
            [],
        )
        .unwrap();
        drop(db);

        let stored_oc = StoredLaunch {
            profile: "opencode".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: None,
            transcript_path: Some(oc_db.to_string_lossy().into_owned()),
            cwd: oc_cwd.as_bytes().to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let oc_snap = poll_session_in(&VaultRoots::default(), Some(&stored_oc), b"", 0);
        assert!(oc_snap.bound);
        assert_eq!(oc_snap.session_id, "ses_real_oc_15");
        assert_eq!(oc_snap.items.len(), 1);
        assert_eq!(oc_snap.items[0].text, "hi oc");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon16_strip_leading_image_paths_supports_quotes_escapes_and_at_prefix() {
        // Double-quoted with \" and \\ unescaping
        let (paths, rest) = strip_leading_image_paths(r#""/tmp/My \"Shot\"\\1.png" explain this"#);
        assert_eq!(paths, vec![r#"/tmp/My "Shot"\1.png"#]);
        assert_eq!(rest, "explain this");

        // Single-quoted with POSIX '\'' unescaping
        let (paths, rest) =
            strip_leading_image_paths(r"'/Users/me/O'\''Brien Shot.JPG' check the header");
        assert_eq!(paths, vec!["/Users/me/O'Brien Shot.JPG"]);
        assert_eq!(rest, "check the header");

        // Optional leading @ with unquoted, single-quoted, and double-quoted paths
        let (paths, rest) = strip_leading_image_paths(
            r#"@/path/IMG.PNG @'/path/My Shot.png' @"/path/Other Shot.webp" compare these"#,
        );
        assert_eq!(
            paths,
            vec![
                "/path/IMG.PNG",
                "/path/My Shot.png",
                "/path/Other Shot.webp"
            ]
        );
        assert_eq!(rest, "compare these");

        // Non-image @ mention stays untouched
        let (paths, rest) = strip_leading_image_paths("@alice please review");
        assert!(paths.is_empty());
        assert_eq!(rest, "@alice please review");

        // Image-only text leaves empty remaining string
        let (paths, rest) = strip_leading_image_paths("@/Users/macmini/Downloads/IMG_6269.PNG");
        assert_eq!(paths, vec!["/Users/macmini/Downloads/IMG_6269.PNG"]);
        assert!(rest.is_empty());

        // take_leading_image_paths updates ChatItem cleanly
        let mut item = ChatItem {
            kind: ChatItemKind::User,
            text: r#"@"/tmp/shot 1.heic" what is wrong?"#.into(),
            ..ChatItem::default()
        };
        take_leading_image_paths(&mut item);
        assert_eq!(item.text, "what is wrong?");
        assert_eq!(item.file_path, "/tmp/shot 1.heic");
    }

    #[test]
    fn daemon18_and_daemon23_opencode_json_timestamps_images_and_stale_replay_rejection() {
        let dir = std::env::temp_dir().join(format!("daemon18-23-oc-json-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let storage = dir.join("storage");
        let sess_dir = storage.join("session/proj");
        let msg_dir = storage.join("message/ses-json-18");
        fs::create_dir_all(&sess_dir).unwrap();
        fs::create_dir_all(&msg_dir).unwrap();

        let sess_path = sess_dir.join("ses-json-18.json");
        fs::write(
            &sess_path,
            serde_json::json!({
                "id": "ses-json-18",
                "directory": "/ws/oc"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            msg_dir.join("001.json"),
            serde_json::json!({
                "id": "m1",
                "role": "user",
                "time": { "created": 1_700_000_100_000_u64 },
                "content": "@/tmp/chart.png summarize this"
            })
            .to_string(),
        )
        .unwrap();

        let snap1 = poll_transcript_file(VaultAgent::OpenCode, "ses-json-18", &sess_path, 0);
        assert!(snap1.bound && !snap1.reset);
        assert_eq!(snap1.items.len(), 1);
        assert_eq!(snap1.items[0].at, "1700000100000");
        assert_eq!(snap1.items[0].text, "summarize this");
        assert_eq!(snap1.items[0].file_path, "/tmp/chart.png");
        assert!(snap1.next_offset >= OPENCODE_END);

        // Append a second message so the session's end_cursor hash changes.
        fs::write(
            msg_dir.join("002.json"),
            serde_json::json!({
                "id": "m2",
                "role": "assistant",
                "time": { "created": 1_700_000_200_000_u64 },
                "content": "newly appended reply"
            })
            .to_string(),
        )
        .unwrap();

        // Replaying with the stale OPENCODE_END token must return reset = true instead of leaking m2.
        let stale_replay = replay_page(snap1.clone(), 0, snap1.next_offset).unwrap();
        assert!(stale_replay.reset);
        assert!(!stale_replay.bound);
        assert!(stale_replay.items.is_empty());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn daemon22_agy_media_error_codex_multimodal_value_summary_filter_and_peek_id() {
        let dir = std::env::temp_dir().join(format!("daemon22-parsers-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let media_dir = dir.join("My Media");
        fs::create_dir_all(&media_dir).unwrap();
        let korean_img = media_dir.join("스크린샷 1.png");
        fs::write(&korean_img, b"\x89PNG\r\n\x1a\n").unwrap();

        // 1. agy_media_image_paths decodes %20 and UTF-8 Korean percent-encoding, and
        //    apply_agy_media_fallback applies even when `media` is on the same USER_INPUT record.
        let encoded_uri = format!(
            "file://{}/My%20Media/%EC%8A%A4%ED%81%AC%EB%A6%B0%EC%83%B7%201.png",
            dir.to_string_lossy()
        );
        let agy_same_record = dir.join("agy-same-record.jsonl");
        let rec = serde_json::json!({
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "/nonexistent/krill-paste/gone.png check this",
            "media": [{ "uri": encoded_uri }]
        });
        fs::write(&agy_same_record, format!("{rec}\n")).unwrap();
        let polled = poll_transcript_file(VaultAgent::Agy, "agy-d22", &agy_same_record, 0);
        assert_eq!(polled.items.len(), 1);
        assert_eq!(polled.items[0].file_path, korean_img.to_string_lossy());
        let (latest, _) = latest_page(polled, None).unwrap();
        assert_eq!(latest.items[0].file_path, korean_img.to_string_lossy());

        // 2. parse_agy_line does not treat "error": null / "" / false as is_error: true.
        for non_err in [
            serde_json::json!({"type":"TOOL_RESULT","output":"ok","error":null}),
            serde_json::json!({"type":"TOOL_RESULT","output":"ok","error":""}),
            serde_json::json!({"type":"TOOL_RESULT","output":"ok","error":false}),
        ] {
            let mut out = Vec::new();
            parse_agy_line(&non_err, &mut out);
            assert_eq!(out.len(), 1);
            assert!(!out[0].is_error, "unexpected error flag for {non_err}");
        }
        let mut err_out = Vec::new();
        parse_agy_line(
            &serde_json::json!({"type":"TOOL_RESULT","error":"boom"}),
            &mut err_out,
        );
        assert_eq!(err_out.len(), 1);
        assert!(err_out[0].is_error);

        // 3. parse_codex_line uses value_summary for multimodal non-string output, and
        //    value_summary returns "[image]" for image-only arrays without dumping base64.
        let mut codex_out = Vec::new();
        parse_codex_line(
            &serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": [
                        {"type": "input_image", "image_url": "data:image/png;base64,SECRET_BASE64"}
                    ]
                }
            }),
            &mut codex_out,
        );
        assert_eq!(codex_out.len(), 1);
        assert_eq!(codex_out[0].text, "[image]");
        assert!(!codex_out[0].text.contains("SECRET_BASE64"));

        let claude_img_only = serde_json::json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "RAW_B64"}}
        ]);
        assert_eq!(value_summary(&claude_img_only), "[image]");

        // 4. InlineImageFilter strips values when optional ASCII whitespace surrounds `:`.
        let mut filter = InlineImageFilter::default();
        let mut reduced = Vec::new();
        let big = "A".repeat(4096);
        let spaced = format!(r#"{{"data" : "{big}", "image_url": "{big}", "text": "keep"}}"#);
        filter.feed(spaced.as_bytes(), &mut reduced, 512);
        assert!(!filter.overflow);
        let parsed: Value = serde_json::from_slice(&reduced).unwrap();
        assert_eq!(parsed.get("data").and_then(Value::as_str), Some(""));
        assert_eq!(parsed.get("image_url").and_then(Value::as_str), Some(""));
        assert_eq!(parsed.get("text").and_then(Value::as_str), Some("keep"));

        // 5. peek_jsonl_id_and_cwd ignores generic "id" on non-header lines while honoring session headers.
        let jsonl = dir.join("real-session-stem.jsonl");
        let lines = format!(
            "{}\n{}\n",
            serde_json::json!({"type": "message", "id": "msg-1", "cwd": "/ws/repo"}),
            serde_json::json!({"type": "message", "id": "msg-2"})
        );
        fs::write(&jsonl, lines).unwrap();
        assert_eq!(
            peek_jsonl_id_and_cwd(&jsonl),
            Some(("real-session-stem".to_owned(), "/ws/repo".to_owned()))
        );

        let header_jsonl = dir.join("2026-12-03_raw.jsonl");
        let header_lines = format!(
            "{}\n{}\n",
            serde_json::json!({"type": "session_meta", "payload": {"id": "codex-real-id"}}),
            serde_json::json!({"type": "response_item", "payload": {"id": "rs-999", "cwd": "/ws/codex"}})
        );
        fs::write(&header_jsonl, header_lines).unwrap();
        assert_eq!(
            peek_jsonl_id_and_cwd(&header_jsonl),
            Some(("codex-real-id".to_owned(), "/ws/codex".to_owned()))
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn context_usage_extracted_from_claude_and_codex_transcripts() {
        let dir = std::env::temp_dir().join(format!(
            "krill-ctx-usage-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        // 1. Claude JSONL with cache_creation + cache_read + 200k vs 1M model lookup.
        let claude_path = dir.join("claude-usage.jsonl");
        let claude_lines = [
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-12-03T07:00:00Z",
                "message": {"role": "user", "content": "Analyze context"}
            }),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-12-03T07:00:05Z",
                "message": {
                    "model": "claude-sonnet-4-5-20250929",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Done"}],
                    "usage": {
                        "input_tokens": 1_200,
                        "cache_creation_input_tokens": 4_800,
                        "cache_read_input_tokens": 78_000,
                        "output_tokens": 450
                    }
                }
            }),
        ];
        fs::write(
            &claude_path,
            claude_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let snap = poll_transcript_file(VaultAgent::Claude, "claude-usage", &claude_path, 0);
        let usage = snap.context_usage.as_ref().expect("claude context_usage");
        assert_eq!(usage.used_tokens(), 84_000);
        assert_eq!(usage.output_tokens, 450);
        assert_eq!(usage.context_window_tokens, 200_000);
        assert_eq!(usage.percent(), Some(42));
        assert_eq!(usage.model, "claude-sonnet-4-5-20250929");
        assert!(usage.captured_at_ms > 0);
        // 1M model lookup (explicit `[1m]` and Opus 4.7 / Opus 5.x defaults).
        assert_eq!(
            model_context_window_tokens("claude-opus-4-6[1m]"),
            1_000_000
        );
        assert_eq!(model_context_window_tokens("claude-opus-5-5"), 1_000_000);
        assert_eq!(model_context_window_tokens("claude-opus-5-6"), 1_000_000);
        assert_eq!(model_context_window_tokens("claude-sonnet-5-6"), 1_000_000);
        assert_eq!(model_context_window_tokens("claude-fable-5-2"), 1_000_000);
        assert_eq!(model_context_window_tokens("claude-haiku-5-5"), 1_000_000);
        assert_eq!(model_context_window_tokens("Sonnet 5.6"), 1_000_000);
        assert_eq!(model_context_window_tokens("claude-opus-4-7"), 1_000_000);
        assert_eq!(model_context_window_tokens("opus-5"), 1_000_000);
        assert_eq!(model_context_window_tokens("Opus 5"), 1_000_000);
        assert_eq!(model_context_window_tokens("claude-opus-4-5"), 200_000);
        assert_eq!(model_context_window_tokens("claude-sonnet-4-5"), 200_000);
        assert_eq!(model_context_window_tokens("claude-haiku-4-5"), 200_000);
        // Opus 5.5 below 200k usage reports a 1M context window immediately (e.g. 52k/1M = 5%).
        let opus55 = extract_context_usage_from_record(
            VaultAgent::Claude,
            &serde_json::json!({"message": {"model": "claude-opus-5-5", "usage": {
                "input_tokens": 2_000, "cache_creation_input_tokens": 10_000,
                "cache_read_input_tokens": 40_000, "output_tokens": 100}}}),
        )
        .expect("opus 5.5 usage");
        assert_eq!(opus55.context_window_tokens, 1_000_000);
        assert_eq!(opus55.percent(), Some(5));
        // A bare 200k-default Claude model name past 200k is running on a 1M window (224k/200k regression).
        let overflow = extract_context_usage_from_record(
            VaultAgent::Claude,
            &serde_json::json!({"message": {"model": "claude-sonnet-4-5", "usage": {
                "input_tokens": 2, "cache_creation_input_tokens": 4_000,
                "cache_read_input_tokens": 220_000, "output_tokens": 10}}}),
        )
        .expect("overflow usage");
        assert_eq!(overflow.context_window_tokens, 1_000_000);
        assert_eq!(overflow.percent(), Some(22));

        // `latest_page` also populates context_usage.
        let (tail, _) = latest_page(snap, None).unwrap();
        assert_eq!(
            tail.context_usage
                .as_ref()
                .and_then(ContextUsageSnapshot::percent),
            Some(42)
        );

        // 2. Codex JSONL with token_count + last_token_usage + model_context_window.
        let codex_path = dir.join("rollout-codex.jsonl");
        let codex_lines = [
            serde_json::json!({
                "type": "turn_context",
                "payload": {"model": "gpt-5-codex"}
            }),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-12-03T07:01:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "model_context_window": 272_000,
                        "last_token_usage": {
                            "input_tokens": 136_000,
                            "cached_input_tokens": 100_000,
                            "output_tokens": 900
                        }
                    }
                }
            }),
        ];
        fs::write(
            &codex_path,
            codex_lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let codex_snap = poll_transcript_file(VaultAgent::Codex, "codex-1", &codex_path, 0);
        let codex_usage = codex_snap.context_usage.expect("codex context_usage");
        // No double counting of cached_input_tokens.
        assert_eq!(codex_usage.input_tokens, 36_000);
        assert_eq!(codex_usage.cache_read_input_tokens, 100_000);
        assert_eq!(codex_usage.used_tokens(), 136_000);
        assert_eq!(codex_usage.context_window_tokens, 272_000);
        assert_eq!(codex_usage.percent(), Some(50));
        assert_eq!(codex_usage.model, "gpt-5-codex");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn context_window_estimation_preserves_widened_1m_and_respects_explicit_windows_and_synthetic_records()
     {
        let dir = std::env::temp_dir().join(format!(
            "krill-ctx-364-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        // (a) Codex `total_token_usage` without `last_token_usage` must NOT inflate active context.
        assert!(
            extract_context_usage_from_record(
                VaultAgent::Codex,
                &serde_json::json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "model_context_window": 272_000,
                            "total_token_usage": {
                                "input_tokens": 950_000,
                                "cached_input_tokens": 800_000,
                                "output_tokens": 20_000
                            }
                        }
                    }
                }),
            )
            .is_none(),
            "total_token_usage alone must never be used as active turn context usage"
        );

        // (b) Explicit `context_window` / `model_context_window` must NOT be widened to 1M.
        let explicit_codex = extract_context_usage_from_record(
            VaultAgent::Codex,
            &serde_json::json!({
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "model_context_window": 272_000,
                        "last_token_usage": {
                            "input_tokens": 280_000,
                            "cached_input_tokens": 200_000,
                            "output_tokens": 500
                        }
                    }
                }
            }),
        )
        .expect("explicit codex window");
        assert_eq!(explicit_codex.context_window_tokens, 272_000);

        let explicit_claude = extract_context_usage_from_record(
            VaultAgent::Claude,
            &serde_json::json!({
                "message": {
                    "model": "claude-opus-5-5",
                    "usage": {
                        "context_window": 200_000,
                        "input_tokens": 210_000,
                        "output_tokens": 100
                    }
                }
            }),
        )
        .expect("explicit claude window");
        assert_eq!(explicit_claude.context_window_tokens, 200_000);

        // (c) `<synthetic>` model markers must be ignored by `extract_record_model`, and
        // (d) a proven 1M window (>200k turn) survives post-compaction (<200k) in both
        //     `poll_transcript_file` and `latest_page`, as well as OpenCode session storage.
        assert_eq!(
            extract_record_model(
                VaultAgent::Claude,
                &serde_json::json!({"message": {"model": "<synthetic>"}}),
            ),
            None
        );

        let claude_compacted = dir.join("claude-compacted.jsonl");
        let lines = [
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "model": "claude-opus-5-5",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Pre-compact"}],
                    "usage": {
                        "input_tokens": 10_000,
                        "cache_read_input_tokens": 240_000,
                        "output_tokens": 500
                    }
                }
            }),
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "model": "<synthetic>",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Compacted"}]
                }
            }),
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Post-compact without model field"}],
                    "usage": {
                        "input_tokens": 5_000,
                        "cache_read_input_tokens": 45_000,
                        "output_tokens": 300
                    }
                }
            }),
        ];
        fs::write(
            &claude_compacted,
            lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();

        let forward = poll_transcript_file(VaultAgent::Claude, "compacted", &claude_compacted, 0);
        let fwd_usage = forward.context_usage.as_ref().expect("forward usage");
        assert_eq!(fwd_usage.model, "claude-opus-5-5");
        assert_eq!(fwd_usage.used_tokens(), 50_000);
        assert_eq!(
            fwd_usage.context_window_tokens, 1_000_000,
            "forward poll must preserve widened 1M window across post-compaction turns"
        );

        let (tail, _) = latest_page(forward, None).unwrap();
        let tail_usage = tail.context_usage.as_ref().expect("latest_page usage");
        assert_eq!(tail_usage.model, "claude-opus-5-5");
        assert_eq!(tail_usage.used_tokens(), 50_000);
        assert_eq!(
            tail_usage.context_window_tokens, 1_000_000,
            "latest_page must preserve widened 1M window across post-compaction turns"
        );

        // OpenCode storage (`load_opencode_session`) also preserves widened 1M window for same model.
        let oc_root = dir.join("opencode-storage");
        let oc_sid = "ses_364_test";
        let oc_sess_dir = oc_root.join("session/global");
        let oc_msg_dir = oc_root.join("message").join(oc_sid);
        fs::create_dir_all(&oc_sess_dir).unwrap();
        fs::create_dir_all(&oc_msg_dir).unwrap();
        let oc_sess_file = oc_sess_dir.join(format!("{oc_sid}.json"));
        fs::write(&oc_sess_file, serde_json::json!({"id": oc_sid}).to_string()).unwrap();
        fs::write(
            oc_msg_dir.join("msg_001.json"),
            serde_json::json!({
                "id": "msg_001",
                "role": "assistant",
                "modelID": "claude-opus-5-5",
                "tokens": { "input": 260_000, "output": 400 }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            oc_msg_dir.join("msg_002.json"),
            serde_json::json!({
                "id": "msg_002",
                "role": "assistant",
                "modelID": "claude-opus-5-5",
                "tokens": { "input": 42_000, "output": 200 }
            })
            .to_string(),
        )
        .unwrap();
        let oc_snap = poll_transcript_file(VaultAgent::OpenCode, oc_sid, &oc_sess_file, 0);
        let oc_usage = oc_snap.context_usage.as_ref().expect("opencode usage");
        assert_eq!(oc_usage.used_tokens(), 42_000);
        assert_eq!(oc_usage.context_window_tokens, 1_000_000);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn claude_pasted_content_interrupted_marker_recent_chats_and_agy_top_level_usage() {
        let dir =
            std::env::temp_dir().join(format!("krill-chat-p01-a05-a11-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let claude_path = dir.join("claude.jsonl");
        let recent_ctx = format!(
            "{} `krill bot chats` lists them.]\n{}\n\n실제 질문입니다.",
            krill_proto::bots::RECENT_CHATS_HEADER_PREFIX,
            krill_proto::bots::fence_quoted_text("chat:2 \"other\" 1m ago")
        );
        let lines = [
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": "\n\n<pasted_content id=\"55aa\">\nㅇㅇ.\n둘째 줄 테스트.\n</pasted_content id=\"55aa\">\n"
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [
                        { "type": "tool_result", "tool_use_id": "t1", "content": "ok" },
                        { "type": "text", "text": "<pasted_content id=\"77bb\">\n배열 내부 유저 메시지\n</pasted_content id=\"77bb\">" }
                    ]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": "[Request interrupted by user for tool use]"
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": "[Request interrupted by user]"
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": format!("<pasted_content id=\"99cc\">\n{recent_ctx}\n</pasted_content id=\"99cc\">")
                }
            })
            .to_string(),
        ];
        fs::write(&claude_path, format!("{}\n", lines.join("\n"))).unwrap();
        let snap = poll_transcript_file(VaultAgent::Claude, "claude-p01", &claude_path, 0);
        let user_texts: Vec<&str> = snap
            .items
            .iter()
            .filter(|i| i.kind == ChatItemKind::User)
            .map(|i| i.text.as_str())
            .collect();
        assert_eq!(
            user_texts,
            vec![
                "ㅇㅇ.\n둘째 줄 테스트.",
                "배열 내부 유저 메시지",
                "실제 질문입니다."
            ]
        );
        assert!(
            snap.items
                .iter()
                .all(|i| !i.text.contains("<pasted_content")
                    && !i.text.contains("Request interrupted by user")),
            "no raw pasted_content or interrupted marker should appear as User bubble: {:?}",
            snap.items
        );

        // A-11: Agy top-level token usage (`input_tokens`, `cache_read_tokens`, `output_tokens`).
        let agy_record = serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-09T09:51:59Z",
            "model": "gemini-4-neon-medium",
            "input_tokens": 18_460,
            "cache_read_tokens": 2_000,
            "output_tokens": 340,
            "content": "ok"
        });
        let agy_usage = extract_context_usage_from_record(VaultAgent::Agy, &agy_record)
            .expect("agy top-level usage must be extracted");
        assert_eq!(agy_usage.model, "gemini-4-neon-medium");
        assert_eq!(agy_usage.input_tokens, 18_460);
        assert_eq!(agy_usage.cache_read_input_tokens, 2_000);
        assert_eq!(agy_usage.output_tokens, 340);
        assert_eq!(agy_usage.used_tokens(), 20_460);
        assert_eq!(agy_usage.context_window_tokens, 1_000_000);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn model_context_window_claude_5_family_is_one_million() {
        for one_million in [
            "claude-opus-5-6",
            "claude-opus-5-5",
            "Opus 5.6",
            "claude-sonnet-5-6",
            "claude-sonnet-5-5",
            "Sonnet 5.6",
            "claude-fable-5-2",
            "Fable 5.2",
            "claude-haiku-5-5",
            "Haiku 5.5",
        ] {
            assert_eq!(
                model_context_window_tokens(one_million),
                1_000_000,
                "{one_million} should report 1M context window"
            );
        }
        for two_hundred_k in [
            "claude-opus-4-5",
            "claude-sonnet-4-5",
            "claude-sonnet-4-5-20250929",
            "claude-haiku-4-5",
        ] {
            assert_eq!(
                model_context_window_tokens(two_hundred_k),
                200_000,
                "{two_hundred_k} should stay at 200k context window"
            );
        }
    }

    #[test]
    fn transient_transcript_miss_preserves_offset_without_reset_while_truncation_resets() {
        let dir = std::env::temp_dir().join(format!(
            "krill-a1-transient-miss-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let proj = dir.join("projects/-tmp-a1");
        fs::create_dir_all(&proj).unwrap();
        let path = proj.join("sid-a1-live.jsonl");
        let line1 = r#"{"type":"user","message":{"role":"user","content":"first turn"}}"#;
        let line2 = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"first reply"}]}}"#;
        fs::write(&path, format!("{line1}\n{line2}\n")).unwrap();

        let snap1 = poll_transcript_file(VaultAgent::Claude, "sid-a1-live", &path, 0);
        assert!(snap1.bound && !snap1.reset);
        assert_eq!(snap1.items.len(), 2);
        let prior_offset = snap1.next_offset;
        assert!(prior_offset > 0);

        // Simulate transient atomic rename / missing file: `File::open` misses MUST NOT reset
        // and MUST preserve the caller's offset.
        let moved = proj.join("sid-a1-live.jsonl.tmp");
        fs::rename(&path, &moved).unwrap();
        let missing_direct =
            poll_transcript_file(VaultAgent::Claude, "sid-a1-live", &path, prior_offset);
        assert!(!missing_direct.bound);
        assert!(
            !missing_direct.reset,
            "transient File::open miss must not emit reset=true"
        );
        assert_eq!(missing_direct.next_offset, prior_offset);
        assert!(missing_direct.items.is_empty());

        // Same through `poll_session_in_bounded` when `resolve_transcript` returns `None`.
        let roots = VaultRoots {
            claude: vec![dir.clone()],
            ..Default::default()
        };
        let stored = StoredLaunch {
            profile: "claude".into(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some("sid-a1-live".into()),
            transcript_path: Some(path.to_string_lossy().into_owned()),
            cwd: b"/tmp/a1".to_vec(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        };
        let empty_claimed = (BTreeSet::new(), BTreeSet::new());
        let (missing_resolved, resolved) = poll_session_in_bounded(
            &roots,
            Some(&stored),
            b"/tmp/a1",
            prior_offset,
            None,
            &empty_claimed,
        );
        assert!(resolved.is_none());
        assert!(!missing_resolved.bound);
        assert!(
            !missing_resolved.reset,
            "transient resolve_transcript miss must not emit reset=true"
        );
        assert_eq!(missing_resolved.next_offset, prior_offset);

        // Restoring the file resumes incrementally with zero reset.
        fs::rename(&moved, &path).unwrap();
        let resumed = poll_transcript_file(VaultAgent::Claude, "sid-a1-live", &path, prior_offset);
        assert!(resumed.bound && !resumed.reset);
        assert_eq!(resumed.next_offset, prior_offset);
        assert!(resumed.items.is_empty());

        // Proven truncation (`offset > file_len`) MUST still emit `reset: true`.
        fs::write(&path, format!("{line1}\n")).unwrap();
        let truncated =
            poll_transcript_file(VaultAgent::Claude, "sid-a1-live", &path, prior_offset);
        assert!(truncated.bound && truncated.reset);
        assert_eq!(truncated.items.len(), 1);
        assert_eq!(truncated.items[0].text, "first turn");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn opencode_json_pure_append_does_not_reset_while_in_place_edit_resets() {
        let dir = std::env::temp_dir().join(format!(
            "krill-a2-opencode-json-append-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sess_dir = dir.join("session/proj");
        let msg_dir = dir.join("message/ses-json-a2");
        fs::create_dir_all(&sess_dir).unwrap();
        fs::create_dir_all(&msg_dir).unwrap();
        let sess_path = sess_dir.join("ses-json-a2.json");
        fs::write(&sess_path, r#"{"id":"ses-json-a2","directory":"/tmp/a2"}"#).unwrap();
        fs::write(
            msg_dir.join("001.json"),
            r#"{"id":"m1","role":"user","content":"first msg"}"#,
        )
        .unwrap();

        let snap1 = poll_transcript_file(VaultAgent::OpenCode, "ses-json-a2", &sess_path, 0);
        assert!(snap1.bound && !snap1.reset);
        assert_eq!(snap1.items.len(), 1);
        assert_eq!(snap1.items[0].text, "first msg");

        // Appending a second message without editing m1 must NOT reset history.
        fs::write(
            msg_dir.join("002.json"),
            r#"{"id":"m2","role":"assistant","content":"second msg"}"#,
        )
        .unwrap();
        let snap2 = poll_transcript_file(
            VaultAgent::OpenCode,
            "ses-json-a2",
            &sess_path,
            snap1.next_offset,
        );
        assert!(
            snap2.bound && !snap2.reset,
            "pure append on OpenCode JSON must not trigger full reset: {snap2:?}"
        );
        assert_eq!(snap2.items.len(), 1);
        assert_eq!(snap2.items[0].text, "second msg");

        // Editing an already-emitted message in-place must still trigger reset=true to refresh it.
        fs::write(
            msg_dir.join("001.json"),
            r#"{"id":"m1","role":"user","content":"first msg edited"}"#,
        )
        .unwrap();
        let snap3 = poll_transcript_file(
            VaultAgent::OpenCode,
            "ses-json-a2",
            &sess_path,
            snap2.next_offset,
        );
        assert!(snap3.bound && snap3.reset);
        assert_eq!(snap3.items.len(), 2);
        assert_eq!(snap3.items[0].text, "first msg edited");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn apply_reasoning_translations_only_populates_reasoning_items_and_accounts_wire_bytes() {
        let translator = crate::thinking_translate::ThinkingTranslator::new(None);
        translator
            .set_ui_prefs(krill_proto::control::UiPrefs {
                language: "ko".to_owned(),
                translate_thinking: true,
            })
            .unwrap();
        let src = "Let's inspect the agent history parser to confirm reasoning translation works.";
        let tr = "에이전트 히스토리 파서를 점검하여 생각 번역 동작을 확인합니다.";
        translator.insert_cached_for_test(src, tr);

        let mut items = vec![
            ChatItem {
                kind: ChatItemKind::User,
                text: src.to_owned(),
                ..ChatItem::default()
            },
            ChatItem {
                kind: ChatItemKind::Reasoning,
                text: src.to_owned(),
                ..ChatItem::default()
            },
            ChatItem {
                kind: ChatItemKind::Assistant,
                text: src.to_owned(),
                ..ChatItem::default()
            },
        ];
        let before_bytes = estimated_chat_item_wire_bytes(&items[1]);
        assert!(apply_reasoning_translations(&translator, None, &mut items));
        assert_eq!(items[0].translated_text, None);
        assert_eq!(items[1].translated_text.as_deref(), Some(tr));
        assert_eq!(items[2].translated_text, None);
        assert!(estimated_chat_item_wire_bytes(&items[1]) > before_bytes);
    }

    #[test]
    fn jsonl_item_origins_stay_immutable_across_appends_and_latest_page() {
        let dir = std::env::temp_dir().join(format!(
            "krilld-chat-immutable-origins-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("claude.jsonl");
        let line0 =
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"first question\"}}\n";
        let line1 = "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"thinking\",\"thinking\":\"step one\"},{\"type\":\"text\",\"text\":\"first answer\"}]}}\n";
        fs::write(&path, format!("{line0}{line1}")).unwrap();

        let seed = ChatPollSnapshot {
            agent: "claude".into(),
            session_id: "s-immut".into(),
            transcript_path: path.to_string_lossy().into_owned(),
            bound: true,
            ..Default::default()
        };
        let (page1, start1, origins1) = latest_page_with_origins(seed.clone(), None).unwrap();
        assert_eq!(start1, 0);
        assert_eq!(page1.items.len(), 3);
        assert_eq!(origins1.len(), 3);
        let offset1 = u64::try_from(line0.len()).unwrap();
        assert_eq!(origins1[0].id, "0:0");
        assert_eq!(origins1[0].start_offset, 0);
        assert_eq!(origins1[1].id, format!("{offset1}:0"));
        assert_eq!(origins1[1].start_offset, offset1);
        assert_eq!(origins1[2].id, format!("{offset1}:1"));
        assert_eq!(origins1[2].start_offset, offset1);

        // Append more records: existing items MUST keep the exact same IDs and start offsets
        // whether queried via latest_page or incremental poll.
        let line2 =
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"second question\"}}\n";
        let offset2 = u64::try_from(line0.len() + line1.len()).unwrap();
        fs::write(&path, format!("{line0}{line1}{line2}")).unwrap();

        let (page2, _start2, origins2) = latest_page_with_origins(seed, None).unwrap();
        assert_eq!(page2.items.len(), 4);
        assert_eq!(&origins2[..3], &origins1[..]);
        assert_eq!(origins2[3].id, format!("{offset2}:0"));
        assert_eq!(origins2[3].start_offset, offset2);

        let (delta, delta_origins) = poll_transcript_file_until_with_origins(
            VaultAgent::Claude,
            "s-immut",
            &path,
            offset2,
            None,
        );
        assert_eq!(delta.items.len(), 1);
        assert_eq!(delta_origins, vec![origins2[3].clone()]);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clean_user_or_assistant_text_unwraps_soul_onboarding_kickoff() {
        let purpose = "매일 아침 홈택스 매입/매출 요약 보고";
        let kickoff = krill_proto::bots::soul_onboarding_kickoff("세무비서", purpose);
        let preamble =
            "You are 세무비서, a bot that runs in Krill.\n\nExplain a feature when it comes up.";
        let preamble_and_kickoff = format!("{preamble}\n\n---\n\n{kickoff}");
        let pasted_after_preamble = format!(
            "{preamble}\n\n---\n\n<pasted_content id=\"1\">{kickoff}</pasted_content id=\"1\">"
        );

        assert_eq!(
            clean_user_or_assistant_text(ChatItemKind::User, &kickoff),
            purpose
        );
        assert_eq!(
            clean_user_or_assistant_text(ChatItemKind::User, &preamble_and_kickoff),
            purpose
        );
        assert_eq!(
            clean_user_or_assistant_text(ChatItemKind::User, &pasted_after_preamble),
            purpose
        );
        assert_eq!(
            clean_user_or_assistant_text(ChatItemKind::User, preamble),
            ""
        );
        assert_eq!(
            clean_user_or_assistant_text(ChatItemKind::User, "일반 질문"),
            "일반 질문"
        );
        assert_eq!(
            clean_user_or_assistant_text(ChatItemKind::Assistant, &kickoff),
            kickoff
        );
    }
}
