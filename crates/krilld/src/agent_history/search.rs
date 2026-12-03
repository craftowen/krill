//! Bounded, fast streaming global full-text search across stored agent transcripts
//! (`claude`, `codex`, `agy`, `opencode`, `pi`) and bot chat logs (`<state_dir>/bots/chat-logs/`).
//!
//! Designed for sub-second latency and strict memory bounds:
//! - Streams files line-by-line under strict file/node/byte/time caps (never loads unbounded transcripts).
//! - Supports case-insensitive multi-term matching with optional `agent`, `cwd_prefix`,
//!   `since_unix_ms`, and `limit` (default 30, max 100) filters.
//! - Extracts clean single-line context snippets with exact UTF-8 byte match ranges.
//! - Deduplicates by `(agent, session_id)` keeping the highest-scoring (then newest) hit.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::Path;
use std::time::{Duration, Instant, UNIX_EPOCH};

use krill_proto::agent_history::{
    VaultAgent, is_claude_mem_cwd, is_claude_mem_project_dir, path_inside_or_equal,
};
use krill_proto::control::{
    DEFAULT_SESSION_SEARCH_LIMIT, MAX_AGENT_TEXT, MAX_SESSION_SEARCH_LIMIT,
    MAX_SESSION_SEARCH_MATCH_RANGES, SessionSearchHit, SessionSearchMatchRange,
};
use serde_json::Value;

use super::vault::VaultRoots;

const SNIPPET_MAX_CHARS: usize = 180;
const TITLE_MAX_CHARS: usize = 120;
const MAX_MESSAGES_PER_DOC: usize = 128;
const MAX_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_SEARCH_RESPONSE_BYTES: usize = 768 * 1024;

/// Strict I/O and latency caps enforced during a single global session search.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionSearchCaps {
    pub nodes: usize,
    pub total_bytes: usize,
    pub file_bytes: usize,
    pub scan_duration: Duration,
}

impl Default for SessionSearchCaps {
    fn default() -> Self {
        Self {
            nodes: 20_000,
            total_bytes: 32 * 1024 * 1024,
            file_bytes: 512 * 1024,
            scan_duration: Duration::from_millis(1_500),
        }
    }
}

/// Parameters for global past-session full-text search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SessionSearchParams {
    pub query: String,
    pub agent: Option<String>,
    pub cwd_prefix: Option<String>,
    pub since_unix_ms: Option<u64>,
    pub limit: Option<u16>,
}

/// Runs a bounded streaming search across all configured local agent roots and bot chat logs.
pub(crate) fn search(
    state_dir: Option<&Path>,
    params: &SessionSearchParams,
) -> Vec<SessionSearchHit> {
    let roots = super::vault::collect_roots(state_dir);
    let bot_chat_logs = state_dir.map(|dir| dir.join("bots").join("chat-logs"));
    search_in(
        &roots,
        bot_chat_logs.as_deref(),
        params,
        SessionSearchCaps::default(),
    )
}

/// Runs a bounded streaming search against explicit roots and caps (ideal for isolated tests).
pub(crate) fn search_in(
    roots: &VaultRoots,
    bot_chat_logs_dir: Option<&Path>,
    params: &SessionSearchParams,
    caps: SessionSearchCaps,
) -> Vec<SessionSearchHit> {
    let allowed_agents = parse_agent_filter(params.agent.as_deref());
    if params
        .agent
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty())
        && allowed_agents.is_empty()
    {
        return Vec::new();
    }
    let cwd_prefix = params
        .cwd_prefix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let limit = clamp_limit(params.limit);
    let terms = tokenize_query(&params.query);
    let phrase = normalize_ws_lower(&params.query);

    let mut runner = SearchRunner {
        terms,
        phrase,
        cwd_prefix,
        since_unix_ms: params.since_unix_ms,
        caps,
        nodes: 0,
        bytes: 0,
        start: Instant::now(),
        hits: BTreeMap::new(),
    };

    let want = |agent: &str| allowed_agents.is_empty() || allowed_agents.contains(agent);

    if want("claude") {
        for root in &roots.claude {
            runner.scan_claude(root);
        }
    }
    if want("codex") {
        for root in &roots.codex {
            runner.scan_codex(root);
        }
    }
    if want("agy") {
        for root in &roots.agy {
            runner.scan_agy(root);
        }
    }
    if want("opencode") {
        for root in &roots.opencode {
            runner.scan_opencode(root);
        }
    }
    if want("pi") {
        for root in &roots.pi {
            runner.scan_pi(root);
        }
    }
    if want("bot")
        && let Some(dir) = bot_chat_logs_dir
    {
        runner.scan_bot_chat_logs(dir);
    }

    let mut results: Vec<SessionSearchHit> = runner.hits.into_values().collect();
    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    results.truncate(limit);

    // Enforce cumulative wire budget well below IPC `MAX_FRAME` (1 MiB).
    let mut used = 0usize;
    let mut bounded = Vec::with_capacity(results.len());
    for hit in results {
        let cost = estimate_hit_bytes(&hit);
        if used.saturating_add(cost) > MAX_SEARCH_RESPONSE_BYTES {
            break;
        }
        used = used.saturating_add(cost);
        bounded.push(hit);
    }
    bounded
}

fn clamp_limit(limit: Option<u16>) -> usize {
    match limit {
        Some(0) | None => usize::from(DEFAULT_SESSION_SEARCH_LIMIT),
        Some(n) => usize::from(n).clamp(1, MAX_SESSION_SEARCH_LIMIT),
    }
}

/// Normalizes an optional agent filter string (single or comma-separated) into canonical IDs
/// (`"claude"`, `"codex"`, `"agy"`, `"opencode"`, `"pi"`, `"bot"`).
pub(crate) fn parse_agent_filter(raw: Option<&str>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(raw) = raw else {
        return out;
    };
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(vault_agent) = VaultAgent::parse(part) {
            out.insert(vault_agent.profile().to_owned());
        } else if part.eq_ignore_ascii_case("bot") || part.eq_ignore_ascii_case("bots") {
            out.insert("bot".to_owned());
        }
    }
    out
}

fn tokenize_query(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for raw in query.split_whitespace() {
        let lower = raw.to_lowercase();
        if !lower.is_empty() && !terms.contains(&lower) {
            terms.push(lower);
        }
    }
    terms
}

fn normalize_ws_lower(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn estimate_hit_bytes(hit: &SessionSearchHit) -> usize {
    hit.agent.len()
        + hit.session_id.len()
        + hit.cwd.len()
        + hit.title.len()
        + hit.snippet.len()
        + hit.role.len()
        + hit.resume_command.len()
        + hit.match_ranges.len().saturating_mul(10)
        + 64
}

fn clamp_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_owned()
}

fn collapse_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(512));
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let single = collapse_single_line(text);
    if single.chars().count() <= max_chars {
        return single;
    }
    let prefix: String = single.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

/// Finds all case-insensitive non-overlapping UTF-8 byte ranges in `text` matching any of `terms`.
///
/// Maps each lowercase char back to its exact byte span in the original `text` so multi-byte
/// UTF-8 / Unicode case folding never yields an invalid byte boundary.
fn find_match_ranges(text: &str, terms: &[String]) -> Vec<SessionSearchMatchRange> {
    if text.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    let mut lower = String::with_capacity(text.len());
    // Maps each byte index in `lower` to `(orig_start, orig_end)` in `text`.
    let mut orig_spans: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start.saturating_add(ch.len_utf8());
        for lc in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            let encoded = lc.encode_utf8(&mut buf);
            lower.push_str(encoded);
            for _ in 0..encoded.len() {
                orig_spans.push((orig_start, orig_end));
            }
        }
    }

    let mut raw_ranges: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        if term.is_empty() {
            continue;
        }
        let mut from = 0usize;
        while let Some(hay) = lower.get(from..) {
            let Some(rel) = hay.find(term.as_str()) else {
                break;
            };
            let start_lo = from.saturating_add(rel);
            let end_lo = start_lo.saturating_add(term.len());
            if let (Some(&(orig_s, _)), Some(&(_, orig_e))) = (
                orig_spans.get(start_lo),
                end_lo.checked_sub(1).and_then(|i| orig_spans.get(i)),
            ) && orig_s < orig_e
                && text.is_char_boundary(orig_s)
                && text.is_char_boundary(orig_e)
            {
                raw_ranges.push((orig_s, orig_e));
            }
            // Advance past this match by at least one char.
            let step = hay
                .get(rel..)
                .and_then(|s| s.chars().next())
                .map_or(1, char::len_utf8);
            from = start_lo.saturating_add(step);
        }
    }

    raw_ranges.sort_by_key(|&(s, e)| (s, e));
    let mut merged: Vec<SessionSearchMatchRange> = Vec::new();
    for (s, e) in raw_ranges {
        if let Some(last) = merged.last_mut() {
            let last_end = usize::try_from(last.end).unwrap_or(usize::MAX);
            if s <= last_end {
                let next_end = e.max(last_end);
                last.end = u32::try_from(next_end).unwrap_or(u32::MAX);
                continue;
            }
        }
        if merged.len() >= MAX_SESSION_SEARCH_MATCH_RANGES {
            break;
        }
        merged.push(SessionSearchMatchRange {
            start: u32::try_from(s).unwrap_or(u32::MAX),
            end: u32::try_from(e).unwrap_or(u32::MAX),
        });
    }
    merged
}

/// Extracts a clean single-line context window centered on the first matched term and computes
/// exact byte match ranges within the extracted snippet.
fn extract_snippet_with_ranges(
    raw_text: &str,
    terms: &[String],
) -> (String, Vec<SessionSearchMatchRange>) {
    let single = collapse_single_line(raw_text);
    if single.is_empty() {
        return (String::new(), Vec::new());
    }
    let char_count = single.chars().count();
    let snippet = if char_count <= SNIPPET_MAX_CHARS {
        single
    } else {
        let initial_ranges = find_match_ranges(&single, terms);
        let focus_byte = initial_ranges
            .first()
            .and_then(|r| usize::try_from(r.start).ok())
            .unwrap_or(0);
        let focus_char = single
            .get(..focus_byte)
            .map_or(0, |prefix| prefix.chars().count());
        let half = SNIPPET_MAX_CHARS / 2;
        let start_char = focus_char.saturating_sub(half);
        let max_start = char_count.saturating_sub(SNIPPET_MAX_CHARS);
        let start_char = start_char.min(max_start);
        let end_char = (start_char + SNIPPET_MAX_CHARS).min(char_count);

        let window: String = single
            .chars()
            .skip(start_char)
            .take(end_char.saturating_sub(start_char))
            .collect();
        let mut out = String::with_capacity(window.len() + 8);
        if start_char > 0 {
            out.push('…');
        }
        out.push_str(window.trim());
        if end_char < char_count {
            out.push('…');
        }
        out
    };
    let clamped = clamp_utf8(&snippet, MAX_AGENT_TEXT);
    let ranges = find_match_ranges(&clamped, terms);
    (clamped, ranges)
}

#[derive(Debug, Default)]
struct ParsedDoc {
    agent: String,
    session_id: String,
    cwd: String,
    title: String,
    updated_at_ms: u64,
    messages: Vec<(String, String)>,
}

impl ParsedDoc {
    fn push_message(&mut self, role: &str, text: &str) {
        if self.messages.len() >= MAX_MESSAGES_PER_DOC {
            return;
        }
        let cleaned = collapse_single_line(text);
        if cleaned.is_empty() {
            return;
        }
        let clamped = clamp_utf8(&cleaned, MAX_MESSAGE_BYTES);
        if self.title.is_empty() && role == "user" {
            self.title = truncate_chars(&clamped, TITLE_MAX_CHARS);
        }
        self.messages.push((role.to_owned(), clamped));
    }
}

struct SearchRunner {
    terms: Vec<String>,
    phrase: String,
    cwd_prefix: Option<String>,
    since_unix_ms: Option<u64>,
    caps: SessionSearchCaps,
    nodes: usize,
    bytes: usize,
    start: Instant,
    hits: BTreeMap<(String, String), SessionSearchHit>,
}

impl SearchRunner {
    fn exhausted(&self) -> bool {
        self.nodes >= self.caps.nodes
            || self.bytes >= self.caps.total_bytes
            || self.start.elapsed() >= self.caps.scan_duration
    }

    fn record_doc(&mut self, doc: &ParsedDoc) {
        if doc.session_id.is_empty() || doc.agent.is_empty() {
            return;
        }
        if let Some(since_ms) = self.since_unix_ms
            && doc.updated_at_ms < since_ms
        {
            return;
        }
        if let Some(prefix) = &self.cwd_prefix
            && (doc.cwd.is_empty() || !path_inside_or_equal(&doc.cwd, prefix))
        {
            return;
        }

        let title = if doc.title.is_empty() {
            doc.messages
                .first()
                .map(|(_, t)| truncate_chars(t, TITLE_MAX_CHARS))
                .unwrap_or_default()
        } else {
            truncate_chars(&doc.title, TITLE_MAX_CHARS)
        };

        let (score, role, snippet, match_ranges) = if self.terms.is_empty() {
            let (role, text) = doc.messages.last().map_or_else(
                || (String::new(), title.as_str()),
                |(r, t)| (r.clone(), t.as_str()),
            );
            let (snip, ranges) = extract_snippet_with_ranges(text, &[]);
            (1u32, role, snip, ranges)
        } else {
            let title_lower = title.to_lowercase();
            let cwd_lower = doc.cwd.to_lowercase();
            let id_lower = doc.session_id.to_lowercase();

            // Track which terms appear anywhere in the session and find the best snippet candidate.
            let mut matched_terms = vec![false; self.terms.len()];
            let mut title_hits = 0u32;
            let mut meta_hits = 0u32;
            for (idx, term) in self.terms.iter().enumerate() {
                if title_lower.contains(term.as_str()) {
                    if let Some(slot) = matched_terms.get_mut(idx) {
                        *slot = true;
                    }
                    title_hits = title_hits.saturating_add(1);
                }
                if cwd_lower.contains(term.as_str()) || id_lower.contains(term.as_str()) {
                    if let Some(slot) = matched_terms.get_mut(idx) {
                        *slot = true;
                    }
                    meta_hits = meta_hits.saturating_add(1);
                }
            }

            let mut best_msg: Option<(u32, &str, &str)> = None;
            let mut total_msg_term_hits = 0u32;
            for (role, text) in &doc.messages {
                let lower = text.to_lowercase();
                let mut msg_terms = 0u32;
                for (idx, term) in self.terms.iter().enumerate() {
                    if lower.contains(term.as_str()) {
                        if let Some(slot) = matched_terms.get_mut(idx) {
                            *slot = true;
                        }
                        msg_terms = msg_terms.saturating_add(1);
                    }
                }
                if msg_terms > 0 {
                    total_msg_term_hits = total_msg_term_hits.saturating_add(msg_terms);
                    let phrase_bonus =
                        if self.terms.len() > 1 && lower.contains(self.phrase.as_str()) {
                            40
                        } else {
                            0
                        };
                    let msg_score = msg_terms.saturating_mul(25).saturating_add(phrase_bonus);
                    let better = best_msg.is_none_or(|(best_s, _, _)| msg_score >= best_s);
                    if better {
                        best_msg = Some((msg_score, role.as_str(), text.as_str()));
                    }
                }
            }

            // Multi-term AND semantics: every query term must match somewhere in the session.
            if !matched_terms.iter().all(|&m| m) {
                return;
            }

            let title_phrase_bonus =
                if self.terms.len() > 1 && title_lower.contains(self.phrase.as_str()) {
                    60
                } else {
                    0
                };
            let best_msg_score = best_msg.map_or(0, |(s, _, _)| s);
            let score = title_hits
                .saturating_mul(40)
                .saturating_add(title_phrase_bonus)
                .saturating_add(meta_hits.saturating_mul(15))
                .saturating_add(best_msg_score)
                .saturating_add(total_msg_term_hits.min(10).saturating_mul(5))
                .max(1);

            let (role, source_text) = if let Some((_, r, t)) = best_msg {
                (r.to_owned(), t)
            } else if title_hits > 0 {
                ("title".to_owned(), title.as_str())
            } else {
                ("path".to_owned(), doc.cwd.as_str())
            };
            let (snip, ranges) = extract_snippet_with_ranges(source_text, &self.terms);
            (score, role, snip, ranges)
        };

        let resume_command = VaultAgent::parse(&doc.agent)
            .map(|a| a.resume_command(&doc.session_id))
            .unwrap_or_default();

        let hit = SessionSearchHit {
            agent: clamp_utf8(&doc.agent, MAX_AGENT_TEXT),
            session_id: clamp_utf8(&doc.session_id, MAX_AGENT_TEXT),
            cwd: clamp_utf8(&doc.cwd, MAX_AGENT_TEXT),
            title: clamp_utf8(&title, MAX_AGENT_TEXT),
            snippet,
            role: clamp_utf8(&role, MAX_AGENT_TEXT),
            match_ranges,
            updated_at_ms: doc.updated_at_ms,
            score,
            resume_command: clamp_utf8(&resume_command, MAX_AGENT_TEXT),
        };

        // Deduplicate by `(agent, session_id)` keeping best hit (higher score, then newer).
        let key = (hit.agent.clone(), hit.session_id.clone());
        let replace = self.hits.get(&key).is_none_or(|prev| {
            hit.score > prev.score
                || (hit.score == prev.score && hit.updated_at_ms > prev.updated_at_ms)
        });
        if replace {
            self.hits.insert(key, hit);
        }
    }

    fn read_jsonl_stream(&mut self, path: &Path, mut on_line: impl FnMut(&[u8])) -> Option<u64> {
        if self.exhausted() {
            return None;
        }
        let file = File::open(path).ok()?;
        let mtime_ms = file
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let remaining_total = self.caps.total_bytes.saturating_sub(self.bytes);
        let per_file = self.caps.file_bytes.min(remaining_total);
        if per_file == 0 {
            return None;
        }
        let limit = u64::try_from(per_file).unwrap_or(u64::MAX);
        let mut reader = BufReader::with_capacity(8192, file.take(limit));
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    on_line(&line);
                }
            }
        }
        let consumed = limit.saturating_sub(reader.get_ref().limit());
        self.bytes = self
            .bytes
            .saturating_add(usize::try_from(consumed).unwrap_or(usize::MAX));
        Some(mtime_ms)
    }

    fn walk_jsonl(
        &mut self,
        root: &Path,
        max_depth: usize,
        mut on_file: impl FnMut(&mut Self, &Path),
    ) {
        self.walk_jsonl_inner(root, max_depth, &mut on_file);
    }

    fn walk_jsonl_inner(
        &mut self,
        dir_path: &Path,
        depth: usize,
        on_file: &mut impl FnMut(&mut Self, &Path),
    ) {
        if depth == 0 || self.exhausted() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir_path) else {
            return;
        };
        for item in entries {
            if self.exhausted() {
                break;
            }
            self.nodes = self.nodes.saturating_add(1);
            let Ok(item) = item else {
                continue;
            };
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = item.path();
            if ft.is_dir() {
                let name = item.file_name();
                let name_str = name.to_string_lossy();
                if name_str == "subagents" || is_claude_mem_project_dir(&name_str) {
                    continue;
                }
                self.walk_jsonl_inner(&path, depth.saturating_sub(1), on_file);
            } else if ft.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
                on_file(self, &path);
            }
        }
    }

    fn scan_claude(&mut self, root: &Path) {
        let projects = root.join("projects");
        self.walk_jsonl(&projects, 2, |this, path| {
            let mut doc = ParsedDoc {
                agent: "claude".to_owned(),
                ..ParsedDoc::default()
            };
            let mut excluded = false;
            let Some(mtime_ms) = this.read_jsonl_stream(path, |line| {
                if excluded {
                    return;
                }
                let Ok(val) = serde_json::from_slice::<Value>(line) else {
                    return;
                };
                if val.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                    return;
                }
                if doc.session_id.is_empty()
                    && let Some(id) = val.get("sessionId").and_then(Value::as_str)
                {
                    id.clone_into(&mut doc.session_id);
                }
                if doc.cwd.is_empty()
                    && let Some(cwd) = val.get("cwd").and_then(Value::as_str)
                {
                    if is_claude_mem_cwd(cwd) {
                        excluded = true;
                        return;
                    }
                    cwd.clone_into(&mut doc.cwd);
                }
                if let Some(ts) = parse_timestamp_ms(val.get("timestamp")) {
                    doc.updated_at_ms = doc.updated_at_ms.max(ts);
                }
                if let Some(summary) = val.get("summary").and_then(Value::as_str)
                    && !summary.trim().is_empty()
                {
                    summary.trim().clone_into(&mut doc.title);
                }
                if let Some(msg) = val.get("message") {
                    let role = msg
                        .get("role")
                        .and_then(Value::as_str)
                        .or_else(|| val.get("type").and_then(Value::as_str))
                        .unwrap_or("message");
                    if let Some(text) = extract_json_text(msg.get("content")) {
                        doc.push_message(role, &text);
                    }
                }
            }) else {
                return;
            };
            if excluded {
                return;
            }
            if doc.session_id.is_empty()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                stem.clone_into(&mut doc.session_id);
            }
            if doc.updated_at_ms == 0 {
                doc.updated_at_ms = mtime_ms;
            }
            this.record_doc(&doc);
        });
    }

    fn scan_codex(&mut self, root: &Path) {
        let sessions = root.join("sessions");
        self.walk_jsonl(&sessions, 4, |this, path| {
            let is_rollout = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("rollout-"));
            if !is_rollout {
                return;
            }
            let mut doc = ParsedDoc {
                agent: "codex".to_owned(),
                ..ParsedDoc::default()
            };
            let mut is_subagent = false;
            let Some(mtime_ms) = this.read_jsonl_stream(path, |line| {
                if is_subagent {
                    return;
                }
                let Ok(val) = serde_json::from_slice::<Value>(line) else {
                    return;
                };
                if let Some(ts) = parse_timestamp_ms(val.get("timestamp")) {
                    doc.updated_at_ms = doc.updated_at_ms.max(ts);
                }
                match val.get("type").and_then(Value::as_str) {
                    Some("session_meta") => {
                        if let Some(payload) = val.get("payload") {
                            if payload
                                .get("source")
                                .and_then(Value::as_object)
                                .is_some_and(|s| s.contains_key("subagent"))
                            {
                                is_subagent = true;
                                return;
                            }
                            if doc.session_id.is_empty()
                                && let Some(id) = payload.get("id").and_then(Value::as_str)
                            {
                                id.clone_into(&mut doc.session_id);
                            }
                            if doc.cwd.is_empty()
                                && let Some(cwd) = payload.get("cwd").and_then(Value::as_str)
                            {
                                cwd.clone_into(&mut doc.cwd);
                            }
                        }
                    }
                    Some("response_item") => {
                        if let Some(payload) = val.get("payload")
                            && payload.get("type").and_then(Value::as_str) == Some("message")
                        {
                            let role = payload
                                .get("role")
                                .and_then(Value::as_str)
                                .unwrap_or("assistant");
                            if let Some(text) = extract_json_text(payload.get("content")) {
                                doc.push_message(role, &text);
                            }
                        }
                    }
                    Some("event_msg") => {
                        if let Some(payload) = val.get("payload") {
                            let ev_type = payload.get("type").and_then(Value::as_str);
                            let role = match ev_type {
                                Some("user_message") => Some("user"),
                                Some("agent_message") => Some("assistant"),
                                _ => None,
                            };
                            if let Some(role) = role
                                && let Some(msg) = payload
                                    .get("message")
                                    .or_else(|| payload.get("text"))
                                    .and_then(Value::as_str)
                            {
                                doc.push_message(role, msg);
                            }
                        }
                    }
                    _ => {}
                }
            }) else {
                return;
            };
            if is_subagent {
                return;
            }
            if doc.updated_at_ms == 0 {
                doc.updated_at_ms = mtime_ms;
            }
            this.record_doc(&doc);
        });
    }

    fn scan_agy(&mut self, root: &Path) {
        let brain = root.join("brain");
        if brain.is_dir() && !self.exhausted() {
            let Ok(entries) = fs::read_dir(&brain) else {
                return;
            };
            for item in entries {
                if self.exhausted() {
                    break;
                }
                self.nodes = self.nodes.saturating_add(1);
                let Ok(item) = item else {
                    continue;
                };
                let Ok(ft) = item.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_dir() {
                    continue;
                }
                let conv_id = item.file_name().to_string_lossy().into_owned();
                let transcript = item
                    .path()
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if transcript.is_file() {
                    self.scan_agy_transcript(&transcript, &conv_id);
                }
            }
        }
        let convs = root.join("conversations");
        if convs.is_dir() && !self.exhausted() {
            self.walk_jsonl(&convs, 2, |this, path| {
                let conv_id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_owned();
                if !conv_id.is_empty() {
                    this.scan_agy_transcript(path, &conv_id);
                }
            });
        }
    }

    fn scan_agy_transcript(&mut self, path: &Path, conv_id: &str) {
        let mut doc = ParsedDoc {
            agent: "agy".to_owned(),
            session_id: conv_id.to_owned(),
            ..ParsedDoc::default()
        };
        let Some(mtime_ms) = self.read_jsonl_stream(path, |line| {
            let Ok(val) = serde_json::from_slice::<Value>(line) else {
                return;
            };
            if doc.cwd.is_empty()
                && let Some(cwd) = val
                    .get("cwd")
                    .or_else(|| val.get("workspace"))
                    .and_then(Value::as_str)
            {
                cwd.clone_into(&mut doc.cwd);
            }
            if doc.title.is_empty()
                && let Some(title) = val.get("title").and_then(Value::as_str)
                && !title.trim().is_empty()
            {
                title.trim().clone_into(&mut doc.title);
            }
            if let Some(ts) = parse_timestamp_ms(val.get("timestamp").or_else(|| val.get("ts"))) {
                doc.updated_at_ms = doc.updated_at_ms.max(ts);
            }
            let role = val
                .get("role")
                .or_else(|| val.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("message");
            if let Some(text) = extract_json_text(
                val.get("content")
                    .or_else(|| val.get("text"))
                    .or_else(|| val.get("message"))
                    .or_else(|| val.get("parts")),
            ) {
                doc.push_message(role, &text);
            }
        }) else {
            return;
        };
        if doc.updated_at_ms == 0 {
            doc.updated_at_ms = mtime_ms;
        }
        self.record_doc(&doc);
    }

    fn scan_opencode(&mut self, root: &Path) {
        for db_path in super::opencode_sqlite::candidates(root) {
            if self.exhausted() {
                break;
            }
            self.nodes = self.nodes.saturating_add(1);
            let Ok(batch) = super::opencode_sqlite::read(&db_path, None, true) else {
                continue;
            };
            self.bytes = self.bytes.saturating_add(batch.bytes);
            for session in batch.sessions {
                let mut doc = ParsedDoc {
                    agent: "opencode".to_owned(),
                    session_id: session.id,
                    cwd: session.cwd,
                    title: session.title,
                    updated_at_ms: session.modified.saturating_mul(1_000),
                    messages: Vec::new(),
                };
                for msg in &session.messages {
                    let role = msg.get("role").and_then(Value::as_str).unwrap_or("message");
                    if let Some(text) = extract_json_text(
                        msg.get("text")
                            .or_else(|| msg.get("content"))
                            .or_else(|| msg.get("parts")),
                    ) {
                        doc.push_message(role, &text);
                    }
                }
                self.record_doc(&doc);
            }
        }
    }

    fn scan_pi(&mut self, root: &Path) {
        let sessions_dir = root.join("sessions");
        let base = if sessions_dir.is_dir() {
            sessions_dir
        } else {
            root.to_path_buf()
        };
        self.walk_jsonl(&base, 3, |this, path| {
            let mut doc = ParsedDoc {
                agent: "pi".to_owned(),
                ..ParsedDoc::default()
            };
            let Some(mtime_ms) = this.read_jsonl_stream(path, |line| {
                let Ok(val) = serde_json::from_slice::<Value>(line) else {
                    return;
                };
                if doc.session_id.is_empty()
                    && val.get("type").and_then(Value::as_str) == Some("session")
                    && let Some(id) = val.get("id").and_then(Value::as_str)
                {
                    id.clone_into(&mut doc.session_id);
                }
                if doc.cwd.is_empty()
                    && let Some(cwd) = val.get("cwd").and_then(Value::as_str)
                {
                    cwd.clone_into(&mut doc.cwd);
                }
                if let Some(ts) = parse_timestamp_ms(val.get("timestamp")) {
                    doc.updated_at_ms = doc.updated_at_ms.max(ts);
                }
                let msg = val.get("message").unwrap_or(&val);
                let role = msg
                    .get("role")
                    .or_else(|| val.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                if let Some(text) =
                    extract_json_text(msg.get("content").or_else(|| msg.get("text")))
                {
                    doc.push_message(role, &text);
                }
            }) else {
                return;
            };
            if doc.session_id.is_empty()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                stem.clone_into(&mut doc.session_id);
            }
            if doc.updated_at_ms == 0 {
                doc.updated_at_ms = mtime_ms;
            }
            this.record_doc(&doc);
        });
    }

    fn scan_bot_chat_logs(&mut self, dir: &Path) {
        self.walk_jsonl(dir, 1, |this, path| {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                return;
            };
            if stem.is_empty() {
                return;
            }
            let session_id = if stem.starts_with(crate::bots::chat_log::BOT_CHAT_LOG_SESSION_PREFIX)
            {
                stem.to_owned()
            } else {
                format!(
                    "{}{stem}",
                    crate::bots::chat_log::BOT_CHAT_LOG_SESSION_PREFIX
                )
            };
            let mut doc = ParsedDoc {
                agent: "bot".to_owned(),
                session_id,
                ..ParsedDoc::default()
            };
            let Some(mtime_ms) = this.read_jsonl_stream(path, |line| {
                let Ok(val) = serde_json::from_slice::<Value>(line) else {
                    return;
                };
                if let Some(ts) = val.get("ts").and_then(Value::as_u64) {
                    doc.updated_at_ms = doc.updated_at_ms.max(ts);
                }
                if doc.cwd.is_empty()
                    && let Some(cwd) = val.get("cwd").and_then(Value::as_str)
                {
                    cwd.clone_into(&mut doc.cwd);
                }
                let role = val.get("role").and_then(Value::as_str).unwrap_or("message");
                if let Some(text) = val.get("text").and_then(Value::as_str) {
                    doc.push_message(role, text);
                }
            }) else {
                return;
            };
            if doc.updated_at_ms == 0 {
                doc.updated_at_ms = mtime_ms;
            }
            this.record_doc(&doc);
        });
    }
}

fn parse_timestamp_ms(val: Option<&Value>) -> Option<u64> {
    let val = val?;
    if let Some(n) = val.as_u64() {
        // Distinguish seconds (~1.7e9) from milliseconds (~1.7e12).
        return Some(if n < 10_000_000_000 {
            n.saturating_mul(1_000)
        } else {
            n
        });
    }
    if let Some(s) = val.as_str()
        && let Ok(parsed) = s.trim().parse::<u64>()
    {
        return Some(if parsed < 10_000_000_000 {
            parsed.saturating_mul(1_000)
        } else {
            parsed
        });
    }
    None
}

fn extract_json_text(val: Option<&Value>) -> Option<String> {
    let val = val?;
    match val {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.clone()),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                match item {
                    Value::String(s) if !s.trim().is_empty() => parts.push(s.as_str()),
                    Value::Object(map) => {
                        if let Some(text) = map
                            .get("text")
                            .or_else(|| map.get("content"))
                            .and_then(Value::as_str)
                            && !text.trim().is_empty()
                        {
                            parts.push(text);
                        }
                    }
                    _ => {}
                }
            }
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("content"))
            .and_then(|inner| extract_json_text(Some(inner))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    use std::path::PathBuf;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "krill-session-search-{name}-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn searches_claude_codex_agy_pi_opencode_sqlite_and_bot_chat_logs() {
        let root = temp_root("multi-agent");

        // 1. Claude JSONL
        let claude_root = root.join("claude");
        let claude_proj = claude_root.join("projects").join("krill");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("11111111-2222-4333-8444-555555555555.jsonl"),
            concat!(
                r#"{"sessionId":"11111111-2222-4333-8444-555555555555","cwd":"/work/krill","timestamp":1760000100000,"type":"user","message":{"role":"user","content":"Fix OAuth token refresh race in krilld"}}"#,
                "\n",
                r#"{"sessionId":"11111111-2222-4333-8444-555555555555","cwd":"/work/krill","timestamp":1760000200000,"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Added mutex guard around OAuth token refresh."}]}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 2. Codex rollout JSONL
        let codex_root = root.join("codex");
        let codex_dir = codex_root.join("sessions/2026/12/03");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join("rollout-2026-12-03.jsonl"),
            concat!(
                r#"{"type":"session_meta","timestamp":1760000300000,"payload":{"id":"22222222-2222-4333-8444-555555555555","cwd":"/work/codex-repo"}}"#,
                "\n",
                r#"{"type":"response_item","timestamp":1760000400000,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Shared Codex app-server OAuth refresh fallback verified."}]}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 3. Agy transcript JSONL
        let agy_root = root.join("agy");
        let agy_log =
            agy_root.join("brain/33333333-2222-4333-8444-555555555555/.system_generated/logs");
        fs::create_dir_all(&agy_log).unwrap();
        fs::write(
            agy_log.join("transcript.jsonl"),
            r#"{"cwd":"/work/agy-app","ts":1760000500000,"role":"user","content":"Investigate OAuth refresh timeout on macOS"}"#,
        )
        .unwrap();

        // 4. Pi JSONL
        let pi_root = root.join("pi");
        let pi_sessions = pi_root.join("sessions");
        fs::create_dir_all(&pi_sessions).unwrap();
        fs::write(
            pi_sessions.join("pi-sess-1.jsonl"),
            concat!(
                r#"{"type":"session","id":"pi-sess-1","cwd":"/work/pi-lab","timestamp":1760000600000}"#,
                "\n",
                r#"{"role":"assistant","timestamp":1760000601000,"content":"Refactored OAuth refresh handler in Pi"}"#,
                "\n"
            ),
        )
        .unwrap();

        // 5. OpenCode SQLite DB
        let opencode_root = root.join("opencode");
        fs::create_dir_all(&opencode_root).unwrap();
        let db_path = opencode_root.join("opencode.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
                 CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
                 INSERT INTO session VALUES ('ses_opencode_1', '/work/opencode', 'OAuth Refresh Debug', 1760000690000, 1760000700000);
                 INSERT INTO message VALUES ('msg_1', 'ses_opencode_1', 1760000695000, '{\"role\":\"assistant\"}');
                 INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_opencode_1', 1760000700000, '{\"type\":\"text\",\"text\":\"Verified OAuth refresh tokens in SQLite store.\"}');",
            )
            .unwrap();
        }

        // 6. Bot chat-logs JSONL
        let bot_logs = root.join("bots").join("chat-logs");
        fs::create_dir_all(&bot_logs).unwrap();
        fs::write(
            bot_logs.join("99.jsonl"),
            concat!(
                r#"{"role":"user","text":"Check OAuth refresh status for production bot","ts":1760000800000}"#,
                "\n",
                r#"{"role":"assistant","text":"Production OAuth refresh succeeded cleanly.","ts":1760000805000}"#,
                "\n"
            ),
        )
        .unwrap();

        let roots = VaultRoots {
            claude: vec![claude_root],
            codex: vec![codex_root],
            agy: vec![agy_root],
            opencode: vec![opencode_root],
            pi: vec![pi_root],
        };

        // Multi-term case-insensitive match across all 6 sources
        let hits = search_in(
            &roots,
            Some(&bot_logs),
            &SessionSearchParams {
                query: "OAUTH refresh".into(),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps::default(),
        );
        let agents: BTreeSet<&str> = hits.iter().map(|h| h.agent.as_str()).collect();
        assert_eq!(
            agents,
            BTreeSet::from(["agy", "bot", "claude", "codex", "opencode", "pi"])
        );

        // Verify snippet match ranges point to valid case-insensitive UTF-8 slices
        for hit in &hits {
            assert!(!hit.snippet.is_empty(), "missing snippet for {}", hit.agent);
            assert!(
                !hit.match_ranges.is_empty(),
                "missing match ranges for {} snippet={:?}",
                hit.agent,
                hit.snippet
            );
            for r in &hit.match_ranges {
                let s = usize::try_from(r.start).unwrap();
                let e = usize::try_from(r.end).unwrap();
                let matched = hit.snippet.get(s..e).unwrap().to_lowercase();
                assert!(
                    matched.contains("oauth") || matched.contains("refresh"),
                    "unexpected range slice {matched:?} in {:?}",
                    hit.snippet
                );
            }
        }

        // Filter by agent = "bot"
        let bot_only = search_in(
            &roots,
            Some(&bot_logs),
            &SessionSearchParams {
                query: "oauth refresh".into(),
                agent: Some("bot".into()),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps::default(),
        );
        assert_eq!(bot_only.len(), 1);
        let first_bot = bot_only.first().unwrap();
        assert_eq!(first_bot.agent, "bot");
        assert_eq!(first_bot.session_id, "krill-bot-log-99");

        // Filter by cwd_prefix
        let cwd_filtered = search_in(
            &roots,
            Some(&bot_logs),
            &SessionSearchParams {
                query: "oauth refresh".into(),
                cwd_prefix: Some("/work/krill".into()),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps::default(),
        );
        assert_eq!(cwd_filtered.len(), 1);
        assert_eq!(cwd_filtered.first().unwrap().agent, "claude");

        // Filter by since_unix_ms
        let since_filtered = search_in(
            &roots,
            Some(&bot_logs),
            &SessionSearchParams {
                query: "oauth refresh".into(),
                since_unix_ms: Some(1_760_000_750_000),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps::default(),
        );
        assert_eq!(since_filtered.len(), 1);
        assert_eq!(since_filtered.first().unwrap().agent, "bot");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn deduplicates_by_agent_and_session_id_keeping_best_hit() {
        let root = temp_root("dedup");
        let root_a = root.join("claude-a");
        let root_b = root.join("claude-b");
        fs::create_dir_all(root_a.join("projects/p1")).unwrap();
        fs::create_dir_all(root_b.join("projects/p2")).unwrap();

        let sid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        // Lower score in root_a (only body mentions needle)
        fs::write(
            root_a.join("projects/p1/a.jsonl"),
            format!(
                r#"{{"sessionId":"{sid}","cwd":"/tmp/a","timestamp":1000,"message":{{"role":"assistant","content":"needle in body"}}}}"#
            ),
        )
        .unwrap();
        // Higher score in root_b (summary/title + phrase + body)
        fs::write(
            root_b.join("projects/p2/b.jsonl"),
            format!(
                r#"{{"sessionId":"{sid}","cwd":"/tmp/b","timestamp":2000,"summary":"needle target","message":{{"role":"user","content":"needle target exact match"}}}}"#
            ),
        )
        .unwrap();

        let roots = VaultRoots {
            claude: vec![root_a, root_b],
            ..VaultRoots::default()
        };
        let hits = search_in(
            &roots,
            None,
            &SessionSearchParams {
                query: "needle".into(),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps::default(),
        );
        assert_eq!(hits.len(), 1);
        let first = hits.first().unwrap();
        assert_eq!(first.cwd, "/tmp/b");
        assert_eq!(first.updated_at_ms, 2_000_000);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn enforces_strict_file_and_byte_caps() {
        let root = temp_root("caps");
        let bot_logs = root.join("chat-logs");
        fs::create_dir_all(&bot_logs).unwrap();
        // Put the keyword AFTER 4096 bytes of padding so a 512-byte file cap stops before it.
        let padding = "x".repeat(4096);
        fs::write(
            bot_logs.join("1.jsonl"),
            format!(
                "{{\"role\":\"user\",\"text\":\"{padding}\",\"ts\":1000}}\n{{\"role\":\"assistant\",\"text\":\"hidden_magic_token\",\"ts\":2000}}\n"
            ),
        )
        .unwrap();

        let capped = search_in(
            &VaultRoots::default(),
            Some(&bot_logs),
            &SessionSearchParams {
                query: "hidden_magic_token".into(),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps {
                nodes: 100,
                total_bytes: 512,
                file_bytes: 512,
                scan_duration: Duration::from_secs(2),
            },
        );
        assert!(
            capped.is_empty(),
            "file/byte cap must stop reading past limit"
        );

        let uncapped = search_in(
            &VaultRoots::default(),
            Some(&bot_logs),
            &SessionSearchParams {
                query: "hidden_magic_token".into(),
                ..SessionSearchParams::default()
            },
            SessionSearchCaps::default(),
        );
        assert_eq!(uncapped.len(), 1);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn unicode_snippet_extraction_preserves_utf8_boundaries() {
        let long_korean = format!(
            "{} 오스 토큰 갱신 버그 수정 완료 {}",
            "가나다라마바사아자차카타파하 ".repeat(12),
            "테스트 문장입니다 ".repeat(12)
        );
        let terms = tokenize_query("토큰 갱신");
        let (snippet, ranges) = extract_snippet_with_ranges(&long_korean, &terms);
        assert!(snippet.contains("토큰"));
        assert!(snippet.contains("갱신"));
        assert_eq!(ranges.len(), 2);
        for r in ranges {
            let s = usize::try_from(r.start).unwrap();
            let e = usize::try_from(r.end).unwrap();
            assert!(snippet.is_char_boundary(s));
            assert!(snippet.is_char_boundary(e));
        }
    }

    #[cfg(unix)]
    #[test]
    fn ipc_search_sessions_roundtrip_serves_bot_chat_logs_over_control_channel() {
        use std::io::Write as _;

        use krill_proto::control::{FEAT_CONTROL, Reply, Request};
        use krill_proto::ipc::{self, ClientRole, ServerHello};
        use krill_proto::os::net::UnixStream;
        use krill_proto::screen::Msg as _;

        let root = temp_root("ipc-roundtrip");
        let bot_logs = root.join("bots").join("chat-logs");
        fs::create_dir_all(&bot_logs).unwrap();
        fs::write(
            bot_logs.join("77.jsonl"),
            r#"{"role":"assistant","text":"IPC SearchSessions needle verified end-to-end","ts":1760000900000}"#,
        )
        .unwrap();

        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let state_dir = root.clone();
        let server_thread = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            crate::registry::Registry::new(None, Some(&state_dir))
                .serve(server, &hello)
                .unwrap();
        });

        ipc::read_frame(&mut client).unwrap().unwrap();
        let mut hello = krill_proto::daemon::client_hello(ClientRole::Cli, "search-test");
        hello.features = FEAT_CONTROL;
        client.write_all(&hello.encode().unwrap()).unwrap();

        let req = Request::SearchSessions {
            query: "SearchSessions needle".into(),
            agent: Some("bot".into()),
            cwd: None,
            limit: Some(10),
        };
        client.write_all(&req.encode().unwrap()).unwrap();
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        let reply = Reply::decode(kind, &body).unwrap();
        match reply {
            Reply::SessionSearchResults(hits) => {
                assert_eq!(hits.len(), 1);
                let hit = hits.first().unwrap();
                assert_eq!(hit.agent, "bot");
                assert_eq!(hit.session_id, "krill-bot-log-77");
                assert!(hit.snippet.contains("SearchSessions needle"));
                assert!(!hit.match_ranges.is_empty());
            }
            other => panic!("expected SessionSearchResults, got {other:?}"),
        }

        drop(client);
        server_thread.join().unwrap();
        fs::remove_dir_all(&root).ok();
    }
}
