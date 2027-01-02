// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Full workspace Bot Group Chat Page (`BotGroupChat`, `BotGroupTurn`, `BotGroupReplyPicker`,
//! `BotGroupApprovalDock`, `@mention` completion, peer request status lines, and thread switching).

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::{
    AnyElement, Bounds, Context, Entity, Focusable as _, FontWeight, KeyDownEvent, MouseDownEvent,
    Pixels, Point, ScrollHandle, SharedString, Subscription, Task, Window, canvas, div, prelude::*,
    px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _};
use krill_app_core::hosts::HostId;
use krill_app_core::i18n::catalog::{bots as text, chat as ctext, jump as jtext};
use krill_app_core::layout::{GroupPaneTarget, PaneId};
use krill_app_core::ui;
use krill_bots_ui::bots::{SidebarBot, avatar, group_faces, rpc::call_checked};
use krill_proto::SessionId;
use krill_proto::agent_history::{Action, ChatItem, ChatItemKind, Response};
use krill_proto::bots::{
    BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotGroupTurnInfo, BotId,
    BotRpcRequest, BotRpcResponse, extract_group_mention_ids,
};
use krill_proto::control::{AgentState, CaptureFormat, Reply, Request};
use krill_proto::screen::prompt::{PromptKind, PromptReply};
use krill_proto::screen::{Cell, Color, Flags};

use super::Shell;

const ROOM_PAGE_LIMIT: u32 = 80;
const EVERYONE_HANDLE: &str = "@everyone";
const TURN_COLLAPSE_LINE_LIMIT: usize = 8;
const TURN_COLLAPSE_BYTE_LIMIT: usize = 4 * 1024;
/// Threads shown inline in the group subheader before the rest move into an overflow menu.
const GROUP_THREAD_STRIP_MAX: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
enum GroupApprovalAction {
    Permission {
        yes: bool,
        is_plan_exit: bool,
    },
    QuestionChoice {
        index: usize,
        label: String,
        multi_select: bool,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct LoadEarlierScrollPreserve {
    pub max_y_before: Option<f32>,
    pub wait_frames: u8,
}

impl LoadEarlierScrollPreserve {
    fn arm(&mut self, current_max_y: f32) {
        self.max_y_before = Some(current_max_y);
        self.wait_frames = 2;
    }

    fn cancel(&mut self) {
        self.max_y_before = None;
        self.wait_frames = 0;
    }

    #[must_use]
    fn is_active(&self) -> bool {
        self.max_y_before.is_some()
    }

    /// Computes the shifted `y` offset (`<= 0.0`) once GPUI layout grows `max_y` past `max_y_before`.
    #[cfg(test)]
    fn reconcile(&mut self, offset_y: f32, max_y: f32) -> Option<f32> {
        let old_max_y = self.max_y_before?;
        if max_y > old_max_y {
            let delta = max_y - old_max_y;
            self.max_y_before = None;
            self.wait_frames = 0;
            return Some((offset_y - delta).clamp(-max_y, 0.0));
        }
        None
    }

    /// Consumes one follow-up render frame budget while waiting for GPUI layout to measure
    /// prepended items. Clears preservation once the frame budget is exhausted so later bottom
    /// messages never jump upward.
    #[cfg(test)]
    fn take_reconcile_frame(&mut self) -> bool {
        if self.max_y_before.is_none() {
            self.wait_frames = 0;
            return false;
        }
        if self.wait_frames > 0 {
            self.wait_frames = self.wait_frames.saturating_sub(1);
            true
        } else {
            self.max_y_before = None;
            false
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct GroupRoomKey {
    pub host: HostId,
    pub group_id: String,
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug)]
struct MemberPromptState {
    bot: SidebarBot,
    session_id: SessionId,
    state: AgentState,
    item: Option<ChatItem>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerFocus {
    #[default]
    Keep,
    Focus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GroupNoReplyHint {
    NoMentionInMentionsMode,
    AllTargetsPaused { bot_ids: Vec<BotId> },
    NoMembers,
}

const LOCAL_OPTIMISTIC_MSG_PREFIX: &str = "local-optimistic-";

fn is_group_send_timeout_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("wouldblock")
        || lower.contains("os error 35")
}

fn optimistic_message_matches_server(
    pending: &krill_proto::bots::BotGroupMessage,
    server: &krill_proto::bots::BotGroupMessage,
) -> bool {
    server.message_id == pending.message_id
        || (pending.message_id.starts_with(LOCAL_OPTIMISTIC_MSG_PREFIX)
            && server.sender_id == pending.sender_id
            && server.body.trim() == pending.body.trim()
            && server.created_at_ms.saturating_add(60_000) >= pending.created_at_ms)
}

fn grp_targets_paused_hint() -> &'static str {
    text::GRP_TARGETS_PAUSED_HINT.get()
}

fn classify_no_reply_hint(
    audience: &BotGroupReplyAudience,
    mentions: &[BotId],
    members: &[SidebarBot],
) -> GroupNoReplyHint {
    if members.is_empty() {
        return GroupNoReplyHint::NoMembers;
    }
    let targeted: Vec<&SidebarBot> = if mentions.is_empty() {
        match audience {
            BotGroupReplyAudience::All => members.iter().collect(),
            BotGroupReplyAudience::Bot { bot_id } => {
                members.iter().filter(|m| &m.id == bot_id).collect()
            }
            BotGroupReplyAudience::Mentions => Vec::new(),
        }
    } else {
        members
            .iter()
            .filter(|m| mentions.contains(&m.id))
            .collect()
    };
    if targeted.is_empty() {
        return GroupNoReplyHint::NoMentionInMentionsMode;
    }
    let paused_ids: Vec<BotId> = targeted
        .iter()
        .filter(|m| m.paused)
        .map(|m| m.id.clone())
        .collect();
    if paused_ids.len() == targeted.len() && !paused_ids.is_empty() {
        return GroupNoReplyHint::AllTargetsPaused {
            bot_ids: paused_ids,
        };
    }
    GroupNoReplyHint::NoMentionInMentionsMode
}

#[derive(Clone)]
pub(super) enum GroupTimelineRow {
    LoadEarlier,
    Owner {
        msg: std::sync::Arc<BotGroupMessage>,
    },
    PeerRequest {
        message_id: SharedString,
        from_name: SharedString,
        to_name: SharedString,
    },
    BotTurn {
        msg: std::sync::Arc<BotGroupMessage>,
    },
}

impl GroupTimelineRow {
    fn first_message_id(&self) -> Option<&str> {
        match self {
            Self::LoadEarlier => None,
            Self::Owner { msg } | Self::BotTurn { msg } => Some(msg.message_id.as_str()),
            Self::PeerRequest { message_id, .. } => Some(message_id.as_ref()),
        }
    }
}

#[derive(Default)]
pub(super) struct GroupTimelineCache {
    pub(super) rows: std::sync::Arc<Vec<GroupTimelineRow>>,
    sig: u64,
    expanded_sig: u64,
    live_sig: u64,
    pub(super) list_state: Option<gpui::ListState>,
    #[cfg(test)]
    pub(super) rendered_rows: std::cell::Cell<usize>,
}

const GROUP_LIST_OVERDRAW: gpui::Pixels = gpui::px(960.);
/// Maximum concurrent member `ChatPoll` IPC calls per group-room poll (`P1-3`).
const MAX_GROUP_MEMBER_POLL_CONCURRENCY: usize = 4;

fn poll_group_member_sessions(
    sessions: &[SessionId],
    call: &krill_app_core::resources::Call,
) -> BTreeMap<SessionId, Vec<ChatItem>> {
    let mut map = BTreeMap::new();
    if sessions.is_empty() {
        return map;
    }
    if sessions.len() == 1 {
        let sid = sessions[0];
        if let Ok(Reply::AgentHistory(Response::ChatPolled(snap))) =
            call(&Request::AgentHistory(Action::ChatPoll {
                session: sid,
                offset: 0,
            }))
        {
            map.insert(sid, snap.items);
        }
        return map;
    }
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::<(SessionId, Vec<ChatItem>)>::with_capacity(
        sessions.len(),
    ));
    let run_worker = || loop {
        let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(&sid) = sessions.get(idx) else {
            break;
        };
        if let Ok(Reply::AgentHistory(Response::ChatPolled(snap))) =
            call(&Request::AgentHistory(Action::ChatPoll {
                session: sid,
                offset: 0,
            }))
            && let Ok(mut guard) = results.lock()
        {
            guard.push((sid, snap.items));
        }
    };
    let helper_count = sessions
        .len()
        .min(MAX_GROUP_MEMBER_POLL_CONCURRENCY)
        .saturating_sub(1);
    std::thread::scope(|scope| {
        for _ in 0..helper_count {
            if let Err(err) = std::thread::Builder::new()
                .name("krill-grp-poll".into())
                .spawn_scoped(scope, run_worker)
            {
                tracing::debug!(
                    error = %err,
                    "failed to spawn group member poll helper; continuing on caller thread"
                );
            }
        }
        run_worker();
    });
    if let Ok(guard) = results.into_inner() {
        for (sid, items) in guard {
            map.insert(sid, items);
        }
    }
    map
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent in-flight request flags for room poll, repoll, earlier pagination, send, and stop"
)]
pub(super) struct RoomState {
    pub room: Option<BotGroupRoomView>,
    pub reply_audience: BotGroupReplyAudience,
    /// Monotonic generation incremented on each `SetGroupReplyAudience` request so a slow
    /// failing RPC cannot roll back a newer succeeded audience update (`P1-3`).
    pub audience_gen: u64,
    pub loading: bool,
    pub poll_gen: u64,
    pub poll_seq: u64,
    pub active_poll_seq: Option<u64>,
    pub repoll_needed: bool,
    pub loading_earlier: bool,
    /// Monotonic generation for `load_earlier_group_messages` invalidated on thread clear/reload
    /// or a newer pagination request so stale responses are discarded (`P1-3`).
    pub load_gen: u64,
    pub sending: bool,
    pub stopping_all: bool,
    pub stopping_bots: HashSet<BotId>,
    pub error: Option<String>,
    pub action_error: Option<String>,
    /// Inline actionable hint shown when a sent message dispatched zero bots (`S-03`).
    pub no_reply_hint: Option<GroupNoReplyHint>,
    pub composer: Option<(Entity<TextareaState>, Subscription)>,
    pub draft: String,
    pub mention_selected: usize,
    /// `@` byte position and the query typed after it when the `@mention` popup was dismissed
    /// (`DESK-3`): editing the query or leaving the token clears it so the popup reopens.
    pub mention_dismissed_at: Option<(usize, String)>,
    pub mention_scroll: ScrollHandle,
    /// Last painted bounds of the composer card, so mouse-downs inside it never dismiss the
    /// `@mention` popup anchored above it (`DESK-3`).
    pub composer_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub expanded_turns: HashSet<String>,
    pub selected_approval_bot: Option<BotId>,
    pub approval_in_flight: HashSet<(SessionId, String)>,
    pub member_items: BTreeMap<SessionId, Vec<ChatItem>>,
    pub last_poll_ms: u64,
    pub focus_composer: ComposerFocus,
    pub scroll: ScrollHandle,
    pub load_earlier_scroll: LoadEarlierScrollPreserve,
    pub follow_paused: bool,
    pub last_tail_message_id: Option<String>,
    pub last_tail_sig: Option<(String, usize, usize)>,
    pub initial_scrolled: std::cell::Cell<bool>,
    /// Optimistically posted owner messages buffered if sent before initial `ReadGroupRoom`
    /// returns (`CHAT-12`).
    pub pending_optimistic_messages: Vec<krill_proto::bots::BotGroupMessage>,
    /// Virtualized timeline row projection and `gpui::ListState` (matching 1:1 `ChatList`).
    pub timeline: GroupTimelineCache,
}

impl RoomState {
    pub(super) fn scroll_to_bottom(&mut self) {
        self.scroll.scroll_to_bottom();
        if let Some(list) = &self.timeline.list_state {
            list.set_follow_mode(gpui::FollowMode::Tail);
        }
    }

    pub(super) fn is_following_tail(&self) -> bool {
        if let Some(list) = &self.timeline.list_state {
            list.is_following_tail()
        } else {
            is_group_timeline_near_bottom(&self.scroll)
        }
    }
}

fn is_group_timeline_near_bottom(scroll: &ScrollHandle) -> bool {
    let max_y = f32::from(scroll.max_offset().y);
    if max_y <= 1.0 {
        return true;
    }
    let cur_y = -f32::from(scroll.offset().y);
    (max_y - cur_y) <= 24.0
}

#[derive(Default)]
pub(super) struct BotGroupUiState {
    pub rooms: HashMap<GroupRoomKey, RoomState>,
    pub last_seen_ms: HashMap<(HostId, String), u64>,
    poll_timer: Option<Task<()>>,
    /// In-flight `NewGroupThread`; a second click while it runs is ignored (no duplicate threads).
    pub(super) create_thread_task: Option<Task<()>>,
    /// Monotonic counter for local optimistic message placeholders (`S-04`).
    pub(super) next_optimistic_seq: u64,
}

/// Returns true when a bot session's label belongs to `group_id` (and `thread_id`, if specified),
/// never matching private Home Chat or other groups (`BOT-06`).
#[must_use]
pub(in crate::shell) fn session_belongs_to_group(
    label: &str,
    group_id: &str,
    thread_id: Option<&str>,
) -> bool {
    if let Some(tid) = thread_id {
        let exact = format!("(group:{group_id}:{tid})");
        if label.ends_with(&exact) {
            return true;
        }
        let legacy = format!("(group:{group_id})");
        return label.ends_with(&legacy);
    }
    let legacy = format!("(group:{group_id})");
    let prefix = format!("(group:{group_id}:");
    label.ends_with(&legacy) || (label.contains(&prefix) && label.ends_with(')'))
}

fn live_preview_from_items(items: &[ChatItem]) -> Option<String> {
    items.iter().rev().find_map(|i| {
        let text = if i.kind == ChatItemKind::Assistant {
            krill_proto::bots::strip_quiet_marker(&i.text).unwrap_or(&i.text)
        } else {
            &i.text
        };
        if text.trim().is_empty() {
            return None;
        }
        if i.title.is_empty() {
            Some(text.to_owned())
        } else {
            Some(format!("{}: {text}", i.title))
        }
    })
}

fn latest_unread_bot_message_ms(summary: &krill_proto::bots::BotGroupSummary) -> Option<u64> {
    let msg = summary.latest_message.as_ref()?;
    let body = msg.body.trim();
    if msg.sender_id == "owner"
        || msg.sender_id == "user"
        || msg.in_progress
        || body.is_empty()
        || body == "[stopped]"
    {
        return None;
    }
    Some(msg.created_at_ms)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MentionCandidate {
    handle: String,
    bot_id: Option<BotId>,
}

fn mention_candidates(query: &str, members: &[SidebarBot]) -> Vec<MentionCandidate> {
    let needle = query.to_ascii_lowercase();
    let mut out = Vec::new();
    if needle.is_empty() || "everyone".starts_with(&needle) {
        out.push(MentionCandidate {
            handle: "everyone".to_owned(),
            bot_id: None,
        });
    }
    for b in members {
        if needle.is_empty()
            || b.name.to_ascii_lowercase().contains(&needle)
            || b.slug.to_ascii_lowercase().contains(&needle)
        {
            out.push(MentionCandidate {
                handle: b.slug.clone(),
                bot_id: Some(b.id.clone()),
            });
        }
    }
    out
}

/// Cursor-aware `@mention` query detection supporting mid-draft edits and spaced display names
/// like `@Bob Ops` (`BOT-08`, `CHAT-23`, `BOT-28`).
///
/// Returns `(at_byte_index, cursor_byte_index, query)` when the cursor is inside an active
/// `@mention` token.
#[must_use]
pub fn mention_query_at_cursor(
    text: &str,
    cursor_byte: usize,
    members: &[SidebarBot],
) -> Option<(usize, usize, String)> {
    let cursor = cursor_byte.min(text.len());
    let before = text.get(..cursor)?;
    let line_start = before.rfind('\n').map_or(0, |idx| idx + 1);
    let line = before.get(line_start..)?;
    for (rel_at, ch) in line.char_indices().rev() {
        if ch != '@' {
            continue;
        }
        let at_pos = line_start + rel_at;
        if at_pos > 0 {
            let prev = text.get(..at_pos)?.chars().next_back()?;
            if prev.is_alphanumeric() || prev == '_' {
                continue;
            }
        }
        let token = text.get(at_pos.saturating_add(1)..cursor)?;
        if token.chars().any(|c| c == '\n' || c == '\r' || c == '\t') {
            return None;
        }
        if !token.contains(' ') {
            return Some((at_pos, cursor, token.to_owned()));
        }
        // Allow spaces only while the query still matches a spaced member display name (`BOT-28`).
        let needle = token.to_ascii_lowercase();
        if members
            .iter()
            .any(|b| b.name.to_ascii_lowercase().starts_with(&needle))
        {
            return Some((at_pos, cursor, token.to_owned()));
        }
        return None;
    }
    None
}

/// Dismissal key for the `@` token at `at_pos`: its position plus the query typed after it up to
/// `cursor_byte` (`DESK-3`).
fn mention_dismissal_key(text: &str, at_pos: usize, cursor_byte: usize) -> (usize, String) {
    let end = cursor_byte.min(text.len());
    let query = text.get(at_pos.saturating_add(1)..end).unwrap_or_default();
    (at_pos, query.to_owned())
}

/// Keeps an `@mention` dismissal only while the cursor is still inside the same `@` token with
/// the exact same query; typing, deleting, or leaving the token reopens the popup (`DESK-3`).
fn retain_mention_dismissal(
    dismissed: Option<(usize, String)>,
    active: Option<(usize, &str)>,
) -> Option<(usize, String)> {
    match (dismissed, active) {
        (Some((at, query)), Some((active_at, active_query)))
            if at == active_at && query == active_query =>
        {
            Some((at, query))
        }
        _ => None,
    }
}

/// A mouse-down outside the `@mention` popup dismisses it only when it also lands outside the
/// composer card (`DESK-3`): clicking into the textarea to move the caret keeps it open.
fn mention_click_dismisses(position: Point<Pixels>, composer: Option<Bounds<Pixels>>) -> bool {
    !composer.is_some_and(|bounds| bounds.contains(&position))
}

/// Splits group thread indices into the inline subheader strip (at most `max`, always keeping
/// the active thread visible) and the overflow menu, both in original order (`DESK-19`).
fn split_group_thread_strip(
    thread_ids: &[&str],
    active: Option<&str>,
    max: usize,
) -> (Vec<usize>, Vec<usize>) {
    let mut visible: Vec<usize> = (0..thread_ids.len().min(max)).collect();
    if let Some(active_idx) = active.and_then(|a| thread_ids.iter().position(|t| *t == a))
        && active_idx >= max
        && visible.pop().is_some()
    {
        visible.push(active_idx);
    }
    let overflow = (0..thread_ids.len())
        .filter(|idx| !visible.contains(idx))
        .collect();
    (visible, overflow)
}

/// The draft to put back after a failed send cleared the composer optimistically, or `None` when
/// the user already typed something new that must not be overwritten (`DESK-19`).
fn draft_to_restore_after_failed_send(current: &str, sent: &str) -> Option<String> {
    (current.is_empty() && !sent.is_empty()).then(|| sent.to_owned())
}

/// Splices `@<handle> ` over `text[at_pos..cursor_byte]`, preserving any trailing suffix after
/// `cursor_byte` (`BOT-08`). Returns `(new_text, new_cursor_byte)`.
#[must_use]
pub fn splice_mention_token(
    text: &str,
    at_pos: usize,
    cursor_byte: usize,
    handle: &str,
) -> (String, usize) {
    let clamped_at = text.floor_char_boundary(at_pos.min(text.len()));
    let clamped_cursor = text.floor_char_boundary(cursor_byte.clamp(clamped_at, text.len()));
    let prefix = text.get(..clamped_at).unwrap_or_default();
    let suffix = text.get(clamped_cursor..).unwrap_or_default();
    let reuse_ws_len = suffix
        .chars()
        .next()
        .filter(|&c| c.is_whitespace() && !matches!(c, '\n' | '\r'))
        .map_or(0, char::len_utf8);
    let sep = if reuse_ws_len > 0 { "" } else { " " };
    let inserted = format!("@{handle}{sep}");
    let new_cursor = prefix.len() + inserted.len() + reuse_ws_len;
    let next = format!("{prefix}{inserted}{suffix}");
    (
        next,
        new_cursor.min(prefix.len() + inserted.len() + suffix.len()),
    )
}

fn byte_offset_to_position(text: &str, byte_offset: usize) -> gpui_component::input::Position {
    let clamped = text.floor_char_boundary(byte_offset.min(text.len()));
    let prefix = text.get(..clamped).unwrap_or_default();
    let line = u32::try_from(prefix.bytes().filter(|&b| b == b'\n').count()).unwrap_or(0);
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    let col =
        u32::try_from(prefix.get(line_start..).unwrap_or_default().chars().count()).unwrap_or(0);
    gpui_component::input::Position::new(line, col)
}

/// Computes the concise label shown on `BotGroupReplyPicker` (`Replies: ...`), accounting for
/// any live `@Name` or `@everyone` mentions typed in `draft`.
#[must_use]
pub fn reply_picker_summary(
    audience: &BotGroupReplyAudience,
    draft: &str,
    members: &[SidebarBot],
) -> String {
    let mentions = extract_draft_mentions(draft, members);
    if !mentions.is_empty() {
        if matches!(audience, BotGroupReplyAudience::All) {
            return text::GRP_ALL_AND_N.format(&[("n", &mentions.len().to_string())]);
        }
        if mentions.len() == members.len() && members.len() > 1 {
            if members.iter().all(|b| b.paused) {
                return format!(
                    "{} · {}",
                    text::GRP_ALL_BOTS.get(),
                    text::PAUSED_BADGE.get()
                );
            }
            return text::GRP_ALL_BOTS.get().to_owned();
        }
        if mentions.len() == 1
            && let Some(bot) = members.iter().find(|b| b.id == mentions[0])
        {
            if bot.paused {
                return format!("{} · {}", bot.name, text::PAUSED_BADGE.get());
            }
            return bot.name.clone();
        }
        return text::GRP_N_MENTIONED.format(&[("n", &mentions.len().to_string())]);
    }
    match audience {
        BotGroupReplyAudience::All => {
            if !members.is_empty() && members.iter().all(|b| b.paused) {
                format!(
                    "{} · {}",
                    text::GRP_ALL_BOTS.get(),
                    text::PAUSED_BADGE.get()
                )
            } else {
                text::GRP_ALL_BOTS.get().to_owned()
            }
        }
        BotGroupReplyAudience::Mentions => text::GRP_ONLY_MENTIONED.get().to_owned(),
        BotGroupReplyAudience::Bot { bot_id } => {
            members.iter().find(|b| &b.id == bot_id).map_or_else(
                || text::GRP_ONLY_MENTIONED.get().to_owned(),
                |b| {
                    if b.paused {
                        format!("{} · {}", b.name, text::PAUSED_BADGE.get())
                    } else {
                        b.name.clone()
                    }
                },
            )
        }
    }
}

/// Extracts mentioned group member IDs from draft text (supporting `@Bot`, `@slug`, `@Name`, `@everyone`).
#[must_use]
pub fn extract_draft_mentions(text: &str, members: &[SidebarBot]) -> Vec<BotId> {
    let refs: Vec<(&BotId, &str, &str)> = members
        .iter()
        .map(|b| (&b.id, b.slug.as_str(), b.name.as_str()))
        .collect();
    extract_group_mention_ids(text, &refs)
}

/// Returns `(at_byte_index, filter_query)` when the trailing `@mention` token is actively being typed.
#[cfg(test)]
#[must_use]
pub fn trailing_mention_query(text: &str) -> Option<(usize, String)> {
    let at_pos = text.rfind('@')?;
    if at_pos > 0 {
        let prev = text.get(..at_pos)?.chars().next_back()?;
        if prev.is_alphanumeric() || prev == '_' {
            return None;
        }
    }
    let token = text.get(at_pos.saturating_add(1)..)?;
    if token.chars().any(char::is_whitespace) {
        return None;
    }
    Some((at_pos, token.to_owned()))
}

/// Replaces `@<token>` starting at `at_pos` with `@<handle> `.
#[cfg(test)]
#[must_use]
pub fn insert_mention_token(text: &str, at_pos: usize, handle: &str) -> String {
    let prefix = text.get(..at_pos).unwrap_or_default();
    format!("{prefix}@{handle} ")
}

/// Returns the latest `Question` or `Permission` item if and only if no newer
/// turn-boundary item (`User`, `Assistant`, `ToolResult`) follows it.
fn latest_pending_prompt_item<'a>(
    items: impl DoubleEndedIterator<Item = &'a ChatItem>,
) -> Option<&'a ChatItem> {
    for item in items.rev() {
        match item.kind {
            ChatItemKind::Question | ChatItemKind::Permission => return Some(item),
            ChatItemKind::User | ChatItemKind::Assistant | ChatItemKind::ToolResult => {
                return None;
            }
            _ => {}
        }
    }
    None
}

fn approval_prompt_key(item: Option<&ChatItem>, state: AgentState) -> String {
    match item {
        Some(item) if !item.tool_id.is_empty() => item.tool_id.clone(),
        Some(item) => format!("{:?}:{}:{}", item.kind, item.title, item.text),
        None => format!("state:{state:?}"),
    }
}

fn plain_capture_to_cells(plain: &str) -> Vec<Vec<Cell>> {
    plain
        .lines()
        .map(|line| {
            line.chars()
                .map(|ch| Cell {
                    ch,
                    zerowidth: Vec::new(),
                    fg: Color::Default,
                    bg: Color::Default,
                    flags: Flags::default(),
                    underline: Color::Default,
                })
                .collect()
        })
        .collect()
}

fn plan_group_approval_steps(
    rows: &[Vec<Cell>],
    expected_prompt: &str,
    action: &GroupApprovalAction,
) -> Result<Vec<Vec<u8>>, String> {
    if matches!(
        action,
        GroupApprovalAction::QuestionChoice {
            multi_select: true,
            ..
        }
    ) {
        return Err(text::GRP_QUESTION_OPEN_HINT.get().to_owned());
    }
    let Some(detected) = krill_proto::screen::prompt::detect(rows) else {
        return Err(ctext::REQUEST_UNVERIFIED.get().to_owned());
    };
    match (detected, action) {
        (PromptKind::YesNo { prompt }, GroupApprovalAction::Permission { yes, .. }) => {
            let expected = if expected_prompt.trim().is_empty() {
                prompt
            } else {
                expected_prompt.to_owned()
            };
            krill_proto::screen::prompt::verify_and_plan(
                rows,
                &expected,
                &PromptReply::YesNo(*yes),
                false,
            )
            .map_err(|reason| format!("{} ({reason})", ctext::REQUEST_UNVERIFIED.get()))
        }
        (
            PromptKind::NumberedMenu {
                prompt,
                options,
                is_plan_approval,
                ..
            },
            GroupApprovalAction::Permission { yes, is_plan_exit },
        ) => {
            if options.is_empty() {
                return Err(ctext::REQUEST_UNVERIFIED.get().to_owned());
            }
            let choice_idx = if *yes {
                0
            } else {
                options
                    .iter()
                    .rposition(|opt| {
                        let lower = opt.label.to_ascii_lowercase();
                        lower == "no"
                            || lower.starts_with("no,")
                            || lower.contains("reject")
                            || lower.contains("cancel")
                            || lower.contains("keep planning")
                    })
                    .unwrap_or_else(|| options.len().saturating_sub(1))
            };
            let expected =
                if expected_prompt.trim().is_empty() || (*is_plan_exit && is_plan_approval) {
                    prompt
                } else {
                    expected_prompt.to_owned()
                };
            krill_proto::screen::prompt::verify_and_plan(
                rows,
                &expected,
                &PromptReply::Choice(choice_idx),
                false,
            )
            .map_err(|reason| format!("{} ({reason})", ctext::REQUEST_UNVERIFIED.get()))
        }
        (
            PromptKind::NumberedMenu {
                prompt, options, ..
            },
            GroupApprovalAction::QuestionChoice { index, label, .. },
        ) => {
            if options.get(*index).is_some_and(|opt| opt.is_other)
                || label.trim().eq_ignore_ascii_case("other")
            {
                return Err(text::GRP_QUESTION_OPEN_HINT.get().to_owned());
            }
            let expected = if expected_prompt.trim().is_empty() {
                prompt
            } else {
                expected_prompt.to_owned()
            };
            krill_proto::screen::prompt::verify_and_plan(
                rows,
                &expected,
                &PromptReply::Choice(*index),
                false,
            )
            .map_err(|reason| format!("{} ({reason})", ctext::REQUEST_UNVERIFIED.get()))
        }
        (PromptKind::YesNo { .. }, GroupApprovalAction::QuestionChoice { .. }) => {
            Err(ctext::REQUEST_UNVERIFIED.get().to_owned())
        }
    }
}

fn menu_heading(label: impl Into<SharedString>) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, cx| {
        let p = ui::palette(cx);
        div()
            .py_0p5()
            .text_size(ui::TEXT_XS)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.muted_foreground)
            .child(label.clone())
    })
    .disabled(true)
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn format_elapsed(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        text::GRP_ELAPSED_SEC.format(&[("s", &secs.to_string())])
    } else {
        let mins = secs / 60;
        let rem = secs % 60;
        text::GRP_ELAPSED_MIN_SEC.format(&[("m", &mins.to_string()), ("s", &rem.to_string())])
    }
}

/// Returns whether an existing group pane targets the same thread as `requested_tid`,
/// treating `None` as equivalent to its loaded `active_thread_id` or `default_tid`.
fn same_group_thread(
    existing_tid: Option<&str>,
    existing_active_tid: Option<&str>,
    requested_tid: Option<&str>,
    default_tid: Option<&str>,
) -> bool {
    let eff_existing = existing_tid.or(existing_active_tid).or(default_tid);
    let eff_requested = requested_tid.or(default_tid);
    match (eff_existing, eff_requested) {
        (Some(a), Some(b)) => a == b,
        (None, None) => true,
        _ => false,
    }
}

fn resolved_thread_id(key: &GroupRoomKey, state: Option<&RoomState>) -> Option<String> {
    key.thread_id.clone().or_else(|| {
        state
            .and_then(|r| r.room.as_ref())
            .and_then(|v| v.active_thread_id.clone())
    })
}

/// Returns `(display_body, is_clamped)` for a finished group bot turn.
/// When `expanded` is false and `body` has more than `TURN_COLLAPSE_LINE_LIMIT` lines,
/// returns the first `TURN_COLLAPSE_LINE_LIMIT` lines followed by an ellipsis (closing any
/// unclosed triple-backtick fence so markdown stays well-formed).
fn group_turn_display_body(body: &str, expanded: bool) -> (String, bool) {
    if expanded {
        return (body.to_owned(), false);
    }
    let mut lines = body.lines();
    let head: Vec<&str> = lines.by_ref().take(TURN_COLLAPSE_LINE_LIMIT).collect();
    let has_more_lines = lines.next().is_some();
    let mut preview = head.join("\n");
    let over_byte_limit = preview.len() > TURN_COLLAPSE_BYTE_LIMIT;
    if !has_more_lines && !over_byte_limit {
        return (body.to_owned(), false);
    }
    if over_byte_limit {
        let mut cut = TURN_COLLAPSE_BYTE_LIMIT;
        while cut > 0 && !preview.is_char_boundary(cut) {
            cut -= 1;
        }
        preview.truncate(cut);
    }
    let open_fences = preview
        .lines()
        .filter(|line| line.trim_start().starts_with("```"))
        .count();
    if !open_fences.is_multiple_of(2) {
        preview.push_str("\n```");
    }
    preview.push_str("\n…");
    (preview, true)
}

/// Merges a fresh latest-page poll into an existing room view so older messages previously
/// fetched via "Load earlier" (and the corresponding `has_earlier` flag) are preserved.
fn merge_polled_room(
    prev: Option<&BotGroupRoomView>,
    mut polled: BotGroupRoomView,
) -> BotGroupRoomView {
    let Some(prev) = prev else {
        return polled;
    };
    if let (Some(a), Some(b)) = (&prev.active_thread_id, &polled.active_thread_id)
        && a != b
    {
        return polled;
    }
    let Some(first_polled) = polled.messages.first() else {
        return polled;
    };
    let Some(overlap_idx) = prev
        .messages
        .iter()
        .position(|m| m.message_id == first_polled.message_id)
    else {
        return polled;
    };
    if overlap_idx == 0 {
        return polled;
    }
    let polled_ids: HashSet<&str> = polled
        .messages
        .iter()
        .map(|m| m.message_id.as_str())
        .collect();
    let mut merged: Vec<BotGroupMessage> = prev.messages[..overlap_idx]
        .iter()
        .filter(|m| {
            !m.message_id.starts_with(LOCAL_OPTIMISTIC_MSG_PREFIX)
                && !polled_ids.contains(m.message_id.as_str())
        })
        .cloned()
        .collect();
    merged.append(&mut polled.messages);
    polled.messages = merged;
    polled.has_earlier = prev.has_earlier;
    polled
}

fn invalidate_rooms_map(
    rooms: &mut HashMap<GroupRoomKey, RoomState>,
    host: Option<&HostId>,
    group_ids: Option<&[String]>,
) {
    let targeted = group_ids.filter(|ids| !ids.is_empty());
    for (k, room) in rooms.iter_mut() {
        if host.is_none_or(|h| &k.host == h)
            && targeted.is_none_or(|ids| ids.iter().any(|id| id == &k.group_id))
        {
            room.last_poll_ms = 0;
            room.poll_gen = room.poll_gen.wrapping_add(1);
            if room.loading {
                room.repoll_needed = true;
            }
        }
    }
}

impl Shell {
    pub(super) fn is_group_pane(&self, pane: PaneId) -> bool {
        self.layout.group_pane(pane).is_some()
    }

    pub(super) fn group_pane_has_focus(
        &self,
        pane: PaneId,
        window: &Window,
        cx: &gpui::App,
    ) -> bool {
        let Some(target) = self.layout.group_pane(pane) else {
            return false;
        };
        let key = GroupRoomKey {
            host: self.layout.host(pane).clone(),
            group_id: target.group_id.clone(),
            thread_id: target.thread_id.clone(),
        };
        self.bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|r| r.composer.as_ref())
            .is_some_and(|(c, _)| c.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(super) fn group_tab_title(&self, pane: PaneId) -> Option<String> {
        let target = self.layout.group_pane(pane)?;
        let host = self.layout.host(pane);
        let summary = self
            .sidebar_groups
            .iter()
            .find(|s| &s.host == host && s.group.id == target.group_id);
        let group_name = summary.map_or(target.group_id.as_str(), |s| s.group.name.as_str());
        if let Some(ref tid) = target.thread_id
            && let Some(thread) =
                summary.and_then(|s| s.threads.iter().find(|t| &t.thread_id == tid))
            && thread.title != "Main thread"
            && !thread.title.trim().is_empty()
        {
            let title = if thread.title == "New thread" {
                text::GRP_THREAD_NEW.get()
            } else {
                thread.title.as_str()
            };
            return Some(format!("{group_name} · {title}"));
        }
        Some(group_name.to_owned())
    }

    pub(super) fn invalidate_group_room(&mut self, host: &HostId, group_id: &str) {
        self.invalidate_group_rooms(Some(host), Some(&[group_id.to_owned()]));
    }

    /// Orca `#47523`: refresh only the specific group rooms whose state changed instead of
    /// polling every open room; `None` or an empty list invalidates all rooms on the host.
    pub(super) fn invalidate_group_rooms(
        &mut self,
        host: Option<&HostId>,
        group_ids: Option<&[String]>,
    ) {
        invalidate_rooms_map(&mut self.bot_ui.group_chat.rooms, host, group_ids);
    }

    pub(super) fn close_panes_for_group(
        &mut self,
        host: &HostId,
        group_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.bot_ui
            .group_chat
            .rooms
            .retain(|k, _| !(k.host == *host && k.group_id == group_id));
        let matching: Vec<PaneId> = self
            .layout
            .tabs()
            .iter()
            .flat_map(|t| {
                let mut leaves = Vec::new();
                t.root.leaves(&mut leaves);
                leaves
            })
            .filter(|p| {
                self.layout.host(*p) == host
                    && self
                        .layout
                        .group_pane(*p)
                        .is_some_and(|g| g.group_id == group_id)
            })
            .collect();
        let group_folder = std::path::PathBuf::from(format!("/.krill-group/{group_id}"));
        if self.active_workspace.as_ref().is_some_and(|ws| {
            &ws.host == host && krill_proto::path::equivalent(&ws.folder, &group_folder)
        }) {
            self.active_workspace = None;
        }
        if matching.is_empty() {
            return;
        }
        self.close_matching_panes(matching, cx);
    }

    /// Drops cached group chat room state (including composer `TextareaState` and subscriptions)
    /// for rooms that are no longer open in any layout pane and have no in-flight send/stop.
    pub(super) fn prune_group_chat_rooms(&mut self) {
        if self.bot_ui.group_chat.rooms.is_empty() {
            return;
        }
        let open_keys: HashSet<GroupRoomKey> = (0..self.layout.tabs().len())
            .flat_map(|tab_ix| self.layout.tab_panes(tab_ix))
            .filter_map(|pane| {
                let target = self.layout.group_pane(pane)?;
                let host = self.layout.host(pane).clone();
                Some(GroupRoomKey {
                    host,
                    group_id: target.group_id.clone(),
                    thread_id: target.thread_id.clone(),
                })
            })
            .collect();
        self.bot_ui.group_chat.rooms.retain(|key, state| {
            open_keys.contains(key)
                || state.sending
                || state.stopping_all
                || !state.stopping_bots.is_empty()
        });
    }

    #[cfg(all(test, unix))]
    pub(in crate::shell) fn open_bot_group(
        &mut self,
        group_id: &str,
        thread_id: Option<&str>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let host = self.launch_host.clone();
        self.open_bot_group_on(&host, group_id, thread_id, window, cx);
    }

    pub(in crate::shell) fn open_bot_group_on(
        &mut self,
        host: &HostId,
        group_id: &str,
        thread_id: Option<&str>,
        _window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let host = host.clone();
        self.dashboard = None;
        self.close_settings(None, cx);

        let target = GroupPaneTarget {
            group_id: group_id.to_owned(),
            thread_id: thread_id.map(str::to_owned),
        };
        let default_tid: Option<String> = self
            .bot_ui
            .group_chat
            .rooms
            .get(&GroupRoomKey {
                host: host.clone(),
                group_id: group_id.to_owned(),
                thread_id: None,
            })
            .and_then(|r| r.room.as_ref())
            .and_then(|v| {
                v.active_thread_id
                    .clone()
                    .or_else(|| v.threads.first().map(|t| t.thread_id.clone()))
            })
            .or_else(|| {
                self.sidebar_groups
                    .iter()
                    .find(|s| s.host == host && s.group.id == group_id)
                    .and_then(|s| s.threads.first().map(|t| t.thread_id.clone()))
            });
        let existing: Option<(PaneId, Option<String>)> =
            (0..self.layout.tabs().len()).find_map(|tab_idx| {
                self.layout.tab_panes(tab_idx).into_iter().find_map(|p| {
                    if self.layout.host(p) != &host {
                        return None;
                    }
                    let g = self.layout.group_pane(p)?;
                    if g.group_id != group_id {
                        return None;
                    }
                    let existing_active_tid = self
                        .bot_ui
                        .group_chat
                        .rooms
                        .get(&GroupRoomKey {
                            host: host.clone(),
                            group_id: group_id.to_owned(),
                            thread_id: g.thread_id.clone(),
                        })
                        .and_then(|r| r.room.as_ref())
                        .and_then(|v| v.active_thread_id.as_deref());
                    same_group_thread(
                        g.thread_id.as_deref(),
                        existing_active_tid,
                        target.thread_id.as_deref(),
                        default_tid.as_deref(),
                    )
                    .then(|| (p, g.thread_id.clone()))
                })
            });

        let (pane, key_thread_id) = if let Some((pane, existing_tid)) = existing {
            self.change(true, cx, |l| {
                if let Some(tab) = l.tab_of_pane(pane) {
                    l.activate(tab);
                }
                l.focus(pane);
            });
            (pane, existing_tid)
        } else {
            let mut opened = None;
            self.change(true, cx, |l| {
                l.new_tab_after(l.tabs().len().saturating_sub(1));
                if let Some(pane) = l.focused() {
                    if l.host(pane) != &host {
                        l.clear_launch(pane);
                    }
                    l.set_host(pane, host.clone());
                    l.set_group_pane(pane, Some(target.clone()));
                    opened = Some(pane);
                }
            });
            let Some(pane) = opened else {
                return;
            };
            (pane, target.thread_id)
        };

        let key = GroupRoomKey {
            host: host.clone(),
            group_id: group_id.to_owned(),
            thread_id: key_thread_id,
        };
        let entry = self.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
        entry.focus_composer = ComposerFocus::Focus;
        let mut seen_ms = now_unix_ms();
        if let Some(summary) = self
            .sidebar_groups
            .iter()
            .find(|s| s.host == host && s.group.id == group_id)
        {
            entry.reply_audience = summary.reply_audience.clone();
            if let Some(msg) = &summary.latest_message {
                seen_ms = seen_ms.max(msg.created_at_ms);
            }
        }
        self.mark_group_seen(&host, group_id, seen_ms);
        let _ = pane;
        self.poll_group_room(key, cx);
        self.ensure_group_poll_timer(cx);
        cx.notify();
    }

    pub(in crate::shell) fn mark_group_seen(
        &mut self,
        host: &HostId,
        group_id: &str,
        seen_ms: u64,
    ) {
        let entry = self
            .bot_ui
            .group_chat
            .last_seen_ms
            .entry((host.clone(), group_id.to_owned()))
            .or_insert(0);
        if seen_ms > *entry {
            *entry = seen_ms;
        }
    }

    pub(in crate::shell) fn group_is_unread(
        &self,
        host: &HostId,
        group_id: &str,
        summary: &krill_proto::bots::BotGroupSummary,
    ) -> bool {
        let Some(latest_ms) = latest_unread_bot_message_ms(summary) else {
            return false;
        };
        let seen_ms = self
            .bot_ui
            .group_chat
            .last_seen_ms
            .get(&(host.clone(), group_id.to_owned()))
            .copied()
            .unwrap_or(0);
        latest_ms > seen_ms
    }

    /// Immediately repolls any visible group chat rooms belonging to reconnected/invalidated
    /// remote hosts (`BOT-42`).
    pub(in crate::shell) fn repoll_visible_group_rooms_for_hosts(
        &mut self,
        hosts: &[HostId],
        cx: &mut Context<Self>,
    ) {
        let visible: Vec<GroupRoomKey> = self
            .layout
            .visible()
            .into_iter()
            .filter_map(|p| {
                let host = self.layout.host(p);
                if !hosts.contains(host) {
                    return None;
                }
                let g = self.layout.group_pane(p)?;
                Some(GroupRoomKey {
                    host: host.clone(),
                    group_id: g.group_id.clone(),
                    thread_id: g.thread_id.clone(),
                })
            })
            .collect();
        for key in visible {
            if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) {
                state.loading = false;
                state.active_poll_seq = None;
                state.loading_earlier = false;
                state.error = None;
                state.poll_gen = state.poll_gen.wrapping_add(1);
                state.load_gen = state.load_gen.wrapping_add(1);
            }
            self.poll_group_room(key, cx);
        }
    }

    pub(in crate::shell) fn create_and_open_group_thread_on(
        &mut self,
        host: &HostId,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bot_ui.group_chat.create_thread_task.is_some() {
            return;
        }
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        let window_handle = window.window_handle();
        let gid = group_id.clone();
        let launch_tab = self.layout.active();
        let launch_pane = self.layout.focused();
        let prior_threads: HashSet<String> = self
            .bot_ui
            .group_chat
            .rooms
            .iter()
            .filter(|(k, _)| &k.host == host && k.group_id == group_id)
            .filter_map(|(_, r)| r.room.as_ref())
            .flat_map(|rv| rv.threads.iter().map(|t| t.thread_id.clone()))
            .collect();
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::NewGroupThread {
                            group_id: gid,
                            title: None,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.bot_ui.group_chat.create_thread_task = None;
                // The user may have moved on while the RPC ran; open the thread only where they started.
                let same_context = !this.has_blocking_overlay()
                    && this.dashboard.is_none()
                    && this.layout.active() == launch_tab
                    && this.layout.focused() == launch_pane;
                match res {
                    Ok(BotRpcResponse::GroupView(view)) => {
                        let newest = view
                            .threads
                            .iter()
                            .find(|t| !prior_threads.contains(&t.thread_id))
                            .or_else(|| {
                                view.threads.iter().max_by_key(|t| {
                                    (t.created_at_ms, t.updated_at_ms, t.thread_id.as_str())
                                })
                            })
                            .map(|t| t.thread_id.clone());
                        let _ = window_handle;
                        if same_context {
                            this.open_bot_group_on(
                                &host_owned,
                                &group_id,
                                newest.as_deref(),
                                None,
                                cx,
                            );
                        }
                        this.refresh_bots_for_host(&host_owned, true, cx);
                    }
                    Ok(BotRpcResponse::GroupRoom(view)) => {
                        let newest = view
                            .active_thread_id
                            .clone()
                            .or_else(|| {
                                view.threads
                                    .iter()
                                    .find(|t| !prior_threads.contains(&t.thread_id))
                                    .map(|t| t.thread_id.clone())
                            })
                            .or_else(|| view.threads.first().map(|t| t.thread_id.clone()));
                        let _ = window_handle;
                        if same_context {
                            this.open_bot_group_on(
                                &host_owned,
                                &group_id,
                                newest.as_deref(),
                                None,
                                cx,
                            );
                        }
                        this.refresh_bots_for_host(&host_owned, true, cx);
                    }
                    Ok(_) => {
                        this.notice = Some(text::ERR_UNEXPECTED_DAEMON_RESPONSE.get().to_owned());
                    }
                    Err(err) => this.notice = Some(err),
                }
                cx.notify();
            })
            .ok();
        });
        self.bot_ui.group_chat.create_thread_task = Some(task);
    }

    fn ensure_group_poll_timer(&mut self, cx: &mut Context<Self>) {
        if self.bot_ui.group_chat.poll_timer.is_some() {
            return;
        }
        self.bot_ui.group_chat.poll_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(800))
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        let visible: Vec<GroupRoomKey> = this
                            .layout
                            .visible()
                            .into_iter()
                            .filter_map(|p| {
                                let g = this.layout.group_pane(p)?;
                                Some(GroupRoomKey {
                                    host: this.layout.host(p).clone(),
                                    group_id: g.group_id.clone(),
                                    thread_id: g.thread_id.clone(),
                                })
                            })
                            .collect();
                        if visible.is_empty() {
                            return false;
                        }
                        let now = now_unix_ms();
                        for key in visible {
                            let active = this.bot_ui.group_chat.rooms.get(&key).is_some_and(|r| {
                                r.sending
                                    || r.room.as_ref().is_some_and(|v| !v.active_turns.is_empty())
                                    || !r.member_items.is_empty()
                            });
                            let stale_ms = if active { 800 } else { 3000 };
                            let should_poll =
                                this.bot_ui.group_chat.rooms.get(&key).is_none_or(|r| {
                                    !r.loading && now.saturating_sub(r.last_poll_ms) >= stale_ms
                                });
                            if should_poll {
                                this.poll_group_room(key, cx);
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    this.update(cx, |this, _| {
                        this.bot_ui.group_chat.poll_timer = None;
                    })
                    .ok();
                    return;
                }
            }
        }));
    }

    fn active_group_member_sessions(
        &self,
        key: &GroupRoomKey,
        room: Option<&BotGroupRoomView>,
        cx: &gpui::App,
    ) -> Vec<SessionId> {
        let mut sessions: Vec<SessionId> = Vec::new();
        let active_tid = key
            .thread_id
            .as_deref()
            .or_else(|| room.and_then(|r| r.active_thread_id.as_deref()));
        if let Some(summary) = self
            .sidebar_groups
            .iter()
            .find(|s| s.host == key.host && s.group.id == key.group_id)
        {
            for t in &summary.active_turns {
                if active_tid.is_none_or(|tid| t.thread_id == tid)
                    && !sessions.contains(&t.session_id)
                {
                    sessions.push(t.session_id);
                }
            }
            let sidebar = self.sidebar.read(cx);
            for bid in &summary.group.bot_ids {
                if let Some(bot) = self
                    .sidebar_bots
                    .iter()
                    .find(|b| b.host == key.host && &b.id == bid)
                {
                    for s in &bot.sessions {
                        if !session_belongs_to_group(&s.label, &key.group_id, active_tid) {
                            continue;
                        }
                        let st = sidebar
                            .session_on(&key.host, s.session_id)
                            .map(|x| x.status.state);
                        if matches!(
                            st,
                            Some(AgentState::Working | AgentState::Waiting | AgentState::Blocked)
                        ) && !sessions.contains(&s.session_id)
                        {
                            sessions.push(s.session_id);
                        }
                    }
                }
            }
        }
        if let Some(room) = room {
            for t in &room.active_turns {
                if !sessions.contains(&t.session_id) {
                    sessions.push(t.session_id);
                }
            }
        }
        sessions
    }

    pub(in crate::shell) fn poll_group_room(&mut self, key: GroupRoomKey, cx: &mut Context<Self>) {
        // S-11: When the local daemon is down (`Link != Up`) or `bot_rpc_on` is unavailable,
        // surface `DAEMON_UNAVAILABLE` instead of silently leaving `room = None, error = None`
        // (which renders a misleading empty conversation).
        #[cfg(not(test))]
        let local_down = key.host.is_local() && self.link != super::Link::Up;
        #[cfg(test)]
        let local_down = false;
        let Some(rpc) = (!local_down).then(|| self.bot_rpc_on(&key.host)).flatten() else {
            let state = self.bot_ui.group_chat.rooms.entry(key).or_default();
            state.loading = false;
            if state.room.is_none() {
                state.error = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            }
            cx.notify();
            return;
        };
        let target_for_sessions = self.resolved_target_for_host(&key.host);
        let gid = key.group_id.clone();

        if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key)
            && state.loading
        {
            state.repoll_needed = true;
            return;
        }
        // Identify live/waiting/active member sessions to inspect via ChatPoll for turns & ApprovalDock.
        let sessions_to_poll = self.active_group_member_sessions(
            &key,
            self.bot_ui
                .group_chat
                .rooms
                .get(&key)
                .and_then(|s| s.room.as_ref()),
            cx,
        );
        let state = self.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
        let tid = resolved_thread_id(&key, Some(state));
        state.loading = true;
        state.repoll_needed = false;
        state.poll_seq = state.poll_seq.wrapping_add(1);
        let poll_seq = state.poll_seq;
        state.active_poll_seq = Some(poll_seq);
        let poll_gen = state.poll_gen;
        state.last_poll_ms = now_unix_ms();

        cx.spawn(async move |this, cx| {
            let (room_res, chat_items_map) = cx
                .background_executor()
                .spawn(async move {
                    let room_res = call_checked(
                        &rpc,
                        &BotRpcRequest::ReadGroupRoom {
                            group_id: gid,
                            thread_id: tid,
                            before_message_id: None,
                            limit: Some(ROOM_PAGE_LIMIT),
                        },
                    );
                    // Skip member ChatPoll calls when ReadGroupRoom already failed (`BOT-42`),
                    // and fan out remaining member polls with bounded concurrency (`P1-3`).
                    let map = if room_res.is_ok()
                        && !sessions_to_poll.is_empty()
                        && !matches!(
                            target_for_sessions,
                            super::bot_section::ResolvedHostTarget::Offline
                        ) {
                        let call = krill_app_core::resources::daemon_call_for(
                            target_for_sessions.into_target(),
                        );
                        poll_group_member_sessions(&sessions_to_poll, &call)
                    } else {
                        BTreeMap::new()
                    };
                    (room_res, map)
                })
                .await;

            this.update(cx, |this, cx| {
                let Some(state) = this.bot_ui.group_chat.rooms.get_mut(&key) else {
                    return;
                };
                // If a newer poll was explicitly launched (e.g. after reconnect), do not let this
                // superseded poll clear `loading` or consume `repoll_needed` for the active poll.
                if state.active_poll_seq != Some(poll_seq) {
                    return;
                }
                state.loading = false;
                state.active_poll_seq = None;
                let repoll = std::mem::take(&mut state.repoll_needed);
                if state.poll_gen != poll_gen {
                    if repoll {
                        this.poll_group_room(key, cx);
                    }
                    cx.notify();
                    return;
                }
                let had_room = state.room.is_some();
                let prev_tail = state.last_tail_message_id.clone().or_else(|| {
                    state
                        .room
                        .as_ref()
                        .and_then(|r| r.messages.last())
                        .map(|m| m.message_id.clone())
                });
                let prev_tail_sig = state.last_tail_sig.clone();
                let mut applied_snapshot = false;
                match room_res {
                    Ok(BotRpcResponse::GroupRoom(view)) => {
                        state.reply_audience = view.reply_audience.clone();
                        state.error = None;
                        let mut merged = merge_polled_room(state.room.as_ref(), view);
                        // CHAT-12 / S-04: Retain optimistic messages until the daemon snapshot
                        // includes the matching message_id or persisted owner body.
                        state.pending_optimistic_messages.retain(|pending| {
                            !merged
                                .messages
                                .iter()
                                .any(|m| optimistic_message_matches_server(pending, m))
                        });
                        for pending in &state.pending_optimistic_messages {
                            if !pending.message_id.starts_with(LOCAL_OPTIMISTIC_MSG_PREFIX) {
                                merged.messages.push(pending.clone());
                            }
                        }
                        state.room = Some(merged);
                        applied_snapshot = true;
                    }
                    Ok(BotRpcResponse::GroupView(old)) => {
                        // Graceful fallback if daemon predates ReadGroupRoom.
                        state.error = None;
                        let active_thread_id = old.threads.first().map(|t| t.thread_id.clone());
                        let fallback = BotGroupRoomView {
                            group: old.group,
                            reply_audience: state.reply_audience.clone(),
                            threads: old.threads,
                            active_thread_id,
                            messages: old.messages,
                            has_earlier: false,
                            active_turns: Vec::new(),
                        };
                        let mut merged = merge_polled_room(state.room.as_ref(), fallback);
                        state.pending_optimistic_messages.retain(|pending| {
                            !merged
                                .messages
                                .iter()
                                .any(|m| optimistic_message_matches_server(pending, m))
                        });
                        for pending in &state.pending_optimistic_messages {
                            if !pending.message_id.starts_with(LOCAL_OPTIMISTIC_MSG_PREFIX) {
                                merged.messages.push(pending.clone());
                            }
                        }
                        state.room = Some(merged);
                        applied_snapshot = true;
                    }
                    Ok(_) => {
                        state.error = Some(text::ERR_UNEXPECTED_DAEMON_RESPONSE.get().to_owned());
                    }
                    Err(err) => state.error = Some(err),
                }
                if applied_snapshot {
                    if let Some(rv) = &state.room {
                        if rv.active_turns.is_empty() {
                            state.stopping_all = false;
                            state.stopping_bots.clear();
                        } else {
                            state
                                .stopping_bots
                                .retain(|bid| rv.active_turns.iter().any(|t| &t.bot_id == bid));
                        }
                    }
                    // Drop cached member items for sessions that are no longer active so the room
                    // returns to idle polling cadence (3s) and never surfaces stale prompts.
                    let active_sids: HashSet<SessionId> = this
                        .active_group_member_sessions(
                            &key,
                            this.bot_ui
                                .group_chat
                                .rooms
                                .get(&key)
                                .and_then(|r| r.room.as_ref()),
                            cx,
                        )
                        .into_iter()
                        .collect();
                    let is_focused = this.layout.focused().is_some_and(|p| {
                        this.layout.host(p) == &key.host
                            && this
                                .layout
                                .group_pane(p)
                                .is_some_and(|g| g.group_id == key.group_id)
                    });
                    let mut focused_seen_ms = None;
                    if let Some(state) = this.bot_ui.group_chat.rooms.get_mut(&key) {
                        for (sid, items) in chat_items_map {
                            if active_sids.contains(&sid) {
                                state.member_items.insert(sid, items);
                            }
                        }
                        state
                            .member_items
                            .retain(|sid, _| active_sids.contains(sid));
                        let next_tail_msg = state.room.as_ref().and_then(|r| r.messages.last());
                        let next_tail = next_tail_msg.map(|m| m.message_id.clone());
                        // S-18: Aggregate live streaming previews across ALL active turns so
                        // parallel bot replies keep auto-scrolling as any turn grows.
                        let live_preview_len: usize = state.room.as_ref().map_or(0, |r| {
                            r.active_turns
                                .iter()
                                .filter_map(|t| state.member_items.get(&t.session_id))
                                .map(|items| {
                                    items.len().saturating_add(
                                        live_preview_from_items(items).map_or(0, |s| s.len()),
                                    )
                                })
                                .sum()
                        });
                        let next_tail_sig = next_tail_msg
                            .map(|m| (m.message_id.clone(), m.body.len(), live_preview_len));
                        if is_focused && let Some(m) = next_tail_msg {
                            focused_seen_ms = Some(m.created_at_ms);
                        }
                        if !had_room {
                            state.follow_paused = false;
                            state.initial_scrolled.set(true);
                            state.load_earlier_scroll.cancel();
                            state.scroll_to_bottom();
                        } else if (next_tail != prev_tail || next_tail_sig != prev_tail_sig)
                            && next_tail.is_some()
                            && !state.loading_earlier
                            && !state.load_earlier_scroll.is_active()
                        {
                            if !state.follow_paused && state.is_following_tail() {
                                state.scroll_to_bottom();
                            } else {
                                state.follow_paused = true;
                            }
                        }
                        state.last_tail_message_id = next_tail;
                        state.last_tail_sig = next_tail_sig;
                    }
                    if let Some(seen_ms) = focused_seen_ms {
                        this.mark_group_seen(&key.host, &key.group_id, seen_ms);
                    }
                }
                if repoll {
                    this.poll_group_room(key, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn load_earlier_group_messages(
        &mut self,
        key: GroupRoomKey,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.host) else {
            return;
        };
        let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) else {
            return;
        };
        if state.loading_earlier {
            return;
        }
        let Some(anchor) = state
            .room
            .as_ref()
            .and_then(|r| r.messages.first())
            .map(|m| m.message_id.clone())
        else {
            return;
        };
        state.loading_earlier = true;
        state.load_gen = state.load_gen.wrapping_add(1);
        let load_gen = state.load_gen;
        let poll_gen = state.poll_gen;
        state.action_error = None;
        state.follow_paused = true;
        state.load_earlier_scroll.cancel();
        let gid = key.group_id.clone();
        let tid = resolved_thread_id(&key, Some(state));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::ReadGroupRoom {
                            group_id: gid,
                            thread_id: tid,
                            before_message_id: Some(anchor),
                            limit: Some(ROOM_PAGE_LIMIT),
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(state) = this.bot_ui.group_chat.rooms.get_mut(&key) else {
                    return;
                };
                // P1-3: Never let a superseded pagination response clear `loading_earlier` for a
                // newer request or prepend messages into a cleared/reloaded thread.
                if state.load_gen != load_gen {
                    return;
                }
                state.loading_earlier = false;
                if state.poll_gen != poll_gen {
                    state.load_earlier_scroll.cancel();
                    cx.notify();
                    return;
                }
                let mut added_earlier = false;
                match res {
                    Ok(BotRpcResponse::GroupRoom(earlier)) => {
                        if let Some(room) = &mut state.room {
                            let same_thread = room
                                .active_thread_id
                                .as_deref()
                                .zip(earlier.active_thread_id.as_deref())
                                .is_none_or(|(a, b)| a == b);
                            if same_thread {
                                let existing_ids: HashSet<&str> = room
                                    .messages
                                    .iter()
                                    .map(|m| m.message_id.as_str())
                                    .collect();
                                let mut merged: Vec<BotGroupMessage> = earlier
                                    .messages
                                    .into_iter()
                                    .filter(|m| !existing_ids.contains(m.message_id.as_str()))
                                    .collect();
                                added_earlier = !merged.is_empty();
                                merged.append(&mut room.messages);
                                room.messages = merged;
                                room.has_earlier = earlier.has_earlier;
                            }
                        }
                    }
                    Ok(_) => {
                        state.action_error =
                            Some(text::ERR_UNEXPECTED_DAEMON_RESPONSE.get().to_owned());
                    }
                    Err(err) => {
                        state.action_error = Some(err);
                    }
                }
                if added_earlier {
                    state
                        .load_earlier_scroll
                        .arm(f32::from(state.scroll.max_offset().y));
                } else {
                    state.load_earlier_scroll.cancel();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn ensure_group_composer(
        &mut self,
        key: &GroupRoomKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        let entry = self.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
        if let Some((input, _)) = &entry.composer {
            let input = input.clone();
            let focus_now = std::mem::take(&mut entry.focus_composer) == ComposerFocus::Focus;
            krill_app_core::i18n::sync_textarea_placeholder(
                &input,
                text::GRP_COMPOSER_HINT.get(),
                window,
                cx,
            );
            if focus_now {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
            return input;
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .submit_on_enter(true)
                .placeholder(text::GRP_COMPOSER_HINT.get())
        });
        let sub_key = key.clone();
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let (val, cursor) = {
                        let s = state.read(cx);
                        (s.value().to_string(), s.cursor())
                    };
                    let members = this.group_members_for_key(&sub_key);
                    let active = mention_query_at_cursor(&val, cursor, &members);
                    let mut visual_changed = false;
                    if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&sub_key) {
                        let was_empty = room.draft.trim().is_empty();
                        let prev_active =
                            mention_query_at_cursor(&room.draft, room.draft.len(), &members);
                        let prev_dismissed = room.mention_dismissed_at.clone();
                        let next_dismissed = retain_mention_dismissal(
                            room.mention_dismissed_at.take(),
                            active.as_ref().map(|(at, _, q)| (*at, q.as_str())),
                        );
                        let is_empty = val.trim().is_empty();
                        visual_changed = was_empty != is_empty
                            || active.is_some()
                            || prev_active.is_some()
                            || prev_dismissed != next_dismissed;
                        room.draft = val;
                        room.mention_dismissed_at = next_dismissed;
                        room.mention_selected = 0;
                        room.mention_scroll.scroll_to_item(0);
                    }
                    if visual_changed {
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { shift: false, .. } => {
                    if Self::chat_input_is_composing(state, window, cx) {
                        return;
                    }
                    if this.accept_active_group_mention(&sub_key, state, window, cx) {
                        return;
                    }
                    this.send_group_composer_message(sub_key.clone(), window, cx);
                }
                _ => {}
            },
        );
        let initial_draft = entry.draft.clone();
        let focus_now = std::mem::take(&mut entry.focus_composer) == ComposerFocus::Focus;
        if !initial_draft.is_empty() || focus_now {
            let cursor_pos = byte_offset_to_position(&initial_draft, initial_draft.len());
            input.update(cx, |s, cx| {
                if !initial_draft.is_empty() {
                    s.set_value(initial_draft, window, cx);
                    s.set_cursor_position(cursor_pos, window, cx);
                }
                if focus_now {
                    s.focus(window, cx);
                }
            });
        }
        entry.composer = Some((input.clone(), sub));
        input
    }

    fn group_members_for_key(&self, key: &GroupRoomKey) -> Vec<SidebarBot> {
        let group = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .and_then(|r| r.room.as_ref())
            .map(|rv| &rv.group)
            .or_else(|| {
                self.sidebar_groups
                    .iter()
                    .find(|s| s.host == key.host && s.group.id == key.group_id)
                    .map(|s| &s.group)
            });
        group
            .map(|g| {
                g.bot_ids
                    .iter()
                    .filter_map(|id| {
                        self.sidebar_bots
                            .iter()
                            .find(|b| b.host == key.host && &b.id == id)
                            .cloned()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn sync_group_mention_cursor(&mut self, key: &GroupRoomKey, cx: &mut Context<Self>) {
        let Some((draft, cursor)) = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .and_then(|r| r.composer.as_ref())
            .map(|(inp, _)| {
                let st = inp.read(cx);
                (st.value().to_string(), st.cursor())
            })
        else {
            return;
        };
        let members = self.group_members_for_key(key);
        let active = mention_query_at_cursor(&draft, cursor, &members);
        if let Some(room) = self.bot_ui.group_chat.rooms.get_mut(key) {
            room.mention_dismissed_at = retain_mention_dismissal(
                room.mention_dismissed_at.take(),
                active.as_ref().map(|(at, _, q)| (*at, q.as_str())),
            );
        }
        cx.notify();
    }

    fn active_group_mention(
        &self,
        key: &GroupRoomKey,
        draft: &str,
        cursor: usize,
        members: &[SidebarBot],
    ) -> Option<(usize, usize, Vec<MentionCandidate>)> {
        let (at_pos, cursor_byte, query) = mention_query_at_cursor(draft, cursor, members)?;
        if self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .and_then(|r| r.mention_dismissed_at.as_ref())
            .is_some_and(|(at, dismissed_q)| *at == at_pos && dismissed_q == &query)
        {
            return None;
        }
        let candidates = mention_candidates(&query, members);
        if candidates.is_empty() {
            return None;
        }
        Some((at_pos, cursor_byte, candidates))
    }

    fn apply_group_mention(
        &mut self,
        key: &GroupRoomKey,
        input: &Entity<TextareaState>,
        span: std::ops::Range<usize>,
        handle: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |s, cx| {
            gpui::EntityInputHandler::unmark_text(s, window, cx);
        });
        let draft = input.read(cx).value().to_string();
        let (next, new_cursor_byte) = splice_mention_token(&draft, span.start, span.end, handle);
        let pos = byte_offset_to_position(&next, new_cursor_byte);
        input.update(cx, |s, cx| {
            s.set_value(next.clone(), window, cx);
            s.set_cursor_position(pos, window, cx);
            s.focus(window, cx);
        });
        if let Some(r) = self.bot_ui.group_chat.rooms.get_mut(key) {
            r.draft = next;
            r.mention_selected = 0;
            r.mention_dismissed_at = None;
        }
        cx.notify();
    }

    fn accept_active_group_mention(
        &mut self,
        key: &GroupRoomKey,
        input: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let draft = input.read(cx).value().to_string();
        let cursor = input.read(cx).cursor();
        let members = self.group_members_for_key(key);
        let Some((at_pos, cursor_byte, candidates)) =
            self.active_group_mention(key, &draft, cursor, &members)
        else {
            return false;
        };
        let selected = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .map_or(0, |r| r.mention_selected)
            .min(candidates.len().saturating_sub(1));
        let handle = candidates[selected].handle.clone();
        self.apply_group_mention(key, input, at_pos..cursor_byte, &handle, window, cx);
        true
    }

    pub(super) fn prepend_reply_mention(
        &mut self,
        key: &GroupRoomKey,
        handle: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.ensure_group_composer(key, window, cx);
        let mention = format!("@{handle} ");
        let current = input.read(cx).value().to_string();
        let next = if current
            .to_ascii_lowercase()
            .starts_with(&mention.to_ascii_lowercase())
        {
            current
        } else {
            format!("{mention}{current}")
        };
        let cursor_pos = byte_offset_to_position(&next, next.len());
        input.update(cx, |s, cx| {
            s.set_value(next.clone(), window, cx);
            s.set_cursor_position(cursor_pos, window, cx);
            s.focus(window, cx);
        });
        if let Some(room) = self.bot_ui.group_chat.rooms.get_mut(key) {
            room.draft = next;
        }
        cx.notify();
    }

    pub(super) fn set_group_reply_audience(
        &mut self,
        key: GroupRoomKey,
        audience: BotGroupReplyAudience,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.host) else {
            let state = self.bot_ui.group_chat.rooms.entry(key).or_default();
            state.action_error = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let state = self.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
        let prev_room_audience = state.reply_audience.clone();
        state.reply_audience = audience.clone();
        state.action_error = None;
        state.no_reply_hint = None;
        state.poll_gen = state.poll_gen.wrapping_add(1);
        state.audience_gen = state.audience_gen.wrapping_add(1);
        let audience_gen = state.audience_gen;
        let prev_sidebar_audience = self
            .sidebar_groups
            .iter_mut()
            .find(|s| s.host == key.host && s.group.id == key.group_id)
            .map(|s| {
                let prev = s.reply_audience.clone();
                s.reply_audience = audience.clone();
                prev
            });
        cx.notify();
        let gid = key.group_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::SetGroupReplyAudience {
                            group_id: gid,
                            audience,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(err) = res {
                    // P1-3: Ignore stale rollback if a newer audience change superseded this RPC.
                    let is_current = this
                        .bot_ui
                        .group_chat
                        .rooms
                        .get(&key)
                        .is_some_and(|room| room.audience_gen == audience_gen);
                    if !is_current {
                        return;
                    }
                    if let Some(prev) = prev_sidebar_audience
                        && let Some(s) = this
                            .sidebar_groups
                            .iter_mut()
                            .find(|s| s.host == key.host && s.group.id == key.group_id)
                    {
                        s.reply_audience = prev;
                    }
                    if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key) {
                        room.reply_audience = prev_room_audience;
                        room.action_error = Some(err);
                        room.poll_gen = room.poll_gen.wrapping_add(1);
                        this.poll_group_room(key, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn send_group_composer_message(
        &mut self,
        key: GroupRoomKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_group_composer_message_with_ime(key, false, window, cx);
    }

    pub(super) fn send_group_composer_message_from_click(
        &mut self,
        key: GroupRoomKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_group_composer_message_with_ime(key, true, window, cx);
    }

    /// Executes `ClearGroupThread` for a focused group chat pane (`S-15`: `Cmd+K` / `ClearPane`).
    pub(super) fn clear_group_pane_thread(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.layout.group_pane(pane).cloned() else {
            return;
        };
        let key = GroupRoomKey {
            host: self.layout.host(pane).clone(),
            group_id: target.group_id,
            thread_id: target.thread_id,
        };
        let Some(rpc) = self.bot_rpc_on(&key.host) else {
            let state = self.bot_ui.group_chat.rooms.entry(key).or_default();
            state.action_error = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let input = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|s| s.composer.as_ref().map(|(c, _)| c.clone()));
        let state = self.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
        if state.sending {
            return;
        }
        state.sending = true;
        state.action_error = None;
        state.no_reply_hint = None;
        let tid = resolved_thread_id(&key, Some(state));
        Self::clear_group_thread_for_key(key, tid, rpc, input, None, window, cx);
    }

    fn clear_group_thread_for_key(
        key: GroupRoomKey,
        tid: Option<String>,
        rpc: krill_bots_ui::bots::BotRpcCall,
        input: Option<Entity<TextareaState>>,
        sent_draft: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gid = key.group_id.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::ClearGroupThread {
                            group_id: gid,
                            thread_id: tid,
                        },
                    )
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let had_focus = input.as_ref().is_some_and(|inp| {
                    gpui::Focusable::focus_handle(inp.read(cx), cx).is_focused(window)
                });
                let mut restore_draft: Option<String> = None;
                let mut preserved_draft = String::new();
                let mut rotated_view: Option<(String, BotGroupRoomView)> = None;
                if let Some(room_state) = this.bot_ui.group_chat.rooms.get_mut(&key) {
                    room_state.sending = false;
                    room_state.poll_gen = room_state.poll_gen.wrapping_add(1);
                    match res {
                        Ok(BotRpcResponse::GroupRoom(view)) => {
                            preserved_draft.clone_from(&room_state.draft);
                            let rotates = view.active_thread_id.as_deref().is_some_and(|tid| {
                                key.thread_id.is_some() && key.thread_id.as_deref() != Some(tid)
                            });
                            if rotates && let Some(fresh_tid) = view.active_thread_id.clone() {
                                rotated_view = Some((fresh_tid, view));
                            } else {
                                room_state.reply_audience = view.reply_audience.clone();
                                room_state.room = Some(view);
                                room_state.loading_earlier = false;
                                room_state.load_gen = room_state.load_gen.wrapping_add(1);
                                room_state.pending_optimistic_messages.clear();
                                room_state.expanded_turns.clear();
                                room_state.member_items.clear();
                                room_state.approval_in_flight.clear();
                                room_state.stopping_all = false;
                                room_state.stopping_bots.clear();
                                room_state.follow_paused = false;
                                room_state.load_earlier_scroll.cancel();
                                room_state.last_tail_message_id = None;
                                room_state.last_tail_sig = None;
                                room_state.initial_scrolled.set(false);
                                room_state.error = None;
                                room_state.no_reply_hint = None;
                            }
                        }
                        Ok(_) => {
                            tracing::warn!(
                                host = %key.host,
                                group_id = %key.group_id,
                                "clear group thread returned unexpected daemon response"
                            );
                            room_state.action_error = Some(
                                text::GRP_SEND_FAILED
                                    .format(&[("err", text::ERR_UNEXPECTED_DAEMON_RESPONSE.get())]),
                            );
                            if let Some(ref draft) = sent_draft
                                && let Some(restored) =
                                    draft_to_restore_after_failed_send(&room_state.draft, draft)
                            {
                                room_state.draft.clone_from(&restored);
                                restore_draft = Some(restored);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                host = %key.host,
                                group_id = %key.group_id,
                                error = %err,
                                "clear group thread failed"
                            );
                            room_state.action_error =
                                Some(text::GRP_SEND_FAILED.format(&[("err", &err)]));
                            if let Some(ref draft) = sent_draft
                                && let Some(restored) =
                                    draft_to_restore_after_failed_send(&room_state.draft, draft)
                            {
                                room_state.draft.clone_from(&restored);
                                restore_draft = Some(restored);
                            }
                        }
                    }
                }
                if let Some(restored) = restore_draft
                    && let Some(inp) = input
                {
                    let cursor_pos = byte_offset_to_position(&restored, restored.len());
                    inp.update(cx, |s, cx| {
                        s.set_value(restored, window, cx);
                        s.set_cursor_position(cursor_pos, window, cx);
                    });
                }
                let host = key.host.clone();
                let next_key = if let Some((fresh_tid, view)) = rotated_view {
                    let target_gid = key.group_id.clone();
                    let fresh_tid_owned = fresh_tid.clone();
                    this.change(true, cx, |l| {
                        let panes: Vec<PaneId> =
                            (0..l.tabs().len()).flat_map(|i| l.tab_panes(i)).collect();
                        for p in panes {
                            if l.host(p) == &key.host
                                && l.group_pane(p).is_some_and(|g| {
                                    g.group_id == target_gid && g.thread_id == key.thread_id
                                })
                            {
                                l.set_group_pane(
                                    p,
                                    Some(GroupPaneTarget {
                                        group_id: target_gid.clone(),
                                        thread_id: Some(fresh_tid_owned.clone()),
                                    }),
                                );
                            }
                        }
                    });
                    let next_key = GroupRoomKey {
                        host: key.host.clone(),
                        group_id: key.group_id.clone(),
                        thread_id: Some(fresh_tid),
                    };
                    this.voice.rebind_target(
                        &super::voice::VoiceComposerTarget::Group(key.clone()),
                        &super::voice::VoiceComposerTarget::Group(next_key.clone()),
                    );
                    let next_composer = {
                        let next_room = this
                            .bot_ui
                            .group_chat
                            .rooms
                            .entry(next_key.clone())
                            .or_default();
                        next_room.sending = false;
                        next_room.loading_earlier = false;
                        next_room.poll_gen = next_room.poll_gen.wrapping_add(1);
                        next_room.load_gen = next_room.load_gen.wrapping_add(1);
                        next_room.reply_audience = view.reply_audience.clone();
                        next_room.room = Some(view);
                        next_room.pending_optimistic_messages.clear();
                        next_room.draft.clone_from(&preserved_draft);
                        next_room.expanded_turns.clear();
                        next_room.member_items.clear();
                        next_room.approval_in_flight.clear();
                        next_room.stopping_all = false;
                        next_room.stopping_bots.clear();
                        next_room.follow_paused = false;
                        next_room.load_earlier_scroll.cancel();
                        next_room.last_tail_message_id = None;
                        next_room.last_tail_sig = None;
                        next_room.initial_scrolled.set(false);
                        next_room.error = None;
                        next_room.action_error = None;
                        next_room.no_reply_hint = None;
                        if had_focus {
                            next_room.focus_composer = ComposerFocus::Focus;
                        }
                        next_room.composer.as_ref().map(|(inp, _)| inp.clone())
                    };
                    if let Some(inp) = next_composer {
                        let cursor_pos =
                            byte_offset_to_position(&preserved_draft, preserved_draft.len());
                        inp.update(cx, |s, cx| {
                            s.set_value(preserved_draft, window, cx);
                            s.set_cursor_position(cursor_pos, window, cx);
                            if had_focus {
                                s.focus(window, cx);
                            }
                        });
                    }
                    let old_still_open = (0..this.layout.tabs().len())
                        .flat_map(|i| this.layout.tab_panes(i))
                        .any(|p| {
                            this.layout.host(p) == &key.host
                                && this.layout.group_pane(p).is_some_and(|g| {
                                    g.group_id == key.group_id && g.thread_id == key.thread_id
                                })
                        });
                    if !old_still_open {
                        this.bot_ui.group_chat.rooms.remove(&key);
                    }
                    next_key
                } else {
                    key.clone()
                };
                this.poll_group_room(next_key, cx);
                this.refresh_bots_for_host(&host, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn send_group_composer_message_with_ime(
        &mut self,
        key: GroupRoomKey,
        unmark_ime: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.host) else {
            let state = self.bot_ui.group_chat.rooms.entry(key).or_default();
            state.action_error = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let input = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|s| s.composer.as_ref().map(|(c, _)| c.clone()));
        // CHAT-13: Clicking Send commits active Korean IME composition before reading the
        // textarea value (matching 1:1 chat `CHAT-16`), and reads directly from `TextareaState`.
        if let Some(ref inp) = input {
            if unmark_ime {
                inp.update(cx, |s, cx| {
                    gpui::EntityInputHandler::unmark_text(s, window, cx);
                });
            }
            if Self::chat_input_is_composing(inp, window, cx) {
                return;
            }
            let live_val = inp.read(cx).value().to_string();
            if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) {
                state.draft = live_val;
            }
        }
        let members_snapshot = self.group_members_for_key(&key);
        let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) else {
            return;
        };
        let text_body = state.draft.trim().to_owned();
        if text_body.is_empty() || state.sending {
            return;
        }
        let audience = state.reply_audience.clone();
        let sent_draft = state.draft.clone();
        state.sending = true;
        state.action_error = None;
        state.no_reply_hint = None;
        // DESK-19: Clear the composer optimistically so typing a follow-up while the RPC is in
        // flight starts from a clean box; restore `sent_draft` on error only if still empty.
        state.draft.clear();
        state.mention_dismissed_at = None;
        state.mention_selected = 0;
        let gid = key.group_id.clone();
        let tid = resolved_thread_id(&key, Some(state));
        if let Some(ref inp) = input {
            inp.update(cx, |s, cx| s.set_value("", window, cx));
        }

        // Intercept `/clear` as a local group-thread reset (`BOT-05`) rather than posting literal
        // `"/clear"` as an owner message to member bots.
        if text_body.eq_ignore_ascii_case("/clear") {
            Self::clear_group_thread_for_key(key, tid, rpc, input, Some(sent_draft), window, cx);
            return;
        }

        // S-04: Append a local optimistic owner bubble BEFORE invoking the RPC so the user's
        // message never vanishes while bots cold-start, and reconcile by id/body on reply/poll.
        self.bot_ui.group_chat.next_optimistic_seq =
            self.bot_ui.group_chat.next_optimistic_seq.wrapping_add(1);
        let opt_id = format!(
            "{LOCAL_OPTIMISTIC_MSG_PREFIX}{}",
            self.bot_ui.group_chat.next_optimistic_seq
        );
        let opt_created_ms = now_unix_ms();
        let opt_mentions = extract_draft_mentions(&text_body, &members_snapshot);
        if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) {
            state
                .pending_optimistic_messages
                .push(krill_proto::bots::BotGroupMessage {
                    message_id: opt_id.clone(),
                    group_id: gid.clone(),
                    thread_id: tid.clone().unwrap_or_else(|| "main".to_owned()),
                    sender_id: "owner".to_owned(),
                    sender_name: text::GRP_YOU_SENDER.get().to_owned(),
                    body: text_body.clone(),
                    mentions: opt_mentions,
                    created_at_ms: opt_created_ms,
                    in_progress: false,
                });
            state.follow_paused = false;
            state.load_earlier_scroll.cancel();
            state.initial_scrolled.set(true);
            state.scroll_to_bottom();
        }

        let voice_text = text_body.clone();
        self.notify_voice_sent(
            &super::voice::VoiceComposerTarget::Group(key.clone()),
            &voice_text,
            cx,
        );
        cx.notify();

        let sent_audience = audience.clone();
        cx.spawn_in(window, async move |this, cx| {
            enum GroupSendOutcome {
                Posted {
                    message: krill_proto::bots::BotGroupMessage,
                    dispatched_bots: Vec<BotId>,
                },
                ConfirmedAfterTimeout(BotGroupRoomView),
                Unexpected,
                Failed(String),
            }
            let res = cx
                .background_executor()
                .spawn(async move {
                    let rpc_verify = rpc.clone();
                    let gid_verify = gid.clone();
                    let tid_verify = tid.clone();
                    let body_verify = text_body.clone();
                    match call_checked(
                        &rpc,
                        &BotRpcRequest::SendGroupMessageWithAudience {
                            group_id: gid,
                            thread_id: tid,
                            sender: "owner".to_owned(),
                            text: text_body,
                            audience,
                        },
                    ) {
                        Ok(BotRpcResponse::GroupMessagePosted {
                            message,
                            dispatched_bots,
                        }) => GroupSendOutcome::Posted {
                            message,
                            dispatched_bots,
                        },
                        Ok(_) => GroupSendOutcome::Unexpected,
                        Err(err) if is_group_send_timeout_error(&err) => {
                            // S-04: Multi-bot cold starts can outlast the client RPC timeout AFTER
                            // `krilld` already persisted the owner message. Verify via a room read
                            // before surfacing a failure or restoring the draft for a duplicate resend.
                            if let Ok(BotRpcResponse::GroupRoom(view)) = call_checked(
                                &rpc_verify,
                                &BotRpcRequest::ReadGroupRoom {
                                    group_id: gid_verify,
                                    thread_id: tid_verify,
                                    before_message_id: None,
                                    limit: Some(20),
                                },
                            ) && view.messages.iter().any(|m| {
                                m.sender_id == "owner"
                                    && m.body.trim() == body_verify.trim()
                                    && m.created_at_ms.saturating_add(15_000) >= opt_created_ms
                            }) {
                                return GroupSendOutcome::ConfirmedAfterTimeout(view);
                            }
                            GroupSendOutcome::Failed(err)
                        }
                        Err(err) => GroupSendOutcome::Failed(err),
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let members_now = this.group_members_for_key(&key);
                let mut restore_draft: Option<String> = None;
                if let Some(room_state) = this.bot_ui.group_chat.rooms.get_mut(&key) {
                    room_state.sending = false;
                    room_state.poll_gen = room_state.poll_gen.wrapping_add(1);
                    room_state
                        .pending_optimistic_messages
                        .retain(|m| m.message_id != opt_id);
                    if let Some(room) = &mut room_state.room {
                        room.messages.retain(|m| m.message_id != opt_id);
                    }
                    match res {
                        GroupSendOutcome::Posted {
                            message,
                            dispatched_bots,
                        } => {
                            // S-03: Surface an actionable inline hint when zero bots were dispatched
                            // (e.g. default `Mentions` mode without `@`, or paused targets).
                            room_state.no_reply_hint = if dispatched_bots.is_empty() {
                                Some(classify_no_reply_hint(
                                    &sent_audience,
                                    &message.mentions,
                                    &members_now,
                                ))
                            } else {
                                None
                            };
                            if let Some(room) = &mut room_state.room {
                                room.active_thread_id
                                    .get_or_insert_with(|| message.thread_id.clone());
                                let posted_id = message.message_id.clone();
                                if !room
                                    .messages
                                    .iter()
                                    .any(|m| m.message_id == message.message_id)
                                {
                                    room.messages.push(message);
                                }
                                room_state.follow_paused = false;
                                room_state.load_earlier_scroll.cancel();
                                room_state.last_tail_message_id = Some(posted_id);
                                room_state.initial_scrolled.set(true);
                                room_state.scroll_to_bottom();
                            } else {
                                // CHAT-12: Buffer the posted message until initial `ReadGroupRoom`
                                // finishes so the message renders immediately and never disappears.
                                if !room_state
                                    .pending_optimistic_messages
                                    .iter()
                                    .any(|m| m.message_id == message.message_id)
                                {
                                    room_state.pending_optimistic_messages.push(message);
                                }
                                room_state.follow_paused = false;
                                room_state.load_earlier_scroll.cancel();
                            }
                        }
                        GroupSendOutcome::ConfirmedAfterTimeout(view) => {
                            tracing::warn!(
                                host = %key.host,
                                group_id = %key.group_id,
                                "group message send timed out on RPC, but daemon already persisted message; reconciled cleanly"
                            );
                            room_state.action_error = None;
                            room_state.error = None;
                            room_state.reply_audience = view.reply_audience.clone();
                            let merged = merge_polled_room(room_state.room.as_ref(), view);
                            room_state.last_tail_message_id =
                                merged.messages.last().map(|m| m.message_id.clone());
                            room_state.room = Some(merged);
                            room_state.follow_paused = false;
                            room_state.load_earlier_scroll.cancel();
                            room_state.initial_scrolled.set(true);
                            room_state.scroll_to_bottom();
                        }
                        GroupSendOutcome::Unexpected => {
                            tracing::warn!(
                                host = %key.host,
                                group_id = %key.group_id,
                                "group message send returned unexpected daemon response"
                            );
                            room_state.action_error = Some(
                                text::GRP_SEND_FAILED
                                    .format(&[("err", text::ERR_UNEXPECTED_DAEMON_RESPONSE.get())]),
                            );
                            if let Some(restored) =
                                draft_to_restore_after_failed_send(&room_state.draft, &sent_draft)
                            {
                                room_state.draft.clone_from(&restored);
                                restore_draft = Some(restored);
                            }
                        }
                        GroupSendOutcome::Failed(err) => {
                            tracing::warn!(
                                host = %key.host,
                                group_id = %key.group_id,
                                error = %err,
                                "group message send failed"
                            );
                            room_state.action_error =
                                Some(text::GRP_SEND_FAILED.format(&[("err", &err)]));
                            if let Some(restored) =
                                draft_to_restore_after_failed_send(&room_state.draft, &sent_draft)
                            {
                                room_state.draft.clone_from(&restored);
                                restore_draft = Some(restored);
                            }
                        }
                    }
                }
                if let Some(restored) = restore_draft
                    && let Some(inp) = input
                {
                    let cursor_pos = byte_offset_to_position(&restored, restored.len());
                    inp.update(cx, |s, cx| {
                        s.set_value(restored, window, cx);
                        s.set_cursor_position(cursor_pos, window, cx);
                    });
                }
                let host = key.host.clone();
                this.poll_group_room(key, cx);
                this.refresh_bots_for_host(&host, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn stop_group_turn(
        &mut self,
        key: GroupRoomKey,
        bot_id: Option<BotId>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.host) else {
            return;
        };
        let tid = resolved_thread_id(&key, self.bot_ui.group_chat.rooms.get(&key));
        if let Some(room) = self.bot_ui.group_chat.rooms.get_mut(&key) {
            // Cooldown / deduplicate rapid clicks & Esc repeats while a stop RPC is in flight (`BOT-04`/`CHAT-09`).
            if room.stopping_all {
                return;
            }
            if let Some(ref bid) = bot_id {
                if !room.stopping_bots.insert(bid.clone()) {
                    return;
                }
            } else {
                room.stopping_all = true;
            }
            room.action_error = None;
            room.poll_gen = room.poll_gen.wrapping_add(1);
        }
        let gid = key.group_id.clone();
        let stop_target = bot_id.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::StopGroupMember {
                            group_id: gid,
                            thread_id: tid,
                            bot_id,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key) {
                    if let Some(ref bid) = stop_target {
                        room.stopping_bots.remove(bid);
                    } else {
                        room.stopping_all = false;
                    }
                    room.poll_gen = room.poll_gen.wrapping_add(1);
                    if let Err(err) = res {
                        room.action_error = Some(err);
                    }
                }
                let host = key.host.clone();
                this.poll_group_room(key, cx);
                this.refresh_bots_for_host(&host, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    #[cfg(all(test, unix))]
    pub(super) fn send_group_approval_input(
        &mut self,
        key: GroupRoomKey,
        session: SessionId,
        raw: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw.trim();
        let action = if trimmed.eq_ignore_ascii_case("y") {
            GroupApprovalAction::Permission {
                yes: true,
                is_plan_exit: false,
            }
        } else if trimmed.eq_ignore_ascii_case("n") {
            GroupApprovalAction::Permission {
                yes: false,
                is_plan_exit: false,
            }
        } else if let Ok(num) = trimmed.parse::<usize>()
            && num > 0
        {
            GroupApprovalAction::QuestionChoice {
                index: num.saturating_sub(1),
                label: String::new(),
                multi_select: false,
            }
        } else {
            GroupApprovalAction::Permission {
                yes: true,
                is_plan_exit: false,
            }
        };
        let prompt_key = format!("raw:{trimmed}");
        self.send_group_approval_action(key, session, prompt_key, String::new(), action, cx);
    }

    fn send_group_approval_action(
        &mut self,
        key: GroupRoomKey,
        session: SessionId,
        prompt_key: String,
        expected_prompt: String,
        action: GroupApprovalAction,
        cx: &mut Context<Self>,
    ) {
        let inflight_key = (session, prompt_key);
        if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) {
            if state.approval_in_flight.contains(&inflight_key) {
                return;
            }
            state.action_error = None;
        }
        let resolved = self.resolved_target_for_host(&key.host);
        if matches!(resolved, super::bot_section::ResolvedHostTarget::Offline) {
            if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) {
                state.action_error = Some(
                    krill_app_core::i18n::catalog::sidebar::HOST_DISCONNECTED
                        .get()
                        .to_owned(),
                );
            }
            cx.notify();
            return;
        }
        if let Some(state) = self.bot_ui.group_chat.rooms.get_mut(&key) {
            state.approval_in_flight.insert(inflight_key.clone());
        }
        cx.notify();

        let target = resolved.into_target();
        cx.spawn(async move |this, cx| {
            let err = cx
                .background_executor()
                .spawn(async move {
                    let call = krill_app_core::resources::daemon_call_for(target);
                    let plain = match call(&Request::Capture {
                        session,
                        format: CaptureFormat::Plain,
                    }) {
                        Ok(Reply::Captured { bytes, .. }) => {
                            String::from_utf8_lossy(&bytes).into_owned()
                        }
                        Ok(Reply::Failed(failure)) => return Some(failure.to_string()),
                        Ok(_) => {
                            return Some(
                                text::ERR_UNEXPECTED_RESPONSE.format(&[("detail", "Capture")]),
                            );
                        }
                        Err(err) => return Some(err.to_string()),
                    };
                    let rows = plain_capture_to_cells(&plain);
                    let steps = match plan_group_approval_steps(&rows, &expected_prompt, &action) {
                        Ok(steps) => steps,
                        Err(err) => return Some(err),
                    };
                    let step_count = steps.len();
                    for (idx, bytes) in steps.into_iter().enumerate() {
                        match call(&Request::SendInput {
                            session,
                            bytes,
                            submit: false,
                            wait_submit: false,
                        }) {
                            Ok(Reply::Failed(failure)) => return Some(failure.to_string()),
                            Ok(_) => {}
                            Err(err) => return Some(err.to_string()),
                        }
                        if idx.saturating_add(1) < step_count {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                    }
                    None
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(state) = this.bot_ui.group_chat.rooms.get_mut(&key) {
                    state.approval_in_flight.remove(&inflight_key);
                    state.poll_gen = state.poll_gen.wrapping_add(1);
                    if let Some(err) = err {
                        state.action_error = Some(err);
                    }
                }
                let host = key.host.clone();
                this.poll_group_room(key, cx);
                this.refresh_bots_for_host(&host, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn collect_member_prompts(
        &self,
        key: &GroupRoomKey,
        members: &[SidebarBot],
        cx: &gpui::App,
    ) -> Vec<MemberPromptState> {
        let mut prompts = Vec::new();
        let mut seen_bots = HashSet::new();
        let sidebar = self.sidebar.read(cx);
        let room_state = self.bot_ui.group_chat.rooms.get(key);

        for bot in members {
            let mut waiting_sid: Option<(SessionId, AgentState)> = None;
            if let Some(room) = room_state.and_then(|r| r.room.as_ref()) {
                for t in &room.active_turns {
                    if t.bot_id == bot.id
                        && let Some(sess) = sidebar.session_on(&key.host, t.session_id)
                        && matches!(sess.status.state, AgentState::Waiting | AgentState::Blocked)
                    {
                        waiting_sid = Some((t.session_id, sess.status.state));
                        break;
                    }
                }
            }
            if waiting_sid.is_none() {
                let active_tid = key.thread_id.as_deref().or_else(|| {
                    room_state
                        .and_then(|r| r.room.as_ref())
                        .and_then(|rv| rv.active_thread_id.as_deref())
                });
                for s in &bot.sessions {
                    if !session_belongs_to_group(&s.label, &key.group_id, active_tid) {
                        continue;
                    }
                    if let Some(sess) = sidebar.session_on(&key.host, s.session_id)
                        && matches!(sess.status.state, AgentState::Waiting | AgentState::Blocked)
                    {
                        waiting_sid = Some((s.session_id, sess.status.state));
                        break;
                    }
                }
            }
            if let Some((session_id, state)) = waiting_sid
                && seen_bots.insert(bot.id.clone())
            {
                let item = match room_state
                    .and_then(|r| r.member_items.get(&session_id))
                    .filter(|items| !items.is_empty())
                {
                    Some(items) => latest_pending_prompt_item(items.iter()).cloned(),
                    None => self
                        .chat
                        .logs
                        .get(&(key.host.clone(), session_id))
                        .and_then(|log| {
                            latest_pending_prompt_item(log.items.iter().map(AsRef::as_ref)).cloned()
                        }),
                };
                prompts.push(MemberPromptState {
                    bot: bot.clone(),
                    session_id,
                    state,
                    item,
                });
            }
        }
        prompts
    }

    pub(super) fn render_group_chat_pane(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(target) = self.layout.group_pane(pane).cloned() else {
            return div().into_any_element();
        };
        let host = self.layout.host(pane).clone();
        let key = GroupRoomKey {
            host: host.clone(),
            group_id: target.group_id.clone(),
            thread_id: target.thread_id.clone(),
        };
        self.ensure_group_poll_timer(cx);
        self.maybe_ensure_voice_status_synced(cx);
        let should_seed = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .is_none_or(|r| !r.loading && r.room.is_none() && r.last_poll_ms == 0);
        if should_seed {
            self.poll_group_room(key.clone(), cx);
        }

        let input_state = self.ensure_group_composer(&key, window, cx);
        let summary = self
            .sidebar_groups
            .iter()
            .find(|s| s.host == key.host && s.group.id == key.group_id)
            .cloned();
        let group = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|r| r.room.as_ref().map(|v| v.group.clone()))
            .or_else(|| summary.as_ref().map(|s| s.group.clone()));

        let members: Vec<SidebarBot> = group
            .as_ref()
            .map(|g| {
                g.bot_ids
                    .iter()
                    .filter_map(|id| {
                        self.sidebar_bots
                            .iter()
                            .find(|b| b.host == key.host && &b.id == id)
                            .cloned()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let p = ui::palette(cx);
        let audience = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .map(|r| r.reply_audience.clone())
            .or_else(|| summary.as_ref().map(|s| s.reply_audience.clone()))
            .unwrap_or_default();
        let draft = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .map_or_else(String::new, |r| r.draft.clone());
        let sending = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .is_some_and(|r| r.sending);
        let loading_earlier = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .is_some_and(|r| r.loading_earlier);
        let poll_error = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|r| r.error.clone());
        let action_error = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|r| r.action_error.clone());
        let no_reply_hint = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|r| r.no_reply_hint.clone());
        let dismissible_action_error = action_error.is_some();
        let error_msg = action_error.or(poll_error);

        let active_turns: Vec<BotGroupTurnInfo> = self
            .bot_ui
            .group_chat
            .rooms
            .get(&key)
            .and_then(|r| r.room.as_ref())
            .map(|v| v.active_turns.clone())
            .or_else(|| summary.as_ref().map(|s| s.active_turns.clone()))
            .unwrap_or_default();
        let active_run = !active_turns.is_empty()
            || self
                .bot_ui
                .group_chat
                .rooms
                .get(&key)
                .and_then(|r| r.room.as_ref())
                .is_some_and(|v| v.messages.iter().any(|m| m.in_progress));

        let prompts = self.collect_member_prompts(&key, &members, cx);

        let header = self.render_group_room_subheader(
            pane,
            &key,
            group.as_ref(),
            &members,
            &audience,
            p,
            cx,
        );
        let body = self.render_group_timeline(
            pane,
            &key,
            group.as_ref(),
            &members,
            &active_turns,
            loading_earlier,
            p,
            cx,
        );
        let approval_dock = self.render_group_approval_dock(pane, &key, &prompts, p, cx);
        let composer = self.render_group_composer(
            pane,
            &key,
            &input_state,
            &members,
            &audience,
            &draft,
            sending,
            active_run,
            p,
            cx,
        );

        let offline_remote_host: Option<(String, String)> = key.host.remote_id().and_then(|rid| {
            let offline = self.bot_rpc_on(&key.host).is_none()
                || self.host_statuses.iter().any(|(spec, status)| {
                    spec.id == rid
                        && matches!(
                            status,
                            krill_app_core::hosts::HostStatus::Disconnected
                                | krill_app_core::hosts::HostStatus::AuthFailed
                        )
                });
            offline.then(|| {
                (
                    rid.to_owned(),
                    self.host_display_label(&key.host, cx).to_string(),
                )
            })
        });

        let pid = pane.get();
        div()
            .id(SharedString::from(format!("bot-group-page-{pid}")))
            .debug_selector(|| "bot-group-page".into())
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.layout.focused() != Some(pane) {
                        this.change(false, cx, |l| l.focus(pane));
                        this.files.refocus = false;
                    }
                }),
            )
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(p.chat_canvas())
            .text_color(p.foreground)
            .flex()
            .flex_col()
            .font_family(ui::FONT_UI)
            .child(header)
            .children(offline_remote_host.map(|(remote_id, host_label)| {
                div()
                    .id(SharedString::from(format!(
                        "group-remote-offline-banner-{pid}"
                    )))
                    .debug_selector(|| "group-remote-offline-banner".into())
                    .mx_4()
                    .mt_2()
                    .px_3()
                    .py_2()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.warning.opacity(0.45))
                    .bg(p.warning.opacity(0.1))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.foreground)
                    .child(div().flex_1().min_w_0().truncate().child(format!(
                        "{host_label} · {}",
                        krill_app_core::i18n::catalog::sidebar::HOST_DISCONNECTED.get()
                    )))
                    .child(
                        Button::new(SharedString::from(format!("group-remote-reconnect-{pid}")))
                            .debug_selector(|| "group-remote-reconnect".into())
                            .ghost()
                            .xsmall()
                            .label(krill_app_core::i18n::catalog::sidebar::HOST_RECONNECT.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sync_hosts_after_reconnect(Some(remote_id.clone()), cx);
                            })),
                    )
            }))
            .children(error_msg.map(|err| {
                let dismiss_key = key.clone();
                div()
                    .mx_4()
                    .mt_2()
                    .px_3()
                    .py_2()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.destructive.opacity(0.4))
                    .bg(p.destructive.opacity(0.1))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.destructive)
                    .child(div().flex_1().min_w_0().child(err))
                    .when(dismissible_action_error, |d| {
                        d.child(
                            Button::new(SharedString::from(format!(
                                "group-action-error-dismiss-{pid}"
                            )))
                            .debug_selector(|| "group-action-error-dismiss".into())
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(room) =
                                        this.bot_ui.group_chat.rooms.get_mut(&dismiss_key)
                                    {
                                        room.action_error = None;
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    })
            }))
            .child(body)
            .children(no_reply_hint.map(|hint| {
                let dismiss_key = key.clone();
                let switch_key = key.clone();
                let resume_key = key.clone();
                let resume_host = key.host.clone();
                let (hint_text, action_btn): (&str, Option<AnyElement>) = match hint {
                    GroupNoReplyHint::NoMentionInMentionsMode => (
                        text::GRP_NO_MENTIONED_HINT.get(),
                        Some(
                            Button::new(SharedString::from(format!(
                                "group-no-reply-switch-all-{pid}"
                            )))
                            .debug_selector(|| "group-no-reply-switch-all".into())
                            .outline()
                            .xsmall()
                            .label(text::GRP_ALL_BOTS.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_group_reply_audience(
                                    switch_key.clone(),
                                    BotGroupReplyAudience::All,
                                    cx,
                                );
                            }))
                            .into_any_element(),
                        ),
                    ),
                    GroupNoReplyHint::AllTargetsPaused { bot_ids } => (
                        grp_targets_paused_hint(),
                        Some(
                            Button::new(SharedString::from(format!(
                                "group-no-reply-resume-bots-{pid}"
                            )))
                            .debug_selector(|| "group-no-reply-resume-bots".into())
                            .outline()
                            .xsmall()
                            .label(ctext::PAUSED_RESUME.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                for bid in &bot_ids {
                                    this.set_bot_paused_on(&resume_host, bid.clone(), false, cx);
                                }
                                if let Some(room) =
                                    this.bot_ui.group_chat.rooms.get_mut(&resume_key)
                                {
                                    room.no_reply_hint = None;
                                }
                                cx.notify();
                            }))
                            .into_any_element(),
                        ),
                    ),
                    GroupNoReplyHint::NoMembers => (text::GRP_NO_MENTIONED_HINT.get(), None),
                };
                div()
                    .id(SharedString::from(format!("group-no-reply-hint-{pid}")))
                    .debug_selector(|| "group-no-reply-hint".into())
                    .mx_4()
                    .mb_1()
                    .px_3()
                    .py_1p5()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.warning.opacity(0.4))
                    .bg(p.warning.opacity(0.1))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.foreground)
                    .child(div().flex_1().min_w_0().child(hint_text))
                    .children(action_btn)
                    .child(
                        Button::new(SharedString::from(format!("group-no-reply-dismiss-{pid}")))
                            .debug_selector(|| "group-no-reply-dismiss".into())
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(room) =
                                    this.bot_ui.group_chat.rooms.get_mut(&dismiss_key)
                                {
                                    room.no_reply_hint = None;
                                }
                                cx.notify();
                            })),
                    )
            }))
            .children(approval_dock)
            .child(composer)
            .into_any_element()
    }

    #[expect(clippy::too_many_arguments, reason = "subheader chrome inputs")]
    fn render_group_room_subheader(
        &self,
        pane: PaneId,
        key: &GroupRoomKey,
        group: Option<&krill_proto::bots::BotGroupChat>,
        members: &[SidebarBot],
        audience: &BotGroupReplyAudience,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let room = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .and_then(|r| r.room.as_ref());
        let pid = pane.get();
        let title = group.map_or_else(|| key.group_id.clone(), |g| g.name.clone());
        let member_ids: Vec<BotId> = group.map_or_else(Vec::new, |g| g.bot_ids.clone());
        let host_bots: Vec<SidebarBot> = self
            .sidebar_bots
            .iter()
            .filter(|b| b.host == key.host)
            .cloned()
            .collect();
        let face_members = group_faces::resolve_members(&member_ids, &host_bots, &|id| {
            self.bot_ui
                .avatars
                .get(&(key.host.clone(), id.clone()))
                .and_then(|(_, img)| img.clone())
        });
        let faces = group_faces::render_group_faces(&face_members, 28., p.chat_canvas(), p);
        let threads = room.map_or(&[][..], |r| r.threads.as_slice());
        let active_tid = room
            .and_then(|r| r.active_thread_id.as_deref())
            .or(key.thread_id.as_deref());
        let group_clone = group.cloned();
        let aud_clone = audience.clone();
        let host_thread = key.host.clone();
        let host_manage = key.host.clone();
        let gid_thread = key.group_id.clone();

        let mut thread_strip = div()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .overflow_hidden();
        if threads.len() > 1 {
            let thread_ids: Vec<&str> = threads.iter().map(|t| t.thread_id.as_str()).collect();
            let (visible_indices, overflow_indices) =
                split_group_thread_strip(&thread_ids, active_tid, GROUP_THREAD_STRIP_MAX);
            for idx in visible_indices {
                let thr = &threads[idx];
                let selected = active_tid == Some(thr.thread_id.as_str());
                let label = if thr.title.trim().is_empty() || thr.title == "Main thread" {
                    text::GRP_THREAD_MAIN.get().to_owned()
                } else if thr.title == "New thread" {
                    text::GRP_THREAD_NEW.get().to_owned()
                } else {
                    thr.title.clone()
                };
                let open_host = key.host.clone();
                let gid = key.group_id.clone();
                let tid = thr.thread_id.clone();
                thread_strip = thread_strip.child(
                    Button::new(SharedString::from(format!(
                        "grp-thr-{pid}-{}",
                        thr.thread_id
                    )))
                    .ghost()
                    .xsmall()
                    .toggled(selected)
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_bot_group_on(&open_host, &gid, Some(&tid), Some(window), cx);
                    })),
                );
            }
            if !overflow_indices.is_empty() {
                let overflow_items: Vec<(String, String, bool)> = overflow_indices
                    .into_iter()
                    .map(|idx| {
                        let thr = &threads[idx];
                        let label = if thr.title.trim().is_empty() || thr.title == "Main thread" {
                            text::GRP_THREAD_MAIN.get().to_owned()
                        } else if thr.title == "New thread" {
                            text::GRP_THREAD_NEW.get().to_owned()
                        } else {
                            thr.title.clone()
                        };
                        let selected = active_tid == Some(thr.thread_id.as_str());
                        (thr.thread_id.clone(), label, selected)
                    })
                    .collect();
                let overflow_label =
                    jtext::MORE_COUNT.format(&[("n", &overflow_items.len().to_string())]);
                let open_host = key.host.clone();
                let gid = key.group_id.clone();
                let this = cx.weak_entity();
                thread_strip = thread_strip.child(
                    Button::new(SharedString::from(format!("grp-thr-more-{pid}")))
                        .debug_selector(|| "grp-thr-more".into())
                        .ghost()
                        .xsmall()
                        .label(overflow_label)
                        .icon(IconName::ChevronDown)
                        .tooltip(text::GROUP_THREADS_HEADING.get())
                        .dropdown_menu(move |mut menu, _, _| {
                            for (tid, label, selected) in &overflow_items {
                                let open_host = open_host.clone();
                                let gid = gid.clone();
                                let tid = tid.clone();
                                let this = this.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label.clone())
                                        .checked(*selected)
                                        .on_click(move |_, window, cx| {
                                            this.update(cx, |s, cx| {
                                                s.open_bot_group_on(
                                                    &open_host,
                                                    &gid,
                                                    Some(&tid),
                                                    Some(window),
                                                    cx,
                                                );
                                            })
                                            .ok();
                                        }),
                                );
                            }
                            menu
                        }),
                );
            }
        }

        div()
            .flex_none()
            .h(px(44.))
            .px_4()
            .border_b_1()
            .border_color(p.border)
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(faces)
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::TEXT_MD)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(
                                        text::GRP_PANEL_MEMBERS
                                            .format(&[("n", &members.len().to_string())]),
                                    ),
                            )
                            .when(!key.host.is_local(), |d| {
                                let label = self.host_display_label(&key.host, cx);
                                d.child(super::bot_section::render_remote_host_badge(
                                    format!("group-page-host-{pid}-{}", key.host.as_key()),
                                    "group-page-host".to_owned(),
                                    label,
                                    p,
                                ))
                            }),
                    )
                    .child(thread_strip),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(SharedString::from(format!("group-page-new-thread-{pid}")))
                            .debug_selector(|| "group-page-new-thread".into())
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(
                                text::GRP_NEW_THREAD
                                    .format(&[("name", group.map_or("", |g| g.name.as_str()))]),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.create_and_open_group_thread_on(
                                    &host_thread,
                                    gid_thread.clone(),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .when_some(group_clone, |d, g| {
                        let host_manage = host_manage.clone();
                        d.child(
                            Button::new(SharedString::from(format!(
                                "group-page-manage-members-{pid}"
                            )))
                            .debug_selector(|| "group-page-manage-members".into())
                            .ghost()
                            .xsmall()
                            .icon(IconName::Settings)
                            .tooltip(text::GRP_MANAGE_MEMBERS.get())
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_manage_group_dialog_on(
                                        &host_manage,
                                        g.clone(),
                                        aud_clone.clone(),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                    }),
            )
    }

    #[expect(clippy::too_many_arguments, reason = "timeline row projection inputs")]
    fn render_group_timeline(
        &mut self,
        pane: PaneId,
        key: &GroupRoomKey,
        group: Option<&krill_proto::bots::BotGroupChat>,
        members: &[SidebarBot],
        active_turns: &[BotGroupTurnInfo],
        loading_earlier: bool,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use std::hash::{Hash as _, Hasher as _};
        let pid = pane.get();
        let (has_room, has_messages, loading, poll_err) = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .map_or((false, false, false, None), |r| {
                let room_has_msgs = r.room.as_ref().is_some_and(|rv| !rv.messages.is_empty());
                let any_msgs = room_has_msgs || !r.pending_optimistic_messages.is_empty();
                (r.room.is_some(), any_msgs, r.loading, r.error.clone())
            });

        if !has_messages {
            if !has_room && loading {
                return div()
                    .id(SharedString::from(format!("bot-group-loading-state-{pid}")))
                    .debug_selector(|| "bot-group-loading-state".into())
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_6()
                    .gap_2()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(ui::status::status_glyph(
                        AgentState::Working,
                        false,
                        ui::status::Size::Sm,
                        cx,
                    ))
                    .child(text::GRP_LOADING.get())
                    .into_any_element();
            }
            // S-11: Do not render a fake empty conversation when room history failed to load
            // (e.g. local daemon unavailable or network error).
            if !has_room && let Some(err) = poll_err {
                let retry_key = key.clone();
                return div()
                    .id(SharedString::from(format!("bot-group-error-state-{pid}")))
                    .debug_selector(|| "bot-group-error-state".into())
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .px_6()
                    .gap_2()
                    .child(
                        div()
                            .max_w(px(380.))
                            .text_center()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(err),
                    )
                    .child(
                        Button::new(SharedString::from(format!("bot-group-retry-{pid}")))
                            .debug_selector(|| "bot-group-retry".into())
                            .outline()
                            .xsmall()
                            .label(ctext::RETRY_TURN.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.poll_group_room(retry_key.clone(), cx);
                            })),
                    )
                    .into_any_element();
            }
            let member_ids: Vec<BotId> = group.map_or_else(Vec::new, |g| g.bot_ids.clone());
            let host_bots: Vec<SidebarBot> = self
                .sidebar_bots
                .iter()
                .filter(|b| b.host == key.host)
                .cloned()
                .collect();
            let face_members = group_faces::resolve_members(&member_ids, &host_bots, &|id| {
                self.bot_ui
                    .avatars
                    .get(&(key.host.clone(), id.clone()))
                    .and_then(|(_, img)| img.clone())
            });
            // CHAT-18: Cutout matches the empty-state canvas (`p.chat_canvas()`), not `p.background`.
            let cluster = group_faces::render_group_faces(&face_members, 72., p.chat_canvas(), p);
            let title = group.map_or_else(|| key.group_id.clone(), |g| g.name.clone());
            return div()
                .id(SharedString::from(format!("bot-group-empty-state-{pid}")))
                .debug_selector(|| "bot-group-empty-state".into())
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .px_6()
                .gap_3()
                .child(cluster)
                .child(
                    div()
                        .text_size(ui::TEXT_LG)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_center()
                        .text_size(ui::TEXT_SM)
                        .text_color(p.muted_foreground)
                        .child(text::GRP_EMPTY_HINT.get()),
                )
                .into_any_element();
        }

        // Sync cached virtual timeline rows & ListState without cloning `r.messages` every frame.
        let (rows, list_state) = {
            let room_state = self.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
            let has_earlier = room_state.room.as_ref().is_some_and(|r| r.has_earlier);

            let mut sig_hasher = std::collections::hash_map::DefaultHasher::new();
            has_earlier.hash(&mut sig_hasher);
            if let Some(rv) = &room_state.room {
                rv.messages.len().hash(&mut sig_hasher);
                for m in &rv.messages {
                    m.message_id.hash(&mut sig_hasher);
                    m.sender_id.hash(&mut sig_hasher);
                    m.sender_name.hash(&mut sig_hasher);
                    m.body.len().hash(&mut sig_hasher);
                    m.body.as_bytes().last().hash(&mut sig_hasher);
                    m.in_progress.hash(&mut sig_hasher);
                    m.mentions.hash(&mut sig_hasher);
                }
            }
            room_state
                .pending_optimistic_messages
                .len()
                .hash(&mut sig_hasher);
            for pending in &room_state.pending_optimistic_messages {
                pending.message_id.hash(&mut sig_hasher);
                pending.body.len().hash(&mut sig_hasher);
            }
            for m in members {
                m.id.hash(&mut sig_hasher);
                m.name.hash(&mut sig_hasher);
            }
            let sig = sig_hasher.finish();

            let mut exp_hasher = std::collections::hash_map::DefaultHasher::new();
            loading_earlier.hash(&mut exp_hasher);
            room_state.expanded_turns.len().hash(&mut exp_hasher);
            let mut sorted_exp: Vec<&str> = room_state
                .expanded_turns
                .iter()
                .map(String::as_str)
                .collect();
            sorted_exp.sort_unstable();
            for id in sorted_exp {
                id.hash(&mut exp_hasher);
            }
            let expanded_sig = exp_hasher.finish();

            let mut live_hasher = std::collections::hash_map::DefaultHasher::new();
            active_turns.len().hash(&mut live_hasher);
            for t in active_turns {
                t.message_id.hash(&mut live_hasher);
                t.bot_id.hash(&mut live_hasher);
                t.session_id.hash(&mut live_hasher);
                if let Some(items) = room_state.member_items.get(&t.session_id) {
                    items.len().hash(&mut live_hasher);
                    if let Some(last) = items.last() {
                        last.text.len().hash(&mut live_hasher);
                    }
                }
            }
            let live_sig = live_hasher.finish();

            if room_state.timeline.list_state.is_none() || room_state.timeline.sig != sig {
                let server_msgs = room_state
                    .room
                    .as_ref()
                    .map_or(&[][..], |r| r.messages.as_slice());
                let mut next_rows = Vec::with_capacity(
                    server_msgs.len()
                        + room_state.pending_optimistic_messages.len()
                        + usize::from(has_earlier)
                        + 4,
                );
                if has_earlier {
                    next_rows.push(GroupTimelineRow::LoadEarlier);
                }
                let mut last_bot_sender: Option<(SharedString, Vec<BotId>)> = None;
                let mut push_message = |msg: &BotGroupMessage| {
                    if msg.sender_id == "owner" || msg.sender_id == "user" {
                        last_bot_sender = None;
                        next_rows.push(GroupTimelineRow::Owner {
                            msg: std::sync::Arc::new(msg.clone()),
                        });
                    } else {
                        let to_name = members
                            .iter()
                            .find(|b| b.id.as_str() == msg.sender_id)
                            .map_or(msg.sender_name.as_str(), |b| b.name.as_str());
                        if let Some((ref from_name, ref prev_mentions)) = last_bot_sender
                            && prev_mentions.iter().any(|id| id.as_str() == msg.sender_id)
                        {
                            next_rows.push(GroupTimelineRow::PeerRequest {
                                message_id: SharedString::from(msg.message_id.clone()),
                                from_name: from_name.clone(),
                                to_name: SharedString::from(to_name.to_owned()),
                            });
                        }
                        next_rows.push(GroupTimelineRow::BotTurn {
                            msg: std::sync::Arc::new(msg.clone()),
                        });
                        last_bot_sender =
                            Some((SharedString::from(to_name.to_owned()), msg.mentions.clone()));
                    }
                };
                for msg in server_msgs {
                    push_message(msg);
                }
                for pending in &room_state.pending_optimistic_messages {
                    if !server_msgs
                        .iter()
                        .any(|m| optimistic_message_matches_server(pending, m))
                    {
                        push_message(pending);
                    }
                }

                let old_rows = &room_state.timeline.rows;
                let old_len = old_rows.len();
                let new_len = next_rows.len();
                if let Some(list) = &room_state.timeline.list_state {
                    let was_following = list.is_following_tail();
                    let old_top = list.logical_scroll_top();
                    let viewport = list.viewport_bounds();
                    // Snapshot the top row (and visible message pivots) so prepend / peer-row
                    // interleaves keep the exact screen Y position with zero jump.
                    let top_anchor = (!was_following).then(|| {
                        let direct = old_rows
                            .get(old_top.item_ix)
                            .and_then(GroupTimelineRow::first_message_id)
                            .map(|id| (id.to_owned(), old_top.offset_in_item));
                        let mut pivots: Vec<(String, gpui::Pixels)> = Vec::new();
                        if viewport.size.height > gpui::px(0.) {
                            for (ix, row) in old_rows.iter().enumerate().skip(old_top.item_ix) {
                                let Some(bounds) = list.bounds_for_item(ix) else {
                                    break;
                                };
                                if bounds.top() >= viewport.bottom() {
                                    break;
                                }
                                if let Some(id) = row.first_message_id() {
                                    pivots.push((id.to_owned(), bounds.top() - viewport.top()));
                                }
                                if pivots.len() >= 12 {
                                    break;
                                }
                            }
                        }
                        (direct, pivots)
                    });
                    let old_first_id = old_rows.iter().find_map(GroupTimelineRow::first_message_id);
                    let prepended_anchor = old_first_id.and_then(|anchor| {
                        let old_idx = old_rows
                            .iter()
                            .position(|r| r.first_message_id() == Some(anchor))?;
                        let new_idx = next_rows
                            .iter()
                            .position(|r| r.first_message_id() == Some(anchor))?;
                        (new_idx > old_idx).then_some((old_idx, new_idx))
                    });
                    if let Some((old_idx, new_idx)) = prepended_anchor {
                        list.splice(0..old_idx, new_idx);
                    } else if new_len >= old_len && old_len > 0 {
                        let prefix_same = old_rows
                            .iter()
                            .zip(next_rows.iter())
                            .take_while(|(a, b)| a.first_message_id() == b.first_message_id())
                            .count();
                        if prefix_same == old_len {
                            if new_len > old_len {
                                list.splice(old_len..old_len, new_len - old_len);
                            }
                            if old_len > 0 {
                                list.remeasure_items(old_len.saturating_sub(1)..new_len);
                            }
                        } else if prefix_same > 0 {
                            list.splice(prefix_same..old_len, new_len - prefix_same);
                        } else {
                            list.reset(new_len);
                            if !room_state.follow_paused {
                                list.set_follow_mode(gpui::FollowMode::Tail);
                            }
                        }
                    } else {
                        list.reset(new_len);
                        if !room_state.follow_paused {
                            list.set_follow_mode(gpui::FollowMode::Tail);
                        }
                    }
                    if let Some((direct, pivots)) = top_anchor {
                        let find_row_by_id = |id: &str| {
                            next_rows
                                .iter()
                                .position(|r| r.first_message_id() == Some(id))
                        };
                        if let Some((id, off)) = direct
                            && let Some(new_ix) = find_row_by_id(&id)
                        {
                            let cur = list.logical_scroll_top();
                            if cur.item_ix != new_ix || cur.offset_in_item != off {
                                list.scroll_to_preserving_delta(gpui::ListOffset {
                                    item_ix: new_ix,
                                    offset_in_item: off,
                                });
                            }
                        } else if let Some((new_ix, screen_y)) = pivots
                            .into_iter()
                            .find_map(|(id, sy)| find_row_by_id(&id).map(|ix| (ix, sy)))
                        {
                            list.scroll_to_item_at_screen_offset_preserving_delta(new_ix, screen_y);
                        }
                    }
                } else {
                    let list = gpui::ListState::new(
                        new_len,
                        gpui::ListAlignment::Bottom,
                        GROUP_LIST_OVERDRAW,
                    );
                    list.set_follow_mode(gpui::FollowMode::Tail);
                    let scroll_owner = cx.weak_entity();
                    let scroll_key = key.clone();
                    list.set_scroll_handler(move |ev, _, cx| {
                        let should_load = ev.visible_range.start <= 6;
                        let is_following = ev.is_following_tail;
                        scroll_owner
                            .update(cx, |this, cx| {
                                let (changed, trigger_earlier) = if let Some(state) =
                                    this.bot_ui.group_chat.rooms.get_mut(&scroll_key)
                                {
                                    apply_group_scroll_event(state, should_load, is_following)
                                } else {
                                    (false, false)
                                };
                                if trigger_earlier {
                                    this.load_earlier_group_messages(scroll_key.clone(), cx);
                                }
                                if changed {
                                    cx.notify();
                                }
                            })
                            .ok();
                    });
                    room_state.timeline.list_state = Some(list);
                    room_state.initial_scrolled.set(true);
                }
                room_state.timeline.rows = std::sync::Arc::new(next_rows);
                room_state.timeline.sig = sig;
                room_state.timeline.expanded_sig = expanded_sig;
                room_state.timeline.live_sig = live_sig;
            } else if room_state.timeline.expanded_sig != expanded_sig {
                if let Some(list) = &room_state.timeline.list_state {
                    list.remeasure();
                }
                room_state.timeline.expanded_sig = expanded_sig;
            } else if room_state.timeline.live_sig != live_sig {
                if let Some(list) = &room_state.timeline.list_state {
                    let len = room_state.timeline.rows.len();
                    if len > 0 {
                        let start = len.saturating_sub(active_turns.len().saturating_add(2));
                        list.remeasure_items(start..len);
                    }
                }
                room_state.timeline.live_sig = live_sig;
            }
            #[cfg(test)]
            room_state.timeline.rendered_rows.set(0);
            let list_state = room_state.timeline.list_state.clone().unwrap_or_else(|| {
                gpui::ListState::new(0, gpui::ListAlignment::Bottom, GROUP_LIST_OVERDRAW)
            });
            (std::sync::Arc::clone(&room_state.timeline.rows), list_state)
        };

        let now = now_unix_ms();
        let owner = cx.weak_entity();
        let row_key = key.clone();
        let members_arc = std::sync::Arc::new(members.to_vec());
        let active_turns_arc = std::sync::Arc::new(active_turns.to_vec());
        let dismiss_key = key.clone();

        div()
            .id(SharedString::from(format!("bot-group-timeline-{pid}")))
            .debug_selector(|| "bot-group-timeline".into())
            .flex_1()
            .min_h_0()
            .size_full()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    let members = this.group_members_for_key(&dismiss_key);
                    let active = this
                        .bot_ui
                        .group_chat
                        .rooms
                        .get(&dismiss_key)
                        .and_then(|r| {
                            let cursor = r
                                .composer
                                .as_ref()
                                .map_or(r.draft.len(), |(inp, _)| inp.read(cx).cursor());
                            mention_query_at_cursor(&r.draft, cursor, &members)
                                .map(|(at, _, q)| (at, q))
                        });
                    if let Some(dismiss_key_val) = active
                        && let Some(state) = this.bot_ui.group_chat.rooms.get_mut(&dismiss_key)
                    {
                        state.mention_dismissed_at = Some(dismiss_key_val);
                        cx.notify();
                    }
                }),
            )
            .child(
                gpui::list(list_state, move |row_ix, _, cx| {
                    let Some(row) = rows.get(row_ix).cloned() else {
                        return div().into_any_element();
                    };
                    let row_key = row_key.clone();
                    let members_arc = std::sync::Arc::clone(&members_arc);
                    let active_turns_arc = std::sync::Arc::clone(&active_turns_arc);
                    let is_first = row_ix == 0;
                    owner
                        .update(cx, |this, cx| {
                            #[cfg(test)]
                            if let Some(st) = this.bot_ui.group_chat.rooms.get(&row_key) {
                                st.timeline
                                    .rendered_rows
                                    .set(st.timeline.rendered_rows.get().saturating_add(1));
                            }
                            let p = ui::palette(cx);
                            let inner: AnyElement = match &row {
                                GroupTimelineRow::LoadEarlier => {
                                    let load_key = row_key.clone();
                                    div()
                                        .w_full()
                                        .flex()
                                        .justify_center()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "group-load-earlier-{pid}"
                                            )))
                                            .debug_selector(|| "group-load-earlier".into())
                                            .ghost()
                                            .xsmall()
                                            .disabled(loading_earlier)
                                            .label(if loading_earlier {
                                                text::GRP_LOADING.get()
                                            } else {
                                                text::GRP_LOAD_EARLIER.get()
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.load_earlier_group_messages(
                                                    load_key.clone(),
                                                    cx,
                                                );
                                            })),
                                        )
                                        .into_any_element()
                                }
                                GroupTimelineRow::Owner { msg } => {
                                    Self::render_owner_message(pid, msg, now, p).into_any_element()
                                }
                                GroupTimelineRow::PeerRequest {
                                    message_id,
                                    from_name,
                                    to_name,
                                } => div()
                                    .id(SharedString::from(format!("grp-peer-{message_id}")))
                                    .debug_selector(|| "group-peer-request".into())
                                    .w_full()
                                    .text_center()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(text::GRP_PEER_SAID_ONE.format(&[
                                        ("from", from_name.as_ref()),
                                        ("to", to_name.as_ref()),
                                    ]))
                                    .into_any_element(),
                                GroupTimelineRow::BotTurn { msg } => {
                                    let turn = active_turns_arc.iter().find(|t| {
                                        t.message_id == msg.message_id
                                            || t.bot_id.as_str() == msg.sender_id && msg.in_progress
                                    });
                                    let room_ref = this.bot_ui.group_chat.rooms.get(&row_key);
                                    let live_preview = turn.and_then(|t| {
                                        room_ref
                                            .and_then(|r| r.member_items.get(&t.session_id))
                                            .and_then(|items| live_preview_from_items(items))
                                    });
                                    let expanded = room_ref.is_some_and(|r| {
                                        r.expanded_turns.contains(&msg.message_id)
                                    });
                                    this.render_bot_turn(
                                        &row_key,
                                        msg,
                                        turn,
                                        &members_arc,
                                        live_preview.as_deref(),
                                        expanded,
                                        now,
                                        p,
                                        cx,
                                    )
                                    .into_any_element()
                                }
                            };
                            div()
                                .w_full()
                                .px_4()
                                .when(is_first, gpui::Styled::pt_4)
                                .pb_4()
                                .child(
                                    div()
                                        .w_full()
                                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                                        .mx_auto()
                                        .child(inner),
                                )
                                .into_any_element()
                        })
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .size_full(),
            )
            .into_any_element()
    }

    fn render_owner_message(
        pid: u32,
        msg: &BotGroupMessage,
        now: u64,
        p: &ui::Palette,
    ) -> gpui::Stateful<gpui::Div> {
        let age = ui::format_short_time_ago_secs_localized(msg.created_at_ms / 1000, now / 1000);
        // E-02: Align via a flex column (`flex_col().items_end()`) matching 1:1 chat's `user_col`,
        // instead of a flex row (`flex().justify_end()`), so Taffy measures `SelectableText`
        // against definite available width rather than probing narrow min-content width (~170px).
        div()
            .id(SharedString::from(format!("grp-owner-{}", msg.message_id)))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .debug_selector(|| "grp-owner-bubble".into())
                    .min_w_0()
                    .max_w(gpui::relative(0.80))
                    .overflow_hidden()
                    .px_3p5()
                    .py_2p5()
                    .rounded(ui::RADIUS_XL)
                    .bg(p.muted)
                    .border_1()
                    .border_color(p.border.opacity(0.6))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .text_size(ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(text::GRP_YOU_SENDER.get())
                            .child(age),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(ui::TEXT_MD)
                            .text_color(p.foreground)
                            .child(gpui_component::SelectableText::new(
                                SharedString::from(format!(
                                    "grp-owner-text-{pid}-{}",
                                    msg.message_id
                                )),
                                msg.body.clone(),
                            )),
                    ),
            )
    }

    #[expect(clippy::too_many_arguments, reason = "BotGroupTurn row builder")]
    fn render_bot_turn(
        &self,
        key: &GroupRoomKey,
        msg: &BotGroupMessage,
        active_turn: Option<&BotGroupTurnInfo>,
        members: &[SidebarBot],
        live_preview: Option<&str>,
        expanded: bool,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let bot = members.iter().find(|b| b.id.as_str() == msg.sender_id);
        let bot_name = bot.map_or_else(|| msg.sender_name.clone(), |b| b.name.clone());
        let is_member = bot.is_some();
        let is_working = msg.in_progress || active_turn.is_some();
        let is_stopped = !is_working && msg.body.trim() == "[stopped]";

        let avatar_el = if let Some(b) = bot {
            self.bot_avatar(b, 22., px(6.), p)
        } else {
            avatar::render(
                &avatar::Avatar::from_fields(None, None, None, &bot_name),
                None,
                &bot_name,
                px(22.),
                px(6.),
                p,
            )
        };

        let status_label = if is_working {
            let elapsed = active_turn
                .map(|t| format_elapsed(now.saturating_sub(t.started_at_ms)))
                .unwrap_or_default();
            if elapsed.is_empty() {
                text::GROUP_RUNNING_BADGE.get().to_owned()
            } else {
                format!("{} · {elapsed}", text::GROUP_RUNNING_BADGE.get())
            }
        } else if is_stopped {
            text::CHAT_SESSION_STOPPED.get().to_owned()
        } else if !is_member {
            text::GRP_MEMBER_REMOVED.get().to_owned()
        } else {
            ui::format_short_time_ago_secs_localized(msg.created_at_ms / 1000, now / 1000)
        };

        let msg_id_toggle = msg.message_id.clone();
        let key_toggle = key.clone();
        let stop_key = key.clone();
        let reply_key = key.clone();
        // Never pass `None` to per-turn stop when a member was removed (`BOT-26`): resolve
        // the bot ID from the active turn, live member list, or sender_id.
        let stop_bot_id = active_turn
            .map(|t| t.bot_id.clone())
            .or_else(|| bot.map(|b| b.id.clone()))
            .or_else(|| BotId::new(&msg.sender_id).ok());
        let turn_stopping = self.bot_ui.group_chat.rooms.get(key).is_some_and(|r| {
            r.stopping_all
                || stop_bot_id
                    .as_ref()
                    .is_some_and(|bid| r.stopping_bots.contains(bid))
        });
        let reply_handle = bot.map_or_else(|| msg.sender_id.clone(), |b| b.slug.clone());
        let bot_base_dir = bot.and_then(|b| self.bot_folder(b));

        let has_details = live_preview.is_some()
            || msg.body.len() > TURN_COLLAPSE_BYTE_LIMIT
            || msg.body.lines().count() > TURN_COLLAPSE_LINE_LIMIT;
        let show_body = if is_working {
            live_preview.is_some() || !msg.body.trim().is_empty()
        } else {
            !is_stopped && !msg.body.trim().is_empty()
        };

        let header = div()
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
                    .gap_2()
                    .child(avatar_el)
                    .child(
                        div()
                            .truncate()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(bot_name.clone()),
                    )
                    .when(is_working, |d| {
                        d.child(ui::status::status_glyph(
                            AgentState::Working,
                            false,
                            ui::status::Size::Sm,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_size(ui::TEXT_XS)
                            .text_color(if is_working {
                                p.foreground
                            } else {
                                p.muted_foreground
                            })
                            .child(status_label),
                    )
                    .when(has_details, |d| {
                        d.child(
                            Button::new(SharedString::from(format!(
                                "grp-turn-exp-{}",
                                msg.message_id
                            )))
                            .ghost()
                            .xsmall()
                            .icon(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .tooltip(if expanded {
                                text::GRP_TURN_COLLAPSE.get()
                            } else {
                                text::GRP_TURN_EXPAND.get()
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let entry = this
                                        .bot_ui
                                        .group_chat
                                        .rooms
                                        .entry(key_toggle.clone())
                                        .or_default();
                                    if !entry.expanded_turns.remove(&msg_id_toggle) {
                                        entry.expanded_turns.insert(msg_id_toggle.clone());
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(is_working && stop_bot_id.is_some(), |d| {
                        let bid = stop_bot_id.clone();
                        let label = text::GRP_TURN_STOP.format(&[("name", &bot_name)]);
                        d.child(
                            Button::new(SharedString::from(format!(
                                "grp-turn-stop-{}",
                                msg.message_id
                            )))
                            .debug_selector(|| "grp-turn-stop".into())
                            .ghost()
                            .xsmall()
                            .disabled(turn_stopping)
                            .icon(Icon::default().data(ui::icons::STOP_SQUARE_SVG))
                            .tooltip(label)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if bid.is_some() {
                                        this.stop_group_turn(stop_key.clone(), bid.clone(), cx);
                                    }
                                },
                            )),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!(
                            "grp-turn-reply-{}",
                            msg.message_id
                        )))
                        .debug_selector(|| "grp-turn-reply".into())
                        .ghost()
                        .xsmall()
                        .icon(Icon::default().data(ui::icons::REPLY_SVG))
                        .tooltip(text::GRP_TURN_REPLY.format(&[("name", &bot_name)]))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.prepend_reply_mention(&reply_key, &reply_handle, window, cx);
                            },
                        )),
                    ),
            );

        let mut card = div()
            .id(SharedString::from(format!("grp-turn-{}", msg.message_id)))
            .debug_selector({
                let id = msg.sender_id.clone();
                move || format!("grp-turn-{id}")
            })
            .w_full()
            .flex()
            .flex_col()
            .gap_1p5()
            .pl_1()
            .child(header);

        if show_body {
            let body_el = if is_working {
                let content: SharedString = live_preview
                    .unwrap_or_else(|| msg.body.trim())
                    .to_owned()
                    .into();
                if expanded {
                    let shell = cx.weak_entity();
                    let link_host = key.host.clone();
                    let link_base = bot_base_dir.clone();
                    div()
                        .min_w_0()
                        .text_size(ui::TEXT_MD)
                        .text_color(p.foreground)
                        .child(
                            gpui_component::text::TextView::markdown(
                                SharedString::from(format!("grp-md-{}", msg.message_id)),
                                content,
                            )
                            .scrollable(false)
                            .selectable(true)
                            .on_link_click(move |url, event, _, cx| {
                                if shell
                                    .update(cx, |this, cx| {
                                        this.open_chat_markdown_link(
                                            None,
                                            link_host.clone(),
                                            link_base.as_deref(),
                                            url,
                                            event,
                                            cx,
                                        );
                                    })
                                    .is_err()
                                    && krill_app_core::terminal::path_link::should_open_link_click(
                                        event,
                                    )
                                {
                                    krill_app_core::terminal::path_link::open_markdown_link_with_app(
                                        url,
                                        link_base.as_deref(),
                                        cx,
                                    );
                                }
                            }),
                        )
                        .into_any_element()
                } else {
                    div()
                        .text_size(ui::TEXT_SM)
                        .text_color(p.muted_foreground)
                        .line_clamp(3)
                        .child(content)
                        .into_any_element()
                }
            } else {
                let (content, _clamped) = group_turn_display_body(&msg.body, expanded);
                let content: SharedString = content.into();
                let shell = cx.weak_entity();
                let link_host = key.host.clone();
                let link_base = bot_base_dir.clone();
                div()
                    .min_w_0()
                    .text_size(ui::TEXT_MD)
                    .text_color(p.foreground)
                    .child(
                        gpui_component::text::TextView::markdown(
                            SharedString::from(format!("grp-md-{}", msg.message_id)),
                            content,
                        )
                        .scrollable(false)
                        .selectable(true)
                        .on_link_click(move |url, event, _, cx| {
                            if shell
                                .update(cx, |this, cx| {
                                    this.open_chat_markdown_link(
                                        None,
                                        link_host.clone(),
                                        link_base.as_deref(),
                                        url,
                                        event,
                                        cx,
                                    );
                                })
                                .is_err()
                                && krill_app_core::terminal::path_link::should_open_link_click(
                                    event,
                                )
                            {
                                krill_app_core::terminal::path_link::open_markdown_link_with_app(
                                    url,
                                    link_base.as_deref(),
                                    cx,
                                );
                            }
                        }),
                    )
                    .into_any_element()
            };
            card = card.child(div().pl(px(30.)).child(body_el));
        }

        card
    }

    fn render_group_approval_dock(
        &self,
        pane: PaneId,
        key: &GroupRoomKey,
        prompts: &[MemberPromptState],
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if prompts.is_empty() {
            return None;
        }
        let pid = pane.get();
        let selected_id = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .and_then(|r| r.selected_approval_bot.as_ref());
        let active = selected_id
            .and_then(|id| prompts.iter().find(|pr| &pr.bot.id == id))
            .unwrap_or(&prompts[0]);

        let title = text::GRP_NEEDS_YOU_TITLE.format(&[("name", &active.bot.name)]);
        let active_id = active.bot.id.clone();
        let av = self.bot_avatar(&active.bot, 20., px(6.), p);
        let sid = active.session_id;
        let bid = active.bot.id.clone();
        let bid_body = active.bot.id.clone();

        let header = div()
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
                    .gap_2()
                    .child(av)
                    .when(prompts.len() > 1, |d| {
                        let key_pick = key.clone();
                        let list = prompts.to_vec();
                        let active_id = active_id.clone();
                        let this = cx.weak_entity();
                        d.child(
                            Button::new(SharedString::from(format!(
                                "grp-approval-member-pick-{pid}"
                            )))
                            .debug_selector(|| "grp-approval-member-pick".into())
                            .ghost()
                            .xsmall()
                            .label(title.clone())
                            .icon(IconName::ChevronDown)
                            .dropdown_menu(move |mut menu, _, _| {
                                for item in &list {
                                    let pick_id = item.bot.id.clone();
                                    let label = text::GRP_NEEDS_YOU_TITLE
                                        .format(&[("name", &item.bot.name)]);
                                    let key_p = key_pick.clone();
                                    let this = this.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .checked(item.bot.id == active_id)
                                            .on_click(move |_, _, cx| {
                                                this.update(cx, |s, cx| {
                                                    if let Some(r) =
                                                        s.bot_ui.group_chat.rooms.get_mut(&key_p)
                                                    {
                                                        r.selected_approval_bot =
                                                            Some(pick_id.clone());
                                                    }
                                                    cx.notify();
                                                })
                                                .ok();
                                            }),
                                    );
                                }
                                menu
                            }),
                        )
                    })
                    .when(prompts.len() <= 1, |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui::TEXT_SM)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                    }),
            )
            .child({
                let open_host = key.host.clone();
                Button::new(SharedString::from(format!("grp-approval-open-chat-{pid}")))
                    .debug_selector(|| "grp-approval-open-chat".into())
                    .ghost()
                    .xsmall()
                    .label(text::OPEN_URL_BTN.get())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_bot_session_on(&open_host, &bid, sid, cx);
                    }))
            });

        let prompt_key = approval_prompt_key(active.item.as_ref(), active.state);
        let submitting = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .is_some_and(|r| r.approval_in_flight.contains(&(sid, prompt_key.clone())));

        let prompt_body = match &active.item {
            Some(item)
                if item.kind == ChatItemKind::Question
                    && !item.options.is_empty()
                    && !item.multi_select =>
            {
                let mut opts = div().flex().flex_wrap().gap_1p5();
                let expected = if item.text.trim().is_empty() {
                    item.title.clone()
                } else {
                    item.text.clone()
                };
                for (idx, opt) in item.options.iter().enumerate() {
                    let k = key.clone();
                    let pk = prompt_key.clone();
                    let exp = expected.clone();
                    let opt_label = opt.label.clone();
                    let label = format!("{}. {}", idx + 1, opt.label);
                    opts = opts.child(
                        Button::new(SharedString::from(format!("grp-dock-opt-{pid}-{idx}")))
                            .debug_selector(move || format!("grp-dock-opt-{idx}"))
                            .ghost()
                            .xsmall()
                            .disabled(submitting)
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send_group_approval_action(
                                    k.clone(),
                                    sid,
                                    pk.clone(),
                                    exp.clone(),
                                    GroupApprovalAction::QuestionChoice {
                                        index: idx,
                                        label: opt_label.clone(),
                                        multi_select: false,
                                    },
                                    cx,
                                );
                            })),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(!item.text.trim().is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(ui::TEXT_SM)
                                .text_color(p.foreground)
                                .line_clamp(3)
                                .child(item.text.clone()),
                        )
                    })
                    .child(opts)
            }
            Some(item) if item.kind == ChatItemKind::Question => div()
                .flex()
                .flex_col()
                .gap_2()
                .when(!item.text.trim().is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.foreground)
                            .line_clamp(3)
                            .child(item.text.clone()),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui::TEXT_XS)
                                .text_color(p.muted_foreground)
                                .child(text::GRP_QUESTION_OPEN_HINT.get()),
                        )
                        .child({
                            let open_host = key.host.clone();
                            Button::new(SharedString::from(format!("grp-dock-open-chat-{pid}")))
                                .debug_selector(|| "grp-dock-open-chat".into())
                                .primary()
                                .xsmall()
                                .label(text::OPEN_CHAT.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_bot_session_on(&open_host, &bid_body, sid, cx);
                                }))
                        }),
                ),
            Some(item) => {
                let k1 = key.clone();
                let k2 = key.clone();
                let pk1 = prompt_key.clone();
                let pk2 = prompt_key.clone();
                let is_plan_exit = item.tool_name.eq_ignore_ascii_case("ExitPlanMode");
                let exp1 = if item.text.trim().is_empty() {
                    item.title.clone()
                } else {
                    item.text.clone()
                };
                let exp2 = exp1.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(!item.text.trim().is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(ui::TEXT_SM)
                                .text_color(p.foreground)
                                .line_clamp(3)
                                .child(item.text.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new(SharedString::from(format!("grp-dock-approve-{pid}")))
                                    .debug_selector(|| "grp-dock-approve".into())
                                    .primary()
                                    .xsmall()
                                    .disabled(submitting)
                                    .label(ctext::APPROVE.get())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send_group_approval_action(
                                            k1.clone(),
                                            sid,
                                            pk1.clone(),
                                            exp1.clone(),
                                            GroupApprovalAction::Permission {
                                                yes: true,
                                                is_plan_exit,
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("grp-dock-deny-{pid}")))
                                    .debug_selector(|| "grp-dock-deny".into())
                                    .ghost()
                                    .xsmall()
                                    .disabled(submitting)
                                    .label(ctext::DENY.get())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send_group_approval_action(
                                            k2.clone(),
                                            sid,
                                            pk2.clone(),
                                            exp2.clone(),
                                            GroupApprovalAction::Permission {
                                                yes: false,
                                                is_plan_exit,
                                            },
                                            cx,
                                        );
                                    })),
                            ),
                    )
            }
            None if active.state == AgentState::Blocked => {
                let k1 = key.clone();
                let k2 = key.clone();
                let pk1 = prompt_key.clone();
                let pk2 = prompt_key.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(ctext::PERMISSION.get()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new(SharedString::from(format!("grp-dock-approve-{pid}")))
                                    .debug_selector(|| "grp-dock-approve".into())
                                    .primary()
                                    .xsmall()
                                    .disabled(submitting)
                                    .label(ctext::APPROVE.get())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send_group_approval_action(
                                            k1.clone(),
                                            sid,
                                            pk1.clone(),
                                            String::new(),
                                            GroupApprovalAction::Permission {
                                                yes: true,
                                                is_plan_exit: false,
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("grp-dock-deny-{pid}")))
                                    .debug_selector(|| "grp-dock-deny".into())
                                    .ghost()
                                    .xsmall()
                                    .disabled(submitting)
                                    .label(ctext::DENY.get())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.send_group_approval_action(
                                            k2.clone(),
                                            sid,
                                            pk2.clone(),
                                            String::new(),
                                            GroupApprovalAction::Permission {
                                                yes: false,
                                                is_plan_exit: false,
                                            },
                                            cx,
                                        );
                                    })),
                            ),
                    )
            }
            None => div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(text::GRP_QUESTION_OPEN_HINT.get()),
                )
                .child({
                    let open_host = key.host.clone();
                    Button::new(SharedString::from(format!("grp-dock-open-chat-{pid}")))
                        .debug_selector(|| "grp-dock-open-chat".into())
                        .primary()
                        .xsmall()
                        .label(text::OPEN_CHAT.get())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_bot_session_on(&open_host, &bid_body, sid, cx);
                        }))
                }),
        };

        Some(
            div().w_full().px_4().pb_1().flex_none().child(
                div()
                    .id(SharedString::from(format!("bot-group-approval-dock-{pid}")))
                    .debug_selector(|| "bot-group-approval-dock".into())
                    .w_full()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .mx_auto()
                    .p_3()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.agent_question)
                    .bg(p.card)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(header)
                    .child(prompt_body),
            ),
        )
    }

    #[expect(clippy::too_many_arguments, reason = "group composer + pickers")]
    fn render_group_composer(
        &self,
        pane: PaneId,
        key: &GroupRoomKey,
        input_state: &Entity<TextareaState>,
        members: &[SidebarBot],
        audience: &BotGroupReplyAudience,
        _draft: &str,
        sending: bool,
        active_run: bool,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let live_draft = input_state.read(cx).value();
        let draft = live_draft.as_ref();
        let cursor_byte = input_state.read(cx).cursor();
        let active_mention = self.active_group_mention(key, draft, cursor_byte, members);
        let mention_selected = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .map_or(0, |r| r.mention_selected);
        let stopping_all = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .is_some_and(|r| r.stopping_all);

        let pid = pane.get();
        let mention_scroll = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .map(|r| r.mention_scroll.clone());
        let composer_bounds = self
            .bot_ui
            .group_chat
            .rooms
            .get(key)
            .map(|r| std::rc::Rc::clone(&r.composer_bounds));
        let mention_menu = active_mention
            .as_ref()
            .map(|(at_pos, cursor_end, candidates)| {
                let at_pos = *at_pos;
                let cursor_end = *cursor_end;
                let selected_idx = mention_selected.min(candidates.len().saturating_sub(1));
                let dismiss_key = key.clone();
                let dismiss_token = mention_dismissal_key(draft, at_pos, cursor_end);
                let composer_bounds_for_dismiss = composer_bounds.clone();
                let mut list = div()
                    .id(SharedString::from(format!("group-mention-menu-{pid}")))
                    .debug_selector(|| "group-mention-menu".into())
                    .occlude()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_full()
                    .mb_1p5()
                    .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        let bounds = composer_bounds_for_dismiss.as_ref().and_then(|c| c.get());
                        if !mention_click_dismisses(ev.position, bounds) {
                            return;
                        }
                        if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&dismiss_key) {
                            room.mention_dismissed_at = Some(dismiss_token.clone());
                        }
                        cx.notify();
                    }))
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .when_some(
                        mention_scroll.as_ref(),
                        gpui::StatefulInteractiveElement::track_scroll,
                    )
                    .p_1()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.popover)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_0p5();
                for (idx, cand) in candidates.iter().enumerate() {
                    let is_selected = idx == selected_idx;
                    let k = key.clone();
                    let inp = input_state.clone();
                    let handle = cand.handle.clone();
                    if cand.bot_id.is_none() {
                        list = list.child(
                            Button::new(SharedString::from(format!("grp-mention-everyone-{pid}")))
                                .debug_selector(|| "grp-mention-everyone".into())
                                .ghost()
                                .xsmall()
                                .w_full()
                                .justify_start()
                                .toggled(is_selected)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_group_mention(
                                        &k,
                                        &inp,
                                        at_pos..cursor_end,
                                        &handle,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .text_size(ui::TEXT_XS)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .flex_none()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(text::GRP_EVERYONE_LABEL.get()),
                                                )
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_color(p.muted_foreground)
                                                        .child(text::GRP_EVERYONE_DESC.get()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_color(p.muted_foreground)
                                                .child(EVERYONE_HANDLE),
                                        ),
                                ),
                        );
                    } else if let Some(bot) = cand
                        .bot_id
                        .as_ref()
                        .and_then(|bid| members.iter().find(|b| &b.id == bid))
                    {
                        let name = bot.name.clone();
                        let av = self.bot_avatar(bot, 18., px(5.), p);
                        let mention_handle = format!("@{handle}");
                        let bot_sel = format!("grp-mention-{}", bot.id.as_str());
                        let bot_btn_id = format!("grp-mention-{pid}-{}", bot.id.as_str());
                        list = list.child(
                            Button::new(SharedString::from(bot_btn_id))
                                .debug_selector(move || bot_sel.clone())
                                .ghost()
                                .xsmall()
                                .w_full()
                                .justify_start()
                                .toggled(is_selected)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_group_mention(
                                        &k,
                                        &inp,
                                        at_pos..cursor_end,
                                        &handle,
                                        window,
                                        cx,
                                    );
                                }))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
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
                                                .gap_2()
                                                .child(av)
                                                .child(div().min_w_0().truncate().child(name))
                                                .when(bot.paused, |d| {
                                                    d.child(
                                                        div()
                                                            .flex_none()
                                                            .text_size(ui::TEXT_XS)
                                                            .text_color(p.warning)
                                                            .child(text::PAUSED_BADGE.get()),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .max_w(px(140.))
                                                .truncate()
                                                .text_size(ui::TEXT_XS)
                                                .text_color(p.muted_foreground)
                                                .child(mention_handle),
                                        ),
                                ),
                        );
                    }
                }
                list
            });

        let summary = reply_picker_summary(audience, draft, members);
        let prefix_label = format!("{}:", text::GRP_REPLIES_PREFIX.get());
        let this_picker = cx.weak_entity();
        let key_picker = key.clone();
        let members_picker = members.to_vec();
        let audience_picker = audience.clone();

        let reply_picker = Button::new(SharedString::from(format!(
            "group-reply-picker-{}",
            pane.get()
        )))
        .debug_selector(|| "group-reply-picker".into())
        .ghost()
        .xsmall()
        .max_w_full()
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .text_size(ui::TEXT_SM)
                .child(
                    div()
                        .flex_none()
                        .text_color(p.muted_foreground)
                        .child(prefix_label),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(p.foreground)
                        .child(summary),
                )
                .child(
                    Icon::new(IconName::ChevronDown)
                        .flex_none()
                        .size(px(12.))
                        .text_color(p.muted_foreground),
                ),
        )
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.item(menu_heading(text::GRP_REPLY_PICKER_TITLE.get()));
            for bot in &members_picker {
                let checked = matches!(
                    &audience_picker,
                    BotGroupReplyAudience::Bot { bot_id } if bot_id == &bot.id
                );
                let bid = bot.id.clone();
                let k = key_picker.clone();
                let t = this_picker.clone();
                let item_label = if bot.paused {
                    format!("{} ({})", bot.name, text::PAUSED_BADGE.get())
                } else {
                    bot.name.clone()
                };
                menu = menu.item(PopupMenuItem::new(item_label).checked(checked).on_click(
                    move |_, _, cx| {
                        t.update(cx, |s, cx| {
                            s.set_group_reply_audience(
                                k.clone(),
                                BotGroupReplyAudience::Bot {
                                    bot_id: bid.clone(),
                                },
                                cx,
                            );
                        })
                        .ok();
                    },
                ));
            }
            let k_all = key_picker.clone();
            let t_all = this_picker.clone();
            let k_mentions = key_picker.clone();
            let t_mentions = this_picker.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new(text::GRP_ALL_BOTS.get())
                        .checked(matches!(audience_picker, BotGroupReplyAudience::All))
                        .on_click(move |_, _, cx| {
                            t_all
                                .update(cx, |s, cx| {
                                    s.set_group_reply_audience(
                                        k_all.clone(),
                                        BotGroupReplyAudience::All,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                )
                .item(
                    PopupMenuItem::new(text::GRP_ONLY_MENTIONED.get())
                        .checked(matches!(audience_picker, BotGroupReplyAudience::Mentions))
                        .on_click(move |_, _, cx| {
                            t_mentions
                                .update(cx, |s, cx| {
                                    s.set_group_reply_audience(
                                        k_mentions.clone(),
                                        BotGroupReplyAudience::Mentions,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                )
        });

        let send_key = key.clone();
        let stop_key = key.clone();
        let key_kbd = key.clone();
        let inp_kbd = input_state.clone();
        let can_send = !draft.trim().is_empty() && !sending;

        let composer_bounds_probe = composer_bounds.map(|cell| {
            canvas(|_, _, _| {}, move |bounds, (), _, _| cell.set(Some(bounds)))
                .absolute()
                .size_full()
        });

        let inner_card = div()
            .id(SharedString::from(format!("group-composer-card-{pid}")))
            .debug_selector(|| "group-composer-card".into())
            .relative()
            .w_full()
            .p_2p5()
            .rounded(ui::RADIUS_XL)
            .border_1()
            .border_color(p.chat_composer_border())
            .bg(p.chat_composer_surface())
            .flex()
            .flex_col()
            .gap_1p5()
            .children(composer_bounds_probe)
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener({
                    let sync_key = key.clone();
                    move |_, _, window, cx| {
                        let sync_key = sync_key.clone();
                        let weak = cx.weak_entity();
                        window.defer(cx, move |_, cx| {
                            weak.update(cx, |this, cx| {
                                this.sync_group_mention_cursor(&sync_key, cx);
                            })
                            .ok();
                        });
                    }
                }),
            )
            .on_key_up(cx.listener({
                let sync_key = key.clone();
                move |_, e: &gpui::KeyUpEvent, window, cx| {
                    if matches!(
                        e.keystroke.key.as_str(),
                        "left" | "right" | "up" | "down" | "home" | "end"
                    ) {
                        let sync_key = sync_key.clone();
                        let weak = cx.weak_entity();
                        window.defer(cx, move |_, cx| {
                            weak.update(cx, |this, cx| {
                                this.sync_group_mention_cursor(&sync_key, cx);
                            })
                            .ok();
                        });
                    }
                }
            }))
            .on_action(
                cx.listener(|_, action: &gpui_component::input::Enter, _, cx| {
                    // Consume plain Enter and Cmd+Enter (`secondary && !shift`) so GPUI does not
                    // fall through to `\n`, while letting Shift+Enter (newline) and
                    // Secondary+Shift+Enter (ToggleZoomPane) propagate (`S-15`).
                    if action.shift {
                        cx.propagate();
                    }
                }),
            )
            .capture_action(cx.listener({
                let key_up = key.clone();
                let inp_up = input_state.clone();
                move |this, _: &gpui_component::input::MoveUp, window, cx| {
                    if Self::chat_input_is_composing(&inp_up, window, cx) {
                        return;
                    }
                    let draft_now = inp_up.read(cx).value().to_string();
                    let cursor_now = inp_up.read(cx).cursor();
                    let members_now = this.group_members_for_key(&key_up);
                    if let Some((_, _, candidates)) =
                        this.active_group_mention(&key_up, &draft_now, cursor_now, &members_now)
                    {
                        if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key_up) {
                            let len = candidates.len();
                            room.mention_selected = if room.mention_selected == 0 {
                                len.saturating_sub(1)
                            } else {
                                room.mention_selected.saturating_sub(1)
                            };
                            room.mention_scroll.scroll_to_item(room.mention_selected);
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .capture_action(cx.listener({
                let key_down = key.clone();
                let inp_down = input_state.clone();
                move |this, _: &gpui_component::input::MoveDown, window, cx| {
                    if Self::chat_input_is_composing(&inp_down, window, cx) {
                        return;
                    }
                    let draft_now = inp_down.read(cx).value().to_string();
                    let cursor_now = inp_down.read(cx).cursor();
                    let members_now = this.group_members_for_key(&key_down);
                    if let Some((_, _, candidates)) =
                        this.active_group_mention(&key_down, &draft_now, cursor_now, &members_now)
                    {
                        if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key_down) {
                            let len = candidates.len().max(1);
                            room.mention_selected = (room.mention_selected + 1) % len;
                            room.mention_scroll.scroll_to_item(room.mention_selected);
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .capture_action(cx.listener({
                let key_tab = key.clone();
                let inp_tab = input_state.clone();
                move |this, _: &gpui_component::input::IndentInline, window, cx| {
                    if Self::chat_input_is_composing(&inp_tab, window, cx) {
                        return;
                    }
                    if this.accept_active_group_mention(&key_tab, &inp_tab, window, cx) {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                if window.default_prevented()
                    || ev.keystroke.modifiers.modified()
                    || Self::chat_input_is_composing(&inp_kbd, window, cx)
                {
                    return;
                }
                let draft_now = inp_kbd.read(cx).value().to_string();
                let cursor_now = inp_kbd.read(cx).cursor();
                let members_now = this.group_members_for_key(&key_kbd);
                if let Some((at_pos, _, candidates)) =
                    this.active_group_mention(&key_kbd, &draft_now, cursor_now, &members_now)
                {
                    match ev.keystroke.key.as_str() {
                        "up" => {
                            if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key_kbd) {
                                let len = candidates.len();
                                room.mention_selected = if room.mention_selected == 0 {
                                    len.saturating_sub(1)
                                } else {
                                    room.mention_selected.saturating_sub(1)
                                };
                                room.mention_scroll.scroll_to_item(room.mention_selected);
                            }
                            cx.stop_propagation();
                            window.prevent_default();
                            cx.notify();
                        }
                        "down" => {
                            if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key_kbd) {
                                let len = candidates.len().max(1);
                                room.mention_selected = (room.mention_selected + 1) % len;
                                room.mention_scroll.scroll_to_item(room.mention_selected);
                            }
                            cx.stop_propagation();
                            window.prevent_default();
                            cx.notify();
                        }
                        "tab" => {
                            if this.accept_active_group_mention(&key_kbd, &inp_kbd, window, cx) {
                                cx.stop_propagation();
                                window.prevent_default();
                            }
                        }
                        "escape" => {
                            if let Some(room) = this.bot_ui.group_chat.rooms.get_mut(&key_kbd) {
                                room.mention_dismissed_at =
                                    Some(mention_dismissal_key(&draft_now, at_pos, cursor_now));
                            }
                            cx.stop_propagation();
                            window.prevent_default();
                            cx.notify();
                        }
                        "left" | "right" | "home" | "end" => {
                            let sync_key = key_kbd.clone();
                            let weak = cx.weak_entity();
                            window.defer(cx, move |_, cx| {
                                weak.update(cx, |this, cx| {
                                    this.sync_group_mention_cursor(&sync_key, cx);
                                })
                                .ok();
                            });
                        }
                        _ => {}
                    }
                } else if ev.keystroke.key == "escape" && active_run {
                    // Esc stops active group turn when `@mention` popup is closed (`BOT-04`/`CHAT-09`).
                    this.stop_group_turn(key_kbd.clone(), None, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                } else if matches!(
                    ev.keystroke.key.as_str(),
                    "left" | "right" | "up" | "down" | "home" | "end"
                ) {
                    let sync_key = key_kbd.clone();
                    let weak = cx.weak_entity();
                    window.defer(cx, move |_, cx| {
                        weak.update(cx, |this, cx| {
                            this.sync_group_mention_cursor(&sync_key, cx);
                        })
                        .ok();
                    });
                }
            }))
            .child(
                Textarea::new(input_state)
                    .small()
                    .appearance(false)
                    .w_full()
                    .min_w_0()
                    .accessibility_id("group-composer-input")
                    .aria_label(text::GRP_COMPOSER_HINT.get()),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(reply_picker),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(active_run, |d| {
                                d.child(
                                    Button::new(SharedString::from(format!(
                                        "group-composer-stop-{pid}"
                                    )))
                                    .debug_selector(|| "group-composer-stop".into())
                                    .icon(Icon::default().data(ui::icons::STOP_SQUARE_SVG))
                                    .tooltip(text::GROUP_STOP_BTN.get())
                                    .accessibility_label(text::GROUP_STOP_BTN.get())
                                    .secondary()
                                    .rounded(px(999.))
                                    .disabled(stopping_all)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.stop_group_turn(stop_key.clone(), None, cx);
                                    })),
                                )
                            })
                            .children(self.render_group_voice_control(pane, &send_key, sending, cx))
                            .child(
                                Button::new(SharedString::from(format!(
                                    "group-composer-send-{pid}"
                                )))
                                .debug_selector(|| "group-composer-send".into())
                                .icon(IconName::ArrowUp)
                                .tooltip(ctext::SEND.get())
                                .accessibility_label(text::GRP_SEND_BTN.get())
                                .primary()
                                .rounded(px(999.))
                                .disabled(!can_send)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.send_group_composer_message_from_click(
                                            send_key.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    ),
            );

        div()
            .w_full()
            .flex_none()
            .px_4()
            .pt_1()
            .pb_3()
            .bg(p.chat_canvas())
            .child(
                div()
                    .relative()
                    .w_full()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .mx_auto()
                    .child(inner_card)
                    .children(mention_menu),
            )
    }
}

/// Apply a group timeline scroll event to `state`, returning
/// `(should_notify, should_load_earlier)`. While an earlier-page fetch or its
/// scroll stabilization is active, `follow_paused` is held steady and no
/// redundant notify is requested.
fn apply_group_scroll_event(
    state: &mut RoomState,
    should_load: bool,
    is_following: bool,
) -> (bool, bool) {
    let next_paused = !is_following;
    let changed = if !state.loading_earlier && !state.load_earlier_scroll.is_active() {
        let ch = state.follow_paused != next_paused;
        state.follow_paused = next_paused;
        ch
    } else {
        false
    };
    let can_load = should_load
        && !is_following
        && !state.loading_earlier
        && state.room.as_ref().is_some_and(|r| r.has_earlier);
    (changed, can_load)
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_bots_ui::bots::avatar::Avatar;

    fn sample_bot(id: &str, slug: &str, name: &str) -> SidebarBot {
        SidebarBot {
            host: HostId::Local,
            id: BotId::new(id).unwrap(),
            name: name.to_owned(),
            emoji: None,
            avatar: Avatar::from_fields(None, None, None, name),
            avatar_color: None,
            description: String::new(),
            slug: slug.to_owned(),
            paused: false,
            agent_id: "claude".to_owned(),
            permission: krill_proto::agent::Permission::Manual,
            can_orchestrate_bots: false,
            workspace: None,
            attention: 0,
            items_open: 0,
            items_need_you: 0,
            access_requesters: Vec::new(),
            sessions: Vec::new(),
            schedules: Vec::new(),
            updated_at_ms: 0,
        }
    }

    #[test]
    fn reply_picker_and_mentions_behave_like_orca() {
        let members = vec![
            sample_bot("b1", "alice", "Alice"),
            sample_bot("b2", "bob-ops", "Bob Ops"),
        ];
        assert_eq!(
            reply_picker_summary(
                &BotGroupReplyAudience::Bot {
                    bot_id: members[0].id.clone()
                },
                "",
                &members
            ),
            "Alice"
        );
        assert_eq!(
            reply_picker_summary(&BotGroupReplyAudience::Mentions, "@alice check", &members),
            "Alice"
        );
        assert_eq!(
            reply_picker_summary(
                &BotGroupReplyAudience::Mentions,
                "@everyone hello",
                &members
            ),
            text::GRP_ALL_BOTS.get()
        );
        assert_eq!(
            trailing_mention_query("hey @al"),
            Some((4, "al".to_owned()))
        );
        assert_eq!(trailing_mention_query("email@domain.com"), None);
        assert_eq!(insert_mention_token("hey @al", 4, "alice"), "hey @alice ");
    }

    fn sample_room_msg(id: &str, body: &str, created_at_ms: u64) -> BotGroupMessage {
        BotGroupMessage {
            message_id: id.to_owned(),
            group_id: "grp-1".to_owned(),
            thread_id: "thr-main".to_owned(),
            sender_id: "owner".to_owned(),
            sender_name: "You".to_owned(),
            body: body.to_owned(),
            mentions: Vec::new(),
            created_at_ms,
            in_progress: false,
        }
    }

    fn sample_room(
        thread_id: Option<&str>,
        messages: Vec<BotGroupMessage>,
        has_earlier: bool,
    ) -> BotGroupRoomView {
        BotGroupRoomView {
            group: krill_proto::bots::BotGroupChat {
                id: "grp-1".to_owned(),
                name: "Crew".to_owned(),
                bot_ids: Vec::new(),
                description: String::new(),
                created_at_ms: 0,
                updated_at_ms: 0,
            },
            reply_audience: BotGroupReplyAudience::Mentions,
            threads: Vec::new(),
            active_thread_id: thread_id.map(str::to_owned),
            messages,
            has_earlier,
            active_turns: Vec::new(),
        }
    }

    #[test]
    fn merge_polled_room_preserves_earlier_messages_and_flags() {
        let prev = sample_room(
            Some("thr-main"),
            vec![
                sample_room_msg("m1", "old 1", 10),
                sample_room_msg("m2", "old 2", 20),
                sample_room_msg("m3", "mid 3", 30),
                sample_room_msg("m4", "draft", 40),
            ],
            false,
        );
        let polled = sample_room(
            Some("thr-main"),
            vec![
                sample_room_msg("m3", "mid 3", 30),
                sample_room_msg("m4", "final", 40),
                sample_room_msg("m5", "new 5", 50),
            ],
            true,
        );
        let merged = merge_polled_room(Some(&prev), polled);
        let ids: Vec<&str> = merged
            .messages
            .iter()
            .map(|m| m.message_id.as_str())
            .collect();
        assert_eq!(ids, vec!["m1", "m2", "m3", "m4", "m5"]);
        assert_eq!(merged.messages[3].body, "final");
        assert!(
            !merged.has_earlier,
            "should keep prev.has_earlier when older prefix is preserved"
        );

        // Switching threads discards previous thread messages.
        let other_thread = sample_room(
            Some("thr-other"),
            vec![sample_room_msg("m3", "other", 30)],
            true,
        );
        let replaced = merge_polled_room(Some(&prev), other_thread);
        assert_eq!(replaced.messages.len(), 1);
        assert!(replaced.has_earlier);

        // When no older prefix existed (overlap at index 0), polled has_earlier wins.
        let same_start = sample_room(
            Some("thr-main"),
            vec![sample_room_msg("m1", "old 1", 10)],
            true,
        );
        let merged_zero = merge_polled_room(Some(&prev), same_start);
        assert_eq!(merged_zero.messages.len(), 1);
        assert!(merged_zero.has_earlier);
    }

    #[test]
    fn same_group_thread_deduplicates_none_and_default_thread() {
        // Sidebar opened with None, room resolved thr-main; header clicks thr-main.
        assert!(same_group_thread(
            None,
            Some("thr-main"),
            Some("thr-main"),
            Some("thr-main")
        ));
        // Opened with explicit thr-main; sidebar clicks group (None).
        assert!(same_group_thread(
            Some("thr-main"),
            Some("thr-main"),
            None,
            Some("thr-main")
        ));
        // Sidebar opened with None (resolved thr-main); header clicks secondary thr-2.
        assert!(!same_group_thread(
            None,
            Some("thr-main"),
            Some("thr-2"),
            Some("thr-main")
        ));
        // Secondary thread pane does not match default None request when default is thr-main.
        assert!(!same_group_thread(
            Some("thr-2"),
            Some("thr-2"),
            None,
            Some("thr-main")
        ));
        // Group with no threads yet: None matches None.
        assert!(same_group_thread(None, None, None, None));
    }

    #[test]
    fn format_elapsed_uses_localized_templates() {
        assert_eq!(
            format_elapsed(42_500),
            text::GRP_ELAPSED_SEC.format(&[("s", "42")])
        );
        assert_eq!(
            format_elapsed(125_000),
            text::GRP_ELAPSED_MIN_SEC.format(&[("m", "2"), ("s", "5")])
        );
    }

    #[test]
    fn targeted_group_invalidation_only_resets_changed_rooms() {
        let mut rooms = HashMap::new();
        let k1 = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-a".to_owned(),
            thread_id: None,
        };
        let k2 = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-b".to_owned(),
            thread_id: None,
        };
        rooms.insert(
            k1.clone(),
            RoomState {
                last_poll_ms: 9_999,
                ..RoomState::default()
            },
        );
        rooms.insert(
            k2.clone(),
            RoomState {
                last_poll_ms: 9_999,
                ..RoomState::default()
            },
        );

        invalidate_rooms_map(
            &mut rooms,
            Some(&HostId::Local),
            Some(&["grp-a".to_owned()]),
        );
        assert_eq!(rooms[&k1].last_poll_ms, 0);
        assert_eq!(
            rooms[&k2].last_poll_ms, 9_999,
            "unrelated group room must not be invalidated (#47523)"
        );

        invalidate_rooms_map(&mut rooms, None, None);
        assert_eq!(rooms[&k2].last_poll_ms, 0);
    }

    #[test]
    fn resolved_thread_id_uses_loaded_active_thread_when_key_is_none() {
        let key_none = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-1".to_owned(),
            thread_id: None,
        };
        let state = RoomState {
            room: Some(sample_room(Some("thr-main"), Vec::new(), false)),
            ..Default::default()
        };
        assert_eq!(
            resolved_thread_id(&key_none, Some(&state)).as_deref(),
            Some("thr-main")
        );

        let key_explicit = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-1".to_owned(),
            thread_id: Some("thr-2".to_owned()),
        };
        assert_eq!(
            resolved_thread_id(&key_explicit, Some(&state)).as_deref(),
            Some("thr-2")
        );
    }

    #[test]
    fn group_turn_display_body_clamps_long_finished_messages_and_closes_fences() {
        let short = (1..=8)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (out, clamped) = group_turn_display_body(&short, false);
        assert!(!clamped);
        assert_eq!(out, short);

        let long = (1..=12)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (collapsed, clamped) = group_turn_display_body(&long, false);
        assert!(clamped);
        assert!(collapsed.contains("line 8"));
        assert!(!collapsed.contains("line 9"));
        assert!(collapsed.ends_with("\n…"));

        let (expanded, clamped_exp) = group_turn_display_body(&long, true);
        assert!(!clamped_exp);
        assert_eq!(expanded, long);

        let fenced = "intro\n```rust\nfn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\nfn f() {}\nfn g() {}\n```";
        let (fenced_collapsed, fenced_clamped) = group_turn_display_body(fenced, false);
        assert!(fenced_clamped);
        assert!(
            fenced_collapsed.ends_with("\n```\n…"),
            "clamped code fence should be closed before ellipsis, got {fenced_collapsed:?}"
        );

        let huge_single_line = "한글".repeat(10_000);
        let (clamped_body, clamped_flag) = group_turn_display_body(&huge_single_line, false);
        assert!(
            clamped_flag,
            "50 KiB single-line turn must collapse when not expanded"
        );
        assert!(clamped_body.len() <= TURN_COLLAPSE_BYTE_LIMIT + 16);
        assert!(clamped_body.ends_with("\n…"));

        let (expanded_huge, expanded_flag) = group_turn_display_body(&huge_single_line, true);
        assert!(!expanded_flag);
        assert_eq!(expanded_huge.len(), huge_single_line.len());
    }

    #[test]
    fn cursor_aware_mentions_preserve_suffix_match_spaced_names_and_group_session_scope() {
        let members = vec![
            sample_bot("b1", "alice", "Alice"),
            sample_bot("b2", "bob-ops", "Bob Ops"),
        ];

        // BOT-08: mid-draft cursor-aware mention detection & splice preserving trailing text.
        let draft = "hey @al please check";
        let cursor = "hey @al".len();
        assert_eq!(
            mention_query_at_cursor(draft, cursor, &members),
            Some((4, cursor, "al".to_owned()))
        );
        let (spliced, new_cursor) = splice_mention_token(draft, 4, cursor, "alice");
        assert_eq!(spliced, "hey @alice please check");
        assert_eq!(new_cursor, "hey @alice ".len());

        // SHELL-5a: multi-byte horizontal whitespace (CJK ideographic space, NBSP) advances by
        // `len_utf8()` on a valid UTF-8 boundary, while `\n` / `\r` is NOT reused as a separator.
        let cjk = "@al\u{3000}안녕";
        let (spliced_cjk, cur_cjk) = splice_mention_token(cjk, 0, "@al".len(), "alice");
        assert_eq!(spliced_cjk, "@alice\u{3000}안녕");
        assert!(spliced_cjk.is_char_boundary(cur_cjk));
        assert_eq!(cur_cjk, "@alice\u{3000}".len());
        assert_eq!(
            byte_offset_to_position(&spliced_cjk, cur_cjk),
            gpui_component::input::Position::new(0, 7)
        );

        let nbsp = "hi @al\u{00A0}there";
        let (spliced_nbsp, cur_nbsp) = splice_mention_token(nbsp, 3, "hi @al".len(), "alice");
        assert_eq!(spliced_nbsp, "hi @alice\u{00A0}there");
        assert!(spliced_nbsp.is_char_boundary(cur_nbsp));
        assert_eq!(cur_nbsp, "hi @alice\u{00A0}".len());

        let newline = "@al\nsecond line";
        let (spliced_nl, cur_nl) = splice_mention_token(newline, 0, "@al".len(), "alice");
        assert_eq!(spliced_nl, "@alice \nsecond line");
        assert_eq!(cur_nl, "@alice ".len());
        assert_eq!(
            byte_offset_to_position(&spliced_nl, cur_nl),
            gpui_component::input::Position::new(0, 7)
        );

        // `byte_offset_to_position` floors mid-character byte offsets instead of jumping to end.
        assert_eq!(
            byte_offset_to_position("가나다", 1),
            gpui_component::input::Position::new(0, 0)
        );

        // BOT-28: spaced display name prefix matches `@Bob Ops`.
        let spaced = "ping @Bob O";
        assert_eq!(
            mention_query_at_cursor(spaced, spaced.len(), &members),
            Some((5, spaced.len(), "Bob O".to_owned()))
        );
        assert_eq!(
            mention_query_at_cursor("ping @Bob unknown", 17, &members),
            None
        );

        // BOT-06: strict `(group:<gid>:<tid>)` and legacy `(group:<gid>)` session scoping.
        assert!(session_belongs_to_group(
            "Alice (group:g1:t1)",
            "g1",
            Some("t1")
        ));
        assert!(!session_belongs_to_group(
            "Alice (group:g1:t2)",
            "g1",
            Some("t1")
        ));
        assert!(session_belongs_to_group("Alice (group:g1:t2)", "g1", None));
        assert!(session_belongs_to_group(
            "Alice (group:g1)",
            "g1",
            Some("t1")
        ));
        assert!(!session_belongs_to_group("Alice (group:g2:t1)", "g1", None));
        assert!(!session_belongs_to_group("Alice", "g1", None));
    }

    fn sample_chat_item(tool_id: &str, kind: ChatItemKind, text: &str) -> ChatItem {
        ChatItem {
            tool_id: tool_id.to_owned(),
            kind,
            text: text.to_owned(),
            ..ChatItem::default()
        }
    }

    #[test]
    fn latest_pending_prompt_stops_at_turn_boundary() {
        // Active question at tail is surfaced.
        let active = [
            sample_chat_item("u1", ChatItemKind::User, "hello"),
            sample_chat_item("q1", ChatItemKind::Question, "Pick an option?"),
        ];
        assert_eq!(
            latest_pending_prompt_item(active.iter()).map(|i| i.tool_id.as_str()),
            Some("q1")
        );

        // Historical question/permission followed by a newer User / Assistant / ToolResult turn is ignored.
        for boundary in [
            ChatItemKind::User,
            ChatItemKind::Assistant,
            ChatItemKind::ToolResult,
        ] {
            let items = [
                sample_chat_item("p1", ChatItemKind::Permission, "Run cargo test?"),
                sample_chat_item("b1", boundary, "done"),
            ];
            assert!(
                latest_pending_prompt_item(items.iter()).is_none(),
                "historical prompt before {boundary:?} must not be surfaced"
            );
        }

        // Permission after a newer Assistant turn IS surfaced.
        let newer = [
            sample_chat_item("q1", ChatItemKind::Question, "old question"),
            sample_chat_item("a1", ChatItemKind::Assistant, "working on it"),
            sample_chat_item("p2", ChatItemKind::Permission, "Allow write?"),
        ];
        assert_eq!(
            latest_pending_prompt_item(newer.iter()).map(|i| i.tool_id.as_str()),
            Some("p2")
        );
    }

    #[test]
    fn plan_group_approval_steps_verifies_live_screen_and_rejects_unverified_or_multiselect() {
        // 1. Live numbered menu with cursor on option 1: choosing deny plans Down + Down + Enter.
        let menu_screen = plain_capture_to_cells(
            "Do you want to run cargo test?\n\
             ❯ 1. Yes, allow once\n\
               2. Yes, always\n\
               3. No, cancel\n\
             Enter to select · Esc to cancel",
        );
        let deny_steps = plan_group_approval_steps(
            &menu_screen,
            "Do you want to run cargo test?",
            &GroupApprovalAction::Permission {
                yes: false,
                is_plan_exit: false,
            },
        )
        .expect("should plan deny steps for numbered menu");
        assert_eq!(
            deny_steps,
            vec![b"\x1b[B".to_vec(), b"\x1b[B".to_vec(), b"\r".to_vec()]
        );

        let approve_steps = plan_group_approval_steps(
            &menu_screen,
            "Do you want to run cargo test?",
            &GroupApprovalAction::Permission {
                yes: true,
                is_plan_exit: false,
            },
        )
        .expect("should plan approve steps for numbered menu");
        assert_eq!(approve_steps, vec![b"\r".to_vec()]);

        // 2. Mismatched expected prompt must fail closed even if a different numbered menu is on screen.
        assert!(
            plan_group_approval_steps(
                &menu_screen,
                "Delete production database?",
                &GroupApprovalAction::Permission {
                    yes: true,
                    is_plan_exit: false,
                },
            )
            .is_err()
        );

        // 3. ExitPlanMode permission matches a live plan-approval menu even when item text summarizes the plan.
        let plan_screen = plain_capture_to_cells(
            "Ready to implement this plan?\n\
             ❯ 1. Yes, auto-accept edits\n\
               2. Keep planning\n\
             Enter to select",
        );
        let plan_steps = plan_group_approval_steps(
            &plan_screen,
            "Refactor auth middleware and add tests",
            &GroupApprovalAction::Permission {
                yes: true,
                is_plan_exit: true,
            },
        )
        .expect("ExitPlanMode should match live plan approval menu");
        assert_eq!(plan_steps, vec![b"\r".to_vec()]);

        // 4. Plain shell screen with no prompt must fail closed (never send blind bytes).
        let shell_screen = plain_capture_to_cells("$ ls -la\ntotal 0\n$ ");
        assert!(
            plan_group_approval_steps(
                &shell_screen,
                "Allow bash?",
                &GroupApprovalAction::Permission {
                    yes: true,
                    is_plan_exit: false,
                },
            )
            .is_err()
        );

        // 5. Multi-select question must be rejected with fallback error.
        assert!(
            plan_group_approval_steps(
                &menu_screen,
                "Do you want to run cargo test?",
                &GroupApprovalAction::QuestionChoice {
                    index: 0,
                    label: "Yes, allow once".to_owned(),
                    multi_select: true,
                }
            )
            .is_err()
        );

        // 6. "Other" custom text option must be rejected with fallback error.
        let other_screen = plain_capture_to_cells(
            "Which database?\n\
             ❯ 1. Postgres\n\
               2. Other\n\
             Enter to select",
        );
        assert!(
            plan_group_approval_steps(
                &other_screen,
                "Which database?",
                &GroupApprovalAction::QuestionChoice {
                    index: 1,
                    label: "Other".to_owned(),
                    multi_select: false,
                }
            )
            .is_err()
        );

        // 7. In-flight duplicate guard key uniqueness per (session, prompt).
        let item = sample_chat_item("perm-42", ChatItemKind::Permission, "Run rm?");
        let key = approval_prompt_key(Some(&item), AgentState::Blocked);
        assert_eq!(key, "perm-42");
        let mut room = RoomState::default();
        assert!(room.approval_in_flight.insert((SessionId(7), key.clone())));
        assert!(!room.approval_in_flight.insert((SessionId(7), key)));
    }

    #[test]
    fn load_earlier_scroll_preserve_shifts_offset_handles_lag_and_cancels_on_error() {
        let mut preserve = LoadEarlierScrollPreserve::default();
        assert!(!preserve.is_active());
        assert_eq!(preserve.reconcile(0.0, 460.0), None);
        assert!(!preserve.take_reconcile_frame());

        // 1. Prepending earlier messages shifts offset by -delta once layout grows (handling 1-frame lag).
        preserve.arm(460.0);
        assert!(preserve.is_active());
        // First render frame before GPUI layout measures prepended height asks for a follow-up frame.
        assert_eq!(preserve.reconcile(0.0, 460.0), None);
        assert!(preserve.take_reconcile_frame());
        // Second render frame sees max_y grew 460 -> 700 (+240px): offset 0 shifts to -240.
        assert_eq!(preserve.reconcile(0.0, 700.0), Some(-240.0));
        assert!(!preserve.is_active());
        assert!(!preserve.take_reconcile_frame());

        // 2. Non-zero offset shifts cleanly and clamps to [-max_y, 0.0].
        preserve.arm(500.0);
        assert_eq!(preserve.reconcile(-120.0, 650.0), Some(-270.0));
        assert!(!preserve.is_active());

        // 3. Exhausting wait frames clears preservation if layout never grows (e.g. content still fits viewport).
        preserve.arm(0.0);
        assert_eq!(preserve.reconcile(0.0, 0.0), None);
        assert!(preserve.take_reconcile_frame());
        assert_eq!(preserve.reconcile(0.0, 0.0), None);
        assert!(preserve.take_reconcile_frame());
        assert_eq!(preserve.reconcile(0.0, 0.0), None);
        assert!(!preserve.take_reconcile_frame());
        assert!(!preserve.is_active());

        // 4. Failed, empty, /clear, or send cancels preservation cleanly so future bottom messages never jump up.
        preserve.arm(700.0);
        preserve.cancel();
        assert!(!preserve.is_active());
        assert_eq!(preserve.reconcile(-700.0, 900.0), None);
        assert!(!preserve.take_reconcile_frame());
    }

    #[test]
    fn load_earlier_scroll_preserve_ignores_inflight_bottom_growth_until_armed() {
        let mut preserve = LoadEarlierScrollPreserve::default();

        // While load_earlier RPC is in flight, preservation stays unarmed (cancelled).
        // Bottom content growth (e.g. active bot reply / streaming preview / resize) from 460 -> 620
        // must NOT shift the scroll offset and must NOT consume or invalidate preservation.
        preserve.cancel();
        assert!(!preserve.is_active());
        assert_eq!(preserve.reconcile(0.0, 460.0), None);
        assert_eq!(preserve.reconcile(0.0, 620.0), None);
        assert!(!preserve.take_reconcile_frame());

        // When the RPC completes with prepended messages, we arm using the fresh pre-prepend max_y (620.0).
        preserve.arm(620.0);
        assert!(preserve.is_active());
        // Pre-layout frame requests a follow-up frame without shifting.
        assert_eq!(preserve.reconcile(0.0, 620.0), None);
        assert!(preserve.take_reconcile_frame());
        // Post-layout frame sees prepended height (+240px: 620 -> 860) and shifts offset by -240.0.
        assert_eq!(preserve.reconcile(0.0, 860.0), Some(-240.0));
        assert!(!preserve.is_active());
        assert!(!preserve.take_reconcile_frame());
    }

    #[test]
    fn live_preview_hides_pure_quiet_marker_and_strips_trailing_marker() {
        let make = |kind: ChatItemKind, title: &str, text: &str| ChatItem {
            kind,
            title: title.into(),
            text: text.into(),
            ..Default::default()
        };

        // Pure [[KRILL_QUIET]] alone must never flash as a live preview.
        assert_eq!(
            live_preview_from_items(&[make(ChatItemKind::Assistant, "", "[[KRILL_QUIET]]")]),
            None
        );
        assert_eq!(
            live_preview_from_items(&[make(
                ChatItemKind::Assistant,
                "Reply",
                "  \n[[KRILL_QUIET]]\n[[KRILL_QUIET]]  "
            )]),
            None
        );

        // Pure quiet after a tool/earlier message falls back to the earlier visible item.
        assert_eq!(
            live_preview_from_items(&[
                make(ChatItemKind::ToolCall, "Read", "Cargo.toml"),
                make(ChatItemKind::Assistant, "", "[[KRILL_QUIET]]"),
            ]),
            Some("Read: Cargo.toml".to_owned())
        );

        // Prose + trailing quiet strips the marker.
        assert_eq!(
            live_preview_from_items(&[make(
                ChatItemKind::Assistant,
                "",
                "Checked inbox, nothing urgent.\n[[KRILL_QUIET]]"
            )]),
            Some("Checked inbox, nothing urgent.".to_owned())
        );

        // Mid-sentence backtick mention and user prompts stay untouched.
        assert_eq!(
            live_preview_from_items(&[make(
                ChatItemKind::Assistant,
                "",
                "Use `[[KRILL_QUIET]]` when silent."
            )]),
            Some("Use `[[KRILL_QUIET]]` when silent.".to_owned())
        );
        assert_eq!(
            live_preview_from_items(&[make(ChatItemKind::User, "", "Explain [[KRILL_QUIET]]")]),
            Some("Explain [[KRILL_QUIET]]".to_owned())
        );
    }

    #[test]
    fn group_mention_dismissal_clears_when_query_or_token_changes() {
        let dismissed = Some(mention_dismissal_key("hi @al", 3, 6));
        assert_eq!(dismissed, Some((3, "al".to_owned())));

        // Same `@` and exact same query keeps dismissal active.
        assert_eq!(
            retain_mention_dismissal(dismissed.clone(), Some((3, "al"))),
            Some((3, "al".to_owned()))
        );
        // Typing another character (`@ali`) or backspacing (`@a`) clears dismissal so popup reopens.
        assert_eq!(
            retain_mention_dismissal(dismissed.clone(), Some((3, "ali"))),
            None
        );
        assert_eq!(
            retain_mention_dismissal(dismissed.clone(), Some((3, "a"))),
            None
        );
        // Moving onto a different `@` or leaving the token clears dismissal.
        assert_eq!(
            retain_mention_dismissal(dismissed.clone(), Some((10, "al"))),
            None
        );
        assert_eq!(retain_mention_dismissal(dismissed, None), None);
    }

    #[test]
    fn group_mention_click_inside_composer_does_not_dismiss() {
        use gpui::point;
        let composer = Bounds {
            origin: point(px(100.), px(400.)),
            size: gpui::size(px(500.), px(90.)),
        };
        assert!(!mention_click_dismisses(
            point(px(250.), px(430.)),
            Some(composer)
        ));
        assert!(mention_click_dismisses(
            point(px(250.), px(200.)),
            Some(composer)
        ));
        assert!(mention_click_dismisses(point(px(250.), px(430.)), None));
    }

    #[test]
    fn group_thread_strip_keeps_active_visible_and_puts_rest_in_overflow() {
        let threads = ["t0", "t1", "t2", "t3", "t4", "t5"];

        // Active thread within first 4 stays in place; t4 & t5 overflow.
        let (vis, over) = split_group_thread_strip(&threads, Some("t2"), 4);
        assert_eq!(vis, vec![0, 1, 2, 3]);
        assert_eq!(over, vec![4, 5]);

        // Active thread beyond index 3 is promoted into the strip; replaced slot moves to overflow.
        let (vis, over) = split_group_thread_strip(&threads, Some("t5"), 4);
        assert_eq!(vis, vec![0, 1, 2, 5]);
        assert_eq!(over, vec![3, 4]);

        // 4 or fewer threads produce no overflow.
        let short = ["t0", "t1", "t2", "t3"];
        let (vis, over) = split_group_thread_strip(&short, Some("t3"), 4);
        assert_eq!(vis, vec![0, 1, 2, 3]);
        assert!(over.is_empty());
    }

    #[test]
    fn group_draft_restore_after_failed_send_never_overwrites_new_typing() {
        assert_eq!(
            draft_to_restore_after_failed_send("", "original draft"),
            Some("original draft".to_owned())
        );
        assert_eq!(
            draft_to_restore_after_failed_send("follow up", "original draft"),
            None
        );
        assert_eq!(draft_to_restore_after_failed_send("", ""), None);
    }

    #[gpui::test]
    fn e02_e05_group_owner_bubble_compact_height_and_new_thread_localized(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Context, Render, Window};

        struct OwnerBubbleHarness {
            msg: BotGroupMessage,
        }
        impl Render for OwnerBubbleHarness {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let p = ui::palette(cx);
                div().w(px(760.)).h(px(400.)).flex().flex_col().p_4().child(
                    Shell::render_owner_message(1, &self.msg, 1_700_000_005_000, p),
                )
            }
        }

        let prev_lang = krill_app_core::i18n::language();
        cx.update(|cx| {
            gpui_component::init(cx);
            krill_app_core::i18n::set_language(krill_app_core::i18n::Language::Ko, cx);
        });
        let msg = BotGroupMessage {
            message_id: "m-e02".into(),
            group_id: "grp-1".into(),
            thread_id: "thr-1".into(),
            sender_id: "owner".into(),
            sender_name: "owner".into(),
            body: "두 번째 스레드 테스트 메시지입니다.".into(),
            created_at_ms: 1_700_000_000_000,
            mentions: Vec::new(),
            in_progress: false,
        };
        let (_view, vcx) = cx.add_window_view(|_, _| OwnerBubbleHarness { msg });
        vcx.run_until_parked();
        let bounds = vcx
            .debug_bounds("grp-owner-bubble")
            .expect("owner bubble bounds must be measured");
        assert!(
            bounds.size.height < px(80.),
            "E-02: 1-line Korean group owner bubble must stay compact (<80px, not 170px), got {:?}",
            bounds.size
        );
        assert_eq!(text::GRP_THREAD_NEW.get(), "새 스레드");
        cx.update(|cx| krill_app_core::i18n::set_language(prev_lang, cx));
    }

    #[test]
    fn s03_s04_group_no_reply_hint_paused_picker_and_optimistic_reconcile() {
        let mut alice = sample_bot("b1", "alice", "Alice");
        let mut bob = sample_bot("b2", "bob", "Bob");
        alice.paused = true;
        bob.paused = false;
        let members = vec![alice.clone(), bob.clone()];

        // S-03: Mentions mode without mention -> NoMentionInMentionsMode.
        assert_eq!(
            classify_no_reply_hint(&BotGroupReplyAudience::Mentions, &[], &members),
            GroupNoReplyHint::NoMentionInMentionsMode
        );
        // S-03: Targeting paused bot -> AllTargetsPaused with exact paused bot_id.
        assert_eq!(
            classify_no_reply_hint(
                &BotGroupReplyAudience::Bot {
                    bot_id: alice.id.clone(),
                },
                &[],
                &members
            ),
            GroupNoReplyHint::AllTargetsPaused {
                bot_ids: vec![alice.id.clone()],
            }
        );
        // S-03: Mentioning paused bot directly -> AllTargetsPaused.
        assert_eq!(
            classify_no_reply_hint(
                &BotGroupReplyAudience::Mentions,
                std::slice::from_ref(&alice.id),
                &members
            ),
            GroupNoReplyHint::AllTargetsPaused {
                bot_ids: vec![alice.id.clone()],
            }
        );
        // S-03: reply_picker_summary indicates paused target.
        let paused_summary = reply_picker_summary(
            &BotGroupReplyAudience::Bot {
                bot_id: alice.id.clone(),
            },
            "",
            &members,
        );
        assert!(
            paused_summary.contains(text::PAUSED_BADGE.get()),
            "S-03: paused reply target summary must show paused badge, got {paused_summary:?}"
        );
        let all_paused = vec![alice.clone()];
        let all_paused_summary = reply_picker_summary(&BotGroupReplyAudience::All, "", &all_paused);
        assert!(
            all_paused_summary.contains(text::PAUSED_BADGE.get()),
            "S-03: All audience when every member is paused must show paused badge"
        );

        // S-04: Timeout detector and optimistic message matching.
        assert!(is_group_send_timeout_error(
            "cannot talk to krilld: timed out"
        ));
        assert!(is_group_send_timeout_error(
            "Resource temporarily unavailable (os error 35)"
        ));
        assert!(!is_group_send_timeout_error("group not found"));
        let pending = BotGroupMessage {
            message_id: format!("{LOCAL_OPTIMISTIC_MSG_PREFIX}1"),
            group_id: "grp-1".into(),
            thread_id: "thr-1".into(),
            sender_id: "owner".into(),
            sender_name: "You".into(),
            body: "hello team".into(),
            mentions: Vec::new(),
            created_at_ms: 100_000,
            in_progress: false,
        };
        let persisted = BotGroupMessage {
            message_id: "srv-msg-1".into(),
            group_id: "grp-1".into(),
            thread_id: "thr-1".into(),
            sender_id: "owner".into(),
            sender_name: "You".into(),
            body: "hello team".into(),
            mentions: Vec::new(),
            created_at_ms: 101_000,
            in_progress: false,
        };
        assert!(
            optimistic_message_matches_server(&pending, &persisted),
            "S-04: local optimistic placeholder must reconcile with daemon-persisted owner message"
        );

        // Overlapping poll must never lock a local optimistic placeholder into `room.messages`.
        let prev = BotGroupRoomView {
            group: krill_proto::bots::BotGroupChat {
                id: "grp-1".into(),
                name: "Team".into(),
                description: String::new(),
                bot_ids: vec![alice.id.clone()],
                created_at_ms: 1,
                updated_at_ms: 1,
            },
            reply_audience: BotGroupReplyAudience::All,
            threads: Vec::new(),
            active_thread_id: Some("thr-1".into()),
            messages: vec![pending, persisted.clone()],
            has_earlier: false,
            active_turns: Vec::new(),
        };
        let polled = BotGroupRoomView {
            messages: vec![persisted.clone()],
            ..prev.clone()
        };
        let merged = merge_polled_room(Some(&prev), polled);
        assert_eq!(merged.messages.len(), 1);
        assert_eq!(merged.messages[0].message_id, persisted.message_id);
    }

    #[test]
    fn poll_group_member_sessions_runs_members_concurrently() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let in_flight_cb = Arc::clone(&in_flight);
        let peak_cb = Arc::clone(&peak);
        let call: krill_app_core::resources::Call = Arc::new(move |req| {
            let Request::AgentHistory(Action::ChatPoll { session, .. }) = req else {
                panic!("expected ChatPoll");
            };
            let current = in_flight_cb.fetch_add(1, Ordering::SeqCst) + 1;
            peak_cb.fetch_max(current, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(40));
            in_flight_cb.fetch_sub(1, Ordering::SeqCst);
            Ok(Reply::AgentHistory(Response::ChatPolled(
                krill_proto::agent_history::ChatPollSnapshot {
                    bound: true,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: format!("member-{}", session.0),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )))
        });

        let sessions = [SessionId(11), SessionId(12), SessionId(13), SessionId(14)];
        let map = poll_group_member_sessions(&sessions, &call);
        assert_eq!(map.len(), 4);
        for sid in sessions {
            assert_eq!(map[&sid][0].text, format!("member-{}", sid.0));
        }
        assert!(
            peak.load(Ordering::SeqCst) >= 2,
            "member ChatPoll calls must execute concurrently, got peak={}",
            peak.load(Ordering::SeqCst)
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    fn set_group_reply_audience_ignores_stale_error_rollback_when_audience_gen_advanced(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (view, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("grp-audience-stale-rollback"),
        );
        let key = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-race".to_owned(),
            thread_id: Some("thr-1".to_owned()),
        };
        let rpc1_ran = Arc::new(AtomicBool::new(false));
        let rpc2_ran = Arc::new(AtomicBool::new(false));
        let rpc1_ran_cb = Arc::clone(&rpc1_ran);
        let rpc2_ran_cb = Arc::clone(&rpc2_ran);

        view.update(cx, |shell, _| {
            shell.sidebar_groups = vec![crate::shell::bot_section::SidebarGroup {
                host: HostId::Local,
                summary: krill_proto::bots::BotGroupSummary {
                    group: krill_proto::bots::BotGroupChat {
                        id: "grp-race".into(),
                        name: "Race Team".into(),
                        description: String::new(),
                        bot_ids: Vec::new(),
                        created_at_ms: 1,
                        updated_at_ms: 1,
                    },
                    reply_audience: BotGroupReplyAudience::Bot {
                        bot_id: BotId::new("bot-init").unwrap(),
                    },
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                },
            }];
            shell.bot_ui.group_chat.rooms.insert(
                key.clone(),
                RoomState {
                    reply_audience: BotGroupReplyAudience::Bot {
                        bot_id: BotId::new("bot-init").unwrap(),
                    },
                    ..RoomState::default()
                },
            );
            shell.bot_rpc_override = Some(Arc::new(move |req| match req {
                BotRpcRequest::SetGroupReplyAudience {
                    audience: BotGroupReplyAudience::All,
                    ..
                } => {
                    rpc1_ran_cb.store(true, Ordering::SeqCst);
                    Err("slow rpc1 failed".to_owned())
                }
                BotRpcRequest::SetGroupReplyAudience {
                    audience: BotGroupReplyAudience::Mentions,
                    ..
                } => {
                    rpc2_ran_cb.store(true, Ordering::SeqCst);
                    Ok(BotRpcResponse::Ok)
                }
                _ => Ok(BotRpcResponse::Ok),
            }));
        });

        // RPC #1 queues All (audience_gen = 1, will fail); RPC #2 supersedes with Mentions
        // (audience_gen = 2, succeeds) before RPC #1's failure callback runs.
        view.update(cx, |shell, cx| {
            shell.set_group_reply_audience(key.clone(), BotGroupReplyAudience::All, cx);
            shell.set_group_reply_audience(key.clone(), BotGroupReplyAudience::Mentions, cx);
        });
        cx.run_until_parked();

        assert!(rpc1_ran.load(Ordering::SeqCst), "RPC #1 must have executed");
        assert!(rpc2_ran.load(Ordering::SeqCst), "RPC #2 must have executed");
        view.read_with(cx, |shell, _| {
            let room = &shell.bot_ui.group_chat.rooms[&key];
            assert_eq!(
                room.reply_audience,
                BotGroupReplyAudience::Mentions,
                "stale RPC #1 error must not clobber newer succeeded RPC #2 room audience"
            );
            assert_eq!(
                shell.sidebar_groups[0].reply_audience,
                BotGroupReplyAudience::Mentions,
                "stale RPC #1 error must not clobber newer succeeded RPC #2 sidebar audience"
            );
            assert!(
                room.action_error.is_none(),
                "stale RPC #1 error must not overwrite current room action_error"
            );
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn load_earlier_group_messages_discards_stale_response_when_load_gen_or_poll_gen_advanced(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (view, cx) =
            crate::shell::tests::open(cx, crate::shell::tests::state_path("grp-earlier-stale-gen"));
        let key = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-pag".to_owned(),
            thread_id: Some("thr-1".to_owned()),
        };

        let initial_room = sample_room(
            Some("thr-1"),
            vec![sample_room_msg("m-new", "fresh message", 200)],
            true,
        );
        let stale_earlier_room = sample_room(
            Some("thr-1"),
            vec![sample_room_msg("m-stale", "stale pre-clear message", 100)],
            false,
        );
        let rpc_calls = Arc::new(AtomicUsize::new(0));
        let rpc_calls_cb = Arc::clone(&rpc_calls);

        view.update(cx, |shell, _| {
            shell.bot_ui.group_chat.rooms.insert(
                key.clone(),
                RoomState {
                    room: Some(initial_room.clone()),
                    ..RoomState::default()
                },
            );
            let stale_reply = stale_earlier_room.clone();
            shell.bot_rpc_override = Some(Arc::new(move |req| match req {
                BotRpcRequest::ReadGroupRoom {
                    before_message_id: Some(_),
                    ..
                } => {
                    rpc_calls_cb.fetch_add(1, Ordering::SeqCst);
                    Ok(BotRpcResponse::GroupRoom(stale_reply.clone()))
                }
                _ => Ok(BotRpcResponse::Ok),
            }));
        });

        // Subcase A: `load_gen` advances (thread clear + newer load) while RPC #1 is in flight.
        view.update(cx, |shell, cx| {
            shell.load_earlier_group_messages(key.clone(), cx);
            let state = shell.bot_ui.group_chat.rooms.get_mut(&key).unwrap();
            state.load_gen = state.load_gen.wrapping_add(1);
            state.loading_earlier = true;
            state.room = Some(sample_room(
                Some("thr-1"),
                vec![sample_room_msg("m-post-clear", "post clear", 300)],
                true,
            ));
        });
        cx.run_until_parked();
        assert_eq!(rpc_calls.load(Ordering::SeqCst), 1);
        view.read_with(cx, |shell, _| {
            let state = &shell.bot_ui.group_chat.rooms[&key];
            assert!(
                state.loading_earlier,
                "stale earlier response must NEVER clear loading_earlier for a newer request"
            );
            let ids: Vec<_> = state
                .room
                .as_ref()
                .unwrap()
                .messages
                .iter()
                .map(|m| m.message_id.as_str())
                .collect();
            assert_eq!(
                ids,
                ["m-post-clear"],
                "stale pre-clear pagination response must be discarded"
            );
        });

        // Subcase B: `poll_gen` advances (room invalidated/reloaded) while pagination is in flight.
        view.update(cx, |shell, cx| {
            shell
                .bot_ui
                .group_chat
                .rooms
                .get_mut(&key)
                .unwrap()
                .loading_earlier = false;
            shell.load_earlier_group_messages(key.clone(), cx);
            shell.invalidate_group_rooms(Some(&HostId::Local), Some(&["grp-pag".to_owned()]));
        });
        cx.run_until_parked();
        assert_eq!(rpc_calls.load(Ordering::SeqCst), 2);
        view.read_with(cx, |shell, _| {
            let state = &shell.bot_ui.group_chat.rooms[&key];
            assert!(
                !state.loading_earlier,
                "current load_gen request must clear loading_earlier even when poll_gen discarded payload"
            );
            let ids: Vec<_> = state
                .room
                .as_ref()
                .unwrap()
                .messages
                .iter()
                .map(|m| m.message_id.as_str())
                .collect();
            assert_eq!(
                ids,
                ["m-post-clear"],
                "pagination response arriving after poll_gen bump must be discarded"
            );
        });
    }

    #[gpui::test]
    fn group_timeline_list_scroll_up_and_prepend_keeps_anchor_screen_y(
        cx: &mut gpui::TestAppContext,
    ) {
        struct GroupVarView(gpui::ListState, std::rc::Rc<std::cell::RefCell<Vec<f32>>>);
        impl gpui::Render for GroupVarView {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let heights = self.1.clone();
                gpui::list(self.0.clone(), move |ix, _, _| {
                    let h = heights.borrow().get(ix).copied().unwrap_or(60.0);
                    gpui::div().h(gpui::px(h)).w_full().into_any_element()
                })
                .w_full()
                .h_full()
            }
        }

        let window_cx = cx.add_empty_window();
        let state = gpui::ListState::new(120, gpui::ListAlignment::Bottom, GROUP_LIST_OVERDRAW);
        state.set_follow_mode(gpui::FollowMode::Tail);

        let heights = std::rc::Rc::new(std::cell::RefCell::new(
            (0u16..120)
                .map(|i| 50.0 + f32::from((i * 37) % 180))
                .collect(),
        ));
        let view =
            window_cx.update(|_, cx| cx.new(|_| GroupVarView(state.clone(), heights.clone())));
        window_cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(360.), gpui::px(480.)),
            |_, _| view.clone().into_any_element(),
        );

        // Large upward scroll across unmeasured rows stays continuous and disengages follow.
        window_cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(180.), gpui::px(240.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(1_000.))),
            ..Default::default()
        });
        window_cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(360.), gpui::px(480.)),
            |_, _| view.clone().into_any_element(),
        );
        assert!(!state.is_following_tail());
        let anchor_ix = state.logical_scroll_top().item_ix;
        let anchor_y_before = state.bounds_for_item(anchor_ix).unwrap().top();

        // Prepend earlier group messages; anchor row screen Y must not move.
        {
            let mut h = heights.borrow_mut();
            let mut prefix: Vec<f32> = (0u8..30).map(|i| 70.0 + f32::from(i % 4) * 25.0).collect();
            prefix.append(&mut *h);
            *h = prefix;
        }
        state.splice(0..0, 30);
        window_cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(360.), gpui::px(480.)),
            |_, _| view.clone().into_any_element(),
        );
        assert_eq!(
            state.bounds_for_item(anchor_ix + 30).unwrap().top(),
            anchor_y_before
        );
        assert!(!state.is_following_tail());
    }

    #[cfg(unix)]
    #[gpui::test]
    fn group_scroll_handler_skips_notify_while_loading_earlier(cx: &mut gpui::TestAppContext) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (view, cx) =
            crate::shell::tests::open(cx, crate::shell::tests::state_path("grp-loading-notify"));
        let key = GroupRoomKey {
            host: HostId::Local,
            group_id: "grp-loading-notify".to_owned(),
            thread_id: Some("thr-1".to_owned()),
        };
        let notify_count = Arc::new(AtomicUsize::new(0));
        let notify_cb = Arc::clone(&notify_count);

        cx.update(|_, cx| {
            cx.observe(&view, move |_, _| {
                notify_cb.fetch_add(1, Ordering::SeqCst);
            })
            .detach();
        });

        let list_state = view.update(cx, |shell, cx| {
            let room = sample_room(
                Some("thr-1"),
                (0..40)
                    .map(|i| sample_room_msg(&format!("m-{i}"), "msg body", i))
                    .collect(),
                true,
            );
            let mut state = RoomState {
                room: Some(room),
                loading_earlier: true,
                follow_paused: false,
                ..RoomState::default()
            };
            let list = gpui::ListState::new(40, gpui::ListAlignment::Bottom, GROUP_LIST_OVERDRAW);
            list.set_follow_mode(gpui::FollowMode::Tail);
            let scroll_owner = cx.weak_entity();
            let scroll_key = key.clone();
            list.set_scroll_handler(move |ev, _, cx| {
                let should_load = ev.visible_range.start <= 6;
                let is_following = ev.is_following_tail;
                scroll_owner
                    .update(cx, |this, cx| {
                        let (changed, _) = if let Some(state) =
                            this.bot_ui.group_chat.rooms.get_mut(&scroll_key)
                        {
                            apply_group_scroll_event(state, should_load, is_following)
                        } else {
                            (false, false)
                        };
                        if changed {
                            cx.notify();
                        }
                    })
                    .ok();
            });
            state.timeline.list_state = Some(list.clone());
            shell.bot_ui.group_chat.rooms.insert(key.clone(), state);
            list
        });

        let list_view = cx.update(|_, cx| {
            struct Wrap(gpui::ListState);
            impl gpui::Render for Wrap {
                fn render(
                    &mut self,
                    _: &mut gpui::Window,
                    _: &mut gpui::Context<Self>,
                ) -> impl gpui::IntoElement {
                    gpui::list(self.0.clone(), |_, _, _| {
                        gpui::div().h(gpui::px(50.)).w_full().into_any_element()
                    })
                    .w_full()
                    .h_full()
                }
            }
            cx.new(|_| Wrap(list_state.clone()))
        });
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(300.), gpui::px(200.)),
            |_, _| list_view.clone().into_any_element(),
        );
        notify_count.store(0, Ordering::SeqCst);

        // Scroll upward while loading_earlier = true -> must NOT change follow_paused or notify.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(150.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(120.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(notify_count.load(Ordering::SeqCst), 0);
        view.read_with(cx, |shell, _| {
            assert!(!shell.bot_ui.group_chat.rooms[&key].follow_paused);
        });

        // Once loading_earlier finishes, upward scroll updates follow_paused and notifies.
        view.update(cx, |shell, _| {
            shell
                .bot_ui
                .group_chat
                .rooms
                .get_mut(&key)
                .unwrap()
                .loading_earlier = false;
        });
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(150.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(120.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(notify_count.load(Ordering::SeqCst) >= 1);
        view.read_with(cx, |shell, _| {
            assert!(shell.bot_ui.group_chat.rooms[&key].follow_paused);
        });
    }

    #[gpui::test]
    fn list_bottom_aligned_same_frame_wheel_after_bottom_and_scroll_to_end(
        cx: &mut gpui::TestAppContext,
    ) {
        struct SimpleView(gpui::ListState);
        impl gpui::Render for SimpleView {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::list(self.0.clone(), |_, _, _| {
                    gpui::div().h(gpui::px(50.)).w_full().into_any_element()
                })
                .w_full()
                .h_full()
            }
        }

        let cx = cx.add_empty_window();
        let state = gpui::ListState::new(40, gpui::ListAlignment::Bottom, gpui::px(100.));
        state.set_follow_mode(gpui::FollowMode::Tail);
        let view = cx.update(|_, cx| cx.new(|_| SimpleView(state.clone())));
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );
        assert!(state.is_following_tail());
        assert_eq!(state.logical_scroll_top().item_ix, 40);

        // Scroll up 250px (item 31) and draw so prepaint_scroll_top is stale above bottom.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(250.))),
            ..Default::default()
        });
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );
        assert_eq!(state.logical_scroll_top().item_ix, 31);

        // Same frame: big downward wheel hits bottom, then 50px upward wheel moves 36 -> 35.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-400.))),
            ..Default::default()
        });
        assert!(state.is_following_tail());
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(50.))),
            ..Default::default()
        });
        assert!(!state.is_following_tail());
        let top = state.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (35, gpui::px(0.)));

        // Same frame: scroll to bottom and down again stays following tail.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-300.))),
            ..Default::default()
        });
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-50.))),
            ..Default::default()
        });
        assert!(state.is_following_tail());

        // After scroll_to_end() from scrolled-up prepaint_scroll_top, upward wheel starts from 36.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(250.))),
            ..Default::default()
        });
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );
        state.scroll_to_end();
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(50.))),
            ..Default::default()
        });
        let top = state.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (35, gpui::px(0.)));
    }

    #[gpui::test]
    fn list_scroll_to_item_at_screen_offset_clamps_negative_y_for_measured_and_unmeasured(
        cx: &mut gpui::TestAppContext,
    ) {
        struct SimpleView(gpui::ListState);
        impl gpui::Render for SimpleView {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::list(self.0.clone(), |_, _, _| {
                    gpui::div().h(gpui::px(50.)).w_full().into_any_element()
                })
                .w_full()
                .h_full()
            }
        }

        let cx = cx.add_empty_window();
        let state = gpui::ListState::new(30, gpui::ListAlignment::Bottom, gpui::px(0.));
        state.set_follow_mode(gpui::FollowMode::Tail);
        let view = cx.update(|_, cx| cx.new(|_| SimpleView(state.clone())));
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );

        // Measured item 28 (50px tall) clamps immediately.
        state.scroll_to_item_at_screen_offset(28, gpui::px(-5000.));
        let top = state.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (28, gpui::px(50.)));

        // Unmeasured item 5 (50px tall) clamps on the next layout pass.
        state.scroll_to_item_at_screen_offset(5, gpui::px(-5000.));
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );
        let top = state.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (5, gpui::px(50.)));
    }

    #[gpui::test]
    fn list_scroll_to_preserving_delta_keeps_pending_inertia_on_prepend(
        cx: &mut gpui::TestAppContext,
    ) {
        struct SimpleView(gpui::ListState);
        impl gpui::Render for SimpleView {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::list(self.0.clone(), |_, _, _| {
                    gpui::div().h(gpui::px(50.)).w_full().into_any_element()
                })
                .w_full()
                .h_full()
            }
        }

        let cx = cx.add_empty_window();
        let state = gpui::ListState::new(50, gpui::ListAlignment::Bottom, gpui::px(0.));
        state.set_follow_mode(gpui::FollowMode::Tail);
        let view = cx.update(|_, cx| cx.new(|_| SimpleView(state.clone())));
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );

        // Scroll up into unmeasured region to queue pending_scroll_delta.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(120.))),
            ..Default::default()
        });
        let before = state.logical_scroll_top();
        state.splice(0..0, 5);
        state.scroll_to_preserving_delta(gpui::ListOffset {
            item_ix: before.item_ix + 5,
            offset_in_item: before.offset_in_item,
        });
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );
        assert!(
            state.logical_scroll_top().item_ix < before.item_ix + 5,
            "preserved inertia must move above re-anchored row, got {:?}",
            state.logical_scroll_top()
        );

        // Also check pivot preserving helper adds screen_y onto queued upward delta.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(gpui::px(100.), gpui::px(100.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(500.))),
            ..Default::default()
        });
        state.scroll_to_item_at_screen_offset_preserving_delta(30, gpui::px(40.));
        cx.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(200.), gpui::px(200.)),
            |_, _| view.clone().into_any_element(),
        );
        assert!(
            state.logical_scroll_top().item_ix < 29,
            "pivot preserving delta must consume both screen_y and queued upward inertia, got {:?}",
            state.logical_scroll_top()
        );
    }

    #[gpui::test]
    fn list_scroll_to_item_at_screen_offset_preserving_delta_clamps_unmeasured_both_directions(
        cx: &mut gpui::TestAppContext,
    ) {
        struct SimpleView(gpui::ListState);
        impl gpui::Render for SimpleView {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::list(self.0.clone(), |_, _, _| {
                    gpui::div().h(gpui::px(50.)).w_full().into_any_element()
                })
                .w_full()
                .h_full()
            }
        }

        // Case 1: Unmeasured + screen_y < 0 (larger than 50px height) + prev_delta > 0 (small: 20px).
        // Clamping offset_in_item to 50px before consuming +20px must land at (15, 30px), not (15, 4980px).
        {
            let cx = cx.add_empty_window();
            let state = gpui::ListState::new(40, gpui::ListAlignment::Bottom, gpui::px(0.));
            state.set_follow_mode(gpui::FollowMode::Tail);
            let view = cx.update(|_, cx| cx.new(|_| SimpleView(state.clone())));
            cx.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(200.), gpui::px(200.)),
                |_, _| view.clone().into_any_element(),
            );
            state.scroll_to(gpui::ListOffset {
                item_ix: 25,
                offset_in_item: gpui::px(0.),
            });
            cx.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(200.), gpui::px(200.)),
                |_, _| view.clone().into_any_element(),
            );
            // Queue upward pending_scroll_delta = +20px into unmeasured rows before item 25.
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: gpui::point(gpui::px(100.), gpui::px(100.)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(20.))),
                ..Default::default()
            });
            // Item 15 is unmeasured (50px tall); large negative screen_y must clamp before consuming +20px.
            state.scroll_to_item_at_screen_offset_preserving_delta(15, gpui::px(-5000.));
            cx.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(200.), gpui::px(200.)),
                |_, _| view.clone().into_any_element(),
            );
            let top = state.logical_scroll_top();
            assert_eq!(
                (top.item_ix, top.offset_in_item),
                (15, gpui::px(30.)),
                "unmeasured negative screen_y + prev_delta=+20 must clamp to 50px then step up 20px"
            );
        }

        // Case 2: Unmeasured + screen_y < 0 (larger than 50px height) + prev_delta > 0 (large: 120px).
        // Must consume 50px of item 15, 50px of item 14, and 20px of item 13 -> (13, 30px),
        // with zero phantom height absorbed above 50px.
        {
            let cx = cx.add_empty_window();
            let state = gpui::ListState::new(40, gpui::ListAlignment::Bottom, gpui::px(0.));
            state.set_follow_mode(gpui::FollowMode::Tail);
            let view = cx.update(|_, cx| cx.new(|_| SimpleView(state.clone())));
            cx.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(200.), gpui::px(200.)),
                |_, _| view.clone().into_any_element(),
            );
            state.scroll_to(gpui::ListOffset {
                item_ix: 25,
                offset_in_item: gpui::px(0.),
            });
            cx.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(200.), gpui::px(200.)),
                |_, _| view.clone().into_any_element(),
            );
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: gpui::point(gpui::px(100.), gpui::px(100.)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(120.))),
                ..Default::default()
            });
            state.scroll_to_item_at_screen_offset_preserving_delta(15, gpui::px(-5000.));
            cx.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(200.), gpui::px(200.)),
                |_, _| view.clone().into_any_element(),
            );
            let top = state.logical_scroll_top();
            assert_eq!(
                (top.item_ix, top.offset_in_item),
                (13, gpui::px(30.)),
                "unmeasured negative screen_y + prev_delta=+120 must not swallow delta as phantom height"
            );
        }

        // Case 3: Unmeasured + screen_y < 0 + prev_delta < 0 (downward: -30px).
        // Compare unmeasured item 20 against already-measured reference with identical inputs,
        // and verify an in-item offset (-20px) stays inside item 20 without skipping it.
        {
            let mut run_downward = |premeasure: bool, screen_y: gpui::Pixels| -> gpui::ListOffset {
                let cx = cx.add_empty_window();
                let state = gpui::ListState::new(60, gpui::ListAlignment::Bottom, gpui::px(0.));
                state.set_follow_mode(gpui::FollowMode::Tail);
                let view = cx.update(|_, cx| cx.new(|_| SimpleView(state.clone())));
                cx.draw(
                    gpui::point(gpui::px(0.), gpui::px(0.)),
                    gpui::size(gpui::px(200.), gpui::px(200.)),
                    |_, _| view.clone().into_any_element(),
                );
                if premeasure {
                    state.scroll_to(gpui::ListOffset {
                        item_ix: 20,
                        offset_in_item: gpui::px(0.),
                    });
                    cx.draw(
                        gpui::point(gpui::px(0.), gpui::px(0.)),
                        gpui::size(gpui::px(200.), gpui::px(200.)),
                        |_, _| view.clone().into_any_element(),
                    );
                }
                state.scroll_to(gpui::ListOffset {
                    item_ix: 10,
                    offset_in_item: gpui::px(0.),
                });
                cx.draw(
                    gpui::point(gpui::px(0.), gpui::px(0.)),
                    gpui::size(gpui::px(200.), gpui::px(200.)),
                    |_, _| view.clone().into_any_element(),
                );
                // Viewport is 200px (items 10..14 measured = 200px); scrolling down -230px
                // queues pending_scroll_delta = -30px at trailing unknown item 14.
                cx.simulate_event(gpui::ScrollWheelEvent {
                    position: gpui::point(gpui::px(100.), gpui::px(100.)),
                    delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-230.))),
                    ..Default::default()
                });
                state.scroll_to_item_at_screen_offset_preserving_delta(20, screen_y);
                cx.draw(
                    gpui::point(gpui::px(0.), gpui::px(0.)),
                    gpui::size(gpui::px(200.), gpui::px(200.)),
                    |_, _| view.clone().into_any_element(),
                );
                state.logical_scroll_top()
            };

            let unmeasured_clamped = run_downward(false, gpui::px(-5000.));
            let measured_clamped = run_downward(true, gpui::px(-5000.));
            assert_eq!(
                (
                    unmeasured_clamped.item_ix,
                    unmeasured_clamped.offset_in_item
                ),
                (measured_clamped.item_ix, measured_clamped.offset_in_item),
                "unmeasured negative screen_y + prev_delta=-30 must match measured clamp behavior"
            );
            assert_eq!(
                (
                    unmeasured_clamped.item_ix,
                    unmeasured_clamped.offset_in_item
                ),
                (21, gpui::px(30.)),
                "clamped item 20 bottom (50px) + down 30px must land at (21, 30px)"
            );

            let unmeasured_partial = run_downward(false, gpui::px(-10.));
            assert_eq!(
                (
                    unmeasured_partial.item_ix,
                    unmeasured_partial.offset_in_item
                ),
                (20, gpui::px(40.)),
                "in-item offset -10px + down 30px on 50px item must stay inside item 20"
            );
        }
    }
}
