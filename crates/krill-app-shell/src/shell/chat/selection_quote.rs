// Adapted from Orca NativeChatSelectionQuote.tsx & SelectionAddToChatPopover.tsx (MIT).
// Copyright (c) 2026 Lovecast Inc.
//! Reusable selection-quote formatting, draft appending, and floating `Add to chat` popover.
//!
//! Item activity views (e.g. `bots/home_item.rs`) can reuse [`format_selection_quote`] and
//! [`append_selection_quote`] directly or via [`SelectionQuoteTarget`] with a 1-line hook:
//! ```ignore
//! selection_quote::quote_selection_for_composer(&mut comment_target, selected_text);
//! ```

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, Pixels, Point, SharedString, Styled as _, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::ui;

use super::{ChatKey, PaneId, Shell};

/// Any composer or comment box that can receive a quoted selection (Orca `NativeChatQuoteTarget`).
pub(crate) trait SelectionQuoteTarget {
    fn accepts_quote(&self) -> bool {
        true
    }
    fn current_draft(&self) -> String;
    fn set_draft_and_focus(&mut self, next: String);
}

/// Active floating `Add to chat` state for a chat pane's text selection.
#[derive(Clone, Debug)]
pub(super) struct ActiveSelectionQuote {
    pub key: ChatKey,
    pub text: String,
    pub _anchor: Option<Point<Pixels>>,
}

/// Active dismissible quote-reply target shown above the composer (`↩ <snippet>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::shell) struct ActiveReplyTarget {
    /// Optional task/item reference label (e.g. `#41`).
    pub label: Option<String>,
    /// Single-line cleaned excerpt displayed in the banner and prefixed on send.
    pub snippet: String,
    /// Full cleaned message text quoted on send so context stays isolated.
    pub quote: String,
}

const REPLY_SNIPPET_MAX_CHARS: usize = 48;
const REPLY_QUOTE_MAX_CHARS: usize = 200;

fn clip_chars(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut chars = input.chars();
    for _ in 0..max_chars {
        if let Some(ch) = chars.next() {
            out.push(ch);
        } else {
            return out;
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

impl ActiveReplyTarget {
    /// Builds a reply target from raw message or item text, cleaning ANSI sequences and clipping
    /// both the display snippet and quoted excerpt on UTF-8 char boundaries.
    pub(super) fn from_message(text: &str, label: Option<String>) -> Option<Self> {
        let stripped = strip_ansi_codes(text);
        let cleaned = krill_term::select::clean_text(&stripped);
        let trimmed = cleaned.trim();
        let label = label.map(|l| l.trim().to_owned()).filter(|l| !l.is_empty());
        if trimmed.is_empty() && label.is_none() {
            return None;
        }
        let first_line = trimmed
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or_default();
        let snippet = clip_chars(first_line, REPLY_SNIPPET_MAX_CHARS);
        let quote = clip_chars(trimmed, REPLY_QUOTE_MAX_CHARS);
        Some(Self {
            label,
            snippet,
            quote,
        })
    }

    /// Banner text shown after `↩`.
    pub(super) fn banner_text(&self) -> String {
        match (&self.label, self.snippet.is_empty()) {
            (Some(label), false) => format!("{label} · {}", self.snippet),
            (Some(label), true) => label.clone(),
            (None, _) => self.snippet.clone(),
        }
    }

    /// Composes the sent message with a clear `[Reply: ...]`/`[답글: ...]` prefix compatible with
    /// Markdown blockquotes (`>`).
    pub(super) fn compose(&self, user_text: &str) -> String {
        let tag = krill_bots_ui::bots::i18n::CHAT_REPLY_PREFIX_TAG.get();
        let meta = self.banner_text();
        let mut out = String::new();
        out.push_str("> [");
        out.push_str(tag);
        out.push_str(": ");
        out.push_str(&meta);
        out.push_str("]\n");
        let quote_first =
            self.quote.lines().count() <= 1 && self.quote.trim() == self.snippet.trim();
        if !self.quote.is_empty() && !quote_first {
            for line in self.quote.lines() {
                if line.is_empty() {
                    out.push_str(">\n");
                } else {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out.push('\n');
        out.push_str(user_text);
        out
    }

    /// Reads a sent reply back into its target and the words the user typed: the inverse of
    /// [`Self::compose`], in either language, plus the phone's one-line `[답글: …]` form.
    pub(in crate::shell) fn split(text: &str) -> Option<(Self, &str)> {
        let text = text.trim_start();
        let (first, mut rest) = text.split_once('\n').unwrap_or((text, ""));
        let blockquote = first.strip_prefix("> ");
        let meta = blockquote
            .unwrap_or(first)
            .trim_end()
            .strip_prefix('[')?
            .strip_suffix(']')?;
        let snippet = krill_bots_ui::bots::i18n::CHAT_REPLY_PREFIX_TAG
            .variants()
            .into_iter()
            .find_map(|tag| meta.strip_prefix(tag)?.strip_prefix(": "))?;
        let mut quote: Vec<&str> = Vec::new();
        while blockquote.is_some()
            && let Some(quoted) = rest.strip_prefix('>')
        {
            let (line, after) = quoted.split_once('\n').unwrap_or((quoted, ""));
            quote.push(line.strip_prefix(' ').unwrap_or(line).trim_end());
            rest = after;
        }
        Some((
            Self {
                label: None,
                snippet: snippet.to_owned(),
                quote: if quote.is_empty() {
                    snippet.to_owned()
                } else {
                    quote.join("\n")
                },
            },
            rest.trim_start_matches(['\r', '\n']),
        ))
    }
}

/// The words the user typed in a prompt, without the reply quote sent ahead of them.
pub(super) fn typed_words(text: &str) -> &str {
    ActiveReplyTarget::split(text).map_or(text, |(_, words)| words)
}

/// What a sent reply answers, as one quiet line over the user's words (`↩ <snippet>`).
pub(in crate::shell) fn render_reply_quote(
    reply: &ActiveReplyTarget,
    palette: &ui::Palette,
) -> gpui::Div {
    div()
        .debug_selector(|| "chat-reply-quote".into())
        .min_w_0()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(ui::TEXT_XS)
        .text_color(palette.muted_foreground)
        .child(
            gpui_component::Icon::new(IconName::Reply)
                .size(px(ui::ICON_XS))
                .flex_none()
                .text_color(palette.muted_foreground),
        )
        .child(div().min_w_0().truncate().child(reply.banner_text()))
}

/// Dismissible quote-reply banner rendered above the chat composer (`↩ <snippet> ×`).
pub(super) fn render_reply_banner(
    pane: PaneId,
    key: &ChatKey,
    target: &ActiveReplyTarget,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let palette = ui::palette(cx);
    let dismiss_key = key.clone();
    let label = target.banner_text();
    let dismiss_label = krill_bots_ui::bots::i18n::CHAT_REPLY_BANNER_DISMISS.get();
    div()
        .id(SharedString::from(format!(
            "chat-reply-banner-{}",
            pane.get()
        )))
        .debug_selector(|| "chat-reply-banner".into())
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .rounded(ui::RADIUS_SM)
        .border_1()
        .border_color(palette.ring.opacity(0.45))
        .bg(palette.accent.opacity(0.65))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(ui::TEXT_XS)
                .text_color(palette.accent_foreground)
                .child(
                    gpui_component::Icon::new(IconName::Reply)
                        .size(px(ui::ICON_XS))
                        .flex_none()
                        .text_color(palette.accent_foreground),
                )
                .child(div().flex_1().min_w_0().truncate().child(label)),
        )
        .child(
            Button::new(SharedString::from(format!(
                "chat-reply-banner-dismiss-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-reply-banner-dismiss".into())
            .flex_none()
            .icon(IconName::Close)
            .tooltip(dismiss_label)
            .accessibility_label(dismiss_label)
            .ghost()
            .xsmall()
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.dismiss_chat_reply_target(&dismiss_key, cx);
            })),
        )
        .into_any_element()
}

/// ANSI CSI 이스케이프 시퀀스(`ESC [ … 끝 바이트`)를 지운다. 다른 ESC는 그 글자만 버린다.
fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// Formats selected text as a Markdown blockquote (`> line` per line + trailing blank line).
pub(crate) fn format_selection_quote(text: &str) -> Option<String> {
    let stripped = strip_ansi_codes(text);
    let cleaned = krill_term::select::clean_text(&stripped);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut quoted = String::new();
    for line in trimmed.lines() {
        if line.is_empty() {
            quoted.push_str(">\n");
        } else {
            quoted.push_str("> ");
            quoted.push_str(line);
            quoted.push('\n');
        }
    }
    quoted.push('\n');
    Some(quoted)
}

/// Appends a formatted selection quote after `existing` without overwriting existing typed text.
pub(crate) fn append_selection_quote(existing: &str, selected: &str) -> Option<String> {
    let quoted = format_selection_quote(selected)?;
    let mut next = String::new();
    if !existing.is_empty() {
        next.push_str(existing);
        if !existing.ends_with("\n\n") {
            if existing.ends_with('\n') {
                next.push('\n');
            } else {
                next.push_str("\n\n");
            }
        }
    }
    next.push_str(&quoted);
    Some(next)
}

/// Reusable helper for chat composers and item-activity comment boxes (Orca #47157).
/// Returns `true` when the formatted quote was appended to `target`.
pub(crate) fn quote_selection_for_composer<T: SelectionQuoteTarget>(
    target: &mut T,
    selected: &str,
) -> bool {
    if !target.accepts_quote() {
        return false;
    }
    let existing = target.current_draft();
    let Some(next) = append_selection_quote(&existing, selected) else {
        return false;
    };
    target.set_draft_and_focus(next);
    true
}

/// Floating `Add to chat` pill rendered over a chat feed when text is selected.
pub(super) fn render_add_to_chat_floating_button(
    pane: PaneId,
    key: ChatKey,
    selected_text: String,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let palette = ui::palette(cx);
    div()
        .id(SharedString::from(format!(
            "chat-selection-quote-bar-{}",
            pane.get()
        )))
        .debug_selector(|| "chat-selection-quote-bar".into())
        .absolute()
        .bottom(px(52.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .rounded_full()
                .border_1()
                .border_color(palette.border)
                .bg(palette.popover)
                .shadow_lg()
                .p_0p5()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(SharedString::from(format!(
                        "chat-selection-add-to-chat-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-selection-add-to-chat".into())
                    .icon(IconName::Quote)
                    .label(ctext::ADD_TO_CHAT.get())
                    .rounded_full()
                    .small()
                    .ghost()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.quote_text_into_chat_composer(&key, &selected_text, window, cx);
                        gpui_component::TextSelection::clear(window, cx);
                        this.chat.selection_quote = None;
                        this.chat.selection_quote_dismissed = None;
                        cx.notify();
                    })),
                ),
        )
        .into_any_element()
}
