// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Merged Home items panel for a multi-bot group (`BotGroupItemsPanel`, `use-bot-group-items`).
//! Shares item rows, status buckets, snooze/cancel dialogs, needs-you asks, and `BotItemPane`
//! directly with [`super::home`] and [`super::home_item`].

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};

use gpui::{
    AnyElement, Context, ListAlignment, ListState, SharedString, Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Icon, IconName, Sizable as _};
use krill_proto::bots::{
    BotConfig, BotId, BotItem, BotItemActor, BotItemStatus, BotRpcRequest, BotRpcResponse,
    BotSessionKind, BotSessionSummary,
};

use super::home::{
    Group, ITEMS_LIST_OVERDRAW_PX, RowAnchor, activity_at, group_of, is_snoozed,
    number_column_chars, reconcile_list_state, status_name,
};
use super::home_needs::Need;
use super::rpc::call_checked;
use super::{View, now_unix_ms};
use crate::i18n::catalog::bots as text;
use crate::ui;

const GROUP_ROWS: usize = 5;

#[derive(Debug, Clone)]
enum GroupListRow {
    FilterChips,
    AllClear,
    BucketHeader {
        bucket: Group,
        first_bucket: bool,
        count: usize,
        needs_count: usize,
        open: bool,
    },
    Need {
        owner_bot_id: BotId,
        need: Need,
    },
    Item {
        bucket: Group,
        item_index: usize,
    },
    ShowMore {
        bucket: Group,
        shown: usize,
        more: usize,
    },
    /// Closed-only or remote items are still loading: no "No items" flash yet (DESK-28).
    Loading,
    Empty,
}

/// Row anchor of [`GroupListRow::Loading`]; distinct from the empty note's so the list
/// re-measures the row when loading finishes.
const GROUP_LOADING_ANCHOR: &str = "\u{0}group-items-loading";

#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupCacheKey {
    group_id: String,
    items_rev: u64,
    items_len: usize,
    bots_sig: Vec<(usize, BotId, String)>,
    stale_days_sig: Vec<(BotId, Option<u64>)>,
    member_ids: Vec<BotId>,
    all_members_paused: bool,
    thread_ids: Vec<String>,
    filter: GroupItemsFilter,
    folds: Vec<&'static str>,
    group_shown: Vec<(&'static str, usize)>,
    needs_keys: Vec<(BotId, String, super::home_needs::NeedKind)>,
    live_working_sessions: Vec<krill_proto::SessionId>,
    group_session_sig: Vec<(krill_proto::SessionId, String)>,
    minute_bucket: u64,
    language: crate::i18n::Language,
    loading: bool,
}

pub(super) struct GroupListCache {
    list_state: ListState,
    key: Option<GroupCacheKey>,
    last_group_id: String,
    rows: Vec<GroupListRow>,
    row_keys: Vec<RowAnchor>,
    number_chars: usize,
    owner_index: HashMap<BotId, usize>,
    #[cfg(test)]
    pub(super) rebuild_count: usize,
    #[cfg(test)]
    pub(super) rendered_item_rows: std::cell::Cell<usize>,
}

impl Default for GroupListCache {
    fn default() -> Self {
        Self {
            list_state: ListState::new(0, ListAlignment::Top, px(ITEMS_LIST_OVERDRAW_PX)),
            key: None,
            last_group_id: String::new(),
            rows: Vec::new(),
            row_keys: Vec::new(),
            number_chars: 3,
            owner_index: HashMap::new(),
            #[cfg(test)]
            rebuild_count: 0,
            #[cfg(test)]
            rendered_item_rows: std::cell::Cell::new(0),
        }
    }
}

/// Chat filter scope inside [`BotGroupItemsPanel`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GroupChatScope {
    #[default]
    ThisGroup,
    AllTheirWork,
    Thread(String),
}

/// Interactive filters controlling [`BotGroupItemsPanel`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupItemsFilter {
    pub bot_ids: Vec<BotId>,
    pub chat_scope: GroupChatScope,
    pub needs_you_only: bool,
}

impl GroupItemsFilter {
    #[must_use]
    pub fn has_non_default_filters(&self) -> bool {
        !self.bot_ids.is_empty()
            || self.chat_scope != GroupChatScope::ThisGroup
            || self.needs_you_only
    }

    #[must_use]
    pub fn is_narrowed(&self) -> bool {
        !self.bot_ids.is_empty()
            || self.chat_scope != GroupChatScope::AllTheirWork
            || self.needs_you_only
    }
}

#[derive(Default)]
pub(super) struct GroupPanelState {
    pub active: bool,
    pub group_id: String,
    pub member_ids: Vec<BotId>,
    pub thread_ids: Vec<String>,
    pub thread_titles: HashMap<String, String>,
    pub filter: GroupItemsFilter,
    pub all_items: Vec<BotItem>,
    pub closed_loaded_key: Option<(String, Vec<BotId>)>,
    pub closed_loaded_host: Option<crate::hosts::HostId>,
    pub closed_loading_key: Option<(crate::hosts::HostId, String, Vec<BotId>)>,
    pub closed_failed_key: Option<(crate::hosts::HostId, String, Vec<BotId>)>,
    pub load_task: Option<gpui::Task<()>>,
    pub gen_seq: u64,
    pub(super) list_cache: GroupListCache,
}

impl GroupPanelState {
    pub fn reset_for_group(
        &mut self,
        group_id: String,
        member_ids: Vec<BotId>,
        thread_ids: Vec<String>,
    ) {
        let same_group = self.active && self.group_id == group_id;
        self.active = true;
        self.group_id = group_id;
        self.member_ids = member_ids;
        self.thread_ids = thread_ids;
        if same_group {
            // Prune filters pointing at removed members or deleted threads (`BOTS-22`).
            self.filter
                .bot_ids
                .retain(|id| self.member_ids.contains(id));
            if let GroupChatScope::Thread(tid) = &self.filter.chat_scope
                && !self.thread_ids.contains(tid)
            {
                self.filter.chat_scope = GroupChatScope::ThisGroup;
            }
        } else {
            self.filter = GroupItemsFilter::default();
            self.all_items.clear();
            self.closed_loaded_key = None;
            self.closed_loaded_host = None;
            self.closed_loading_key = None;
            self.closed_failed_key = None;
            self.load_task = None;
        }
    }
}

/// Checks whether `item` matches a group or thread identifier via its links or event text.
#[must_use]
pub fn item_matches_group_scope(
    item: &BotItem,
    group_id: &str,
    thread_ids: &[String],
    scope: &GroupChatScope,
) -> bool {
    match scope {
        GroupChatScope::AllTheirWork => true,
        GroupChatScope::ThisGroup => {
            item_mentions_id(item, group_id)
                || thread_ids.iter().any(|tid| item_mentions_id(item, tid))
        }
        GroupChatScope::Thread(tid) => item_mentions_id(item, tid),
    }
}

/// Checks whether a bot session belongs to `group_id` / `scope` via its canonical
/// `(group:<gid>:<tid>)` or legacy `(group:<gid>)` label (`E-01`).
fn session_matches_group_scope(
    session: &BotSessionSummary,
    group_id: &str,
    thread_ids: &[String],
    scope: &GroupChatScope,
) -> bool {
    match scope {
        GroupChatScope::AllTheirWork => true,
        GroupChatScope::ThisGroup => {
            if !group_id.is_empty()
                && (session.label.contains(&format!("(group:{group_id})"))
                    || session.label.contains(&format!("(group:{group_id}:")))
            {
                return true;
            }
            thread_ids.iter().any(|tid| {
                !tid.is_empty()
                    && (session.label.contains(&format!("(group:{group_id}:{tid})"))
                        || session.label.contains(&format!(":{tid})")))
            })
        }
        GroupChatScope::Thread(tid) => {
            !tid.is_empty()
                && (session.label.contains(&format!("(group:{group_id}:{tid})"))
                    || session.label.contains(&format!(":{tid})")))
        }
    }
}

/// Checks whether `item` matches a group or thread scope via links/text OR via any event's
/// `BotItemActor::Bot { session_id: Some(sid) }` resolved against `sessions` (`E-01`).
#[must_use]
pub fn item_matches_group_scope_with_sessions(
    item: &BotItem,
    group_id: &str,
    thread_ids: &[String],
    scope: &GroupChatScope,
    sessions: &[BotSessionSummary],
) -> bool {
    if item_matches_group_scope(item, group_id, thread_ids, scope) {
        return true;
    }
    item.events.iter().any(|ev| match &ev.actor {
        BotItemActor::Bot {
            session_id: Some(sid),
            ..
        } => sessions.iter().any(|s| {
            s.session_id == *sid && session_matches_group_scope(s, group_id, thread_ids, scope)
        }),
        _ => false,
    })
}

fn item_mentions_id(item: &BotItem, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if item.links.iter().any(|l| match l {
        krill_proto::bots::BotItemLink::Dispatch(s)
        | krill_proto::bots::BotItemLink::Pr(s)
        | krill_proto::bots::BotItemLink::Url(s)
        | krill_proto::bots::BotItemLink::File(s) => s.contains(needle),
    }) {
        return true;
    }
    item.description
        .as_deref()
        .is_some_and(|d| d.contains(needle))
        || item.events.iter().any(|e| e.text.contains(needle))
}

impl View {
    pub fn clear_group_panel(&mut self, cx: &mut Context<Self>) {
        if self.group_panel.active {
            self.group_panel.active = false;
            self.group_panel.closed_loading_key = None;
            self.group_panel.load_task = None;
            cx.notify();
        }
    }

    /// Forces the next `show_group_in_panel` call to re-fetch the group's full items list.
    pub fn invalidate_group_panel_items(&mut self) {
        self.group_panel.closed_loaded_key = None;
        self.group_panel.closed_loaded_host = None;
        self.group_panel.closed_loading_key = None;
        self.group_panel.closed_failed_key = None;
        self.group_panel.load_task = None;
    }

    #[must_use]
    pub fn group_panel_active(&self) -> bool {
        self.group_panel.active
    }

    #[must_use]
    pub fn group_items_filter(&self) -> GroupItemsFilter {
        self.group_panel.filter.clone()
    }

    #[must_use]
    pub fn group_filter_counts(&self) -> (Vec<(BotId, usize)>, usize) {
        let mut by_bot: Vec<(BotId, usize)> = Vec::new();
        let all = self.resolved_group_items();
        let member_set: BTreeSet<&BotId> = self.group_panel.member_ids.iter().collect();
        for bid in &self.group_panel.member_ids {
            let count = all
                .iter()
                .filter(|i| {
                    &i.owner_bot_id == bid
                        && i.status.is_open()
                        && item_matches_group_scope_with_sessions(
                            i,
                            &self.group_panel.group_id,
                            &self.group_panel.thread_ids,
                            &self.group_panel.filter.chat_scope,
                            &self.bot_sessions,
                        )
                })
                .count();
            by_bot.push((bid.clone(), count));
        }
        let now = now_unix_ms();
        let needs_you = all
            .iter()
            .filter(|i| {
                member_set.contains(&i.owner_bot_id)
                    && i.status == BotItemStatus::NeedsYou
                    && !is_snoozed(i, now)
                    && (self.group_panel.filter.bot_ids.is_empty()
                        || self.group_panel.filter.bot_ids.contains(&i.owner_bot_id))
                    && item_matches_group_scope_with_sessions(
                        i,
                        &self.group_panel.group_id,
                        &self.group_panel.thread_ids,
                        &self.group_panel.filter.chat_scope,
                        &self.bot_sessions,
                    )
            })
            .count();
        (by_bot, needs_you)
    }

    /// Header attention count aligned with the active Group Items panel scope and filters (`E-01`):
    /// reflects only unsnoozed `NeedsYou` items + active needs visible under the current filter so
    /// the header never contradicts an empty `ThisGroup` list.
    #[must_use]
    pub fn group_panel_attention_count(&self) -> usize {
        let (_, needs_you_items) = self.group_filter_counts();
        let filter = &self.group_panel.filter;
        let group_needs: usize = self
            .group_panel
            .member_ids
            .iter()
            .filter(|bid| filter.bot_ids.is_empty() || filter.bot_ids.contains(*bid))
            .filter_map(|bid| self.bots.iter().find(|b| &b.id == bid))
            .map(|bot| self.home_needs(bot).len())
            .sum();
        needs_you_items.saturating_add(group_needs)
    }

    pub fn toggle_group_filter_bot(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        let list = &mut self.group_panel.filter.bot_ids;
        if let Some(pos) = list.iter().position(|id| id == &bot_id) {
            list.remove(pos);
        } else {
            list.push(bot_id);
        }
        cx.notify();
    }

    pub fn clear_group_bot_filter(&mut self, cx: &mut Context<Self>) {
        if !self.group_panel.filter.bot_ids.is_empty() {
            self.group_panel.filter.bot_ids.clear();
            cx.notify();
        }
    }

    pub fn set_group_chat_scope(&mut self, scope: GroupChatScope, cx: &mut Context<Self>) {
        if self.group_panel.filter.chat_scope != scope {
            self.group_panel.filter.chat_scope = scope;
            cx.notify();
        }
    }

    pub fn set_group_needs_you_only(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.group_panel.filter.needs_you_only != on {
            self.group_panel.filter.needs_you_only = on;
            cx.notify();
        }
    }

    pub fn clear_group_filters(&mut self, cx: &mut Context<Self>) {
        self.group_panel.filter = GroupItemsFilter::default();
        cx.notify();
    }

    #[must_use]
    pub fn group_panel_matches(
        &self,
        group_id: &str,
        member_ids: &[BotId],
        thread_ids: &[String],
    ) -> bool {
        self.group_panel.active
            && self.group_panel.group_id == group_id
            && self.group_panel.member_ids == member_ids
            && self.group_panel.thread_ids == thread_ids
    }

    pub fn set_group_thread_titles(&mut self, titles: HashMap<String, String>) {
        self.group_panel.thread_titles = titles;
    }

    pub fn show_group_in_panel(
        &mut self,
        group_id: &str,
        member_ids: &[BotId],
        thread_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        let same_group = self.group_panel.active && self.group_panel.group_id == group_id;
        let threads_changed = same_group && self.group_panel.thread_ids != thread_ids;
        self.group_panel.reset_for_group(
            group_id.to_owned(),
            member_ids.to_vec(),
            thread_ids.to_vec(),
        );
        if !same_group {
            self.items.open_uid = None;
            self.items.selected.clear();
            self.error = None;
        }
        let key = (group_id.to_owned(), member_ids.to_vec());
        let scoped_key = (self.host.clone(), group_id.to_owned(), member_ids.to_vec());
        let already_loaded = self.group_panel.closed_loaded_key.as_ref() == Some(&key)
            && self.group_panel.closed_loaded_host.as_ref() == Some(&self.host)
            && !threads_changed;
        let already_loading = self.group_panel.closed_loading_key.as_ref() == Some(&scoped_key);
        let already_failed =
            self.group_panel.closed_failed_key.as_ref() == Some(&scoped_key) && !threads_changed;
        if !already_loaded && !already_loading && !already_failed {
            self.load_group_panel_items(key, cx);
        }
        self.sync_group_items_backing();
        self.ensure_upcoming_poll(cx);
    }

    /// Re-fetches group panel items & sessions in the background without clearing existing rows.
    pub(super) fn refresh_group_panel_items(&mut self, cx: &mut Context<Self>) {
        if !self.group_panel.active {
            return;
        }
        let key = (
            self.group_panel.group_id.clone(),
            self.group_panel.member_ids.clone(),
        );
        let scoped_key = (self.host.clone(), key.0.clone(), key.1.clone());
        if self.group_panel.closed_loading_key.as_ref() == Some(&scoped_key) {
            return;
        }
        self.load_group_panel_items(key, cx);
    }

    pub fn retry_group_panel_items(&mut self, cx: &mut Context<Self>) {
        if !self.group_panel.active {
            return;
        }
        let key = (
            self.group_panel.group_id.clone(),
            self.group_panel.member_ids.clone(),
        );
        self.invalidate_group_panel_items();
        self.load_group_panel_items(key, cx);
    }

    fn load_group_panel_items(&mut self, key: (String, Vec<BotId>), cx: &mut Context<Self>) {
        self.group_panel.gen_seq = self.group_panel.gen_seq.wrapping_add(1);
        let seq = self.group_panel.gen_seq;
        let origin_host = self.host.clone();
        let scoped_key = (origin_host.clone(), key.0.clone(), key.1.clone());
        self.group_panel.closed_loading_key = Some(scoped_key.clone());
        self.group_panel.closed_failed_key = None;
        let rpc = self.rpc.clone();
        let member_set: BTreeSet<BotId> = key.1.iter().cloned().collect();
        self.group_panel.load_task = Some(cx.spawn(async move |this, cx| {
            let (loaded, sessions) = cx
                .background_executor()
                .spawn(async move {
                    let items = call_checked(
                        &rpc,
                        &BotRpcRequest::ListItems {
                            bot_id: None,
                            include_closed: true,
                        },
                    );
                    let sessions = match call_checked(
                        &rpc,
                        &BotRpcRequest::ListBotSessions { bot_id: None },
                    ) {
                        Ok(BotRpcResponse::BotSessions(list)) => Some(list),
                        _ => None,
                    };
                    (items, sessions)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.group_panel.gen_seq != seq || this.host != origin_host {
                    return;
                }
                this.group_panel.closed_loading_key = None;
                this.group_panel.load_task = None;
                if let Some(list) = sessions {
                    this.bot_sessions = list;
                }
                match loaded {
                    Ok(BotRpcResponse::Items(list)) => {
                        this.group_panel.all_items = list
                            .into_iter()
                            .filter(|i| member_set.contains(&i.owner_bot_id))
                            .collect();
                        this.group_panel.closed_loaded_key = Some(key);
                        this.group_panel.closed_loaded_host = Some(origin_host);
                        this.group_panel.closed_failed_key = None;
                        this.error = None;
                        this.sync_group_items_backing();
                    }
                    Ok(_) => {
                        this.group_panel.closed_failed_key = Some(scoped_key);
                        this.error =
                            Some(SharedString::from(super::rpc::unexpected_response_error()));
                        this.notice = None;
                    }
                    Err(err) => {
                        this.group_panel.closed_failed_key = Some(scoped_key);
                        this.error = Some(SharedString::from(err));
                        this.notice = None;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn resolved_group_items(&self) -> Vec<BotItem> {
        let members: BTreeSet<&BotId> = self.group_panel.member_ids.iter().collect();
        let closed_loaded =
            self.group_panel
                .closed_loaded_key
                .as_ref()
                .is_some_and(|(gid, loaded_members)| {
                    gid == &self.group_panel.group_id
                        && loaded_members == &self.group_panel.member_ids
                })
                && self.group_panel.closed_loaded_host.as_ref() == Some(&self.host);
        if closed_loaded || !self.group_panel.all_items.is_empty() {
            return self
                .group_panel
                .all_items
                .iter()
                .filter(|i| members.contains(&i.owner_bot_id))
                .cloned()
                .collect();
        }
        self.all_open_items
            .iter()
            .filter(|i| members.contains(&i.owner_bot_id))
            .cloned()
            .collect()
    }

    fn sync_group_items_backing(&mut self) {
        if self.group_panel.active {
            let next = self.resolved_group_items();
            let same = next.len() == self.items.items.len()
                && next
                    .iter()
                    .zip(&self.items.items)
                    .all(|(a, b)| a.uid == b.uid && a.version == b.version && a.status == b.status);
            if !same {
                // Keep group merged views out of per-bot `items_cache` (`BOTS-18`).
                self.items.set_group_items(next);
            }
            if let Some(uid) = &self.items.open_uid
                && let Some(item) = self.items.items.iter().find(|i| &i.uid == uid)
            {
                self.selected_bot_id = Some(item.owner_bot_id.clone());
            }
        }
    }

    fn sync_group_list_cache(&mut self, now: u64) {
        let filter = self.group_panel.filter.clone();
        let active_bots: Vec<BotConfig> = self
            .group_panel
            .member_ids
            .iter()
            .filter(|bid| filter.bot_ids.is_empty() || filter.bot_ids.contains(*bid))
            .filter_map(|bid| self.bots.iter().find(|b| &b.id == bid).cloned())
            .collect();
        let mut group_needs: Vec<(BotId, Need)> = Vec::new();
        for bot in &active_bots {
            for need in self.home_needs(bot) {
                group_needs.push((bot.id.clone(), need));
            }
        }
        let bots_sig: Vec<(usize, BotId, String)> = self
            .bots
            .iter()
            .enumerate()
            .filter(|(_, b)| self.group_panel.member_ids.contains(&b.id))
            .map(|(idx, b)| (idx, b.id.clone(), b.name.clone()))
            .collect();
        let stale_days_sig: Vec<(BotId, Option<u64>)> = self
            .group_panel
            .member_ids
            .iter()
            .map(|bid| (bid.clone(), self.settings_extras(bid).items_stale.days()))
            .collect();
        let live_working_sessions: Vec<krill_proto::SessionId> = self
            .bot_sessions
            .iter()
            .filter(|s| {
                self.group_panel.member_ids.contains(&s.bot_id)
                    && s.live
                    && s.working
                    && self.bots.iter().find(|b| b.id == s.bot_id).is_none_or(|b| {
                        krill_proto::bots::session_belongs_to_bot(b.created_at_ms, s.created_at_ms)
                    })
            })
            .map(|s| s.session_id)
            .collect();
        let group_session_sig: Vec<(krill_proto::SessionId, String)> = self
            .bot_sessions
            .iter()
            .filter(|s| {
                self.group_panel.member_ids.contains(&s.bot_id)
                    && (s.kind == BotSessionKind::Group || s.label.contains("(group:"))
            })
            .map(|s| (s.session_id, s.label.clone()))
            .collect();
        let all_members_paused = !active_bots.is_empty() && active_bots.iter().all(|b| b.paused);
        let next_key = GroupCacheKey {
            group_id: self.group_panel.group_id.clone(),
            items_rev: self.items.items_rev,
            items_len: self.items.items.len(),
            bots_sig,
            stale_days_sig,
            member_ids: self.group_panel.member_ids.clone(),
            all_members_paused,
            thread_ids: self.group_panel.thread_ids.clone(),
            filter: filter.clone(),
            folds: self.items.folds.iter().copied().collect(),
            group_shown: self
                .items
                .group_shown
                .iter()
                .map(|(&k, &v)| (k, v))
                .collect(),
            needs_keys: group_needs
                .iter()
                .map(|(bid, n)| (bid.clone(), n.key.clone(), n.kind))
                .collect(),
            live_working_sessions,
            group_session_sig,
            minute_bucket: now / 60_000,
            language: crate::i18n::language(),
            loading: self.group_panel.closed_loading_key.is_some(),
        };
        if self.group_panel.list_cache.key.as_ref() == Some(&next_key) {
            return;
        }
        let reset_scroll = self.group_panel.list_cache.last_group_id != self.group_panel.group_id;
        self.group_panel
            .list_cache
            .last_group_id
            .clone_from(&self.group_panel.group_id);
        self.group_panel.list_cache.key = Some(next_key);
        #[cfg(test)]
        {
            self.group_panel.list_cache.rebuild_count += 1;
        }

        let mut grouped_indices: [Vec<usize>; 7] = Default::default();
        let mut max_number = 0u64;
        let mut shown_count = 0usize;
        for (idx, item) in self.items.items.iter().enumerate() {
            max_number = max_number.max(item.number);
            if !filter.bot_ids.is_empty() && !filter.bot_ids.contains(&item.owner_bot_id) {
                continue;
            }
            if !item_matches_group_scope_with_sessions(
                item,
                &self.group_panel.group_id,
                &self.group_panel.thread_ids,
                &filter.chat_scope,
                &self.bot_sessions,
            ) {
                continue;
            }
            if filter.needs_you_only
                && (item.status != BotItemStatus::NeedsYou || is_snoozed(item, now))
            {
                continue;
            }
            shown_count += 1;
            let live = self.item_live(item);
            let stale_days = self.settings_extras(&item.owner_bot_id).items_stale.days();
            let bucket = group_of(item, live, stale_days, now);
            grouped_indices[bucket as usize].push(idx);
        }
        for (i, indices) in grouped_indices.iter_mut().enumerate() {
            if i == Group::Snoozed as usize {
                indices.sort_by_key(|&idx| {
                    let it = &self.items.items[idx];
                    (it.snoozed_until_ms.unwrap_or(0), Reverse(it.number))
                });
            } else {
                indices.sort_by_key(|&idx| {
                    let it = &self.items.items[idx];
                    (Reverse(activity_at(it, now)), Reverse(it.number))
                });
            }
        }

        self.items.shown_order = Group::ALL
            .iter()
            .filter(|g| g.folded_by_default() == self.items.folds.contains(g.id()))
            .flat_map(|g| {
                let shown = self
                    .items
                    .group_shown
                    .get(g.id())
                    .copied()
                    .unwrap_or(GROUP_ROWS);
                grouped_indices[*g as usize]
                    .iter()
                    .take(shown)
                    .map(|&idx| self.items.items[idx].uid.clone())
            })
            .collect();
        if !self.items.selected.is_empty() {
            let live_uids: std::collections::HashSet<&str> =
                self.items.items.iter().map(|i| i.uid.as_str()).collect();
            self.items
                .selected
                .retain(|uid| live_uids.contains(uid.as_str()));
        }

        let has_chips = !filter.bot_ids.is_empty()
            || !matches!(filter.chat_scope, GroupChatScope::AllTheirWork)
            || filter.needs_you_only;
        let mut rows = Vec::new();
        let mut row_keys = Vec::new();
        if has_chips {
            rows.push(GroupListRow::FilterChips);
            row_keys.push(RowAnchor::FilterChip);
        }
        // Orca `eefd93a3` / `#46740`: show the greyed group faces above folded buckets when
        // nothing needs attention, nothing is running, and at least one member bot isn't paused.
        let all_clear = shown_count > 0
            && !filter.has_non_default_filters()
            && !all_members_paused
            && group_needs.is_empty()
            && grouped_indices[Group::NeedsYou as usize].is_empty()
            && grouped_indices[Group::Working as usize].is_empty()
            && grouped_indices[Group::Waiting as usize].is_empty();
        if all_clear {
            rows.push(GroupListRow::AllClear);
            row_keys.push(RowAnchor::AllClear);
        }
        let mut first_bucket = true;
        for bucket in Group::ALL {
            let indices = &grouped_indices[bucket as usize];
            if indices.is_empty() && (bucket != Group::NeedsYou || group_needs.is_empty()) {
                continue;
            }
            let open = bucket.folded_by_default() == self.items.folds.contains(bucket.id());
            rows.push(GroupListRow::BucketHeader {
                bucket,
                first_bucket,
                count: indices.len(),
                needs_count: if bucket == Group::NeedsYou {
                    group_needs.len()
                } else {
                    0
                },
                open,
            });
            row_keys.push(RowAnchor::GroupHeader(bucket as u8));
            first_bucket = false;
            if !open {
                continue;
            }
            if bucket == Group::NeedsYou {
                for (owner_bot_id, need) in &group_needs {
                    row_keys.push(RowAnchor::Need(format!(
                        "{}:{}",
                        owner_bot_id.as_str(),
                        need.key
                    )));
                    rows.push(GroupListRow::Need {
                        owner_bot_id: owner_bot_id.clone(),
                        need: need.clone(),
                    });
                }
            }
            let shown = self
                .items
                .group_shown
                .get(bucket.id())
                .copied()
                .unwrap_or(GROUP_ROWS);
            for &idx in indices.iter().take(shown) {
                row_keys.push(RowAnchor::Item(self.items.items[idx].uid.clone()));
                rows.push(GroupListRow::Item {
                    bucket,
                    item_index: idx,
                });
            }
            let more = indices.len().saturating_sub(shown);
            if more > 0 {
                rows.push(GroupListRow::ShowMore {
                    bucket,
                    shown,
                    more,
                });
                row_keys.push(RowAnchor::ShowMore(bucket as u8));
            }
        }
        if shown_count == 0 && group_needs.is_empty() {
            if self.group_panel.closed_loading_key.is_some() {
                rows.push(GroupListRow::Loading);
                row_keys.push(RowAnchor::Need(GROUP_LOADING_ANCHOR.to_owned()));
            } else {
                rows.push(GroupListRow::Empty);
                row_keys.push(RowAnchor::HomeNote);
            }
        }

        let owner_index: HashMap<BotId, usize> = self
            .bots
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id.clone(), i))
            .collect();
        let old_keys = std::mem::replace(&mut self.group_panel.list_cache.row_keys, row_keys);
        reconcile_list_state(
            &mut self.group_panel.list_cache.list_state,
            &old_keys,
            &self.group_panel.list_cache.row_keys,
            reset_scroll,
        );
        self.group_panel.list_cache.rows = rows;
        self.group_panel.list_cache.number_chars = number_column_chars(max_number);
        self.group_panel.list_cache.owner_index = owner_index;
    }

    fn render_group_virtual_row(
        &self,
        row: &GroupListRow,
        number_chars: usize,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            GroupListRow::FilterChips => {
                let chips = self.render_group_filter_chips(&self.group_panel.filter, p, cx);
                div()
                    .pb(px(12.))
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .px_2()
                    .children(chips)
                    .into_any_element()
            }
            GroupListRow::AllClear => {
                // Orca `#47436` (`BotItemsAllClear.tsx`): left-aligned 1-line muted status at
                // the list's top edge (panel header already shows the group's faces).
                div()
                    .id("bot-group-all-clear")
                    .debug_selector(|| "bot-group-all-clear".into())
                    .role(gpui::Role::Status)
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .text_size(ui::TEXT_MD)
                    .line_height(px(20.))
                    .text_color(p.muted_foreground)
                    .child(text::HM_ALL_CLEAR.get())
                    .into_any_element()
            }
            GroupListRow::BucketHeader {
                bucket,
                first_bucket,
                count,
                needs_count,
                open,
            } => {
                let bucket = *bucket;
                let open = *open;
                let summary = (!open).then(|| {
                    if bucket == Group::NeedsYou {
                        (count + needs_count).to_string()
                    } else {
                        count.to_string()
                    }
                });
                let header = super::home::section_header(
                    &format!("bot-group-bucket-{}", bucket.id()),
                    match bucket {
                        Group::NeedsYou => text::HM_STATUS_NEEDS_YOU.get(),
                        Group::Working => text::HM_STATUS_WORKING.get(),
                        Group::Waiting => text::HM_STATUS_WAITING.get(),
                        Group::Planned => text::HM_STATUS_PLANNED.get(),
                        Group::Snoozed => text::HM_GROUP_SNOOZED.get(),
                        Group::Stale => text::HM_GROUP_STALE.get(),
                        Group::Closed => text::HM_GROUP_CLOSED.get(),
                    },
                    open,
                    summary,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.items.folds.remove(bucket.id()) {
                        this.items.folds.insert(bucket.id());
                    }
                    cx.notify();
                }));
                div()
                    .when(!first_bucket, gpui::Styled::pt_2)
                    .pb_0p5()
                    .child(header)
                    .into_any_element()
            }
            GroupListRow::Need { owner_bot_id, need } => {
                let Some(owner) = self
                    .group_panel
                    .list_cache
                    .owner_index
                    .get(owner_bot_id)
                    .and_then(|&i| self.bots.get(i))
                    .filter(|b| b.id == *owner_bot_id)
                    .or_else(|| self.bots.iter().find(|b| b.id == *owner_bot_id))
                else {
                    return div().into_any_element();
                };
                div()
                    .pb_0p5()
                    .child(self.render_need_row(owner, need, p, cx))
                    .into_any_element()
            }
            GroupListRow::Item { bucket, item_index } => {
                let Some(item) = self.items.items.get(*item_index) else {
                    return div().into_any_element();
                };
                let Some(owner) = self
                    .group_panel
                    .list_cache
                    .owner_index
                    .get(&item.owner_bot_id)
                    .and_then(|&i| self.bots.get(i))
                    .filter(|b| b.id == item.owner_bot_id)
                    .or_else(|| self.bots.iter().find(|b| b.id == item.owner_bot_id))
                else {
                    return div().into_any_element();
                };
                #[cfg(test)]
                {
                    let n = self.group_panel.list_cache.rendered_item_rows.get();
                    self.group_panel.list_cache.rendered_item_rows.set(n + 1);
                }
                let row = self.render_home_row(owner, item, *bucket, number_chars, now, p, cx);
                let upload = self.settings.avatar_cache.get(&owner.id).cloned();
                let badge = super::avatar::render(
                    &super::avatar::Avatar::of(owner),
                    upload,
                    &owner.name,
                    px(14.),
                    px(4.),
                    p,
                );
                div()
                    .pb_0p5()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_none().child(badge))
                    .child(div().flex_1().min_w_0().child(row))
                    .into_any_element()
            }
            GroupListRow::ShowMore {
                bucket,
                shown,
                more,
            } => {
                let (bucket, shown, more) = (*bucket, *shown, *more);
                div()
                    .pb_0p5()
                    .child(
                        div()
                            .id(SharedString::from(format!("grp-more-{}", bucket.id())))
                            .debug_selector(move || format!("grp-more-{}", bucket.id()))
                            .role(gpui::Role::Button)
                            .tab_index(0)
                            .focus_visible(|d| d.border_1().border_color(p.ring))
                            .self_start()
                            .py_0p5()
                            .pl_8()
                            .pr_2()
                            .cursor_pointer()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .hover(|d| d.text_color(p.foreground))
                            .child(text::HM_SHOW_MORE.format(&[("n", &more.to_string())]))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.items
                                    .group_shown
                                    .insert(bucket.id(), shown + GROUP_ROWS.max(more));
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            }
            GroupListRow::Loading => div()
                .pt_3()
                .child(
                    div()
                        .id("bot-group-items-loading")
                        .debug_selector(|| "bot-group-items-loading".into())
                        .role(gpui::Role::Status)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .px_6()
                        .py_10()
                        .text_center()
                        .text_size(ui::TEXT_SM)
                        .text_color(p.muted_foreground)
                        .child(ui::status::working_spinner(ui::ICON_LG, p.muted_foreground))
                        .child(text::GRP_LOADING.get()),
                )
                .into_any_element(),
            GroupListRow::Empty => div()
                .pt_3()
                .child(Self::render_group_items_empty(
                    &self.group_panel.filter,
                    p,
                    cx,
                ))
                .into_any_element(),
        }
    }

    pub(super) fn render_group_panel(
        &mut self,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_group_items_backing();
        if let Some(item) = self
            .items
            .open_uid
            .as_ref()
            .and_then(|uid| self.items.items.iter().find(|i| &i.uid == uid))
            .cloned()
            && let Some(owner) = self
                .bots
                .iter()
                .find(|b| b.id == item.owner_bot_id)
                .cloned()
        {
            return self
                .render_home_item(&owner, &item, p, window, cx)
                .into_any_element();
        }

        let now = now_unix_ms();
        self.sync_group_list_cache(now);
        #[cfg(test)]
        {
            self.group_panel.list_cache.rendered_item_rows.set(0);
        }

        let list_state = self.group_panel.list_cache.list_state.clone();
        let number_chars = self.group_panel.list_cache.number_chars;
        let bottom_pad = if self.items.selected.is_empty() {
            px(12.)
        } else {
            px(64.)
        };
        let list = gpui::list(
            list_state,
            cx.processor(move |this, ix: usize, _, cx| {
                let p = ui::palette(cx);
                let Some(row) = this.group_panel.list_cache.rows.get(ix) else {
                    return div().into_any_element();
                };
                this.render_group_virtual_row(row, number_chars, now, p, cx)
            }),
        )
        .size_full()
        .pl(px(14.))
        .pr_2()
        .pt(px(10.))
        .pb(bottom_pad);

        let body = div()
            .id("bot-group-items-body")
            .debug_selector(|| "bot-group-items-body".into())
            .flex_1()
            .min_h_0()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("bot-group-items-list")
                    .debug_selector(|| "bot-group-items-list".into())
                    .role(gpui::Role::List)
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(list),
            );

        let first_bot_id = self
            .group_panel
            .member_ids
            .first()
            .cloned()
            .or_else(|| self.bots.first().map(|b| b.id.clone()));
        let pill = first_bot_id
            .as_ref()
            .and_then(|bid| self.render_selection_pill(bid, p, cx));
        let snooze = self.render_snooze_pick(p, window, cx);
        let cancel = self.render_cancel_ask(p, window, cx);

        div()
            .id("bot-group-items")
            .relative()
            .flex_1()
            .min_h_0()
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape"
                    && !ev.keystroke.modifiers.modified()
                    && !this.input_is_composing(window, cx)
                    && !this.items.selected.is_empty()
                {
                    this.items.selected.clear();
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(body)
            .children(pill)
            .children(snooze)
            .children(cancel)
            .into_any_element()
    }

    fn render_group_filter_chips(
        &self,
        filter: &GroupItemsFilter,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut chips = Vec::new();
        for bid in &filter.bot_ids {
            let name = self
                .bots
                .iter()
                .find(|b| &b.id == bid)
                .map_or_else(|| bid.as_str().to_owned(), |b| b.name.clone());
            let rm_id = bid.clone();
            chips.push(Self::filter_chip_el(
                format!("grp-chip-bot-{}", bid.as_str()),
                name,
                p,
                cx.listener(move |this, _, _, cx| {
                    this.toggle_group_filter_bot(rm_id.clone(), cx);
                }),
            ));
        }
        match &filter.chat_scope {
            GroupChatScope::ThisGroup => {
                chips.push(Self::filter_chip_el(
                    "grp-chip-scope-group",
                    text::GRP_PANEL_SCOPE_THIS_GROUP.get().to_owned(),
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.set_group_chat_scope(GroupChatScope::AllTheirWork, cx);
                    }),
                ));
            }
            GroupChatScope::Thread(tid) => {
                let label = self.group_panel.thread_titles.get(tid).map_or_else(
                    || tid.clone(),
                    |raw| {
                        if raw.trim().is_empty() || raw == "Main thread" {
                            text::GRP_THREAD_MAIN.get().to_owned()
                        } else {
                            raw.clone()
                        }
                    },
                );
                chips.push(Self::filter_chip_el(
                    format!("grp-chip-thread-{tid}"),
                    label,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.set_group_chat_scope(GroupChatScope::ThisGroup, cx);
                    }),
                ));
            }
            GroupChatScope::AllTheirWork => {}
        }
        if filter.needs_you_only {
            chips.push(Self::filter_chip_el(
                "grp-chip-needs-you",
                status_name(BotItemStatus::NeedsYou).to_owned(),
                p,
                cx.listener(|this, _, _, cx| this.set_group_needs_you_only(false, cx)),
            ));
        }
        chips
    }

    fn filter_chip_el(
        id: impl Into<SharedString>,
        label: String,
        p: &ui::Palette,
        on_clear: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> AnyElement {
        let chip_id = id.into();
        let remove = text::HM_REMOVE_FILTER.format(&[("name", &label)]);
        div()
            .h(px(24.))
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .rounded(ui::RADIUS_SM)
            .border_1()
            .border_color(p.input)
            .pl_2()
            .pr(px(2.))
            .text_size(ui::TEXT_SM)
            .child(div().min_w_0().truncate().child(label))
            .child(
                Button::new(chip_id)
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::Close).size(px(12.)))
                    .accessibility_label(remove)
                    .on_click(on_clear),
            )
            .into_any_element()
    }

    fn render_group_items_empty(
        filter: &GroupItemsFilter,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_this_group = filter.chat_scope == GroupChatScope::ThisGroup
            && filter.bot_ids.is_empty()
            && !filter.needs_you_only;
        let msg = if is_this_group {
            text::GRP_PANEL_NO_ITEMS.get()
        } else {
            text::GRP_PANEL_NO_MATCHES.get()
        };
        let mut box_div = div()
            .id("bot-group-items-empty")
            .debug_selector(|| "bot-group-items-empty".into())
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .px_6()
            .py_10()
            .text_center()
            .text_size(ui::TEXT_SM)
            .text_color(p.muted_foreground)
            .child(
                Icon::default()
                    .data(ui::icons::LIST_CHECKS_SVG)
                    .size(px(20.))
                    .text_color(p.muted_foreground),
            )
            .child(msg);
        if is_this_group {
            box_div = box_div.child(
                ui::secondary(
                    "bot-group-show-all-work",
                    text::GRP_PANEL_SHOW_ALL_WORK.get(),
                )
                .xsmall()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_group_chat_scope(GroupChatScope::AllTheirWork, cx);
                })),
            );
        } else if filter.is_narrowed() {
            box_div = box_div.child(
                ui::secondary(
                    "bot-group-clear-filters",
                    text::GRP_PANEL_CLEAR_FILTERS.get(),
                )
                .xsmall()
                .on_click(cx.listener(|this, _, _, cx| this.clear_group_filters(cx))),
            );
        }
        box_div.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::bots::BotItemLink;

    fn sample_item(uid: &str, group_id: Option<&str>) -> BotItem {
        BotItem {
            uid: uid.to_owned(),
            number: 1,
            owner_bot_id: BotId::new("alice").unwrap(),
            title: "Check logs".to_owned(),
            description: group_id.map(|g| format!("From {g}")),
            done_means: None,
            status: BotItemStatus::NeedsYou,
            close_note: None,
            links: group_id
                .map(|g| vec![BotItemLink::Url(format!("krill://group/{g}"))])
                .unwrap_or_default(),
            events: Vec::new(),
            snoozed_until_ms: None,
            version: 1,
            last_activity_at_ms: 100,
            created_at_ms: 100,
            updated_at_ms: 100,
            closed_at_ms: None,
            waiting_reason: None,
            waiting_since_ms: None,
        }
    }

    #[test]
    fn group_scope_filter_matches_group_and_threads() {
        let linked = sample_item("u1", Some("grp-1"));
        let unrelated = sample_item("u2", None);
        assert!(item_matches_group_scope(
            &linked,
            "grp-1",
            &["thr-9".to_owned()],
            &GroupChatScope::ThisGroup,
        ));
        assert!(!item_matches_group_scope(
            &unrelated,
            "grp-1",
            &["thr-9".to_owned()],
            &GroupChatScope::ThisGroup,
        ));
        assert!(item_matches_group_scope(
            &unrelated,
            "grp-1",
            &["thr-9".to_owned()],
            &GroupChatScope::AllTheirWork,
        ));
    }

    #[gpui::test]
    fn group_cache_invalidates_when_non_member_removal_shifts_bot_indices(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        let now = now_unix_ms();
        let a = BotId::new("non-member-a").unwrap();
        let b = BotId::new("member-b").unwrap();
        let c = BotId::new("member-c").unwrap();
        let cfg_a = BotConfig::new(a, "Alpha", "agy", now).unwrap();
        let cfg_b = BotConfig::new(b.clone(), "Bravo", "agy", now).unwrap();
        let cfg_c = BotConfig::new(c.clone(), "Charlie", "agy", now).unwrap();

        let mut item_b = sample_item("u-b", Some("grp-1"));
        item_b.owner_bot_id = b.clone();
        let mut item_c = sample_item("u-c", Some("grp-1"));
        item_c.owner_bot_id = c.clone();
        item_c.number = 2;

        let rpc: super::super::BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Ok));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.update(|_, cx| {
            view.update(cx, |v, _| {
                v.bots = vec![cfg_a, cfg_b.clone(), cfg_c.clone()];
                v.group_panel.group_id = "grp-1".to_owned();
                v.group_panel.member_ids = vec![b.clone(), c.clone()];
                v.items.items = vec![item_b, item_c];
                v.items.items_rev = 1;
                v.sync_group_list_cache(now);
                assert_eq!(v.group_panel.list_cache.owner_index.get(&b), Some(&1));
                assert_eq!(v.group_panel.list_cache.owner_index.get(&c), Some(&2));

                // Delete non-member `a`, shifting indices of `b` (1->0) and `c` (2->1).
                v.bots.remove(0);
                let before_rebuilds = v.group_panel.list_cache.rebuild_count;
                v.sync_group_list_cache(now);
                assert_eq!(
                    v.group_panel.list_cache.rebuild_count,
                    before_rebuilds + 1,
                    "bots_sig must include member indices so shifting self.bots invalidates owner_index"
                );
                assert_eq!(v.group_panel.list_cache.owner_index.get(&b), Some(&0));
                assert_eq!(v.group_panel.list_cache.owner_index.get(&c), Some(&1));
            });
        });
    }

    #[gpui::test]
    fn group_panel_backing_does_not_pollute_per_bot_cache_and_respects_empty_group_load(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::{Arc, Mutex};

        let now = now_unix_ms();
        let bot_a = BotId::new("grp-cache-a").unwrap();
        let bot_b = BotId::new("grp-cache-b").unwrap();
        let cfg_a = BotConfig::new(bot_a.clone(), "Alpha", "agy", now).unwrap();
        let cfg_b = BotConfig::new(bot_b.clone(), "Beta", "agy", now).unwrap();

        let mut item_a = sample_item("u-a", Some("grp-cache"));
        item_a.owner_bot_id = bot_a.clone();
        let mut item_b = sample_item("u-b", Some("grp-cache"));
        item_b.owner_bot_id = bot_b.clone();
        item_b.number = 2;

        let server_items = Arc::new(Mutex::new(vec![item_a.clone(), item_b.clone()]));
        let items_rpc = Arc::clone(&server_items);
        let bots_rpc = vec![cfg_a, cfg_b];
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(bots_rpc.clone())),
            BotRpcRequest::ListItems {
                bot_id: Some(bid), ..
            } => Ok(BotRpcResponse::Items(
                items_rpc
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|i| &i.owner_bot_id == bid)
                    .cloned()
                    .collect(),
            )),
            BotRpcRequest::ListItems { bot_id: None, .. } => {
                Ok(BotRpcResponse::Items(items_rpc.lock().unwrap().clone()))
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.simulate_resize(gpui::size(px(460.), px(900.)));
        vcx.run_until_parked();

        // Seed Bot A's per-bot cache with only Bot A's item, then open the 2-bot group panel.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.items.set_items_for_bot(&bot_a, vec![item_a.clone()]);
                v.show_group_in_panel("grp-cache", &[bot_a.clone(), bot_b.clone()], &[], cx);
            });
        });
        vcx.run_until_parked();

        view.read_with(vcx, |v, _| {
            assert_eq!(v.items.items.len(), 2);
            let cached_a = v.items.items_cache.get(&bot_a).unwrap();
            assert!(
                cached_a.iter().all(|i| i.owner_bot_id == bot_a),
                "group panel backing must NOT pollute bot_a's per-bot items_cache with bot_b's items: {cached_a:?}"
            );
        });

        // Now server returns empty items for the group while stale `all_open_items` still has `item_a`.
        server_items.lock().unwrap().clear();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.all_open_items = vec![item_a.clone()];
                v.retry_group_panel_items(cx);
            });
        });
        vcx.run_until_parked();

        view.read_with(vcx, |v, _| {
            assert!(
                v.items.items.is_empty(),
                "authoritative empty group ListItems response must not fall back to stale all_open_items"
            );
        });
    }

    #[gpui::test]
    fn group_panel_prunes_filters_respects_empty_loaded_items_owner_stale_days_and_items_cache(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;
        let now = 20 * 86_400_000u64;
        let b = BotId::new("member-b").unwrap();
        let c = BotId::new("member-c").unwrap();
        let cfg_b = BotConfig::new(b.clone(), "Bravo", "agy", 1_000).unwrap();
        let cfg_c = BotConfig::new(c.clone(), "Charlie", "agy", 1_000).unwrap();

        let rpc: super::super::BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Ok));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.update(|_, cx| {
            view.update(cx, |v, _| {
                v.bots = vec![cfg_b, cfg_c];

                // 1. reset_for_group prunes removed members and deleted threads (BOTS-22).
                v.group_panel.reset_for_group(
                    "grp-1".to_owned(),
                    vec![b.clone(), c.clone()],
                    vec!["thr-1".to_owned(), "thr-2".to_owned()],
                );
                v.group_panel.filter.bot_ids = vec![b.clone(), c.clone()];
                v.group_panel.filter.chat_scope = GroupChatScope::Thread("thr-2".to_owned());
                v.group_panel.reset_for_group(
                    "grp-1".to_owned(),
                    vec![b.clone()],
                    vec!["thr-1".to_owned()],
                );
                assert_eq!(v.group_panel.filter.bot_ids, vec![b.clone()]);
                assert_eq!(v.group_panel.filter.chat_scope, GroupChatScope::ThisGroup);

                // 2. When closed items finished loading as empty, resolved_group_items must NOT
                // fall back to stale `all_open_items` (BOTS-22).
                let mut stale_open = sample_item("u-stale", Some("grp-1"));
                stale_open.owner_bot_id = b.clone();
                v.all_open_items = vec![stale_open.clone()];
                v.group_panel.all_items.clear();
                v.group_panel.closed_loaded_key = Some(("grp-1".to_owned(), vec![b.clone()]));
                v.group_panel.closed_loaded_host = Some(v.host.clone());
                assert!(v.resolved_group_items().is_empty());

                // 3. sync_group_items_backing must NOT poison per-bot `items_cache` (BOTS-18).
                v.items.items_cache.clear();
                v.group_panel.all_items = vec![stale_open];
                v.sync_group_items_backing();
                assert!(
                    v.items.items_cache.is_empty(),
                    "group panel sync must not overwrite single-bot items_cache"
                );

                // 4. Per-owner stale days: setting ItemsStale::Never keeps old planned items out
                // of Group::Stale instead of using hardcoded Some(5) (BOTS-22).
                let mut old_planned = sample_item("u-old", Some("grp-1"));
                old_planned.owner_bot_id = b.clone();
                old_planned.status = BotItemStatus::Planned;
                old_planned.last_activity_at_ms = 1_000;
                old_planned.updated_at_ms = 1_000;
                v.items.items = vec![old_planned];
                v.items.items_rev += 1;
                v.settings.extras.insert(
                    b.clone(),
                    krill_proto::bots::BotSettingsExtras {
                        items_stale: krill_proto::bots::BotItemsStale::Never,
                        ..Default::default()
                    },
                );
                v.sync_group_list_cache(now);
                assert!(
                    v.group_panel.list_cache.rows.iter().any(|r| matches!(
                        r,
                        GroupListRow::BucketHeader {
                            bucket: Group::Planned,
                            count: 1,
                            ..
                        }
                    )),
                    "owner ItemsStale::Never must keep old item in Planned, not Stale (BOTS-22)"
                );
                assert!(
                    !v.group_panel.list_cache.rows.iter().any(|r| matches!(
                        r,
                        GroupListRow::BucketHeader {
                            bucket: Group::Stale,
                            ..
                        }
                    )),
                    "old item for ItemsStale::Never owner must not appear in Stale (BOTS-22)"
                );
            });
        });
    }

    #[gpui::test]
    fn e01_group_scope_resolves_bot_session_actor_and_aligns_header_attention_count(
        cx: &mut gpui::TestAppContext,
    ) {
        use krill_proto::SessionId;
        use krill_proto::bots::BotItemEvent;
        use std::sync::Arc;

        let now = now_unix_ms();
        let bot_id = BotId::new("grp-e01-bot").unwrap();
        let cfg = BotConfig::new(bot_id.clone(), "Creator", "claude", now).unwrap();

        // Item created inside group thread via Bot session #42, with NO group_id/thread_id text.
        let mut group_item = sample_item("u-in-group", None);
        group_item.owner_bot_id = bot_id.clone();
        group_item.number = 1;
        group_item.events = vec![BotItemEvent {
            id: 1,
            item_uid: "u-in-group".to_owned(),
            kind: krill_proto::bots::BotItemEventKind::Made,
            actor: BotItemActor::Bot {
                bot_id: bot_id.clone(),
                session_id: Some(SessionId(42)),
            },
            text: "created".to_owned(),
            decisions: vec![],
            created_at_ms: now,
        }];

        // Unrelated item created in Home session #10.
        let mut home_item = sample_item("u-home", None);
        home_item.owner_bot_id = bot_id.clone();
        home_item.number = 2;
        home_item.events = vec![BotItemEvent {
            id: 1,
            item_uid: "u-home".to_owned(),
            kind: krill_proto::bots::BotItemEventKind::Made,
            actor: BotItemActor::Bot {
                bot_id: bot_id.clone(),
                session_id: Some(SessionId(10)),
            },
            text: "created".to_owned(),
            decisions: vec![],
            created_at_ms: now,
        }];

        let sessions = vec![
            BotSessionSummary {
                session_id: SessionId(42),
                bot_id: bot_id.clone(),
                link_id: None,
                pid: 1001,
                live: true,
                working: false,
                label: "Creator (group:grp-e01:thr-main)".to_owned(),
                created_at_ms: now,
                kind: BotSessionKind::Group,
                last_error: None,
                last_message: None,
                last_activity_at_ms: 0,
                engine_mode: krill_proto::bots::BotEngineMode::Pty,
                lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                active_agent_id: None,
                staged_agent_id: None,
            },
            BotSessionSummary {
                session_id: SessionId(10),
                bot_id: bot_id.clone(),
                link_id: None,
                pid: 1000,
                live: true,
                working: false,
                label: "Creator".to_owned(),
                created_at_ms: now,
                kind: BotSessionKind::Home,
                last_error: None,
                last_message: None,
                last_activity_at_ms: 0,
                engine_mode: krill_proto::bots::BotEngineMode::Pty,
                lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                active_agent_id: None,
                staged_agent_id: None,
            },
        ];

        assert!(item_matches_group_scope_with_sessions(
            &group_item,
            "grp-e01",
            &["thr-main".to_owned()],
            &GroupChatScope::ThisGroup,
            &sessions,
        ));
        assert!(item_matches_group_scope_with_sessions(
            &group_item,
            "grp-e01",
            &["thr-main".to_owned()],
            &GroupChatScope::Thread("thr-main".to_owned()),
            &sessions,
        ));
        assert!(!item_matches_group_scope_with_sessions(
            &group_item,
            "grp-e01",
            &["thr-main".to_owned()],
            &GroupChatScope::Thread("thr-other".to_owned()),
            &sessions,
        ));
        assert!(!item_matches_group_scope_with_sessions(
            &home_item,
            "grp-e01",
            &["thr-main".to_owned()],
            &GroupChatScope::ThisGroup,
            &sessions,
        ));

        let rpc: super::super::BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Ok));
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.bots = vec![cfg];
                v.bot_sessions = sessions;
                v.group_panel.reset_for_group(
                    "grp-e01".to_owned(),
                    vec![bot_id.clone()],
                    vec!["thr-main".to_owned()],
                );
                v.group_panel.all_items = vec![group_item.clone(), home_item.clone()];
                v.group_panel.closed_loaded_key =
                    Some(("grp-e01".to_owned(), vec![bot_id.clone()]));
                v.group_panel.closed_loaded_host = Some(v.host.clone());
                v.sync_group_items_backing();

                // Default `ThisGroup` scope counts only the 1 group-created NeedsYou item.
                assert_eq!(v.group_panel_attention_count(), 1);

                // Switching to `AllTheirWork` counts both group and home NeedsYou items.
                v.set_group_chat_scope(GroupChatScope::AllTheirWork, cx);
                assert_eq!(v.group_panel_attention_count(), 2);

                // Switching to another thread with no items yields 0 (never contradicting empty list).
                v.set_group_chat_scope(GroupChatScope::Thread("thr-other".to_owned()), cx);
                assert_eq!(v.group_panel_attention_count(), 0);
            });
        });
    }
}
