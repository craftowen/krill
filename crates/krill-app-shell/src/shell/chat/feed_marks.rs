//! What a chat's rows show beyond their own words: the time between groups of messages, the bot's
//! items a reply is about, and the files and links it hands over. Read from the rows once per
//! feed; nothing here draws.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use krill_proto::agent_history::{ChatItem, ChatItemKind};
use krill_proto::bots::{BotItem, BotItemLink, BotItemRerouteMode, BotItemStatus};

use super::body::{ChatBodySegment, parse_chat_segments_uncached};
use super::keywords::CHANGE_REFERENCE_PREFIX_WORDS;
use super::work_run::{DisplayRow, NoteAction, NoteActor, is_task_row, item_epoch_ms};
use crate::shell::agent_link::markdown_links;

/// A pause this long ends a group of messages.
const GROUP_GAP_MS: u64 = 30 * 60 * 1_000;

/// How many files and links one reply shows as cards; any more stay links in its words.
const MAX_REPLY_ARTIFACTS: usize = 4;

/// Files made for a person to open. A link to source code is a reference, not a result.
const DELIVERABLE: &[&str] = &[
    "7z", "csv", "dmg", "doc", "docx", "gif", "gz", "htm", "html", "hwp", "hwpx", "ipynb", "jpeg",
    "jpg", "m4a", "markdown", "md", "mdx", "mov", "mp3", "mp4", "odt", "pdf", "pkg", "png", "ppt",
    "pptx", "rtf", "svg", "tar", "tgz", "tsv", "txt", "wav", "webm", "webp", "xls", "xlsx", "zip",
];

/// A bot's items by number, to tell `#79` the item from any other number in a message.
pub(crate) type ItemNames = BTreeMap<u64, ItemName>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemName {
    pub uid: String,
    pub title: String,
    pub status: BotItemStatus,
    pub closed_at_ms: Option<u64>,
    /// Whether it can still be moved in or out of the chat: it is open, and no worker holds it.
    pub movable: bool,
}

impl ItemName {
    pub(crate) fn of(item: &BotItem) -> Self {
        let held = |link: &BotItemLink| matches!(link, BotItemLink::Dispatch(_));
        Self {
            uid: item.uid.clone(),
            title: item.title.clone(),
            status: item.status,
            closed_at_ms: item.closed_at_ms,
            movable: item.status.is_open() && !item.links.iter().any(held),
        }
    }
}

/// What a reply shows around its words.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ReplyMarks {
    /// The items it is about, by number.
    pub items: Vec<u64>,
    pub artifacts: Vec<Artifact>,
    pub task: Option<TaskMark>,
}

/// The item whose work took this message, or brought back this answer ([`is_task_row`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TaskMark {
    pub number: u64,
    /// Where the message can still go instead, in case krilld put it in the wrong place.
    pub moves: Option<BotItemRerouteMode>,
}

/// A file or link a reply hands over, or one attached to an item, shown as its own card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Artifact {
    pub link: BotItemLink,
    /// What the reply called it; empty when it only gave the address.
    pub label: String,
}

/// The items a turn is about: the ones its prompt names, and the ones its bot changed during it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TurnItems {
    asked: Vec<u64>,
    changed: Vec<u64>,
}

impl TurnItems {
    fn asked_in(prompt: &str, known: &ItemNames) -> Self {
        Self {
            asked: mentioned_items(prompt, known),
            changed: Vec::new(),
        }
    }

    /// The items a reply is about: those it was asked about and those it names, or else what the
    /// bot changed meanwhile.
    pub(super) fn of_reply(&self, text: &str, known: &ItemNames) -> Vec<u64> {
        let mut items = self.asked.clone();
        items.extend(
            mentioned_items(text, known)
                .into_iter()
                .filter(|n| !self.asked.contains(n)),
        );
        if items.is_empty() {
            items.clone_from(&self.changed);
        }
        items
    }
}

/// Says the time between groups of messages: after a long pause, and when the day changes. A
/// prompt and its answer stay together however long the work took, which its turn bar tells.
/// Also returns when the last of them was said.
pub(super) fn insert_time_dividers(
    rows: Vec<DisplayRow>,
    said: &Said<'_>,
) -> (Vec<DisplayRow>, Option<u64>) {
    let mut out: Vec<DisplayRow> = Vec::with_capacity(rows.len());
    let mut latest: Option<u64> = None;
    let mut day_ends = 0;
    let mut answering = false;
    for row in rows {
        let (begins, ends) = said.at(&row);
        let prompt = match &row {
            DisplayRow::Item { item, .. } => item.kind == ChatItemKind::User,
            DisplayRow::Notice { .. } => true,
            _ => false,
        };
        if let (Some(at_ms), Some(before)) = (begins, latest)
            && (prompt || !answering)
            && begins_group(before, at_ms, &mut day_ends)
        {
            let after_unread = matches!(out.last(), Some(DisplayRow::UnreadDivider { .. }));
            out.insert(
                out.len() - usize::from(after_unread),
                DisplayRow::TimeDivider {
                    abs_idx: row.span().start(),
                    at_ms,
                },
            );
        }
        latest = latest.max(ends);
        answering = match &row {
            DisplayRow::Notice { .. } | DisplayRow::WorkRun(_) | DisplayRow::TurnBar { .. } => true,
            DisplayRow::Item { item, .. } => {
                !matches!(item.kind, ChatItemKind::Assistant | ChatItemKind::Question)
            }
            DisplayRow::BotCard { .. } | DisplayRow::QuestionBatch { .. } => false,
            // Lines between messages neither open nor end a turn.
            DisplayRow::ItemNote { .. }
            | DisplayRow::TimeDivider { .. }
            | DisplayRow::UnreadDivider { .. }
            | DisplayRow::ContextCleared { .. }
            | DisplayRow::HarnessSwitch { .. }
            | DisplayRow::ContextRollover { .. } => answering,
        };
        out.push(row);
    }
    (out, latest)
}

/// Whether what is said at `at_ms` begins a new group after `before`: a long pause, or another
/// day. `day_ends` keeps the end of the day it last looked at.
pub(super) fn begins_group(before: u64, at_ms: u64, day_ends: &mut u64) -> bool {
    if *day_ends <= before {
        *day_ends = next_day_ms(before);
    }
    at_ms.saturating_sub(before) >= GROUP_GAP_MS || at_ms >= *day_ends
}

fn next_day_ms(at_ms: u64) -> u64 {
    i64::try_from(at_ms / 1_000)
        .ok()
        .and_then(krill_app_core::local_time::next_local_midnight)
        .and_then(|secs| u64::try_from(secs).ok())
        .map_or(u64::MAX, |secs| secs.saturating_mul(1_000))
}

/// The transcript behind a feed's rows, to tell when each was said.
pub(super) struct Said<'a> {
    pub base_index: usize,
    pub items: &'a [Arc<ChatItem>],
    /// When a live prompt that says no time itself was seen, by transcript index.
    pub observed: &'a BTreeMap<usize, u64>,
}

impl Said<'_> {
    /// When a row's first and last messages were said; `None` for lines that say no time.
    fn at(&self, row: &DisplayRow) -> (Option<u64>, Option<u64>) {
        match row {
            DisplayRow::ItemNote { note, .. } => (Some(note.at_ms), Some(note.at_ms)),
            DisplayRow::Item { .. }
            | DisplayRow::QuestionBatch { .. }
            | DisplayRow::WorkRun(_)
            | DisplayRow::BotCard { .. }
            | DisplayRow::Notice { .. } => {
                let span = row.span().start()..row.span().end();
                let time_of = |index: usize| {
                    let item = self.items.get(index.checked_sub(self.base_index)?)?;
                    item_epoch_ms(item).or_else(|| self.observed.get(&index).copied())
                };
                (span.clone().find_map(time_of), span.rev().find_map(time_of))
            }
            DisplayRow::TimeDivider { .. }
            | DisplayRow::UnreadDivider { .. }
            | DisplayRow::ContextCleared { .. }
            | DisplayRow::HarnessSwitch { .. }
            | DisplayRow::ContextRollover { .. }
            | DisplayRow::TurnBar { .. } => (None, None),
        }
    }
}

/// The marks of every reply in `rows` by transcript index, and the items the newest turn is about.
pub(super) fn mark_replies(
    rows: &[DisplayRow],
    known: &ItemNames,
) -> (HashMap<usize, ReplyMarks>, TurnItems) {
    let mut marks: HashMap<usize, ReplyMarks> = HashMap::new();
    let mut about = TurnItems::default();
    let mut attached: Vec<&BotItemLink> = Vec::new();
    // The last message each item's work was given.
    let mut joined: HashMap<u64, usize> = HashMap::new();
    for row in rows {
        match row {
            // These stand beside the chat's own turn, which goes on around them.
            DisplayRow::Item { abs_idx, item } if is_task_row(item) => {
                let of = known.iter().find(|(_, name)| name.uid == item.tool_id);
                let mut mark = ReplyMarks::default();
                if item.kind == ChatItemKind::Assistant {
                    mark.items = mentioned_items(&item.text, known);
                    mark.items.retain(|n| of.is_none_or(|(own, _)| own != n));
                    mark.artifacts = handed_over(&item.text, &attached);
                }
                mark.task = of.map(|(number, name)| {
                    let moves = (item.kind == ChatItemKind::User && name.movable).then(|| {
                        if item.tool_name.ends_with(":parallel") {
                            return BotItemRerouteMode::MergeInto;
                        }
                        // krilld can only split off the last one.
                        if let Some(task) = joined
                            .insert(*number, *abs_idx)
                            .and_then(|before| marks.get_mut(&before)?.task.as_mut())
                        {
                            task.moves = None;
                        }
                        BotItemRerouteMode::SplitParallel
                    });
                    TaskMark {
                        number: *number,
                        moves,
                    }
                });
                if mark != ReplyMarks::default() {
                    marks.insert(*abs_idx, mark);
                }
            }
            DisplayRow::TimeDivider { .. } | DisplayRow::ContextCleared { .. } => {
                about = TurnItems::default();
                attached.clear();
            }
            DisplayRow::Notice { notice, .. } => {
                about = TurnItems::asked_in(&notice.detail, known);
                attached.clear();
            }
            DisplayRow::Item { item, .. } if item.kind == ChatItemKind::User => {
                about = TurnItems::asked_in(&item.text, known);
                attached.clear();
            }
            DisplayRow::ItemNote { note, .. } if note.actor == NoteActor::Bot => {
                let changed = &mut about.changed;
                changed.extend(note.number.filter(|n| !changed.contains(n)));
                if let NoteAction::Linked(link) = &note.action {
                    attached.push(link);
                }
            }
            DisplayRow::Item { abs_idx, item } if item.kind == ChatItemKind::Assistant => {
                let reply = ReplyMarks {
                    items: about.of_reply(&item.text, known),
                    artifacts: handed_over(&item.text, &attached),
                    task: None,
                };
                if reply != ReplyMarks::default() {
                    marks.insert(*abs_idx, reply);
                }
            }
            _ => {}
        }
    }
    (marks, about)
}

/// The known items `text` names as `#79`, in order. Code, pull requests, issues and links that
/// lead elsewhere write other things the same way.
fn mentioned_items(text: &str, known: &ItemNames) -> Vec<u64> {
    let mut found = Vec::new();
    collect_mentions(text, known, &mut found);
    if !found.is_empty() && (text.contains("```") || text.contains("~~~")) {
        found.clear();
        for words in prose(text) {
            collect_mentions(&words, known, &mut found);
        }
    }
    found
}

fn collect_mentions(text: &str, known: &ItemNames, found: &mut Vec<u64>) {
    for (at, _) in text.match_indices('#') {
        let (Some(before), Some(after)) = (text.get(..at), text.get(at + 1..)) else {
            continue;
        };
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let Some((number, rest)) = after.split_at_checked(digits) else {
            continue;
        };
        let Ok(number) = number.parse::<u64>() else {
            continue;
        };
        if known.contains_key(&number)
            && !found.contains(&number)
            && !before.ends_with(|c: char| c.is_ascii_alphanumeric() || "/#&_-".contains(c))
            && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && !counts_changes(before)
            && !labels_a_web_link(rest)
        {
            found.push(number);
        }
    }
}

/// Whether the number after `before` counts changes or issues: "PR #484", "이슈 #12".
fn counts_changes(before: &str) -> bool {
    let word = before
        .trim_end_matches(|c: char| c.is_whitespace() || "[(*`:".contains(c))
        .rsplit(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
        .next()
        .unwrap_or_default()
        .to_lowercase();
    CHANGE_REFERENCE_PREFIX_WORDS.contains(&word.as_str())
}

/// Whether the number stands in the label of a link to the web: `[#79 title](https://…)`.
fn labels_a_web_link(rest: &str) -> bool {
    rest.split(['[', '\n'])
        .next()
        .and_then(|label| label.split_once("]("))
        .is_some_and(|(_, target)| target.contains("://"))
}

/// The files and links `text` hands over, except those `attached` already shows in the same turn.
fn handed_over(text: &str, attached: &[&BotItemLink]) -> Vec<Artifact> {
    if !text.contains("](") && !text.contains("https://") {
        return Vec::new();
    }
    let mut out: Vec<Artifact> = Vec::new();
    for words in prose(text) {
        // An embedded image already shows itself.
        let links = markdown_links(&words)
            .into_iter()
            .filter(|(label, _)| !words.contains(&format!("![{label}](")));
        let addresses = words
            .split(|c: char| c.is_whitespace() || !c.is_ascii() || "()[]<>\"'`|*".contains(c))
            .filter(|word| word.starts_with("https://"))
            .map(|word| {
                let address = word.trim_end_matches(['.', ',', ':', ';', '!', '?']);
                (String::new(), address.to_owned())
            });
        for (label, target) in links.chain(addresses) {
            if let Some(link) = deliverable(&target)
                && !out.iter().any(|a| same_target(&a.link, &link))
                && !attached.iter().any(|a| same_target(a, &link))
            {
                out.push(Artifact { link, label });
            }
        }
    }
    out.truncate(MAX_REPLY_ARTIFACTS);
    out
}

/// What a link hands over: a pull request, a published artifact or a finished file. `None` for
/// source code and ordinary pages, which stay links.
fn deliverable(target: &str) -> Option<BotItemLink> {
    if pull_request(target).is_some() {
        return Some(BotItemLink::Pr(target.to_owned()));
    }
    if target.contains("://") && !target.starts_with("file://") {
        return is_shared_artifact(target).then(|| BotItemLink::Url(target.to_owned()));
    }
    let ext = Path::new(target)
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    DELIVERABLE
        .contains(&ext.as_str())
        .then(|| BotItemLink::File(target.to_owned()))
}

/// The repository and number of a GitHub pull request's address.
pub(super) fn pull_request(url: &str) -> Option<(&str, &str)> {
    let path = url.trim().strip_prefix("https://github.com/")?;
    let (repo, rest) = path.split_once("/pull/")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (number, tail) = rest.split_at_checked(digits)?;
    (repo.split('/').count() == 2
        && !number.is_empty()
        && (tail.is_empty() || tail.starts_with(['/', '?', '#'])))
    .then_some((repo, number))
}

/// Whether `url` is an artifact published from Krill.
pub(super) fn is_shared_artifact(url: &str) -> bool {
    url.trim()
        .strip_prefix("https://share.krill.page/")
        .and_then(|path| path.strip_prefix("a/").or_else(|| path.strip_prefix("p/")))
        .is_some_and(|slug| !slug.is_empty())
}

/// What a link points at, as it was written.
pub(super) fn target_of(link: &BotItemLink) -> &str {
    match link {
        BotItemLink::Dispatch(target)
        | BotItemLink::Pr(target)
        | BotItemLink::Url(target)
        | BotItemLink::File(target) => target.trim(),
    }
}

fn same_target(a: &BotItemLink, b: &BotItemLink) -> bool {
    let (a_target, b_target) = (target_of(a), target_of(b));
    match (a, b) {
        // One may be written from the workspace and the other from the root.
        (BotItemLink::File(_), BotItemLink::File(_)) => {
            let (a, b) = (file_of(a_target), file_of(b_target));
            a.ends_with(b) || b.ends_with(a)
        }
        _ => match (pull_request(a_target), pull_request(b_target)) {
            (Some(a), Some(b)) => a == b,
            _ => a_target.trim_end_matches('/') == b_target.trim_end_matches('/'),
        },
    }
}

fn file_of(target: &str) -> &Path {
    let path = target.strip_prefix("file://").unwrap_or(target);
    Path::new(path.strip_prefix("./").unwrap_or(path))
}

/// The parts of a message outside its code blocks.
fn prose(text: &str) -> impl Iterator<Item = gpui::SharedString> {
    parse_chat_segments_uncached(text)
        .into_iter()
        .filter_map(|segment| match segment {
            ChatBodySegment::Text(words) => Some(words),
            ChatBodySegment::Code { .. } => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::chat::work_run::DisplayFeed;

    /// 2026-12-30 03:30 UTC.
    const NOW: u64 = 1_798_601_400;
    const MINUTE: u64 = 60;
    use ChatItemKind::{Assistant, User};

    fn said(kind: ChatItemKind, text: &str, at_secs: u64) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind,
            text: text.into(),
            at: at_secs.to_string(),
            ..Default::default()
        })
    }

    fn names(numbers: &[u64]) -> ItemNames {
        numbers
            .iter()
            .map(|n| {
                let name = ItemName {
                    uid: format!("item-{n}"),
                    title: format!("Item {n}"),
                    status: BotItemStatus::Working,
                    closed_at_ms: None,
                    movable: true,
                };
                (*n, name)
            })
            .collect()
    }

    /// The feed's rows in order: `u`ser, `a`ssistant, `T`ime, `N`ew messages.
    fn shape(messages: &[(ChatItemKind, u64)], unread_from: Option<usize>) -> String {
        let items: Vec<_> = messages
            .iter()
            .map(|(kind, at)| said(*kind, "words", *at))
            .collect();
        DisplayFeed::project_with_unread(0, &items, unread_from)
            .rows()
            .iter()
            .map(|row| match row {
                DisplayRow::TimeDivider { .. } => 'T',
                DisplayRow::UnreadDivider { .. } => 'N',
                DisplayRow::Item { item, .. } if item.kind == User => 'u',
                DisplayRow::Item { .. } => 'a',
                _ => '?',
            })
            .collect()
    }

    #[test]
    fn time_is_told_between_groups_of_messages_only() {
        let long = 30 * MINUTE;
        assert_eq!(shape(&[(User, NOW), (Assistant, NOW + 1)], None), "ua");
        // A pause, but not one within a turn, and not one second short of it.
        let ask_again = |gap| shape(&[(User, NOW), (Assistant, NOW), (User, NOW + gap)], None);
        assert_eq!(ask_again(long), "uaTu");
        assert_eq!(ask_again(long - 1), "uau");
        assert_eq!(shape(&[(User, NOW), (Assistant, NOW + long)], None), "ua");
        // A bot speaking up on its own begins a group too.
        assert_eq!(
            shape(&[(Assistant, NOW), (Assistant, NOW + long)], None),
            "aTa"
        );
        // Above "new messages", which stays next to them.
        assert_eq!(
            shape(&[(Assistant, NOW), (Assistant, NOW + long)], Some(1)),
            "aTNa"
        );
        // Messages that say no time tell none.
        assert_eq!(shape(&[(User, 0), (Assistant, 0), (User, 0)], None), "uau");

        let now = i64::try_from(NOW).unwrap();
        let midnight = krill_app_core::local_time::next_local_midnight(now).unwrap();
        let midnight = u64::try_from(midnight).unwrap();
        assert_eq!(
            shape(
                &[
                    (User, midnight - 9),
                    (Assistant, midnight - 1),
                    (User, midnight)
                ],
                None
            ),
            "uaTu",
            "a new day, seconds later"
        );
        assert_eq!(
            shape(&[(User, midnight - 1), (Assistant, midnight + 1)], None),
            "ua"
        );
    }

    #[test]
    fn a_number_names_an_item_only_where_it_stands_for_one() {
        let known = names(&[7, 79, 80]);
        for (text, expected) in [
            ("#79 끝났어요", &[79][..]),
            ("작업(#80)과 #79번, 다시 #80", &[80, 79]),
            ("[#79 보기](docs/guide.md)", &[79]),
            ("```\n#79\n```\n#80", &[80]),
            ("#12 #799 #79a #7_ # 79", &[]),
            ("PR #79, pull request #80, 이슈 #7", &[]),
            ("[PR #79](https://github.com/acme/shop/pull/79)", &[]),
            ("[#79](https://github.com/acme/shop/issues/79)", &[]),
            ("acme/shop#79 &#79; a#79 https://krill.page/#79", &[]),
        ] {
            assert_eq!(mentioned_items(text, &known), expected, "{text}");
        }
    }

    #[test]
    fn a_reply_is_about_what_was_asked_and_what_it_names() {
        let items = [
            said(User, "#79 어디까지 됐어?", NOW),
            said(Assistant, "거의 끝났어요", NOW + 1),
            said(Assistant, "이어서 #80 볼게요. #79는 내일요.", NOW + 2),
            said(User, "그럼 다음 것도", NOW + 3),
            said(Assistant, "#80 시작할게요", NOW + 4),
            said(User, "고마워", NOW + 5),
            said(Assistant, "네", NOW + 6),
        ];
        let known = names(&[79, 80]);
        let feed = DisplayFeed::project(0, &items).marked(&known);
        let tags = |abs_idx| feed.marks(abs_idx).map_or(&[][..], |marks| &marks.items);
        assert_eq!(tags(1), [79]);
        assert_eq!(tags(2), [79, 80]);
        assert_eq!(tags(4), [80]);
        assert!(tags(6).is_empty());
        // A reply on its way is tagged as it will be once it is said.
        let live = DisplayFeed::project(0, &items[..1]).marked(&known);
        assert_eq!(live.about().of_reply("거의 끝", &known), [79]);
        assert_eq!(live.about().of_reply("거의 끝, #80", &known), [79, 80]);
        // With nothing asked or named, it is about what the bot changed meanwhile.
        let turn = TurnItems {
            asked: Vec::new(),
            changed: vec![80],
        };
        assert_eq!(turn.of_reply("다 했어요", &known), [80]);
        assert_eq!(turn.of_reply("#79 다 했어요", &known), [79]);
    }

    #[test]
    fn a_task_row_leaves_the_turn_around_it_alone() {
        let task = |how: &str, n: u64, text: &str| {
            let kind = if how == "result" { Assistant } else { User };
            let mut row = (*said(kind, text, NOW)).clone();
            row.tool_name = format!("krill:item:{how}");
            row.tool_id = format!("item-{n}");
            Arc::new(row)
        };
        let items = [
            said(User, "#79 어디까지 됐어?", NOW),
            task("parallel", 80, "로고도 그려줘"),
            task("parallel", 81, "배포해줘"),
            said(Assistant, "거의 끝났어요", NOW),
            task(
                "result",
                80,
                "**#80 로고**\n\n#79에 넣었어요: [시안](docs/logo.pdf)",
            ),
        ];
        let mut known = names(&[79, 80, 81]);
        known.get_mut(&81).unwrap().movable = false;
        let feed = DisplayFeed::project(0, &items).marked(&known);
        let task_of = |ix| {
            feed.marks(ix)
                .and_then(|m| m.task)
                .map(|t| (t.number, t.moves))
        };
        assert_eq!(
            [1, 2, 3, 4].map(task_of),
            [
                Some((80, Some(BotItemRerouteMode::MergeInto))),
                Some((81, None)),
                None,
                Some((80, None)),
            ]
        );
        assert_eq!(feed.marks(3).unwrap().items, [79]);
        // The card above it names its own item, so only the other one is tagged.
        let result = feed.marks(4).unwrap();
        assert_eq!((&*result.items, result.artifacts.len()), (&[79][..], 1));
    }

    #[test]
    fn a_reply_hands_over_results_not_references() {
        let pr = "https://github.com/acme/shop/pull/485";
        let hands = |text: &str, attached: &[&BotItemLink]| -> Vec<(String, String)> {
            handed_over(text, attached)
                .into_iter()
                .map(|a| (a.label, target_of(&a.link).to_owned()))
                .collect()
        };
        let card = |label: &str, target: &str| (label.to_owned(), target.to_owned());
        assert_eq!(
            hands("[가이드](docs/guide.md)와 [코드](src/pay.rs)", &[]),
            [card("가이드", "docs/guide.md")]
        );
        assert_eq!(hands(&format!("올렸어요: {pr}."), &[]), [card("", pr)]);
        assert_eq!(
            hands(&format!("[결제 PR]({pr}) 변경은 {pr}/files"), &[]),
            [card("결제 PR", pr)],
            "one pull request, one card"
        );
        assert_eq!(
            hands("https://share.krill.page/a/guide 보세요", &[]),
            [card("", "https://share.krill.page/a/guide")]
        );
        for text in [
            "https://krill.page/guide.pdf https://github.com/acme/shop",
            "![화면](shot.png)",
            "```\n[가이드](docs/guide.md)\n```",
            "docs/guide.md",
        ] {
            assert_eq!(hands(text, &[]), [], "{text}");
        }
        let many = [0, 1, 2, 3, 4, 5]
            .map(|n| format!("[{n}](out/{n}.pdf) "))
            .concat();
        assert_eq!(hands(&many, &[]).len(), MAX_REPLY_ARTIFACTS);

        // What the turn already attached to its item is not shown twice.
        let file = BotItemLink::File("/w/shop/docs/guide.md".into());
        let request = BotItemLink::Pr(format!("{pr}/"));
        assert_eq!(hands("[가이드](docs/guide.md)", &[&file]), []);
        assert_eq!(hands(pr, &[&file, &request]), []);
        assert_eq!(
            pull_request(&format!("{pr}#note")),
            Some(("acme/shop", "485"))
        );
        assert_eq!(pull_request("https://github.com/acme/shop/pull/new"), None);
    }
}
