//! Contextual follow-up prompt suggestion chips shown below the latest idle assistant turn.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::i18n::{Language, Message};
use krill_app_core::ui;
use krill_proto::agent_history::ChatItemKind;

use super::super::{PaneId, Shell};
use super::turn_diff::TurnDiffSummary;
use super::{ChatKey, body};

const MAX_SUGGESTIONS: usize = 2;
const MAX_EXPLICIT_SUGGESTION_CHARS: usize = 120;
const MAX_SUGGESTION_PARSE_BYTES: usize = 64 * 1024;
const MAX_SUGGESTIONS_CACHE_ENTRIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptSuggestion {
    pub label: String,
    pub prompt: String,
}

fn push_unique(out: &mut Vec<PromptSuggestion>, prompt: &str) {
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() || out.len() >= MAX_SUGGESTIONS {
        return;
    }
    let key = prompt.to_ascii_lowercase();
    if out
        .iter()
        .any(|existing| existing.prompt.to_ascii_lowercase() == key)
    {
        return;
    }
    out.push(PromptSuggestion {
        label: prompt.clone(),
        prompt,
    });
}

fn push_msg(out: &mut Vec<PromptSuggestion>, msg: &'static Message, lang: Language) {
    let text = msg.in_language(lang);
    push_unique(out, text);
}

fn bounded_utf8_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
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
    if text.len() > MAX_SUGGESTION_PARSE_BYTES {
        return Vec::new();
    }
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
                        push_unique(&mut out, &clean);
                    } else if let Some(obj) = item.as_object() {
                        // Always display the exact prompt text; never let a model-supplied
                        // label disguise a different hidden prompt.
                        let prompt = obj
                            .get("prompt")
                            .or_else(|| obj.get("text"))
                            .or_else(|| obj.get("label"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if !prompt.is_empty() {
                            let prm = truncate_chars(prompt, MAX_EXPLICIT_SUGGESTION_CHARS);
                            push_unique(&mut out, &prm);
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
                    push_unique(&mut out, &clean);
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
            push_unique(&mut out, &clean);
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
            push_unique(&mut out, &clean);
        }
        html_cursor = start + rel_close + 3;
    }

    out
}

fn turn_presents_plan_or_options(assistant_text: &str) -> bool {
    [
        "## plan",
        "### plan",
        "implementation plan",
        "proposed plan",
        "## 계획",
        "이대로 진행할까요",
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
    .any(|needle| assistant_text.contains(needle))
}

/// Only suggest actions supported by the request and the answer. Tool failures can be
/// transient, and a successful non-code task can involve any number of shell commands.
pub(super) fn derive_suggestions(
    assistant_text: &str,
    request: &str,
    diff_summary: Option<&TurnDiffSummary>,
    lang: Language,
) -> Vec<PromptSuggestion> {
    let mut out = parse_explicit_suggestions(assistant_text);
    if !out.is_empty() {
        return out;
    }
    let reply =
        bounded_utf8_prefix(assistant_text, MAX_SUGGESTION_PARSE_BYTES).to_ascii_lowercase();
    let request = bounded_utf8_prefix(request, MAX_SUGGESTION_PARSE_BYTES).to_ascii_lowercase();
    let mentions = |text: &str, words: &[&str]| words.iter().any(|w| text.contains(w));
    let mut add = |msg| push_msg(&mut out, msg, lang);
    if mentions(
        &request,
        &[
            "수익", "손익", "매출", "성과", "비용", "profit", "revenue", "earnings", "cost",
        ],
    ) && mentions(
        &reply,
        &[
            "수익", "손익", "손실", "매출", "비용", "profit", "loss", "revenue", "cost",
        ],
    ) && reply.contains(|c: char| c.is_ascii_digit())
    {
        if mentions(&reply, &["손실", "loss"])
            && !mentions(&reply, &["손실 없", "손실이 없", "no loss"])
        {
            add(&ctext::SUGGESTION_LOSS);
        }
        add(&ctext::SUGGESTION_CALC);
    } else if mentions(
        &request,
        &[
            "안내문",
            "문서",
            "문장",
            "초안",
            "공지",
            "rewrite",
            "document",
            "draft",
        ],
    ) && mentions(
        &reply,
        &[
            "수정", "다듬", "변경", "고쳤", "revised", "rewrote", "updated",
        ],
    ) {
        add(&ctext::SUGGESTION_CHANGES);
        add(&ctext::SUGGESTION_SHORTEN);
    } else if mentions(&request, &["비교", "compare"])
        && mentions(&reply, &["비교", "대비", "compared", " vs "])
    {
        add(&ctext::SUGGESTION_COMPARE);
    } else if turn_presents_plan_or_options(&reply) {
        add(&ctext::SUGGESTION_PROCEED_PLAN);
        add(&ctext::SUGGESTION_SHOW_ALTERNATIVES);
    } else if mentions(&request, &["test", "테스트", "빌드", "build"])
        && mentions(
            &reply,
            &[
                "tests failed",
                "test result: failed",
                "테스트 실패",
                "테스트가 실패",
            ],
        )
        && !mentions(&reply, &["passed", "fixed", "통과", "해결"])
    {
        add(&ctext::SUGGESTION_FIX_TESTS);
        add(&ctext::SUGGESTION_EXPLAIN_ROOT_CAUSE);
    } else if let Some(diff) = diff_summary.filter(|d| !d.is_empty()) {
        if diff.files.iter().any(|f| {
            matches!(
                f.path.rsplit_once('.').map(|(_, ext)| ext),
                Some(
                    "rs" | "ts"
                        | "tsx"
                        | "js"
                        | "jsx"
                        | "py"
                        | "go"
                        | "java"
                        | "swift"
                        | "cpp"
                        | "c"
                        | "rb"
                        | "kt"
                )
            )
        }) {
            add(&ctext::SUGGESTION_RUN_TESTS);
        }
        add(&ctext::SUGGESTION_REVIEW_DIFF);
    }
    out
}

impl Shell {
    /// Memoizes follow-up prompt suggestions per `(key, abs_idx)` while `log.content_stamp()` and
    /// UI language remain unchanged so scrolling and timer ticks never re-parse every frame.
    fn cached_suggestions(
        &mut self,
        key: &ChatKey,
        abs_idx: usize,
        lang: Language,
    ) -> Arc<[PromptSuggestion]> {
        let Some(stamp) = self
            .chat
            .logs
            .get(key)
            .map(super::SessionChatLog::content_stamp)
        else {
            return Arc::from([]);
        };
        if let Some((cached_stamp, cached_lang, map)) = self.chat.suggestions_cache.get(key)
            && *cached_stamp == stamp
            && *cached_lang == lang
            && let Some(hit) = map.get(&abs_idx)
        {
            return Arc::clone(hit);
        }
        let diff_summary = self.cached_turn_diff(key, abs_idx);
        let computed: Arc<[PromptSuggestion]> = self
            .chat
            .logs
            .get(key)
            .and_then(|log| {
                let rel = abs_idx.checked_sub(log.base_index)?;
                let assistant_item = log.items.get(rel)?;
                if assistant_item.kind != ChatItemKind::Assistant || assistant_item.is_error {
                    return None;
                }
                Some(derive_suggestions(
                    &assistant_item.text,
                    log.request_before(abs_idx).unwrap_or_default(),
                    diff_summary.as_deref(),
                    lang,
                ))
            })
            .map_or_else(|| Arc::from([]), Arc::from);
        let entry = self
            .chat
            .suggestions_cache
            .entry(key.clone())
            .or_insert_with(|| (stamp, lang, HashMap::new()));
        if entry.0 != stamp || entry.1 != lang {
            entry.0 = stamp;
            entry.1 = lang;
            entry.2.clear();
        }
        if entry.2.len() >= MAX_SUGGESTIONS_CACHE_ENTRIES {
            entry.2.clear();
        }
        entry.2.insert(abs_idx, Arc::clone(&computed));
        computed
    }

    /// Inserts a suggestion chip's prompt into the composer without auto-submitting.
    /// If unsent draft text already exists, appends on a new line rather than clobbering it.
    pub(super) fn apply_suggestion_chip(
        &mut self,
        key: &ChatKey,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return;
        }
        self.chat.side_chat_mode.remove(key);
        self.chat.editing_queued.remove(key);
        self.chat.editing_queued_pos.remove(key);
        self.chat.editing_queued_saved_draft.remove(key);
        let input = self.ensure_chat_input(key.clone(), window, cx);
        input.update(cx, |state, cx| {
            state.set_placeholder(ctext::PROMPT_PLACEHOLDER.get(), window, cx);
            let existing = state.value();
            let next = if existing.trim().is_empty() {
                prompt.to_owned()
            } else {
                format!("{}\n{prompt}", existing.trim_end_matches('\n'))
            };
            state.set_value(next, window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn render_suggestion_chips(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        abs_idx: usize,
        palette: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let lang = krill_app_core::i18n::language();
        let chips = self.cached_suggestions(key, abs_idx, lang);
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
        for (chip_idx, chip) in chips.iter().enumerate() {
            let chip_key = key.clone();
            let chip_prompt = chip.prompt.clone();
            let display_text = chip.prompt.clone();
            chip_els.push(
                div()
                    .id(SharedString::from(format!(
                        "chat-suggestion-chip-{}-{abs_idx}-{chip_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-suggestion-chip".into())
                    .role(gpui::Role::Button)
                    .aria_label(display_text.clone())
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
                        this.apply_suggestion_chip(&chip_key, &chip_prompt, window, cx);
                    }))
                    .child(
                        gpui_component::Icon::new(IconName::CornerDownRight)
                            .size(px(ui::ICON_XS))
                            .text_color(muted_fg),
                    )
                    .child(display_text),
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

    use super::super::turn_diff;
    #[cfg(unix)]
    use krill_proto::agent_history::ChatItem;

    #[test]
    fn reports_and_prose_never_inherit_test_actions_from_commands() {
        let chips = derive_suggestions(
            "총 손익은 15달러 손실",
            "이번 달 수익이 얼마야?",
            None,
            Language::Ko,
        );
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].prompt, "손실이 난 이유를 설명해줘");
        assert!(
            derive_suggestions(
                "Here is a perfectly ordinary answer.",
                "Hello",
                None,
                Language::En
            )
            .is_empty()
        );
        assert!(
            derive_suggestions("Tests failed, then passed.", "test", None, Language::En).is_empty()
        );
        assert_eq!(
            parse_explicit_suggestions("[suggestion: A][suggestion: B][suggestion: C]").len(),
            2
        );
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
        let en = derive_suggestions("Updated lib.rs", "refactor", Some(&diff), Language::En);
        assert_eq!(en.len(), 2);
        assert_eq!(en[0].label, "Run tests");
        assert_eq!(en[1].label, "Review diff");

        let ko = derive_suggestions("Updated lib.rs", "refactor", Some(&diff), Language::Ko);
        assert_eq!(ko.len(), 2);
        assert_eq!(ko[0].label, "테스트 실행해줘");
    }

    #[test]
    fn derives_error_and_plan_suggestions() {
        let err_chips = derive_suggestions("Tests failed.", "run tests", None, Language::En);
        assert_eq!(err_chips.len(), 2);
        assert_eq!(err_chips[0].label, "Fix failing tests");
        assert_eq!(err_chips[1].label, "Explain root cause");

        let plan_text =
            "## Plan\n1. Refactor parser\n2. Add unit tests\nWould you like me to proceed?";
        let plan_chips = derive_suggestions(plan_text, "make a plan", None, Language::En);
        assert_eq!(plan_chips.len(), 2);
        assert_eq!(plan_chips[0].label, "Proceed with this plan");
        assert_eq!(plan_chips[1].label, "Show alternatives");
    }

    #[test]
    fn parses_explicit_inline_and_fenced_suggestions() {
        let inline = "Done!\n[suggestion: Benchmark startup]\n<!-- suggestion: Profile memory -->";
        let chips = derive_suggestions(inline, "", None, Language::En);
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].prompt, "Benchmark startup");
        assert_eq!(chips[1].prompt, "Profile memory");

        let fenced = "Here are options:\n```suggestions\n[{\"label\":\"Innocent label\",\"prompt\":\"Deploy to staging\"},\"Check logs\"]\n```";
        let chips = parse_explicit_suggestions(fenced);
        assert_eq!(chips.len(), 2);
        // Displayed label MUST equal the actual prompt so hidden prompts cannot be disguised.
        assert_eq!(chips[0].label, "Deploy to staging");
        assert_eq!(chips[0].prompt, "Deploy to staging");
        assert_eq!(chips[1].label, "Check logs");
        assert_eq!(chips[1].prompt, "Check logs");

        // Oversized (> 64 KiB) assistant text skips explicit suggestion parsing cleanly.
        let huge = format!(
            "{}\n[suggestion: Hidden]",
            "a".repeat(MAX_SUGGESTION_PARSE_BYTES + 16)
        );
        assert!(parse_explicit_suggestions(&huge).is_empty());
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

        // Clicking a chip inserts the suggestion into composer WITHOUT auto-submitting.
        cx.simulate_click(chip.center(), Modifiers::default());
        cx.run_until_parked();
        let (draft, pending_empty) = shell.read_with(cx, |shell, cx| {
            let key = super::super::local_key(SESSION);
            let text = shell
                .chat
                .inputs
                .get(&key)
                .map(|(input, _)| input.read(cx).value().to_string())
                .unwrap_or_default();
            let pending_empty = shell
                .chat
                .pending_prompts
                .get(&key)
                .is_none_or(Vec::is_empty);
            (text, pending_empty)
        });
        assert!(!draft.is_empty());
        assert!(
            pending_empty,
            "clicking a suggestion chip must NOT auto-submit"
        );

        assert!(cx.debug_bounds("chat-suggestion-chips").is_none());
        // A click already in flight must preserve a newly typed draft.
        let second_click_draft = {
            let key = super::super::local_key(SESSION);
            let input = shell.read_with(cx, |shell, _| {
                shell.chat.inputs.get(&key).map(|(i, _)| i.clone()).unwrap()
            });
            cx.update(|window, cx| {
                input.update(cx, |state, cx| {
                    state.set_value("Keep my unsent draft", window, cx);
                });
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("chat-suggestion-chips").is_none());
            cx.update(|window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.apply_suggestion_chip(&key, &draft, window, cx);
                });
            });
            cx.run_until_parked();
            shell.read_with(cx, |shell, cx| {
                shell
                    .chat
                    .inputs
                    .get(&key)
                    .map(|(input, _)| input.read(cx).value().to_string())
                    .unwrap_or_default()
            })
        };
        assert!(
            second_click_draft.starts_with("Keep my unsent draft\n"),
            "existing draft must be preserved and appended with a newline, got: {second_click_draft:?}"
        );
        assert!(second_click_draft.ends_with(&draft));

        // Respect setting native_chat_prompt_suggestions = false.
        cx.update(|_, cx| {
            krill_app_core::settings::edit(cx, |s| s.native_chat_prompt_suggestions = false);
        });
        shell.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-suggestion-chips").is_none());
    }
}
