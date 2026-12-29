//! Automatic single-chat session rollover policy, episode summarizer with deterministic
//! fallback, and bounded 3-tier context inheritance addendum for Krill Bots Home sessions.
//!
//! Tier 1 (`MEMORY.md`) is already injected once by `krill_proto::bots::build_session_preamble`
//! and is intentionally never duplicated here. This module supplies Tier 2 (active `BotItems`:
//! `working`, `waiting`, `needs-you`) and Tier 3 (latest `bot_episodes.summary_text` plus the
//! last 4–6 user/assistant turns from the previous epoch, excluding `krill:divider:*`).
//!
//! Cross-provider switching continues to use `structured::handoff` (36K budget). Same-provider
//! automatic rollover on `BotSessionKind::Home` uses this lightweight bounded addendum instead.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use krill_proto::agent_history::ContextUsageSnapshot;
use krill_proto::bots::{BotEngineMode, BotItem, BotItemStatus, BotSessionKind};

use crate::bots::items::clamp_utf8_bytes;
use crate::bots::journal::{
    DIVIDER_TOOL_PREFIX, EpisodeTriggerReason, JournalEpisodeRecord, JournalItemKind,
    JournalItemRecord,
};
use crate::bots::title_gen;

/// Default context window usage percentage threshold triggering automatic rollover (75%).
pub const DEFAULT_CONTEXT_ROLLOVER_PCT: u8 = 75;
/// Default idle gap triggering automatic rollover (4 hours = 14,400,000 ms).
pub const DEFAULT_IDLE_GAP_ROLLOVER_MS: u64 = 4 * 60 * 60 * 1_000;
/// Maximum byte length stored for `bot_episodes.summary_text` (2 KiB).
pub const MAX_EPISODE_SUMMARY_BYTES: usize = 2 * 1024;
/// Maximum number of active `BotItems` included in Tier 2 of the rollover preamble.
pub const MAX_ROLLOVER_ACTIVE_ITEMS: usize = 10;
/// Maximum character budget reserved for Tier 2 (active `BotItems`).
pub const MAX_ROLLOVER_ITEMS_CHARS: usize = 1_200;
/// Maximum number of recent user/assistant rows included in Tier 3 of the rollover preamble.
pub const MAX_ROLLOVER_TAIL_TURNS: usize = 6;
/// Maximum character budget for the combined Tier 2 + Tier 3 rollover addendum.
pub const MAX_ROLLOVER_ADDENDUM_CHARS: usize = 4_000;
/// Maximum characters retained per individual item line in Tier 2.
const MAX_ITEM_LINE_CHARS: usize = 140;
/// Maximum characters retained per message in the fallback summary or Tier 3 tail excerpt.
const MAX_EXCERPT_MSG_CHARS: usize = 360;
/// Maximum stdout bytes captured from the lightweight CLI summarizer.
const SUMMARY_MAX_STDOUT_BYTES: usize = 16 * 1024;
/// Maximum number of characters sent to the lightweight CLI summarizer prompt.
const SUMMARY_PROMPT_INPUT_CHARS: usize = 8_000;
/// Candidate CLIs tried for optional lightweight episode summarization.
const SUMMARY_CANDIDATE_CLIS: [&str; 4] = ["claude", "codex", "agy", "gemini"];

/// Timeout for the optional lightweight CLI episode summarizer.
#[cfg(not(test))]
pub const EPISODE_SUMMARY_TIMEOUT: Duration = Duration::from_secs(18);
#[cfg(test)]
pub const EPISODE_SUMMARY_TIMEOUT: Duration = Duration::from_secs(3);

/// Configurable policy governing automatic Home session rollover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RolloverPolicy {
    pub enabled: bool,
    pub context_threshold_pct: u8,
    pub idle_gap_ms: u64,
}

impl Default for RolloverPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            context_threshold_pct: DEFAULT_CONTEXT_ROLLOVER_PCT,
            idle_gap_ms: DEFAULT_IDLE_GAP_ROLLOVER_MS,
        }
    }
}

/// Pure input snapshot evaluated by [`evaluate_rollover`] before sending a structured turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RolloverCheckInput<'a> {
    pub session_kind: BotSessionKind,
    pub engine_mode: BotEngineMode,
    pub is_command: bool,
    pub has_pending_provider_handoff: bool,
    pub context_usage: Option<&'a ContextUsageSnapshot>,
    pub last_activity_at_ms: u64,
    pub now_ms: u64,
    pub has_epoch_messages: bool,
}

/// Outcome returned when [`evaluate_rollover`] decides to start a fresh execution epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RolloverDecision {
    pub reason: EpisodeTriggerReason,
    pub context_usage_pct: Option<u8>,
}

/// Computes integer context window utilization percentage `(used / window) * 100`.
///
/// Uses `u128` arithmetic to avoid overflow and includes `input_tokens`,
/// `cache_creation_input_tokens`, and `cache_read_input_tokens`. Returns `None` when
/// `context_window_tokens == 0`.
#[must_use]
pub fn context_usage_pct(usage: &ContextUsageSnapshot) -> Option<u8> {
    if usage.context_window_tokens == 0 {
        return None;
    }
    let used = u128::from(usage.input_tokens)
        .saturating_add(u128::from(usage.cache_creation_input_tokens))
        .saturating_add(u128::from(usage.cache_read_input_tokens));
    let window = u128::from(usage.context_window_tokens);
    let pct = used.saturating_mul(100) / window;
    Some(u8::try_from(pct.min(100)).unwrap_or(100))
}

/// Pure, deterministic rollover gate executed before dispatching a structured Home user turn.
///
/// Guards against:
/// - disabled policy,
/// - non-Home or non-Structured sessions,
/// - slash commands (`/clear`, `/status`, ...),
/// - pending cross-provider handoffs (`handoff.rs` owns those),
/// - empty epochs (prevents duplicate rollovers after an idle gap or clear).
#[must_use]
pub fn evaluate_rollover(
    input: &RolloverCheckInput<'_>,
    policy: RolloverPolicy,
) -> Option<RolloverDecision> {
    if !policy.enabled
        || input.session_kind != BotSessionKind::Home
        || input.engine_mode != BotEngineMode::Structured
        || input.is_command
        || input.has_pending_provider_handoff
        || !input.has_epoch_messages
    {
        return None;
    }

    let pct = input.context_usage.and_then(context_usage_pct);
    if policy.context_threshold_pct > 0
        && let Some(actual_pct) = pct
        && actual_pct >= policy.context_threshold_pct
    {
        return Some(RolloverDecision {
            reason: EpisodeTriggerReason::ContextLimit,
            context_usage_pct: Some(actual_pct),
        });
    }

    if policy.idle_gap_ms > 0
        && input.last_activity_at_ms > 0
        && input.now_ms.saturating_sub(input.last_activity_at_ms) >= policy.idle_gap_ms
    {
        return Some(RolloverDecision {
            reason: EpisodeTriggerReason::IdleGap,
            context_usage_pct: pct,
        });
    }

    None
}

/// Formats the short single-line divider label stored on `DIVIDER_CONTEXT_ROLLOVER`.
#[must_use]
pub fn rollover_divider_title(decision: RolloverDecision, idle_elapsed_ms: u64) -> String {
    match decision.reason {
        EpisodeTriggerReason::ContextLimit => match decision.context_usage_pct {
            Some(pct) => format!("Context auto-rolled over ({pct}% context used)"),
            None => "Context auto-rolled over (context limit reached)".to_owned(),
        },
        EpisodeTriggerReason::IdleGap => {
            let hours = idle_elapsed_ms / (60 * 60 * 1_000);
            if hours > 0 {
                format!("Context auto-rolled over (idle {hours}h)")
            } else {
                "Context auto-rolled over (idle gap)".to_owned()
            }
        }
        EpisodeTriggerReason::ManualClear => "Context cleared".to_owned(),
    }
}

/// Summarizes the closing epoch using a lightweight local CLI when available, falling back
/// deterministically to a UTF-8-safe excerpt capped at [`MAX_EPISODE_SUMMARY_BYTES`].
///
/// Never returns an error: summarization failure must never block or fail a user turn.
#[must_use]
pub fn summarize_episode(
    preferred_agent_id: &str,
    items: &[JournalItemRecord],
    cli_override: Option<&Path>,
) -> String {
    let conversation: Vec<&JournalItemRecord> = items.iter().filter(|r| is_conv_item(r)).collect();
    if conversation.is_empty() {
        return String::new();
    }

    if let Some(summary) = try_cli_episode_summary(preferred_agent_id, &conversation, cli_override)
    {
        let clamped = clamp_utf8_bytes(summary.trim(), MAX_EPISODE_SUMMARY_BYTES);
        if !clamped.trim().is_empty() {
            return clamped.to_owned();
        }
    }

    build_deterministic_summary(&conversation)
}

/// Deterministic UTF-8-safe fallback summary extracting key recent user/assistant exchanges
/// capped at [`MAX_EPISODE_SUMMARY_BYTES`].
#[must_use]
pub fn build_deterministic_summary(items: &[&JournalItemRecord]) -> String {
    let conv: Vec<&&JournalItemRecord> = items.iter().filter(|r| is_conv_item(r)).collect();
    if conv.is_empty() {
        return String::new();
    }

    let mut lines: Vec<String> = Vec::new();
    let mut used_bytes = 0_usize;

    // Collect newest-first until budget is full, then restore chronological order.
    for item in conv.iter().rev() {
        let role = role_label(item.kind);
        let snippet = normalize_inline_chars(&item.text, MAX_EXCERPT_MSG_CHARS);
        if snippet.is_empty() {
            continue;
        }
        let line = format!("- {role}: {snippet}");
        let line_cost = line.len().saturating_add(1);
        if used_bytes.saturating_add(line_cost) > MAX_EPISODE_SUMMARY_BYTES {
            if lines.is_empty() {
                let prefix = format!("- {role}: ");
                let avail = MAX_EPISODE_SUMMARY_BYTES.saturating_sub(prefix.len());
                let clamped = clamp_utf8_bytes(&snippet, avail);
                if !clamped.is_empty() {
                    lines.push(format!("{prefix}{clamped}"));
                }
            }
            break;
        }
        used_bytes = used_bytes.saturating_add(line_cost);
        lines.push(line);
    }

    lines.reverse();
    let joined = lines.join("\n");
    clamp_utf8_bytes(&joined, MAX_EPISODE_SUMMARY_BYTES).to_owned()
}

/// Builds the bounded Tier 2 (active `BotItems`) + Tier 3 (latest episode summary + recent
/// user/assistant tail turns) preamble addendum injected after `build_session_preamble` (which
/// already supplies Tier 1 `MEMORY.md` without duplication).
#[must_use]
pub fn build_rollover_context_addendum(
    items: &[BotItem],
    episode: Option<&JournalEpisodeRecord>,
    tail_items: &[JournalItemRecord],
) -> Option<String> {
    let items_section = format_active_items_section(items);
    let episode_section = format_episode_section(episode, tail_items);

    if items_section.is_none() && episode_section.is_none() {
        return None;
    }

    let mut out = String::from(
        "[Krill: Execution epoch rollover context. MEMORY.md is already included above; do not repeat this header.]",
    );

    if let Some(sec) = items_section {
        out.push_str("\n\n");
        out.push_str(&sec);
    }

    if let Some(sec) = episode_section {
        let header_and_items_chars = out.chars().count();
        let avail =
            MAX_ROLLOVER_ADDENDUM_CHARS.saturating_sub(header_and_items_chars.saturating_add(2));
        if avail >= 64 {
            out.push_str("\n\n");
            let truncated = truncate_chars(&sec, avail);
            out.push_str(&truncated);
        }
    }

    Some(truncate_chars(&out, MAX_ROLLOVER_ADDENDUM_CHARS))
}

fn format_active_items_section(items: &[BotItem]) -> Option<String> {
    let mut selected: Vec<&BotItem> = items
        .iter()
        .filter(|item| {
            matches!(
                item.status,
                BotItemStatus::Working | BotItemStatus::Waiting | BotItemStatus::NeedsYou
            )
        })
        .collect();
    if selected.is_empty() {
        return None;
    }

    // Prioritize items needing owner attention, then active workers, then waiting.
    selected.sort_by_key(|item| {
        let priority = match item.status {
            BotItemStatus::NeedsYou => 0_u8,
            BotItemStatus::Working => 1_u8,
            BotItemStatus::Waiting => 2_u8,
            _ => 3_u8,
        };
        (priority, std::cmp::Reverse(item.last_activity_at_ms))
    });
    selected.truncate(MAX_ROLLOVER_ACTIVE_ITEMS);

    let mut section = String::from("## Active work items");
    let mut used_chars = section.chars().count();
    let mut count = 0_usize;

    for item in selected {
        let title = normalize_inline_chars(&item.title, MAX_ITEM_LINE_CHARS);
        let status = item.status.as_str();
        let mut line = format!("\n- #{} [{status}] {title}", item.number);
        if item.status == BotItemStatus::Waiting
            && let Some(reason) = item
                .waiting_reason
                .as_deref()
                .map(|r| normalize_inline_chars(r, 60))
                .filter(|r| !r.is_empty())
        {
            write!(line, " ({reason})").ok();
        }
        let line_chars = line.chars().count();
        if count > 0 && used_chars.saturating_add(line_chars) > MAX_ROLLOVER_ITEMS_CHARS {
            break;
        }
        let bounded = truncate_chars(&line, MAX_ROLLOVER_ITEMS_CHARS.saturating_sub(used_chars));
        if bounded.is_empty() {
            break;
        }
        used_chars = used_chars.saturating_add(bounded.chars().count());
        section.push_str(&bounded);
        count = count.saturating_add(1);
    }

    (count > 0).then_some(section)
}

fn format_episode_section(
    episode: Option<&JournalEpisodeRecord>,
    tail_items: &[JournalItemRecord],
) -> Option<String> {
    let summary = episode
        .filter(|ep| ep.trigger_reason != EpisodeTriggerReason::ManualClear)
        .map(|ep| clamp_utf8_bytes(ep.summary_text.trim(), MAX_EPISODE_SUMMARY_BYTES))
        .filter(|s| !s.is_empty());

    let filtered_tail: Vec<&JournalItemRecord> =
        tail_items.iter().filter(|r| is_conv_item(r)).collect();
    let tail_slice = if filtered_tail.len() > MAX_ROLLOVER_TAIL_TURNS {
        let skip = filtered_tail.len().saturating_sub(MAX_ROLLOVER_TAIL_TURNS);
        filtered_tail.get(skip..).unwrap_or(&[])
    } else {
        filtered_tail.as_slice()
    };

    if summary.is_none() && tail_slice.is_empty() {
        return None;
    }

    let mut section = String::from("## Previous epoch context");
    if let Some(ep) = episode {
        write!(
            section,
            "\nEpoch #{} ended due to {}",
            ep.epoch_seq,
            ep.trigger_reason.as_str()
        )
        .ok();
        if let Some(pct) = ep.context_usage_pct {
            write!(section, " ({pct}% context used)").ok();
        }
        section.push('.');
    }

    if let Some(sum) = summary {
        section.push_str("\nSummary:\n");
        section.push_str(sum);
    }

    if !tail_slice.is_empty() {
        section.push_str("\nRecent turns:");
        for item in tail_slice {
            let role = role_label(item.kind);
            let text = normalize_inline_chars(&item.text, MAX_EXCERPT_MSG_CHARS);
            if text.is_empty() {
                continue;
            }
            write!(section, "\n- {role}: {text}").ok();
        }
    }

    Some(section)
}

fn is_conv_item(item: &JournalItemRecord) -> bool {
    matches!(
        item.kind,
        JournalItemKind::User | JournalItemKind::Assistant
    ) && !item.kind.is_divider()
        && !item.tool_name.starts_with(DIVIDER_TOOL_PREFIX)
        && !item.text.trim().is_empty()
}

const fn role_label(kind: JournalItemKind) -> &'static str {
    match kind {
        JournalItemKind::User => "User",
        _ => "Assistant",
    }
}

fn normalize_inline_chars(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 1 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

fn candidate_clis(preferred_agent_id: &str) -> Vec<&'static str> {
    let canonical = krill_proto::agent::canonical_id(preferred_agent_id.trim());
    let mut list = Vec::with_capacity(SUMMARY_CANDIDATE_CLIS.len());
    if let Some(&preferred) = SUMMARY_CANDIDATE_CLIS.iter().find(|&&cli| cli == canonical) {
        list.push(preferred);
    }
    for cli in SUMMARY_CANDIDATE_CLIS {
        if !list.contains(&cli) {
            list.push(cli);
        }
    }
    list
}

fn is_batch_script(program: &Path) -> bool {
    program
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn collapse_newlines_to_single_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_newline = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n') {
            if !prev_newline {
                out.push(' ');
                prev_newline = true;
            }
        } else {
            out.push(ch);
            prev_newline = false;
        }
    }
    out
}

fn build_summary_cli_args(cli: &str, program: &Path, prompt: &str) -> (Vec<String>, bool) {
    match cli {
        "claude" => (
            vec![
                "-p".to_owned(),
                "--output-format".to_owned(),
                "text".to_owned(),
                "--no-session-persistence".to_owned(),
                "--tools".to_owned(),
                String::new(),
            ],
            true,
        ),
        "codex" => (
            vec![
                "exec".to_owned(),
                "--skip-git-repo-check".to_owned(),
                "--sandbox".to_owned(),
                "read-only".to_owned(),
                "-".to_owned(),
            ],
            true,
        ),
        "agy" => {
            let prompt_arg = if is_batch_script(program) {
                collapse_newlines_to_single_spaces(prompt)
            } else {
                prompt.to_owned()
            };
            (
                vec![
                    "--output-format".to_owned(),
                    "text".to_owned(),
                    "--disable-slash-commands".to_owned(),
                    "--print-timeout".to_owned(),
                    "15s".to_owned(),
                    "--effort".to_owned(),
                    "low".to_owned(),
                    format!("-p={prompt_arg}"),
                ],
                false,
            )
        }
        "gemini" => (vec!["-p".to_owned(), String::new()], true),
        _ => (Vec::new(), true),
    }
}

fn build_episode_summary_prompt(items: &[&JournalItemRecord]) -> String {
    let mut transcript = String::new();
    let mut used_chars = 0_usize;
    let mut lines: Vec<String> = Vec::new();
    for item in items.iter().rev() {
        let role = role_label(item.kind);
        let text = normalize_inline_chars(&item.text, 600);
        if text.is_empty() {
            continue;
        }
        let line = format!("{role}: {text}");
        let cost = line.chars().count().saturating_add(1);
        if used_chars.saturating_add(cost) > SUMMARY_PROMPT_INPUT_CHARS {
            break;
        }
        used_chars = used_chars.saturating_add(cost);
        lines.push(line);
    }
    lines.reverse();
    for line in lines {
        if !transcript.is_empty() {
            transcript.push('\n');
        }
        transcript.push_str(&line);
    }

    format!(
        "Summarize the following conversation epoch in concise plain text (max 1500 bytes, no preamble, no tools).\n\
Include three short sections:\n\
- Key decisions\n\
- Active context\n\
- Open questions\n\n\
Conversation:\n\
{transcript}"
    )
}

fn try_cli_episode_summary(
    preferred_agent_id: &str,
    items: &[&JournalItemRecord],
    cli_override: Option<&Path>,
) -> Option<String> {
    let prompt = build_episode_summary_prompt(items);
    let cwd = title_gen::isolated_temp_dir("krill-bot-rollover").ok()?;

    if let Some(override_bin) = cli_override {
        return title_gen::run_oneshot_cli(
            override_bin,
            &[],
            Some(&prompt),
            &cwd,
            EPISODE_SUMMARY_TIMEOUT,
            SUMMARY_MAX_STDOUT_BYTES,
        )
        .ok();
    }

    if cfg!(test)
        || krill_log::is_test_process()
        || std::env::var_os("KRILL_TEST_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")
    {
        return None;
    }

    for cli in candidate_clis(preferred_agent_id) {
        let Some(binary) = title_gen::resolve_cli_binary(cli) else {
            continue;
        };
        let (args, pipe_stdin) = build_summary_cli_args(cli, &binary, &prompt);
        let stdin_prompt = pipe_stdin.then_some(prompt.as_str());
        if let Ok(raw) = title_gen::run_oneshot_cli(
            &binary,
            &args,
            stdin_prompt,
            &cwd,
            EPISODE_SUMMARY_TIMEOUT,
            SUMMARY_MAX_STDOUT_BYTES,
        ) && !raw.trim().is_empty()
        {
            return Some(raw);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::SessionId;
    use krill_proto::bots::BotId;

    fn make_item(
        seq: u64,
        kind: JournalItemKind,
        text: &str,
        tool_name: &str,
    ) -> JournalItemRecord {
        JournalItemRecord {
            seq,
            session_id: SessionId(1),
            item_key: format!("k-{seq}"),
            turn_id: format!("t-{seq}"),
            fence: 1,
            kind,
            text: text.to_owned(),
            title: String::new(),
            tool_name: tool_name.to_owned(),
            tool_id: String::new(),
            file_path: String::new(),
            is_error: false,
            multi_select: false,
            options: Vec::new(),
            meta_json: "{}".to_owned(),
            created_at_ms: 1_000 + seq,
            updated_at_ms: 1_000 + seq,
        }
    }

    fn make_usage(
        input: u64,
        cache_create: u64,
        cache_read: u64,
        window: u64,
    ) -> ContextUsageSnapshot {
        ContextUsageSnapshot {
            input_tokens: input,
            cache_creation_input_tokens: cache_create,
            cache_read_input_tokens: cache_read,
            output_tokens: 500,
            context_window_tokens: window,
            model: "claude-sonnet-4-6".to_owned(),
            captured_at_ms: 1_000,
        }
    }

    fn make_bot_item(number: u64, status: BotItemStatus, title: &str) -> BotItem {
        BotItem {
            uid: format!("uid-{number}"),
            number,
            owner_bot_id: BotId::new("bot-test").unwrap(),
            title: title.to_owned(),
            description: None,
            done_means: None,
            status,
            close_note: None,
            links: Vec::new(),
            events: Vec::new(),
            snoozed_until_ms: None,
            version: 1,
            last_activity_at_ms: 1_000 + number,
            created_at_ms: 1_000,
            updated_at_ms: 1_000 + number,
            closed_at_ms: None,
            waiting_reason: (status == BotItemStatus::Waiting).then(|| "waiting for CI".to_owned()),
            waiting_since_ms: None,
        }
    }

    #[test]
    fn context_usage_pct_and_threshold_boundary_74_vs_75() {
        let u74 = make_usage(40_000, 14_000, 20_000, 100_000);
        let u74_9 = make_usage(40_000, 14_999, 20_000, 100_000);
        let u75 = make_usage(40_000, 15_000, 20_000, 100_000);
        let u_zero = make_usage(10_000, 0, 0, 0);

        assert_eq!(context_usage_pct(&u74), Some(74));
        assert_eq!(context_usage_pct(&u74_9), Some(74));
        assert_eq!(context_usage_pct(&u75), Some(75));
        assert_eq!(context_usage_pct(&u_zero), None);

        let policy = RolloverPolicy::default();
        let base = RolloverCheckInput {
            session_kind: BotSessionKind::Home,
            engine_mode: BotEngineMode::Structured,
            is_command: false,
            has_pending_provider_handoff: false,
            context_usage: Some(&u74),
            last_activity_at_ms: 10_000,
            now_ms: 15_000,
            has_epoch_messages: true,
        };
        assert_eq!(evaluate_rollover(&base, policy), None);
        assert_eq!(
            evaluate_rollover(
                &RolloverCheckInput {
                    context_usage: Some(&u74_9),
                    ..base
                },
                policy
            ),
            None
        );
        assert_eq!(
            evaluate_rollover(
                &RolloverCheckInput {
                    context_usage: Some(&u75),
                    ..base
                },
                policy
            ),
            Some(RolloverDecision {
                reason: EpisodeTriggerReason::ContextLimit,
                context_usage_pct: Some(75),
            })
        );
    }

    #[test]
    fn idle_gap_4h_triggers_and_empty_epoch_prevents_duplicate_rollover() {
        let policy = RolloverPolicy::default();
        let start = 1_000_000;
        let just_under = RolloverCheckInput {
            session_kind: BotSessionKind::Home,
            engine_mode: BotEngineMode::Structured,
            is_command: false,
            has_pending_provider_handoff: false,
            context_usage: None,
            last_activity_at_ms: start,
            now_ms: start + DEFAULT_IDLE_GAP_ROLLOVER_MS - 1,
            has_epoch_messages: true,
        };
        assert_eq!(evaluate_rollover(&just_under, policy), None);

        let at_gap = RolloverCheckInput {
            now_ms: start + DEFAULT_IDLE_GAP_ROLLOVER_MS,
            ..just_under
        };
        assert_eq!(
            evaluate_rollover(&at_gap, policy),
            Some(RolloverDecision {
                reason: EpisodeTriggerReason::IdleGap,
                context_usage_pct: None,
            })
        );

        let empty_epoch = RolloverCheckInput {
            has_epoch_messages: false,
            ..at_gap
        };
        assert_eq!(evaluate_rollover(&empty_epoch, policy), None);
    }

    #[test]
    fn evaluate_rollover_respects_policy_kind_mode_command_and_handoff_guards() {
        let u80 = make_usage(80_000, 0, 0, 100_000);
        let base = RolloverCheckInput {
            session_kind: BotSessionKind::Home,
            engine_mode: BotEngineMode::Structured,
            is_command: false,
            has_pending_provider_handoff: false,
            context_usage: Some(&u80),
            last_activity_at_ms: 1_000,
            now_ms: 1_000 + DEFAULT_IDLE_GAP_ROLLOVER_MS,
            has_epoch_messages: true,
        };

        assert_eq!(
            evaluate_rollover(
                &base,
                RolloverPolicy {
                    enabled: false,
                    ..RolloverPolicy::default()
                }
            ),
            None
        );
        assert_eq!(
            evaluate_rollover(
                &RolloverCheckInput {
                    session_kind: BotSessionKind::Chat,
                    ..base
                },
                RolloverPolicy::default()
            ),
            None
        );
        assert_eq!(
            evaluate_rollover(
                &RolloverCheckInput {
                    engine_mode: BotEngineMode::Pty,
                    ..base
                },
                RolloverPolicy::default()
            ),
            None
        );
        assert_eq!(
            evaluate_rollover(
                &RolloverCheckInput {
                    is_command: true,
                    ..base
                },
                RolloverPolicy::default()
            ),
            None
        );
        assert_eq!(
            evaluate_rollover(
                &RolloverCheckInput {
                    has_pending_provider_handoff: true,
                    ..base
                },
                RolloverPolicy::default()
            ),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn summarize_episode_uses_cli_override_and_falls_back_on_failure_and_timeout() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Instant;

        let dir = std::env::temp_dir().join(format!(
            "krill-rollover-sum-test-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let items = vec![
            make_item(1, JournalItemKind::User, "배포 계획 정리해줘", ""),
            make_item(
                2,
                JournalItemKind::Assistant,
                "1단계 완료, 2단계 검증 진행 중입니다.",
                "",
            ),
            make_item(
                3,
                JournalItemKind::ContextRollover,
                "divider ignored",
                DIVIDER_TOOL_PREFIX,
            ),
        ];

        // 1. Happy path CLI summarizer.
        let ok_script = dir.join("ok.sh");
        fs::write(
            &ok_script,
            "#!/bin/sh\ncat >/dev/null\nprintf -- '- Key decisions: keep single chat\\n- Active context: phase 2\\n'\n",
        )
        .unwrap();
        let mut p = fs::metadata(&ok_script).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(&ok_script, p).unwrap();
        let cli_sum = summarize_episode("claude", &items, Some(&ok_script));
        assert!(cli_sum.contains("keep single chat"));

        // 2. Failing CLI falls back deterministically.
        let fail_script = dir.join("fail.sh");
        fs::write(&fail_script, "#!/bin/sh\nexit 1\n").unwrap();
        let mut p2 = fs::metadata(&fail_script).unwrap().permissions();
        p2.set_mode(0o755);
        fs::set_permissions(&fail_script, p2).unwrap();
        let fallback = summarize_episode("claude", &items, Some(&fail_script));
        assert!(fallback.contains("배포 계획 정리해줘"));
        assert!(fallback.contains("1단계 완료, 2단계 검증 진행 중입니다."));
        assert!(!fallback.contains("divider ignored"));

        // 3. Offline / no CLI falls back deterministically.
        let offline = summarize_episode("claude", &items, None);
        assert!(offline.contains("배포 계획 정리해줘"));
        assert!(offline.len() <= MAX_EPISODE_SUMMARY_BYTES);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn deterministic_summary_is_utf8_safe_and_bounded_under_2kb() {
        let long_ko = "가나다라마바사아자차카타파하".repeat(80);
        let items: Vec<JournalItemRecord> = (1..=12)
            .map(|i| {
                make_item(
                    i,
                    if i % 2 == 1 {
                        JournalItemKind::User
                    } else {
                        JournalItemKind::Assistant
                    },
                    &long_ko,
                    "",
                )
            })
            .collect();
        let refs: Vec<&JournalItemRecord> = items.iter().collect();
        let summary = build_deterministic_summary(&refs);
        assert!(!summary.is_empty());
        assert!(summary.len() <= MAX_EPISODE_SUMMARY_BYTES);
        assert!(std::str::from_utf8(summary.as_bytes()).is_ok());
    }

    #[test]
    fn rollover_context_addendum_includes_active_items_summary_tail_and_excludes_dividers() {
        let bot_items = vec![
            make_bot_item(1, BotItemStatus::Done, "finished item"),
            make_bot_item(2, BotItemStatus::Canceled, "canceled item"),
            make_bot_item(3, BotItemStatus::Planned, "planned item"),
            make_bot_item(4, BotItemStatus::Working, "implement rollover"),
            make_bot_item(5, BotItemStatus::Waiting, "awaiting review"),
            make_bot_item(6, BotItemStatus::NeedsYou, "approve threshold"),
        ];

        let ep = JournalEpisodeRecord {
            id: 1,
            bot_id: BotId::new("bot-test").unwrap(),
            session_id: SessionId(1),
            epoch_seq: 1,
            started_at_ms: 1_000,
            ended_at_ms: 2_000,
            trigger_reason: EpisodeTriggerReason::ContextLimit,
            summary_text: "Key decision: single chat timeline.".to_owned(),
            item_seq_start: 1,
            item_seq_end: 8,
            context_usage_pct: Some(78),
        };
        let tail = vec![
            make_item(1, JournalItemKind::User, "old msg 1", ""),
            make_item(2, JournalItemKind::Assistant, "old msg 2", ""),
            make_item(3, JournalItemKind::User, "msg 3", ""),
            make_item(
                4,
                JournalItemKind::ContextRollover,
                "ROLLOVER_DIVIDER_TEXT",
                "krill:divider:context_rollover",
            ),
            make_item(5, JournalItemKind::Assistant, "msg 4", ""),
            make_item(6, JournalItemKind::User, "msg 5", ""),
            make_item(7, JournalItemKind::Assistant, "msg 6", ""),
            make_item(8, JournalItemKind::User, "msg 7", ""),
            make_item(9, JournalItemKind::Assistant, "latest msg 8", ""),
        ];

        let addendum = build_rollover_context_addendum(&bot_items, Some(&ep), &tail).unwrap();
        assert!(addendum.chars().count() <= MAX_ROLLOVER_ADDENDUM_CHARS);
        assert!(addendum.contains("#6 [needs_you] approve threshold"));
        assert!(addendum.contains("#4 [working] implement rollover"));
        assert!(addendum.contains("#5 [waiting] awaiting review (waiting for CI)"));
        assert!(!addendum.contains("finished item"));
        assert!(!addendum.contains("canceled item"));
        assert!(!addendum.contains("planned item"));
        assert!(addendum.contains("Key decision: single chat timeline."));
        assert!(addendum.contains("latest msg 8"));
        assert!(!addendum.contains("ROLLOVER_DIVIDER_TEXT"));
        assert!(!addendum.contains("old msg 1"));

        // Verify MAX_ROLLOVER_ACTIVE_ITEMS cap (10) when more than 10 active items exist.
        let many_items: Vec<BotItem> = (1..=20)
            .map(|n| make_bot_item(n, BotItemStatus::Working, &format!("task {n}")))
            .collect();
        let capped = build_rollover_context_addendum(&many_items, Some(&ep), &tail).unwrap();
        let item_lines = capped.lines().filter(|l| l.starts_with("- #")).count();
        assert_eq!(item_lines, MAX_ROLLOVER_ACTIVE_ITEMS);

        // Manual clear episode omits summary text.
        let manual_ep = JournalEpisodeRecord {
            trigger_reason: EpisodeTriggerReason::ManualClear,
            ..ep
        };
        let manual_add = build_rollover_context_addendum(&[], Some(&manual_ep), &[]);
        assert!(manual_add.is_none());
    }
}
