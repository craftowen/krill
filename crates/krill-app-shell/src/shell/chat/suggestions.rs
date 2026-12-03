//! Contextual follow-up prompt suggestion chips shown below the latest idle assistant turn.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::i18n::{Language, Message};
use krill_app_core::ui;
use krill_proto::agent_history::{ChatItem, ChatItemKind};

use super::super::{PaneId, Shell};
use super::turn_diff::{self, TurnDiffSummary};
use super::{ChatKey, body};

const MAX_SUGGESTIONS: usize = 3;
const MAX_EXPLICIT_SUGGESTION_CHARS: usize = 120;
const MIN_GENERAL_REPLY_CHARS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptSuggestion {
    pub label: String,
    pub prompt: String,
}

fn push_unique(out: &mut Vec<PromptSuggestion>, label: &str, prompt: &str) {
    let label = label.trim().to_owned();
    let prompt = prompt.trim().to_owned();
    if label.is_empty() || prompt.is_empty() || out.len() >= MAX_SUGGESTIONS {
        return;
    }
    let key = prompt.to_ascii_lowercase();
    if out
        .iter()
        .any(|existing| existing.prompt.to_ascii_lowercase() == key)
    {
        return;
    }
    out.push(PromptSuggestion { label, prompt });
}

fn push_msg(out: &mut Vec<PromptSuggestion>, msg: &'static Message, lang: Language) {
    let text = msg.in_language(lang);
    push_unique(out, text, text);
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

/// Parses explicit suggestion directives from assistant text:
/// - `[suggestion: ...]`
/// - `<!-- suggestion: ... -->`
/// - fenced ` ```suggestions ` block (JSON array or bullet list)
pub(super) fn parse_explicit_suggestions(text: &str) -> Vec<PromptSuggestion> {
    let mut out = Vec::new();

    // 1. Fenced ```suggestions blocks.
    for seg in body::parse_chat_segments_cached(text).iter() {
        if let body::ChatBodySegment::Code { lang, code } = seg {
            let tag = lang
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| matches!(c, '{' | '}' | '"' | '\''))
                .to_ascii_lowercase();
            if !matches!(tag.as_str(), "suggestions" | "suggestion" | "followups") {
                continue;
            }
            let trimmed = code.trim();
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
                && let Some(arr) = val.as_array()
            {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let clean = truncate_chars(s.trim(), MAX_EXPLICIT_SUGGESTION_CHARS);
                        push_unique(&mut out, &clean, &clean);
                    } else if let Some(obj) = item.as_object() {
                        let prompt = obj
                            .get("prompt")
                            .or_else(|| obj.get("text"))
                            .or_else(|| obj.get("label"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let label = obj
                            .get("label")
                            .or_else(|| obj.get("title"))
                            .and_then(serde_json::Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(prompt);
                        if !prompt.is_empty() {
                            let lbl = truncate_chars(label, MAX_EXPLICIT_SUGGESTION_CHARS);
                            let prm = truncate_chars(prompt, MAX_EXPLICIT_SUGGESTION_CHARS);
                            push_unique(&mut out, &lbl, &prm);
                        }
                    }
                    if out.len() >= MAX_SUGGESTIONS {
                        return out;
                    }
                }
                continue;
            }
            for line in trimmed.lines() {
                let candidate = line
                    .trim()
                    .trim_start_matches(['-', '*', '•'])
                    .trim()
                    .trim_matches('"')
                    .trim();
                if !candidate.is_empty() {
                    let clean = truncate_chars(candidate, MAX_EXPLICIT_SUGGESTION_CHARS);
                    push_unique(&mut out, &clean, &clean);
                }
                if out.len() >= MAX_SUGGESTIONS {
                    return out;
                }
            }
        }
    }

    // 2. Inline `[suggestion: ...]` and `<!-- suggestion: ... -->` directives.
    let lower = text.to_ascii_lowercase();
    let mut cursor = 0usize;
    while cursor < lower.len() && out.len() < MAX_SUGGESTIONS {
        let Some(rel_bracket) = lower.get(cursor..).and_then(|s| s.find("[suggestion:")) else {
            break;
        };
        let start = cursor + rel_bracket + "[suggestion:".len();
        let Some(rel_end) = text.get(start..).and_then(|s| s.find(']')) else {
            break;
        };
        if let Some(raw) = text.get(start..start + rel_end) {
            let clean = truncate_chars(raw.trim(), MAX_EXPLICIT_SUGGESTION_CHARS);
            push_unique(&mut out, &clean, &clean);
        }
        cursor = start + rel_end + 1;
    }

    let mut html_cursor = 0usize;
    while html_cursor < lower.len() && out.len() < MAX_SUGGESTIONS {
        let Some(rel_open) = lower
            .get(html_cursor..)
            .and_then(|s| s.find("<!-- suggestion:"))
        else {
            break;
        };
        let start = html_cursor + rel_open + "<!-- suggestion:".len();
        let Some(rel_close) = text.get(start..).and_then(|s| s.find("-->")) else {
            break;
        };
        if let Some(raw) = text.get(start..start + rel_close) {
            let clean = truncate_chars(raw.trim(), MAX_EXPLICIT_SUGGESTION_CHARS);
            push_unique(&mut out, &clean, &clean);
        }
        html_cursor = start + rel_close + 3;
    }

    out
}

fn turn_has_errors(assistant_text: &str, turn_items: &[Arc<ChatItem>]) -> bool {
    if turn_items.iter().any(|item| {
        matches!(item.kind, ChatItemKind::ToolResult | ChatItemKind::ToolCall) && item.is_error
    }) {
        return true;
    }
    let lower = assistant_text.to_ascii_lowercase();
    [
        "test result: failed",
        "tests failed",
        "failing test",
        "assertion failed",
        "assertionerror",
        "error[e",
        "compilation failed",
        "build failed",
        "panicked at",
        "traceback (most recent call last)",
        "exit code 1",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn turn_presents_plan_or_options(assistant_text: &str) -> bool {
    let lower = assistant_text.to_ascii_lowercase();
    let has_keyword = [
        "## plan",
        "### plan",
        "implementation plan",
        "proposed plan",
        "next steps:",
        "option 1",
        "option a",
        "approach 1",
        "alternatives:",
        "which option",
        "would you like me to proceed",
        "shall i proceed",
        "should i proceed",
        "ready to proceed",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if has_keyword {
        return true;
    }
    let numbered_lines = assistant_text
        .lines()
        .filter(|line| {
            let t = line.trim_start();
            t.starts_with("1. ") || t.starts_with("2. ") || t.starts_with("3. ")
        })
        .count();
    numbered_lines >= 2 && assistant_text.trim_end().ends_with('?')
}

fn turn_has_code_blocks(assistant_text: &str) -> bool {
    assistant_text.contains("```") || assistant_text.contains("~~~")
}

/// Derives 2-3 contextual, localized follow-up suggestions from the latest completed assistant turn.
pub(super) fn derive_suggestions(
    assistant_text: &str,
    turn_items: &[Arc<ChatItem>],
    diff_summary: Option<&TurnDiffSummary>,
    lang: Language,
) -> Vec<PromptSuggestion> {
    let mut out = parse_explicit_suggestions(assistant_text);
    if out.len() >= 2 {
        out.truncate(MAX_SUGGESTIONS);
        return out;
    }

    let has_edits = diff_summary.is_some_and(|d| !d.is_empty());
    let has_errors = turn_has_errors(assistant_text, turn_items);
    let has_plan = turn_presents_plan_or_options(assistant_text);
    let has_code = turn_has_code_blocks(assistant_text);

    if has_errors {
        push_msg(&mut out, &ctext::SUGGESTION_FIX_TESTS, lang);
        push_msg(&mut out, &ctext::SUGGESTION_EXPLAIN_ROOT_CAUSE, lang);
        if has_edits {
            push_msg(&mut out, &ctext::SUGGESTION_REVIEW_DIFF, lang);
        } else {
            push_msg(&mut out, &ctext::SUGGESTION_VERIFY_FIX, lang);
        }
    } else if has_edits {
        push_msg(&mut out, &ctext::SUGGESTION_RUN_TESTS, lang);
        push_msg(&mut out, &ctext::SUGGESTION_REVIEW_DIFF, lang);
        push_msg(&mut out, &ctext::SUGGESTION_COMMIT_CHANGES, lang);
    } else if has_plan {
        push_msg(&mut out, &ctext::SUGGESTION_PROCEED_PLAN, lang);
        push_msg(&mut out, &ctext::SUGGESTION_SHOW_ALTERNATIVES, lang);
    } else if has_code {
        push_msg(&mut out, &ctext::SUGGESTION_EXPLAIN_CODE, lang);
        push_msg(&mut out, &ctext::SUGGESTION_ADD_TESTS, lang);
    } else if assistant_text.trim().chars().count() >= MIN_GENERAL_REPLY_CHARS {
        push_msg(&mut out, &ctext::SUGGESTION_SUMMARIZE_NEXT, lang);
        push_msg(&mut out, &ctext::SUGGESTION_EXPLAIN_CODE, lang);
    }

    out.truncate(MAX_SUGGESTIONS);
    out
}

impl Shell {
    pub(super) fn apply_suggestion_chip(
        &mut self,
        key: &ChatKey,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat.side_chat_mode.remove(key);
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        self.chat.editing_queued_saved_draft.remove(key);
        let input = self.ensure_chat_input(key.clone(), window, cx);
        input.update(cx, |state, cx| {
            state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
            state.set_value(prompt, window, cx);
        });
        if self.chat_submit_blocked_reason(key, cx).is_none() {
            self.submit_chat_prompt(key, window, cx);
        }
        cx.notify();
    }

    pub(super) fn render_suggestion_chips(
        &self,
        pane: PaneId,
        key: &ChatKey,
        abs_idx: usize,
        palette: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let log = self.chat.logs.get(key)?;
        let turn_slice = turn_diff::turn_slice_for_assistant(log.base_index, &log.items, abs_idx)?;
        let assistant_item = turn_slice.last()?;
        if assistant_item.kind != ChatItemKind::Assistant {
            return None;
        }
        let diff_summary = turn_diff::extract_turn_diff_from_slice(turn_slice);
        let lang = krill_app_core::i18n::language();
        let chips = derive_suggestions(
            &assistant_item.text,
            turn_slice,
            diff_summary.as_ref(),
            lang,
        );
        if chips.is_empty() {
            return None;
        }

        let border = palette.border;
        let bg = palette.secondary;
        let fg = palette.secondary_foreground;
        let muted_fg = palette.muted_foreground;
        let hover_bg = palette.accent;
        let hover_border = palette.ring;

        let mut chip_els = Vec::with_capacity(chips.len());
        for (chip_idx, chip) in chips.into_iter().enumerate() {
            let chip_key = key.clone();
            let chip_prompt = chip.prompt;
            chip_els.push(
                div()
                    .id(SharedString::from(format!(
                        "chat-suggestion-chip-{}-{abs_idx}-{chip_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-suggestion-chip".into())
                    .role(gpui::Role::Button)
                    .aria_label(chip.label.clone())
                    .tab_index(0)
                    .cursor_pointer()
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                    .focus_visible(move |s| s.bg(hover_bg).border_color(hover_border))
                    .px_2p5()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(ui::TEXT_XS)
                    .text_color(fg)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.apply_suggestion_chip(&chip_key, chip_prompt.clone(), window, cx);
                    }))
                    .child(
                        gpui_component::Icon::new(IconName::CornerDownRight)
                            .size(px(ui::ICON_XS))
                            .text_color(muted_fg),
                    )
                    .child(chip.label),
            );
        }

        Some(
            div()
                .id(SharedString::from(format!(
                    "chat-suggestion-chips-{}-{abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-suggestion-chips".into())
                .aria_label(ctext::SUGGESTIONS_ARIA_LABEL.get())
                .mt_2()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .children(chip_els)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant(text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: text.to_owned(),
            ..ChatItem::default()
        })
    }

    fn tool_error(text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolResult,
            is_error: true,
            text: text.to_owned(),
            ..ChatItem::default()
        })
    }

    #[test]
    fn derives_edit_turn_suggestions_in_en_and_ko() {
        let diff = TurnDiffSummary {
            files: vec![turn_diff::TurnDiffFile {
                path: "src/lib.rs".into(),
                added: 4,
                deleted: 1,
                is_new: false,
            }],
            total_added: 4,
            total_deleted: 1,
        };
        let items = vec![assistant("Updated lib.rs")];
        let en = derive_suggestions("Updated lib.rs", &items, Some(&diff), Language::En);
        assert_eq!(en.len(), 3);
        assert_eq!(en[0].label, "Run tests");
        assert_eq!(en[1].label, "Review diff");
        assert_eq!(en[2].label, "Commit changes");

        let ko = derive_suggestions("Updated lib.rs", &items, Some(&diff), Language::Ko);
        assert_eq!(ko.len(), 3);
        assert_eq!(ko[0].label, "테스트 실행해줘");
    }

    #[test]
    fn derives_error_and_plan_suggestions() {
        let err_items = vec![tool_error("assertion failed"), assistant("Tests failed.")];
        let err_chips = derive_suggestions("Tests failed.", &err_items, None, Language::En);
        assert_eq!(err_chips.len(), 3);
        assert_eq!(err_chips[0].label, "Fix failing tests");
        assert_eq!(err_chips[1].label, "Explain root cause");

        let plan_text =
            "## Plan\n1. Refactor parser\n2. Add unit tests\nWould you like me to proceed?";
        let plan_items = vec![assistant(plan_text)];
        let plan_chips = derive_suggestions(plan_text, &plan_items, None, Language::En);
        assert_eq!(plan_chips.len(), 2);
        assert_eq!(plan_chips[0].label, "Proceed with this plan");
        assert_eq!(plan_chips[1].label, "Show alternatives");
    }

    #[test]
    fn parses_explicit_inline_and_fenced_suggestions() {
        let inline = "Done!\n[suggestion: Benchmark startup]\n<!-- suggestion: Profile memory -->";
        let chips = derive_suggestions(inline, &[assistant(inline)], None, Language::En);
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].prompt, "Benchmark startup");
        assert_eq!(chips[1].prompt, "Profile memory");

        let fenced = "Here are options:\n```suggestions\n[{\"label\":\"Deploy\",\"prompt\":\"Deploy to staging\"},\"Check logs\"]\n```";
        let chips = parse_explicit_suggestions(fenced);
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].label, "Deploy");
        assert_eq!(chips[0].prompt, "Deploy to staging");
        assert_eq!(chips[1].prompt, "Check logs");
    }

    #[cfg(unix)]
    #[gpui::test]
    fn suggestion_chips_render_when_idle_hide_while_working_and_populate_composer_on_click(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::tests::{open, state_path};
        use gpui::{Modifiers, px, size};
        use krill_proto::SessionId;
        use krill_proto::agent_history::ChatPollSnapshot;
        use krill_proto::control::AgentState;

        struct Memory(krill_app_core::sidebar::Snapshot);
        impl krill_app_core::sidebar::Source for Memory {
            fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
                Ok(self.0.clone())
            }
        }

        const SESSION: SessionId = SessionId(882);
        let (shell, cx) = open(cx, state_path("suggestion-chips-ui"));
        shell.update(cx, |shell, cx| {
            shell.sidebar_collapsed = true;
            shell.panel_collapsed = true;
            let pane = shell.layout.focused().unwrap();
            shell.layout.set_session(pane, SESSION);
            shell.layout.set_chat_view(pane, true);
            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "refactor parser".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::ToolCall,
                            tool_name: "Edit".into(),
                            file_path: "src/parser.rs".into(),
                            text: "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -1 +1 @@\n-a\n+b"
                                .into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "Refactored parser cleanly.".into(),
                            ..Default::default()
                        },
                    ],
                    session_id: "suggestions-ui".into(),
                    transcript_path: "/fake/suggestions.jsonl".into(),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        cx.simulate_resize(size(px(800.), px(700.)));
        cx.run_until_parked();

        let set_state = |shell: &mut Shell, state: AgentState, cx: &mut Context<Shell>| {
            shell.sidebar.update(cx, |sidebar, cx| {
                sidebar.connect_source(
                    Arc::new(Memory(krill_app_core::sidebar::Snapshot {
                        sessions: vec![krill_app_core::sidebar::Session {
                            id: SESSION,
                            status: krill_proto::control::AgentStatus {
                                state,
                                agent: "claude".into(),
                                ..krill_proto::control::AgentStatus::UNKNOWN
                            },
                            worktree: None,
                            cwd: None,
                            account: None,
                        }],
                        trees: std::collections::BTreeMap::new(),
                    })),
                    cx,
                );
            });
            cx.notify();
        };

        // Idle latest assistant turn shows suggestion chips.
        assert!(cx.debug_bounds("chat-suggestion-chips").is_some());
        let chip = cx.debug_bounds("chat-suggestion-chip").unwrap();

        // While agent is Working, suggestion chips must NOT render.
        shell.update(cx, |shell, cx| {
            set_state(shell, AgentState::Working, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-suggestion-chips").is_none());

        // Back to idle -> chips return.
        shell.update(cx, |shell, cx| {
            set_state(shell, AgentState::Done, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-suggestion-chips").is_some());

        // Clicking a chip puts the suggestion into composer (and attempts submit).
        cx.simulate_click(chip.center(), Modifiers::default());
        cx.run_until_parked();
        let draft = shell.read_with(cx, |shell, cx| {
            let key = super::super::local_key(SESSION);
            shell
                .chat
                .inputs
                .get(&key)
                .map(|(input, _)| input.read(cx).value().to_string())
                .unwrap_or_default()
        });
        assert!(!draft.is_empty());

        // Respect setting native_chat_prompt_suggestions = false.
        cx.update(|_, cx| {
            krill_app_core::settings::edit(cx, |s| s.native_chat_prompt_suggestions = false);
        });
        shell.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-suggestion-chips").is_none());
    }
}
