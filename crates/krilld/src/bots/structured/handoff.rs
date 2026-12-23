//! Prioritized, UTF-8-safe bounded transcript handoff for in-place cross-provider switching
//! (matching Orca's exact context budgets).
//!
//! When a user switches a bot chat in place from provider A to provider B (e.g. `claude -> codex`),
//! this module packs the tail conversation transcript into a bounded context preamble prepended
//! only to the first outbound provider prompt on provider B.

use std::fmt::Write as _;

use krill_proto::agent_history::{ChatItem, ChatItemKind};

/// Total character budget for the complete formatted handoff context (including framing).
pub const MAX_CONTEXT_CHARS: usize = 36_000;
/// Maximum cumulative characters allocated to paired tool call/result entries.
pub const MAX_TOOL_CHARS: usize = 8_000;
/// Maximum characters retained per individual user or assistant message.
pub const MAX_MESSAGE_CHARS: usize = 8_000;
/// Maximum characters retained for a tool call's input summary.
pub const MAX_TOOL_INPUT_CHARS: usize = 1_000;
/// Maximum characters retained for a tool call's output summary.
pub const MAX_TOOL_OUTPUT_CHARS: usize = 2_000;
/// Minimum useful truncated entry size; entries smaller than this are omitted instead of mangled.
pub const MIN_ENTRY_CHARS: usize = 256;
/// Prefix identifying synthetic UI divider items excluded from provider handoff.
pub const DIVIDER_TOOL_PREFIX: &str = "krill:divider:";

const TRUNCATION_MARKER: &str = "\n...[truncated]...\n";
const ENTRY_SEPARATOR: &str = "\n\n";

/// Parameters for building a bounded cross-provider handoff context.
#[derive(Debug, Clone, Copy)]
pub struct HandoffInput<'a> {
    pub from_provider: &'a str,
    pub to_provider: &'a str,
    pub items: &'a [ChatItem],
    pub cwd: Option<&'a str>,
}

/// Formatted bounded transcript handoff result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffOutput {
    pub text: String,
    pub included_entries: usize,
    pub omitted_entries: usize,
    pub total_chars: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone)]
struct CandidateEntry {
    ordinal: usize,
    kind: EntryKind,
    rendered: String,
    chars: usize,
}

#[derive(Debug, Clone)]
struct SelectedEntry {
    ordinal: usize,
    rendered: String,
}

/// Returns `true` when `item` is a Krill synthetic divider (`krill:divider:*`) that must never be
/// sent to an AI provider as conversation history.
#[must_use]
pub fn is_divider_item(item: &ChatItem) -> bool {
    item.tool_name.starts_with(DIVIDER_TOOL_PREFIX)
}

/// UTF-8-safe middle truncation measured strictly in Unicode scalar values (`char`s).
///
/// Preserves the beginning and end of `text` separated by a clear truncation marker so both the
/// opening context and concluding outcome survive budget cuts, including for multi-byte CJK/Korean
/// text and emoji.
#[must_use]
pub fn truncate_middle_chars(text: &str, max_chars: usize) -> String {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return text.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let marker_chars = TRUNCATION_MARKER.chars().count();
    if max_chars <= marker_chars.saturating_add(4) {
        if max_chars <= 3 {
            return text.chars().take(max_chars).collect();
        }
        let keep = max_chars.saturating_sub(3);
        let head_len = keep / 2;
        let tail_len = keep.saturating_sub(head_len);
        let head: String = text.chars().take(head_len).collect();
        let tail: String = text
            .chars()
            .skip(total_chars.saturating_sub(tail_len))
            .collect();
        return format!("{head}...{tail}");
    }
    let keep = max_chars.saturating_sub(marker_chars);
    let head_len = keep / 2;
    let tail_len = keep.saturating_sub(head_len);
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text
        .chars()
        .skip(total_chars.saturating_sub(tail_len))
        .collect();
    format!("{head}{TRUNCATION_MARKER}{tail}")
}

/// Combines a formatted handoff preamble with the user's outbound prompt.
#[must_use]
pub fn prepend_handoff_to_prompt(handoff: &str, user_prompt: &str) -> String {
    let trimmed = handoff.trim();
    if trimmed.is_empty() {
        return user_prompt.to_owned();
    }
    format!("{trimmed}\n\n{user_prompt}")
}

/// Builds a prioritized, bounded cross-provider transcript handoff block matching Orca's budgets.
///
/// Priority tiers:
/// - **P0**: `firstUser`, `latestUser`, `latestAssistant`
/// - **P1**: remaining user & assistant messages, newest first
/// - **P2**: paired tool calls & results, newest first, capped at [`MAX_TOOL_CHARS`]
///
/// Selected entries are restored to strict chronological order and wrapped in a clean
/// `[Conversation context from previous agent ...]` framing within [`MAX_CONTEXT_CHARS`].
/// Returns `None` when `input.items` has no non-divider conversation content.
#[must_use]
pub fn build_handoff_context(input: &HandoffInput<'_>) -> Option<HandoffOutput> {
    let entries = normalize_entries(input.items);
    if entries.is_empty() {
        return None;
    }

    let preamble = build_preamble(input.from_provider, input.to_provider, input.cwd);
    let closer = "\n\n[End of previous agent context. Continue directly with the user's next message below.]";
    // Reserve generous slack for an optional omission notice so the assembled text never exceeds MAX_CONTEXT_CHARS.
    let omission_reserve: usize = 80;
    let framing_chars = preamble
        .chars()
        .count()
        .saturating_add(closer.chars().count())
        .saturating_add(omission_reserve);
    let body_budget = MAX_CONTEXT_CHARS.saturating_sub(framing_chars);
    if body_budget == 0 {
        return None;
    }

    // Identify P0 anchor indices: firstUser, latestUser, latestAssistant.
    let first_user = entries.iter().position(|e| e.kind == EntryKind::User);
    let latest_user = entries.iter().rposition(|e| e.kind == EntryKind::User);
    let latest_assistant = entries.iter().rposition(|e| e.kind == EntryKind::Assistant);

    let mut p0_indices = Vec::with_capacity(3);
    for idx in [first_user, latest_user, latest_assistant]
        .into_iter()
        .flatten()
    {
        if !p0_indices.contains(&idx) {
            p0_indices.push(idx);
        }
    }

    let mut chosen = vec![false; entries.len()];
    let mut selected: Vec<SelectedEntry> = Vec::new();
    let mut used_chars = 0usize;
    let sep_chars = ENTRY_SEPARATOR.chars().count();

    // Pack P0 entries first. If their combined length exceeds body_budget, allocate equal shares
    // so every P0 anchor survives.
    let p0_count = p0_indices.len();
    let p0_total: usize = p0_indices
        .iter()
        .filter_map(|&idx| entries.get(idx))
        .enumerate()
        .map(|(i, e)| e.chars.saturating_add(if i > 0 { sep_chars } else { 0 }))
        .sum();
    let p0_share = if p0_total > body_budget && p0_count > 0 {
        let sep_total = sep_chars.saturating_mul(p0_count.saturating_sub(1));
        body_budget
            .saturating_sub(sep_total)
            .checked_div(p0_count)
            .unwrap_or(0)
    } else {
        body_budget
    };

    for &idx in &p0_indices {
        let Some(entry) = entries.get(idx) else {
            continue;
        };
        let sep_cost = if selected.is_empty() { 0 } else { sep_chars };
        let remaining = body_budget.saturating_sub(used_chars.saturating_add(sep_cost));
        if remaining == 0 {
            continue;
        }
        let target_limit = remaining.min(p0_share);
        let rendered = if entry.chars <= target_limit {
            entry.rendered.clone()
        } else {
            truncate_middle_chars(&entry.rendered, target_limit)
        };
        let actual_chars = rendered.chars().count();
        used_chars = used_chars
            .saturating_add(sep_cost)
            .saturating_add(actual_chars);
        if let Some(slot) = chosen.get_mut(idx) {
            *slot = true;
        }
        selected.push(SelectedEntry {
            ordinal: entry.ordinal,
            rendered,
        });
    }

    // Pack P1: remaining User & Assistant messages from newest to oldest.
    for (idx, entry) in entries.iter().enumerate().rev() {
        if chosen.get(idx).copied().unwrap_or(false) || entry.kind == EntryKind::Tool {
            continue;
        }
        let sep_cost = if selected.is_empty() { 0 } else { sep_chars };
        let remaining = body_budget.saturating_sub(used_chars.saturating_add(sep_cost));
        if remaining < MIN_ENTRY_CHARS {
            break;
        }
        let rendered = if entry.chars <= remaining {
            entry.rendered.clone()
        } else {
            truncate_middle_chars(&entry.rendered, remaining)
        };
        let actual_chars = rendered.chars().count();
        used_chars = used_chars
            .saturating_add(sep_cost)
            .saturating_add(actual_chars);
        if let Some(slot) = chosen.get_mut(idx) {
            *slot = true;
        }
        selected.push(SelectedEntry {
            ordinal: entry.ordinal,
            rendered,
        });
    }

    // Pack P2: newest paired tool calls/results within both remaining context budget and MAX_TOOL_CHARS.
    let mut tool_used_chars = 0usize;
    for (idx, entry) in entries.iter().enumerate().rev() {
        if chosen.get(idx).copied().unwrap_or(false) || entry.kind != EntryKind::Tool {
            continue;
        }
        let sep_cost = if selected.is_empty() { 0 } else { sep_chars };
        let body_remaining = body_budget.saturating_sub(used_chars.saturating_add(sep_cost));
        let tool_remaining = MAX_TOOL_CHARS.saturating_sub(tool_used_chars);
        let avail = body_remaining.min(tool_remaining);
        if avail < MIN_ENTRY_CHARS {
            break;
        }
        let rendered = if entry.chars <= avail {
            entry.rendered.clone()
        } else {
            truncate_middle_chars(&entry.rendered, avail)
        };
        let actual_chars = rendered.chars().count();
        used_chars = used_chars
            .saturating_add(sep_cost)
            .saturating_add(actual_chars);
        tool_used_chars = tool_used_chars.saturating_add(actual_chars);
        if let Some(slot) = chosen.get_mut(idx) {
            *slot = true;
        }
        selected.push(SelectedEntry {
            ordinal: entry.ordinal,
            rendered,
        });
    }

    if selected.is_empty() {
        return None;
    }

    // Restore strict chronological order.
    selected.sort_by_key(|entry| entry.ordinal);
    let included_entries = selected.len();
    let omitted_entries = entries.len().saturating_sub(included_entries);

    let mut assembled = preamble;
    if omitted_entries > 0 {
        write!(
            assembled,
            "[... {omitted_entries} earlier conversation item(s) omitted for budget ...]\n\n"
        )
        .ok();
    }
    for (idx, entry) in selected.iter().enumerate() {
        if idx > 0 {
            assembled.push_str(ENTRY_SEPARATOR);
        }
        assembled.push_str(&entry.rendered);
    }
    assembled.push_str(closer);

    let final_text = if assembled.chars().count() > MAX_CONTEXT_CHARS {
        truncate_middle_chars(&assembled, MAX_CONTEXT_CHARS)
    } else {
        assembled
    };
    let total_chars = final_text.chars().count();

    Some(HandoffOutput {
        text: final_text,
        included_entries,
        omitted_entries,
        total_chars,
    })
}

fn build_preamble(from_provider: &str, to_provider: &str, cwd: Option<&str>) -> String {
    let from = if from_provider.trim().is_empty() {
        "previous"
    } else {
        from_provider.trim()
    };
    let to = if to_provider.trim().is_empty() {
        "current"
    } else {
        to_provider.trim()
    };
    let mut header = format!(
        "[Conversation context from previous agent ({from} -> {to}). Resume smoothly from this state without repeating this header.]\n"
    );
    if let Some(dir) = cwd.map(str::trim).filter(|d| !d.is_empty()) {
        writeln!(header, "Workspace: {dir}").ok();
    }
    header.push('\n');
    header
}

fn normalize_entries(items: &[ChatItem]) -> Vec<CandidateEntry> {
    let mut out: Vec<CandidateEntry> = Vec::new();
    let mut consumed = vec![false; items.len()];

    for (idx, item) in items.iter().enumerate() {
        if consumed.get(idx).copied().unwrap_or(false) || is_divider_item(item) {
            continue;
        }
        match item.kind {
            ChatItemKind::User => {
                let text = item.text.trim();
                if text.is_empty() {
                    continue;
                }
                let body = truncate_middle_chars(text, MAX_MESSAGE_CHARS);
                let rendered = format!("User:\n{body}");
                let chars = rendered.chars().count();
                out.push(CandidateEntry {
                    ordinal: idx,
                    kind: EntryKind::User,
                    rendered,
                    chars,
                });
            }
            ChatItemKind::Assistant => {
                let text = item.text.trim();
                if text.is_empty() {
                    continue;
                }
                let body = truncate_middle_chars(text, MAX_MESSAGE_CHARS);
                let rendered = format!("Assistant:\n{body}");
                let chars = rendered.chars().count();
                out.push(CandidateEntry {
                    ordinal: idx,
                    kind: EntryKind::Assistant,
                    rendered,
                    chars,
                });
            }
            ChatItemKind::ToolCall => {
                let paired = find_matching_tool_result(items, idx, &consumed);
                let result_item = paired.and_then(|res_idx| {
                    if let Some(slot) = consumed.get_mut(res_idx) {
                        *slot = true;
                    }
                    items.get(res_idx)
                });
                let rendered = format_tool_entry(item, result_item);
                if rendered.is_empty() {
                    continue;
                }
                let chars = rendered.chars().count();
                out.push(CandidateEntry {
                    ordinal: idx,
                    kind: EntryKind::Tool,
                    rendered,
                    chars,
                });
            }
            ChatItemKind::ToolResult => {
                let text = item.text.trim();
                if text.is_empty() {
                    continue;
                }
                let name = if item.tool_name.trim().is_empty() {
                    "tool"
                } else {
                    item.tool_name.trim()
                };
                let status = if item.is_error { " (error)" } else { "" };
                let output = truncate_middle_chars(text, MAX_TOOL_OUTPUT_CHARS);
                let rendered = format!("Tool ({name}) Output{status}:\n{output}");
                let chars = rendered.chars().count();
                out.push(CandidateEntry {
                    ordinal: idx,
                    kind: EntryKind::Tool,
                    rendered,
                    chars,
                });
            }
            ChatItemKind::Reasoning | ChatItemKind::Question | ChatItemKind::Permission => {}
        }
    }

    out
}

fn find_matching_tool_result(
    items: &[ChatItem],
    call_idx: usize,
    consumed: &[bool],
) -> Option<usize> {
    let call = items.get(call_idx)?;
    let call_id = call.tool_id.trim();
    if !call_id.is_empty() {
        for (offset, candidate) in items.iter().enumerate().skip(call_idx.saturating_add(1)) {
            if consumed.get(offset).copied().unwrap_or(false) {
                continue;
            }
            if candidate.kind == ChatItemKind::ToolResult && candidate.tool_id.trim() == call_id {
                return Some(offset);
            }
        }
    }
    let next_idx = call_idx.saturating_add(1);
    if !consumed.get(next_idx).copied().unwrap_or(true)
        && let Some(next) = items.get(next_idx)
        && next.kind == ChatItemKind::ToolResult
        && (call_id.is_empty() || next.tool_id.trim().is_empty())
    {
        return Some(next_idx);
    }
    None
}

fn format_tool_entry(call: &ChatItem, result: Option<&ChatItem>) -> String {
    let name = if !call.tool_name.trim().is_empty() {
        call.tool_name.trim()
    } else if !call.title.trim().is_empty() {
        call.title.trim()
    } else {
        "tool"
    };
    let mut header = format!("Tool ({name}");
    if !call.file_path.trim().is_empty() {
        header.push_str(", ");
        header.push_str(call.file_path.trim());
    }
    header.push_str("):");

    let mut lines = vec![header];
    let raw_input = if call.text.trim().is_empty() {
        call.title.trim()
    } else {
        call.text.trim()
    };
    if !raw_input.is_empty() {
        let input = truncate_middle_chars(raw_input, MAX_TOOL_INPUT_CHARS);
        lines.push(format!("Input: {input}"));
    }
    if let Some(res) = result {
        let raw_output = res.text.trim();
        let status = if res.is_error { " (error)" } else { "" };
        if !raw_output.is_empty() {
            let output = truncate_middle_chars(raw_output, MAX_TOOL_OUTPUT_CHARS);
            lines.push(format!("Output{status}: {output}"));
        } else if res.is_error {
            lines.push("Output (error): <empty>".to_owned());
        }
    }
    lines.join("\n")
}
