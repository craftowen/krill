// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! The sidebar Bots section's pure parts, as Orca's `shared/bots` has them: "Bot options"
//! (sort and hide), the search's matching and marks, and which line a bot row says.

pub use krill_ui::bot_types::{BotSidebarSort, BotSidebarView};

/// What `arrange` reads of each bot.
#[derive(Debug, Clone, Copy)]
pub struct ArrangeFacts<'a> {
    pub name: &'a str,
    pub paused: bool,
    /// It or one of its workers waits on the owner.
    pub needs_you: bool,
    /// Its newest activity (or when it was made), ms.
    pub activity_at: u64,
    /// Excluded by the explicit bot selection filter.
    pub excluded: bool,
}

/// Orca `arrangeBotSidebarEntries`: the indexes of the bots to list, in the options' order.
/// Bots come in saved (Manual) order, which breaks ties.
#[must_use]
pub fn arrange(bots: &[ArrangeFacts<'_>], view: &BotSidebarView) -> Vec<usize> {
    let mut shown: Vec<usize> = (0..bots.len())
        .filter(|&i| !(bots[i].excluded || view.hide_paused && bots[i].paused))
        .collect();
    match view.sort {
        BotSidebarSort::Manual => {}
        BotSidebarSort::Name => shown.sort_by_cached_key(|&i| bots[i].name.to_lowercase()),
        BotSidebarSort::Recent => shown.sort_by_key(|&i| std::cmp::Reverse(bots[i].activity_at)),
        BotSidebarSort::Smart => shown.sort_by_key(|&i| {
            (
                std::cmp::Reverse(bots[i].needs_you),
                std::cmp::Reverse(bots[i].activity_at),
            )
        }),
    }
    shown
}

/// One interleaved sidebar entry under the Bots section (`SidebarBotsSection`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarEntry {
    Bot(usize),
    Group(usize),
}

/// Arrange combined bot + group rows in Manual/Smart/Recent/Name order.
#[must_use]
pub fn arrange_entries(
    bots: &[ArrangeFacts<'_>],
    groups: &[ArrangeFacts<'_>],
    view: &BotSidebarView,
) -> Vec<SidebarEntry> {
    let mut entries: Vec<(SidebarEntry, &ArrangeFacts<'_>)> = bots
        .iter()
        .enumerate()
        .filter(|(_, f)| !(f.excluded || view.hide_paused && f.paused))
        .map(|(i, f)| (SidebarEntry::Bot(i), f))
        .chain(
            groups
                .iter()
                .enumerate()
                .filter(|(_, f)| !(f.excluded || view.hide_paused && f.paused))
                .map(|(i, f)| (SidebarEntry::Group(i), f)),
        )
        .collect();

    match view.sort {
        BotSidebarSort::Manual => {}
        BotSidebarSort::Name => entries.sort_by_cached_key(|(_, f)| f.name.to_lowercase()),
        BotSidebarSort::Recent => entries.sort_by_key(|(_, f)| std::cmp::Reverse(f.activity_at)),
        BotSidebarSort::Smart => entries.sort_by_key(|(_, f)| {
            (
                std::cmp::Reverse(f.needs_you),
                std::cmp::Reverse(f.activity_at),
            )
        }),
    }
    entries.into_iter().map(|(entry, _)| entry).collect()
}

/// Arrange facts plus rollup metrics for a bot or group inside folder grouping.
#[derive(Debug, Clone, Copy)]
pub struct FolderArrangeItem<'a> {
    pub facts: ArrangeFacts<'a>,
    pub attention: usize,
    pub working: usize,
    pub unread: bool,
}

/// One folder definition resolved to index lists inside the caller's bot/group slices.
#[derive(Debug, Clone)]
pub struct ArrangeFolder<'a> {
    /// Persistence key (`"<host_key>:<folder_id>"`) matching `view.collapsed_folders`.
    pub key: &'a str,
    pub bot_indices: Vec<usize>,
    pub group_indices: Vec<usize>,
}

/// One arranged folder section with filtered/sorted members and rolled-up counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrangedFolder {
    pub index: usize,
    pub entries: Vec<SidebarEntry>,
    pub attention_count: usize,
    pub working_count: usize,
    pub unread: bool,
    pub visible_count: usize,
    pub collapsed: bool,
}

/// Output of [`arrange_with_folders`]: folder sections above unfoldered root entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrangedSidebar {
    pub folders: Vec<ArrangedFolder>,
    pub unfoldered: Vec<SidebarEntry>,
}

fn sort_sidebar_entries(
    entries: &mut Vec<(SidebarEntry, &ArrangeFacts<'_>)>,
    sort: BotSidebarSort,
) {
    match sort {
        BotSidebarSort::Manual => {}
        BotSidebarSort::Name => entries.sort_by_cached_key(|(_, f)| f.name.to_lowercase()),
        BotSidebarSort::Recent => entries.sort_by_key(|(_, f)| std::cmp::Reverse(f.activity_at)),
        BotSidebarSort::Smart => entries.sort_by_key(|(_, f)| {
            (
                std::cmp::Reverse(f.needs_you),
                std::cmp::Reverse(f.activity_at),
            )
        }),
    }
}

/// Groups bots and groups into folders while preserving `ArrangeFacts` filtering and
/// `BotSidebarSort` ordering inside each folder and among unfoldered root entries.
///
/// When `query` is non-empty, returns flat matching/visible order in `unfoldered` (with no
/// folder sections) so folded bots remain immediately discoverable during search.
#[must_use]
pub fn arrange_with_folders(
    bots: &[FolderArrangeItem<'_>],
    groups: &[FolderArrangeItem<'_>],
    folders: &[ArrangeFolder<'_>],
    view: &BotSidebarView,
) -> ArrangedSidebar {
    let mut claimed_bots = vec![false; bots.len()];
    let mut claimed_groups = vec![false; groups.len()];
    let is_visible = |f: &ArrangeFacts<'_>| !(f.excluded || view.hide_paused && f.paused);
    let mut arranged_folders = Vec::with_capacity(folders.len());

    for (index, folder) in folders.iter().enumerate() {
        let mut entries: Vec<(SidebarEntry, &ArrangeFacts<'_>)> = Vec::new();
        let mut attention_count = 0usize;
        let mut working_count = 0usize;
        let mut unread = false;

        for &bot_idx in &folder.bot_indices {
            if let Some(item) = bots.get(bot_idx)
                && !claimed_bots[bot_idx]
            {
                claimed_bots[bot_idx] = true;
                if is_visible(&item.facts) {
                    attention_count = attention_count.saturating_add(if item.attention > 0 {
                        item.attention
                    } else {
                        usize::from(item.facts.needs_you)
                    });
                    working_count = working_count.saturating_add(item.working);
                    unread |= item.unread;
                    entries.push((SidebarEntry::Bot(bot_idx), &item.facts));
                }
            }
        }
        for &group_idx in &folder.group_indices {
            if let Some(item) = groups.get(group_idx)
                && !claimed_groups[group_idx]
            {
                claimed_groups[group_idx] = true;
                if is_visible(&item.facts) {
                    attention_count = attention_count.saturating_add(if item.attention > 0 {
                        item.attention
                    } else {
                        usize::from(item.facts.needs_you)
                    });
                    working_count = working_count.saturating_add(item.working);
                    unread |= item.unread;
                    entries.push((SidebarEntry::Group(group_idx), &item.facts));
                }
            }
        }
        sort_sidebar_entries(&mut entries, view.sort);
        let entries: Vec<SidebarEntry> = entries.into_iter().map(|(e, _)| e).collect();
        let visible_count = entries.len();
        arranged_folders.push(ArrangedFolder {
            index,
            entries,
            attention_count,
            working_count,
            unread,
            visible_count,
            collapsed: view.collapsed_folders.contains(folder.key),
        });
    }

    let mut unfoldered: Vec<(SidebarEntry, &ArrangeFacts<'_>)> = bots
        .iter()
        .enumerate()
        .filter(|(i, item)| !claimed_bots[*i] && is_visible(&item.facts))
        .map(|(i, item)| (SidebarEntry::Bot(i), &item.facts))
        .chain(
            groups
                .iter()
                .enumerate()
                .filter(|(i, item)| !claimed_groups[*i] && is_visible(&item.facts))
                .map(|(i, item)| (SidebarEntry::Group(i), &item.facts)),
        )
        .collect();
    sort_sidebar_entries(&mut unfoldered, view.sort);

    ArrangedSidebar {
        folders: arranged_folders,
        unfoldered: unfoldered.into_iter().map(|(e, _)| e).collect(),
    }
}

/// Flattens an [`ArrangedSidebar`] into root order or returns a flat search list when `query` is
/// non-empty so folded bots and groups are always discoverable.
#[must_use]
pub fn arrange_with_folders_for_query(
    bots: &[FolderArrangeItem<'_>],
    groups: &[FolderArrangeItem<'_>],
    folders: &[ArrangeFolder<'_>],
    view: &BotSidebarView,
    query: &str,
) -> ArrangedSidebar {
    if !query.trim().is_empty() {
        let bot_facts: Vec<ArrangeFacts<'_>> = bots.iter().map(|b| b.facts).collect();
        let group_facts: Vec<ArrangeFacts<'_>> = groups.iter().map(|g| g.facts).collect();
        return ArrangedSidebar {
            folders: Vec::new(),
            unfoldered: arrange_entries(&bot_facts, &group_facts, view),
        };
    }
    arrange_with_folders(bots, groups, folders, view)
}

/// A marked span, in byte offsets of the searched text.
pub type SearchRange = std::ops::Range<usize>;

/// Orca `matchBotSearchText`: the whole query as a substring, else every query word starting
/// a word of the text, in any order. Case-insensitive; `None` when it doesn't match.
// ponytail: lowercases only (no accent folding); add NFD folding if accented names matter.
#[must_use]
pub fn match_text(text: &str, query: &str) -> Option<Vec<SearchRange>> {
    let phrase = query.trim().to_lowercase();
    if phrase.is_empty() {
        return None;
    }
    // Lowercased text with each char's byte span in the original.
    let mut folded = String::new();
    let mut spans: Vec<SearchRange> = Vec::new();
    for (at, ch) in text.char_indices() {
        for low in ch.to_lowercase() {
            for _ in 0..low.len_utf8() {
                spans.push(at..at + ch.len_utf8());
            }
            folded.push(low);
        }
    }
    let source = |start: usize, end: usize| spans[start].start..spans[end - 1].end;
    if let Some(at) = folded.find(&phrase) {
        return Some(vec![source(at, at + phrase.len())]);
    }
    let tokens: Vec<&str> = phrase.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let mut word_starts: Vec<usize> = Vec::new();
    let mut prev_word = false;
    for (at, ch) in folded.char_indices() {
        let word = ch.is_alphanumeric();
        if word && !prev_word {
            word_starts.push(at);
        }
        prev_word = word;
    }
    let mut ranges = Vec::new();
    for token in tokens {
        let start = *word_starts.iter().find(|&&start| {
            folded
                .get(start..)
                .is_some_and(|rest| rest.starts_with(token))
        })?;
        ranges.push(source(start, start + token.len()));
    }
    Some(merge_ranges(ranges))
}

/// Sorted, with overlapping or touching ranges joined.
#[must_use]
pub fn merge_ranges(mut ranges: Vec<SearchRange>) -> Vec<SearchRange> {
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<SearchRange> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Orca `botPurposeSnippet`: a purpose whose first match is past 24 characters starts at the
/// word before it, after an "…".
#[must_use]
pub fn purpose_snippet(text: &str, ranges: &[SearchRange]) -> (String, Vec<SearchRange>) {
    const LEAD: usize = 24;
    let Some(first) = ranges.first() else {
        return (text.to_owned(), Vec::new());
    };
    let before = text.get(..first.start).unwrap_or_default();
    if before.chars().count() <= LEAD {
        return (text.to_owned(), ranges.to_vec());
    }
    let from = before
        .char_indices()
        .rev()
        .nth(LEAD - 1)
        .map_or(0, |(at, _)| at);
    let cut = before
        .get(from..)
        .and_then(|lead| lead.find(' '))
        .map_or(from, |space| from + space + 1);
    let ellipsis = "…".len();
    (
        format!("…{}", text.get(cut..).unwrap_or_default()),
        ranges
            .iter()
            .map(|r| r.start - cut + ellipsis..r.end - cut + ellipsis)
            .collect(),
    )
}

/// One search result: marks in the name, the purpose that matched, or a chat title/body hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub index: usize,
    pub name_ranges: Vec<SearchRange>,
    pub purpose: Option<(String, Vec<SearchRange>)>,
    /// Matched chat title or latest message snippet (title, snippet, marked ranges in snippet).
    pub chat_hit: Option<(String, String, Vec<SearchRange>)>,
}

/// Orca `createBotSidebarSearchIndex`: name matches, then purpose-only matches, each in the
/// list's order; and how many hidden paused bots match by name.
#[must_use]
pub fn search(
    shown: &[(&str, &str)],
    hidden_paused: &[&str],
    query: &str,
) -> (Vec<SearchMatch>, usize) {
    let candidates: Vec<SearchCandidate<'_>> = shown
        .iter()
        .map(|&(name, purpose)| SearchCandidate {
            name,
            purpose,
            chats: Vec::new(),
        })
        .collect();
    search_with_chats(&candidates, hidden_paused, query)
}

/// One bot candidate for sidebar search, including its live chat titles and latest status text.
#[derive(Debug, Clone)]
pub struct SearchCandidate<'a> {
    pub name: &'a str,
    pub purpose: &'a str,
    /// `(chat_title, latest_status_or_body)` pairs for this bot's chats.
    pub chats: Vec<(&'a str, Option<&'a str>)>,
}

/// Searches bot names, `SOUL.md`/purpose descriptions, and chat titles/bodies in Orca priority order.
#[must_use]
pub fn search_with_chats(
    shown: &[SearchCandidate<'_>],
    hidden_paused: &[&str],
    query: &str,
) -> (Vec<SearchMatch>, usize) {
    let mut by_name = Vec::new();
    let mut by_purpose = Vec::new();
    let mut by_chat = Vec::new();
    for (index, bot) in shown.iter().enumerate() {
        if let Some(name_ranges) = match_text(bot.name, query) {
            by_name.push(SearchMatch {
                index,
                name_ranges,
                purpose: None,
                chat_hit: None,
            });
        } else if let Some(ranges) = match_text(bot.purpose, query) {
            by_purpose.push(SearchMatch {
                index,
                name_ranges: Vec::new(),
                purpose: Some(purpose_snippet(bot.purpose, &ranges)),
                chat_hit: None,
            });
        } else {
            let mut hit = None;
            for &(chat_title, body) in &bot.chats {
                if let Some(ranges) = match_text(chat_title, query) {
                    hit = Some((chat_title.to_owned(), chat_title.to_owned(), ranges));
                    break;
                }
                if let Some(body) = body
                    && let Some(ranges) = match_text(body, query)
                {
                    let (snippet, snippet_ranges) = purpose_snippet(body, &ranges);
                    hit = Some((chat_title.to_owned(), snippet, snippet_ranges));
                    break;
                }
            }
            if let Some(chat_hit) = hit {
                by_chat.push(SearchMatch {
                    index,
                    name_ranges: Vec::new(),
                    purpose: None,
                    chat_hit: Some(chat_hit),
                });
            }
        }
    }
    let hidden = hidden_paused
        .iter()
        .filter(|name| match_text(name, query).is_some())
        .count();
    by_name.extend(by_purpose);
    by_name.extend(by_chat);
    (by_name, hidden)
}

/// Collapsed Bots section preview signal priority (Orca `bot-collapsed-preview.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PreviewSignal {
    Attention = 0,
    Unread = 1,
    Working = 2,
}

impl PreviewSignal {
    #[must_use]
    pub const fn from_flags(needs_you: bool, unread: bool, working: bool) -> Option<Self> {
        if needs_you {
            Some(Self::Attention)
        } else if unread {
            Some(Self::Unread)
        } else if working {
            Some(Self::Working)
        } else {
            None
        }
    }

    /// Sort key matching Orca `PRIORITY = { attention: 0, unread: 1, working: 2 }`.
    #[must_use]
    pub const fn rank(signal: Option<Self>) -> u8 {
        match signal {
            Some(Self::Attention) => 0,
            Some(Self::Unread) => 1,
            Some(Self::Working) => 2,
            None => 3,
        }
    }
}

/// Geometry of Orca's virtualized collapsed preview track (`use-bot-preview-scroll.ts`, `#47622`, `#47884`).
pub const PREVIEW_FACE_SIZE: f32 = 20.;
pub const PREVIEW_FACE_GAP: f32 = 4.;
pub const PREVIEW_FACE_STEP: f32 = PREVIEW_FACE_SIZE + PREVIEW_FACE_GAP;
pub const PREVIEW_TRACK_INSET: f32 = 4.;
pub const PREVIEW_TRACK_HEIGHT: f32 = PREVIEW_FACE_SIZE + PREVIEW_TRACK_INSET * 2.;

/// Visible slice of collapsed bot faces and left/right overflow counts (`#47622`, `#47884`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollapsedTrackWindow {
    pub offset: usize,
    pub max_offset: usize,
    pub overflow: bool,
    /// Number of bots hidden off the left edge (drives left `BotPreviewEdge`).
    pub before: usize,
    /// Number of bots hidden off the right edge (drives right `BotPreviewEdge`).
    pub after: usize,
    /// First rendered index (may include 1 clipped edge-peek avatar on the left).
    pub first_visible: usize,
    /// Exclusive end rendered index (may include 1 clipped edge-peek avatar on the right).
    pub end_visible: usize,
    /// First fully-unclipped index (eligible to draw `BotPreviewPip`).
    pub first_full: usize,
    /// Exclusive end fully-unclipped index (eligible to draw `BotPreviewPip`).
    pub end_full: usize,
    /// Paging step when clicking a left/right `BotPreviewEdge` control.
    pub page_step: usize,
}

/// Strips block markers and simple inline markdown for `BotHoverLatestLine` (Orca `BotRowActivityLine.tsx`).
#[must_use]
pub fn strip_inline_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (line_idx, raw_line) in input.lines().enumerate() {
        if line_idx > 0 {
            out.push(' ');
        }
        let mut line = raw_line.trim_start();
        // Strip leading heading / quote / bullet markers.
        if let Some(rest) = line.strip_prefix('#') {
            line = rest.trim_start_matches('#').trim_start();
        } else if let Some(rest) = line.strip_prefix("> ") {
            line = rest;
        } else if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "))
        {
            line = rest;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            // Markdown link `[label](url)` -> `label`.
            if chars[i] == '['
                && let Some(close_bracket) = chars[i + 1..].iter().position(|&c| c == ']')
            {
                let cb = i + 1 + close_bracket;
                if cb + 1 < chars.len()
                    && chars[cb + 1] == '('
                    && let Some(close_paren) = chars[cb + 2..].iter().position(|&c| c == ')')
                {
                    for &c in &chars[i + 1..cb] {
                        out.push(c);
                    }
                    i = cb + 2 + close_paren + 1;
                    continue;
                }
            }
            if matches!(chars[i], '`' | '*' | '~') {
                i += 1;
                continue;
            }
            out.push(chars[i]);
            i += 1;
        }
    }
    out.trim().to_owned()
}

/// Where a turn is: `None` for Home Chat, else a side chat's or thread's title.
pub type RowPlace = Option<String>;

/// Orca `BotRowLine`: a bot row's second line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowLine {
    Paused,
    /// A turn is under way and the agent has said nothing of its own yet.
    Replying(RowPlace),
    /// What the agent last said, and when (ms).
    Activity {
        place: RowPlace,
        text: String,
        at: Option<u64>,
    },
    /// Its chats are quiet; this many items, workers and runs wait on the owner.
    NeedYouElsewhere(usize),
    /// Its chats are quiet; this many workers are working.
    WorkingElsewhere(usize),
}

/// One of the bot's own chats, as the line reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineChat {
    pub place: RowPlace,
    pub working: bool,
    pub needs_you: bool,
    /// The agent's own words (its terminal title), if any.
    pub status: Option<String>,
    pub updated_at: u64,
}

/// Orca `selectBotRowLine`: paused; else a chat asking the owner; else what else needs them;
/// else a working chat; else other work; else the newest thing a chat said.
#[must_use]
pub fn select_line(
    paused: bool,
    chats: &[LineChat],
    need_you_elsewhere: usize,
    working_elsewhere: usize,
) -> Option<RowLine> {
    if paused {
        return Some(RowLine::Paused);
    }
    // Home Chat first in `chats`, so it wins a tie.
    let newest = |only: &dyn Fn(&LineChat) -> bool| {
        chats.iter().filter(|c| only(c)).reduce(|best, c| {
            if c.updated_at > best.updated_at {
                c
            } else {
                best
            }
        })
    };
    let say = |c: &LineChat| match &c.status {
        Some(text) => RowLine::Activity {
            place: c.place.clone(),
            text: text.clone(),
            at: (c.updated_at > 0).then_some(c.updated_at),
        },
        None => RowLine::Replying(c.place.clone()),
    };
    if let Some(asking) = newest(&|c| c.needs_you) {
        return Some(say(asking));
    }
    if need_you_elsewhere > 0 {
        return Some(RowLine::NeedYouElsewhere(need_you_elsewhere));
    }
    if let Some(working) = newest(&|c| c.working) {
        return Some(say(working));
    }
    if working_elsewhere > 0 {
        return Some(RowLine::WorkingElsewhere(working_elsewhere));
    }
    newest(&|c| c.status.is_some()).map(say)
}

/// Visual status classification for a bot session row in sidebar & Bots modal (`v0.5.20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotSessionStatusBadge {
    Working,
    Ready,
    Live,
    Stopped,
}

/// Classifies a [`krill_proto::bots::BotSessionSummary`] for sidebar/panel display, treating
/// `AtRest` (`pid == 0`) sessions as [`BotSessionStatusBadge::Ready`] rather than stopped.
#[must_use]
pub fn classify_bot_session_status(
    session: &krill_proto::bots::BotSessionSummary,
) -> BotSessionStatusBadge {
    if !super::rpc::is_ready_bot_session(session, None) {
        BotSessionStatusBadge::Stopped
    } else if session.working {
        BotSessionStatusBadge::Working
    } else if super::rpc::is_at_rest_bot_session(session, None) {
        BotSessionStatusBadge::Ready
    } else {
        BotSessionStatusBadge::Live
    }
}

/// Returns a display-ready target agent label when a mid-turn provider switch is staged.
#[must_use]
pub fn staged_switch_agent_label(staged_agent_id: Option<&str>) -> Option<String> {
    let trimmed = staged_agent_id?.trim();
    (!trimmed.is_empty()).then(|| super::rpc::runtime_display_label(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(name: &str, paused: bool, needs_you: bool, at: u64) -> ArrangeFacts<'_> {
        ArrangeFacts {
            name,
            paused,
            needs_you,
            activity_at: at,
            excluded: false,
        }
    }

    #[test]
    fn arrange_sorts_and_hides_like_orca() {
        let bots = [
            facts("beta", false, false, 30),
            facts("Alpha", true, false, 10),
            facts("gamma", false, true, 20),
        ];
        let mut view = BotSidebarView::default();
        assert_eq!(arrange(&bots, &view), [0, 1, 2]);
        view.sort = BotSidebarSort::Name;
        assert_eq!(arrange(&bots, &view), [1, 0, 2]);
        view.sort = BotSidebarSort::Recent;
        assert_eq!(arrange(&bots, &view), [0, 2, 1]);
        view.sort = BotSidebarSort::Smart;
        assert_eq!(arrange(&bots, &view), [2, 0, 1]);
        view.hide_paused = true;
        assert_eq!(arrange(&bots, &view), [2, 0]);
        assert_eq!(view.active_filters(), 1);
    }

    #[test]
    fn bot_selection_filter_tracks_host_and_id_and_counts_active_filter() {
        let mut view = BotSidebarView::default();
        assert!(!view.has_bot_filter());
        assert_eq!(view.active_filters(), 0);
        assert!(view.contains_bot("local", "bot-1"));
        assert!(view.contains_bot("remote-a", "bot-1"));

        view.toggle_bot("local", "bot-1");
        assert!(view.has_bot_filter());
        assert_eq!(view.active_filters(), 1);
        assert!(view.is_bot_selected("local", "bot-1"));
        assert!(!view.is_bot_selected("remote-a", "bot-1"));
        assert!(view.contains_bot("local", "bot-1"));
        assert!(!view.contains_bot("remote-a", "bot-1"));

        view.toggle_bot("remote-a", "bot-1");
        assert_eq!(view.active_filters(), 1);
        assert!(view.contains_bot("local", "bot-1"));
        assert!(view.contains_bot("remote-a", "bot-1"));

        let mut bots = [
            facts("local-bot", false, false, 20),
            facts("remote-bot", false, false, 10),
        ];
        bots[1].excluded = true;
        assert_eq!(arrange(&bots, &view), [0]);

        view.clear_selected_bots();
        assert!(!view.has_bot_filter());
        assert_eq!(view.active_filters(), 0);
        assert!(view.contains_bot("remote-a", "bot-1"));
    }

    #[test]
    fn search_matches_phrase_then_word_prefixes() {
        assert_eq!(
            match_text("Release Bot", "ease"),
            Some(std::iter::once(3..7).collect())
        );
        assert_eq!(
            match_text("Eng - Reviewer", "rev eng"),
            Some(vec![0..3, 6..9])
        );
        assert_eq!(match_text("Eng - Reviewer", "view eng"), None);
        assert_eq!(
            match_text("쇼핑봇", "핑"),
            Some(std::iter::once(3..6).collect())
        );
        let (matches, hidden) = search(
            &[("Shop", "finds prices"), ("Price watcher", "")],
            &["Price paused"],
            "price",
        );
        assert_eq!(matches[0].index, 1, "name matches come first");
        assert_eq!(matches[1].index, 0);
        assert_eq!(
            matches[1].purpose.as_ref().unwrap().1,
            std::iter::once(6..11).collect::<Vec<_>>()
        );
        assert_eq!(hidden, 1);
    }

    #[test]
    fn purpose_snippet_starts_near_the_first_match() {
        let text = "Watches the shop every morning and reports prices";
        let ranges = match_text(text, "prices").unwrap();
        let (snippet, marked) = purpose_snippet(text, &ranges);
        assert!(snippet.starts_with('…'));
        assert_eq!(snippet.get(marked[0].clone()), Some("prices"));
    }

    fn chat(
        place: Option<&str>,
        working: bool,
        needs: bool,
        status: Option<&str>,
        at: u64,
    ) -> LineChat {
        LineChat {
            place: place.map(str::to_owned),
            working,
            needs_you: needs,
            status: status.map(str::to_owned),
            updated_at: at,
        }
    }

    #[test]
    fn row_line_picks_like_orca() {
        assert_eq!(select_line(true, &[], 3, 0), Some(RowLine::Paused));
        assert_eq!(select_line(false, &[], 0, 0), None);
        let quiet = chat(None, false, false, Some("Fixed the search"), 5);
        assert_eq!(
            select_line(false, std::slice::from_ref(&quiet), 2, 1),
            Some(RowLine::NeedYouElsewhere(2))
        );
        assert_eq!(
            select_line(false, std::slice::from_ref(&quiet), 0, 1),
            Some(RowLine::WorkingElsewhere(1))
        );
        assert_eq!(
            select_line(false, std::slice::from_ref(&quiet), 0, 0),
            Some(RowLine::Activity {
                place: None,
                text: "Fixed the search".to_owned(),
                at: Some(5)
            })
        );
        let side = chat(Some("Claude Chat"), true, false, None, 9);
        assert_eq!(
            select_line(false, &[quiet, side], 0, 3),
            Some(RowLine::Replying(Some("Claude Chat".to_owned())))
        );
    }

    #[test]
    fn search_with_chats_matches_name_purpose_then_chat_title_and_body() {
        let candidates = [
            SearchCandidate {
                name: "Ops Bot",
                purpose: "Watches deploys",
                chats: vec![("CI triage", Some("Checking nightly flake"))],
            },
            SearchCandidate {
                name: "Design Bot",
                purpose: "Reviews mockups",
                chats: vec![("Home Chat", Some("Updated sidebar tokens"))],
            },
        ];
        let (title_hits, _) = search_with_chats(&candidates, &[], "triage");
        assert_eq!(title_hits.len(), 1);
        assert_eq!(title_hits[0].index, 0);
        let (title, snippet, ranges) = title_hits[0].chat_hit.as_ref().unwrap();
        assert_eq!(title, "CI triage");
        assert_eq!(snippet.get(ranges[0].clone()), Some("triage"));

        let (body_hits, _) = search_with_chats(&candidates, &[], "tokens");
        assert_eq!(body_hits.len(), 1);
        assert_eq!(body_hits[0].index, 1);
        let (title, snippet, ranges) = body_hits[0].chat_hit.as_ref().unwrap();
        assert_eq!(title, "Home Chat");
        assert_eq!(snippet.get(ranges[0].clone()), Some("tokens"));
    }

    #[test]
    fn preview_signal_ranks_attention_unread_working_quiet() {
        // Priority ranking: attention -> unread -> working -> quiet.
        assert!(
            PreviewSignal::rank(Some(PreviewSignal::Attention))
                < PreviewSignal::rank(Some(PreviewSignal::Unread))
        );
        assert!(
            PreviewSignal::rank(Some(PreviewSignal::Unread))
                < PreviewSignal::rank(Some(PreviewSignal::Working))
        );
    }

    #[test]
    fn strip_inline_markdown_cleans_links_and_emphasis() {
        assert_eq!(
            strip_inline_markdown("## [인생-방향성.md](file:///Users/a/b) **updated** `now`"),
            "인생-방향성.md updated now"
        );
    }

    fn folder_item(
        name: &str,
        paused: bool,
        needs_you: bool,
        at: u64,
        attention: usize,
        working: usize,
        unread: bool,
    ) -> FolderArrangeItem<'_> {
        FolderArrangeItem {
            facts: facts(name, paused, needs_you, at),
            attention,
            working,
            unread,
        }
    }

    #[test]
    fn arrange_with_folders_groups_sorts_rolls_up_and_preserves_empty() {
        let bots = [
            folder_item("zeta", false, false, 10, 0, 1, false),
            folder_item("Alpha", false, true, 20, 2, 0, true),
            folder_item("paused-bot", true, true, 99, 5, 1, true),
            folder_item("Root Bot", false, false, 50, 0, 0, false),
        ];
        let groups = [
            folder_item("Ops Group", false, true, 30, 1, 1, false),
            folder_item("Root Group", false, false, 40, 0, 0, false),
        ];
        let folders = [
            ArrangeFolder {
                key: "local:f-work",
                bot_indices: vec![0, 1, 2],
                group_indices: vec![0],
            },
            ArrangeFolder {
                key: "local:f-empty",
                bot_indices: Vec::new(),
                group_indices: Vec::new(),
            },
        ];

        let mut view = BotSidebarView {
            sort: BotSidebarSort::Name,
            hide_paused: true,
            ..Default::default()
        };
        view.set_folder_collapsed("local", "f-work", true);

        let arranged = arrange_with_folders(&bots, &groups, &folders, &view);
        assert_eq!(arranged.folders.len(), 2);

        let work = &arranged.folders[0];
        assert!(work.collapsed);
        assert_eq!(work.visible_count, 3);
        assert_eq!(work.attention_count, 3);
        assert_eq!(work.working_count, 2);
        assert!(work.unread);
        assert_eq!(
            work.entries,
            vec![
                SidebarEntry::Bot(1),   // Alpha
                SidebarEntry::Group(0), // Ops Group
                SidebarEntry::Bot(0),   // zeta
            ]
        );

        let empty = &arranged.folders[1];
        assert!(!empty.collapsed);
        assert_eq!(empty.visible_count, 0);
        assert_eq!(empty.attention_count, 0);
        assert_eq!(empty.working_count, 0);
        assert!(!empty.unread);
        assert!(empty.entries.is_empty());

        assert_eq!(
            arranged.unfoldered,
            vec![SidebarEntry::Bot(3), SidebarEntry::Group(1)]
        );

        // Search flattens collapsed folders so folded bots stay discoverable.
        let flat = arrange_with_folders_for_query(&bots, &groups, &folders, &view, "alpha");
        assert!(flat.folders.is_empty());
        assert_eq!(flat.unfoldered.len(), 5);
        assert!(flat.unfoldered.contains(&SidebarEntry::Bot(1)));
    }

    #[test]
    fn arrange_with_folders_deduplicates_claimed_members_and_respects_excluded() {
        let mut excluded_bot = folder_item("Hidden", false, true, 10, 4, 0, true);
        excluded_bot.facts.excluded = true;
        let bots = [
            folder_item("Shared", false, false, 20, 0, 1, false),
            excluded_bot,
        ];
        let folders = [
            ArrangeFolder {
                key: "local:f1",
                bot_indices: vec![0, 1],
                group_indices: Vec::new(),
            },
            ArrangeFolder {
                key: "local:f2",
                bot_indices: vec![0],
                group_indices: Vec::new(),
            },
        ];
        let arranged = arrange_with_folders(&bots, &[], &folders, &BotSidebarView::default());
        assert_eq!(arranged.folders[0].entries, vec![SidebarEntry::Bot(0)]);
        assert_eq!(arranged.folders[0].attention_count, 0);
        assert_eq!(arranged.folders[0].working_count, 1);
        assert!(arranged.folders[1].entries.is_empty());
        assert!(arranged.unfoldered.is_empty());
    }

    #[test]
    fn bot_session_status_badge_and_staged_switch_label() {
        use krill_proto::SessionId;
        use krill_proto::bots::{
            BotEngineMode, BotId, BotSessionKind, BotSessionLifecycle, BotSessionSummary,
        };

        let mut sess = BotSessionSummary {
            session_id: SessionId(1),
            bot_id: BotId::new("bot-status").unwrap(),
            link_id: None,
            pid: 0,
            live: false,
            working: false,
            label: "Home".to_owned(),
            created_at_ms: 100,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: BotEngineMode::Structured,
            lifecycle: BotSessionLifecycle::AtRest,
            active_agent_id: Some("claude".to_owned()),
            staged_agent_id: Some("codex".to_owned()),
        };

        assert_eq!(
            classify_bot_session_status(&sess),
            BotSessionStatusBadge::Ready
        );
        assert_eq!(
            staged_switch_agent_label(sess.staged_agent_id.as_deref()).as_deref(),
            Some("Codex")
        );

        sess.working = true;
        assert_eq!(
            classify_bot_session_status(&sess),
            BotSessionStatusBadge::Working
        );

        sess.working = false;
        sess.live = true;
        sess.pid = 4321;
        sess.lifecycle = BotSessionLifecycle::Live;
        sess.staged_agent_id = None;
        assert_eq!(
            classify_bot_session_status(&sess),
            BotSessionStatusBadge::Live
        );
        assert_eq!(
            staged_switch_agent_label(sess.staged_agent_id.as_deref()),
            None
        );

        sess.live = false;
        sess.lifecycle = BotSessionLifecycle::Closed;
        assert_eq!(
            classify_bot_session_status(&sess),
            BotSessionStatusBadge::Stopped
        );
    }
}
