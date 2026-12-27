//! Daemon-side UI preferences (`ui_prefs.json`), Korean thinking prompt directive (Layer 1),
//! and real-time non-blocking English-to-Korean thinking translator (Layer 2) for Item #59.
//!
//! Design invariants:
//! - Never blocks IPC, polling, or structured agent streaming.
//! - Zero background threads on startup; at most [`MAX_WORKER_THREADS`] workers are spawned lazily
//!   on the first cache miss when `language == "ko"` and `translate_thinking == true`.
//! - Strictly bounded LRU cache ([`MAX_CACHE_ENTRIES`], [`MAX_CACHE_BYTES`]) and bounded queue
//!   ([`WORKER_QUEUE_CAP`]) to stay comfortably within the daemon's 60 MiB memory budget.
//! - Zero `unwrap()`/`expect()`/`panic!()` in non-test code; worker loops run under `catch_unwind`.
//! - In `#[cfg(test)]`, outbound internet calls are disabled by default unless explicitly
//!   configured with a local test endpoint (`SsrfPolicy::AllowLoopback`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent_history::{ChatItem, ChatItemKind, MAX_TRANSLATED_CHAT_TEXT};
use krill_proto::control::{MAX_UI_PREFS_LANGUAGE_BYTES, UiPrefs};
use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::os::write_atomic_0600;
use serde::Deserialize;
use serde_json::Value;

use crate::bots::http_client::{self, HttpRequest, SsrfPolicy};
use crate::session::lock;

/// Persisted UI preferences file under `<state_dir>/ui_prefs.json`.
pub const UI_PREFS_FILE: &str = "ui_prefs.json";

/// Layer 1 prompt directive injected for bot sessions when the daemon UI language is Korean.
pub const KOREAN_THINKING_DIRECTIVE: &str = "When replying to a Korean user (UI language: Korean), write both your reasoning/thinking summaries and your final responses in Korean (keep code, commands, file paths, and identifiers verbatim).";

/// Maximum cached translated paragraph entries.
pub const MAX_CACHE_ENTRIES: usize = 512;
/// Maximum total UTF-8 + metadata byte footprint of the translation LRU cache (2 MiB).
pub const MAX_CACHE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum pending translation jobs buffered in the worker queue.
pub const WORKER_QUEUE_CAP: usize = 64;
/// Maximum concurrent translation background worker threads.
pub const MAX_WORKER_THREADS: usize = 2;

/// Default Google Translate single-endpoint URL base.
pub const DEFAULT_TRANSLATE_ENDPOINT_BASE: &str =
    "https://translate.googleapis.com/translate_a/single";

const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HTTP_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_QUERY_SEGMENT_CHARS: usize = 1_800;
const CIRCUIT_FAILURE_THRESHOLD: u32 = 3;
const DEFAULT_CIRCUIT_COOLDOWN: Duration = Duration::from_secs(30);
const STREAMING_PUNCT_MIN_CHARS: usize = 48;
const STREAMING_LONG_MIN_CHARS: usize = 160;
const WORKER_STACK_SIZE: usize = 256 * 1024;
const MAX_SEED_FILE_BYTES: u64 = 256 * 1024;
/// Cumulative byte cap for `translated_text` added across a single `ChatPollSnapshot` page,
/// keeping postcard and mobile JSON frames safely beneath `krill_proto::ipc::MAX_FRAME` (1 MiB).
const MAX_PAGE_TRANSLATED_BYTES: usize = 256 * 1024;
const CACHE_ENTRY_OVERHEAD_BYTES: usize = 64;
const MAX_WAITERS_PER_KEY: usize = 8;
const MAX_COMPLETED_SESSIONS: usize = 256;

type CacheKey = [u8; 16];
type WakeCallback = Arc<dyn Fn(Option<SessionId>) + Send + Sync>;

/// Normalizes a UI language tag into `"ko"`, `"en"`, or `""` (unset / system-default).
#[must_use]
pub fn normalize_language(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("system")
        || trimmed.eq_ignore_ascii_case("auto")
    {
        return String::new();
    }
    let primary = trimmed
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or_default();
    if primary.eq_ignore_ascii_case("ko") {
        "ko".to_owned()
    } else if primary.eq_ignore_ascii_case("en") {
        "en".to_owned()
    } else {
        String::new()
    }
}

/// Validates and normalizes a language parameter received over Mobile RPC (`ui.prefs_set`).
///
/// Accepts `""`, `"system"`, `"auto"`, `"ko"` (or `ko-*`), and `"en"` (or `en-*`).
/// Rejects oversized strings, control characters, and unsupported language tags.
pub fn parse_rpc_language(raw: &str) -> io::Result<String> {
    if raw.len() > MAX_UI_PREFS_LANGUAGE_BYTES || raw.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid ui_prefs language",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("system")
        || trimmed.eq_ignore_ascii_case("auto")
    {
        return Ok(String::new());
    }
    let normalized = normalize_language(trimmed);
    if normalized.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported ui_prefs language",
        ));
    }
    Ok(normalized)
}

/// Normalizes a [`UiPrefs`] value so `language` is always `"ko"`, `"en"`, or `""`.
#[must_use]
pub fn normalize_ui_prefs(mut prefs: UiPrefs) -> UiPrefs {
    prefs.language = normalize_language(&prefs.language);
    prefs
}

/// Returns `true` when `prefs` selects Korean UI (`"ko"`).
#[must_use]
pub fn is_korean_prefs(prefs: &UiPrefs) -> bool {
    prefs.language.eq_ignore_ascii_case("ko")
}

/// Derives an initial UI language (`"ko"` or `""`) from POSIX locale environment values.
#[must_use]
pub fn language_from_locale_vars(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> String {
    let effective = lc_all
        .filter(|s| !s.trim().is_empty())
        .or_else(|| lc_messages.filter(|s| !s.trim().is_empty()))
        .or_else(|| lang.filter(|s| !s.trim().is_empty()));
    match effective.map(normalize_language) {
        Some(code) if code == "ko" => code,
        _ => String::new(),
    }
}

fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() || meta.len() > max_bytes {
        return None;
    }
    fs::read(path).ok()
}

#[derive(Deserialize)]
struct DesktopSettingsLanguage {
    #[serde(default)]
    language: Option<String>,
}

fn seed_language_from_desktop_settings(state_dir: &Path) -> Option<String> {
    if let Some(bytes) =
        read_regular_file_bounded(&state_dir.join("settings.toml"), MAX_SEED_FILE_BYTES)
        && let Ok(text) = std::str::from_utf8(&bytes)
        && let Ok(parsed) = toml::from_str::<DesktopSettingsLanguage>(text)
        && let Some(raw) = parsed.language
    {
        let normalized = normalize_language(&raw);
        if !normalized.is_empty() {
            return Some(normalized);
        }
    }
    if let Some(bytes) =
        read_regular_file_bounded(&state_dir.join("settings.json"), MAX_SEED_FILE_BYTES)
        && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
        && let Some(raw) = val.get("language").and_then(Value::as_str)
    {
        let normalized = normalize_language(raw);
        if !normalized.is_empty() {
            return Some(normalized);
        }
    }
    None
}

/// Loads persisted `<state_dir>/ui_prefs.json`, or seeds defaults from desktop settings / locale.
#[must_use]
pub fn load_or_seed_ui_prefs(state_dir: Option<&Path>) -> UiPrefs {
    if let Some(dir) = state_dir {
        if let Some(bytes) =
            read_regular_file_bounded(&dir.join(UI_PREFS_FILE), MAX_SEED_FILE_BYTES)
            && let Ok(parsed) = serde_json::from_slice::<UiPrefs>(&bytes)
        {
            return normalize_ui_prefs(parsed);
        }
        if let Some(lang) = seed_language_from_desktop_settings(dir) {
            return UiPrefs {
                language: lang,
                translate_thinking: true,
            };
        }
    }
    let lc_all = std::env::var("LC_ALL").ok();
    let lc_messages = std::env::var("LC_MESSAGES").ok();
    let lang = std::env::var("LANG").ok();
    UiPrefs {
        language: language_from_locale_vars(
            lc_all.as_deref(),
            lc_messages.as_deref(),
            lang.as_deref(),
        ),
        translate_thinking: true,
    }
}

/// Persists `prefs` atomically to `<state_dir>/ui_prefs.json` with 0600 permissions.
pub fn save_ui_prefs(state_dir: &Path, prefs: &UiPrefs) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(state_dir)?;
    let normalized = normalize_ui_prefs(prefs.clone());
    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    write_atomic_0600(&state_dir.join(UI_PREFS_FILE), &bytes)
}

/// Appends [`KOREAN_THINKING_DIRECTIVE`] to a bot session preamble without altering the opening
/// `You are <name>, a bot that runs in Krill.` prefix or trailing `strip_launch_preamble` tails.
pub fn append_korean_thinking_directive(preamble: &mut String) {
    const RULES_HEADER: &str = "## Rules\n\n";
    if preamble.contains(KOREAN_THINKING_DIRECTIVE) {
        return;
    }
    if let Some(idx) = preamble.find(RULES_HEADER) {
        let insert_at = idx.saturating_add(RULES_HEADER.len());
        let bullet = format!("- {KOREAN_THINKING_DIRECTIVE}\n");
        preamble.insert_str(insert_at, &bullet);
        return;
    }
    if !preamble.is_empty() {
        preamble.push_str("\n\n");
    }
    preamble.push_str(KOREAN_THINKING_DIRECTIVE);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextSegment<'a> {
    Verbatim(&'a str),
    CodeFence(&'a str),
    Paragraph(&'a str),
}

fn parse_opening_fence(trimmed: &str) -> Option<(u8, usize)> {
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed.get(count..).unwrap_or_default();
    // CommonMark: backtick fence info strings cannot contain backticks.
    if first == b'`' && rest.as_bytes().contains(&b'`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(trimmed: &str, fence_byte: u8, min_count: usize) -> bool {
    let count = trimmed.bytes().take_while(|&b| b == fence_byte).count();
    if count < min_count {
        return false;
    }
    trimmed
        .get(count..)
        .is_some_and(|rest| rest.bytes().all(|b| b == b' ' || b == b'\t'))
}

fn split_code_fences(text: &str) -> Vec<(bool, &str)> {
    let mut chunks = Vec::new();
    let mut span_start = 0usize;
    let mut pos = 0usize;
    let mut active_fence: Option<(u8, usize)> = None;

    while pos < text.len() {
        let rest = text.get(pos..).unwrap_or_default();
        let line_len = rest
            .find('\n')
            .map_or(rest.len(), |nl| nl.saturating_add(1));
        let line_end = pos.saturating_add(line_len);
        let line = text.get(pos..line_end).unwrap_or_default();
        let trimmed = line
            .trim_start_matches([' ', '\t'])
            .trim_end_matches(['\r', '\n']);

        if let Some((fch, fcount)) = active_fence {
            if is_closing_fence(trimmed, fch, fcount) {
                if let Some(code_slice) = text.get(span_start..line_end)
                    && !code_slice.is_empty()
                {
                    chunks.push((true, code_slice));
                }
                span_start = line_end;
                active_fence = None;
            }
        } else if let Some((fch, fcount)) = parse_opening_fence(trimmed) {
            if let Some(prose_slice) = text.get(span_start..pos)
                && !prose_slice.is_empty()
            {
                chunks.push((false, prose_slice));
            }
            span_start = pos;
            active_fence = Some((fch, fcount));
        }
        pos = line_end;
    }

    if let Some(tail) = text.get(span_start..)
        && !tail.is_empty()
    {
        chunks.push((active_fence.is_some(), tail));
    }
    chunks
}

fn split_prose_paragraphs<'a>(prose: &'a str, out: &mut Vec<TextSegment<'a>>) {
    let mut pos = 0usize;
    let mut para_start: Option<usize> = None;
    let mut para_content_end = 0usize;
    let mut verbatim_start: Option<usize> = None;

    while pos < prose.len() {
        let rest = prose.get(pos..).unwrap_or_default();
        let line_len = rest
            .find('\n')
            .map_or(rest.len(), |nl| nl.saturating_add(1));
        let line_end = pos.saturating_add(line_len);
        let line = prose.get(pos..line_end).unwrap_or_default();
        let is_blank = line.trim().is_empty();

        if is_blank {
            if let Some(p_start) = para_start.take() {
                if let Some(p_slice) = prose.get(p_start..para_content_end)
                    && !p_slice.is_empty()
                {
                    out.push(TextSegment::Paragraph(p_slice));
                }
                verbatim_start = Some(para_content_end);
            } else if verbatim_start.is_none() {
                verbatim_start = Some(pos);
            }
        } else {
            if let Some(v_start) = verbatim_start.take()
                && let Some(v_slice) = prose.get(v_start..pos)
                && !v_slice.is_empty()
            {
                out.push(TextSegment::Verbatim(v_slice));
            }
            if para_start.is_none() {
                para_start = Some(pos);
            }
            let content_len = line.trim_end_matches(['\r', '\n']).len();
            para_content_end = pos.saturating_add(content_len);
        }
        pos = line_end;
    }

    if let Some(p_start) = para_start {
        if let Some(p_slice) = prose.get(p_start..para_content_end)
            && !p_slice.is_empty()
        {
            out.push(TextSegment::Paragraph(p_slice));
        }
        if let Some(trailing) = prose.get(para_content_end..)
            && !trailing.is_empty()
        {
            out.push(TextSegment::Verbatim(trailing));
        }
    } else if let Some(v_start) = verbatim_start
        && let Some(v_slice) = prose.get(v_start..)
        && !v_slice.is_empty()
    {
        out.push(TextSegment::Verbatim(v_slice));
    }
}

fn split_segments(text: &str) -> Vec<TextSegment<'_>> {
    let mut out = Vec::new();
    for (is_code, slice) in split_code_fences(text) {
        if is_code {
            out.push(TextSegment::CodeFence(slice));
        } else {
            split_prose_paragraphs(slice, &mut out);
        }
    }
    out
}

fn contains_blank_line_break(verbatim: &str) -> bool {
    let mut newline_count = 0usize;
    for ch in verbatim.chars() {
        if ch == '\n' {
            newline_count = newline_count.saturating_add(1);
            if newline_count >= 2 {
                return true;
            }
        } else if !matches!(ch, ' ' | '\t' | '\r') {
            newline_count = 0;
        }
    }
    false
}

fn is_hangul(ch: char) -> bool {
    matches!(
        ch,
        '\u{AC00}'..='\u{D7A3}'
            | '\u{1100}'..='\u{11FF}'
            | '\u{3130}'..='\u{318F}'
            | '\u{A960}'..='\u{A97F}'
            | '\u{D7B0}'..='\u{D7FF}'
    )
}

fn is_latin_alpha(ch: char) -> bool {
    ch.is_ascii_alphabetic() || (matches!(ch, '\u{00C0}'..='\u{024F}') && ch.is_alphabetic())
}

/// Finds all matched inline backtick spans `(start_byte, end_byte)` in `text`.
fn find_inline_code_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i) != Some(&b'`') {
            i = i.saturating_add(1);
            continue;
        }
        let open_start = i;
        let mut ticks = 0usize;
        while bytes.get(i) == Some(&b'`') {
            ticks = ticks.saturating_add(1);
            i = i.saturating_add(1);
        }
        let mut j = i;
        let mut matched_end = None;
        while j < bytes.len() {
            if bytes.get(j) != Some(&b'`') {
                j = j.saturating_add(1);
                continue;
            }
            let mut close_ticks = 0usize;
            while bytes.get(j) == Some(&b'`') {
                close_ticks = close_ticks.saturating_add(1);
                j = j.saturating_add(1);
            }
            if close_ticks == ticks {
                matched_end = Some(j);
                break;
            }
        }
        if let Some(end) = matched_end {
            spans.push((open_start, end));
            i = end;
        }
    }
    spans
}

fn strip_inline_code_and_urls(paragraph: &str) -> String {
    let spans = find_inline_code_spans(paragraph);
    let mut without_code = String::with_capacity(paragraph.len());
    let mut cursor = 0usize;
    for (start, end) in spans {
        if let Some(part) = paragraph.get(cursor..start) {
            without_code.push_str(part);
        }
        without_code.push(' ');
        cursor = end;
    }
    if let Some(tail) = paragraph.get(cursor..) {
        without_code.push_str(tail);
    }

    let mut cleaned = String::with_capacity(without_code.len());
    let mut pos = 0usize;
    while pos < without_code.len() {
        let rest = without_code.get(pos..).unwrap_or_default();
        if rest.starts_with("http://") || rest.starts_with("https://") {
            let mut end = pos;
            for (rel, ch) in rest.char_indices() {
                if ch.is_whitespace() || matches!(ch, ')' | ']' | '>' | '"' | '\'') {
                    break;
                }
                end = pos.saturating_add(rel).saturating_add(ch.len_utf8());
            }
            cleaned.push(' ');
            pos = end.max(pos.saturating_add(1));
        } else if let Some(ch) = rest.chars().next() {
            cleaned.push(ch);
            pos = pos.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }
    cleaned
}

/// Returns `true` when `paragraph` is non-Korean prose that should be translated to Korean.
///
/// Strips inline backtick spans and `http(s)://` URLs first:
/// - Hangul ratio >= 15% of alphabetic chars -> `false` (already Korean)
/// - Latin alphabetic chars < 12 -> `false` (short token / path / number)
/// - Otherwise -> `true`
#[must_use]
pub fn needs_korean_translation(paragraph: &str) -> bool {
    let stripped = strip_inline_code_and_urls(paragraph);
    let mut hangul = 0usize;
    let mut latin = 0usize;
    let mut alpha = 0usize;
    for ch in stripped.chars() {
        if is_hangul(ch) {
            hangul = hangul.saturating_add(1);
            alpha = alpha.saturating_add(1);
        } else if is_latin_alpha(ch) {
            latin = latin.saturating_add(1);
            alpha = alpha.saturating_add(1);
        } else if ch.is_alphabetic() {
            alpha = alpha.saturating_add(1);
        }
    }
    if alpha > 0 && hangul.saturating_mul(100) >= alpha.saturating_mul(15) {
        return false;
    }
    latin >= 12
}

fn mask_inline_code(paragraph: &str) -> (Cow<'_, str>, Vec<&str>) {
    if paragraph.contains('\u{27EA}') || paragraph.contains('\u{27EB}') {
        return (Cow::Borrowed(paragraph), Vec::new());
    }
    let spans = find_inline_code_spans(paragraph);
    if spans.is_empty() {
        return (Cow::Borrowed(paragraph), Vec::new());
    }
    let mut masked = String::with_capacity(paragraph.len());
    let mut saved = Vec::with_capacity(spans.len());
    let mut cursor = 0usize;
    for (idx, (start, end)) in spans.into_iter().enumerate() {
        if let Some(part) = paragraph.get(cursor..start) {
            masked.push_str(part);
        }
        if let Some(code) = paragraph.get(start..end) {
            saved.push(code);
            masked.push('\u{27EA}');
            masked.push('K');
            masked.push_str(&idx.to_string());
            masked.push('\u{27EB}');
        }
        cursor = end;
    }
    if let Some(tail) = paragraph.get(cursor..) {
        masked.push_str(tail);
    }
    (Cow::Owned(masked), saved)
}

fn unmask_inline_code(translated: &str, saved: &[&str]) -> String {
    if saved.is_empty() {
        return translated.to_owned();
    }
    let mut out = String::with_capacity(translated.len());
    let mut pos = 0usize;
    while pos < translated.len() {
        let rest = translated.get(pos..).unwrap_or_default();
        if let Some(open_rel) = rest.find('\u{27EA}') {
            let before = rest.get(..open_rel).unwrap_or_default();
            out.push_str(before);
            let after_open = rest
                .get(open_rel.saturating_add('\u{27EA}'.len_utf8())..)
                .unwrap_or_default();
            if let Some(close_rel) = after_open.find('\u{27EB}') {
                let inner = after_open.get(..close_rel).unwrap_or_default();
                let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
                if let Some(num_str) = compact
                    .strip_prefix('K')
                    .or_else(|| compact.strip_prefix('k'))
                    && let Ok(idx) = num_str.parse::<usize>()
                    && let Some(original) = saved.get(idx)
                {
                    out.push_str(original);
                    let advance = open_rel
                        .saturating_add('\u{27EA}'.len_utf8())
                        .saturating_add(close_rel)
                        .saturating_add('\u{27EB}'.len_utf8());
                    pos = pos.saturating_add(advance);
                    continue;
                }
            }
            out.push('\u{27EA}');
            pos = pos
                .saturating_add(open_rel)
                .saturating_add('\u{27EA}'.len_utf8());
        } else {
            out.push_str(rest);
            break;
        }
    }
    out
}

fn split_for_query(text: &str, max_chars: usize) -> Vec<&str> {
    let limit = max_chars.max(64);
    if text.chars().count() <= limit {
        return vec![text];
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let rest = text.get(start..).unwrap_or_default();
        if rest.chars().count() <= limit {
            if !rest.is_empty() {
                out.push(rest);
            }
            break;
        }
        let hard_end_rel = rest
            .char_indices()
            .nth(limit)
            .map_or(rest.len(), |(idx, _)| idx);
        let window = rest.get(..hard_end_rel).unwrap_or(rest);
        let half_rel = window
            .char_indices()
            .nth(limit / 2)
            .map_or(0, |(idx, _)| idx);
        let tail_window = window.get(half_rel..).unwrap_or_default();

        let split_rel = find_last_sentence_break(tail_window)
            .or_else(|| find_last_whitespace_break(tail_window))
            .map_or(hard_end_rel, |rel| half_rel.saturating_add(rel));
        let split_rel = if split_rel == 0 {
            hard_end_rel
        } else {
            split_rel
        };
        if let Some(chunk) = rest.get(..split_rel)
            && !chunk.is_empty()
        {
            out.push(chunk);
        }
        start = start.saturating_add(split_rel);
    }
    out
}

fn find_last_sentence_break(s: &str) -> Option<usize> {
    let mut best = None;
    let mut prev_punct = false;
    for (idx, ch) in s.char_indices() {
        if ch == '\n' {
            best = Some(idx.saturating_add(1));
            prev_punct = false;
        } else if prev_punct && ch.is_whitespace() {
            best = Some(idx.saturating_add(ch.len_utf8()));
            prev_punct = false;
        } else {
            prev_punct = matches!(ch, '.' | '?' | '!' | ';');
        }
    }
    best
}

fn find_last_whitespace_break(s: &str) -> Option<usize> {
    s.char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(idx, ch)| idx.saturating_add(ch.len_utf8()))
}

/// Parses Google Translate `translate_a/single` JSON response (`data[0][*][0]`) safely.
#[must_use]
pub fn parse_google_translate_response(body: &[u8]) -> Option<String> {
    let val: Value = serde_json::from_slice(body).ok()?;
    let sentences = val.as_array()?.first()?.as_array()?;
    let mut out = String::new();
    for seg in sentences {
        if let Some(piece) = seg
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
        {
            out.push_str(piece);
        }
    }
    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn clamp_utf8_bytes(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut boundary = max_bytes;
    while boundary > 0 && !s.is_char_boundary(boundary) {
        boundary = boundary.saturating_sub(1);
    }
    s.truncate(boundary);
}

fn cache_key(paragraph: &str) -> CacheKey {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(b"ko\0");
    ctx.update(paragraph.as_bytes());
    let digest = ctx.finish();
    let mut key = [0u8; 16];
    if let Some(head) = digest.as_ref().get(..16) {
        key.copy_from_slice(head);
    }
    key
}

struct CacheEntry {
    translated: String,
    last_used: u64,
}

struct BoundedLruCache {
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    clock: u64,
    entries: HashMap<CacheKey, CacheEntry>,
}

impl BoundedLruCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(CACHE_ENTRY_OVERHEAD_BYTES),
            total_bytes: 0,
            clock: 0,
            entries: HashMap::new(),
        }
    }

    fn entry_bytes(translated: &str) -> usize {
        translated.len().saturating_add(CACHE_ENTRY_OVERHEAD_BYTES)
    }

    fn get(&mut self, key: &CacheKey) -> Option<String> {
        let entry = self.entries.get_mut(key)?;
        self.clock = self.clock.saturating_add(1);
        entry.last_used = self.clock;
        Some(entry.translated.clone())
    }

    fn insert(&mut self, key: CacheKey, mut translated: String) {
        clamp_utf8_bytes(&mut translated, MAX_TRANSLATED_CHAT_TEXT);
        let new_bytes = Self::entry_bytes(&translated);
        if new_bytes > self.max_bytes {
            return;
        }
        if let Some(existing) = self.entries.remove(&key) {
            self.total_bytes = self
                .total_bytes
                .saturating_sub(Self::entry_bytes(&existing.translated));
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(new_bytes) > self.max_bytes)
        {
            let Some(victim_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key) {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(Self::entry_bytes(&removed.translated));
            }
        }
        self.clock = self.clock.saturating_add(1);
        self.total_bytes = self.total_bytes.saturating_add(new_bytes);
        self.entries.insert(
            key,
            CacheEntry {
                translated,
                last_used: self.clock,
            },
        );
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

#[derive(Clone)]
enum TranslatorEndpoint {
    #[cfg(test)]
    Disabled,
    Http {
        base_url: String,
        ssrf_policy: SsrfPolicy,
    },
}

struct CircuitBreaker {
    consecutive_failures: u32,
    open_until: Option<Instant>,
    cooldown: Duration,
}

impl CircuitBreaker {
    fn new() -> Self {
        Self {
            consecutive_failures: 0,
            open_until: None,
            cooldown: DEFAULT_CIRCUIT_COOLDOWN,
        }
    }

    fn is_open(&self) -> bool {
        self.open_until.is_some_and(|until| Instant::now() < until)
    }

    fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.open_until = None;
    }

    fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= CIRCUIT_FAILURE_THRESHOLD {
            self.open_until = Some(Instant::now() + self.cooldown);
        }
    }
}

struct TranslationJob {
    key: CacheKey,
    paragraph: String,
}

struct QueueState {
    queue: VecDeque<TranslationJob>,
    in_flight: HashSet<CacheKey>,
    waiters: HashMap<CacheKey, Vec<SessionId>>,
    spawned_workers: usize,
    shutdown: bool,
}

impl QueueState {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            in_flight: HashSet::new(),
            waiters: HashMap::new(),
            spawned_workers: 0,
            shutdown: false,
        }
    }

    fn add_waiter(&mut self, key: CacheKey, session_id: Option<SessionId>) {
        let Some(sid) = session_id else {
            return;
        };
        let list = self.waiters.entry(key).or_default();
        if list.len() < MAX_WAITERS_PER_KEY && !list.contains(&sid) {
            list.push(sid);
        }
    }
}

struct TranslatorInner {
    state_dir: Option<PathBuf>,
    prefs: Mutex<UiPrefs>,
    prefs_revision: AtomicU64,
    version: AtomicU64,
    completed_sessions: Mutex<HashMap<SessionId, u64>>,
    cache: Mutex<BoundedLruCache>,
    queue: Mutex<QueueState>,
    queue_cv: Condvar,
    endpoint: Mutex<TranslatorEndpoint>,
    circuit: Mutex<CircuitBreaker>,
    wake_cb: Mutex<Option<WakeCallback>>,
}

struct InFlightGuard<'a> {
    inner: &'a TranslatorInner,
    key: CacheKey,
    waiters: Vec<SessionId>,
    released: bool,
}

impl InFlightGuard<'_> {
    fn release(&mut self) -> Vec<SessionId> {
        if self.released {
            return Vec::new();
        }
        self.released = true;
        let mut q = lock(&self.inner.queue);
        q.in_flight.remove(&self.key);
        let mut sessions = q.waiters.remove(&self.key).unwrap_or_default();
        sessions.append(&mut self.waiters);
        sessions
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            let mut q = lock(&self.inner.queue);
            q.in_flight.remove(&self.key);
            q.waiters.remove(&self.key);
        }
    }
}

/// Non-blocking daemon translator and persisted UI preferences holder.
pub struct ThinkingTranslator {
    inner: Arc<TranslatorInner>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for ThinkingTranslator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThinkingTranslator")
            .field("version", &self.version())
            .field("prefs_revision", &self.prefs_revision())
            .finish_non_exhaustive()
    }
}

impl Drop for ThinkingTranslator {
    fn drop(&mut self) {
        {
            let mut q = lock(&self.inner.queue);
            q.shutdown = true;
            q.queue.clear();
        }
        self.inner.queue_cv.notify_all();
        let handles: Vec<JoinHandle<()>> = std::mem::take(&mut *lock(&self.workers));
        for handle in handles {
            handle.join().ok();
        }
    }
}

impl ThinkingTranslator {
    /// Creates a translator seeded from `<state_dir>/ui_prefs.json` (or desktop settings / locale).
    ///
    /// Spawns zero background threads until an actual cache miss occurs.
    /// In `#[cfg(test)]`, outbound network calls are disabled until configured via
    /// [`Self::with_http_endpoint`] or [`Self::configure_endpoint_for_test`].
    #[must_use]
    pub fn new(state_dir: Option<PathBuf>) -> Arc<Self> {
        #[cfg(test)]
        let endpoint = TranslatorEndpoint::Disabled;
        #[cfg(not(test))]
        let endpoint = TranslatorEndpoint::Http {
            base_url: DEFAULT_TRANSLATE_ENDPOINT_BASE.to_owned(),
            ssrf_policy: SsrfPolicy::StrictExternal,
        };
        Self::with_internal_endpoint(state_dir, endpoint, MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)
    }

    /// Creates a translator backed by an explicit HTTP endpoint and SSRF policy.
    #[must_use]
    pub fn with_http_endpoint(
        state_dir: Option<PathBuf>,
        base_url: String,
        ssrf_policy: SsrfPolicy,
    ) -> Arc<Self> {
        Self::with_internal_endpoint(
            state_dir,
            TranslatorEndpoint::Http {
                base_url,
                ssrf_policy,
            },
            MAX_CACHE_ENTRIES,
            MAX_CACHE_BYTES,
        )
    }

    fn with_internal_endpoint(
        state_dir: Option<PathBuf>,
        endpoint: TranslatorEndpoint,
        max_entries: usize,
        max_bytes: usize,
    ) -> Arc<Self> {
        let initial_prefs = load_or_seed_ui_prefs(state_dir.as_deref());
        Arc::new(Self {
            inner: Arc::new(TranslatorInner {
                state_dir,
                prefs: Mutex::new(initial_prefs),
                prefs_revision: AtomicU64::new(1),
                version: AtomicU64::new(0),
                completed_sessions: Mutex::new(HashMap::new()),
                cache: Mutex::new(BoundedLruCache::new(max_entries, max_bytes)),
                queue: Mutex::new(QueueState::new()),
                queue_cv: Condvar::new(),
                endpoint: Mutex::new(endpoint),
                circuit: Mutex::new(CircuitBreaker::new()),
                wake_cb: Mutex::new(None),
            }),
            workers: Mutex::new(Vec::new()),
        })
    }

    /// Registers a callback fired whenever a background translation finishes and enters the cache.
    pub fn set_wake_callback(&self, cb: WakeCallback) {
        *lock(&self.inner.wake_cb) = Some(cb);
    }

    /// Returns a snapshot of current daemon UI preferences.
    #[must_use]
    pub fn ui_prefs(&self) -> UiPrefs {
        lock(&self.inner.prefs).clone()
    }

    /// Returns `true` when effective daemon UI language is Korean (`"ko"`).
    #[must_use]
    pub fn is_korean(&self) -> bool {
        is_korean_prefs(&lock(&self.inner.prefs))
    }

    /// Persists and applies updated daemon UI preferences, bumping both `prefs_revision` and
    /// `version` so mobile snapshots and poll caches invalidate promptly.
    pub fn set_ui_prefs(&self, prefs: UiPrefs) -> io::Result<UiPrefs> {
        let normalized = normalize_ui_prefs(prefs);
        if let Some(ref dir) = self.inner.state_dir {
            save_ui_prefs(dir, &normalized)?;
        }
        {
            let mut guard = lock(&self.inner.prefs);
            *guard = normalized.clone();
        }
        self.inner.prefs_revision.fetch_add(1, Ordering::Release);
        self.inner.version.fetch_add(1, Ordering::Release);
        Ok(normalized)
    }

    /// Monotonic counter incremented whenever a background translation completes or prefs change.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.inner.version.load(Ordering::Acquire)
    }

    /// Monotonic counter incremented whenever [`UiPrefs`] changes.
    #[must_use]
    pub fn prefs_revision(&self) -> u64 {
        self.inner.prefs_revision.load(Ordering::Acquire)
    }

    /// Returns `true` when Korean thinking translation is currently enabled.
    #[must_use]
    pub fn is_translation_active(&self) -> bool {
        let prefs = self.ui_prefs();
        is_korean_prefs(&prefs) && prefs.translate_thinking
    }

    /// Returns the last translator [`Self::version`] at which a background translation
    /// completed for `session_id` (or `0` if none has completed yet).
    #[must_use]
    pub fn session_translation_version(&self, session_id: SessionId) -> u64 {
        lock(&self.inner.completed_sessions)
            .get(&session_id)
            .copied()
            .unwrap_or(0)
    }

    /// Pure in-memory cache lookup for `text` that never enqueues background translation jobs.
    /// Returns `Some(translated)` only when Korean translation is active and at least one
    /// eligible paragraph hits the LRU cache.
    #[must_use]
    pub fn translate_cached_only(&self, text: &str) -> Option<String> {
        if text.is_empty() || !self.is_translation_active() {
            return None;
        }
        let segments = split_segments(text);
        if segments.is_empty() {
            return None;
        }
        let mut assembled = String::with_capacity(text.len());
        let mut translated_any = false;
        for seg in &segments {
            match *seg {
                TextSegment::Verbatim(s) | TextSegment::CodeFence(s) => assembled.push_str(s),
                TextSegment::Paragraph(para) => {
                    if needs_korean_translation(para) {
                        let key = cache_key(para);
                        if let Some(korean) = lock(&self.inner.cache).get(&key) {
                            assembled.push_str(&korean);
                            translated_any = true;
                        } else {
                            assembled.push_str(para);
                        }
                    } else {
                        assembled.push_str(para);
                    }
                }
            }
        }
        if !translated_any {
            return None;
        }
        clamp_utf8_bytes(&mut assembled, MAX_TRANSLATED_CHAT_TEXT);
        Some(assembled)
    }

    /// Non-blocking paragraph-level Korean translator for thinking text.
    ///
    /// Returns `Some(translated)` only when `language == "ko"`, `translate_thinking == true`, and
    /// at least one eligible paragraph hit the LRU cache; enqueues uncached eligible paragraphs
    /// onto the bounded background worker pool without blocking.
    #[must_use]
    pub fn translate_or_enqueue(&self, text: &str, is_streaming: bool) -> Option<String> {
        self.translate_or_enqueue_for_session(None, text, is_streaming)
    }

    /// Session-aware variant of [`Self::translate_or_enqueue`] that wakes `session_id` via the
    /// registered wake callback as soon as background translations complete.
    #[must_use]
    pub fn translate_or_enqueue_for_session(
        &self,
        session_id: Option<SessionId>,
        text: &str,
        is_streaming: bool,
    ) -> Option<String> {
        if text.is_empty() {
            return None;
        }
        let prefs = self.ui_prefs();
        if !is_korean_prefs(&prefs) || !prefs.translate_thinking {
            return None;
        }
        let segments = split_segments(text);
        if segments.is_empty() {
            return None;
        }

        let last_para_idx = segments
            .iter()
            .rposition(|seg| matches!(seg, TextSegment::Paragraph(_)));
        let last_para_is_completed = match last_para_idx {
            Some(idx) => segments.get(idx.saturating_add(1)..).is_some_and(|after| {
                after.iter().any(|seg| match seg {
                    TextSegment::CodeFence(_) | TextSegment::Paragraph(_) => true,
                    TextSegment::Verbatim(v) => contains_blank_line_break(v),
                })
            }),
            None => true,
        };

        let mut assembled = String::with_capacity(text.len());
        let mut translated_any = false;
        let mut misses: Vec<(CacheKey, String)> = Vec::new();

        for (idx, seg) in segments.iter().enumerate() {
            match *seg {
                TextSegment::Verbatim(s) | TextSegment::CodeFence(s) => assembled.push_str(s),
                TextSegment::Paragraph(para) => {
                    let is_active_trailing =
                        is_streaming && last_para_idx == Some(idx) && !last_para_is_completed;
                    let eligible = if is_active_trailing {
                        streaming_trailing_eligible(para)
                    } else {
                        true
                    };
                    if eligible && needs_korean_translation(para) {
                        let key = cache_key(para);
                        let hit = lock(&self.inner.cache).get(&key);
                        if let Some(korean) = hit {
                            assembled.push_str(&korean);
                            translated_any = true;
                        } else {
                            assembled.push_str(para);
                            misses.push((key, para.to_owned()));
                        }
                    } else {
                        assembled.push_str(para);
                    }
                }
            }
        }

        if !misses.is_empty() {
            self.enqueue_misses(session_id, misses);
        }

        if !translated_any {
            return None;
        }
        clamp_utf8_bytes(&mut assembled, MAX_TRANSLATED_CHAT_TEXT);
        Some(assembled)
    }

    /// Non-blocking warm-enqueue helper for streaming/committed reasoning events.
    pub fn warm_for_session(&self, session_id: Option<SessionId>, text: &str, is_streaming: bool) {
        drop(self.translate_or_enqueue_for_session(session_id, text, is_streaming));
    }

    /// Populates `translated_text` on every `ChatItemKind::Reasoning` item in `items` (bounded
    /// per page so frames stay comfortably under `ipc::MAX_FRAME`). Returns `true` if any item
    /// received a non-empty translation.
    pub fn enrich_chat_items(&self, session_id: Option<SessionId>, items: &mut [ChatItem]) -> bool {
        if items.is_empty() {
            return false;
        }
        let prefs = self.ui_prefs();
        if !is_korean_prefs(&prefs) || !prefs.translate_thinking {
            return false;
        }
        let mut used_bytes = 0usize;
        let mut any_translated = false;
        for item in items.iter_mut() {
            if item.kind != ChatItemKind::Reasoning || item.translated_text.is_some() {
                continue;
            }
            if let Some(translated) =
                self.translate_or_enqueue_for_session(session_id, &item.text, false)
            {
                let next_bytes = used_bytes.saturating_add(translated.len());
                if next_bytes <= MAX_PAGE_TRANSLATED_BYTES {
                    used_bytes = next_bytes;
                    item.translated_text = Some(translated);
                    any_translated = true;
                }
            }
        }
        any_translated
    }

    fn enqueue_misses(&self, session_id: Option<SessionId>, misses: Vec<(CacheKey, String)>) {
        #[cfg(test)]
        if matches!(&*lock(&self.inner.endpoint), TranslatorEndpoint::Disabled) {
            return;
        }
        if lock(&self.inner.circuit).is_open() {
            return;
        }
        let mut need_spawn = 0usize;
        let mut pushed_any = false;
        {
            let mut q = lock(&self.inner.queue);
            if q.shutdown {
                return;
            }
            for (key, paragraph) in misses {
                if q.in_flight.contains(&key) {
                    q.add_waiter(key, session_id);
                    continue;
                }
                if q.queue.len() >= WORKER_QUEUE_CAP {
                    break;
                }
                q.in_flight.insert(key);
                q.add_waiter(key, session_id);
                q.queue.push_back(TranslationJob { key, paragraph });
                pushed_any = true;
            }
            if pushed_any {
                let desired = if q.queue.len() > 1 || q.in_flight.len() > 1 {
                    MAX_WORKER_THREADS
                } else {
                    1
                };
                while q.spawned_workers < desired && q.spawned_workers < MAX_WORKER_THREADS {
                    q.spawned_workers = q.spawned_workers.saturating_add(1);
                    need_spawn = need_spawn.saturating_add(1);
                }
            }
        }
        if need_spawn > 0 {
            let mut workers = lock(&self.workers);
            for offset in 0..need_spawn {
                let inner = Arc::clone(&self.inner);
                let name = format!("krill-think-tr-{}", workers.len().saturating_add(offset));
                if let Ok(handle) = thread::Builder::new()
                    .name(name)
                    .stack_size(WORKER_STACK_SIZE)
                    .spawn(move || worker_loop(&inner))
                {
                    workers.push(handle);
                } else {
                    let mut q = lock(&self.inner.queue);
                    q.spawned_workers = q.spawned_workers.saturating_sub(1);
                }
            }
        }
        if pushed_any {
            self.inner.queue_cv.notify_one();
        }
    }

    #[cfg(test)]
    pub fn configure_endpoint_for_test(&self, base_url: String, ssrf_policy: SsrfPolicy) {
        *lock(&self.inner.endpoint) = TranslatorEndpoint::Http {
            base_url,
            ssrf_policy,
        };
    }

    #[cfg(test)]
    pub fn set_circuit_cooldown_for_test(&self, cooldown: Duration) {
        let mut cb = lock(&self.inner.circuit);
        cb.cooldown = cooldown;
        cb.consecutive_failures = 0;
        cb.open_until = None;
    }

    #[cfg(test)]
    pub fn insert_cached_for_test(&self, paragraph: &str, translated: &str) {
        lock(&self.inner.cache).insert(cache_key(paragraph), translated.to_owned());
        self.inner.version.fetch_add(1, Ordering::Release);
    }

    #[cfg(test)]
    fn cache_stats_for_test(&self) -> (usize, usize) {
        let guard = lock(&self.inner.cache);
        (guard.len(), guard.total_bytes())
    }
}

fn streaming_trailing_eligible(paragraph: &str) -> bool {
    let char_len = paragraph.chars().count();
    if char_len >= STREAMING_LONG_MIN_CHARS {
        return true;
    }
    char_len >= STREAMING_PUNCT_MIN_CHARS
        && paragraph.trim_end().ends_with(['.', '?', '!', ':', ')'])
}

fn worker_loop(inner: &TranslatorInner) {
    loop {
        let job = {
            let mut q = lock(&inner.queue);
            while !q.shutdown && q.queue.is_empty() {
                q = inner
                    .queue_cv
                    .wait(q)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if q.shutdown {
                return;
            }
            q.queue.pop_front()
        };
        let Some(job) = job else {
            continue;
        };
        let mut guard = InFlightGuard {
            inner,
            key: job.key,
            waiters: Vec::new(),
            released: false,
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            translate_paragraph_via_http(inner, &job.paragraph)
        }));
        match outcome {
            Ok(Some(translated)) => {
                lock(&inner.cache).insert(job.key, translated);
                let new_version = inner
                    .version
                    .fetch_add(1, Ordering::Release)
                    .wrapping_add(1);
                let waiters = guard.release();
                if !waiters.is_empty() {
                    let mut completed = lock(&inner.completed_sessions);
                    if completed.len() >= MAX_COMPLETED_SESSIONS
                        && let Some(oldest_sid) = completed
                            .iter()
                            .min_by_key(|(_, ver)| **ver)
                            .map(|(sid, _)| *sid)
                    {
                        completed.remove(&oldest_sid);
                    }
                    for &sid in &waiters {
                        completed.insert(sid, new_version);
                    }
                }
                let wake = lock(&inner.wake_cb).clone();
                if let Some(cb) = wake {
                    if waiters.is_empty() {
                        cb(None);
                    } else {
                        for sid in waiters {
                            cb(Some(sid));
                        }
                    }
                }
            }
            Ok(None) => {
                let _ = guard.release();
            }
            Err(_) => {
                tracing::error!("thinking translation worker panicked; isolated");
                let _ = guard.release();
            }
        }
    }
}

fn translate_paragraph_via_http(inner: &TranslatorInner, paragraph: &str) -> Option<String> {
    if lock(&inner.circuit).is_open() {
        return None;
    }
    let (base_url, ssrf_policy) = match lock(&inner.endpoint).clone() {
        #[cfg(test)]
        TranslatorEndpoint::Disabled => return None,
        TranslatorEndpoint::Http {
            base_url,
            ssrf_policy,
        } => (base_url, ssrf_policy),
    };

    let (masked, saved_code) = mask_inline_code(paragraph);
    let chunks = split_for_query(masked.as_ref(), MAX_QUERY_SEGMENT_CHARS);
    let mut assembled = String::with_capacity(masked.len());

    for chunk in chunks {
        if lock(&inner.circuit).is_open() {
            return None;
        }
        let encoded_q = http_client::percent_encode(chunk);
        let url = format!("{base_url}?client=gtx&sl=auto&tl=ko&dt=t&q={encoded_q}");
        let req = HttpRequest::get(url)
            .with_header("User-Agent", "Krill/1.0")
            .with_header("Accept", "application/json")
            .with_timeout(HTTP_TIMEOUT)
            .with_max_response_bytes(MAX_HTTP_RESPONSE_BYTES)
            .with_ssrf_policy(ssrf_policy);

        match http_client::send(&req) {
            Ok(resp) if resp.is_success() => {
                let Some(piece) = parse_google_translate_response(&resp.body) else {
                    lock(&inner.circuit).record_failure();
                    tracing::debug!("thinking translation response parse failed");
                    return None;
                };
                lock(&inner.circuit).record_success();
                if !assembled.is_empty()
                    && !assembled.ends_with(char::is_whitespace)
                    && !piece.starts_with(char::is_whitespace)
                {
                    assembled.push(' ');
                }
                assembled.push_str(&piece);
            }
            Ok(resp) => {
                lock(&inner.circuit).record_failure();
                tracing::debug!(status = resp.status, "thinking translation HTTP error");
                return None;
            }
            Err(io_err) => {
                lock(&inner.circuit).record_failure();
                tracing::debug!(
                    kind = ?io_err.kind(),
                    "thinking translation HTTP request failed"
                );
                return None;
            }
        }
    }

    let mut restored = unmask_inline_code(&assembled, &saved_code);
    clamp_utf8_bytes(&mut restored, MAX_TRANSLATED_CHAT_TEXT);
    if restored.trim().is_empty() {
        None
    } else {
        Some(restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    struct MockTranslateServer {
        base_url: String,
        requests: Arc<AtomicUsize>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockTranslateServer {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, usize) -> (u16, String) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock");
            listener.set_nonblocking(true).ok();
            let addr = listener.local_addr().expect("local addr");
            let requests = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let req_clone = Arc::clone(&requests);
            let stop_clone = Arc::clone(&stop);
            let handler = Arc::new(handler);

            let handle = thread::spawn(move || {
                while !stop_clone.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).ok();
                            stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                            let mut buf = [0u8; 16384];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            let req_text =
                                String::from_utf8_lossy(buf.get(..n).unwrap_or_default());
                            let first_line = req_text.lines().next().unwrap_or_default();
                            let target = first_line.split_whitespace().nth(1).unwrap_or_default();
                            let query = target.split_once('?').map_or("", |(_, q)| q);
                            let q_param = http_client::parse_query_params(query)
                                .into_iter()
                                .find(|(k, _)| k == "q")
                                .map(|(_, v)| v)
                                .unwrap_or_default();
                            let count = req_clone.fetch_add(1, Ordering::SeqCst) + 1;
                            let (status, body) = handler(&q_param, count);
                            let reason = if status == 200 { "OK" } else { "ERR" };
                            let resp = format!(
                                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            stream.write_all(resp.as_bytes()).ok();
                            stream.flush().ok();
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                base_url: format!("http://{addr}/translate_a/single"),
                requests,
                stop,
                handle: Some(handle),
            }
        }

        fn request_count(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }
    }

    impl Drop for MockTranslateServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                handle.join().ok();
            }
        }
    }

    fn google_json_for(translated: &str) -> String {
        serde_json::json!([[[translated, "src", null, null, 10]], null, "en"]).to_string()
    }

    fn wait_for_version(translator: &ThinkingTranslator, target: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if translator.version() >= target {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        translator.version() >= target
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "krill-think-translate-{}-{}-{}",
            tag,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn needs_korean_translation_gates_hangul_short_code_and_urls() {
        // Already Korean -> false
        assert!(!needs_korean_translation(
            "먼저 레지스트리 구조를 살펴보고 캐시 정책을 결정합니다."
        ));
        // Korean with English inline code spans -> stripped backticks leave Korean -> false
        assert!(!needs_korean_translation(
            "지금 `crates/krilld/src/registry.rs`에서 `ThinkingTranslator`를 확인합니다."
        ));
        // Short token / path / number -> Latin < 12 -> false
        assert!(!needs_korean_translation("OK"));
        assert!(!needs_korean_translation("1234567890"));
        assert!(!needs_korean_translation("`crates/krilld/src/registry.rs`"));
        assert!(!needs_korean_translation(
            "See https://example.com/very/long/path/with/many/words now."
        ));
        // English prose -> true
        assert!(needs_korean_translation(
            "Let's inspect the daemon registry and check how bot state snapshots are constructed."
        ));
        // English prose with inline code -> true
        assert!(needs_korean_translation(
            "Check `registry.rs` to verify how `ChatPolled` handles reasoning blocks."
        ));
        // Mostly English with tiny Korean (< 15% Hangul) -> true
        assert!(needs_korean_translation(
            "확인: Let's carefully verify the paragraph splitting and caching logic in detail."
        ));
        // Mixed with >= 15% Hangul -> false
        assert!(!needs_korean_translation(
            "먼저 architecture와 cache policy를 검토합니다."
        ));
    }

    #[test]
    fn segment_splitter_preserves_exact_text_and_code_fences() {
        let input = "First paragraph line one.\nFirst paragraph line two.\n\n```rust\nfn main() {\n    println!(\"Leave code untouched\");\n}\n```\n\nSecond paragraph after code.\n\n~~~sh\necho \"hello world from shell\"\n~~~";
        let segments = split_segments(input);
        let reconstructed: String = segments
            .iter()
            .map(|seg| match *seg {
                TextSegment::Verbatim(s)
                | TextSegment::CodeFence(s)
                | TextSegment::Paragraph(s) => s,
            })
            .collect();
        assert_eq!(reconstructed, input);

        let code_count = segments
            .iter()
            .filter(|s| matches!(s, TextSegment::CodeFence(_)))
            .count();
        assert_eq!(code_count, 2);
        let paras: Vec<&str> = segments
            .iter()
            .filter_map(|s| match *s {
                TextSegment::Paragraph(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(
            paras,
            vec![
                "First paragraph line one.\nFirst paragraph line two.",
                "Second paragraph after code."
            ]
        );
    }

    #[test]
    fn unclosed_streaming_code_fence_stays_verbatim() {
        let input = "Let's inspect the code block carefully.\n\n```rust\nlet this_is_a_very_long_english_comment_inside_unclosed_code_fence = true;";
        let segments = split_segments(input);
        assert!(matches!(segments.last(), Some(TextSegment::CodeFence(_))));
        let paras: Vec<&str> = segments
            .iter()
            .filter_map(|s| match *s {
                TextSegment::Paragraph(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(paras, vec!["Let's inspect the code block carefully."]);
    }

    #[test]
    fn ui_prefs_persistence_seeding_and_normalization() {
        let dir = temp_dir("ui-prefs");
        // Seed from desktop settings.toml when ui_prefs.json absent.
        fs::write(dir.join("settings.toml"), "language = \"ko\"\n").unwrap();
        let seeded = load_or_seed_ui_prefs(Some(&dir));
        assert_eq!(seeded.language, "ko");
        assert!(seeded.translate_thinking);

        // Saving ui_prefs.json overrides desktop settings and persists atomically.
        let to_save = UiPrefs {
            language: "en-US".to_owned(),
            translate_thinking: false,
        };
        save_ui_prefs(&dir, &to_save).unwrap();
        let reloaded = load_or_seed_ui_prefs(Some(&dir));
        assert_eq!(reloaded.language, "en");
        assert!(!reloaded.translate_thinking);

        // Locale fallback helper.
        assert_eq!(
            language_from_locale_vars(Some("ko_KR.UTF-8"), None, Some("en_US.UTF-8")),
            "ko"
        );
        assert_eq!(
            language_from_locale_vars(None, None, Some("en_US.UTF-8")),
            ""
        );
        assert_eq!(
            language_from_locale_vars(None, Some("ko.UTF-8"), None),
            "ko"
        );
        assert_eq!(language_from_locale_vars(None, None, None), "");

        // RPC language validation.
        assert_eq!(parse_rpc_language("ko").unwrap(), "ko");
        assert_eq!(parse_rpc_language("KO-kr").unwrap(), "ko");
        assert_eq!(parse_rpc_language("en").unwrap(), "en");
        assert_eq!(parse_rpc_language("").unwrap(), "");
        assert_eq!(parse_rpc_language("system").unwrap(), "");
        assert!(parse_rpc_language("fr").is_err());
        assert!(parse_rpc_language("ko\n").is_err());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parse_google_translate_response_handles_valid_and_malformed_json() {
        let body = r#"[[["첫 번째 문장. ","First sentence. ",null,null,10],["두 번째 문장.","Second sentence.",null,null,10],[null,null,null,"cheot beonjjae"]],null,"en"]"#.as_bytes();
        assert_eq!(
            parse_google_translate_response(body).as_deref(),
            Some("첫 번째 문장. 두 번째 문장.")
        );
        assert_eq!(parse_google_translate_response(b"{not-json"), None);
        assert_eq!(parse_google_translate_response(b"[]"), None);
        assert_eq!(parse_google_translate_response(b"[[]]"), None);
        assert_eq!(parse_google_translate_response(b"[[[\"   \"]]]"), None);
    }

    #[test]
    fn split_for_query_splits_oversized_paragraphs_safely() {
        let sentence = "This is a moderately long English reasoning sentence for splitting tests. ";
        let long_para = sentence.repeat(40); // ~2,960 chars > 1,800
        let chunks = split_for_query(&long_para, MAX_QUERY_SEGMENT_CHARS);
        assert!(chunks.len() >= 2);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= MAX_QUERY_SEGMENT_CHARS);
        }
        assert_eq!(chunks.concat(), long_para);
    }

    #[test]
    fn lru_cache_enforces_entry_and_byte_caps() {
        let mut cache = BoundedLruCache::new(3, 1024);
        let k1 = cache_key("one");
        let k2 = cache_key("two");
        let k3 = cache_key("three");
        let k4 = cache_key("four");
        cache.insert(k1, "하나".to_owned());
        cache.insert(k2, "둘".to_owned());
        cache.insert(k3, "셋".to_owned());
        // Touch k1 so k2 becomes least-recently-used.
        assert_eq!(cache.get(&k1).as_deref(), Some("하나"));
        cache.insert(k4, "넷".to_owned());
        assert_eq!(cache.len(), 3);
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k3).is_some());
        assert!(cache.get(&k4).is_some());

        // Byte cap enforcement.
        let mut byte_cache = BoundedLruCache::new(512, 200);
        byte_cache.insert(k1, "a".repeat(80)); // 80 + 64 = 144 <= 200
        assert_eq!(byte_cache.len(), 1);
        byte_cache.insert(k2, "b".repeat(80)); // evicts k1 to stay <= 200
        assert_eq!(byte_cache.len(), 1);
        assert!(byte_cache.total_bytes() <= 200);
        assert!(byte_cache.get(&k1).is_none());
        assert!(byte_cache.get(&k2).is_some());
    }

    #[test]
    fn async_translation_preserves_code_fences_inline_code_and_wakes_session() {
        let server =
            MockTranslateServer::start(|q, _| (200, google_json_for(&format!("[한국어] {q}"))));
        let dir = temp_dir("async-ok");
        let translator = ThinkingTranslator::with_http_endpoint(
            Some(dir.clone()),
            server.base_url.clone(),
            SsrfPolicy::AllowLoopback,
        );
        translator
            .set_ui_prefs(UiPrefs {
                language: "ko".to_owned(),
                translate_thinking: true,
            })
            .unwrap();

        let woken = Arc::new(Mutex::new(Vec::<Option<SessionId>>::new()));
        let woken_clone = Arc::clone(&woken);
        translator.set_wake_callback(Arc::new(move |sid| {
            lock(&woken_clone).push(sid);
        }));

        let input = "Let's check `registry.rs` to understand how polling works.\n\n```rust\nlet untouched = \"keep English code\";\n```\n\n이미 한국어로 작성된 문단입니다.";
        let v_before = translator.version();
        // First call is non-blocking cache miss -> returns None and enqueues only the English prose paragraph.
        assert_eq!(
            translator.translate_or_enqueue_for_session(Some(SessionId(42)), input, false),
            None
        );
        assert!(
            wait_for_version(&translator, v_before + 1, Duration::from_secs(2)),
            "background worker should finish and bump version"
        );
        // Only 1 HTTP request: code fence and Korean paragraph were skipped!
        assert_eq!(server.request_count(), 1);
        assert!(lock(&woken).contains(&Some(SessionId(42))));

        // Second call hits LRU cache immediately with 0 additional HTTP calls.
        let translated = translator
            .translate_or_enqueue_for_session(Some(SessionId(42)), input, false)
            .expect("cached translation");
        assert_eq!(server.request_count(), 1);
        assert!(translated.contains("[한국어]"), "{translated}");
        assert!(translated.contains("`registry.rs`"), "{translated}");
        assert!(
            translated.contains("```rust\nlet untouched = \"keep English code\";\n```"),
            "{translated}"
        );
        assert!(
            translated.contains("이미 한국어로 작성된 문단입니다."),
            "{translated}"
        );

        // Cache stats stay bounded.
        let (entries, bytes) = translator.cache_stats_for_test();
        assert_eq!(entries, 1);
        assert!(bytes < MAX_CACHE_BYTES);

        // Disabling translate_thinking or switching to English immediately yields None.
        translator
            .set_ui_prefs(UiPrefs {
                language: "ko".to_owned(),
                translate_thinking: false,
            })
            .unwrap();
        assert_eq!(translator.translate_or_enqueue(input, false), None);

        translator
            .set_ui_prefs(UiPrefs {
                language: "en".to_owned(),
                translate_thinking: true,
            })
            .unwrap();
        assert_eq!(translator.translate_or_enqueue(input, false), None);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn streaming_eligibility_waits_for_boundary_or_length_and_deduplicates() {
        let server =
            MockTranslateServer::start(|q, _| (200, google_json_for(&format!("[번역] {q}"))));
        let translator = ThinkingTranslator::with_http_endpoint(
            None,
            server.base_url.clone(),
            SsrfPolicy::AllowLoopback,
        );
        translator
            .set_ui_prefs(UiPrefs {
                language: "ko".to_owned(),
                translate_thinking: true,
            })
            .unwrap();

        // Short streaming fragment (< 48 chars) -> NOT enqueued yet.
        assert_eq!(
            translator.translate_or_enqueue("Checking daemon state now", true),
            None
        );
        thread::sleep(Duration::from_millis(30));
        assert_eq!(server.request_count(), 0);

        // >= 48 chars WITHOUT terminal punctuation (< 160 chars) -> still NOT enqueued.
        let mid_no_punct = "Checking the daemon registry state and verifying how streaming works";
        assert!(mid_no_punct.chars().count() >= 48 && mid_no_punct.chars().count() < 160);
        assert_eq!(translator.translate_or_enqueue(mid_no_punct, true), None);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(server.request_count(), 0);

        // >= 48 chars WITH terminal punctuation -> enqueued! Call twice rapidly -> deduplicated to 1 HTTP call.
        let with_punct = "Checking the daemon registry state and verifying how streaming works.";
        let v0 = translator.version();
        assert_eq!(translator.translate_or_enqueue(with_punct, true), None);
        assert_eq!(translator.translate_or_enqueue(with_punct, true), None);
        assert!(wait_for_version(
            &translator,
            v0 + 1,
            Duration::from_secs(2)
        ));
        assert_eq!(server.request_count(), 1);
        let hit = translator
            .translate_or_enqueue(with_punct, true)
            .expect("translated streaming paragraph");
        assert!(hit.starts_with("[번역]"));

        // >= 160 chars WITHOUT punctuation -> eligible immediately!
        let long_no_punct = "Analyzing the synchronization boundary between the structured streaming engine and the mobile change feed while making sure every single invariant holds without any blocking calls anywhere";
        assert!(long_no_punct.chars().count() >= 160);
        let v1 = translator.version();
        assert_eq!(translator.translate_or_enqueue(long_no_punct, true), None);
        assert!(wait_for_version(
            &translator,
            v1 + 1,
            Duration::from_secs(2)
        ));
        assert_eq!(server.request_count(), 2);

        // Completed paragraph before `\n\n` is eligible even if < 48 chars!
        let multi = "Inspecting files now.\n\nStill typing";
        let v2 = translator.version();
        assert_eq!(translator.translate_or_enqueue(multi, true), None);
        assert!(wait_for_version(
            &translator,
            v2 + 1,
            Duration::from_secs(2)
        ));
        let partial = translator
            .translate_or_enqueue(multi, true)
            .expect("first completed paragraph translated while trailing remains raw");
        assert!(partial.starts_with("[번역] Inspecting files now.\n\nStill typing"));
    }

    #[test]
    fn circuit_breaker_opens_after_three_failures_and_recovers_after_cooldown() {
        let fail_mode = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let fail_clone = Arc::clone(&fail_mode);
        let server = MockTranslateServer::start(move |q, _| {
            if fail_clone.load(Ordering::Acquire) {
                (429, "rate limited".to_owned())
            } else {
                (200, google_json_for(&format!("[복구] {q}")))
            }
        });
        let translator = ThinkingTranslator::with_http_endpoint(
            None,
            server.base_url.clone(),
            SsrfPolicy::AllowLoopback,
        );
        translator
            .set_ui_prefs(UiPrefs {
                language: "ko".to_owned(),
                translate_thinking: true,
            })
            .unwrap();
        translator.set_circuit_cooldown_for_test(Duration::from_millis(80));

        // Trigger 3 consecutive failures -> circuit opens.
        for i in 0..3 {
            let p = format!("Failure test paragraph number {i} with enough Latin letters.");
            assert_eq!(translator.translate_or_enqueue(&p, false), None);
            let deadline = Instant::now() + Duration::from_secs(2);
            while server.request_count() < i + 1 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(server.request_count(), 3);
        // Wait briefly for the 3rd worker response to record the failure.
        let deadline = Instant::now() + Duration::from_secs(1);
        while !lock(&translator.inner.circuit).is_open() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(lock(&translator.inner.circuit).is_open());

        // While circuit is open, additional paragraphs MUST NOT hit the server.
        assert_eq!(
            translator.translate_or_enqueue(
                "This paragraph must be skipped while the circuit breaker is open.",
                false,
            ),
            None
        );
        thread::sleep(Duration::from_millis(30));
        assert_eq!(server.request_count(), 3);

        // After cooldown expires and backend recovers, translation succeeds again!
        fail_mode.store(false, Ordering::Release);
        thread::sleep(Duration::from_millis(90));
        let v_before = translator.version();
        let recovery_p = "Now the backend has recovered and this paragraph translates cleanly.";
        assert_eq!(translator.translate_or_enqueue(recovery_p, false), None);
        assert!(wait_for_version(
            &translator,
            v_before + 1,
            Duration::from_secs(2)
        ));
        let res = translator
            .translate_or_enqueue(recovery_p, false)
            .expect("translated after circuit recovery");
        assert!(res.starts_with("[복구]"));
    }

    #[test]
    fn korean_thinking_directive_preserves_prefix_and_strip_launch_preamble() {
        let bot = krill_proto::bots::BotConfig::new(
            krill_proto::bots::BotId::new("bot-ko").unwrap(),
            "크릴",
            "claude",
            1_000,
        )
        .unwrap();
        let mut preamble = krill_proto::bots::build_session_preamble(
            &bot,
            Some("Helpful assistant"),
            Some("- 2026-12-27: fact"),
            None,
            None,
            true,
        );
        append_korean_thinking_directive(&mut preamble);
        // Idempotent on second call.
        let once = preamble.clone();
        append_korean_thinking_directive(&mut preamble);
        assert_eq!(preamble, once);

        assert!(preamble.starts_with("You are 크릴, a bot that runs in Krill."));
        assert!(preamble.contains(KOREAN_THINKING_DIRECTIVE));
        assert_eq!(
            krill_proto::bots::strip_launch_preamble(&preamble),
            Some("")
        );
        let with_user = format!("{preamble}\n\n---\n\n오늘 배포 상태 확인해 줘");
        assert_eq!(
            krill_proto::bots::strip_launch_preamble(&with_user),
            Some("오늘 배포 상태 확인해 줘")
        );
    }

    #[test]
    fn translate_cached_only_never_enqueues_and_session_translation_version_advances() {
        let server =
            MockTranslateServer::start(|q, _| (200, google_json_for(&format!("[번역] {q}"))));
        let translator = ThinkingTranslator::with_http_endpoint(
            None,
            server.base_url.clone(),
            SsrfPolicy::AllowLoopback,
        );
        translator
            .set_ui_prefs(UiPrefs {
                language: "ko".to_owned(),
                translate_thinking: true,
            })
            .unwrap();

        let sid = SessionId(4242);
        let text = "Inspecting the feed subscription state before emitting a translation patch.";
        assert_eq!(translator.session_translation_version(sid), 0);
        // Pure cache lookup must NOT enqueue an HTTP translation request on miss.
        assert_eq!(translator.translate_cached_only(text), None);
        assert_eq!(server.request_count(), 0);

        // Session-aware enqueue runs in background and bumps both version() and session_translation_version().
        let v_before = translator.version();
        assert_eq!(
            translator.translate_or_enqueue_for_session(Some(sid), text, false),
            None
        );
        assert!(wait_for_version(
            &translator,
            v_before + 1,
            Duration::from_secs(2)
        ));
        assert!(translator.session_translation_version(sid) > v_before);
        let hit = translator
            .translate_cached_only(text)
            .expect("translate_cached_only must hit LRU cache once worker completes");
        assert!(hit.starts_with("[번역]"));
    }
}
