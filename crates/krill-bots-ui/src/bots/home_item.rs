// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Orca's open item in Home's place (`BotItemPane` + `BotItemView`): the back row, a header
//! (number and title, status menu, when it was made, snooze, links), then the description, close
//! note, Done means and the Activity (events and comment cards, the waiting question with its
//! quick replies), and the comment box at the bottom. A reply to the question is a comment.

use gpui::{
    AnyElement, Context, Focusable as _, FontWeight, HighlightStyle, SharedString, StyledText,
    Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_proto::bots::{
    BotConfig, BotItem, BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind,
    BotItemRerouteMode, BotItemStatus,
};

use super::home::{
    is_snoozed, item_status_icon, status_icon, status_name, waiting_icon, waiting_note,
};
use super::home_time::activity_timestamp;
use super::{OpenSession, View, avatar, now_unix_ms};
use crate::i18n::catalog::{bot_home as hm, bot_item_ux as bi, bots as text, chat_work as work};
use crate::ui;

const STATUSES: [BotItemStatus; 6] = BotItemStatus::ALL;

/// Latest ask event carrying decisions on `item` (Bot or Owner actor), used to mark older
/// unanswered asks as superseded (Orca `#47869`, C-03).
fn latest_ask_id(item: &BotItem) -> Option<u64> {
    item.events
        .iter()
        .rev()
        .find(|e| !e.decisions.is_empty())
        .map(|e| e.id)
}

/// The waiting question excluding asks explicitly skipped via "send anyway" (Orca `#47904`).
pub(super) fn waiting_question_with_skipped<'a>(
    item: &'a BotItem,
    skipped: &std::collections::BTreeSet<(String, u64)>,
) -> Option<&'a BotItemEvent> {
    let ask = waiting_question(item)?;
    (!skipped.contains(&(item.uid.clone(), ask.id))).then_some(ask)
}

/// The event whose decisions the item waits on (Orca `botItemWaitingAsk`): the latest ask that
/// still has an open line while the item is open and either `NeedsYou` or already partially
/// answered (krilld moves the item to `Working` on the first reply, while later lines stay open).
pub(super) fn waiting_question(item: &BotItem) -> Option<&BotItemEvent> {
    if !item.status.is_open() {
        return None;
    }
    // Mirrors krilld's `active_decision_event` (ITEM-4): a decision-less `-> needs_you` keeps
    // the ask written just before it, even when the bot wrote them in separate calls
    // (different timestamps), and clears it otherwise.
    let mut current: Option<&BotItemEvent> = None;
    let mut prev_had_decisions = false;
    for event in &item.events {
        if event.kind == BotItemEventKind::Status {
            let to = event_status(event);
            if matches!(to, Some(BotItemStatus::Done | BotItemStatus::Canceled))
                || is_skip_remaining_event(event)
            {
                current = None;
                prev_had_decisions = false;
                continue;
            }
            if to == Some(BotItemStatus::NeedsYou) {
                if !event.decisions.is_empty() {
                    current = Some(event);
                    prev_had_decisions = true;
                } else if !prev_had_decisions {
                    current = None;
                }
                continue;
            }
        }
        if event.decisions.is_empty() {
            prev_had_decisions = false;
        } else {
            current = Some(event);
            prev_had_decisions = true;
        }
    }
    let ask = current?;
    let answered = super::home_item_parts::answered_lines(item, ask);
    let has_open = answered.iter().any(Option::is_none);
    let has_answered = answered.iter().any(Option::is_some);
    (has_open && (item.status == BotItemStatus::NeedsYou || has_answered)).then_some(ask)
}

/// krilld's `status -> working: skipped remaining`, written when "send anyway" resolved an ask
/// with lines left unanswered: it closes that ask for good, across restarts.
fn is_skip_remaining_event(event: &BotItemEvent) -> bool {
    event.kind == BotItemEventKind::Status
        && event_status(event) == Some(BotItemStatus::Working)
        && event_waiting_reason(event).is_some_and(|r| r.contains("skipped"))
}

/// Whether a later `skipped remaining` status closed the ask `ask_id` (ITEM-9).
pub(super) fn ask_skipped_in_events(item: &BotItem, ask_id: u64) -> bool {
    item.events
        .iter()
        .skip_while(|e| e.id != ask_id)
        .skip(1)
        .take_while(|e| e.decisions.is_empty())
        .any(is_skip_remaining_event)
}

/// The status a `status -> x` (or `status -> waiting: <reason>`) event moved to.
fn event_status(event: &BotItemEvent) -> Option<BotItemStatus> {
    let after = event.text.rsplit("-> ").next()?.trim();
    let token = after.split(':').next()?.trim();
    STATUSES.into_iter().find(|s| s.as_str() == token)
}

/// Optional waiting reason recorded inside a `status -> waiting: <reason>` event.
fn event_waiting_reason(event: &BotItemEvent) -> Option<&str> {
    let after = event.text.rsplit("-> ").next()?.trim();
    after
        .split_once(':')
        .map(|(_, reason)| reason.trim())
        .filter(|reason| !reason.is_empty())
}

/// The latest `status -> waiting` event while the item is still `Waiting` with a reason;
/// suppressed from the plain event rail because it renders as the "Waiting on" card instead.
pub(super) fn active_wait_event_id(item: &BotItem) -> Option<u64> {
    if item.status != BotItemStatus::Waiting || item.waiting_reason.is_none() {
        return None;
    }
    item.events
        .iter()
        .rev()
        .find(|e| {
            e.kind == BotItemEventKind::Status && event_status(e) == Some(BotItemStatus::Waiting)
        })
        .map(|e| e.id)
}

/// Orca's `BotItemClampedText` clamps by measuring; Krill guesses from the text instead.
/// ponytail: length heuristic, measure the laid-out height if long one-line text clamps wrong.
fn clamps(text: &str) -> bool {
    display_units(text) > 180 || text.lines().count() > 3
}

/// Orca `BotItemCommentCard` clamps settled comments at 8 lines (`152px`), while showing the
/// agent's asking comment whole while it waits on an open question (`d6cc2684` / `#47076`).
fn clamps_comment(text: &str) -> bool {
    display_units(text) > 480 || text.lines().count() > 8
}

/// Rough laid-out width in Latin-character units: Hangul, CJK and full-width forms take about
/// two (ITEM-14), so a Korean paragraph clamps near where an English one of the same height does.
fn display_units(text: &str) -> usize {
    text.chars()
        .map(|c| {
            let wide = matches!(u32::from(c),
                0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
                | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6);
            if wide { 2 } else { 1 }
        })
        .sum()
}

/// A numbered choice a bot wrote as plain text on a `NeedsYou` item without structured decisions
/// (`(1, recommended) A vs (2) B`, `1. A\n2. B`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FallbackChoice {
    pub number: usize,
    pub label: String,
    pub recommended: bool,
}

/// Longest label a parsed choice may have; longer means it is prose, not a choice.
const FALLBACK_CHOICE_MAX_CHARS: usize = 160;

/// Conservatively reads 2 to 5 explicitly numbered choices out of a bot's comment (ITEM-2):
/// numbered lines (`1. A` / `1) A` / `(1) A`) first, else inline markers (`(1) A (2) B`,
/// `(1, recommended) A vs (2) B`). Numbers must run 1, 2, … in order; anything else (or a label
/// that is empty or reads like a paragraph) yields no choices.
pub(super) fn extract_fallback_choices(text: &str) -> Vec<FallbackChoice> {
    let lines = line_choices(text);
    if (2..=5).contains(&lines.len()) {
        return lines;
    }
    let inline = inline_choices(text);
    if (2..=5).contains(&inline.len()) {
        return inline;
    }
    Vec::new()
}

/// Where the first numbered choice of `text` begins, or `None` when it offers none; what comes
/// before it is what the bot asked.
pub(super) fn first_choice_at(text: &str) -> Option<usize> {
    if extract_fallback_choices(text).is_empty() {
        return None;
    }
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let mark = line
            .trim_start()
            .trim_start_matches(['-', '*', '+'])
            .trim_start()
            .trim_start_matches("**");
        if numbered_line(mark).is_some_and(|(n, ..)| n == 1) {
            return Some(at);
        }
        if let Some((open, _)) = line.char_indices().find(|&(i, c)| {
            matches!(c, '(' | '（')
                && line
                    .get(i..)
                    .and_then(paren_marker)
                    .is_some_and(|(n, ..)| n == 1)
        }) {
            return Some(at + open);
        }
        at += line.len();
    }
    None
}

/// A `(n)` / `(n, tag)` marker: its number, tag, and where it ends.
fn paren_marker(s: &str) -> Option<(usize, Option<&str>, usize)> {
    let rest = s.strip_prefix('(').or_else(|| s.strip_prefix('（'))?;
    let digit = rest.chars().next().filter(char::is_ascii_digit)?;
    let n = usize::try_from(digit.to_digit(10)?).ok()?;
    let after = rest.get(1..)?;
    let close = after.find([')', '）'])?;
    let inner = after.get(..close)?;
    let close_len = after.get(close..)?.chars().next().map_or(1, char::len_utf8);
    let tag = match inner.trim_start().strip_prefix([',', '，', ':']) {
        Some(tag) => Some(tag.trim()),
        None if inner.trim().is_empty() => None,
        None => return None,
    };
    if tag.is_some_and(|t| t.chars().count() > 20) {
        return None;
    }
    let end = s.len() - after.len() + close + close_len;
    Some((n, tag, end))
}

fn tag_is_recommended(tag: &str) -> bool {
    let lower = tag.to_lowercase();
    crate::i18n::CHOICE_RECOMMENDED_MARKERS
        .iter()
        .any(|m| lower.contains(m))
}

/// Strips a `(recommended)` style tag from a label, reporting whether it had one.
fn strip_recommended_tag(label: &str) -> (String, bool) {
    let mut out = label.to_owned();
    let mut found = false;
    for open in ['(', '（', '['] {
        while let Some(start) = out.find(open) {
            let close_ch = match open {
                '(' => ')',
                '（' => '）',
                _ => ']',
            };
            let Some(len) = out.get(start..).and_then(|rest| rest.find(close_ch)) else {
                break;
            };
            let Some(inner) = out.get(start + open.len_utf8()..start + len) else {
                break;
            };
            if !tag_is_recommended(inner) {
                break;
            }
            found = true;
            out.replace_range(start..start + len + close_ch.len_utf8(), "");
        }
    }
    (out.split_whitespace().collect::<Vec<_>>().join(" "), found)
}

/// Trims a label: Markdown emphasis, trailing joiners (`vs`, `or`), sentence punctuation.
fn clean_choice_label(raw: &str, last: bool) -> String {
    let mut s = raw.replace("**", "").replace("__", "").replace('`', "");
    loop {
        let before = s.len();
        let t = s
            .trim()
            .trim_end_matches([',', ';', '/', '|', '·', '.', '。', '?', '？', ':'])
            .trim_end()
            .to_owned();
        s = t;
        for joiner in crate::i18n::CHOICE_JOINERS {
            if let Some(head) = s.strip_suffix(joiner)
                && (head.is_empty() || head.ends_with(char::is_whitespace))
            {
                s = head.trim_end().to_owned();
            }
        }
        if last {
            let lower = s.to_lowercase();
            for tail in crate::i18n::CHOICE_TRAILERS {
                let cut = s.len().saturating_sub(tail.len());
                if lower.len() == s.len() && lower.ends_with(tail) && s.is_char_boundary(cut) {
                    s.truncate(cut);
                    s = s.trim_end().to_owned();
                    break;
                }
            }
        }
        if s.len() == before {
            break;
        }
    }
    s.trim().to_owned()
}

fn finish_choices(raw: Vec<(usize, Option<&str>, String)>) -> Vec<FallbackChoice> {
    let mut out = Vec::new();
    let count = raw.len();
    for (i, (number, tag, label)) in raw.into_iter().enumerate() {
        let cleaned = clean_choice_label(&label, i + 1 == count);
        let (label, tagged) = strip_recommended_tag(&cleaned);
        let label = clean_choice_label(&label, false);
        if label.is_empty() || label.chars().count() > FALLBACK_CHOICE_MAX_CHARS {
            return Vec::new();
        }
        out.push(FallbackChoice {
            number,
            label,
            recommended: tagged || tag.is_some_and(tag_is_recommended),
        });
    }
    if out.iter().filter(|c| c.recommended).count() > 1 {
        for c in &mut out {
            c.recommended = false;
        }
    }
    out
}

/// `1. A` / `1) A` / `(1) A` / `- (1) A` lines, numbered from 1 without gaps.
fn line_choices(text: &str) -> Vec<FallbackChoice> {
    let mut raw: Vec<(usize, Option<&str>, String)> = Vec::new();
    for line in text.lines() {
        let t = line
            .trim_start()
            .trim_start_matches(['-', '*', '+'])
            .trim_start()
            .trim_start_matches("**");
        let parsed = paren_marker(t)
            .and_then(|(n, tag, end)| Some((n, tag, t.get(end..)?)))
            .or_else(|| numbered_line(t));
        match parsed {
            Some((n, tag, rest)) if n == raw.len() + 1 => {
                raw.push((n, tag, rest.trim_start_matches("**").trim().to_owned()));
            }
            Some((1, tag, rest)) if raw.len() < 2 => {
                raw = vec![(1, tag, rest.trim().to_owned())];
            }
            Some(_) if raw.len() >= 2 => break,
            Some(_) => raw.clear(),
            None => {}
        }
    }
    if raw.len() < 2 {
        return Vec::new();
    }
    finish_choices(raw)
}

/// `1. A` / `1) A`: the number and the rest (`1.5 GB` is not a choice).
fn numbered_line(t: &str) -> Option<(usize, Option<&str>, &str)> {
    let digit = t.chars().next().filter(char::is_ascii_digit)?;
    let n = usize::try_from(digit.to_digit(10)?).ok()?;
    let rest = t.get(1..)?.strip_prefix(['.', ')', '）'])?;
    rest.starts_with(char::is_whitespace)
        .then_some((n, None, rest))
}

/// `(1) A (2) B` / `(1, recommended) A vs (2) B` inside running text; the last label ends at
/// the end of its sentence or line.
fn inline_choices(text: &str) -> Vec<FallbackChoice> {
    let mut markers: Vec<(usize, usize, usize, Option<&str>)> = Vec::new();
    for (at, ch) in text.char_indices() {
        if !matches!(ch, '(' | '（') {
            continue;
        }
        if let Some((n, tag, len)) = text.get(at..).and_then(paren_marker)
            && n == markers.len() + 1
        {
            markers.push((at, at + len, n, tag));
        }
    }
    if markers.len() < 2 {
        return Vec::new();
    }
    let mut raw = Vec::new();
    for (i, &(_, end, n, tag)) in markers.iter().enumerate() {
        let next = markers.get(i + 1);
        let label = if let Some(&(next_start, ..)) = next {
            text.get(end..next_start)
        } else {
            text.get(end..)
                .and_then(|tail| tail.get(..sentence_end(tail)))
        };
        let Some(label) = label.map(str::to_owned) else {
            return Vec::new();
        };
        if label.contains('\n') && next.is_some() {
            return Vec::new();
        }
        raw.push((n, tag, label));
    }
    finish_choices(raw)
}

/// Byte offset where the first sentence of `s` ends: a newline, or `.`/`?`/`!`/`。` followed by
/// whitespace or the end (so `v0.4.26` stays whole).
fn sentence_end(s: &str) -> usize {
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\n' {
            return i;
        }
        if matches!(c, '.' | '?' | '!' | '。' | '？' | '！')
            && chars.peek().is_none_or(|&(_, next)| next.is_whitespace())
        {
            return i;
        }
    }
    s.len()
}

/// The event a decision-less `NeedsYou` item asks with (ITEM-2, C-03): searches the latest
/// pre-answer window across Bot or Owner actors, preferring the latest `Commented` / `Status` /
/// `Made` event containing numbered prose choices, else the latest non-empty `Commented` event.
/// When a plain `status -> needs_you` immediately follows a status bounce (e.g. an owner CLI
/// comment auto-transitioning `NeedsYou -> Working` before `update --status needs-you`), falls
/// back within the current open lifecycle (after any `Done`/`Canceled` transition).
/// `None` while a structured question waits or the item does not need you.
pub(super) fn fallback_ask_event<'a>(
    item: &'a BotItem,
    skipped: &std::collections::BTreeSet<(String, u64)>,
) -> Option<&'a BotItemEvent> {
    if item.status != BotItemStatus::NeedsYou
        || waiting_question_with_skipped(item, skipped).is_some()
    {
        return None;
    }
    let find_in = |slice: &'a [BotItemEvent]| -> Option<&'a BotItemEvent> {
        if let Some(ev) = slice.iter().rev().find(|e| {
            matches!(
                e.kind,
                BotItemEventKind::Commented | BotItemEventKind::Status | BotItemEventKind::Made
            ) && e.decisions.is_empty()
                && !extract_fallback_choices(&e.text).is_empty()
        }) {
            return Some(ev);
        }
        slice.iter().rev().find(|e| {
            e.kind == BotItemEventKind::Commented
                && e.decisions.is_empty()
                && !e.text.trim().is_empty()
        })
    };
    let open_start = item
        .events
        .iter()
        .rposition(|e| {
            e.kind == BotItemEventKind::Status
                && matches!(
                    event_status(e),
                    Some(BotItemStatus::Done | BotItemStatus::Canceled)
                )
        })
        .map_or(0, |idx| idx + 1);
    let open_window = item.events.get(open_start..).unwrap_or(&[]);
    let recent_start = open_window
        .iter()
        .rposition(|e| {
            e.kind == BotItemEventKind::Status
                && event_status(e).is_some_and(|s| s != BotItemStatus::NeedsYou)
        })
        .map_or(0, |idx| idx + 1);
    let recent_window = open_window.get(recent_start..).unwrap_or(&[]);
    find_in(recent_window).or_else(|| find_in(open_window))
}

/// A `NeedsYou` item no structured question covers: the comment box answers it (ITEM-2).
pub(super) fn needs_reply_without_ask(
    item: &BotItem,
    skipped: &std::collections::BTreeSet<(String, u64)>,
) -> bool {
    item.status == BotItemStatus::NeedsYou && waiting_question_with_skipped(item, skipped).is_none()
}

impl View {
    /// The Modal item card's comment box: answers a `NeedsYou` item (ITEM-2), else follows up.
    pub(super) fn submit_modal_item_comment(
        &mut self,
        uid: String,
        body: &str,
        input: Option<gpui::Entity<TextareaState>>,
        cx: &mut Context<Self>,
    ) {
        let needs_you = self
            .items
            .items
            .iter()
            .any(|i| i.uid == uid && i.status == BotItemStatus::NeedsYou);
        if needs_you {
            self.answer_item_decision_for(uid, Some(body.to_owned()), None, None, input, cx);
        } else {
            self.submit_item_followup_with_attachments(uid, body, input, false, cx);
        }
    }

    /// A comment from the box: the waiting question's answer while it needs you, else a comment.
    pub(super) fn send_item_comment(
        &mut self,
        uid: String,
        body: &str,
        input: Option<gpui::Entity<TextareaState>>,
        cx: &mut Context<Self>,
    ) {
        if self.items.busy {
            return;
        }
        // Attached files go in as their paths, which the bot reads on this computer.
        // Keep them until RPC succeeds so busy/network failures do not drop attachments.
        let files = self
            .items
            .attachments
            .get(&uid)
            .cloned()
            .unwrap_or_default();
        let has_files = !files.is_empty();
        let trimmed_body = body.trim().to_owned();
        let attach_block = has_files.then(|| {
            let list = files
                .iter()
                .map(|f| format!("- {}", f.display()))
                .collect::<Vec<_>>()
                .join("\n");
            format!("{}\n{list}", hm::ATTACHED.get())
        });
        let combined_body = match &attach_block {
            Some(block) if trimmed_body.is_empty() => block.clone(),
            Some(block) => format!("{trimmed_body}\n\n{block}"),
            None => trimmed_body.clone(),
        };
        if combined_body.is_empty() {
            return;
        }
        let item_snapshot = self.items.items.iter().find(|i| i.uid == uid).cloned();
        let ask = item_snapshot
            .as_ref()
            .and_then(|i| waiting_question_with_skipped(i, &self.items.skipped_asks).cloned());
        match (item_snapshot.as_ref(), ask) {
            // Several questions: words from the box post at once (Orca #46693), answering the
            // open line the box names with any held picks, or riding along as a plain comment
            // when "Replying to" was dismissed.
            (Some(item), Some(ask)) if ask.decisions.len() > 1 => {
                let key = (uid.clone(), ask.id);
                let state = super::home_item_parts::question_step_state(
                    item,
                    &ask,
                    self.items.ask_steps.get(&key),
                );
                let reply_hidden = self.items.reply_hidden.get(&uid) == Some(&ask.id);
                if reply_hidden {
                    // ITEM-9: with "Replying to" dismissed the box writes a side comment only;
                    // picks held on the step card stay held for their own Send.
                    self.submit_item_comment_with_attachments(
                        uid,
                        &combined_body,
                        input,
                        has_files,
                        cx,
                    );
                } else {
                    // Keep attachment blocks out of `answers_text` (which collapses whitespace on
                    // each answer line) by passing them as `extra_comment` after formatted answers.
                    let typed = (!trimmed_body.is_empty()).then_some((state.current, trimmed_body));
                    let extra = attach_block.map(|block| format!("\n{block}"));
                    self.send_held_answers_with_attachments(
                        uid,
                        &key,
                        &ask.decisions,
                        state.kept,
                        typed,
                        extra,
                        input,
                        has_files,
                        cx,
                    );
                }
            }
            (_, Some(ask)) => {
                if self.items.reply_hidden.get(&uid) == Some(&ask.id) {
                    self.submit_item_comment_with_attachments(
                        uid,
                        &combined_body,
                        input,
                        has_files,
                        cx,
                    );
                } else {
                    let decision_id = (!ask.decisions.is_empty()).then(|| format!("{}:0", ask.id));
                    self.answer_item_decision_with_cleanup(
                        uid,
                        Some(combined_body),
                        None,
                        decision_id,
                        input,
                        has_files,
                        None,
                        cx,
                    );
                }
            }
            // ITEM-2: a NeedsYou item without a structured question still waits on you, so the
            // reply answers it (`NeedsYou -> Working`, wakes the bot) instead of a bare comment.
            (Some(item), None) if item.status == BotItemStatus::NeedsYou => {
                self.answer_item_decision_with_cleanup(
                    uid,
                    Some(combined_body),
                    None,
                    None,
                    input,
                    has_files,
                    None,
                    cx,
                );
            }
            (_, None) => {
                self.submit_item_followup_with_attachments(
                    uid,
                    &combined_body,
                    input,
                    has_files,
                    cx,
                );
            }
        }
    }

    pub(super) fn render_home_item(
        &mut self,
        bot: &BotConfig,
        item: &BotItem,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        self.ensure_per_item_inputs(&item.uid, window, cx);
        self.sync_workroom(item, cx);
        // Orca `#47076`: keep an asking comment expanded even after it is answered.
        if let Some(ask) = waiting_question_with_skipped(item, &self.items.skipped_asks)
            && self.items.asked_here.insert(ask.id)
        {
            self.items.open_comments.insert(ask.id);
        }
        let now = now_unix_ms();
        let back_label = if self.group_panel.active {
            text::GRP_BACK_ITEMS.get()
        } else {
            super::i18n::BOT_ITEM_BACK_TO_LIST.get()
        };
        let close_drawer_btn = (self.mode == super::Mode::Panel).then(|| {
            Button::new("bot-item-close")
                .debug_selector(|| "bot-item-close".into())
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::Close).size(px(14.)))
                .tooltip(super::i18n::BOT_ITEM_CLOSE_DRAWER.get())
                .accessibility_label(super::i18n::BOT_ITEM_CLOSE_DRAWER.get())
                .text_color(p.muted_foreground)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(super::ClosePanel)))
        });
        let back = div()
            .id("bot-item-top-bar")
            .debug_selector(|| "bot-item-top-bar".into())
            .flex_none()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_1p5()
            .px(px(8.))
            .pb_1p5()
            .border_b_1()
            .border_color(p.border.opacity(0.6))
            // Only the way out: the header below names the item and holds its status.
            .child(
                Button::new("bot-item-back")
                    .debug_selector(|| "bot-item-back".into())
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::ArrowLeft).size(px(14.)))
                    .label(back_label)
                    .text_color(p.muted_foreground)
                    .on_click(cx.listener(|this, _, _, cx| this.close_home_item(cx))),
            )
            .children(close_drawer_btn);
        let mut content = div().flex().flex_col().gap_4().px(px(14.)).pt_3();
        if let Some(desc) = item.description.as_ref().filter(|d| !d.trim().is_empty()) {
            content = content.child(self.render_description(bot, desc, p, cx));
        }
        if !item.status.is_open()
            && let Some(note) = item
                .close_note
                .as_ref()
                .filter(|n| !n.trim().is_empty() && waiting_note(item).is_none())
        {
            content = content.child(
                div()
                    .rounded(ui::RADIUS_SM)
                    .bg(p.muted)
                    .px(px(10.))
                    .py_2()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(format!(
                        "{} ",
                        if item.status == BotItemStatus::Canceled {
                            text::HM_CANCELED_NOTE.get()
                        } else {
                            text::HM_DONE_NOTE.get()
                        }
                    ))
                    .child(div().text_color(p.foreground).child(note.clone())),
            );
        }
        content = content.child(self.render_item_fields(bot, item, p, cx));
        content = content.children(self.render_workroom(item, p, cx));
        content = content.child(self.render_activity(bot, item, now, p, cx));
        // ITEM-2: a NeedsYou item with no structured question gets a decision card between
        // Activity and the comment box.
        if let Some(card) = self.render_fallback_card(bot, item, p, cx) {
            content = content.child(card);
        }
        let scroller = div()
            .id("bot-item-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.items.item_scroll)
            .child(content.pb_3());
        let wait_modal = self.render_wait_ask(p, window, cx);
        let snooze_modal = self.render_snooze_pick(p, window, cx);
        div()
            .id("bot-item-pane")
            .debug_selector(|| "bot-item-pane".into())
            .relative()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .pt_2()
            .capture_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                this.item_key(ev, window, cx);
            }))
            .child(back)
            .child(self.render_item_header(bot, item, now, p, cx))
            .child(scroller)
            .child(self.render_comment_box(bot, item, p, window, cx))
            .children(wait_modal)
            .children(snooze_modal)
    }

    /// Orca's field grid: Chat (opens it), then Done means.
    fn render_item_fields(
        &self,
        bot: &BotConfig,
        item: &BotItem,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let label = |t: &'static str, h: f32| {
            div()
                .w(px(84.))
                .flex_none()
                .line_height(px(h))
                .text_color(p.muted_foreground)
                .child(t)
        };
        let chat = self.item_chat(bot, item);
        let (open_bot, open_sid, bot_paused) = (bot.id.clone(), chat.session, bot.paused);
        let can_open_chat = open_sid.is_some() || !bot_paused;
        let mut grid = div()
            .debug_selector(|| "bot-item-fields".into())
            .flex()
            .flex_col()
            .gap_1()
            .text_size(ui::TEXT_XS)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(label(hm::CHAT.get(), 24.))
                    .child(
                        div()
                            .id("bot-item-chat")
                            .debug_selector(|| "bot-item-chat".into())
                            .when(can_open_chat, |d| {
                                d.role(gpui::Role::Button)
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .hover(gpui::Styled::underline)
                            })
                            .h(px(24.))
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_color(p.foreground)
                            .child(
                                Icon::new(if chat.home {
                                    IconName::House
                                } else {
                                    IconName::MessageSquare
                                })
                                .size(px(12.))
                                .text_color(p.muted_foreground),
                            )
                            .child(div().min_w_0().truncate().child(chat.title))
                            .when(can_open_chat, |d| {
                                d.child(
                                    Icon::new(IconName::ExternalLink)
                                        .size(px(12.))
                                        .text_color(p.muted_foreground),
                                )
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(session_id) = open_sid {
                                    cx.emit(OpenSession {
                                        bot_id: open_bot.clone(),
                                        session_id,
                                        replaced_session_id: None,
                                    });
                                } else if !bot_paused {
                                    this.start_bot_chat(open_bot.clone(), cx);
                                }
                            })),
                    ),
            );
        if let Some(done) = item.done_means.as_ref().filter(|d| !d.trim().is_empty()) {
            grid = grid.child(
                div()
                    .debug_selector(|| "bot-item-done-means".into())
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(label(text::HM_DONE_MEANS.get(), 18.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_height(px(18.))
                            .text_color(p.foreground)
                            .child(done.clone()),
                    ),
            );
        }
        grid
    }

    /// Orca's `BotItemHeader`: `#N title`, the status menu and when it was made, the snooze line
    /// and the item's links.
    fn render_item_header(
        &self,
        bot: &BotConfig,
        item: &BotItem,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let number = format!("#{}", item.number);
        let title = format!("{number} {}", item.title);
        let title = StyledText::new(title).with_highlights([(
            0..number.len(),
            HighlightStyle {
                color: Some(p.muted_foreground),
                font_weight: Some(FontWeight::NORMAL),
                ..HighlightStyle::default()
            },
        )]);
        let this = cx.weak_entity();
        let moves = self.move_of(item);
        let (bot_id, uid, current) = (bot.id.clone(), item.uid.clone(), item.status);
        let snoozed = is_snoozed(item, now);
        let is_waiting = item.status == BotItemStatus::Waiting
            || (item.status != BotItemStatus::NeedsYou && waiting_note(item).is_some());
        let current_wait = waiting_note(item).unwrap_or_default().to_owned();
        let title_text = item.title.clone();
        let title_tip: SharedString = format!("#{} {}", item.number, item.title).into();
        let status_label = if is_waiting {
            hm::STATUS_WAITING.get()
        } else {
            status_name(item.status)
        };
        let status_menu = Button::new("bot-item-status")
            .debug_selector(|| "bot-item-status".into())
            .ghost()
            .xsmall()
            // ITEM-11: no second write while one is on its way.
            .disabled(self.items.busy)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    // Still: the worker's own chip below is what spins while it runs.
                    .child(item_status_icon(item, false, false, p, cx))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.foreground)
                            .child(status_label),
                    )
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(px(12.))
                            .text_color(p.muted_foreground),
                    ),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for status in STATUSES {
                    let (this, bot_id, uid) = (this.clone(), bot_id.clone(), uid.clone());
                    if status == BotItemStatus::Waiting {
                        let title = title_text.clone();
                        let wait_init = current_wait.clone();
                        let disabled = current == BotItemStatus::NeedsYou;
                        // ITEM-18: say why Waiting is off while the item needs you.
                        let label = if disabled {
                            bi::WAITING_NEEDS_YOU_DISABLED.get()
                        } else {
                            text::HM_WAITING_ITEM.get()
                        };
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(is_waiting)
                                .disabled(disabled)
                                .on_click(move |_, _, cx| {
                                    this.update(cx, |v, cx| {
                                        v.ask_waiting(
                                            bot_id.clone(),
                                            vec![(uid.clone(), title.clone())],
                                            (!wait_init.is_empty()).then(|| wait_init.clone()),
                                            cx,
                                        );
                                    })
                                    .ok();
                                }),
                        );
                    } else {
                        let active = status == current && !is_waiting;
                        let name = if status == BotItemStatus::Canceled {
                            text::HM_CANCELED_ITEM.get()
                        } else {
                            status_name(status)
                        };
                        // Orca `#47934`: Cancel applies immediately without a reason dialog.
                        menu = menu.item(
                            PopupMenuItem::new(name)
                                .checked(active)
                                .disabled(active)
                                .on_click(move |_, _, cx| {
                                    this.update(cx, |v, cx| {
                                        v.update_item_status(
                                            bot_id.clone(),
                                            uid.clone(),
                                            status,
                                            cx,
                                        );
                                    })
                                    .ok();
                                }),
                        );
                    }
                }
                if let Some(mode) = moves {
                    let (this, uid) = (this.clone(), uid.clone());
                    let label = match mode {
                        BotItemRerouteMode::MergeInto => work::MOVE_MERGE.get(),
                        BotItemRerouteMode::SplitParallel => work::MOVE_SPLIT.get(),
                    };
                    menu = menu.separator().item(PopupMenuItem::new(label).on_click(
                        move |_, _, cx| {
                            this.update(cx, |v, cx| v.reroute_item(uid.clone(), mode, cx))
                                .ok();
                        },
                    ));
                }
                if current.is_open() {
                    menu = Self::snooze_menu_for(
                        menu.separator(),
                        &this,
                        &bot_id,
                        std::slice::from_ref(&uid),
                        snoozed,
                    );
                }
                menu
            });
        let mut header = div()
            .debug_selector(|| "bot-item-header".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.))
            .border_b_1()
            .border_color(p.border.opacity(0.6))
            .bg(p.sidebar)
            .px(px(14.))
            .pt_1()
            .pb_2p5()
            .child(
                // ITEM-14: the clamped title shows whole on hover.
                div()
                    .id("bot-item-title")
                    .debug_selector(|| "bot-item-title".into())
                    .line_clamp(2)
                    .text_size(ui::TEXT_HEADING)
                    .line_height(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(title)
                    .tooltip(move |w, cx| {
                        ui::tooltip_view("bot-item-title-tip", title_tip.clone(), w, cx)
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .justify_between()
                    .child(div().flex_none().ml(px(-6.)).child(status_menu))
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(activity_timestamp(item.created_at_ms, now)),
                    ),
            );
        if let Some(until) = item.snoozed_until_ms.filter(|_| is_snoozed(item, now)) {
            let (bot_id, uid) = (bot.id.clone(), item.uid.clone());
            header = header.child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(
                        Icon::new(IconName::AlarmClock)
                            .size(px(12.))
                            .text_color(p.muted_foreground),
                    )
                    .child(
                        div().flex_1().min_w_0().truncate().child(
                            text::HM_SNOOZED_UNTIL
                                .format(&[("when", &super::home_time::snooze_time(until, now))]),
                        ),
                    )
                    .child(
                        ui::secondary("bot-item-unsnooze", text::HM_UNSNOOZE.get())
                            .xsmall()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.snooze_item(bot_id.clone(), uid.clone(), None, cx);
                            })),
                    ),
            );
        }
        header.children(self.render_link_chips(bot, item, p, cx))
    }

    fn render_description(
        &self,
        bot: &BotConfig,
        desc: &str,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let open = self.items.desc_open;
        let clamped = clamps(desc);
        let is_local = self.host.is_local();
        let base_dir = self.bot_home_folder(bot);
        div()
            .debug_selector(|| "bot-item-description".into())
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(ui::TEXT_MD)
                    .line_height(px(19.))
                    .text_color(p.foreground)
                    .when(clamped && !open, |d| d.max_h(px(57.)).overflow_hidden())
                    .child(super::home_item_parts::markdown(
                        "bot-item-description-md",
                        desc,
                        is_local,
                        base_dir,
                    )),
            )
            .when(clamped, |d| {
                d.child(
                    div()
                        .id("bot-item-description-toggle")
                        .self_start()
                        .flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .text_size(ui::TEXT_XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted_foreground)
                        .hover(|d| d.text_color(p.foreground))
                        .child(if open {
                            text::HM_SHOW_LESS.get()
                        } else {
                            text::HM_SHOW_MORE_TEXT.get()
                        })
                        .child(
                            Icon::new(if open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(12.)),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.items.desc_open = !this.items.desc_open;
                            cx.notify();
                        })),
                )
            })
    }

    /// ITEM-2: the decision card of a `NeedsYou` item whose bot asked in plain text (no structured
    /// decisions): numbered choices it wrote become chips that answer at once, otherwise quick
    /// actions (Proceed, Mark done, Snooze); either way "Type your own answer" goes to the box,
    /// whose reply answers the item and resumes the bot.
    fn render_fallback_card(
        &self,
        bot: &BotConfig,
        item: &BotItem,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if !needs_reply_without_ask(item, &self.items.skipped_asks) {
            return None;
        }
        let choices = fallback_ask_event(item, &self.items.skipped_asks)
            .map(|e| extract_fallback_choices(&e.text))
            .unwrap_or_default();
        let busy = self.items.busy;
        let (title, body) = if choices.is_empty() {
            (
                bi::NEEDS_REPLY_TITLE.get(),
                bi::NEEDS_REPLY_BODY.format(&[("bot", &bot.name)]),
            )
        } else {
            (
                bi::PICK_CHOICE_TITLE.get(),
                bi::PICK_CHOICE_BODY.format(&[("bot", &bot.name)]),
            )
        };
        let mut chips = div().mt_1().flex().flex_wrap().gap_2();
        for choice in &choices {
            let n = choice.number;
            let uid = item.uid.clone();
            let answer =
                bi::CHOICE_ANSWER.format(&[("n", &n.to_string()), ("choice", &choice.label)]);
            chips = chips.child(
                reply_chip(
                    format!("bot-item-fallback-choice-{n}").into(),
                    format!("{n}. {}", choice.label),
                    choice.recommended,
                    false,
                    busy,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_item_decision_for(
                        uid.clone(),
                        Some(answer.clone()),
                        None,
                        None,
                        None,
                        cx,
                    );
                })),
            );
        }
        if choices.is_empty() {
            let uid = item.uid.clone();
            chips = chips.child(
                reply_chip(
                    "bot-item-fallback-proceed".into(),
                    bi::QUICK_PROCEED.get().to_owned(),
                    false,
                    false,
                    busy,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_item_decision_for(
                        uid.clone(),
                        Some(bi::QUICK_PROCEED_SEND.get().to_owned()),
                        None,
                        None,
                        None,
                        cx,
                    );
                })),
            );
            let (bot_id, uid) = (bot.id.clone(), item.uid.clone());
            chips = chips.child(
                reply_chip(
                    "bot-item-fallback-done".into(),
                    bi::QUICK_MARK_DONE.get().to_owned(),
                    false,
                    false,
                    busy,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.items.busy {
                        this.update_item_status(
                            bot_id.clone(),
                            uid.clone(),
                            BotItemStatus::Done,
                            cx,
                        );
                    }
                })),
            );
            let (bot_id, uid) = (bot.id.clone(), item.uid.clone());
            chips = chips.child(
                reply_chip(
                    "bot-item-fallback-snooze".into(),
                    bi::QUICK_SNOOZE.get().to_owned(),
                    false,
                    false,
                    busy,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_snooze_pick_in(bot_id.clone(), vec![uid.clone()], window, cx);
                })),
            );
        }
        let input = self.items.comment_inputs.get(&item.uid).cloned();
        chips = chips.child(
            div()
                .id("bot-item-fallback-type")
                .debug_selector(|| "bot-item-fallback-type".into())
                .role(gpui::Role::Button)
                .tab_index(0)
                .focus_visible(|c| c.border_color(p.ring))
                .min_h(px(32.))
                .flex()
                .items_center()
                .gap_1p5()
                .rounded(px(16.))
                .border_1()
                .border_color(p.border)
                .px(px(14.))
                .py(px(6.))
                .text_size(ui::TEXT_MD)
                .line_height(px(18.))
                .text_color(p.muted_foreground)
                .cursor_pointer()
                .hover(|c| c.bg(p.foreground.opacity(0.05)))
                .child(Icon::new(IconName::Pencil).size(px(12.)))
                .child(bi::TYPE_OWN_ANSWER.get())
                .on_click(move |_, window, cx| {
                    if let Some(input) = &input {
                        input.update(cx, |i, cx| i.focus(window, cx));
                    }
                }),
        );
        Some(
            div()
                .debug_selector(|| "bot-item-fallback-card".into())
                .flex()
                .flex_col()
                .gap_1()
                .rounded(ui::RADIUS_LG)
                .border_1()
                .border_color(p.agent_question.opacity(0.45))
                .bg(p.agent_question.opacity(0.06))
                .px_3()
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(6.))
                                .flex_none()
                                .rounded_full()
                                .bg(p.agent_question),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(ui::TEXT_MD)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.foreground)
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .pl_4()
                        .text_size(ui::TEXT_SM)
                        .line_height(px(18.))
                        .text_color(p.muted_foreground)
                        .child(body),
                )
                .child(chips),
        )
    }

    /// Orca's Activity: a rail of events, comments as cards, the waiting question with its
    /// quick replies, plus wait card (`#47308`/`#47309`) and failed comment retry (`#47485`).
    fn render_activity(
        &self,
        bot: &BotConfig,
        item: &BotItem,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let waiting = waiting_question_with_skipped(item, &self.items.skipped_asks).map(|e| e.id);
        let fallback = fallback_ask_event(item, &self.items.skipped_asks).map(|e| e.id);
        let latest_ask = latest_ask_id(item);
        let hidden_wait_event = active_wait_event_id(item);
        let all = self.items.events_all.contains(&item.uid);
        let skip = if all {
            0
        } else {
            item.events
                .len()
                .saturating_sub(super::home_item_parts::ACTIVITY_PAGE)
        };
        let wait_note = waiting_note(item);
        let failed_count = self
            .items
            .failed_comments
            .get(&item.uid)
            .map_or(0, Vec::len);
        let visible_rows = item
            .events
            .iter()
            .skip(skip)
            .filter(|e| hidden_wait_event != Some(e.id))
            .count()
            + usize::from(wait_note.is_some())
            + failed_count;
        // ITEM-16: the rail joins rows, so it shows only once there are two to join.
        let mut list = div()
            .debug_selector(|| "bot-item-activity".into())
            .relative()
            .flex()
            .flex_col()
            .when(visible_rows >= 2, |d| {
                d.child(
                    div()
                        .debug_selector(|| "bot-item-activity-rail".into())
                        .absolute()
                        .top(px(10.))
                        .bottom(px(10.))
                        .left(px(9.5))
                        .w(px(1.))
                        .bg(p.foreground.opacity(0.12)),
                )
            });
        for event in item.events.iter().skip(skip) {
            if hidden_wait_event == Some(event.id) {
                continue;
            }
            let card = event.kind == BotItemEventKind::Commented || !event.decisions.is_empty();
            if card {
                let superseded = !event.decisions.is_empty()
                    && waiting != Some(event.id)
                    && latest_ask.is_some_and(|id| id != event.id);
                let skipped = self
                    .items
                    .skipped_asks
                    .contains(&(item.uid.clone(), event.id))
                    || (!event.decisions.is_empty() && ask_skipped_in_events(item, event.id));
                // The fallback ask (ITEM-2) reads like a waiting question: whole, tagged.
                let asking = waiting == Some(event.id) || fallback == Some(event.id);
                list = list.child(self.render_comment_card(
                    bot, item, event, asking, superseded, skipped, now, p, cx,
                ));
            } else {
                list = list.child(self.render_event_row(bot, item, event, now, p, cx));
            }
        }
        // Orca `#47308`/`#47309`: BotItemWaitCard at the bottom of Activity when Waiting.
        if let Some(wait_text) = wait_note {
            let (bot_id, uid, title, wait_owned) = (
                bot.id.clone(),
                item.uid.clone(),
                item.title.clone(),
                wait_text.to_owned(),
            );
            let since = item
                .waiting_since_ms
                .or_else(|| {
                    hidden_wait_event
                        .and_then(|id| item.events.iter().find(|e| e.id == id))
                        .map(|e| e.created_at_ms)
                })
                .unwrap_or(item.updated_at_ms);
            list = list.child(
                div()
                    .id("bot-item-wait-card")
                    .debug_selector(|| "bot-item-wait-card".into())
                    .relative()
                    .mx(px(-8.))
                    .my_1()
                    .rounded(ui::RADIUS_LG)
                    .bg(p.sidebar)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ask_waiting(
                            bot_id.clone(),
                            vec![(uid.clone(), title.clone())],
                            Some(wait_owned.clone()),
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .rounded(ui::RADIUS_LG)
                            .bg(p.muted.opacity(0.75))
                            .border_1()
                            .border_color(p.border.opacity(0.6))
                            .px_3()
                            .py_2()
                            .hover(|d| d.bg(p.muted))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .mb_1()
                                    .child(waiting_icon(p))
                                    .child(
                                        div()
                                            .text_size(ui::TEXT_SM)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.foreground)
                                            .child(hm::WAIT_ON_CARD_TITLE.get()),
                                    )
                                    .child(
                                        div()
                                            .ml_auto()
                                            .text_size(ui::TEXT_XS)
                                            .text_color(p.muted_foreground)
                                            .child(activity_timestamp(since, now)),
                                    ),
                            )
                            .child(
                                div()
                                    .pl_5()
                                    .text_size(ui::TEXT_SM)
                                    .line_height(px(18.))
                                    .text_color(p.foreground.opacity(0.9))
                                    .child(wait_text.to_owned()),
                            ),
                    ),
            );
        }
        // Orca `#47485`: refused / failed comment cards with Retry & Discard.
        for fc in self
            .items
            .failed_comments
            .get(&item.uid)
            .into_iter()
            .flatten()
        {
            let (
                fid,
                uid,
                body,
                is_answer,
                follow_up,
                option_index,
                decision_id,
                ask_step_key,
                skip_remaining,
            ) = (
                fc.id,
                item.uid.clone(),
                fc.text.clone(),
                fc.is_answer,
                fc.follow_up,
                fc.option_index,
                fc.decision_id.clone(),
                fc.ask_step_key.clone(),
                fc.skip_remaining,
            );
            let uid_discard = uid.clone();
            let body_retry = body.clone();
            list = list.child(
                div()
                    .id(("bot-item-failed-comment", usize::try_from(fid).unwrap_or(0)))
                    .debug_selector(move || format!("bot-item-failed-comment-{fid}"))
                    .relative()
                    .mx(px(-8.))
                    .my_1()
                    .rounded(ui::RADIUS_LG)
                    .bg(p.sidebar)
                    .child(
                        div()
                            .rounded(ui::RADIUS_LG)
                            .bg(p.muted.opacity(0.6))
                            .border_1()
                            .border_color(p.destructive.opacity(0.45))
                            .px_3()
                            .py_2()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(ui::TEXT_SM)
                                    .line_height(px(18.))
                                    .text_color(p.foreground.opacity(0.85))
                                    .child(body),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(ui::TEXT_XS)
                                    .child(
                                        div()
                                            .text_color(p.destructive)
                                            .child(hm::COMMENT_NOT_SENT.get()),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        div()
                                            .id((
                                                "bot-item-failed-retry",
                                                usize::try_from(fid).unwrap_or(0),
                                            ))
                                            .debug_selector(move || {
                                                format!("bot-item-failed-retry-{fid}")
                                            })
                                            .cursor_pointer()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.foreground)
                                            .hover(gpui::Styled::underline)
                                            .child(hm::COMMENT_RETRY.get())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                // Guard against busy BEFORE removing the card so Retry
                                                // never silently drops the comment (`BOT-35`).
                                                if this.items.busy {
                                                    return;
                                                }
                                                if let Some(list) =
                                                    this.items.failed_comments.get_mut(&uid)
                                                {
                                                    list.retain(|f| f.id != fid);
                                                }
                                                // Never clear an unrelated draft or newly attached files when retrying a failed card.
                                                if is_answer {
                                                    let retry_text = if option_index.is_some()
                                                        && !body_retry.contains(" → ")
                                                    {
                                                        None
                                                    } else {
                                                        Some(body_retry.clone())
                                                    };
                                                    this.answer_item_decision_with_options(
                                                        uid.clone(),
                                                        retry_text,
                                                        option_index,
                                                        decision_id.clone(),
                                                        None,
                                                        None,
                                                        false,
                                                        ask_step_key.clone(),
                                                        skip_remaining,
                                                        cx,
                                                    );
                                                } else if follow_up {
                                                    // Submit directly without re-appending `Attached:` (`BOT-35`).
                                                    this.submit_item_followup_with_attachments(
                                                        uid.clone(),
                                                        &body_retry,
                                                        None,
                                                        false,
                                                        cx,
                                                    );
                                                } else {
                                                    // Side comment (e.g. ITEM-9 with "Replying to" dismissed).
                                                    this.submit_item_comment_with_attachments(
                                                        uid.clone(),
                                                        &body_retry,
                                                        None,
                                                        false,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id((
                                                "bot-item-failed-discard",
                                                usize::try_from(fid).unwrap_or(0),
                                            ))
                                            .cursor_pointer()
                                            .text_color(p.muted_foreground)
                                            .hover(|d| d.text_color(p.foreground))
                                            .child(hm::COMMENT_DISCARD.get())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(list) =
                                                    this.items.failed_comments.get_mut(&uid_discard)
                                                {
                                                    list.retain(|f| f.id != fid);
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    ),
            );
        }
        let mut section = div()
            .pb_2()
            .child(
                div()
                    .mb(px(6.))
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(text::HM_ACTIVITY.get()),
            )
            .when(skip > 0, |d| {
                let uid = item.uid.clone();
                d.child(
                    ui::ghost("bot-item-show-earlier", hm::SHOW_EARLIER.get())
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.items.events_all.insert(uid.clone());
                            cx.notify();
                        })),
                )
            })
            .child(list);
        // ITEM-16: "No comments yet" only when Activity shows nothing at all.
        if visible_rows == 0 {
            section = section.child(
                div()
                    .pt_0p5()
                    .text_size(ui::TEXT_SM)
                    .line_height(px(18.))
                    .text_color(p.muted_foreground)
                    .child(text::HM_NO_COMMENTS.get()),
            );
        }
        section
    }

    fn actor_name(bot: &BotConfig, actor: &BotItemActor) -> String {
        match actor {
            BotItemActor::Owner { .. } => text::HM_YOU.get().to_owned(),
            BotItemActor::Bot { .. } => bot.name.clone(),
            BotItemActor::System { .. } => "Krill".to_owned(),
        }
    }

    /// Who did it, as the subject of an Activity line: Korean adds its subject particle
    /// (`크릴이 이 항목을 추가함`, `내가 내용을 수정함`), English reads the name as is.
    pub(super) fn actor_subject(bot: &BotConfig, actor: &BotItemActor) -> String {
        if crate::i18n::language() != crate::i18n::Language::Ko {
            return Self::actor_name(bot, actor);
        }
        match actor {
            BotItemActor::Owner { .. } => bi::HM_YOU_SUBJECT.get().to_owned(),
            _ => crate::i18n::with_ko_particle(
                &Self::actor_name(bot, actor),
                crate::i18n::KoParticle::IGa,
            ),
        }
    }

    /// One event on the rail: its glyph, who did what, and when.
    fn render_event_row(
        &self,
        bot: &BotConfig,
        _item: &BotItem,
        event: &BotItemEvent,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let bold_name = || {
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.foreground)
                .child(Self::actor_subject(bot, &event.actor))
                .into_any_element()
        };
        let time_for = |at_ms: u64| {
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(activity_timestamp(at_ms, now))
        };
        let time = || time_for(event.created_at_ms);
        let rail_icon = |icon: AnyElement| {
            div()
                .h(px(18.))
                .w(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .bg(p.sidebar)
                .child(icon)
        };
        let line = || {
            div()
                .relative()
                .min_w_0()
                .flex()
                .items_start()
                .gap_2()
                .py(px(3.))
                .text_size(ui::TEXT_SM)
                .line_height(px(18.))
                .text_color(p.muted_foreground)
        };
        let small = |name: IconName| {
            Icon::new(name)
                .size(px(12.))
                .text_color(p.muted_foreground)
                .into_any_element()
        };
        // An edit names what it changed, its before and after a click away.
        if event.kind == BotItemEventKind::Edited
            && let Some(changes) = self.render_field_changes(event, bold_name(), p, cx)
        {
            return line()
                .child(rail_icon(small(IconName::Pencil)))
                .child(changes)
                .child(time());
        }
        // A linked worker: started here, and finished/stopped once its session stops working.
        if event.kind == BotItemEventKind::Linked
            && let Some((title, finished)) = self.worker_lines(event)
        {
            let inline_worker = |prefix: &str, title: &str, reason: Option<&str>| {
                let mut full = format!("{prefix} {title}");
                let title_start = prefix.len() + 1;
                let title_end = title_start + title.len();
                if let Some(r) = reason {
                    full.push_str(" · ");
                    full.push_str(r);
                }
                StyledText::new(full).with_highlights([(
                    title_start..title_end,
                    HighlightStyle {
                        color: Some(p.foreground),
                        font_weight: Some(FontWeight::MEDIUM),
                        ..HighlightStyle::default()
                    },
                )])
            };
            let mut col = div().flex_1().min_w_0().flex().flex_col().child(
                line()
                    .child(rail_icon(small(IconName::Play)))
                    .child(div().flex_1().min_w_0().child(inline_worker(
                        hm::WORKER_STARTED.get(),
                        &title,
                        None,
                    )))
                    .child(time()),
            );
            if let Some((stopped, title, finished_at, reason)) = finished {
                let prefix = if stopped {
                    hm::WORKER_STOPPED.get()
                } else {
                    hm::WORKER_FINISHED.get()
                };
                col = col.child(
                    line()
                        .child(rail_icon(if stopped {
                            small(IconName::CircleX)
                        } else {
                            small(IconName::CircleCheck)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(inline_worker(prefix, &title, reason)),
                        )
                        .children(finished_at.map(time_for)),
                );
            }
            return col;
        }
        let glyph = |name: IconName| {
            Icon::new(name)
                .size(px(12.))
                .text_color(p.muted_foreground)
                .into_any_element()
        };
        let status = event_status(event);
        let (icon, verb, object): (Option<AnyElement>, String, Option<String>) = match event.kind {
            BotItemEventKind::Made => (
                Some(glyph(IconName::Plus)),
                text::HM_ACT_MADE.get().to_owned(),
                None,
            ),
            BotItemEventKind::Edited => (
                Some(glyph(IconName::Pencil)),
                text::HM_ACT_EDITED.get().to_owned(),
                None,
            ),
            BotItemEventKind::Linked => (
                Some(glyph(IconName::Link)),
                text::HM_ACT_LINKED.get().to_owned(),
                Some({
                    let raw = event.text.trim();
                    raw.strip_prefix("url:")
                        .or_else(|| raw.strip_prefix("file:"))
                        .unwrap_or(raw)
                        .to_owned()
                }),
            ),
            BotItemEventKind::Snoozed => {
                let until = event
                    .text
                    .rsplit(' ')
                    .next()
                    .and_then(|ms| ms.parse::<u64>().ok());
                (
                    Some(glyph(IconName::AlarmClock)),
                    until.map_or_else(
                        || text::HM_ACT_SNOOZED_BARE.get().to_owned(),
                        // ITEM-19: a future time reads like the header's snooze line.
                        |ms| {
                            text::HM_ACT_SNOOZED
                                .format(&[("when", &super::home_time::snooze_time(ms, now))])
                        },
                    ),
                    None,
                )
            }
            BotItemEventKind::Unsnoozed => (
                Some(glyph(IconName::AlarmClockOff)),
                text::HM_ACT_UNSNOOZED.get().to_owned(),
                None,
            ),
            BotItemEventKind::Status => (
                status.map(|s| status_icon(s, false, false, p, cx)),
                match status {
                    Some(BotItemStatus::Done) => text::HM_ACT_CLOSED.get().to_owned(),
                    Some(BotItemStatus::Canceled) => text::HM_ACT_CANCELED.get().to_owned(),
                    _ => text::HM_ACT_MOVED.get().to_owned(),
                },
                match status {
                    Some(BotItemStatus::Done | BotItemStatus::Canceled) | None => None,
                    Some(BotItemStatus::Waiting) => Some(match event_waiting_reason(event) {
                        Some(reason) => {
                            format!("{} ({reason})", status_name(BotItemStatus::Waiting))
                        }
                        None => status_name(BotItemStatus::Waiting).to_owned(),
                    }),
                    Some(s) => Some(status_name(s).to_owned()),
                },
            ),
            BotItemEventKind::Commented => (None, String::new(), None),
        };
        // ITEM-5: one wrapping text run (as `inline_worker` does), so a long status reason wraps
        // inside the row instead of running past the panel's right edge.
        let emphasis = HighlightStyle {
            color: Some(p.foreground),
            font_weight: Some(FontWeight::MEDIUM),
            ..HighlightStyle::default()
        };
        let who = Self::actor_subject(bot, &event.actor);
        let mut full = who.clone();
        let mut highlights = vec![(0..who.len(), emphasis)];
        if !verb.is_empty() {
            full.push(' ');
            full.push_str(&verb);
        }
        if let Some(object) = object.filter(|o| !o.is_empty()) {
            full.push(' ');
            let start = full.len();
            full.push_str(&object);
            highlights.push((start..full.len(), emphasis));
        }
        div()
            .relative()
            .min_w_0()
            .max_w_full()
            .flex()
            .items_start()
            .gap_2()
            .py(px(3.))
            .text_size(ui::TEXT_SM)
            .line_height(px(18.))
            .text_color(p.muted_foreground)
            .child(
                div()
                    .h(px(18.))
                    .w(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(p.sidebar)
                    .children(icon),
            )
            .child(
                div()
                    .debug_selector(move || format!("bot-item-event-text-{}", event.id))
                    .flex_1()
                    .min_w_0()
                    .child(StyledText::new(full).with_highlights(highlights)),
            )
            .child(time())
    }

    /// Orca's `BotItemCommentCard`: face, name, time, the words, and its questions. The waiting
    /// question carries Needs you and its quick replies.
    #[expect(
        clippy::too_many_arguments,
        reason = "a render helper over the item's shared state"
    )]
    fn render_comment_card(
        &self,
        bot: &BotConfig,
        item: &BotItem,
        event: &BotItemEvent,
        waiting: bool,
        superseded: bool,
        skipped: bool,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let name = Self::actor_name(bot, &event.actor);
        let face = match event.actor {
            BotItemActor::Bot { .. } => avatar::Avatar::of(bot),
            _ => avatar::Avatar::from_fields(None, None, None, &name),
        };
        let upload = self.settings.avatar_cache.get(&bot.id).cloned();
        let words = (event.kind == BotItemEventKind::Commented)
            .then(|| event.text.trim().to_owned())
            .filter(|t| !t.is_empty());
        let event_id = event.id;
        let comment_open = self.items.open_comments.contains(&event_id);
        let is_local = self.host.is_local();
        let base_dir = self.bot_home_folder(bot);
        let quote_source = words.clone();
        let mut body = div().pl_7().flex().flex_col().children(words.map(|w| {
            // Orca `d6cc2684` / `#47076`: while waiting on an open question, show the agent's
            // asking comment whole; once answered or for regular comments, clamp past 8 lines.
            let clamped = !waiting && clamps_comment(&w);
            let md = div()
                .when(waiting, |d| {
                    d.debug_selector(|| "bot-item-comment-whole".into())
                })
                .when(clamped && !comment_open, |d| {
                    d.debug_selector(|| "bot-item-comment-clamped".into())
                        .max_h(px(152.))
                        .overflow_hidden()
                })
                .text_size(ui::TEXT_MD)
                .line_height(px(19.))
                .text_color(p.foreground)
                .child(super::home_item_parts::markdown(
                    format!("bot-item-comment-md-{event_id}"),
                    &w,
                    is_local,
                    base_dir,
                ));
            if clamped {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(md)
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "bot-item-comment-toggle-{event_id}"
                            )))
                            .debug_selector(move || format!("bot-item-comment-toggle-{event_id}"))
                            .self_start()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .text_size(ui::TEXT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted_foreground)
                            .hover(|d| d.text_color(p.foreground))
                            .child(if comment_open {
                                text::HM_SHOW_LESS.get()
                            } else {
                                text::HM_SHOW_MORE_TEXT.get()
                            })
                            .child(
                                Icon::new(if comment_open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.items.open_comments.remove(&event_id) {
                                    this.items.open_comments.insert(event_id);
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            } else {
                md.into_any_element()
            }
        }));
        let several = event.decisions.len() > 1;
        let answered = (!(event.decisions.is_empty() || (waiting && several)))
            .then(|| super::home_item_parts::answered_lines(item, event));
        let mut questions: gpui::Div = div()
            .flex()
            .flex_col()
            .when(several, gpui::Styled::gap_1p5)
            .when(!several, gpui::Styled::gap_3);
        if waiting && several {
            // An ask of several questions waits one line at a time.
            questions = self.render_question_steps(item, event, p, cx);
        } else {
            let mut has_unanswered = false;
            for (d, decision) in event.decisions.iter().enumerate() {
                if let Some(words) = answered
                    .as_ref()
                    .and_then(|a| a.get(d))
                    .and_then(Option::as_deref)
                {
                    let q = super::home_item_parts::question_line(&decision.question);
                    questions = questions.child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .flex()
                            .flex_wrap()
                            .text_size(ui::TEXT_SM)
                            .line_height(px(19.))
                            .text_color(p.muted_foreground)
                            .child(format!("{q} → "))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_color(p.foreground.opacity(0.82))
                                    .child(words.to_owned()),
                            ),
                    );
                } else if skipped {
                    let q = super::home_item_parts::question_line(&decision.question);
                    questions = questions.child(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .flex()
                            .flex_wrap()
                            .text_size(ui::TEXT_SM)
                            .line_height(px(19.))
                            .text_color(p.muted_foreground)
                            .child(format!("{q} → "))
                            .child(
                                div()
                                    .text_color(p.muted_foreground.opacity(0.7))
                                    .child(hm::ASK_SKIPPED.get()),
                            ),
                    );
                } else {
                    has_unanswered = true;
                    questions = questions
                        .child(self.render_question(item, event, d, decision, waiting, p, cx));
                }
            }
            // Orca `#47869`: mark an older unanswered ask superseded by a newer question set.
            if superseded && has_unanswered {
                questions = questions.child(
                    div()
                        .debug_selector(move || format!("bot-item-ask-replaced-{event_id}"))
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(hm::ASK_REPLACED.get()),
                );
            }
        }
        if !event.decisions.is_empty() {
            body = body.child(
                div()
                    .when(body_has_words(event), |d| {
                        d.mt_2p5()
                            .pt_2p5()
                            .border_t_1()
                            .border_color(p.border.opacity(0.6))
                    })
                    .child(questions),
            );
        }
        let needs_you_tag = (waiting && item.status == BotItemStatus::NeedsYou).then(|| {
            div()
                .ml_auto()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded_full()
                .bg(p.agent_question.opacity(0.12))
                .px_2()
                .text_size(ui::TEXT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.agent_question)
                .child(div().size(px(6.)).rounded_full().bg(p.agent_question))
                .child(text::HM_STATUS_NEEDS_YOU.get())
        });
        let has_needs_you_tag = needs_you_tag.is_some();
        let card_group: SharedString = format!("bot-comment-card-{event_id}").into();
        let add_to_chat = quote_source.map(|src| {
            let input = self.items.comment_inputs.get(&item.uid).cloned();
            let snippet: String = src.lines().take(3).collect::<Vec<_>>().join("\n> ");
            // ITEM-15: shown over the timestamp while the card is hovered, so it reserves no
            // width. Visibility (not `display`) toggles: gpui skips prepaint for `display: none`,
            // and a hover flipping it before paint panics.
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .flex()
                .items_center()
                .bg(p.muted)
                .invisible()
                .group_hover(card_group.clone(), gpui::Styled::visible)
                .child(
                    Button::new(SharedString::from(format!(
                        "bot-item-quote-comment-{event_id}"
                    )))
                    .debug_selector(move || format!("bot-item-quote-comment-{event_id}"))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::Quote).size(px(12.)))
                    .tooltip(bi::QUOTE_IN_COMMENT.get())
                    .accessibility_label(bi::QUOTE_IN_COMMENT.get())
                    .on_click(move |_, window, cx| {
                        if let Some(input) = &input {
                            input.update(cx, |s, cx| {
                                let prev = s.value().to_string();
                                let quoted = format!("> {snippet}\n\n");
                                let next = if prev.trim().is_empty() {
                                    quoted
                                } else {
                                    format!("{prev}\n{quoted}")
                                };
                                s.set_value(next, window, cx);
                                s.focus(window, cx);
                            });
                        }
                    }),
                )
        });
        let has_add_to_chat = add_to_chat.is_some();
        div()
            .relative()
            .mx(px(-8.))
            .my_1p5()
            .rounded(ui::RADIUS_LG)
            .bg(p.sidebar)
            .child(
                div()
                    .id(SharedString::from(format!("bot-item-comment-{event_id}")))
                    .debug_selector(move || format!("bot-item-comment-{event_id}"))
                    .group(card_group.clone())
                    .rounded(ui::RADIUS_LG)
                    .bg(p.muted)
                    .border_1()
                    .border_color(p.border.opacity(0.45))
                    .px_3()
                    .pt(px(8.))
                    .when(event.decisions.is_empty(), |d| d.pb(px(10.)))
                    .when(!event.decisions.is_empty(), gpui::Styled::pb_3)
                    .child(
                        div()
                            .mb_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(avatar::render(&face, upload, &name, px(20.), px(10.), p))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::TEXT_MD)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.foreground)
                                    .child(name),
                            )
                            .children(needs_you_tag)
                            .child(
                                div()
                                    .when(!has_needs_you_tag, gpui::Styled::ml_auto)
                                    .relative()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .text_size(ui::TEXT_XS)
                                            .text_color(p.muted_foreground)
                                            .when(has_add_to_chat, |d| {
                                                d.group_hover(
                                                    card_group.clone(),
                                                    gpui::Styled::invisible,
                                                )
                                            })
                                            .child(activity_timestamp(event.created_at_ms, now)),
                                    )
                                    .children(add_to_chat),
                            ),
                    )
                    .child(body),
            )
    }

    /// A question line: its words, and while it waits its quick replies and "Type your answer".
    #[expect(
        clippy::too_many_arguments,
        reason = "a render helper over the item's shared state"
    )]
    fn render_question(
        &self,
        item: &BotItem,
        event: &BotItemEvent,
        d: usize,
        decision: &BotItemDecision,
        waiting: bool,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let words = div()
            .when(waiting, |w| {
                w.text_size(ui::TEXT_LG)
                    .line_height(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
            })
            .when(!waiting, |w| {
                w.text_size(ui::TEXT_MD)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.muted_foreground)
            })
            .child(decision.question.clone());
        let mut line = div().child(words);
        if !waiting || decision.options.is_empty() {
            return line;
        }
        let busy = self.items.busy;
        let event_id = event.id;
        let multi_key = (item.uid.clone(), event_id, d);
        let picks = self
            .items
            .multi_picks
            .get(&multi_key)
            .cloned()
            .unwrap_or_default();
        let mut replies = div().mt(px(10.)).flex().flex_wrap().gap_2();
        for (o, option) in decision.options.iter().enumerate() {
            let recommended = decision.recommended == Some(o);
            let uid = item.uid.clone();
            let id: SharedString = format!("bot-item-reply-{event_id}-{d}-{o}").into();
            let picked = decision.multi && picks.contains(&o);
            let chip = reply_chip(id, option.clone(), recommended, picked, busy, p);
            replies = replies.child(if decision.multi {
                // ITEM-7: a multi-select question toggles picks, then sends them together.
                let key = multi_key.clone();
                chip.aria_selected(picked)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.items.busy {
                            return;
                        }
                        let set = this.items.multi_picks.entry(key.clone()).or_default();
                        if !set.remove(&o) {
                            set.insert(o);
                        }
                        cx.notify();
                    }))
            } else {
                chip.on_click(cx.listener(move |this, _, _, cx| {
                    this.answer_item_decision_for(
                        uid.clone(),
                        None,
                        u32::try_from(o).ok(),
                        Some(format!("{event_id}:{d}")),
                        None,
                        cx,
                    );
                }))
            });
        }
        if decision.multi {
            let chosen: Vec<String> = decision
                .options
                .iter()
                .enumerate()
                .filter(|(o, _)| picks.contains(o))
                .map(|(_, label)| label.clone())
                .collect();
            let can_send = !chosen.is_empty() && !busy;
            let (uid, key) = (item.uid.clone(), multi_key.clone());
            replies = replies.child(
                multi_send_chip(
                    format!("bot-item-multi-send-{event_id}-{d}").into(),
                    can_send,
                    busy,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !can_send || this.items.busy {
                        return;
                    }
                    this.answer_item_decision_multi(
                        uid.clone(),
                        Some(chosen.join(", ")),
                        Some(format!("{event_id}:{d}")),
                        key.clone(),
                        cx,
                    );
                })),
            );
        }
        let input = self.items.comment_inputs.get(&item.uid).cloned();
        let uid = item.uid.clone();
        replies = replies.child(
            div()
                .id(SharedString::from(format!(
                    "bot-item-type-answer-{event_id}-{d}"
                )))
                .debug_selector(move || format!("bot-item-type-answer-{event_id}-{d}"))
                .role(gpui::Role::Button)
                .tab_index(0)
                .focus_visible(|c| c.border_color(p.ring))
                .min_h(px(32.))
                .max_w_full()
                .rounded(px(16.))
                .border_1()
                .px(px(14.))
                .py(px(6.))
                .text_size(ui::TEXT_MD)
                .line_height(px(18.))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_1p5()
                .border_color(p.border)
                .text_color(p.muted_foreground)
                .hover(|c| c.bg(p.foreground.opacity(0.05)))
                .child(Icon::new(IconName::Pencil).size(px(12.)))
                .child(text::HM_TYPE_ANSWER.get())
                .on_click(cx.listener(move |this, _, window, cx| {
                    // ITEM-8: typing an answer brings a dismissed "Replying to" back.
                    this.items.reply_hidden.remove(&uid);
                    if let Some(input) = &input {
                        input.update(cx, |i, cx| i.focus(window, cx));
                    }
                    cx.notify();
                })),
        );
        if decision.multi {
            line = line.child(
                div()
                    .mt_1()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(bi::MULTI_HINT.get()),
            );
        }
        line = line.child(replies);
        line
    }

    /// Orca's `BotItemCommentBox`: "Replying to" while a question waits, attached files, the @
    /// mention list, then attach, the text, the item's ↑ ↓ and send in one row.
    fn render_comment_box(
        &mut self,
        bot: &BotConfig,
        item: &BotItem,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let input = self.items.comment_inputs.get(&item.uid).cloned();
        let uid = item.uid.clone();
        let waiting = waiting_question_with_skipped(item, &self.items.skipped_asks).cloned();
        let quote = waiting
            .as_ref()
            .filter(|w| self.items.reply_hidden.get(&uid) != Some(&w.id))
            .map(|w| {
                let key = (uid.clone(), w.id);
                let line = if w.decisions.len() > 1 {
                    super::home_item_parts::question_step_state(
                        item,
                        w,
                        self.items.ask_steps.get(&key),
                    )
                    .current
                } else {
                    0
                };
                w.decisions.get(line).map_or_else(
                    || super::home_item_parts::question_line(&w.text),
                    |d| super::home_item_parts::question_line(&d.question),
                )
            })
            .filter(|q| !q.is_empty());
        // ITEM-2: a NeedsYou item no structured question covers still waits on a reply.
        let needs_reply = needs_reply_without_ask(item, &self.items.skipped_asks);
        let hidden_ask = waiting
            .as_ref()
            .filter(|w| self.items.reply_hidden.get(&uid) == Some(&w.id))
            .map(|w| w.id);
        let placeholder = match &waiting {
            Some(_) if hidden_ask.is_some() => hm::ADD_COMMENT.get().to_owned(),
            Some(w) if w.decisions.iter().any(|d| !d.options.is_empty()) => {
                hm::REPLY_OR_PICK.get().to_owned()
            }
            Some(_) => hm::REPLY_TO.format(&[("name", &bot.name)]),
            None if needs_reply => hm::REPLY_TO.format(&[("name", &bot.name)]),
            None => hm::ADD_COMMENT.get().to_owned(),
        };
        let value = input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        if let Some(i) = &input
            && i.read(cx).presentation().placeholder().as_ref() != placeholder
        {
            i.update(cx, |s, cx| {
                s.set_placeholder(placeholder.clone(), window, cx);
            });
        }
        let mentions = super::home_item_parts::trailing_mention(&value)
            .map(str::to_owned)
            .map(|q| self.mention_matches(bot, &q, cx))
            .unwrap_or_default();
        let files = self
            .items
            .attachments
            .get(&uid)
            .cloned()
            .unwrap_or_default();
        let empty = value.trim().is_empty() && files.is_empty();
        let busy = self.items.busy;
        let replying = quote.is_some() || needs_reply;
        let pill = !replying
            && files.is_empty()
            && mentions.is_empty()
            && !value.contains('\n')
            && value.chars().count() < 48;
        let paste_uid = uid.clone();
        let paste_input = input.clone();
        let mut boxed = div()
            .debug_selector(|| "bot-item-comment-box".into())
            .flex_none()
            .mx_3()
            .mb_3()
            .mt_2()
            .flex()
            .flex_col()
            .when(pill, |d| d.rounded_full().px_2().py(px(5.)))
            .when(!pill, |d| d.rounded(ui::RADIUS_XL).p(px(6.)))
            .border_1()
            .border_color(p.chat_composer_border())
            .bg(p.chat_composer_surface())
            .capture_action(cx.listener(
                move |this, _: &gpui_component::input::Paste, window, cx| {
                    if paste_input
                        .as_ref()
                        .is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window))
                        && this.handle_item_comment_paste(&paste_uid, cx)
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                },
            ));
        if !mentions.is_empty() {
            let mut list = div()
                .debug_selector(|| "bot-item-mentions".into())
                .mb_1p5()
                .flex()
                .flex_col()
                .rounded(ui::RADIUS_SM)
                .border_1()
                .border_color(p.border)
                .bg(p.popover)
                .p_1();
            for (i, file) in mentions.into_iter().enumerate() {
                let (input, file_name) = (input.clone(), file.clone());
                list = list.child(
                    div()
                        .id(("bot-item-mention", i))
                        .debug_selector(move || format!("bot-item-mention-{i}"))
                        .h(px(28.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .rounded(ui::RADIUS_XS)
                        .cursor_pointer()
                        .text_size(ui::TEXT_SM)
                        .hover(|d| d.bg(p.accent))
                        .child(
                            Icon::new(IconName::File)
                                .size(px(14.))
                                .text_color(p.muted_foreground),
                        )
                        .child(div().min_w_0().truncate().child(file))
                        .on_click(move |_, window, cx| {
                            if let Some(input) = &input {
                                input.update(cx, |s, cx| {
                                    let text = s.value().to_string();
                                    let at = text.rfind('@').unwrap_or(text.len());
                                    s.set_value(
                                        format!(
                                            "{}@{file_name} ",
                                            text.get(..at).unwrap_or_default()
                                        ),
                                        window,
                                        cx,
                                    );
                                    s.focus(window, cx);
                                });
                            }
                        }),
                );
            }
            boxed = boxed.child(list);
        }
        if let (Some(q), Some(w)) = (quote, waiting.as_ref()) {
            let (hide_uid, hide_id) = (uid.clone(), w.id);
            let focus = input.clone();
            boxed = boxed.child(
                div()
                    .debug_selector(|| "bot-item-replying-to".into())
                    .mx_1()
                    .my_0p5()
                    .h(px(24.))
                    .max_w_full()
                    .min_w_0()
                    .self_start()
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded(ui::RADIUS_SM)
                    .bg(p.foreground.opacity(0.06))
                    .pr(px(3.))
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(
                        div()
                            .id("bot-item-replying-show")
                            .h_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pl(px(10.))
                            .pr_1()
                            .rounded(ui::RADIUS_SM)
                            .cursor_pointer()
                            .hover(|d| d.bg(p.foreground.opacity(0.06)))
                            .child(
                                div()
                                    .size(px(6.))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(p.agent_question),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_none()
                                            .child(format!("{} ", hm::REPLYING_TO.get())),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(p.foreground)
                                            .child(q),
                                    ),
                            )
                            .tooltip(|w, cx| {
                                ui::tooltip_view(
                                    "bot-item-show-question",
                                    hm::SHOW_QUESTION.get(),
                                    w,
                                    cx,
                                )
                            })
                            // "Show question" scrolls the ask (at Activity's end) into view, then
                            // returns to the box (ITEM-8).
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.items.item_scroll.scroll_to_bottom();
                                if let Some(i) = &focus {
                                    i.update(cx, |s, cx| s.focus(window, cx));
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-item-replying-hide")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).size(px(12.)))
                            .accessibility_label(hm::HIDE.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.items.reply_hidden.insert(hide_uid.clone(), hide_id);
                                cx.notify();
                            })),
                    ),
            );
        } else if hidden_ask.is_some() {
            // ITEM-8: a dismissed "Replying to" can come back without reopening the item.
            let (show_uid, focus) = (uid.clone(), input.clone());
            boxed = boxed.child(
                div()
                    .id("bot-item-reply-restore")
                    .debug_selector(|| "bot-item-reply-restore".into())
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .focus_visible(|d| d.border_1().border_color(p.ring))
                    .mx_1()
                    .my_0p5()
                    .h(px(24.))
                    .self_start()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px(px(10.))
                    .rounded(ui::RADIUS_SM)
                    .cursor_pointer()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .hover(|d| d.bg(p.foreground.opacity(0.06)).text_color(p.foreground))
                    .child(
                        div()
                            .size(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(p.agent_question),
                    )
                    .child(bi::REPLY_TO_QUESTION.get())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.items.reply_hidden.remove(&show_uid);
                        if let Some(i) = &focus {
                            i.update(cx, |s, cx| s.focus(window, cx));
                        }
                        cx.notify();
                    })),
            );
        }
        if !files.is_empty() {
            let mut row = div().mb_1p5().px_1().pt_2().flex().flex_wrap().gap_2();
            for (i, path) in files.iter().enumerate() {
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let remove_uid = uid.clone();
                let icon = if krill_ui::clipboard::is_image_path(path) {
                    Icon::default()
                        .data(ui::icons::IMAGE_SVG)
                        .size(px(ui::ICON_XS))
                        .text_color(p.muted_foreground)
                } else {
                    Icon::new(IconName::File)
                        .size(px(ui::ICON_XS))
                        .text_color(p.muted_foreground)
                };
                row = row.child(
                    div()
                        .debug_selector(move || format!("bot-item-attachment-{i}"))
                        .h(px(24.))
                        .max_w(px(200.))
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .pl_2()
                        .pr(px(2.))
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(p.border)
                        .text_size(ui::TEXT_XS)
                        .child(icon)
                        .child(div().min_w_0().truncate().child(name.clone()))
                        .child(
                            Button::new(("bot-item-attachment-remove", i))
                                .debug_selector(move || format!("bot-item-attachment-remove-{i}"))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).size(px(10.)))
                                .accessibility_label(SharedString::from(
                                    hm::REMOVE_ATTACHMENT.format(&[("name", &name)]),
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(list) = this.items.attachments.get_mut(&remove_uid)
                                        && i < list.len()
                                    {
                                        list.remove(i);
                                        if list.is_empty() {
                                            this.items.attachments.remove(&remove_uid);
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
            boxed = boxed.child(row);
        }
        let attach_uid = uid.clone();
        let field = input.map(|i| {
            div()
                .min_w_0()
                .flex_1()
                // Replying to a question, the text has its own row, four lines tall.
                .when(replying, |d| {
                    d.w_full().flex_basis(gpui::relative(1.)).min_h(px(80.))
                })
                .child(Textarea::new(&i).appearance(false))
        });
        let send_input = self.items.comment_inputs.get(&uid).cloned();
        let mut tools = div()
            .flex()
            .when(replying, |d| d.flex_wrap().items_end())
            .when(!replying, gpui::Styled::items_center)
            .gap_1();
        if replying {
            tools = tools.children(field).child(div().w_full());
        }
        if self.host.is_local() {
            tools = tools.child(
                Button::new("bot-item-attach")
                    .debug_selector(|| "bot-item-attach".into())
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::Plus)
                            .size(px(16.))
                            .text_color(p.muted_foreground),
                    )
                    .tooltip(hm::ATTACH.get())
                    .accessibility_label(hm::ATTACH.get())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        Self::pick_attachments(attach_uid.clone(), cx);
                    })),
            );
        }
        if !replying {
            // `field` moved into the row above only while replying.
            tools = tools.children(self.items.comment_inputs.get(&uid).cloned().map(|i| {
                div()
                    .min_w_0()
                    .flex_1()
                    .child(Textarea::new(&i).appearance(false))
            }));
        }
        let send_label = if busy {
            bi::SENDING.get()
        } else if replying || (waiting.is_some() && hidden_ask.is_none()) {
            bi::REPLY_BTN.get()
        } else {
            text::HM_COMMENT.get()
        };
        let inert = empty || busy;
        let send_btn = div()
            .id("bot-item-comment-send")
            .debug_selector(|| "bot-item-comment-send".into())
            .role(gpui::Role::Button)
            .tab_index(0)
            .focus_visible(|d| d.border_1().border_color(p.ring))
            .aria_label(send_label)
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(if inert {
                p.foreground.opacity(0.35)
            } else {
                p.foreground
            })
            .when(!inert, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(p.foreground.opacity(0.9)))
            })
            .child(
                Icon::new(if busy {
                    IconName::LoaderCircle
                } else {
                    IconName::ArrowUp
                })
                .size(px(15.))
                .text_color(p.background),
            )
            .tooltip(move |w, cx| ui::tooltip_view("bot-item-send-tip", send_label, w, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                if empty || this.items.busy {
                    return;
                }
                let Some(input) = send_input.clone() else {
                    return;
                };
                let body = input.read(cx).value().to_string();
                this.send_item_comment(uid.clone(), &body, Some(input), cx);
            }));
        tools = tools
            .child(self.render_stepper(replying, p, cx))
            .child(send_btn);
        boxed.child(tools)
    }

    /// Returns the open item's comment-box focus handle while it owns focus so the host Shell can
    /// route OS menu `Edit -> Paste` into the comment box instead of the main chat pane.
    #[must_use]
    pub fn focused_item_comment_handle(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<gpui::FocusHandle> {
        let uid = self.items.open_uid.as_ref()?;
        let input = self.items.comment_inputs.get(uid)?;
        let handle = input.read(cx).focus_handle(cx);
        handle.is_focused(window).then_some(handle)
    }

    /// Appends attachment paths to `uid`'s draft attachment list without duplicates.
    pub(super) fn attach_item_paths(
        &mut self,
        uid: &str,
        paths: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let list = self.items.attachments.entry(uid.to_owned()).or_default();
        let mut added = false;
        for path in paths {
            if !list.contains(&path) {
                list.push(path);
                added = true;
            }
        }
        if list.is_empty() {
            self.items.attachments.remove(uid);
        }
        if added {
            cx.notify();
        }
    }

    /// Intercepts `Cmd+V` / `Ctrl+V` paste in `BotItemCommentBox` when the clipboard carries an
    /// image or copied file path(s), leaving normal plain-text paste to the underlying `Textarea`.
    fn handle_item_comment_paste(&mut self, uid: &str, cx: &mut Context<Self>) -> bool {
        if !self.host.is_local() {
            return false;
        }
        let item = cx.read_from_clipboard();
        #[cfg(not(test))]
        let item = krill_ui::clipboard::augment_clipboard_item_from_pasteboard(item);
        let Some(item) = item else {
            return false;
        };
        match krill_ui::clipboard::classify_clipboard_attachment(&item) {
            krill_ui::clipboard::ClipboardAttachment::NotAttachment => false,
            krill_ui::clipboard::ClipboardAttachment::Ignored => true,
            krill_ui::clipboard::ClipboardAttachment::Paths(paths) => {
                self.attach_item_paths(uid, paths, cx);
                true
            }
            krill_ui::clipboard::ClipboardAttachment::Image(img) => {
                let uid_owned = uid.to_owned();
                let req_host = self.host.clone();
                let req_gen = self.items.rpc_gen;
                cx.spawn(async move |this, cx| {
                    let saved = cx
                        .background_executor()
                        .spawn(async move { krill_ui::clipboard::save_clipboard_image(&img) })
                        .await;
                    this.update(cx, |this, cx| {
                        if this.host != req_host
                            || !this.host.is_local()
                            || this.items.rpc_gen != req_gen
                        {
                            return;
                        }
                        if let Ok(path) = saved {
                            this.attach_item_paths(&uid_owned, vec![path], cx);
                        } else {
                            this.error =
                                Some(SharedString::from(hm::CLIPBOARD_IMAGE_SAVE_FAILED.get()));
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
                true
            }
        }
    }

    /// Picks files to attach to the comment (paths the bot reads on this computer).
    fn pick_attachments(uid: String, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(hm::ATTACH.get().into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await {
                this.update(cx, |this, cx| {
                    this.attach_item_paths(&uid, paths, cx);
                })
                .ok();
            }
        })
        .detach();
    }
}

/// A quick-reply chip shared by single, stepped and fallback questions (ITEM-11/20): a
/// focusable button (Enter / Space activate it), the recommended option filled with the same
/// trailing badge everywhere, a held or toggled pick tinted with a check, long labels wrapping
/// inside the chip, and dimmed while an answer is on its way.
pub(super) fn reply_chip(
    id: SharedString,
    label: String,
    recommended: bool,
    picked: bool,
    busy: bool,
    p: &ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    let selector = id.clone();
    let filled = recommended && !picked;
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .role(gpui::Role::Button)
        .tab_index(0)
        .focus_visible(|c| c.border_color(p.ring))
        .aria_label(SharedString::from(label.clone()))
        .min_h(px(32.))
        .max_w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1p5()
        .rounded(px(16.))
        .border_1()
        .px(px(14.))
        .py(px(6.))
        .text_size(ui::TEXT_MD)
        .line_height(px(18.))
        .when(picked, |c| {
            c.border_color(p.foreground.opacity(0.28))
                .bg(p.foreground.opacity(0.08))
                .text_color(p.foreground)
        })
        .when(filled, |c| {
            c.border_color(p.foreground)
                .bg(p.foreground)
                .text_color(p.background)
        })
        .when(!picked && !filled, |c| {
            c.border_color(p.border).text_color(p.foreground)
        })
        .when(busy, |c| c.opacity(0.5))
        .when(!busy, |c| {
            c.cursor_pointer().hover(move |c| {
                if filled {
                    c.bg(p.foreground.opacity(0.9))
                } else {
                    c.bg(p.foreground.opacity(0.05))
                }
            })
        })
        .when(picked, |c| {
            c.child(Icon::new(IconName::Check).size(px(12.)).flex_none())
        })
        .child(div().min_w_0().child(label))
        .when(recommended, |c| {
            c.child(
                div()
                    .flex_none()
                    .text_size(ui::TEXT_XS)
                    .opacity(0.7)
                    .child(text::HM_RECOMMENDED.get()),
            )
        })
}

/// "Send selected" after a multi-select question's toggled chips (ITEM-7).
pub(super) fn multi_send_chip(
    id: SharedString,
    can_send: bool,
    busy: bool,
    p: &ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    let selector = id.clone();
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .role(gpui::Role::Button)
        .tab_index(0)
        .focus_visible(|c| c.border_color(p.ring))
        .aria_label(bi::MULTI_SEND.get())
        .min_h(px(32.))
        .flex()
        .items_center()
        .gap_1p5()
        .rounded(px(16.))
        .border_1()
        .px(px(14.))
        .py(px(6.))
        .text_size(ui::TEXT_MD)
        .line_height(px(18.))
        .font_weight(FontWeight::MEDIUM)
        .border_color(p.foreground)
        .bg(p.foreground)
        .text_color(p.background)
        .when(!can_send, |c| c.opacity(0.4))
        .when(can_send, |c| {
            c.cursor_pointer()
                .hover(|c| c.bg(p.foreground.opacity(0.9)))
        })
        .child(Icon::new(IconName::Check).size(px(12.)))
        .child(if busy {
            bi::SENDING.get()
        } else {
            bi::MULTI_SEND.get()
        })
}

fn body_has_words(event: &BotItemEvent) -> bool {
    event.kind == BotItemEventKind::Commented && !event.text.trim().is_empty()
}

#[cfg(test)]
mod needs_you_fallback_tests {
    use krill_proto::bots::{
        BotId, BotItem, BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind,
        BotItemStatus,
    };

    use super::{
        FallbackChoice, ask_skipped_in_events, display_units, extract_fallback_choices,
        fallback_ask_event, needs_reply_without_ask, waiting_question,
    };

    fn bot() -> BotItemActor {
        BotItemActor::Bot {
            bot_id: BotId::new("bot-1").unwrap(),
            session_id: None,
        }
    }

    fn ev(
        id: u64,
        kind: BotItemEventKind,
        actor: BotItemActor,
        text: &str,
        at: u64,
    ) -> BotItemEvent {
        BotItemEvent {
            id,
            item_uid: "it".to_owned(),
            kind,
            actor,
            text: text.to_owned(),
            decisions: Vec::new(),
            created_at_ms: at,
        }
    }

    fn ask(id: u64, at: u64, options: &[&str]) -> BotItemEvent {
        let mut e = ev(id, BotItemEventKind::Commented, bot(), "Which way?", at);
        e.decisions = vec![BotItemDecision {
            question: "Ship now?".to_owned(),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            recommended: Some(0),
            multi: false,
        }];
        e
    }

    fn item(status: BotItemStatus, events: Vec<BotItemEvent>) -> BotItem {
        BotItem {
            uid: "it".to_owned(),
            number: 44,
            owner_bot_id: BotId::new("bot-1").unwrap(),
            title: "Release".to_owned(),
            description: None,
            done_means: None,
            status,
            close_note: None,
            links: Vec::new(),
            events,
            snoozed_until_ms: None,
            version: 1,
            last_activity_at_ms: 0,
            created_at_ms: 0,
            updated_at_ms: 0,
            closed_at_ms: None,
            waiting_reason: None,
            waiting_since_ms: None,
        }
    }

    fn labels(choices: &[FallbackChoice]) -> Vec<(&str, bool)> {
        choices
            .iter()
            .map(|c| (c.label.as_str(), c.recommended))
            .collect()
    }

    #[test]
    fn screenshot_44_inline_choices_parse_with_recommended_tag() {
        let text = "08:55 KST 재점검: GitHub Actions는 정상화됐으나 main(20c9c8f9) ci.yml 2건이 \
                    여전히 queued 고착. 오웬에게 (1, 추천) 새 SHA로 v0.4.26 즉시 출고 vs (2) GitHub \
                    큐 만료 대기 후 v0.4.25 게시 결정 요청.";
        let choices = extract_fallback_choices(text);
        assert_eq!(
            labels(&choices),
            vec![
                ("새 SHA로 v0.4.26 즉시 출고", true),
                ("GitHub 큐 만료 대기 후 v0.4.25 게시", false),
            ]
        );
        assert_eq!(choices[1].number, 2);
    }

    #[test]
    fn numbered_lines_parse_and_prose_does_not() {
        let text = "Pick one:\n1. Rebase onto dev (recommended)\n2) Merge main into the branch\n3. **Abort** the release\nThanks!";
        assert_eq!(
            labels(&extract_fallback_choices(text)),
            vec![
                ("Rebase onto dev", true),
                ("Merge main into the branch", false),
                ("Abort the release", false),
            ]
        );
        assert_eq!(
            labels(&extract_fallback_choices("(1) dev (2) main")),
            vec![("dev", false), ("main", false)]
        );
        // One option, out-of-order numbers, versions and plain prose are not choices.
        assert!(extract_fallback_choices("(1) only one thing").is_empty());
        assert!(extract_fallback_choices("(2) b then (1) a").is_empty());
        assert!(extract_fallback_choices("Bumped to v1.2.3 and 1.5 GB freed.").is_empty());
        assert!(extract_fallback_choices("Should I ship it now or wait?").is_empty());
        let six = "1. a\n2. b\n3. c\n4. d\n5. e\n6. f";
        assert_eq!(extract_fallback_choices(six).len(), 0);
    }

    #[test]
    fn fallback_applies_only_to_needs_you_without_structured_ask() {
        let skipped = std::collections::BTreeSet::new();
        let plain = item(
            BotItemStatus::NeedsYou,
            vec![
                ev(1, BotItemEventKind::Made, bot(), "made", 1),
                ev(2, BotItemEventKind::Commented, bot(), "(1) A vs (2) B?", 2),
                ev(3, BotItemEventKind::Status, bot(), "status -> needs_you", 3),
            ],
        );
        assert!(needs_reply_without_ask(&plain, &skipped));
        assert_eq!(fallback_ask_event(&plain, &skipped).map(|e| e.id), Some(2));

        let structured = item(
            BotItemStatus::NeedsYou,
            vec![
                ask(1, 1, &["now", "later"]),
                ev(2, BotItemEventKind::Status, bot(), "status -> needs_you", 1),
            ],
        );
        assert!(!needs_reply_without_ask(&structured, &skipped));
        assert!(fallback_ask_event(&structured, &skipped).is_none());

        let working = item(BotItemStatus::Working, plain.events.clone());
        assert!(!needs_reply_without_ask(&working, &skipped));
    }

    #[test]
    fn item_4_separate_status_write_keeps_the_prior_ask() {
        // The ask and `-> needs_you` came from two CLI calls, milliseconds apart.
        let it = item(
            BotItemStatus::NeedsYou,
            vec![
                ask(1, 1_000, &["now", "later"]),
                ev(
                    2,
                    BotItemEventKind::Status,
                    bot(),
                    "status -> needs_you",
                    1_007,
                ),
            ],
        );
        assert_eq!(waiting_question(&it).map(|e| e.id), Some(1));

        // A plain bot comment in between means the needs_you is about something else.
        let it = item(
            BotItemStatus::NeedsYou,
            vec![
                ask(1, 1_000, &["now", "later"]),
                ev(2, BotItemEventKind::Commented, bot(), "Also FYI", 1_005),
                ev(
                    3,
                    BotItemEventKind::Status,
                    bot(),
                    "status -> needs_you",
                    1_007,
                ),
            ],
        );
        assert!(waiting_question(&it).is_none());
    }

    #[test]
    fn item_7_bare_single_answer_settles_the_question() {
        let owner = BotItemActor::Owner { device: None };
        let it = item(
            BotItemStatus::Working,
            vec![
                ask(1, 1_000, &["now", "later"]),
                ev(
                    2,
                    BotItemEventKind::Status,
                    bot(),
                    "status -> needs_you",
                    1_000,
                ),
                ev(
                    3,
                    BotItemEventKind::Commented,
                    owner.clone(),
                    "Ship it tonight",
                    2_000,
                ),
                ev(
                    4,
                    BotItemEventKind::Status,
                    owner.clone(),
                    "status -> working",
                    2_000,
                ),
            ],
        );
        let answered = super::super::home_item_parts::answered_lines(&it, &it.events[0]);
        assert_eq!(answered, vec![Some("Ship it tonight".to_owned())]);
        assert!(waiting_question(&it).is_none());

        // A quick reply stored as the bare option also counts.
        let it = item(
            BotItemStatus::Working,
            vec![
                ask(1, 1_000, &["now", "later"]),
                ev(2, BotItemEventKind::Commented, owner, "later", 2_000),
            ],
        );
        let answered = super::super::home_item_parts::answered_lines(&it, &it.events[0]);
        assert_eq!(answered, vec![Some("later".to_owned())]);
    }

    #[test]
    fn item_9_skipped_remaining_status_closes_the_ask() {
        let owner = BotItemActor::Owner { device: None };
        let mut multi = ask(1, 1_000, &["a", "b"]);
        multi.decisions.push(BotItemDecision {
            question: "Second?".to_owned(),
            options: vec!["x".to_owned()],
            recommended: None,
            multi: false,
        });
        let it = item(
            BotItemStatus::Working,
            vec![
                multi,
                ev(
                    2,
                    BotItemEventKind::Commented,
                    owner.clone(),
                    "Ship now? → a",
                    2_000,
                ),
                ev(
                    3,
                    BotItemEventKind::Status,
                    owner,
                    "status -> working: skipped remaining",
                    2_000,
                ),
            ],
        );
        assert!(waiting_question(&it).is_none());
        assert!(ask_skipped_in_events(&it, 1));
    }

    #[test]
    fn c03_owner_actor_structured_and_prose_fallback_decisions_are_recognized() {
        let owner = BotItemActor::Owner { device: None };
        let skipped = std::collections::BTreeSet::new();

        // Owner-actor structured single/multi decision event must be returned by waiting_question.
        let mut owner_ask = ev(1, BotItemEventKind::Commented, owner.clone(), "Pick", 1_000);
        owner_ask.decisions = vec![
            BotItemDecision {
                question: "Deploy target?".to_owned(),
                options: vec!["Staging".to_owned(), "Prod".to_owned()],
                recommended: Some(0),
                multi: false,
            },
            BotItemDecision {
                question: "Notify channels?".to_owned(),
                options: vec!["Slack".to_owned(), "Email".to_owned()],
                recommended: None,
                multi: true,
            },
        ];
        let structured_owner = item(
            BotItemStatus::NeedsYou,
            vec![
                owner_ask,
                ev(
                    2,
                    BotItemEventKind::Status,
                    owner.clone(),
                    "status -> needs_you",
                    1_001,
                ),
            ],
        );
        assert_eq!(waiting_question(&structured_owner).map(|e| e.id), Some(1));
        assert_eq!(super::latest_ask_id(&structured_owner), Some(1));

        // Owner-actor prose fallback in Commented, Status, or Made events must be extracted.
        let prose_comment = item(
            BotItemStatus::NeedsYou,
            vec![
                ev(1, BotItemEventKind::Made, owner.clone(), "created", 1),
                ev(
                    2,
                    BotItemEventKind::Commented,
                    owner.clone(),
                    "Choose:\n1. Ship now (recommended)\n2. Wait for QA",
                    2,
                ),
                ev(
                    3,
                    BotItemEventKind::Status,
                    owner.clone(),
                    "status -> needs_you",
                    3,
                ),
            ],
        );
        let fb = fallback_ask_event(&prose_comment, &skipped).expect("owner prose comment");
        assert_eq!(fb.id, 2);
        assert_eq!(
            labels(&extract_fallback_choices(&fb.text)),
            vec![("Ship now", true), ("Wait for QA", false)]
        );

        let prose_made = item(
            BotItemStatus::NeedsYou,
            vec![ev(
                1,
                BotItemEventKind::Made,
                owner.clone(),
                "1. Option A\n2. Option B",
                1,
            )],
        );
        let fb_made = fallback_ask_event(&prose_made, &skipped).expect("owner prose made");
        assert_eq!(fb_made.id, 1);

        // Stale pre-answer choices before a status leaving NeedsYou must not leak into a later NeedsYou.
        let reopened = item(
            BotItemStatus::NeedsYou,
            vec![
                ev(
                    1,
                    BotItemEventKind::Commented,
                    owner.clone(),
                    "1. Old A\n2. Old B",
                    1,
                ),
                ev(
                    2,
                    BotItemEventKind::Status,
                    owner.clone(),
                    "status -> working",
                    2,
                ),
                ev(
                    3,
                    BotItemEventKind::Commented,
                    owner.clone(),
                    "Fresh plain question",
                    3,
                ),
                ev(
                    4,
                    BotItemEventKind::Status,
                    owner.clone(),
                    "status -> needs_you",
                    4,
                ),
            ],
        );
        let fb_reopened = fallback_ask_event(&reopened, &skipped).expect("fresh question");
        assert_eq!(fb_reopened.id, 3);

        // Owner CLI comment auto-flips NeedsYou -> Working before `update --status needs-you`:
        // when no newer comment was added after `-> working`, keep extracting the prose choices.
        let owner_bounced = item(
            BotItemStatus::NeedsYou,
            vec![
                ev(1, BotItemEventKind::Made, owner.clone(), "created", 1),
                ev(
                    2,
                    BotItemEventKind::Commented,
                    owner.clone(),
                    "진행 방식을 선택해주세요: (1, 추천) 점진적 롤아웃 vs (2) 일괄 전환",
                    2,
                ),
                ev(
                    3,
                    BotItemEventKind::Status,
                    owner.clone(),
                    "status -> working",
                    2,
                ),
                ev(4, BotItemEventKind::Status, owner, "status -> needs_you", 3),
            ],
        );
        let fb_bounced = fallback_ask_event(&owner_bounced, &skipped).expect("bounced prose");
        assert_eq!(fb_bounced.id, 2);
        assert_eq!(
            labels(&extract_fallback_choices(&fb_bounced.text)),
            vec![("점진적 롤아웃", true), ("일괄 전환", false)]
        );
    }

    #[test]
    fn item_14_cjk_counts_double_for_clamping() {
        assert_eq!(display_units("abc"), 3);
        assert_eq!(display_units("확인 필요"), 9);
        assert!(super::clamps(&"가".repeat(100)));
        assert!(!super::clamps(&"a".repeat(100)));
    }

    /// Records every item RPC the view sends; replies like krilld (answer -> Working).
    #[derive(Default)]
    struct Sent {
        answers: Vec<String>,
        comments: Vec<String>,
    }

    fn mount(
        start: BotItem,
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<super::View>,
        &mut gpui::VisualTestContext,
        std::sync::Arc<std::sync::Mutex<Sent>>,
    ) {
        use std::sync::{Arc, Mutex};

        use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};

        let bot_id = BotId::new("bot-1").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "Krill", "agy", 1_700_000_000_000).unwrap();
        let sent = Arc::new(Mutex::new(Sent::default()));
        let current = Arc::new(Mutex::new(start));
        let (sent_rpc, item_rpc) = (sent.clone(), current.clone());
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot.clone()])),
            BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(vec![
                item_rpc.lock().unwrap().clone(),
            ])),
            BotRpcRequest::AnswerBotItem {
                answer_text: Some(text),
                ..
            } => {
                sent_rpc.lock().unwrap().answers.push(text.clone());
                let mut it = item_rpc.lock().unwrap();
                it.status = BotItemStatus::Working;
                Ok(BotRpcResponse::Item(Box::new(it.clone())))
            }
            BotRpcRequest::AddItemComment { text, .. } => {
                sent_rpc.lock().unwrap().comments.push(text.clone());
                Ok(BotRpcResponse::Item(Box::new(
                    item_rpc.lock().unwrap().clone(),
                )))
            }
            BotRpcRequest::ListBotSessions { .. } => Ok(BotRpcResponse::BotSessions(vec![])),
            BotRpcRequest::ConnectorStatus { .. } => Ok(BotRpcResponse::ConnectorStatuses(vec![])),
            BotRpcRequest::ListAccessRequests { .. } => Ok(BotRpcResponse::AccessRequests(vec![])),
            BotRpcRequest::GetBotUpcoming { .. } => Ok(BotRpcResponse::Upcoming(
                krill_proto::bots::BotUpcoming::default(),
            )),
            BotRpcRequest::GetSoul { .. } | BotRpcRequest::GetMemory { .. } => {
                Ok(BotRpcResponse::Text(String::new()))
            }
            BotRpcRequest::ListMemoryTopics { .. } => Ok(BotRpcResponse::MemoryTopics(vec![])),
            BotRpcRequest::ListSuggestions { .. } => Ok(BotRpcResponse::Suggestions(vec![])),
            _ => Ok(BotRpcResponse::Ok),
        });
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) =
            cx.add_window_view(|_, cx| super::View::with_rpc(rpc, None, cx).into_panel());
        vcx.simulate_resize(gpui::size(gpui::px(420.), gpui::px(900.)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&bot_id, super::super::DetailTab::Items, cx);
                v.open_home_item("it".to_owned(), cx);
            });
        });
        vcx.run_until_parked();
        (view, vcx, sent)
    }

    /// The screenshot's #44: a `NeedsYou` item whose bot wrote `(1, 추천) … vs (2) …` in a plain
    /// comment gets a choice card, and a chip answers the item (waking the bot), never a comment.
    #[gpui::test]
    fn item_2_prose_choices_become_chips_that_answer(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;

        let start = item(
            BotItemStatus::NeedsYou,
            vec![ev(
                1,
                BotItemEventKind::Commented,
                bot(),
                "오웬에게 (1, 추천) 새 SHA로 v0.4.26 즉시 출고 vs (2) GitHub 큐 만료 대기 후 \
                 v0.4.25 게시 결정 요청.",
                1_000,
            )],
        );
        let (_view, vcx, sent) = mount(start, cx);
        assert!(vcx.debug_bounds("bot-item-fallback-card").is_some());
        assert!(vcx.debug_bounds("bot-item-fallback-choice-2").is_some());
        let chip = vcx
            .debug_bounds("bot-item-fallback-choice-1")
            .expect("first choice chip");
        vcx.simulate_click(chip.center(), Modifiers::default());
        vcx.run_until_parked();
        let sent = sent.lock().unwrap();
        assert!(
            sent.comments.is_empty(),
            "a choice must not be a plain comment"
        );
        assert_eq!(sent.answers.len(), 1);
        assert!(sent.answers[0].contains("새 SHA로 v0.4.26 즉시 출고"));
        // Answered: the item moved to Working, so the card is gone.
        drop(sent);
        assert!(vcx.debug_bounds("bot-item-fallback-card").is_none());
    }

    /// ITEM-2: a free-form reply from the box on a decision-less `NeedsYou` item answers it.
    #[gpui::test]
    fn item_2_box_reply_answers_a_freeform_needs_you(cx: &mut gpui::TestAppContext) {
        let start = item(
            BotItemStatus::NeedsYou,
            vec![ev(
                1,
                BotItemEventKind::Commented,
                bot(),
                "Should I ship it now or wait for the queue?",
                1_000,
            )],
        );
        let (view, vcx, sent) = mount(start, cx);
        assert!(vcx.debug_bounds("bot-item-fallback-proceed").is_some());
        assert!(vcx.debug_bounds("bot-item-fallback-choice-1").is_none());
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.send_item_comment("it".to_owned(), "Wait for the queue", None, cx);
            });
        });
        vcx.run_until_parked();
        let sent = sent.lock().unwrap();
        assert_eq!(sent.answers, vec!["Wait for the queue"]);
        assert!(sent.comments.is_empty());
    }

    /// ITEM-7: a multi-select question toggles chips, then sends the picks as one answer.
    #[gpui::test]
    fn item_7_multi_select_sends_the_toggled_picks(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;

        let mut multi = ask(1, 1_000, &["Slack", "Email", "Changelog"]);
        multi.decisions[0].multi = true;
        let (_view, vcx, sent) = mount(item(BotItemStatus::NeedsYou, vec![multi]), cx);
        for selector in ["bot-item-reply-1-0-0", "bot-item-reply-1-0-2"] {
            let chip = vcx.debug_bounds(selector).expect("option chip");
            vcx.simulate_click(chip.center(), Modifiers::default());
            vcx.run_until_parked();
        }
        assert!(
            sent.lock().unwrap().answers.is_empty(),
            "toggling holds picks"
        );
        let send = vcx
            .debug_bounds("bot-item-multi-send-1-0")
            .expect("send selection");
        vcx.simulate_click(send.center(), Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(sent.lock().unwrap().answers, vec!["Slack, Changelog"]);
    }

    /// ITEM-7: a multi-select line inside a several-question ask toggles picks, and "Send
    /// selection" holds them as that line's answer (sending once every line has one).
    #[gpui::test]
    fn item_7_multi_select_step_line_holds_the_picks(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;

        let mut several = ask(1, 1_000, &["a", "b"]);
        several.decisions.push(BotItemDecision {
            question: "Notify?".to_owned(),
            options: vec!["Slack".to_owned(), "Email".to_owned(), "None".to_owned()],
            recommended: None,
            multi: true,
        });
        let (_view, vcx, sent) = mount(item(BotItemStatus::NeedsYou, vec![several]), cx);
        let click = |vcx: &mut gpui::VisualTestContext, selector: &'static str| {
            let at = vcx.debug_bounds(selector).expect(selector);
            vcx.simulate_click(at.center(), Modifiers::default());
            vcx.run_until_parked();
        };
        click(vcx, "bot-item-step-reply-0-0");
        click(vcx, "bot-item-step-reply-1-0");
        click(vcx, "bot-item-step-reply-1-1");
        assert!(
            sent.lock().unwrap().answers.is_empty(),
            "toggling holds picks"
        );
        click(vcx, "bot-item-step-multi-send-1-1");
        assert_eq!(
            sent.lock().unwrap().answers,
            vec!["Ship now? → a\nNotify? → Slack, Email"]
        );
    }
}
