use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
#[cfg(test)]
use krill_app_core::ui;
use krill_proto::agent_history::{ChatItem, ChatItemKind};
use krill_proto::control::AgentState;

use super::feed_marks::{ItemNames, ReplyMarks, TurnItems};

/// Unwraps Claude Code's `<pasted_content id="...">...</pasted_content id="...">` (or
/// `</pasted_content>`) multiline bracketed-paste wrappers while preserving 100% of the inner body.
pub(super) fn unwrap_claude_pasted_content(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("<pasted_content") && !text.contains("</pasted_content") {
        return std::borrow::Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut stripped_any = false;
    while i < bytes.len() {
        if let Some(rest) = text.get(i..) {
            if let Some(after_open) = rest.strip_prefix("<pasted_content")
                && after_open
                    .as_bytes()
                    .first()
                    .is_some_and(|&b| b == b'>' || b.is_ascii_whitespace())
                && let Some(gt) = rest.find('>')
            {
                stripped_any = true;
                i += gt + 1;
                if text.get(i..).is_some_and(|r| r.starts_with("\r\n")) {
                    i += 2;
                } else if text.get(i..).is_some_and(|r| r.starts_with('\n')) {
                    i += 1;
                }
                continue;
            }
            if let Some(after_close) = rest.strip_prefix("</pasted_content")
                && after_close
                    .as_bytes()
                    .first()
                    .is_some_and(|&b| b == b'>' || b.is_ascii_whitespace())
                && let Some(gt) = rest.find('>')
            {
                stripped_any = true;
                if out.ends_with("\r\n") {
                    out.truncate(out.len() - 2);
                } else if out.ends_with('\n') {
                    out.pop();
                }
                i += gt + 1;
                continue;
            }
        }
        if let Some(ch) = text.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    if !stripped_any {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(out.trim_matches(|c| c == '\n' || c == '\r').to_owned())
}

pub(super) const MAX_PREAMBLE_CHARS: usize = 160;

/// Returns `true` when an optional reasoning translation contains visible non-whitespace text.
pub(super) fn has_reasoning_translation(translated: Option<&str>) -> bool {
    translated.is_some_and(|t| !t.trim().is_empty())
}

/// Selects between translated reasoning text and original reasoning text.
/// Returns `(displayed_text, showing_translation)`.
pub(super) fn display_reasoning_text<'a>(
    raw: &'a str,
    translated: Option<&'a str>,
    show_original: bool,
) -> (&'a str, bool) {
    if !show_original
        && let Some(t) = translated
        && !t.trim().is_empty()
    {
        return (t, true);
    }
    (raw, false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RawSpan {
    start: usize,
    end: usize,
}

impl RawSpan {
    pub(super) fn single(abs_idx: usize) -> Self {
        Self {
            start: abs_idx,
            end: abs_idx + 1,
        }
    }

    pub(super) fn start(self) -> usize {
        self.start
    }

    pub(super) fn end(self) -> usize {
        self.end
    }

    pub(super) fn range(self) -> Range<usize> {
        self.start..self.end
    }
}

#[derive(Debug, Default)]
pub(super) struct DisplayFeed {
    rows: Vec<DisplayRow>,
    user_turns: Vec<(usize, usize, gpui::SharedString)>,
    question_other_keys: Vec<String>,
    latest_assistant_abs_idx: Option<usize>,
    /// What each reply shows around its words, by transcript index (bot chats only).
    marks: HashMap<usize, ReplyMarks>,
    /// The bot's items the newest turn is about.
    about: TurnItems,
    /// When its last message was said.
    said_until: Option<u64>,
}

fn format_user_turn_preview(text: &str) -> gpui::SharedString {
    const MAX_PREVIEW_CHARS: usize = 48;
    let mut out = String::new();
    let mut count = 0usize;
    let mut prev_ws = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            prev_ws = true;
            continue;
        }
        if prev_ws && !out.is_empty() {
            if count >= MAX_PREVIEW_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
        }
        if count >= MAX_PREVIEW_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
        prev_ws = false;
    }
    out.into()
}

pub(super) fn is_other_option_label(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    lower == "other"
        || lower.starts_with("other.")
        || lower.starts_with("other…")
        || lower.starts_with("other...")
        || lower.starts_with("other (")
        || lower.starts_with("other:")
        || lower.starts_with("type something")
}

/// The item without what nobody said: a bot's launch preamble is its instructions, not its owner's
/// words; its trailing `[[KRILL_QUIET]]` marker is internal silence; a prompt's attachments go to
/// `file_path`. `None` when that leaves nothing to show.
pub(in crate::shell) fn spoken_item(item: &Arc<ChatItem>) -> Option<Arc<ChatItem>> {
    let with_text = |text: String| {
        Arc::new(ChatItem {
            text,
            ..(**item).clone()
        })
    };
    match item.kind {
        ChatItemKind::User => {
            let pasted = unwrap_claude_pasted_content(&item.text);
            let item = match krill_proto::bots::strip_bot_prompt_wrappers(&pasted) {
                Some("") => return None,
                Some(words) => with_text(words.to_owned()),
                None => match pasted {
                    std::borrow::Cow::Borrowed(_) => Arc::clone(item),
                    std::borrow::Cow::Owned(cleaned) => with_text(cleaned),
                },
            };
            let Some((_, words)) = super::images::lift_attached_images(&item.text) else {
                return Some(item);
            };
            Some(Arc::new(ChatItem {
                file_path: super::images::item_image_paths(&item)
                    .iter()
                    .map(|path| path.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("\n"),
                text: words,
                ..(*item).clone()
            }))
        }
        ChatItemKind::Assistant => match krill_proto::bots::strip_quiet_marker(&item.text) {
            Some("") => None,
            Some(cleaned) => Some(with_text(cleaned.to_owned())),
            None => Some(Arc::clone(item)),
        },
        _ => Some(Arc::clone(item)),
    }
}

impl DisplayFeed {
    pub(super) fn empty() -> Arc<Self> {
        static EMPTY: OnceLock<Arc<DisplayFeed>> = OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| Arc::new(Self::default())))
    }

    #[cfg(test)]
    pub(super) fn project(base_index: usize, items: &[Arc<ChatItem>]) -> Self {
        Self::project_with_unread(base_index, items, None)
    }

    #[cfg(test)]
    pub(super) fn project_with_unread(
        base_index: usize,
        items: &[Arc<ChatItem>],
        unread_from: Option<usize>,
    ) -> Self {
        Self::project_with_notes(base_index, items, unread_from, &[], &[], None)
    }

    /// Projects the transcript with a bot's item changes as lines between its turns (Orca's bot
    /// item note rows). Desktop chat rows carry no time, so a change goes just before the first
    /// owner turn sent after it (`turn_times`: the newest turns' times, newest first), or at
    /// the end when it is newer than all of them.
    #[cfg(test)]
    pub(super) fn project_with_notes(
        base_index: usize,
        items: &[Arc<ChatItem>],
        unread_from: Option<usize>,
        notes: &[Arc<ItemNote>],
        turn_times: &[u64],
        fold: Option<&TurnFold>,
    ) -> Self {
        let stamps: Vec<TurnStamp> = turn_times
            .iter()
            .copied()
            .map(TurnStamp::time_only)
            .collect();
        let empty = std::collections::BTreeMap::new();
        Self::project_with_turn_stamps(base_index, items, unread_from, notes, &stamps, &empty, fold)
    }

    pub(super) fn project_with_turn_stamps(
        base_index: usize,
        items: &[Arc<ChatItem>],
        unread_from: Option<usize>,
        notes: &[Arc<ItemNote>],
        turn_stamps: &[TurnStamp],
        observed_user_at_ms: &std::collections::BTreeMap<usize, u64>,
        fold: Option<&TurnFold>,
    ) -> Self {
        let foldable = compute_foldable_notes(items);
        let mut rows = Vec::new();
        let mut rel_idx = 0;
        while rel_idx < items.len() {
            let item = &items[rel_idx];
            if is_divider_item(item) || !is_work_or_foldable(item.kind, foldable[rel_idx]) {
                let abs_idx = base_index + rel_idx;
                let Some(item) = spoken_item(item) else {
                    rel_idx += 1;
                    continue;
                };
                if let Some(kind) = divider_kind(&item) {
                    match kind {
                        DividerKind::ContextClear => {
                            rows.push(DisplayRow::ContextCleared { abs_idx });
                        }
                        DividerKind::HarnessSwitch => {
                            rows.push(DisplayRow::HarnessSwitch {
                                abs_idx,
                                label: divider_label(&item, kind),
                            });
                        }
                        DividerKind::ContextRollover => {
                            let (label, summary) = divider_rollover_details(&item);
                            rows.push(DisplayRow::ContextRollover {
                                abs_idx,
                                label,
                                summary,
                            });
                        }
                    }
                    rel_idx += 1;
                    continue;
                }
                if item.kind == ChatItemKind::User && is_context_cleared_marker(&item.text) {
                    rows.push(DisplayRow::ContextCleared { abs_idx });
                    rel_idx += 1;
                    continue;
                }
                if item.kind == ChatItemKind::Assistant
                    && let Some(card) = parse_bot_chat_card(&item.text)
                {
                    rows.push(DisplayRow::BotCard {
                        abs_idx,
                        card: Arc::new(card),
                    });
                    rel_idx += 1;
                    continue;
                }
                if item.kind == ChatItemKind::User
                    && let Some(notice) = parse_inbound_notice(&item.text)
                {
                    rows.push(DisplayRow::Notice {
                        abs_idx,
                        notice: Arc::new(notice),
                    });
                    rel_idx += 1;
                    continue;
                }
                if item.kind == ChatItemKind::Question {
                    let mut group = vec![(abs_idx, item)];
                    while rel_idx + group.len() < items.len()
                        && items[rel_idx + group.len()].kind == ChatItemKind::Question
                    {
                        let next_abs = base_index + rel_idx + group.len();
                        group.push((next_abs, Arc::clone(&items[rel_idx + group.len()])));
                    }
                    let count = group.len();
                    if count > 1 {
                        rows.push(DisplayRow::QuestionBatch { items: group });
                    } else if let Some((abs_idx, item)) = group.into_iter().next() {
                        rows.push(DisplayRow::Item { abs_idx, item });
                    }
                    rel_idx += count;
                    continue;
                }
                rows.push(DisplayRow::Item { abs_idx, item });
                rel_idx += 1;
                continue;
            }
            let rel_end = work_run_end(items, &foldable, rel_idx);
            let slice = &items[rel_idx..rel_end];
            let has_tool = slice.iter().any(|entry| {
                matches!(
                    entry.kind,
                    ChatItemKind::ToolCall | ChatItemKind::ToolResult
                )
            });
            let start_abs = base_index + rel_idx;
            if !has_tool && slice.len() == 1 {
                rows.push(DisplayRow::Item {
                    abs_idx: start_abs,
                    item: Arc::clone(&slice[0]),
                });
            } else {
                let span = RawSpan {
                    start: start_abs,
                    end: base_index + rel_end,
                };
                rows.push(DisplayRow::WorkRun(WorkRun::from_slice(span, slice)));
            }
            rel_idx = rel_end;
        }
        if !notes.is_empty() {
            rows = interleave_notes(
                rows,
                base_index,
                items,
                &untold_notes(items, notes),
                turn_stamps,
                observed_user_at_ms,
                base_index + items.len(),
            );
        }
        if let Some(fold) = fold {
            rows = fold_turns(rows, base_index, items, fold);
        }
        if let Some(cutoff) = unread_from
            && cutoff > base_index
            && let Some(pos) = rows.iter().position(|r| r.span().end() > cutoff)
            && pos > 0
        {
            rows.insert(
                pos,
                DisplayRow::UnreadDivider {
                    first_abs_idx: cutoff,
                },
            );
        }
        // Collapse repeated `krill:delegation:*` rows sharing the same `delegation_id` (`tool_id`)
        // before inserting time dividers so dropped transitions never leave orphaned dividers.
        let mut latest_delegation: HashMap<String, usize> = HashMap::new();
        for (idx, row) in rows.iter().enumerate() {
            if let DisplayRow::Item { item, .. } = row
                && super::bot_rows::is_delegation_row(item)
                && !item.tool_id.trim().is_empty()
            {
                latest_delegation.insert(item.tool_id.clone(), idx);
            }
        }
        let rows: Vec<DisplayRow> = if latest_delegation.is_empty() {
            rows
        } else {
            rows.into_iter()
                .enumerate()
                .filter(|(idx, row)| match row {
                    DisplayRow::Item { item, .. }
                        if super::bot_rows::is_delegation_row(item)
                            && !item.tool_id.trim().is_empty() =>
                    {
                        latest_delegation.get(&item.tool_id).copied() == Some(*idx)
                    }
                    _ => true,
                })
                .map(|(_, row)| row)
                .collect()
        };
        let (rows, said_until) = super::feed_marks::insert_time_dividers(
            rows,
            &super::feed_marks::Said {
                base_index,
                items,
                observed: observed_user_at_ms,
            },
        );
        let mut user_turns = Vec::new();
        let mut question_other_keys = Vec::new();
        let mut latest_assistant_abs_idx = None;
        for (row_ix, row) in rows.iter().enumerate() {
            if let DisplayRow::Item { abs_idx, item } = row {
                match item.kind {
                    ChatItemKind::User => {
                        let turn_num = user_turns.len() + 1;
                        let words = super::selection_quote::typed_words(&item.text);
                        user_turns.push((turn_num, row_ix, format_user_turn_preview(words)));
                    }
                    ChatItemKind::Assistant if !super::bot_rows::is_delegation_row(item) => {
                        latest_assistant_abs_idx = Some(*abs_idx);
                    }
                    ChatItemKind::Question
                        if item
                            .options
                            .iter()
                            .any(|opt| is_other_option_label(&opt.label)) =>
                    {
                        question_other_keys.push(format!("{}:{abs_idx}", item.tool_id));
                    }
                    _ => {}
                }
            }
        }
        Self {
            rows,
            user_turns,
            question_other_keys,
            latest_assistant_abs_idx,
            marks: HashMap::new(),
            about: TurnItems::default(),
            said_until,
        }
    }

    /// Whether a prompt sent at `at_ms` follows a pause, so that the time is said above it.
    pub(super) fn pauses_before(&self, at_ms: u64) -> bool {
        self.said_until
            .is_some_and(|before| super::feed_marks::begins_group(before, at_ms, &mut 0))
    }

    /// Marks each reply with the items of its bot it is about and the files it hands over.
    pub(super) fn marked(mut self, known: &ItemNames) -> Self {
        (self.marks, self.about) = super::feed_marks::mark_replies(&self.rows, known);
        for row in &mut self.rows {
            // The card over a task's answer already says `**#79 title**`.
            if let DisplayRow::Item { abs_idx, item } = row
                && item.kind == ChatItemKind::Assistant
                && self.marks.get(abs_idx).is_some_and(|m| m.task.is_some())
                && let Some(headed) = item.text.strip_prefix("**#")
                && let Some((_, answer)) = headed.split_once("**\n\n")
            {
                *item = Arc::new(ChatItem {
                    text: answer.to_owned(),
                    ..(**item).clone()
                });
            }
        }
        self
    }

    /// The rows up to the chat's own last one. Tasks report below a turn that still runs, which
    /// is no less live for it.
    pub(super) fn own_len(&self) -> usize {
        self.rows
            .iter()
            .rposition(|row| !row.is_task())
            .map_or(0, |ix| ix + 1)
    }

    pub(super) fn marks(&self, abs_idx: usize) -> Option<&ReplyMarks> {
        self.marks.get(&abs_idx)
    }

    /// The marks `row` is drawn with.
    pub(super) fn row_marks(&self, row: &DisplayRow) -> Option<&ReplyMarks> {
        match row {
            DisplayRow::Item { abs_idx, .. } => self.marks(*abs_idx),
            _ => None,
        }
    }

    /// The bot's items the newest turn is about.
    pub(super) fn about(&self) -> &TurnItems {
        &self.about
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn get(&self, row_ix: usize) -> Option<&DisplayRow> {
        self.rows.get(row_ix)
    }

    pub(super) fn rows(&self) -> &[DisplayRow] {
        &self.rows
    }

    pub(super) fn user_turns(&self) -> &[(usize, usize, gpui::SharedString)] {
        &self.user_turns
    }

    pub(super) fn question_other_keys(&self) -> &[String] {
        &self.question_other_keys
    }

    pub(super) fn latest_assistant_abs_idx(&self) -> Option<usize> {
        self.latest_assistant_abs_idx
    }
}

#[derive(Clone, Debug)]
pub(super) enum DisplayRow {
    Item {
        abs_idx: usize,
        item: Arc<ChatItem>,
    },
    /// Consecutive `AskUser` questions rendered one card at a time (`#46963`, `#47959`, `#42789`).
    QuestionBatch {
        items: Vec<(usize, Arc<ChatItem>)>,
    },
    WorkRun(WorkRun),
    /// When the group of messages below it began.
    TimeDivider {
        abs_idx: usize,
        at_ms: u64,
    },
    UnreadDivider {
        first_abs_idx: usize,
    },
    /// `/clear` context cleared boundary (`NativeChatDividerRow`: 1px lines + muted label, no pill).
    ContextCleared {
        abs_idx: usize,
    },
    /// In-place provider/agent switch boundary (`krill:divider:harness_switch`).
    HarnessSwitch {
        abs_idx: usize,
        label: gpui::SharedString,
    },
    /// Automatic context rollover boundary (`krill:divider:context_rollover`).
    ContextRollover {
        abs_idx: usize,
        label: gpui::SharedString,
        summary: Option<gpui::SharedString>,
    },
    /// Structured bot offer / setup / event card (`NativeChatCardFrame` family).
    BotCard {
        abs_idx: usize,
        card: Arc<BotChatCard>,
    },
    /// Mail Krill delivered into the session, in place of its owner bubble.
    Notice {
        abs_idx: usize,
        notice: Arc<InboundNotice>,
    },
    /// A change to one of the bot's items, drawn before the transcript row at `anchor_abs_idx`.
    ItemNote {
        anchor_abs_idx: usize,
        note: Arc<ItemNote>,
    },
    /// A turn's status line under its prompt (Orca's `NativeChatWorkingStatus`):
    /// `worked_secs == None` for live turns or a folded history without timestamps,
    /// `Some(secs)` once settled ("Worked for {time} >") with a chevron when work is folded.
    TurnBar {
        user_abs_idx: usize,
        worked_secs: Option<u64>,
        started_at_secs: Option<u64>,
        /// Whether anything is folded behind it (no chevron otherwise).
        folds: bool,
        expanded: bool,
    },
}

impl DisplayRow {
    /// Whether it is an [`is_task_row`].
    pub(super) fn is_task(&self) -> bool {
        matches!(self, Self::Item { item, .. } if is_task_row(item))
    }

    pub(super) fn span(&self) -> RawSpan {
        match self {
            Self::Item { abs_idx, .. }
            | Self::Notice { abs_idx, .. }
            | Self::TimeDivider { abs_idx, .. }
            | Self::ContextCleared { abs_idx }
            | Self::HarnessSwitch { abs_idx, .. }
            | Self::ContextRollover { abs_idx, .. }
            | Self::BotCard { abs_idx, .. } => RawSpan::single(*abs_idx),
            Self::QuestionBatch { items } => {
                let start = items.first().map_or(0, |(idx, _)| *idx);
                let end = items.last().map_or(start + 1, |(idx, _)| *idx + 1);
                RawSpan { start, end }
            }
            Self::WorkRun(run) => run.span,
            Self::UnreadDivider { first_abs_idx } => RawSpan::single(*first_abs_idx),
            Self::ItemNote { anchor_abs_idx, .. } => RawSpan::single(*anchor_abs_idx),
            Self::TurnBar { user_abs_idx, .. } => RawSpan::single(*user_abs_idx),
        }
    }

    /// The header of the turn that is still running.
    pub(super) fn is_live_turn_bar(&self) -> bool {
        matches!(
            self,
            Self::TurnBar {
                worked_secs: None,
                folds: false,
                ..
            }
        )
    }

    /// Which vertical edges of a display row join tightly (`6px`) with an adjacent activity row
    /// (Orca `#46806`, `#46659`).
    pub(super) fn activity_edges(&self) -> (bool, bool) {
        match self {
            Self::Notice { .. } => (true, true),
            Self::ItemNote { note, .. } => match note.action {
                NoteAction::Memory(_) | NoteAction::CreateOffer(_) => (false, false),
                _ => (true, true),
            },
            Self::BotCard { card, .. } => match card.as_ref() {
                BotChatCard::ToolAdded { .. } => (true, true),
                _ => (false, false),
            },
            Self::Item { .. }
            | Self::QuestionBatch { .. }
            | Self::WorkRun(_)
            | Self::TimeDivider { .. }
            | Self::UnreadDivider { .. }
            | Self::ContextCleared { .. }
            | Self::HarnessSwitch { .. }
            | Self::ContextRollover { .. }
            | Self::TurnBar { .. } => (false, false),
        }
    }
}

/// Whether a row belongs to a task the bot works on beside its Home's own turn: a message krilld
/// handed to that task, or the answer it brought back. Neither starts nor ends a turn here.
pub(super) fn is_task_row(item: &ChatItem) -> bool {
    item.tool_name
        .starts_with(krill_proto::bots::CHAT_ITEM_ROW_PREFIX)
}

pub(super) const DIVIDER_TOOL_PREFIX: &str = "krill:divider:";
pub(super) const DIVIDER_TOOL_CONTEXT_CLEAR: &str = "krill:divider:context_clear";
pub(super) const DIVIDER_TOOL_HARNESS_SWITCH: &str = "krill:divider:harness_switch";
pub(super) const DIVIDER_TOOL_CONTEXT_ROLLOVER: &str = "krill:divider:context_rollover";

/// Structured journal hairline divider kinds encoded on `ChatItem.tool_name` (`v0.5.20`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::shell) enum DividerKind {
    ContextClear,
    HarnessSwitch,
    ContextRollover,
}

/// Classifies a `ChatItem` carrying a `krill:divider:*` tool tag.
pub(in crate::shell) fn divider_kind(item: &ChatItem) -> Option<DividerKind> {
    match item.tool_name.trim() {
        DIVIDER_TOOL_CONTEXT_CLEAR => Some(DividerKind::ContextClear),
        DIVIDER_TOOL_HARNESS_SWITCH => Some(DividerKind::HarnessSwitch),
        DIVIDER_TOOL_CONTEXT_ROLLOVER => Some(DividerKind::ContextRollover),
        _ => None,
    }
}

/// Returns `true` when `item` is a structured divider row that must never fold into a `WorkRun`
/// or render as an assistant bubble.
pub(super) fn is_divider_item(item: &ChatItem) -> bool {
    item.tool_name.trim().starts_with(DIVIDER_TOOL_PREFIX)
}

pub(in crate::shell) fn divider_label(item: &ChatItem, kind: DividerKind) -> gpui::SharedString {
    let fallback = match kind {
        DividerKind::ContextClear => ctext::CONTEXT_CLEARED.get(),
        DividerKind::HarnessSwitch => ctext::HARNESS_SWITCH_DEFAULT.get(),
        DividerKind::ContextRollover => krill_bots_ui::bots::i18n::DIVIDER_CONTEXT_ROLLOVER.get(),
    };
    let label = super::body::divider_display_text(&item.title, &item.text, fallback);
    krill_app_core::i18n::translate_daemon_notice(&label).map_or(label, Into::into)
}

/// Extracts `(label, optional_summary)` for a `krill:divider:context_rollover` row so the
/// hairline shows a concise single-line title and expands any longer summary/reason on click.
pub(super) fn divider_rollover_details(
    item: &ChatItem,
) -> (gpui::SharedString, Option<gpui::SharedString>) {
    let fallback = krill_bots_ui::bots::i18n::DIVIDER_CONTEXT_ROLLOVER.get();
    let title = item.title.trim();
    let body = item.text.trim();
    if !title.is_empty() && !body.is_empty() && body != title {
        (
            gpui::SharedString::from(title.to_owned()),
            Some(gpui::SharedString::from(body.to_owned())),
        )
    } else if !title.is_empty() {
        (gpui::SharedString::from(title.to_owned()), None)
    } else if !body.is_empty() {
        (
            gpui::SharedString::from(fallback),
            Some(gpui::SharedString::from(body.to_owned())),
        )
    } else {
        (gpui::SharedString::from(fallback), None)
    }
}

/// Returns true when a user turn represents a `/clear` context-reset boundary.
pub(super) fn is_context_cleared_marker(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.eq_ignore_ascii_case("/clear")
        || trimmed == "[Krill context cleared]"
        || trimmed == "[Context cleared]"
}

/// Orca bot offer/setup cards drawn in the central chat transcript via `NativeChatCardFrame`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BotChatCard {
    ConnectorOffer {
        card_id: String,
        service: String,
        title: String,
        description: String,
    },
    GoogleOffer {
        card_id: String,
        title: String,
        description: String,
    },
    ToolAdded {
        card_id: String,
        tool_name: String,
        subtitle: String,
    },
    WebhookSetup {
        card_id: String,
        title: String,
        url: String,
        description: String,
    },
    ImportPlan {
        card_id: String,
        source: String,
        bot_name: String,
        summary: String,
    },
    ImportDone {
        card_id: String,
        bot_name: String,
        summary: String,
    },
    SignInOffer {
        card_id: String,
        provider: String,
        description: String,
    },
}

impl BotChatCard {
    pub(crate) fn search_text(&self) -> String {
        match self {
            Self::ConnectorOffer {
                service,
                title,
                description,
                ..
            } => format!("{service} {title} {description}"),
            Self::GoogleOffer {
                title, description, ..
            } => format!("Google {title} {description}"),
            Self::ToolAdded {
                tool_name,
                subtitle,
                ..
            } => format!("{tool_name} {subtitle}"),
            Self::WebhookSetup {
                title,
                url,
                description,
                ..
            } => format!("{title} {url} {description}"),
            Self::ImportPlan {
                source,
                bot_name,
                summary,
                ..
            } => format!("{source} {bot_name} {summary}"),
            Self::ImportDone {
                bot_name, summary, ..
            } => format!("{bot_name} {summary}"),
            Self::SignInOffer {
                provider,
                description,
                ..
            } => format!("{provider} {description}"),
        }
    }
}

/// Parses structured `[Krill card:<kind> ...]` markers emitted for Orca bot offer/setup cards.
pub(crate) fn parse_bot_chat_card(text: &str) -> Option<BotChatCard> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("[Krill card:")?.strip_suffix(']')?;
    let (kind, payload) = rest.split_once('|')?;
    let parts: Vec<&str> = payload.split('|').map(str::trim).collect();
    match kind.trim() {
        "connector-offer" => Some(BotChatCard::ConnectorOffer {
            card_id: parts.first().copied().unwrap_or("connector").to_owned(),
            service: parts.get(1).copied().unwrap_or("Slack").to_owned(),
            title: parts.get(2).copied().unwrap_or_default().to_owned(),
            description: parts.get(3).copied().unwrap_or_default().to_owned(),
        }),
        "google-offer" => Some(BotChatCard::GoogleOffer {
            card_id: parts.first().copied().unwrap_or("google").to_owned(),
            title: parts.get(1).copied().unwrap_or("Google").to_owned(),
            description: parts.get(2).copied().unwrap_or_default().to_owned(),
        }),
        "tool-added" => Some(BotChatCard::ToolAdded {
            card_id: parts.first().copied().unwrap_or("tool").to_owned(),
            tool_name: parts.get(1).copied().unwrap_or_default().to_owned(),
            subtitle: parts.get(2).copied().unwrap_or_default().to_owned(),
        }),
        "webhook-setup" => Some(BotChatCard::WebhookSetup {
            card_id: parts.first().copied().unwrap_or("webhook").to_owned(),
            title: parts.get(1).copied().unwrap_or_default().to_owned(),
            url: parts.get(2).copied().unwrap_or_default().to_owned(),
            description: parts.get(3).copied().unwrap_or_default().to_owned(),
        }),
        "import-plan" => Some(BotChatCard::ImportPlan {
            card_id: parts.first().copied().unwrap_or("import-plan").to_owned(),
            source: parts.get(1).copied().unwrap_or_default().to_owned(),
            bot_name: parts.get(2).copied().unwrap_or_default().to_owned(),
            summary: parts.get(3).copied().unwrap_or_default().to_owned(),
        }),
        "import-done" => Some(BotChatCard::ImportDone {
            card_id: parts.first().copied().unwrap_or("import-done").to_owned(),
            bot_name: parts.get(1).copied().unwrap_or_default().to_owned(),
            summary: parts.get(2).copied().unwrap_or_default().to_owned(),
        }),
        "sign-in-offer" => Some(BotChatCard::SignInOffer {
            card_id: parts.first().copied().unwrap_or("sign-in").to_owned(),
            provider: parts.get(1).copied().unwrap_or_default().to_owned(),
            description: parts.get(2).copied().unwrap_or_default().to_owned(),
        }),
        _ => None,
    }
}

/// Orca `#47117`: parsed shell approval detail so Bash approvals show the command cleanly
/// without repeating a `description` already displayed in the card header/prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShellApprovalDetail {
    pub command: String,
    pub other_arguments: Option<String>,
}

pub(super) fn is_command_tool_name(tool_name: &str) -> bool {
    matches!(
        tool_name.trim().to_ascii_lowercase().as_str(),
        "bash" | "shell" | "run_command" | "exec_command" | "terminal" | "sh" | "zsh"
    )
}

pub(super) fn parse_shell_approval_detail(
    detail: &str,
    tool_name: &str,
    prompt_description: &str,
) -> Option<ShellApprovalDetail> {
    if !is_command_tool_name(tool_name) {
        return None;
    }
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let obj = parsed.as_object()?;
    let command = obj.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return None;
    }
    let mut rest = serde_json::Map::new();
    if let Some(sandbox) = obj.get("dangerouslyDisableSandbox") {
        rest.insert("dangerouslyDisableSandbox".to_owned(), sandbox.clone());
    }
    if let Some(desc) = obj.get("description").and_then(serde_json::Value::as_str) {
        let already_shown = !prompt_description.is_empty() && prompt_description.contains(desc);
        if !already_shown && !desc.trim().is_empty() {
            rest.insert(
                "description".to_owned(),
                serde_json::Value::String(desc.to_owned()),
            );
        }
    }
    for (k, v) in obj {
        if matches!(
            k.as_str(),
            "command" | "dangerouslyDisableSandbox" | "description"
        ) {
            continue;
        }
        rest.insert(k.clone(), v.clone());
    }
    let other_arguments = if rest.is_empty() {
        None
    } else {
        serde_json::to_string(&rest).ok()
    };
    Some(ShellApprovalDetail {
        command: command.to_owned(),
        other_arguments,
    })
}

/// First plain-text preview line of an agent message row (Orca `dcde358a` / `#46739`,
/// `agent-message-preview-line.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AgentMessagePreviewLine {
    pub line: String,
    pub more: bool,
}

const PREVIEW_MAX_CHARS: usize = 200;

/// Extracts the first readable plain-text line from an agent message body and reports whether
/// there is more content behind it (additional lines, fenced blocks, bare URLs, or clipping).
pub(super) fn agent_message_preview_line(body: &str) -> AgentMessagePreviewLine {
    let mut fence: Option<(char, usize)> = None;
    let mut skipped_before = false;
    let mut found: Option<(String, bool)> = None;
    let mut has_after = false;

    for raw_line in body.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if let Some((ch, min_len)) = fence {
            if is_closing_fence(trimmed, ch, min_len) {
                fence = None;
            } else if !trimmed.is_empty() {
                if found.is_some() {
                    has_after = true;
                    break;
                }
                skipped_before = true;
            }
            continue;
        }
        if let Some((ch, len)) = opening_fence(trimmed) {
            fence = Some((ch, len));
            if found.is_some() {
                has_after = true;
                break;
            }
            skipped_before = true;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if found.is_some() {
            has_after = true;
            break;
        }
        let plain = plain_markdown_line(trimmed);
        if plain.is_empty() {
            skipped_before = true;
            continue;
        }
        let has_bare_url = contains_bare_url(trimmed);
        found = Some((plain, has_bare_url));
    }

    let Some((plain, has_bare_url)) = found else {
        return AgentMessagePreviewLine {
            line: String::new(),
            more: skipped_before || !body.trim().is_empty(),
        };
    };

    let (line, clipped) = cut_at_code_point(&plain, PREVIEW_MAX_CHARS);
    AgentMessagePreviewLine {
        line,
        more: skipped_before || has_after || has_bare_url || clipped,
    }
}

fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    // CommonMark: backtick info strings cannot contain backticks.
    if first == '`' && trimmed.get(count..).is_some_and(|rest| rest.contains('`')) {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len
        && trimmed
            .get(count..)
            .is_some_and(|rest| rest.trim().is_empty())
}

fn contains_bare_url(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    for (idx, _) in raw
        .match_indices("https://")
        .chain(raw.match_indices("http://"))
        .chain(raw.match_indices("www."))
    {
        // Ignore URLs already wrapped as markdown link targets `](url)`.
        if idx >= 2 && bytes.get(idx - 2..idx) == Some(b"](") {
            continue;
        }
        if idx == 0 || !bytes.get(idx - 1).is_some_and(u8::is_ascii_alphanumeric) {
            return true;
        }
    }
    false
}

fn cut_at_code_point(text: &str, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => (
            text.get(..byte_idx).unwrap_or(text).trim_end().to_owned(),
            true,
        ),
        None => (text.to_owned(), false),
    }
}

fn strip_block_prefixes(mut s: &str) -> &str {
    loop {
        let before = s;
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix('>') {
            s = rest.strip_prefix(' ').unwrap_or(rest);
            continue;
        }
        // ATX heading `#{1,6} `
        let hashes = s.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes)
            && let Some(rest) = s.get(hashes..).and_then(|r| r.strip_prefix(' '))
        {
            s = rest;
            continue;
        }
        // Unordered list bullet `- `, `* `, `+ `
        if matches!(s.as_bytes().first(), Some(b'-' | b'*' | b'+'))
            && s.as_bytes().get(1) == Some(&b' ')
            && let Some(rest) = s.get(2..)
        {
            s = rest;
            continue;
        }
        // Ordered list prefix `1. ` or `1) `
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0
            && matches!(s.as_bytes().get(digits), Some(b'.' | b')'))
            && s.as_bytes().get(digits + 1) == Some(&b' ')
            && let Some(rest) = s.get(digits + 2..)
        {
            s = rest;
            continue;
        }
        // Task list checkbox `[ ] `, `[x] `, `[X] `
        if let Some(rest) = s
            .strip_prefix("[ ] ")
            .or_else(|| s.strip_prefix("[x] "))
            .or_else(|| s.strip_prefix("[X] "))
        {
            s = rest;
            continue;
        }
        if s == before {
            break;
        }
    }
    s
}

fn plain_markdown_line(raw: &str) -> String {
    let stripped = strip_block_prefixes(raw);
    let no_links = strip_markdown_links(stripped);
    let no_code_and_emph = strip_code_and_emphasis(&no_links);
    no_code_and_emph
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replaces `[label](url)` and `![alt](url)` with `label`/`alt`, handling balanced parentheses
/// inside `url` (e.g. Wikipedia links).
fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    while let Some(rest) = input.get(idx..) {
        if rest.is_empty() {
            break;
        }
        let is_image = rest.starts_with("![");
        let bracket_start = if is_image {
            idx + 1
        } else if rest.starts_with('[') {
            idx
        } else {
            let Some(ch) = rest.chars().next() else {
                break;
            };
            out.push(ch);
            idx += ch.len_utf8();
            continue;
        };
        if let Some((label, after_link)) = parse_link_at(input, bracket_start) {
            out.push_str(label);
            idx = after_link;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn parse_link_at(input: &str, open_bracket: usize) -> Option<(&str, usize)> {
    let after_open = open_bracket + 1;
    let mut depth = 1usize;
    let mut close_bracket = None;
    for (rel, ch) in input.get(after_open..)?.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close_bracket = Some(after_open + rel);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_bracket = close_bracket?;
    if !input.get(close_bracket + 1..)?.starts_with('(') {
        return None;
    }
    let url_start = close_bracket + 2;
    let mut paren_depth = 1usize;
    let mut close_paren = None;
    for (rel, ch) in input.get(url_start..)?.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    close_paren = Some(url_start + rel);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_paren = close_paren?;
    Some((input.get(after_open..close_bracket)?, close_paren + 1))
}

/// Strips inline code backticks while keeping code content untouched by emphasis stripping
/// (so `` `src/**/*.ts` `` and `` `foo_bar` `` survive verbatim), and strips markdown emphasis
/// from non-code text around them.
fn strip_code_and_emphasis(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut text_start = 0;
    let mut idx = 0;
    while let Some(rest) = input.get(idx..) {
        if rest.is_empty() {
            break;
        }
        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            let body_start = idx + ticks;
            if let (Some(delim), Some(after_delim)) = (rest.get(..ticks), input.get(body_start..))
                && let Some(rel_end) = after_delim.find(delim)
                && let Some(inner) = after_delim.get(..rel_end)
            {
                if let Some(before) = input.get(text_start..idx) {
                    out.push_str(&strip_inline_emphasis(before));
                }
                out.push_str(inner);
                idx = body_start + rel_end + ticks;
                text_start = idx;
                continue;
            }
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        idx += ch.len_utf8();
    }
    if let Some(tail) = input.get(text_start..) {
        out.push_str(&strip_inline_emphasis(tail));
    }
    out
}

fn is_word_char(ch: Option<char>) -> bool {
    ch.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn strip_inline_emphasis(input: &str) -> String {
    // Strip paired `**`, `__`, `~~`, then single `*`, `_` while preserving glob stars
    // (`src/**/*.ts`), math (`5 * 3`), and snake_case (`term_0`, `snake_case_name`).
    let s = strip_paired_delim(input, "**", true, false);
    let s = strip_paired_delim(&s, "__", false, true);
    let s = strip_paired_delim(&s, "~~", false, false);
    let s = strip_paired_delim(&s, "*", true, false);
    strip_paired_delim(&s, "_", false, true)
}

fn strip_paired_delim(
    input: &str,
    delim: &str,
    forbid_glob_slash: bool,
    word_boundary_only: bool,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    let dlen = delim.len();
    let dchar = delim.chars().next().unwrap_or('*');
    while let Some(rest) = input.get(idx..) {
        if rest.is_empty() {
            break;
        }
        if rest.starts_with(delim) {
            let prev = input.get(..idx).and_then(|s| s.chars().next_back());
            let after_open = idx + dlen;
            let next_after_open = input.get(after_open..).and_then(|s| s.chars().next());
            let open_ok = next_after_open.is_some_and(|c| !c.is_whitespace() && c != dchar)
                && (!forbid_glob_slash || (prev != Some('/') && prev != Some(dchar)))
                && (!word_boundary_only || !is_word_char(prev));
            if open_ok
                && let Some(close_idx) = find_closing_delim(
                    input,
                    after_open,
                    delim,
                    forbid_glob_slash,
                    word_boundary_only,
                )
                && let Some(inner) = input.get(after_open..close_idx)
            {
                out.push_str(inner);
                idx = close_idx + dlen;
                continue;
            }
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn find_closing_delim(
    input: &str,
    start: usize,
    delim: &str,
    forbid_glob_slash: bool,
    word_boundary_only: bool,
) -> Option<usize> {
    let dlen = delim.len();
    let dchar = delim.chars().next().unwrap_or('*');
    let mut search = start;
    while let Some(rel) = input.get(search..).and_then(|s| s.find(delim)) {
        let pos = search + rel;
        if pos > start {
            let prev = input.get(start..pos).and_then(|s| s.chars().next_back());
            let after_close = pos + dlen;
            let next = input.get(after_close..).and_then(|s| s.chars().next());
            let close_ok = prev.is_some_and(|c| !c.is_whitespace() && c != dchar)
                && next != Some(dchar)
                && (!forbid_glob_slash || next != Some('/'))
                && (!word_boundary_only || !is_word_char(next));
            if close_ok {
                return Some(pos);
            }
        }
        search = pos + dlen;
    }
    None
}

/// Who changed a bot item, as its chat line says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NoteActor {
    Bot,
    Owner,
}

/// What happened to a bot item (Orca's `bots.items.chat.*` lines).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoteAction {
    Added,
    Commented,
    Linked(krill_proto::bots::BotItemLink),
    Status(krill_proto::bots::BotItemStatus),
    Updated,
    /// The bot's `MEMORY.md` changed (Orca's `NativeChatMemoryUpdatedRow`).
    Memory(MemoryReceipt),
    /// The bot proposed a new bot (Orca's `NativeChatBotCreateOfferCard`).
    CreateOffer(Box<krill_proto::bots::BotOffer>),
}

/// What a memory change added and removed, as its chat line's receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemoryReceipt {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Lines other than facts changed too (Orca's "MEMORY.md changed").
    pub other_changes: bool,
}

impl MemoryReceipt {
    /// Orca's `botMemoryUpdatedSummary`: "· 1 added, 2 removed", or "· N changes" past two kinds.
    pub(crate) fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.added.is_empty() {
            parts.push(ctext::MEMORY_ADDED_COUNT.format(&[("n", &self.added.len().to_string())]));
        }
        if !self.removed.is_empty() {
            parts.push(
                ctext::MEMORY_REMOVED_COUNT.format(&[("n", &self.removed.len().to_string())]),
            );
        }
        let count = self.added.len() + self.removed.len() + usize::from(self.other_changes);
        let tail = if self.other_changes || parts.len() > 2 {
            ctext::MEMORY_CHANGE_COUNT.format(&[("n", &count.to_string())])
        } else {
            parts.join(", ")
        };
        if tail.is_empty() {
            ctext::MEMORY_UPDATED.get().to_owned()
        } else {
            format!("{} · {tail}", ctext::MEMORY_UPDATED.get())
        }
    }
}

/// Controls turn status bars and settled-turn folding (Orca's `NativeChatWorkingStatus`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TurnFold {
    /// The last turn is still running: it keeps its work in view and shows "Working for {time}".
    pub live: bool,
    /// Fold settled work in simple view. Detailed view retains the original rows.
    pub fold_settled: bool,
    /// Prompts (absolute indices) whose turns the reader opened.
    pub expanded: BTreeSet<usize>,
}

pub(super) fn item_epoch_ms(item: &ChatItem) -> Option<u64> {
    let raw = item.at.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(parsed) = raw.parse::<u64>() {
        return Some(if parsed > 10_000_000_000 {
            parsed
        } else {
            parsed.saturating_mul(1_000)
        });
    }
    let secs = u64::try_from(krill_proto::time::parse_reset_epoch(raw)?).ok()?;
    let frac_ms = raw
        .split_once(['T', 't', ' '])
        .and_then(|(_, time)| time.split_once(['.', ',']))
        .map_or(0, |(_, frac)| {
            let digits: String = frac
                .chars()
                .take_while(char::is_ascii_digit)
                .take(3)
                .collect();
            match digits.len() {
                0 => 0,
                1 => digits.parse::<u64>().unwrap_or(0) * 100,
                2 => digits.parse::<u64>().unwrap_or(0) * 10,
                _ => digits.parse::<u64>().unwrap_or(0),
            }
        });
    Some(secs.saturating_mul(1_000).saturating_add(frac_ms))
}

fn item_epoch_secs(item: &ChatItem) -> Option<u64> {
    item_epoch_ms(item).map(|ms| ms / 1_000)
}

/// Orca's turn fold: under each settled prompt a "Worked for" line, and unless opened, the turn's
/// work runs and its earlier replies hidden behind its last reply (the answer).
fn fold_turns(
    rows: Vec<DisplayRow>,
    base_index: usize,
    items: &[Arc<ChatItem>],
    fold: &TurnFold,
) -> Vec<DisplayRow> {
    let users: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(pos, row)| match row {
            DisplayRow::Item { item, .. }
                if item.kind == ChatItemKind::User && !is_task_row(item) =>
            {
                Some(pos)
            }
            _ => None,
        })
        .collect();
    let replies = |row: &DisplayRow| {
        matches!(row, DisplayRow::Item { item, .. }
            if item.kind == ChatItemKind::Assistant && !is_task_row(item))
    };
    let mut out = Vec::with_capacity(rows.len() + users.len() + 1);
    let mut rows = rows.into_iter().enumerate().peekable();
    let first_user = users.first().copied().unwrap_or(usize::MAX);
    let at = |abs: usize| {
        abs.checked_sub(base_index)
            .and_then(|rel| items.get(rel))
            .and_then(|item| item_epoch_secs(item))
    };
    // Rows before the first prompt stay as they are.
    while let Some((_, row)) = rows.next_if(|(pos, _)| *pos < first_user) {
        out.push(row);
    }
    for turn in 0..users.len() {
        let next_user = users.get(turn + 1).copied().unwrap_or(usize::MAX);
        let Some((_, user_row)) = rows.next() else {
            break;
        };
        let user_abs = user_row.span().start();
        let mut body: Vec<DisplayRow> = Vec::new();
        let mut trailing_after_boundary: Vec<DisplayRow> = Vec::new();
        let mut hit_boundary = false;
        while let Some((_, row)) = rows.next_if(|(pos, _)| *pos < next_user) {
            if !hit_boundary
                && matches!(
                    row,
                    DisplayRow::Notice { .. }
                        | DisplayRow::ContextCleared { .. }
                        | DisplayRow::HarnessSwitch { .. }
                        | DisplayRow::ContextRollover { .. }
                )
            {
                hit_boundary = true;
            }
            if hit_boundary {
                trailing_after_boundary.push(row);
            } else {
                body.push(row);
            }
        }
        let last_turn = turn + 1 == users.len() && !hit_boundary;
        let raw_end = body
            .iter()
            // These hang on the message below them, which may be the next prompt, or belong to
            // work beside the turn.
            .filter(|r| {
                !r.is_task()
                    && !matches!(
                        r,
                        DisplayRow::ItemNote { .. } | DisplayRow::UnreadDivider { .. }
                    )
            })
            .map(|r| r.span().end())
            .max()
            .unwrap_or(user_abs + 1);
        let start = at(user_abs);
        out.push(user_row);
        if last_turn && fold.live {
            out.push(DisplayRow::TurnBar {
                user_abs_idx: user_abs,
                worked_secs: None,
                started_at_secs: start,
                folds: false,
                expanded: false,
            });
            out.extend(body);
            continue;
        }
        if !fold.fold_settled
            || !body.iter().any(|r| {
                replies(r)
                    && matches!(r, DisplayRow::Item {item,..} if !item.text.trim().is_empty())
            })
            || body
                .iter()
                .any(|r| matches!(r, DisplayRow::WorkRun(run) if run.counts.errors > 0))
        {
            out.extend(body);
            out.extend(trailing_after_boundary);
            continue;
        }
        let worked = start.and_then(|start| {
            let end = (user_abs + 1..raw_end).rev().find_map(at)?;
            Some(end.saturating_sub(start))
        });
        let answer = body.iter().rposition(replies);
        // A multipart answer can have several consecutive assistant messages. Only
        // collapse commentary before the last tool run, never the final response parts.
        let last_work = body
            .iter()
            .rposition(|r| matches!(r, DisplayRow::WorkRun(_)));
        let folded = |pos: usize, row: &DisplayRow| match row {
            DisplayRow::WorkRun(_) => true,
            DisplayRow::Item { item, .. } => {
                replies(row)
                    && Some(pos) != answer
                    && last_work.is_some_and(|work| pos < work)
                    && !item.is_error
                    && item.file_path.is_empty()
            }
            DisplayRow::TimeDivider { .. }
            | DisplayRow::UnreadDivider { .. }
            | DisplayRow::ContextCleared { .. }
            | DisplayRow::HarnessSwitch { .. }
            | DisplayRow::ContextRollover { .. }
            | DisplayRow::BotCard { .. }
            | DisplayRow::QuestionBatch { .. }
            | DisplayRow::ItemNote { .. }
            | DisplayRow::Notice { .. }
            | DisplayRow::TurnBar { .. } => false,
        };
        let folds = body.iter().enumerate().any(|(pos, row)| folded(pos, row));
        // Without a duration the bar would only repeat the run's own "Activity" line.
        let folds_words = body
            .iter()
            .enumerate()
            .any(|(pos, row)| matches!(row, DisplayRow::Item { .. }) && folded(pos, row));
        if !folds_words && worked.is_none() {
            out.extend(body);
            out.extend(trailing_after_boundary);
            continue;
        }
        let expanded = fold.expanded.contains(&user_abs);
        out.push(DisplayRow::TurnBar {
            user_abs_idx: user_abs,
            worked_secs: worked,
            started_at_secs: start,
            folds,
            expanded,
        });
        out.extend(
            body.into_iter()
                .enumerate()
                .filter(|(pos, row)| expanded || !folded(*pos, row))
                .map(|(_, row)| row),
        );
        out.extend(trailing_after_boundary);
    }
    out.extend(rows.map(|(_, row)| row));
    // Mail (worker reports, bot messages) starts turns too, with no owner prompt to hang the
    // status line on: head the live turn under the newest notice instead.
    if fold.live
        && let Some(pos) = out.iter().rposition(|row| {
            matches!(
                row,
                DisplayRow::Notice { .. }
                    | DisplayRow::ContextCleared { .. }
                    | DisplayRow::HarnessSwitch { .. }
                    | DisplayRow::ContextRollover { .. }
                    | DisplayRow::TurnBar { .. }
            )
        })
        && let DisplayRow::Notice { abs_idx, .. } = out[pos]
    {
        out.insert(
            pos + 1,
            DisplayRow::TurnBar {
                user_abs_idx: abs_idx,
                worked_secs: None,
                started_at_secs: at(abs_idx),
                folds: false,
                expanded: false,
            },
        );
    }
    out
}

/// Formats completed turn durations in the active UI language (`16초`/`16s`, `2분 5초`/`2m 5s`, `1시간 2분`/`1h 2m`).
pub(super) fn format_turn_duration(secs: u64) -> String {
    format_elapsed_secs(secs)
}

/// One change to a bot's item shown in its chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemNote {
    pub at_ms: u64,
    pub actor: NoteActor,
    pub action: NoteAction,
    /// Stable UID of the referenced bot item (used for coalescing and panel jump).
    pub item_uid: Option<String>,
    /// The item's number, as its `#79` tag.
    pub number: Option<u64>,
    pub title: String,
    /// The item's status at the time of this event (its chip glyph).
    pub status: krill_proto::bots::BotItemStatus,
    /// A comment's words.
    pub detail: String,
    /// Drawn as the item's own card: the change that began or finished its current work.
    pub card: bool,
}

/// Whether a delivered notice is a report or something that wants an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Update,
    Message,
}

/// Mail Krill typed into a bot's session (worker reports, bot mail, external messages), drawn as
/// an activity line naming its senders instead of an owner bubble.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InboundNotice {
    pub kind: NoticeKind,
    pub from: Vec<String>,
    pub detail: String,
}

/// Parses the prompts krilld delivers (`registry.rs` idle mail pointer, `bots/runtime.rs` bot
/// mail and external messages). `None` for anything else.
pub(crate) fn parse_inbound_notice(text: &str) -> Option<InboundNotice> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("[Krill orchestration] Unread mail.") {
        let mut kind = NoticeKind::Update;
        let mut from = Vec::new();
        let mut list = rest
            .trim_start()
            .strip_prefix("From: ")
            .and_then(|s| s.split_once(". Read with:"))
            .map_or("", |(list, _)| list);
        // `'<shell-quoted name>' (<type>)`, comma separated.
        while let Some((name, after)) = list.strip_prefix('\'').and_then(|s| s.split_once("' (")) {
            let Some((ty, after)) = after.split_once(')') else {
                break;
            };
            if matches!(ty, "question" | "escalation" | "decision_gate") {
                kind = NoticeKind::Message;
            }
            from.push(name.replace("'\\''", "'"));
            list = after.strip_prefix(", ").unwrap_or_default();
        }
        if from.is_empty() {
            // Pointers from daemons before senders were named.
            from.push(
                krill_app_core::i18n::catalog::chat::ORCHESTRATION_SENDER
                    .get()
                    .to_owned(),
            );
        }
        return Some(InboundNotice {
            kind,
            from,
            detail: String::new(),
        });
    }
    if let Some(rest) = text.strip_prefix("[Krill bot mail from ") {
        let (from, rest) = rest.split_once("] Subject: ")?;
        let (subject, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let detail = [subject.trim(), body.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        return Some(InboundNotice {
            kind: NoticeKind::Message,
            from: vec![from.to_owned()],
            detail,
        });
    }
    let rest = text.strip_prefix("[Krill external message via ")?;
    let (head, body) = rest.split_once("]\n")?;
    let source = head.split(" | ").next().unwrap_or_default();
    let sender = head
        .split_once(" | from: ")
        .map_or("", |(_, s)| s)
        .rsplit_once(" (")
        .map_or("", |(name, _)| name);
    // Drop the `<<<` / `>>>` fences around the quoted text.
    let mut lines: Vec<&str> = body.lines().collect();
    if lines
        .first()
        .is_some_and(|l| l.len() >= 3 && l.bytes().all(|b| b == b'<'))
    {
        lines.remove(0);
    }
    if let Some(end) = lines
        .iter()
        .rposition(|l| l.len() >= 3 && l.bytes().all(|b| b == b'>'))
    {
        lines.remove(end);
    }
    Some(InboundNotice {
        kind: NoticeKind::Message,
        from: vec![format!("{sender} ({source})")],
        detail: lines.join("\n").trim().to_owned(),
    })
}

/// A recorded prompt turn's timestamp and cleaned text for stable `ItemNote` placement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnStamp {
    pub at_ms: u64,
    pub text: String,
}

impl TurnStamp {
    #[cfg(test)]
    #[must_use]
    pub(crate) fn time_only(at_ms: u64) -> Self {
        Self {
            at_ms,
            text: String::new(),
        }
    }
}

fn turn_stamp_matches_user(stamp_text: &str, item: &ChatItem) -> bool {
    let stamp = stamp_text.trim();
    if stamp.is_empty() {
        return false;
    }
    let item_clean = krill_proto::git::clean_prompt_display(
        &item.text,
        krill_proto::git::MAX_PROMPT_DISPLAY_CHARS,
    );
    if item_clean.as_deref() == Some(stamp) {
        return true;
    }
    if item.file_path.is_empty() {
        return false;
    }
    // `krilld::agent_history::chat::take_leading_image_paths` strips leading attached image paths
    // out of `item.text` into `item.file_path`, while `SessionPromptHistory` keeps them in the
    // raw submitted payload (and may truncate at `MAX_PROMPT_DISPLAY_CHARS` with `…`).
    let mut rest = stamp;
    let mut stripped_any = false;
    for path in item
        .file_path
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let trimmed = rest.trim_start();
        let after = trimmed
            .strip_prefix(&format!("'{path}'"))
            .or_else(|| trimmed.strip_prefix(&format!("\"{path}\"")))
            .or_else(|| trimmed.strip_prefix(path));
        if let Some(next) = after {
            rest = next.trim_start();
            stripped_any = true;
        }
    }
    if !stripped_any {
        return false;
    }
    let Some(norm) = item_clean.as_deref() else {
        return rest.is_empty();
    };
    if rest == norm
        || krill_proto::git::clean_prompt_display(rest, krill_proto::git::MAX_PROMPT_DISPLAY_CHARS)
            .as_deref()
            == Some(norm)
    {
        return true;
    }
    rest.strip_suffix('…')
        .map(str::trim_end)
        .is_some_and(|prefix| !prefix.is_empty() && norm.starts_with(prefix))
}

fn coalesce_slot_notes(slot: Vec<Arc<ItemNote>>) -> Vec<Arc<ItemNote>> {
    let mut out: Vec<Arc<ItemNote>> = Vec::with_capacity(slot.len());
    let mut seen: HashMap<(NoteActor, String), usize> = HashMap::new();
    for note in slot {
        let coalescable = note.item_uid.is_some()
            && !matches!(
                note.action,
                NoteAction::Memory(_) | NoteAction::CreateOffer(_) | NoteAction::Linked(_)
            )
            && (note.detail.is_empty() || !matches!(note.action, NoteAction::Commented));
        if coalescable && let Some(uid) = note.item_uid.as_ref() {
            let key = (note.actor, uid.clone());
            if let Some(&idx) = seen.get(&key) {
                let prev = &out[idx];
                let chosen_action = match (&prev.action, &note.action) {
                    (NoteAction::Status(st), NoteAction::Updated) => NoteAction::Status(*st),
                    _ => note.action.clone(),
                };
                out[idx] = Arc::new(ItemNote {
                    action: chosen_action,
                    card: prev.card || note.card,
                    ..(*note).clone()
                });
                continue;
            }
            seen.insert(key, out.len());
        }
        out.push(note);
    }
    out
}

/// The notes the chat has left to tell. From a task's first row on, the cards on its rows say how
/// it stands, and its answers say the rest.
fn untold_notes<'a>(
    items: &[Arc<ChatItem>],
    notes: &'a [Arc<ItemNote>],
) -> std::borrow::Cow<'a, [Arc<ItemNote>]> {
    /// krilld adds an item just before the message that opened it.
    const OPENING_MS: u64 = 5_000;
    let mut told: HashMap<&str, u64> = HashMap::new();
    for item in items.iter().filter(|item| is_task_row(item)) {
        if let Some(at_ms) = item_epoch_ms(item) {
            told.entry(&item.tool_id)
                .or_insert(at_ms.saturating_sub(OPENING_MS));
        }
    }
    if told.is_empty() {
        return notes.into();
    }
    let left = |note: &&Arc<ItemNote>| {
        let row = note.item_uid.as_deref().and_then(|uid| told.get(uid));
        note.actor != NoteActor::Bot
            || row.is_none_or(|since| note.at_ms < *since)
            || !matches!(
                note.action,
                NoteAction::Added
                    | NoteAction::Updated
                    | NoteAction::Commented
                    | NoteAction::Status(_)
            )
    };
    notes.iter().filter(left).cloned().collect()
}

fn span_latest_epoch_ms(base_index: usize, items: &[Arc<ChatItem>], span: RawSpan) -> Option<u64> {
    (span.start()..span.end()).rev().find_map(|abs| {
        abs.checked_sub(base_index)
            .and_then(|rel| items.get(rel))
            .and_then(|it| item_epoch_ms(it))
    })
}

fn interleave_notes(
    rows: Vec<DisplayRow>,
    base_index: usize,
    items: &[Arc<ChatItem>],
    notes: &[Arc<ItemNote>],
    turn_stamps: &[TurnStamp],
    observed_user_at_ms: &std::collections::BTreeMap<usize, u64>,
    end_abs: usize,
) -> Vec<DisplayRow> {
    #[derive(Clone, Copy)]
    struct RowAnchor {
        pos: usize,
        at_ms: u64,
        inclusive: bool,
    }
    // Owner turns, oldest first. Prefer each transcript row's own daemon timestamp (`item.at`),
    // then text-matched `SessionPromptHistory` turns (same host daemon clock domain), and only
    // fall back to local `observed_user_at_ms` compensated for any remote clock skew (G3).
    let users: Vec<(usize, usize, &ChatItem)> = rows
        .iter()
        .enumerate()
        .filter_map(|(pos, row)| match row {
            DisplayRow::Item { abs_idx, item } if item.kind == ChatItemKind::User => {
                Some((pos, *abs_idx, item.as_ref()))
            }
            _ => None,
        })
        .collect();
    let mut resolved: Vec<Option<u64>> = users
        .iter()
        .map(|&(_, _, item)| item_epoch_ms(item))
        .collect();
    // Estimate local-to-daemon clock offset (daemon_ms - local_ms) when both exist on any row
    // so remote host clock skew never shifts fallback timestamps across turns (G3).
    let clock_offset_ms: Option<i128> = {
        let mut samples: Vec<i128> = users
            .iter()
            .zip(&resolved)
            .filter_map(|(&(_, abs_idx, _), &daemon_ms)| {
                let daemon = daemon_ms?;
                let local = *observed_user_at_ms.get(&abs_idx)?;
                Some(i128::from(daemon) - i128::from(local))
            })
            .collect();
        if samples.is_empty() {
            None
        } else {
            samples.sort_unstable();
            Some(samples[samples.len() / 2])
        }
    };
    let adjust_observed = |obs_ms: u64| -> u64 {
        match clock_offset_ms {
            Some(offset) => u64::try_from((i128::from(obs_ms) + offset).max(0)).unwrap_or(u64::MAX),
            None => obs_ms,
        }
    };
    let has_text_stamps = turn_stamps.iter().any(|stamp| !stamp.text.is_empty());
    if has_text_stamps {
        let mut stamp_idx = 0_usize;
        for i in (0..users.len()).rev() {
            let abs_idx = users[i].1;
            let item = users[i].2;
            let anchor_hint = resolved[i].or_else(|| {
                observed_user_at_ms
                    .get(&abs_idx)
                    .copied()
                    .map(adjust_observed)
            });
            let matched = turn_stamps[stamp_idx..]
                .iter()
                .enumerate()
                .filter(|(_, s)| turn_stamp_matches_user(&s.text, item))
                .find(|(_, s)| {
                    // When we already know this row's approximate timestamp, don't bind it to a
                    // brand-new ahead-of-transcript duplicate-text submission from a later turn.
                    anchor_hint.is_none_or(|hint| hint.abs_diff(s.at_ms) <= 10_000)
                })
                .map(|(rel, _)| stamp_idx + rel);
            if let Some(found) = matched {
                let stamp_ms = turn_stamps[found].at_ms;
                match resolved[i] {
                    None => resolved[i] = Some(stamp_ms),
                    Some(own_ms) if own_ms % 1_000 == 0 && own_ms.abs_diff(stamp_ms) < 2_000 => {
                        resolved[i] = Some(stamp_ms);
                    }
                    Some(_) => {}
                }
                stamp_idx = found + 1;
            }
        }
    } else if !turn_stamps.is_empty() {
        let mut ti = 0_usize;
        for i in (0..users.len()).rev() {
            if resolved[i].is_none()
                && !observed_user_at_ms.contains_key(&users[i].1)
                && let Some(stamp) = turn_stamps.get(ti)
            {
                resolved[i] = Some(stamp.at_ms);
                ti += 1;
            }
        }
    }
    for (slot, &(_, abs_idx, _)) in resolved.iter_mut().zip(&users) {
        if slot.is_none()
            && let Some(&obs_ms) = observed_user_at_ms.get(&abs_idx)
        {
            *slot = Some(adjust_observed(obs_ms));
        }
    }
    let user_resolved_by_pos: HashMap<usize, u64> = users
        .iter()
        .zip(resolved)
        .filter_map(|(&(pos, _, _), at)| at.map(|at| (pos, at)))
        .collect();

    // P0-2: Anchor notes against ALL timestamped `DisplayRow`s (`User`, `Assistant`, `BotCard`,
    // `Notice`, `ContextCleared`), using preceding `WorkRun` timestamps as fallback when an
    // `Assistant` row omits `item.at`. In-turn notes (`note.at_ms <= assistant_at_ms`) thus place
    // right before the final `Assistant` response instead of piling up at `rows.len()`.
    let mut anchors: Vec<RowAnchor> = Vec::new();
    let mut last_work_run_end_ms: Option<u64> = None;
    for (pos, row) in rows.iter().enumerate() {
        match row {
            DisplayRow::Item { item, .. } if item.kind == ChatItemKind::User => {
                last_work_run_end_ms = None;
                if let Some(&at_ms) = user_resolved_by_pos.get(&pos) {
                    anchors.push(RowAnchor {
                        pos,
                        at_ms,
                        inclusive: false,
                    });
                }
            }
            DisplayRow::WorkRun(run) => {
                if let Some(end_ms) = span_latest_epoch_ms(base_index, items, run.span) {
                    last_work_run_end_ms = Some(end_ms);
                }
            }
            DisplayRow::Item { item, .. } if item.kind == ChatItemKind::Assistant => {
                if let Some(at_ms) = item_epoch_ms(item).or(last_work_run_end_ms) {
                    anchors.push(RowAnchor {
                        pos,
                        at_ms,
                        inclusive: true,
                    });
                }
            }
            DisplayRow::BotCard { abs_idx, .. } => {
                let card_ms = abs_idx
                    .checked_sub(base_index)
                    .and_then(|rel| items.get(rel))
                    .and_then(|it| item_epoch_ms(it))
                    .or(last_work_run_end_ms);
                if let Some(at_ms) = card_ms {
                    anchors.push(RowAnchor {
                        pos,
                        at_ms,
                        inclusive: true,
                    });
                }
            }
            DisplayRow::Notice { abs_idx, .. }
            | DisplayRow::ContextCleared { abs_idx }
            | DisplayRow::HarnessSwitch { abs_idx, .. }
            | DisplayRow::ContextRollover { abs_idx, .. } => {
                last_work_run_end_ms = None;
                if let Some(at_ms) = abs_idx
                    .checked_sub(base_index)
                    .and_then(|rel| items.get(rel))
                    .and_then(|it| item_epoch_ms(it))
                {
                    anchors.push(RowAnchor {
                        pos,
                        at_ms,
                        inclusive: false,
                    });
                }
            }
            _ => {}
        }
    }

    let mut before: Vec<Vec<Arc<ItemNote>>> = vec![Vec::new(); rows.len() + 1];
    let mut sorted: Vec<&Arc<ItemNote>> = notes.iter().collect();
    sorted.sort_by_key(|n| n.at_ms);
    for note in sorted {
        let at = anchors
            .iter()
            .find(|a| {
                if a.inclusive {
                    a.at_ms >= note.at_ms
                } else {
                    a.at_ms > note.at_ms
                }
            })
            .map_or(rows.len(), |a| a.pos);
        if let Some(slot) = before.get_mut(at) {
            slot.push(Arc::clone(note));
        }
    }
    let mut out = Vec::with_capacity(rows.len() + notes.len());
    let mut slots = before.into_iter().map(coalesce_slot_notes);
    for row in rows {
        let anchor_abs_idx = row.span().start();
        for note in slots.next().unwrap_or_default() {
            out.push(DisplayRow::ItemNote {
                anchor_abs_idx,
                note,
            });
        }
        out.push(row);
    }
    for note in slots.next().unwrap_or_default() {
        out.push(DisplayRow::ItemNote {
            anchor_abs_idx: end_abs.saturating_sub(1),
            note,
        });
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WorkCounts {
    pub read: usize,
    pub edit: usize,
    pub search: usize,
    pub command: usize,
    pub other: usize,
    pub reasoning: usize,
    pub tool_calls: usize,
    pub errors: usize,
}

#[derive(Clone, Debug)]
pub(super) struct WorkRun {
    pub span: RawSpan,
    pub steps: Vec<WorkStep>,
    pub counts: WorkCounts,
    pub category_counts: Vec<(ToolCategory, usize)>,
    pub latest_detail: String,
    pub has_tool_detail: bool,
    pub translated_fingerprint: u64,
    pub changed_files: usize,
    pub diff_added: usize,
    pub diff_deleted: usize,
}

/// Returns true when `text` contains recognizable `unified/apply_patch` diff headers and lines.
pub(super) fn is_unified_diff(text: &str) -> bool {
    let mut has_marker = false;
    let mut has_delta = false;
    for line in text.lines() {
        if line.starts_with("@@")
            || line.starts_with("*** Begin Patch")
            || line.starts_with("diff --git ")
            || line.starts_with("+++ ")
            || line.starts_with("--- ")
        {
            has_marker = true;
        } else if (line.starts_with('+') && !line.starts_with("+++"))
            || (line.starts_with('-') && !line.starts_with("---"))
        {
            has_delta = true;
        }
        if has_marker && has_delta {
            return true;
        }
    }
    false
}

/// Counts added/removed lines and modified file headers in unified diffs.
pub(super) fn parse_diff_stats(text: &str, files: &mut BTreeSet<String>) -> (usize, usize) {
    if !is_unified_diff(text) {
        return (0, 0);
    }
    let mut added = 0usize;
    let mut deleted = 0usize;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let clean = rest.trim().strip_prefix("b/").unwrap_or(rest.trim());
            if !clean.is_empty() && clean != "/dev/null" {
                files.insert(clean.to_owned());
            }
        } else if let Some(rest) = line
            .strip_prefix("*** Update File: ")
            .or_else(|| line.strip_prefix("*** Add File: "))
            .or_else(|| line.strip_prefix("*** Delete File: "))
        {
            let clean = rest.trim();
            if !clean.is_empty() {
                files.insert(clean.to_owned());
            }
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            deleted += 1;
        }
    }
    (added, deleted)
}

impl WorkRun {
    fn from_slice(span: RawSpan, slice: &[Arc<ChatItem>]) -> Self {
        let mut steps: Vec<WorkStep> = Vec::with_capacity(slice.len());
        let mut counts = WorkCounts::default();
        let mut category_counts: Vec<(ToolCategory, usize)> = Vec::new();
        let mut tool_detail = None;
        let mut thought_detail = None;
        let mut files = BTreeSet::new();
        let mut diff_added = 0usize;
        let mut diff_deleted = 0usize;
        let mut translated_hasher = std::collections::hash_map::DefaultHasher::new();

        for (offset, item) in slice.iter().enumerate() {
            let abs_idx = span.start() + offset;
            match item.kind {
                ChatItemKind::ToolCall => {
                    counts.tool_calls += 1;
                    let category = ToolCategory::from_name_and_title(&item.tool_name, &item.title);
                    match category {
                        ToolCategory::Read => counts.read += 1,
                        ToolCategory::Edit => {
                            counts.edit += 1;
                            if !item.file_path.trim().is_empty() {
                                files.insert(item.file_path.trim().to_owned());
                            }
                        }
                        ToolCategory::Search | ToolCategory::ListFiles => counts.search += 1,
                        ToolCategory::Command => counts.command += 1,
                        ToolCategory::WebFetch
                        | ToolCategory::WebSearch
                        | ToolCategory::Agent
                        | ToolCategory::Todo
                        | ToolCategory::Mcp
                        | ToolCategory::Other => counts.other += 1,
                    }
                    let (a, d) = parse_diff_stats(&item.text, &mut files);
                    diff_added += a;
                    diff_deleted += d;
                    if let Some((_, count)) =
                        category_counts.iter_mut().find(|(cat, _)| *cat == category)
                    {
                        *count += 1;
                    } else {
                        category_counts.push((category, 1));
                    }
                    if item.is_error {
                        counts.errors += 1;
                    }
                    let detail = call_detail(item);
                    if !detail.is_empty() {
                        tool_detail = Some(detail);
                    }
                    steps.push(WorkStep::Tool(ToolPair::CallOnly {
                        call_abs_idx: abs_idx,
                        call: Arc::clone(item),
                    }));
                }
                ChatItemKind::ToolResult => {
                    let matched_step = if item.tool_id.is_empty() {
                        steps
                            .iter()
                            .position(|step| {
                                matches!(
                                    step,
                                    WorkStep::Tool(ToolPair::CallOnly { call, .. })
                                        if call.tool_id.is_empty()
                                )
                            })
                            .or_else(|| {
                                steps.iter().position(|step| {
                                    matches!(step, WorkStep::Tool(ToolPair::CallOnly { .. }))
                                })
                            })
                    } else {
                        steps.iter().position(|step| {
                            matches!(
                                step,
                                WorkStep::Tool(ToolPair::CallOnly { call, .. })
                                    if call.tool_id == item.tool_id
                            )
                        })
                    };

                    if let Some(step_idx) = matched_step
                        && let Some(WorkStep::Tool(pair)) = steps.get_mut(step_idx)
                        && let ToolPair::CallOnly { call_abs_idx, call } = pair
                    {
                        let call_abs_idx = *call_abs_idx;
                        let call = Arc::clone(call);
                        if item.is_error && !call.is_error {
                            counts.errors += 1;
                        }
                        *pair = ToolPair::CallAndResult {
                            call_abs_idx,
                            call,
                            result_abs_idx: abs_idx,
                            result: Arc::clone(item),
                        };
                    } else {
                        if item.is_error {
                            counts.errors += 1;
                        }
                        let detail = orphan_result_detail(item);
                        if !detail.is_empty() {
                            tool_detail = Some(detail);
                        }
                        steps.push(WorkStep::Tool(ToolPair::OrphanResult {
                            result_abs_idx: abs_idx,
                            result: Arc::clone(item),
                        }));
                    }
                }
                ChatItemKind::Reasoning => {
                    use std::hash::Hash as _;
                    counts.reasoning += 1;
                    abs_idx.hash(&mut translated_hasher);
                    item.translated_text.hash(&mut translated_hasher);
                    let (display_text, _) =
                        display_reasoning_text(&item.text, item.translated_text.as_deref(), false);
                    let detail = first_non_empty_line(display_text);
                    if !detail.is_empty() {
                        thought_detail = Some(detail);
                    }
                    steps.push(WorkStep::Reasoning {
                        abs_idx,
                        item: Arc::clone(item),
                    });
                }
                ChatItemKind::Assistant => {
                    let item = match krill_proto::bots::strip_quiet_marker(&item.text) {
                        Some("") => continue,
                        Some(cleaned) => Arc::new(ChatItem {
                            text: cleaned.to_owned(),
                            ..(**item).clone()
                        }),
                        None => Arc::clone(item),
                    };
                    steps.push(WorkStep::Note { abs_idx, item });
                }
                _ => {}
            }
        }

        let has_tool_detail = tool_detail.is_some();
        Self {
            span,
            steps,
            counts,
            category_counts,
            latest_detail: tool_detail.or(thought_detail).unwrap_or("").to_owned(),
            has_tool_detail,
            translated_fingerprint: std::hash::Hasher::finish(&translated_hasher),
            changed_files: files.len(),
            diff_added,
            diff_deleted,
        }
    }

    pub(super) fn diff_summary_label(&self) -> Option<String> {
        if self.changed_files == 0 && self.diff_added == 0 && self.diff_deleted == 0 {
            return None;
        }
        Some(ctext::RUN_CHANGED_FILES.format(&[
            ("files", &self.changed_files.max(1).to_string()),
            ("added", &self.diff_added.to_string()),
            ("deleted", &self.diff_deleted.to_string()),
        ]))
    }

    #[cfg(test)]
    pub(super) fn summary_label(&self) -> String {
        self.header_label(false)
    }

    pub(super) fn header_label(&self, is_live: bool) -> String {
        if self.counts.tool_calls == 0 {
            if self.counts.reasoning > 0 {
                return ctext::RUN_REASONING.format(&[("n", &self.counts.reasoning.to_string())]);
            }
            return ctext::RUN_ACTIVITY.get().to_owned();
        }
        if self.category_counts.is_empty() {
            return ctext::RUN_ACTIVITY.get().to_owned();
        }
        // The turn being live does not make a finished call "reading": only one without a result is.
        let running = |category| {
            is_live
                && self.steps.iter().any(|step| {
                    matches!(step, WorkStep::Tool(ToolPair::CallOnly { call, .. })
                        if ToolCategory::from_name_and_title(&call.tool_name, &call.title) == category)
                })
        };
        let mut parts = Vec::with_capacity(self.category_counts.len());
        for (ix, &(category, count)) in self.category_counts.iter().enumerate() {
            let clause = category.summary_clause(count, running(category));
            parts.push(if ix == 0 {
                clause
            } else {
                lowercase_ascii_initial(clause)
            });
        }
        parts.join(", ")
    }

    pub(super) fn plain_activity(&self) -> &'static str {
        for step in self.steps.iter().rev() {
            if let WorkStep::Tool(ToolPair::CallOnly { call, .. }) = step {
                return match ToolCategory::from_name_and_title(&call.tool_name, &call.title) {
                    ToolCategory::Read | ToolCategory::ListFiles | ToolCategory::WebFetch => {
                        ctext::WORK_READ.get()
                    }
                    ToolCategory::Search | ToolCategory::WebSearch => ctext::WORK_SEARCH.get(),
                    ToolCategory::Edit => ctext::WORK_EDIT.get(),
                    ToolCategory::Todo => ctext::WORK_PLAN.get(),
                    ToolCategory::Agent => ctext::WORK_AGENT.get(),
                    _ => ctext::WORK_TOOL.get(),
                };
            }
        }
        match self.steps.last() {
            Some(WorkStep::Reasoning { .. }) => ctext::STREAMING_THINKING.get(),
            _ => ctext::WORK_RESULT.get(),
        }
    }

    pub(super) fn header_icon(&self) -> IconName {
        self.category_counts
            .first()
            .map_or(IconName::Brain, |(cat, _)| cat.icon())
    }

    pub(super) fn failed_count_label(&self) -> Option<String> {
        (self.counts.errors > 0)
            .then(|| ctext::RUN_FAILED_N.format(&[("n", &self.counts.errors.to_string())]))
    }

    pub(super) fn total_tools(&self) -> usize {
        self.counts.tool_calls
    }

    pub(super) fn completed_tools(&self) -> usize {
        self.steps
            .iter()
            .filter(|step| matches!(step, WorkStep::Tool(ToolPair::CallAndResult { .. })))
            .count()
    }

    pub(super) fn progress_label(&self, is_live: bool) -> Option<String> {
        let total = self.total_tools();
        (is_live && total > 0).then(|| format!("{}/{}", self.completed_tools(), total))
    }

    #[cfg(test)]
    pub(super) fn active_detail(&self) -> &str {
        self.active_detail_with(|_| false)
    }

    pub(super) fn active_detail_with(&self, show_original: impl Fn(usize) -> bool) -> &str {
        for step in self.steps.iter().rev() {
            if let WorkStep::Tool(ToolPair::CallOnly { call, .. }) = step {
                let detail = call_detail(call);
                if !detail.is_empty() {
                    return detail;
                }
            }
        }
        if !self.has_tool_detail {
            for step in self.steps.iter().rev() {
                if let WorkStep::Reasoning { abs_idx, item } = step {
                    let (text, _) = display_reasoning_text(
                        &item.text,
                        item.translated_text.as_deref(),
                        show_original(*abs_idx),
                    );
                    let detail = first_non_empty_line(text);
                    if !detail.is_empty() {
                        return detail;
                    }
                }
            }
        }
        self.latest_detail.as_str()
    }

    /// Returns the in-flight tool call description (`"{verb} · {detail}"`) when a tool call has
    /// not yet returned a result, matching Orca's active tool activity line.
    pub(super) fn running_tool_label(&self) -> Option<String> {
        for step in self.steps.iter().rev() {
            if let WorkStep::Tool(ToolPair::CallOnly { call, .. }) = step {
                let category = ToolCategory::from_name_and_title(&call.tool_name, &call.title);
                let verb = category.verb(true, call.is_error);
                let detail = call_detail(call);
                return Some(if detail.is_empty() {
                    verb.to_owned()
                } else {
                    format!("{verb} · {detail}")
                });
            }
        }
        None
    }
}

/// What krilld's stream buffers say the agent is producing this instant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LiveStream {
    pub replying: bool,
    pub thinking: bool,
}

/// The step a live turn is on, shown after its elapsed time in the turn's one status line.
/// `None` when "Working for {time}" already says everything. Priority (matching Orca's
/// `describeNativeChatActiveTurnLabel`): Stopping… > in-flight tool call > reply > thinking >
/// going over the last tool result.
pub(super) fn live_phase(
    feed: &DisplayFeed,
    stream: LiveStream,
    detailed: bool,
    stopping: bool,
) -> Option<String> {
    if stopping {
        return Some(ctext::STOPPING.get().to_owned());
    }
    // Item notes, cards and tasks land below the work mid-turn; they do not change what is running.
    let last = feed.rows().iter().rev().find(|row| {
        !row.is_task()
            && !matches!(
                row,
                DisplayRow::ItemNote { .. }
                    | DisplayRow::BotCard { .. }
                    | DisplayRow::TimeDivider { .. }
                    | DisplayRow::UnreadDivider { .. }
            )
    });
    let run = match last {
        Some(DisplayRow::WorkRun(run)) => Some(run),
        _ => None,
    };
    if let Some((run, tool)) = run.and_then(|run| Some((run, run.running_tool_label()?))) {
        return Some(if detailed {
            tool
        } else {
            run.plain_activity().to_owned()
        });
    }
    if stream.replying {
        return Some(ctext::STREAMING_REPLYING.get().to_owned());
    }
    let thought_last = matches!(
        last,
        Some(DisplayRow::Item { item, .. }) if item.kind == ChatItemKind::Reasoning
    );
    if stream.thinking || thought_last {
        return Some(ctext::STREAMING_THINKING.get().to_owned());
    }
    run.map(|run| run.plain_activity().to_owned())
}

/// The part of a stream buffer the transcript does not hold yet. krilld keeps appending to one
/// buffer until the turn ends, so without this every reply already committed as an item shows a
/// second time in the live preview, and finished thoughts still read as "Thinking".
///
/// Lines are matched in order because engines join the parts of one item differently from how they
/// stream them.
// ponytail: a steer prompt splits one buffer over two turns, so replies above it show again until
// the next one commits. Telling them apart needs krilld to send a turn id with each item.
pub(super) fn uncommitted_stream<'a>(
    stream: &'a str,
    items: &[Arc<ChatItem>],
    kind: ChatItemKind,
) -> &'a str {
    let mut rest = stream.trim();
    let turn = items
        .rsplit(|item| item.kind == ChatItemKind::User && !is_task_row(item))
        .next()
        .unwrap_or_default();
    'items: for item in turn {
        if item.kind != kind || is_divider_item(item) || is_task_row(item) {
            continue;
        }
        let mut after = rest;
        for line in item.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some((_, tail)) = after.split_once(line) {
                after = tail.trim_start();
            } else if line.starts_with(after) {
                // The log is ahead of this snapshot, which still holds only part of the item.
                return "";
            } else {
                continue 'items;
            }
        }
        rest = after;
    }
    rest
}

/// Whether the live thoughts row under the turn already holds this committed thought, which would
/// otherwise sit right above it as a second "Thinking" row with the same words.
pub(super) fn is_live_thought(item: &ChatItem, live_thoughts: &str) -> bool {
    item.kind == ChatItemKind::Reasoning
        && item
            .text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .is_some_and(|line| live_thoughts.contains(line))
}

#[derive(Clone, Debug)]
pub(super) enum ToolPair {
    CallOnly {
        call_abs_idx: usize,
        call: Arc<ChatItem>,
    },
    CallAndResult {
        call_abs_idx: usize,
        call: Arc<ChatItem>,
        result_abs_idx: usize,
        result: Arc<ChatItem>,
    },
    OrphanResult {
        result_abs_idx: usize,
        result: Arc<ChatItem>,
    },
}

#[derive(Clone, Debug)]
pub(super) enum WorkStep {
    Tool(ToolPair),
    Reasoning { abs_idx: usize, item: Arc<ChatItem> },
    Note { abs_idx: usize, item: Arc<ChatItem> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StepBodySection<'a> {
    pub abs_idx: usize,
    pub label: Option<&'static str>,
    pub text: &'a str,
}

impl WorkStep {
    pub(super) fn primary_abs_idx(&self) -> usize {
        match self {
            Self::Tool(
                ToolPair::CallOnly { call_abs_idx, .. }
                | ToolPair::CallAndResult { call_abs_idx, .. },
            ) => *call_abs_idx,
            Self::Tool(ToolPair::OrphanResult { result_abs_idx, .. }) => *result_abs_idx,
            Self::Reasoning { abs_idx, .. } | Self::Note { abs_idx, .. } => *abs_idx,
        }
    }

    pub(super) fn is_error(&self) -> bool {
        match self {
            Self::Tool(ToolPair::CallOnly { call, .. }) => call.is_error,
            Self::Tool(ToolPair::CallAndResult { call, result, .. }) => {
                call.is_error || result.is_error
            }
            Self::Tool(ToolPair::OrphanResult { result, .. }) => result.is_error,
            Self::Reasoning { .. } | Self::Note { .. } => false,
        }
    }

    pub(super) fn is_pending_call(&self) -> bool {
        matches!(self, Self::Tool(ToolPair::CallOnly { .. }))
    }

    pub(super) fn icon(&self) -> IconName {
        match self {
            Self::Tool(ToolPair::CallOnly { call, .. } | ToolPair::CallAndResult { call, .. }) => {
                ToolCategory::from_name_and_title(&call.tool_name, &call.title).icon()
            }
            Self::Tool(ToolPair::OrphanResult { result, .. }) => {
                ToolCategory::from_name_and_title(&result.tool_name, &result.title).icon()
            }
            Self::Reasoning { .. } => IconName::Brain,
            Self::Note { .. } => IconName::MessageSquareMore,
        }
    }

    pub(super) fn verb(&self, run_is_live: bool) -> &'static str {
        let failed = self.is_error();
        let active = run_is_live && self.is_pending_call();
        match self {
            Self::Tool(ToolPair::CallOnly { call, .. } | ToolPair::CallAndResult { call, .. }) => {
                ToolCategory::from_name_and_title(&call.tool_name, &call.title).verb(active, failed)
            }
            Self::Tool(ToolPair::OrphanResult { result, .. }) => {
                ToolCategory::from_name_and_title(&result.tool_name, &result.title)
                    .verb(active, failed)
            }
            Self::Reasoning { .. } => ctext::REASONING.get(),
            Self::Note { .. } => ctext::STEP_NOTE.get(),
        }
    }

    #[cfg(test)]
    pub(super) fn badge(&self) -> (ui::BadgeTone, &'static str) {
        if self.is_error() {
            return (ui::BadgeTone::Destructive, ctext::TOOL_ERROR.get());
        }
        match self {
            Self::Tool(ToolPair::CallOnly { call, .. } | ToolPair::CallAndResult { call, .. }) => {
                let kind = ToolStepKind::from_name_and_title(&call.tool_name, &call.title);
                (kind.tone(), kind.label())
            }
            Self::Tool(ToolPair::OrphanResult { result, .. }) => {
                let kind = ToolStepKind::from_name_and_title(&result.tool_name, &result.title);
                (kind.tone(), kind.label())
            }
            Self::Reasoning { .. } | Self::Note { .. } => {
                (ui::BadgeTone::Muted, ctext::REASONING.get())
            }
        }
    }

    pub(super) fn has_reasoning_translation(&self) -> bool {
        matches!(
            self,
            Self::Reasoning { item, .. } if has_reasoning_translation(item.translated_text.as_deref())
        )
    }

    pub(super) fn headline(&self) -> String {
        self.headline_for(false)
    }

    pub(super) fn headline_for(&self, show_original: bool) -> String {
        match self {
            Self::Tool(ToolPair::CallOnly { call, .. }) => {
                let detail = call_detail(call);
                if detail.is_empty() {
                    ctext::TOOL_CALL.get().to_owned()
                } else {
                    detail.to_owned()
                }
            }
            Self::Tool(ToolPair::CallAndResult { call, result, .. }) => {
                let detail = call_detail(call);
                if detail.is_empty() {
                    let fallback = orphan_result_detail(result);
                    if fallback.is_empty() {
                        ctext::TOOL_CALL.get().to_owned()
                    } else {
                        fallback.to_owned()
                    }
                } else {
                    detail.to_owned()
                }
            }
            Self::Tool(ToolPair::OrphanResult { result, .. }) => {
                let title = first_non_empty_line(&result.title);
                if title.is_empty() {
                    let detail = orphan_result_detail(result);
                    if detail.is_empty() {
                        ctext::TOOL_RESULT.get().to_owned()
                    } else {
                        detail.to_owned()
                    }
                } else {
                    title.to_owned()
                }
            }
            Self::Reasoning { item, .. } => {
                let (display_text, _) = display_reasoning_text(
                    &item.text,
                    item.translated_text.as_deref(),
                    show_original,
                );
                let line = first_non_empty_line(display_text);
                if line.is_empty() {
                    let title = first_non_empty_line(&item.title);
                    if title.is_empty() {
                        ctext::REASONING.get().to_owned()
                    } else {
                        title.to_owned()
                    }
                } else {
                    line.to_owned()
                }
            }
            Self::Note { item, .. } => item.text.trim().to_owned(),
        }
    }

    pub(super) fn file_path(&self) -> &str {
        match self {
            Self::Tool(ToolPair::CallOnly { call, .. }) => call.file_path.trim(),
            Self::Tool(ToolPair::CallAndResult { call, result, .. }) => {
                let call_path = call.file_path.trim();
                if call_path.is_empty() {
                    result.file_path.trim()
                } else {
                    call_path
                }
            }
            Self::Tool(ToolPair::OrphanResult { result, .. }) => result.file_path.trim(),
            Self::Reasoning { .. } | Self::Note { .. } => "",
        }
    }

    pub(super) fn body_sections(&self) -> Vec<StepBodySection<'_>> {
        self.body_sections_for(false)
    }

    pub(super) fn body_sections_for(&self, show_original: bool) -> Vec<StepBodySection<'_>> {
        match self {
            Self::Tool(ToolPair::CallOnly { call_abs_idx, call }) => {
                if call.text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![StepBodySection {
                        abs_idx: *call_abs_idx,
                        label: Some(ctext::STEP_INPUT.get()),
                        text: &call.text,
                    }]
                }
            }
            Self::Tool(ToolPair::CallAndResult {
                call_abs_idx,
                call,
                result_abs_idx,
                result,
            }) => {
                let mut sections = Vec::with_capacity(2);
                let call_trimmed = call.text.trim();
                let result_trimmed = result.text.trim();
                let headline = self.headline();
                let suppress_input = !result_trimmed.is_empty()
                    && (call_trimmed.is_empty()
                        || call_trimmed == call.file_path.trim()
                        || call_trimmed == headline);
                if !call_trimmed.is_empty() && !suppress_input {
                    sections.push(StepBodySection {
                        abs_idx: *call_abs_idx,
                        label: Some(ctext::STEP_INPUT.get()),
                        text: &call.text,
                    });
                }
                if !result_trimmed.is_empty() {
                    sections.push(StepBodySection {
                        abs_idx: *result_abs_idx,
                        label: Some(if result.is_error {
                            ctext::TOOL_ERROR.get()
                        } else {
                            ctext::STEP_OUTPUT.get()
                        }),
                        text: &result.text,
                    });
                }
                sections
            }
            Self::Tool(ToolPair::OrphanResult {
                result_abs_idx,
                result,
            }) => {
                if result.text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![StepBodySection {
                        abs_idx: *result_abs_idx,
                        label: None,
                        text: &result.text,
                    }]
                }
            }
            Self::Reasoning { abs_idx, item } => {
                let (display_text, _) = display_reasoning_text(
                    &item.text,
                    item.translated_text.as_deref(),
                    show_original,
                );
                if display_text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![StepBodySection {
                        abs_idx: *abs_idx,
                        label: None,
                        text: display_text,
                    }]
                }
            }
            Self::Note { .. } => Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn copy_text(&self) -> String {
        self.copy_text_for(false)
    }

    pub(super) fn copy_text_for(&self, show_original: bool) -> String {
        let mut parts = Vec::new();
        for section in self.body_sections_for(show_original) {
            let cleaned = krill_term::select::clean_text(section.text);
            if !cleaned.is_empty() {
                parts.push(cleaned);
            }
        }
        parts.join("\n\n")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum ToolCategory {
    Read,
    Edit,
    ListFiles,
    Search,
    Command,
    WebFetch,
    WebSearch,
    Agent,
    Todo,
    Mcp,
    Other,
}

impl ToolCategory {
    pub(super) fn from_name_and_title(name: &str, title: &str) -> Self {
        let n = name.trim().to_ascii_lowercase();
        let t = title.trim().to_ascii_lowercase();
        if n.starts_with("mcp__") || n.starts_with("mcp:") {
            Self::Mcp
        } else if n.contains("websearch")
            || n.contains("web_search")
            || n == "google_search"
            || (n.contains("search") && t.contains("web"))
        {
            Self::WebSearch
        } else if n.contains("webfetch") || n.contains("web_fetch") || n == "fetch" {
            Self::WebFetch
        } else if n == "agent"
            || n == "task"
            || n.contains("subagent")
            || n.contains("dispatch_agent")
        {
            Self::Agent
        } else if n.contains("todo")
            || n == "update_plan"
            || n == "task_write"
            || t.contains("todo")
        {
            Self::Todo
        } else if n == "ls" || n.contains("list_dir") || n.contains("list_files") {
            Self::ListFiles
        } else if n.contains("read")
            || n.contains("view")
            || n == "cat"
            || n == "open_file"
            || t.contains("read")
            || t.contains("view")
        {
            Self::Read
        } else if n.contains("edit")
            || n.contains("write")
            || n.contains("patch")
            || n.contains("replace")
            || t.contains("edit")
            || t.contains("write")
        {
            Self::Edit
        } else if n.contains("grep")
            || n.contains("glob")
            || n.contains("search")
            || n.contains("find")
            || n == "rg"
            || t.contains("search")
            || t.contains("grep")
        {
            Self::Search
        } else if n.contains("bash")
            || n.contains("shell")
            || n.contains("exec")
            || n.contains("command")
            || t.contains("run")
            || t.contains("command")
        {
            Self::Command
        } else {
            Self::Other
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::Read => IconName::Eye,
            Self::Edit => IconName::Pencil,
            Self::ListFiles => IconName::Folder,
            Self::Search => IconName::Search,
            Self::Command => IconName::SquareTerminal,
            Self::WebFetch | Self::WebSearch => IconName::Globe,
            Self::Agent => IconName::Bot,
            Self::Todo => IconName::ListChecks,
            Self::Mcp => IconName::Plug,
            Self::Other => IconName::Wrench,
        }
    }

    fn summary_clause(self, count: usize, is_live: bool) -> String {
        let count_str = count.to_string();
        match (self, is_live, count == 1) {
            (Self::Read, true, true) => ctext::RUN_READ_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Read, true, false) => ctext::RUN_READ_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Read, false, true) => ctext::RUN_READ_ONE.format(&[("n", &count_str)]),
            (Self::Read, false, false) => ctext::RUN_READ_MANY.format(&[("n", &count_str)]),
            (Self::Edit, true, true) => ctext::RUN_EDIT_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Edit, true, false) => ctext::RUN_EDIT_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Edit, false, true) => ctext::RUN_EDIT_ONE.format(&[("n", &count_str)]),
            (Self::Edit, false, false) => ctext::RUN_EDIT_MANY.format(&[("n", &count_str)]),
            (Self::ListFiles, true, true) => ctext::RUN_LIST_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::ListFiles, true, false) => {
                ctext::RUN_LIST_LIVE_MANY.format(&[("n", &count_str)])
            }
            (Self::ListFiles, false, true) => ctext::RUN_LIST_ONE.format(&[("n", &count_str)]),
            (Self::ListFiles, false, false) => ctext::RUN_LIST_MANY.format(&[("n", &count_str)]),
            (Self::Search, true, true) => ctext::RUN_SEARCH_LIVE.get().to_owned(),
            (Self::Search, true, false) => ctext::RUN_SEARCH_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Search, false, true) => ctext::RUN_SEARCH_ONE.format(&[("n", &count_str)]),
            (Self::Search, false, false) => ctext::RUN_SEARCH_MANY.format(&[("n", &count_str)]),
            (Self::Command, true, true) => ctext::RUN_COMMAND_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Command, true, false) => {
                ctext::RUN_COMMAND_LIVE_MANY.format(&[("n", &count_str)])
            }
            (Self::Command, false, true) => ctext::RUN_COMMAND_ONE.format(&[("n", &count_str)]),
            (Self::Command, false, false) => ctext::RUN_COMMAND_MANY.format(&[("n", &count_str)]),
            (Self::WebFetch, true, true) => ctext::RUN_FETCH_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::WebFetch, true, false) => {
                ctext::RUN_FETCH_LIVE_MANY.format(&[("n", &count_str)])
            }
            (Self::WebFetch, false, true) => ctext::RUN_FETCH_ONE.format(&[("n", &count_str)]),
            (Self::WebFetch, false, false) => ctext::RUN_FETCH_MANY.format(&[("n", &count_str)]),
            (Self::WebSearch, true, _) => ctext::RUN_WEB_LIVE.get().to_owned(),
            (Self::WebSearch, false, true) => ctext::RUN_WEB_ONE.format(&[("n", &count_str)]),
            (Self::WebSearch, false, false) => ctext::RUN_WEB_MANY.format(&[("n", &count_str)]),
            (Self::Agent, true, true) => ctext::RUN_AGENT_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Agent, true, false) => ctext::RUN_AGENT_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Agent, false, true) => ctext::RUN_AGENT_ONE.format(&[("n", &count_str)]),
            (Self::Agent, false, false) => ctext::RUN_AGENT_MANY.format(&[("n", &count_str)]),
            (Self::Todo, true, true) => ctext::RUN_TODO_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Todo, true, false) => ctext::RUN_TODO_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Todo, false, true) => ctext::RUN_TODO_ONE.format(&[("n", &count_str)]),
            (Self::Todo, false, false) => ctext::RUN_TODO_MANY.format(&[("n", &count_str)]),
            (Self::Mcp, true, true) => ctext::RUN_MCP_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Mcp, true, false) => ctext::RUN_MCP_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Mcp, false, true) => ctext::RUN_MCP_ONE.format(&[("n", &count_str)]),
            (Self::Mcp, false, false) => ctext::RUN_MCP_MANY.format(&[("n", &count_str)]),
            (Self::Other, true, true) => ctext::RUN_TOOL_LIVE_ONE.format(&[("n", &count_str)]),
            (Self::Other, true, false) => ctext::RUN_TOOL_LIVE_MANY.format(&[("n", &count_str)]),
            (Self::Other, false, true) => ctext::RUN_TOOL_ONE.format(&[("n", &count_str)]),
            (Self::Other, false, false) => ctext::RUN_TOOL_MANY.format(&[("n", &count_str)]),
        }
    }

    fn verb(self, is_live: bool, is_error: bool) -> &'static str {
        match (self, is_error, is_live) {
            (Self::Read, true, _) => ctext::VERB_READ_FAIL.get(),
            (Self::Read, false, true) => ctext::VERB_READ_LIVE.get(),
            (Self::Read, false, false) => ctext::VERB_READ_DONE.get(),
            (Self::Edit, true, _) => ctext::VERB_EDIT_FAIL.get(),
            (Self::Edit, false, true) => ctext::VERB_EDIT_LIVE.get(),
            (Self::Edit, false, false) => ctext::VERB_EDIT_DONE.get(),
            (Self::ListFiles, true, _) => ctext::VERB_LIST_FAIL.get(),
            (Self::ListFiles, false, true) => ctext::VERB_LIST_LIVE.get(),
            (Self::ListFiles, false, false) => ctext::VERB_LIST_DONE.get(),
            (Self::Search, true, _) => ctext::VERB_SEARCH_FAIL.get(),
            (Self::Search, false, true) => ctext::VERB_SEARCH_LIVE.get(),
            (Self::Search, false, false) => ctext::VERB_SEARCH_DONE.get(),
            (Self::Command, true, _) => ctext::VERB_RUN_FAIL.get(),
            (Self::Command, false, true) => ctext::VERB_RUN_LIVE.get(),
            (Self::Command, false, false) => ctext::VERB_RUN_DONE.get(),
            (Self::WebFetch, true, _) => ctext::VERB_FETCH_FAIL.get(),
            (Self::WebFetch, false, true) => ctext::VERB_FETCH_LIVE.get(),
            (Self::WebFetch, false, false) => ctext::VERB_FETCH_DONE.get(),
            (Self::WebSearch, true, _) => ctext::VERB_WEB_FAIL.get(),
            (Self::WebSearch, false, true) => ctext::VERB_WEB_LIVE.get(),
            (Self::WebSearch, false, false) => ctext::VERB_WEB_DONE.get(),
            (Self::Agent, true, _) => ctext::VERB_AGENT_FAIL.get(),
            (Self::Agent, false, true) => ctext::VERB_AGENT_LIVE.get(),
            (Self::Agent, false, false) => ctext::VERB_AGENT_DONE.get(),
            (Self::Todo, true, _) => ctext::VERB_TODO_FAIL.get(),
            (Self::Todo, false, true) => ctext::VERB_TODO_LIVE.get(),
            (Self::Todo, false, false) => ctext::VERB_TODO_DONE.get(),
            (Self::Mcp, true, _) => ctext::VERB_MCP_FAIL.get(),
            (Self::Mcp, false, true) => ctext::VERB_MCP_LIVE.get(),
            (Self::Mcp, false, false) => ctext::VERB_MCP_DONE.get(),
            (Self::Other, true, _) => ctext::VERB_OTHER_FAIL.get(),
            (Self::Other, false, true) => ctext::VERB_OTHER_LIVE.get(),
            (Self::Other, false, false) => ctext::VERB_OTHER_DONE.get(),
        }
    }
}

fn lowercase_ascii_initial(text: String) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return text;
    };
    if first.is_ascii_uppercase() {
        let mut out = String::with_capacity(text.len());
        out.push(first.to_ascii_lowercase());
        out.push_str(chars.as_str());
        out
    } else {
        text
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum ToolStepKind {
    Read,
    Edit,
    Search,
    Command,
    Other,
}

#[cfg(test)]
impl ToolStepKind {
    fn from_name_and_title(name: &str, title: &str) -> Self {
        match ToolCategory::from_name_and_title(name, title) {
            ToolCategory::Read => Self::Read,
            ToolCategory::Edit => Self::Edit,
            ToolCategory::Search | ToolCategory::ListFiles => Self::Search,
            ToolCategory::Command => Self::Command,
            ToolCategory::WebFetch
            | ToolCategory::WebSearch
            | ToolCategory::Agent
            | ToolCategory::Todo
            | ToolCategory::Mcp
            | ToolCategory::Other => Self::Other,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Read => ctext::STEP_READ.get(),
            Self::Edit => ctext::STEP_EDIT.get(),
            Self::Search => ctext::STEP_SEARCH.get(),
            Self::Command => ctext::STEP_COMMAND.get(),
            Self::Other => ctext::STEP_OTHER.get(),
        }
    }

    fn tone(self) -> ui::BadgeTone {
        match self {
            Self::Edit => ui::BadgeTone::Warning,
            Self::Read | Self::Search | Self::Command | Self::Other => ui::BadgeTone::Neutral,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct WorkRunTiming {
    started_at: Instant,
    completed_at: Option<Instant>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct WorkRunTimingState {
    runs: HashMap<usize, WorkRunTiming>,
    turn_started_at: Option<Instant>,
}

impl WorkRunTimingState {
    pub(super) fn clear(&mut self) {
        self.runs.clear();
        self.turn_started_at = None;
    }

    pub(super) fn is_active(&self) -> bool {
        self.turn_started_at.is_some() || self.runs.values().any(|r| r.completed_at.is_none())
    }

    pub(super) fn sync(&mut self, feed: &DisplayFeed, agent_state: AgentState, now: Instant) {
        if agent_state == AgentState::Working {
            self.turn_started_at.get_or_insert(now);
        } else {
            self.turn_started_at = None;
        }
        let rows = feed.rows();
        let last_ix = feed.own_len().saturating_sub(1);
        let mut live_keys = Vec::new();
        for (ix, row) in rows.iter().enumerate() {
            let DisplayRow::WorkRun(run) = row else {
                continue;
            };
            let key = run.span.start();
            live_keys.push(key);
            let is_live = ix == last_ix && agent_state == AgentState::Working;
            if let Some(entry) = self.runs.get_mut(&key) {
                if !is_live && entry.completed_at.is_none() {
                    entry.completed_at = Some(now);
                }
            } else if is_live {
                self.runs.insert(
                    key,
                    WorkRunTiming {
                        started_at: now,
                        completed_at: None,
                    },
                );
            }
        }
        self.runs.retain(|key, _| live_keys.contains(key));
    }

    pub(super) fn turn_elapsed_secs(&self, now: Instant) -> Option<u64> {
        self.turn_started_at
            .map(|started| now.saturating_duration_since(started).as_secs())
    }

    pub(super) fn migrate_head_drain(&mut self, old_run_abs_start: Option<usize>, new_base: usize) {
        if let Some(old) = old_run_abs_start
            && old < new_base
            && let Some(timing) = self.runs.remove(&old)
        {
            self.runs.entry(new_base).or_insert(timing);
        }
        self.runs.retain(|&key, _| key >= new_base);
    }

    pub(super) fn rebase(&mut self, delta: usize) {
        if delta == 0 || self.runs.is_empty() {
            return;
        }
        self.runs = std::mem::take(&mut self.runs)
            .into_iter()
            .map(|(k, v)| (k.saturating_add(delta), v))
            .collect();
    }

    pub(super) fn elapsed_secs(&self, run_start: usize, now: Instant) -> Option<u64> {
        let timing = self.runs.get(&run_start)?;
        let end = timing.completed_at.unwrap_or(now);
        Some(end.saturating_duration_since(timing.started_at).as_secs())
    }
}

pub(in crate::shell) fn format_elapsed_secs(secs: u64) -> String {
    format_elapsed_secs_in(secs, krill_app_core::i18n::language())
}

pub(super) fn format_elapsed_secs_in(secs: u64, lang: krill_app_core::i18n::Language) -> String {
    use krill_app_core::i18n::catalog::chat as text;
    if secs < 60 {
        text::ELAPSED_SEC.format_in(lang, &[("s", &secs.to_string())])
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        if rem == 0 {
            text::ELAPSED_MIN.format_in(lang, &[("m", &mins.to_string())])
        } else {
            text::ELAPSED_MIN_SEC
                .format_in(lang, &[("m", &mins.to_string()), ("s", &rem.to_string())])
        }
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 {
            text::ELAPSED_HOUR.format_in(lang, &[("h", &hours.to_string())])
        } else {
            text::ELAPSED_HOUR_MIN
                .format_in(lang, &[("h", &hours.to_string()), ("m", &mins.to_string())])
        }
    }
}

fn is_turn_boundary(kind: ChatItemKind) -> bool {
    matches!(
        kind,
        ChatItemKind::User | ChatItemKind::Question | ChatItemKind::Permission
    )
}

fn is_pure_quiet_assistant(item: &ChatItem) -> bool {
    !is_divider_item(item)
        && !super::bot_rows::is_delegation_row(item)
        && item.kind == ChatItemKind::Assistant
        && krill_proto::bots::strip_quiet_marker(&item.text) == Some("")
}

pub(super) fn is_foldable_preamble(item: &ChatItem) -> bool {
    if item.kind != ChatItemKind::Assistant
        || item.is_error
        || is_divider_item(item)
        || super::bot_rows::is_delegation_row(item)
    {
        return false;
    }
    let text = krill_proto::bots::strip_quiet_marker(&item.text).unwrap_or(&item.text);
    let trimmed = text.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_PREAMBLE_CHARS
        && !trimmed.contains('\n')
        && !trimmed.contains("```")
        && item.file_path.trim().is_empty()
}

pub(super) fn compute_foldable_notes(items: &[Arc<ChatItem>]) -> Vec<bool> {
    let mut foldable = vec![false; items.len()];
    let mut seen_tool_ahead = false;
    for (idx, item) in items.iter().enumerate().rev() {
        if is_turn_boundary(item.kind)
            || is_divider_item(item)
            || is_task_row(item)
            || super::bot_rows::is_delegation_row(item)
        {
            seen_tool_ahead = false;
            continue;
        }
        if matches!(item.kind, ChatItemKind::ToolCall | ChatItemKind::ToolResult) {
            seen_tool_ahead = true;
            continue;
        }
        if item.kind == ChatItemKind::Assistant {
            if is_pure_quiet_assistant(item) {
                continue;
            }
            if seen_tool_ahead && is_foldable_preamble(item) {
                foldable[idx] = true;
            } else {
                seen_tool_ahead = false;
            }
        }
    }
    foldable
}

fn is_work_or_foldable(kind: ChatItemKind, folded: bool) -> bool {
    is_work_kind(kind) || folded
}

fn work_run_end(items: &[Arc<ChatItem>], foldable: &[bool], start: usize) -> usize {
    let mut rel_end = start + 1;
    loop {
        while rel_end < items.len()
            && !is_divider_item(&items[rel_end])
            && is_work_or_foldable(items[rel_end].kind, foldable[rel_end])
        {
            rel_end += 1;
        }
        let mut probe = rel_end;
        while probe < items.len() && is_pure_quiet_assistant(&items[probe]) {
            probe += 1;
        }
        if probe > rel_end
            && probe < items.len()
            && is_work_or_foldable(items[probe].kind, foldable[probe])
        {
            rel_end = probe;
        } else {
            break;
        }
    }
    rel_end
}

pub(super) fn straddling_run_rel_start(items: &[Arc<ChatItem>], excess: usize) -> Option<usize> {
    if excess == 0 || excess >= items.len() {
        return None;
    }
    let foldable = compute_foldable_notes(items);
    let mut rel_idx = 0;
    while rel_idx < items.len() {
        if !is_work_or_foldable(items[rel_idx].kind, foldable[rel_idx]) {
            rel_idx += 1;
            continue;
        }
        let rel_end = work_run_end(items, &foldable, rel_idx);
        let has_tool = items[rel_idx..rel_end].iter().any(|entry| {
            matches!(
                entry.kind,
                ChatItemKind::ToolCall | ChatItemKind::ToolResult
            )
        });
        if (has_tool || rel_end - rel_idx > 1) && rel_idx < excess && excess < rel_end {
            return Some(rel_idx);
        }
        rel_idx = rel_end;
    }
    None
}

pub(super) fn is_work_kind(kind: ChatItemKind) -> bool {
    matches!(
        kind,
        ChatItemKind::ToolCall | ChatItemKind::ToolResult | ChatItemKind::Reasoning
    )
}

pub(super) fn first_non_empty_line(text: &str) -> &str {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .map_or("", str::trim)
}

fn call_detail(call: &ChatItem) -> &str {
    for candidate in [
        first_non_empty_line(&call.title),
        first_non_empty_line(&call.file_path),
        first_non_empty_line(&call.text),
        first_non_empty_line(&call.tool_name),
    ] {
        if !candidate.is_empty() {
            return candidate;
        }
    }
    ""
}

fn orphan_result_detail(result: &ChatItem) -> &str {
    let path = first_non_empty_line(&result.file_path);
    if path.is_empty() {
        first_non_empty_line(&result.text)
    } else {
        path
    }
}

#[cfg(test)]
mod preview_and_spacing_tests {
    use super::*;

    #[test]
    fn activity_edges_only_join_notices_and_one_line_item_notes() {
        let notice = DisplayRow::Notice {
            abs_idx: 0,
            notice: Arc::new(InboundNotice {
                kind: NoticeKind::Message,
                from: vec!["Scout".into()],
                detail: "hello".into(),
            }),
        };
        assert_eq!(notice.activity_edges(), (true, true));

        let started_note = DisplayRow::ItemNote {
            anchor_abs_idx: 0,
            note: Arc::new(ItemNote {
                at_ms: 1,
                actor: NoteActor::Bot,
                action: NoteAction::Status(krill_proto::bots::BotItemStatus::Working),
                item_uid: Some("item-audit".into()),
                number: None,
                card: false,
                status: krill_proto::bots::BotItemStatus::Working,
                title: "Audit".into(),
                detail: String::new(),
            }),
        };
        assert_eq!(started_note.activity_edges(), (true, true));

        let memory_note = DisplayRow::ItemNote {
            anchor_abs_idx: 0,
            note: Arc::new(ItemNote {
                at_ms: 1,
                actor: NoteActor::Bot,
                action: NoteAction::Memory(MemoryReceipt {
                    added: vec!["fact".into()],
                    removed: vec![],
                    other_changes: false,
                }),
                item_uid: None,
                number: None,
                card: false,
                status: krill_proto::bots::BotItemStatus::Done,
                title: String::new(),
                detail: String::new(),
            }),
        };
        assert_eq!(memory_note.activity_edges(), (false, false));

        let msg = DisplayRow::Item {
            abs_idx: 1,
            item: Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Done".into(),
                ..Default::default()
            }),
        };
        assert_eq!(msg.activity_edges(), (false, false));
    }

    #[test]
    fn agent_message_preview_line_matches_orca_spec() {
        // 1. Plain single line -> no `more`
        assert_eq!(
            agent_message_preview_line("All green on main."),
            AgentMessagePreviewLine {
                line: "All green on main.".into(),
                more: false,
            }
        );

        // 2. Multiple lines -> first line + `more: true`
        assert_eq!(
            agent_message_preview_line("First line\nSecond line"),
            AgentMessagePreviewLine {
                line: "First line".into(),
                more: true,
            }
        );

        // 3. Strips headings, quotes, bullets, numbered lists, checkboxes
        assert_eq!(
            agent_message_preview_line("> ## - [x] Ship release"),
            AgentMessagePreviewLine {
                line: "Ship release".into(),
                more: false,
            }
        );
        assert_eq!(
            agent_message_preview_line("1. First step"),
            AgentMessagePreviewLine {
                line: "First step".into(),
                more: false,
            }
        );

        // 4. Strips markdown links & images, including nested parens in URLs
        assert_eq!(
            agent_message_preview_line(
                "See [Rust (lang)](https://en.wikipedia.org/wiki/Rust_(programming_language)) and ![shot](https://example.com/a.png)"
            ),
            AgentMessagePreviewLine {
                line: "See Rust (lang) and shot".into(),
                more: false,
            }
        );

        // 5. Strips paired **, __, ~~, inline code while keeping glob stars `src/**/*.ts`
        assert_eq!(
            agent_message_preview_line(
                "Updated **auth** and __core__ with `src/**/*.ts` and ~~old~~"
            ),
            AgentMessagePreviewLine {
                line: "Updated auth and core with src/**/*.ts and old".into(),
                more: false,
            }
        );

        // 6. Keeps math `5 * 3` and snake_case `term_0`, `snake_case_name`
        assert_eq!(
            agent_message_preview_line(
                "Check *now* and 5 * 3 on term_0 and snake_case_name with _italics_"
            ),
            AgentMessagePreviewLine {
                line: "Check now and 5 * 3 on term_0 and snake_case_name with italics".into(),
                more: false,
            }
        );

        // 7. Bare URL forces `more: true`
        assert_eq!(
            agent_message_preview_line("Check https://example.com/logs"),
            AgentMessagePreviewLine {
                line: "Check https://example.com/logs".into(),
                more: true,
            }
        );
        assert_eq!(
            agent_message_preview_line("Visit www.example.com"),
            AgentMessagePreviewLine {
                line: "Visit www.example.com".into(),
                more: true,
            }
        );

        // 8. Skips leading fenced code block and marks `more: true`
        assert_eq!(
            agent_message_preview_line("```rust\nlet x = 1;\n```\nSummary here"),
            AgentMessagePreviewLine {
                line: "Summary here".into(),
                more: true,
            }
        );

        // 9. Only fenced code -> empty preview line + `more: true`
        assert_eq!(
            agent_message_preview_line("```\nonly code\n```"),
            AgentMessagePreviewLine {
                line: String::new(),
                more: true,
            }
        );

        // 10. Clips at 200 code points safely on multibyte chars
        let long_kr = "가".repeat(220);
        let clipped = agent_message_preview_line(&long_kr);
        assert_eq!(clipped.line.chars().count(), 200);
        assert!(clipped.more);

        // 11. Empty/whitespace body
        assert_eq!(
            agent_message_preview_line("   \n  "),
            AgentMessagePreviewLine {
                line: String::new(),
                more: false,
            }
        );
    }

    #[test]
    fn fold_turns_splits_on_notice_and_context_cleared_boundaries() {
        let items: Vec<Arc<ChatItem>> = vec![
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "turn 1 question".into(),
                at: "2026-12-03T10:00:00Z".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "turn 1 reply".into(),
                at: "2026-12-03T10:00:10Z".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "[Krill bot mail from peer-bot] Subject: ping\nhello 3 hours later".into(),
                at: "2026-12-03T13:05:00Z".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "reply to peer notice".into(),
                at: "2026-12-03T13:05:05Z".into(),
                ..Default::default()
            }),
        ];
        let expanded = BTreeSet::new();
        let fold = TurnFold {
            live: false,
            fold_settled: true,
            expanded,
        };
        let feed = DisplayFeed::project_with_notes(0, &items, None, &[], &[], Some(&fold));
        // Turn 1's TurnBar must report 10s (NOT 3h 5m), and both replies must stay visible
        // instead of turn 1's reply being folded into a mega-turn spanning the Notice.
        let turn_bars: Vec<Option<u64>> = feed
            .rows()
            .iter()
            .filter_map(|row| match row {
                DisplayRow::TurnBar { worked_secs, .. } => Some(*worked_secs),
                _ => None,
            })
            .collect();
        assert_eq!(turn_bars, vec![Some(10)]);
        let assistant_texts: Vec<&str> = feed
            .rows()
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Item { item, .. } if item.kind == ChatItemKind::Assistant => {
                    Some(item.text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            assistant_texts,
            vec!["turn 1 reply", "reply to peer notice"]
        );
    }

    /// What stands between two turns is no part of the work above it.
    #[test]
    fn a_turn_ends_with_its_own_last_message() {
        use krill_proto::bots::BotItemStatus;
        let said = |kind, at: &str| {
            Arc::new(ChatItem {
                kind,
                text: "words".into(),
                at: at.into(),
                ..Default::default()
            })
        };
        let items = [
            said(ChatItemKind::User, "2026-12-03T10:00:00Z"),
            said(ChatItemKind::Assistant, "2026-12-03T10:00:10Z"),
            said(ChatItemKind::User, "2026-12-03T10:40:00Z"),
            said(ChatItemKind::Assistant, "2026-12-03T10:40:05Z"),
        ];
        let note = Arc::new(ItemNote {
            at_ms: item_epoch_ms(&items[2]).unwrap() - 60_000,
            actor: NoteActor::Bot,
            action: NoteAction::Status(BotItemStatus::Done),
            item_uid: Some("item-1".into()),
            number: Some(1),
            title: "Audit".into(),
            status: BotItemStatus::Done,
            detail: String::new(),
            card: false,
        });
        let fold = TurnFold {
            live: false,
            fold_settled: true,
            expanded: BTreeSet::new(),
        };
        let worked = |unread_from: Option<usize>, notes: &[Arc<ItemNote>]| -> Vec<Option<u64>> {
            DisplayFeed::project_with_notes(0, &items, unread_from, notes, &[], Some(&fold))
                .rows()
                .iter()
                .filter_map(|row| match row {
                    DisplayRow::TurnBar { worked_secs, .. } => Some(*worked_secs),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(worked(None, &[note]), [Some(10), Some(5)]);
        assert_eq!(worked(Some(2), &[]), [Some(10), Some(5)]);
    }

    /// A message krilld gives to a task and the answer it brings back land in the middle of the
    /// chat's own turn, which stays one turn around them.
    #[test]
    fn a_task_neither_starts_nor_ends_a_turn() {
        use ChatItemKind::{Assistant, ToolCall, User};
        let row = |kind, tool: &str, text: &str, at: u64| {
            Arc::new(ChatItem {
                kind,
                tool_name: tool.into(),
                tool_id: "item-1".into(),
                text: text.into(),
                at: (1_798_601_400 + at).to_string(),
                ..Default::default()
            })
        };
        let items = [
            row(User, "", "Build the guide", 0),
            row(ToolCall, "Read", "guide.md", 2),
            row(Assistant, "", "Halfway there.", 3),
            row(User, "krill:item:parallel", "What time is it?", 4),
            row(ToolCall, "Edit", "guide.md", 5),
            row(Assistant, "krill:item:result", "12:30", 6),
            row(Assistant, "", "Built.", 10),
            row(User, "krill:item:steer", "In Tokyo?", 60),
            row(Assistant, "krill:item:result", "21:30", 70),
        ];
        let shape = |items: &[Arc<ChatItem>], live: bool| -> Vec<String> {
            let fold = TurnFold {
                live,
                fold_settled: true,
                expanded: BTreeSet::new(),
            };
            DisplayFeed::project_with_notes(0, items, None, &[], &[], Some(&fold))
                .rows()
                .iter()
                .map(|row| match row {
                    DisplayRow::TurnBar { worked_secs, .. } => format!("worked {worked_secs:?}"),
                    DisplayRow::Item { item, .. } => item.text.clone(),
                    DisplayRow::WorkRun(_) => "work".into(),
                    _ => "?".into(),
                })
                .collect()
        };
        assert_eq!(
            shape(&items, false),
            [
                "Build the guide",
                "worked Some(10)",
                "What time is it?",
                "12:30",
                "Built.",
                "In Tokyo?",
                "21:30",
            ]
        );
        // A task's answer is not the turn's: with that alone, there is nothing to fold behind.
        assert_eq!(
            shape(&items[..6], false),
            [
                "Build the guide",
                "worked Some(5)",
                "Halfway there.",
                "What time is it?",
                "12:30",
            ]
        );
        assert_eq!(
            shape(&items[..2], true),
            ["Build the guide", "worked None", "work"]
        );

        // While the turn runs, its own last row is the live one.
        let feed = DisplayFeed::project(0, &items[..6]);
        assert_eq!((feed.rows().len(), feed.own_len()), (6, 5));
        assert_eq!(DisplayFeed::project(0, &items[7..]).own_len(), 0);
        // And its stream still holds what it said before the task came.
        let stream = "Halfway there.\n\nAlmost";
        let left = |kind| uncommitted_stream(stream, &items[..6], kind);
        assert_eq!(left(Assistant), "Almost");
    }

    /// The cards on a task's rows say how its item stands, so no note says it again. What came
    /// before the first of them, or from the owner, is still told.
    #[test]
    fn a_task_tells_its_item_once() {
        use krill_proto::bots::BotItemStatus;
        const NOW: u64 = 1_798_601_400;
        let items = [Arc::new(ChatItem {
            kind: ChatItemKind::User,
            tool_name: "krill:item:steer".into(),
            tool_id: "item-1".into(),
            text: "In blue".into(),
            at: NOW.to_string(),
            ..Default::default()
        })];
        let note = |at_secs: u64, actor, action, uid: &str| {
            Arc::new(ItemNote {
                at_ms: at_secs * 1_000,
                actor,
                action,
                item_uid: Some(uid.into()),
                number: Some(1),
                title: "Logo".into(),
                status: BotItemStatus::Working,
                detail: String::new(),
                card: false,
            })
        };
        let started = || NoteAction::Status(BotItemStatus::Working);
        let told = [
            note(NOW - 60, NoteActor::Bot, started(), "item-1"),
            note(NOW + 1, NoteActor::Owner, NoteAction::Commented, "item-1"),
            note(NOW + 2, NoteActor::Bot, started(), "item-2"),
        ];
        let hidden = [
            note(NOW - 1, NoteActor::Bot, NoteAction::Added, "item-1"),
            note(NOW + 3, NoteActor::Bot, NoteAction::Commented, "item-1"),
            note(NOW + 3, NoteActor::Bot, started(), "item-1"),
        ];
        let notes: Vec<_> = told.iter().chain(&hidden).cloned().collect();
        assert_eq!(*untold_notes(&items, &notes), told);
        assert_eq!(*untold_notes(&[], &notes), *notes);
    }

    #[test]
    fn work_run_timing_completed_entry_never_reopens() {
        use std::time::Duration;

        let items = vec![Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Read".into(),
            text: "README.md".into(),
            ..Default::default()
        })];
        let feed = DisplayFeed::project(0, &items);
        let mut timing = WorkRunTimingState::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(12);
        let t2 = t0 + Duration::from_mins(185);

        // Run starts live at t0 and settles at t1 (12s duration).
        timing.sync(&feed, AgentState::Working, t0);
        timing.sync(&feed, AgentState::Done, t1);
        assert_eq!(timing.elapsed_secs(0, t2), Some(12));

        // Even if a later sync runs while `AgentState::Working` (making the tail WorkRun live),
        // an already-completed WorkRun must NEVER reset `completed_at` to `None`.
        timing.sync(&feed, AgentState::Working, t2);
        assert_eq!(timing.elapsed_secs(0, t2), Some(12));
    }

    #[test]
    fn unwrap_claude_pasted_content_strips_tags_and_preserves_multiline_body() {
        let raw = "\n\n<pasted_content id=\"6900\">\nㅇㅇ.\n신규 거래처 세팅 메뉴 지워.\n\n수임 체크리스트를 첨부한 이미지 기반으로 변경하고.\n</pasted_content id=\"6900\">\n";
        assert_eq!(
            unwrap_claude_pasted_content(raw).as_ref(),
            "ㅇㅇ.\n신규 거래처 세팅 메뉴 지워.\n\n수임 체크리스트를 첨부한 이미지 기반으로 변경하고."
        );
        let short_close = "<pasted_content id=\"1\">\nline1\nline2\n</pasted_content>";
        assert_eq!(
            unwrap_claude_pasted_content(short_close).as_ref(),
            "line1\nline2"
        );
        assert_eq!(
            unwrap_claude_pasted_content("plain text").as_ref(),
            "plain text"
        );

        // DisplayFeed projection must strip `<pasted_content>` before rendering user messages.
        let items = vec![Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: raw.to_owned(),
            ..Default::default()
        })];
        let feed = DisplayFeed::project(0, &items);
        let Some(DisplayRow::Item { item, .. }) = feed.rows().first() else {
            panic!("expected user item row");
        };
        assert!(!item.text.contains("<pasted_content"));
        assert!(item.text.contains("신규 거래처 세팅 메뉴 지워."));
    }

    #[test]
    fn interleave_notes_places_in_turn_item_and_memory_notes_before_assistant_and_coalesces() {
        use krill_proto::bots::BotItemStatus;

        let base = 1_700_000_000_000_u64;
        let items = vec![
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "Run P0-2 test".into(),
                at: (base + 1000).to_string(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::ToolCall,
                tool_name: "Bash".into(),
                text: "krill bot items add".into(),
                at: (base + 1500).to_string(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::ToolResult,
                text: "ok".into(),
                at: (base + 4500).to_string(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Final answer".into(),
                at: (base + 5000).to_string(),
                ..Default::default()
            }),
        ];
        let item_note = |at_ms: u64, action: NoteAction, status: BotItemStatus| {
            Arc::new(ItemNote {
                at_ms,
                actor: NoteActor::Bot,
                action,
                item_uid: Some("uid-p02".into()),
                number: None,
                card: false,
                title: "P0-2 테스트 항목".into(),
                status,
                detail: String::new(),
            })
        };
        let notes = vec![
            item_note(base + 2000, NoteAction::Added, BotItemStatus::Planned),
            Arc::new(ItemNote {
                at_ms: base + 2500,
                actor: NoteActor::Bot,
                action: NoteAction::Memory(MemoryReceipt {
                    added: vec!["fact 1".into()],
                    removed: vec![],
                    other_changes: false,
                }),
                item_uid: None,
                number: None,
                card: false,
                title: String::new(),
                status: BotItemStatus::Done,
                detail: String::new(),
            }),
            item_note(
                base + 3000,
                NoteAction::Status(BotItemStatus::Working),
                BotItemStatus::Working,
            ),
            item_note(base + 3500, NoteAction::Updated, BotItemStatus::Working),
            item_note(
                base + 4000,
                NoteAction::Status(BotItemStatus::Done),
                BotItemStatus::Done,
            ),
            // Post-turn owner event after assistant reply stays after Assistant.
            Arc::new(ItemNote {
                at_ms: base + 9000,
                actor: NoteActor::Owner,
                action: NoteAction::Status(BotItemStatus::Done),
                item_uid: Some("uid-after".into()),
                number: None,
                card: false,
                title: "후속 항목".into(),
                status: BotItemStatus::Done,
                detail: String::new(),
            }),
        ];
        let feed = DisplayFeed::project_with_notes(0, &items, None, &notes, &[], None);
        let kinds: Vec<String> = feed
            .rows()
            .iter()
            .map(|r| match r {
                DisplayRow::Item { item, .. } if item.kind == ChatItemKind::User => "user".into(),
                DisplayRow::WorkRun(_) => "work_run".into(),
                DisplayRow::Item { item, .. } if item.kind == ChatItemKind::Assistant => {
                    "assistant".into()
                }
                DisplayRow::ItemNote { note, .. } => match &note.action {
                    NoteAction::Memory(_) => "memory".into(),
                    NoteAction::Status(st) => format!("item:{}:{st:?}", note.title),
                    other => format!("item:{}:{other:?}", note.title),
                },
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "work_run",
                "item:P0-2 테스트 항목:Done",
                "memory",
                "assistant",
                "item:후속 항목:Done",
            ],
            "P0-2: in-turn item & memory notes must appear before final Assistant and coalesce same-item events"
        );
    }

    #[test]
    fn spoken_item_unwraps_soul_onboarding_kickoff() {
        let purpose = "매일 아침 홈택스 매입/매출 점검";
        let kickoff = krill_proto::bots::soul_onboarding_kickoff("세무비서", purpose);
        let preamble_and_kickoff = format!(
            "You are 세무비서, a bot that runs in Krill.\n\nExplain a feature when it comes up.\n\n---\n\n{kickoff}"
        );
        let pasted_kickoff =
            format!("<pasted_content id=\"1\">{kickoff}</pasted_content id=\"1\">");

        for text in [kickoff, preamble_and_kickoff, pasted_kickoff] {
            let item = Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text,
                ..Default::default()
            });
            let spoken = spoken_item(&item).expect("onboarding item must stay visible");
            assert_eq!(spoken.text, purpose);
        }
    }

    #[test]
    fn delegation_rows_collapse_to_latest_transition_and_do_not_advance_latest_assistant() {
        let mk = |tool_name: &str, tool_id: &str, text: &str, is_error: bool| {
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                tool_name: tool_name.to_owned(),
                tool_id: tool_id.to_owned(),
                title: "Audit repo".to_owned(),
                text: text.to_owned(),
                is_error,
                ..Default::default()
            })
        };
        let items = vec![
            Arc::new(ChatItem {
                kind: ChatItemKind::User,
                text: "Please delegate".to_owned(),
                ..Default::default()
            }),
            mk(
                "krill:delegation:created",
                "del-1",
                "Delegation created: QABot",
                false,
            ),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Real reply".to_owned(),
                ..Default::default()
            }),
            mk(
                "krill:delegation:completed",
                "del-1",
                "Delegation completed (QABot): passed",
                false,
            ),
            mk(
                "krill:delegation:created",
                "del-2",
                "Delegation created: DocsBot",
                false,
            ),
        ];

        let feed = DisplayFeed::project(0, &items);
        let del_rows: Vec<(usize, String, String)> = feed
            .rows()
            .iter()
            .filter_map(|row| match row {
                DisplayRow::Item { abs_idx, item }
                    if super::super::bot_rows::is_delegation_row(item) =>
                {
                    Some((*abs_idx, item.tool_id.clone(), item.tool_name.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            del_rows,
            vec![
                (
                    3,
                    "del-1".to_owned(),
                    "krill:delegation:completed".to_owned()
                ),
                (4, "del-2".to_owned(), "krill:delegation:created".to_owned()),
            ]
        );
        assert_eq!(
            feed.latest_assistant_abs_idx(),
            Some(2),
            "delegation cards must not overwrite latest assistant reply index"
        );
    }

    #[test]
    fn collapsed_delegation_row_does_not_leave_orphaned_time_divider() {
        let items = vec![
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                text: "Earlier reply".to_owned(),
                at: "2026-12-03T10:00:00Z".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                tool_name: "krill:delegation:created".to_owned(),
                tool_id: "del-gap".to_owned(),
                title: "Gap task".to_owned(),
                text: "Delegation created: QABot".to_owned(),
                at: "2026-12-03T12:00:00Z".into(),
                ..Default::default()
            }),
            Arc::new(ChatItem {
                kind: ChatItemKind::Assistant,
                tool_name: "krill:delegation:completed".to_owned(),
                tool_id: "del-gap".to_owned(),
                title: "Gap task".to_owned(),
                text: "Delegation completed (QABot): done".to_owned(),
                at: "2026-12-03T12:05:00Z".into(),
                ..Default::default()
            }),
        ];

        let feed = DisplayFeed::project(0, &items);
        let dividers: Vec<(usize, u64)> = feed
            .rows()
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| match row {
                DisplayRow::TimeDivider { at_ms, .. } => Some((idx, *at_ms)),
                _ => None,
            })
            .collect();
        assert_eq!(
            dividers.len(),
            1,
            "expected a single divider right before the kept completed delegation row"
        );
        let (div_idx, div_at_ms) = dividers[0];
        let kept_idx = div_idx + 1;
        assert!(matches!(
            feed.rows().get(kept_idx),
            Some(DisplayRow::Item { abs_idx: 2, item })
                if item.tool_name == "krill:delegation:completed"
        ));
        assert_eq!(
            div_at_ms,
            item_epoch_ms(&items[2]).unwrap(),
            "time divider must align with the kept row, not the dropped transition"
        );
    }
}
