//! A bot's work inside its own chat: the strip that counts what is live, a card for each item it
//! is on or just finished, and the `#79` tags. Each leads into the workroom (the right panel's
//! item pages), which holds the rest.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, Context, SharedString, div};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _};
use gpui_kit_assets::IconName;
use krill_app_core::hosts::HostId;
use krill_app_core::i18n::catalog::{bots as text, chat_work as work};
use krill_app_core::ui;
use krill_bots_ui::bots::{DetailTab, LiveCounts, LiveStatus, PendingDecision};
use krill_proto::agent_history::ChatItem;
use krill_proto::bots::{BotItem, BotItemRerouteMode, BotItemStatus};

use super::feed_marks::{ItemName, ItemNames};
use super::work_run::{ItemNote, NoteAction, NoteActor, item_epoch_ms};
use super::{BOT_ITEMS_REFRESH, BotKey, BotNote, ChatKey};
use crate::shell::bot_panel::BotPanelTab;
use crate::shell::{PaneId, Shell};

/// Work finished within this time still shows as a card; older work is a line of history.
const RECENT_MS: u64 = 24 * 60 * 60 * 1_000;

/// How many items a message names before the rest become "+N".
const MAX_TAGS: usize = 3;

/// The pane too narrow for a work card's state beside its title, or two artifacts side by side.
const COMPACT_WIDTH: gpui::Pixels = gpui::px(460.);

/// What a bot's items say about its work right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BotWork {
    pub names: Arc<ItemNames>,
    pub counts: LiveCounts,
    /// What it waits on its owner for: the newest first, then whatever it asks later. The one on
    /// screen keeps its place, so no new question slips under a press meant for it.
    pub decisions: Vec<Arc<PendingDecision>>,
}

impl BotWork {
    /// Reads `items`; `before` is what the last reading asked.
    pub(super) fn read(items: &[BotItem], before: &[Arc<PendingDecision>], now_ms: u64) -> Self {
        let mut decisions: Vec<_> = items
            .iter()
            .filter_map(|item| PendingDecision::of(item, now_ms))
            .map(Arc::new)
            .collect();
        decisions.sort_by_key(|d| {
            let place = before.iter().position(|b| b.item_uid == d.item_uid);
            (
                place.unwrap_or(usize::MAX),
                std::cmp::Reverse(d.asked_at_ms),
            )
        });
        Self {
            names: Arc::new(
                items
                    .iter()
                    .map(|item| (item.number, ItemName::of(item)))
                    .collect(),
            ),
            counts: LiveCounts::of(items, now_ms),
            decisions,
        }
    }
}

/// Draws the change that began each item's current work, or finished it lately, as the item's own
/// card. Every other change stays a line.
pub(super) fn show_work_cards(notes: &mut [BotNote], items: &[BotItem], now_ms: u64) {
    for item in items {
        let finished = item.closed_at_ms.unwrap_or(item.last_activity_at_ms);
        let status = if LiveStatus::of(item, now_ms) == Some(LiveStatus::Working) {
            BotItemStatus::Working
        } else if item.status == BotItemStatus::Done && now_ms.saturating_sub(finished) < RECENT_MS
        {
            BotItemStatus::Done
        } else {
            continue;
        };
        // An item added as already in progress has no change to it.
        let shows = |note: &ItemNote| match note.action {
            NoteAction::Status(to) => to == status,
            NoteAction::Added => status == BotItemStatus::Working,
            _ => false,
        };
        if let Some(note) = notes
            .iter_mut()
            .rev()
            .map(|n| &mut n.note)
            .find(|n| n.item_uid.as_ref() == Some(&item.uid) && shows(n))
        {
            let note = Arc::make_mut(note);
            note.card = true;
            note.status = status;
        }
    }
}

/// Where a press on a task row's move button got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskMove {
    Asked,
    Done,
}

/// A place in the workroom.
pub(super) enum Workroom {
    /// One item's page.
    Item(String),
    /// The list: one live status, or everything.
    List(Option<LiveStatus>),
}

pub(super) fn status_name(status: BotItemStatus) -> &'static str {
    match status {
        BotItemStatus::Planned => text::STATUS_PLANNED.get(),
        BotItemStatus::Working => text::STATUS_WORKING.get(),
        BotItemStatus::Waiting => text::STATUS_WAITING.get(),
        BotItemStatus::NeedsYou => text::STATUS_NEEDS_YOU.get(),
        BotItemStatus::Done => text::STATUS_DONE.get(),
        BotItemStatus::Canceled => text::STATUS_CANCELED.get(),
    }
}

/// An item's status as a still glyph: only the turn being worked on spins (STYLEGUIDE).
pub(super) fn status_glyph(status: BotItemStatus, p: &ui::Palette) -> gpui_component::Icon {
    let (glyph, color): (&'static [u8], gpui::Hsla) = match status {
        BotItemStatus::Planned => (ui::icons::CIRCLE_SVG, p.muted_foreground),
        BotItemStatus::Working => (ui::icons::CIRCLE_SVG, p.warning),
        BotItemStatus::Waiting => (ui::status::BOT_ITEM_WAITING_SVG, p.muted_foreground),
        BotItemStatus::NeedsYou => (ui::icons::TRIANGLE_ALERT_SVG, p.agent_question),
        BotItemStatus::Done => (ui::icons::CIRCLE_CHECK_SVG, p.success),
        BotItemStatus::Canceled => (ui::icons::CIRCLE_X_SVG, p.muted_foreground),
    };
    gpui_component::Icon::default()
        .data(glyph)
        .with_size(ui::ICON_XS)
        .text_color(color)
}

pub(super) const DELEGATION_ACTIVE_TTL: Duration = Duration::from_secs(3);
pub(super) const DELEGATION_LIST_IDLE_TTL: Duration = Duration::from_secs(30);
pub(super) const DELEGATION_ERROR_BACKOFF: Duration = Duration::from_secs(20);

/// Cached result for `ListBotDelegations` keyed by `(host, from_bot_id)`.
#[derive(Clone, Debug)]
pub(super) struct DelegationListCache {
    pub(super) fetched_at: Instant,
    pub(super) failed: bool,
    pub(super) items: Vec<krill_proto::bots::BotDelegation>,
}

/// Cached result for `GetBotDelegation` keyed by `(host, delegation_id)`.
/// `record == None` represents a NotFound/failed lookup that is backed off until `fetched_at + DELEGATION_ERROR_BACKOFF`.
#[derive(Clone, Debug)]
pub(super) struct DelegationEntryCache {
    pub(super) fetched_at: Instant,
    pub(super) record: Option<krill_proto::bots::BotDelegation>,
    pub(super) failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DelegationNavigation {
    NotFound,
    OpenSession(krill_proto::SessionId),
    OpenHome,
}

pub(super) fn pick_newer_delegation<'a>(
    list_rec: Option<&'a krill_proto::bots::BotDelegation>,
    by_id_rec: Option<&'a krill_proto::bots::BotDelegation>,
) -> Option<&'a krill_proto::bots::BotDelegation> {
    match (list_rec, by_id_rec) {
        (Some(a), Some(b)) => match b.updated_at_ms.cmp(&a.updated_at_ms) {
            std::cmp::Ordering::Greater => Some(b),
            std::cmp::Ordering::Less => Some(a),
            std::cmp::Ordering::Equal => {
                if a.status.is_terminal() && !b.status.is_terminal() {
                    Some(a)
                } else {
                    Some(b)
                }
            }
        },
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(super) fn should_fetch_delegation_list(
    cached: Option<&DelegationListCache>,
    needs_active_poll: bool,
    now: Instant,
) -> bool {
    let Some(entry) = cached else {
        return true;
    };
    let ttl = if entry.failed {
        DELEGATION_ERROR_BACKOFF
    } else if needs_active_poll {
        DELEGATION_ACTIVE_TTL
    } else {
        DELEGATION_LIST_IDLE_TTL
    };
    now.saturating_duration_since(entry.fetched_at) >= ttl
}

pub(super) fn should_fetch_delegation_by_id(
    list_rec: Option<&krill_proto::bots::BotDelegation>,
    list_cache: Option<&DelegationListCache>,
    entry: Option<&DelegationEntryCache>,
    now: Instant,
) -> bool {
    let best = pick_newer_delegation(list_rec, entry.and_then(|e| e.record.as_ref()));
    if best.is_some_and(|rec| rec.status.is_terminal()) {
        return false;
    }
    if let Some(e) = entry {
        let ttl = if e.failed || e.record.is_none() {
            DELEGATION_ERROR_BACKOFF
        } else {
            DELEGATION_ACTIVE_TTL
        };
        return now.saturating_duration_since(e.fetched_at) >= ttl;
    }
    if list_rec.is_some()
        && let Some(lc) = list_cache
        && !lc.failed
        && now.saturating_duration_since(lc.fetched_at) < DELEGATION_ACTIVE_TTL
    {
        return false;
    }
    true
}

pub(super) fn resolve_delegation_navigation(
    bots: &[krill_bots_ui::bots::SidebarBot],
    host: &HostId,
    to_bot_id: &krill_proto::bots::BotId,
    target_session_id: Option<krill_proto::SessionId>,
) -> DelegationNavigation {
    let Some(bot) = bots.iter().find(|b| &b.host == host && &b.id == to_bot_id) else {
        return DelegationNavigation::NotFound;
    };
    if let Some(sid) = target_session_id
        && sid.0 > 0
        && bot.sessions.iter().any(|s| s.session_id == sid)
    {
        DelegationNavigation::OpenSession(sid)
    } else {
        DelegationNavigation::OpenHome
    }
}

impl Shell {
    /// Takes a new reading of a bot's items; true when it says something new.
    pub(super) fn read_bot_work(&mut self, bot: &BotKey, items: &[BotItem]) -> bool {
        let before = self
            .chat
            .bot_work
            .get(bot)
            .map_or(&[][..], |work| &work.decisions);
        let next = BotWork::read(items, before, self.chat_now_epoch_ms());
        self.settle_decision_drafts(bot, &next.decisions);
        if self.chat.bot_work.get(bot) == Some(&next) {
            return false;
        }
        self.chat.bot_work.insert(bot.clone(), next);
        true
    }

    /// Has the next draw read the items of `host`'s bots again. A reading on its way began before
    /// the change it is asked for, so it is dropped.
    pub(in crate::shell) fn reread_bot_items(&mut self, host: &HostId) {
        self.chat.bot_notes_tasks.retain(|(h, _), _| h != host);
        for ((h, _), (at, _)) in &mut self.chat.bot_notes {
            if h == host {
                *at = Instant::now().checked_sub(BOT_ITEMS_REFRESH).unwrap_or(*at);
            }
        }
    }

    pub(super) fn chat_bot_work(&self, key: &ChatKey) -> Option<&BotWork> {
        let bot = self.chat_bot(key)?;
        self.chat.bot_work.get(&(key.0.clone(), bot.id.clone()))
    }

    /// Opens this chat's bot in the right panel at `place`. It never closes the panel, so
    /// pressing the same thing twice keeps what it shows.
    pub(super) fn open_workroom(&mut self, pane: PaneId, place: Workroom, cx: &mut Context<Self>) {
        let host = self.layout.host(pane).clone();
        // Focus this pane first so its bot panel opens even in split view.
        self.change(false, cx, |l| l.focus(pane));
        if self.panel_collapsed {
            self.toggle_panel(cx);
        }
        self.bot_ui.panel.tab = BotPanelTab::Home;
        self.bot_ui.panel.settings = None;
        if let Some(view) = self.bot_panel_view_on(&host, cx) {
            if let Some(bot_id) = self
                .chat_key(pane)
                .and_then(|k| self.chat_bot(&k).map(|b| b.id.clone()))
            {
                let want = (host.clone(), bot_id.clone(), DetailTab::Items);
                if self.bot_ui.panel.shown.as_ref().map(|(h, id, _)| (h, id))
                    != Some((&host, &bot_id))
                {
                    view.update(cx, |v, cx| v.hydrate_cached_items(&bot_id, cx));
                }
                if self.bot_ui.panel.shown.as_ref() != Some(&want)
                    && !view.read(cx).is_panel_switch_blocked(&bot_id, cx)
                    && view.update(cx, |v, cx| v.show_in_panel(&bot_id, DetailTab::Items, cx))
                {
                    self.bot_ui.panel.shown = Some(want);
                }
            }
            view.update(cx, |v, cx| match place {
                Workroom::Item(uid) => v.open_home_item(uid, cx),
                Workroom::List(status) => {
                    v.close_home_item(cx);
                    v.set_status_filter(status, cx);
                }
            });
        }
        cx.notify();
    }

    /// One line under the header that counts the bot's live work, each count leading to those
    /// items. A bot with nothing live has no strip.
    #[inline(never)]
    pub(super) fn render_mission_strip(
        &self,
        pane: PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let counts = self.chat_bot_work(key)?.counts;
        if counts.total() == 0 {
            return None;
        }
        let p = ui::palette(cx);
        let mut chips = div().flex_1().min_w_0().flex().items_center().gap_1();
        for (status, item_status, label) in [
            (
                LiveStatus::NeedsYou,
                BotItemStatus::NeedsYou,
                &work::STRIP_NEEDS_YOU,
            ),
            (
                LiveStatus::Working,
                BotItemStatus::Working,
                &work::STRIP_WORKING,
            ),
            (
                LiveStatus::Waiting,
                BotItemStatus::Waiting,
                &work::STRIP_WAITING,
            ),
        ] {
            let count = counts.get(status);
            if count == 0 {
                continue;
            }
            let label = label.format(&[("n", &count.to_string())]);
            let asks = status == LiveStatus::NeedsYou;
            chips = chips.child(
                div()
                    .id(SharedString::from(format!(
                        "chat-mission-{}-{}",
                        status.id(),
                        pane.get()
                    )))
                    .debug_selector(move || format!("chat-mission-{}", status.id()))
                    .role(gpui::Role::Button)
                    .aria_label(work::STRIP_OPEN_STATUS.format(&[("status", &label)]))
                    .tab_index(0)
                    .min_w_0()
                    .h_5()
                    .px_1p5()
                    .rounded(ui::RADIUS_SM)
                    .border_1()
                    .border_color(ui::transparent())
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_color(if asks {
                        p.agent_question
                    } else {
                        p.muted_foreground
                    })
                    .when(asks, |d| {
                        d.bg(p.agent_question.opacity(0.16))
                            .font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .hover(|d| {
                        d.bg(if asks {
                            p.agent_question.opacity(0.24)
                        } else {
                            p.accent
                        })
                    })
                    .focus_visible(|d| d.border_color(p.ring))
                    .child(status_glyph(item_status, p).flex_none())
                    .child(div().min_w_0().truncate().child(label))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_workroom(pane, Workroom::List(Some(status)), cx);
                    })),
            );
        }
        Some(
            div()
                .id(SharedString::from(format!(
                    "chat-mission-strip-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-mission-strip".into())
                .role(gpui::Role::Group)
                .aria_label(work::STRIP.get())
                .flex_none()
                .w_full()
                .h_7()
                .px_3()
                .overflow_hidden()
                .border_b_1()
                .border_color(p.border)
                .flex()
                .justify_center()
                .child(
                    // Lines up with the messages below it.
                    div()
                        .w_full()
                        .min_w_0()
                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(ui::TEXT_XS)
                        .child(chips)
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-mission-open-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-mission-open".into())
                            .flex_none()
                            .icon(IconName::ChevronRight)
                            .tooltip(work::STRIP_OPEN.get())
                            .accessibility_label(work::STRIP_OPEN.get())
                            .ghost()
                            .xsmall()
                            .text_color(p.muted_foreground)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.open_workroom(pane, Workroom::List(None), cx);
                                },
                            )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The item a note is about as one press-to-open card: what it is, how it stands and since
    /// when. A narrow pane moves the last two to a second line. `scope` tells apart the same
    /// item's cards in one chat.
    #[inline(never)]
    pub(super) fn render_work_card(
        &mut self,
        pane: PaneId,
        scope: &str,
        note: &ItemNote,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.keep_work_ages_current(cx);
        let p = ui::palette(cx);
        let status = status_name(note.status);
        let ago = ui::format_short_time_ago_secs_localized(
            note.at_ms / 1_000,
            self.chat_now_epoch_ms() / 1_000,
        );
        let compact = self.pane_is_compact(pane);
        let number = note.number.unwrap_or_default().to_string();
        let uid = note.item_uid.clone();
        let since = div()
            .debug_selector(|| "chat-work-card-state".into())
            .flex_none()
            .whitespace_nowrap()
            .text_size(ui::TEXT_XS)
            .text_color(p.muted_foreground)
            .child(format!("{status} · {ago}"));
        div()
            .id(SharedString::from(format!(
                "chat-work-card-{}-{scope}",
                pane.get()
            )))
            .debug_selector(|| "chat-work-card".into())
            .role(gpui::Role::Button)
            .aria_label(work::OPEN_ITEM_STATUS.format(&[
                ("n", &number),
                ("title", &note.title),
                ("status", status),
            ]))
            .tab_index(0)
            .flex_1()
            .min_w_0()
            .min_h(gpui::px(36.))
            .px_3()
            .py_1p5()
            .rounded(ui::RADIUS_LG)
            .border_1()
            .border_color(p.chat_composer_border())
            .bg(p.chat_composer_surface())
            .hover(|d| d.bg(p.accent))
            .focus_visible(|d| d.border_color(p.ring))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_2()
            .child(status_glyph(note.status, p).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .map(|d| {
                        if compact {
                            d.flex_col()
                        } else {
                            d.items_center().gap_2()
                        }
                    })
                    .child(
                        div()
                            .when(!compact, gpui::Styled::flex_1)
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(ui::TEXT_SM)
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(p.muted_foreground)
                                    .child(format!("#{number}")),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(p.foreground)
                                    .child(note.title.clone()),
                            ),
                    )
                    .child(since),
            )
            .child(
                gpui_component::Icon::new(IconName::ChevronRight)
                    .with_size(ui::ICON_SM)
                    .flex_none()
                    .text_color(p.muted_foreground),
            )
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(uid) = uid.clone() {
                    this.open_workroom(pane, Workroom::Item(uid), cx);
                }
            }))
            .into_any_element()
    }

    /// The card of the task a message went to or an answer came from ([`is_task_row`]), and a
    /// button that puts the message right when krilld sent it to the wrong place.
    #[inline(never)]
    pub(super) fn render_task_card(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        abs_idx: usize,
        item: &ChatItem,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let log = self.chat.logs.get(key)?;
        let task = log.cached_feed.as_ref()?.marks(abs_idx)?.task?;
        let name = log.item_names.as_ref()?.get(&task.number)?.clone();
        let note = ItemNote {
            at_ms: name
                .closed_at_ms
                .or_else(|| item_epoch_ms(item))
                .unwrap_or_else(|| self.chat_now_epoch_ms()),
            actor: NoteActor::Bot,
            action: NoteAction::Status(name.status),
            item_uid: Some(name.uid.clone()),
            number: Some(task.number),
            title: name.title,
            status: name.status,
            detail: String::new(),
            card: true,
        };
        let card = self.render_work_card(pane, &format!("task-{abs_idx}"), &note, cx);
        // A transcript read anew counts its rows from elsewhere; what was said when does not move.
        let row = (name.uid, item.at.clone());
        let moving = self.chat.task_moves.get(&row).copied();
        let mode = task
            .moves
            .filter(|_| moving != Some(TaskMove::Done) && self.is_direct_bot_home(key));
        let compact = self.pane_is_compact(pane);
        let muted = ui::palette(cx).muted_foreground;
        let button = mode.map(|mode| {
            let (icon, label) = match mode {
                BotItemRerouteMode::MergeInto => (IconName::GitMerge, work::MOVE_MERGE.get()),
                BotItemRerouteMode::SplitParallel => (IconName::GitFork, work::MOVE_SPLIT.get()),
            };
            let key = key.clone();
            Button::new(SharedString::from(format!(
                "chat-task-move-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-task-move".into())
            .icon(icon)
            .map(|b| {
                if compact {
                    b.tooltip(label)
                } else {
                    b.label(label)
                }
            })
            .accessibility_label(label)
            .ghost()
            .xsmall()
            .flex_none()
            .text_color(muted)
            .disabled(moving.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.move_task(key.clone(), row.clone(), mode, cx);
            }))
        });
        Some(
            div()
                .debug_selector(|| "chat-task-row".into())
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .child(card)
                .children(button)
                .into_any_element(),
        )
    }

    /// Moves the message of a task row, `(item, when it was said)`, to where `mode` says.
    fn move_task(
        &mut self,
        key: ChatKey,
        row: (String, String),
        mode: BotItemRerouteMode,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(&key.0) else {
            return;
        };
        if self.chat.task_moves.contains_key(&row) {
            return;
        }
        self.chat.task_moves.insert(row.clone(), TaskMove::Asked);
        cx.notify();
        let uid = row.0.clone();
        cx.spawn(async move |this, cx| {
            let moved = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::reroute_item(&rpc, uid, mode) })
                .await;
            this.update(cx, |this, cx| {
                this.notice = Some(match moved {
                    Ok((_, told)) => {
                        this.chat.task_moves.insert(row, TaskMove::Done);
                        this.reread_bot_items(&key.0);
                        this.poll_visible_chats(cx);
                        told
                    }
                    Err(why) => {
                        this.chat.task_moves.remove(&row);
                        why
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn pane_is_compact(&self, pane: PaneId) -> bool {
        let width = self.chat.pane_widths.get(&pane);
        width.is_some_and(|w| *w <= COMPACT_WIDTH)
    }

    /// Redraws once a minute while a card says how long ago something happened. Nothing redraws
    /// an idle chat otherwise, and "just now" would stay.
    fn keep_work_ages_current(&mut self, cx: &mut Context<Self>) {
        if self.chat.work_clock.is_none() {
            self.chat.work_clock = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                this.update(cx, |this, cx| {
                    this.chat.work_clock = None;
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    /// The `#79` tags of the items a message is about, each opening its item.
    #[inline(never)]
    pub(super) fn render_item_tags(
        &self,
        pane: PaneId,
        key: &ChatKey,
        scope: &str,
        numbers: &[u64],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let names = Arc::clone(&self.chat_bot_work(key)?.names);
        let shown: Vec<(u64, &ItemName)> = numbers
            .iter()
            .filter_map(|n| Some((*n, names.get(n)?)))
            .collect();
        if shown.is_empty() {
            return None;
        }
        let p = ui::palette(cx);
        let rest = shown.len().saturating_sub(MAX_TAGS);
        let rest = (rest > 0).then(|| {
            div()
                .text_size(ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(work::MORE_TAGS.format(&[("n", &rest.to_string())]))
        });
        Some(
            div()
                .debug_selector(|| "chat-item-tags".into())
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .children(shown.into_iter().take(MAX_TAGS).map(|(number, name)| {
                    Self::item_tag(pane, scope, number, &name.title, name.uid.clone(), cx)
                }))
                .children(rest)
                .into_any_element(),
        )
    }

    /// `#79`: names an item and opens it. `scope` tells apart the same item's tags in one chat.
    pub(super) fn item_tag(
        pane: PaneId,
        scope: &str,
        number: u64,
        title: &str,
        uid: String,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = ui::palette(cx);
        let id = SharedString::from(format!("chat-item-tag-{}-{scope}-{number}", pane.get()));
        let tip_id = id.clone();
        let tip = SharedString::from(title.to_owned());
        div()
            .id(id)
            .debug_selector(move || format!("chat-item-tag-{number}"))
            .role(gpui::Role::Button)
            .aria_label(work::OPEN_ITEM.format(&[("n", &number.to_string()), ("title", title)]))
            .tab_index(0)
            .flex_none()
            .h_5()
            .px_1p5()
            .rounded(ui::RADIUS_SM)
            .border_1()
            .border_color(ui::transparent())
            .bg(p.foreground.opacity(0.07))
            .hover(|d| d.bg(p.foreground.opacity(0.12)))
            .focus_visible(|d| d.border_color(p.ring))
            .cursor_pointer()
            .flex()
            .items_center()
            .text_size(ui::TEXT_XS)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(p.muted_foreground)
            .child(format!("#{number}"))
            .tooltip(move |window, cx| ui::tooltip_view(tip_id.clone(), tip.clone(), window, cx))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_workroom(pane, Workroom::Item(uid.clone()), cx);
            }))
    }

    /// When the group of messages below began.
    pub(super) fn render_time_divider(&self, at_ms: u64, cx: &gpui::App) -> AnyElement {
        let p = ui::palette(cx);
        div()
            .debug_selector(|| "chat-time-divider".into())
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .pt_2()
            .pb_4()
            .child(
                div()
                    .debug_selector(|| "chat-time-divider-label".into())
                    .min_w_0()
                    .truncate()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .children(self.chat_clock(at_ms)),
            )
            .into_any_element()
    }

    /// `오전 9:24`, with the day once it is not today.
    pub(super) fn chat_clock(&self, at_ms: u64) -> Option<String> {
        let secs = |ms: u64| i64::try_from(ms / 1_000).ok();
        krill_app_core::chat_message_time(secs(at_ms)?, secs(self.chat_now_epoch_ms())?)
            .map(|(short, _)| short)
    }

    fn schedule_delegation_poll_timer(&mut self, cx: &mut Context<Self>) {
        if self.chat.delegation_poll_timer.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELEGATION_ACTIVE_TTL).await;
            this.update(cx, |this, cx| {
                this.chat.delegation_poll_timer = None;
                cx.notify();
            })
            .ok();
        });
        self.chat.delegation_poll_timer = Some(task);
    }

    fn ensure_delegations_loaded(
        &mut self,
        host: &HostId,
        from_bot_id: Option<&krill_proto::bots::BotId>,
        delegation_id: &str,
        needs_active_poll: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            return;
        };
        if needs_active_poll {
            self.schedule_delegation_poll_timer(cx);
        }
        let now = Instant::now();
        let list_cache_owned = from_bot_id
            .and_then(|bot_id| self.chat.delegations.get(&(host.clone(), bot_id.clone())));
        let id = delegation_id.trim();
        let list_rec = if id.is_empty() {
            None
        } else {
            list_cache_owned.and_then(|lc| lc.items.iter().find(|d| d.delegation_id == id))
        };
        let list_needs_fetch = from_bot_id.is_some_and(|bot_id| {
            let bot_key = (host.clone(), bot_id.clone());
            should_fetch_delegation_list(list_cache_owned, needs_active_poll, now)
                && !self.chat.delegations_tasks.contains_key(&bot_key)
        });
        if let Some(bot_id) = from_bot_id
            && list_needs_fetch
        {
            let bot_key = (host.clone(), bot_id.clone());
            let req_bot = bot_id.clone();
            let rpc_list = rpc.clone();
            let task_key = bot_key.clone();
            let task = cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        match krill_bots_ui::bots::rpc::call_checked(
                            &rpc_list,
                            &krill_proto::bots::BotRpcRequest::ListBotDelegations {
                                bot_id: Some(req_bot),
                                active_only: false,
                                limit: None,
                            },
                        ) {
                            Ok(krill_proto::bots::BotRpcResponse::BotDelegations(list)) => Ok(list),
                            Ok(_) => Err("unexpected delegations response".to_owned()),
                            Err(err) => Err(err),
                        }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.chat.delegations_tasks.remove(&task_key);
                    let fetched_at = Instant::now();
                    if let Ok(list) = res {
                        let changed = this
                            .chat
                            .delegations
                            .get(&task_key)
                            .is_none_or(|prev| prev.items != list);
                        this.chat.delegations.insert(
                            task_key,
                            DelegationListCache {
                                fetched_at,
                                failed: false,
                                items: list,
                            },
                        );
                        if changed {
                            cx.notify();
                        }
                    } else {
                        let prev_items = this
                            .chat
                            .delegations
                            .get(&task_key)
                            .map(|prev| prev.items.clone())
                            .unwrap_or_default();
                        this.chat.delegations.insert(
                            task_key,
                            DelegationListCache {
                                fetched_at,
                                failed: true,
                                items: prev_items,
                            },
                        );
                    }
                })
                .ok();
            });
            self.chat.delegations_tasks.insert(bot_key, task);
        }
        if id.is_empty() {
            return;
        }
        let single_key = (host.clone(), id.to_owned());
        let entry_cache = self.chat.delegation_by_id.get(&single_key);
        let should_fetch_single =
            should_fetch_delegation_by_id(list_rec, list_cache_owned, entry_cache, now);
        if should_fetch_single && !self.chat.delegation_by_id_tasks.contains_key(&single_key) {
            let req_id = id.to_owned();
            let task_key = single_key.clone();
            let task = cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        match krill_bots_ui::bots::rpc::call_checked(
                            &rpc,
                            &krill_proto::bots::BotRpcRequest::GetBotDelegation {
                                delegation_id: req_id,
                            },
                        ) {
                            Ok(krill_proto::bots::BotRpcResponse::BotDelegation(rec)) => Ok(*rec),
                            Ok(_) => Err("unexpected delegation response".to_owned()),
                            Err(err) => Err(err),
                        }
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.chat.delegation_by_id_tasks.remove(&task_key);
                    let fetched_at = Instant::now();
                    if let Ok(rec) = res {
                        let changed = this
                            .chat
                            .delegation_by_id
                            .get(&task_key)
                            .and_then(|prev| prev.record.as_ref())
                            != Some(&rec);
                        this.chat.delegation_by_id.insert(
                            task_key,
                            DelegationEntryCache {
                                fetched_at,
                                record: Some(rec),
                                failed: false,
                            },
                        );
                        if changed {
                            cx.notify();
                        }
                    } else {
                        let prev_record = this
                            .chat
                            .delegation_by_id
                            .get(&task_key)
                            .and_then(|prev| prev.record.clone());
                        this.chat.delegation_by_id.insert(
                            task_key,
                            DelegationEntryCache {
                                fetched_at,
                                record: prev_record,
                                failed: true,
                            },
                        );
                    }
                })
                .ok();
            });
            self.chat.delegation_by_id_tasks.insert(single_key, task);
        }
    }

    pub(super) fn lookup_delegation<'a>(
        &'a self,
        host: &HostId,
        from_bot_id: Option<&krill_proto::bots::BotId>,
        delegation_id: &str,
    ) -> Option<&'a krill_proto::bots::BotDelegation> {
        let id = delegation_id.trim();
        if id.is_empty() {
            return None;
        }
        let list_rec = from_bot_id
            .and_then(|bot_id| self.chat.delegations.get(&(host.clone(), bot_id.clone())))
            .and_then(|lc| lc.items.iter().find(|d| d.delegation_id == id));
        let by_id_rec = self
            .chat
            .delegation_by_id
            .get(&(host.clone(), id.to_owned()))
            .and_then(|entry| entry.record.as_ref());
        pick_newer_delegation(list_rec, by_id_rec)
    }

    /// Inline card for a `krill:delegation:*` row showing target bot, lifecycle status badge,
    /// title, summary/error, and click-to-open target bot session/home navigation.
    #[inline(never)]
    pub(super) fn render_delegation_card(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        abs_idx: usize,
        item: &ChatItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use krill_app_core::i18n::catalog::chat as ctext;
        use krill_proto::bots::BotDelegationStatus;

        let host = key.0.clone();
        let from_bot_id = self.chat_bot(key).map(|b| b.id.clone());
        let event = super::bot_rows::delegation_event(item).unwrap_or("created");
        let fallback_status = super::bot_rows::delegation_status_from_event(event, item.is_error);
        let delegation_id = item.tool_id.clone();

        let existing = self
            .lookup_delegation(&host, from_bot_id.as_ref(), &delegation_id)
            .cloned();
        let status = existing.as_ref().map_or(fallback_status, |rec| rec.status);
        let needs_poll = !status.is_terminal();
        self.ensure_delegations_loaded(&host, from_bot_id.as_ref(), &delegation_id, needs_poll, cx);

        let (fallback_target, fallback_detail) =
            super::bot_rows::fallback_delegation_target_and_detail(&item.text);
        let target_bot = existing
            .as_ref()
            .and_then(|rec| {
                self.sidebar_bots
                    .iter()
                    .find(|b| b.host == host && b.id == rec.to_bot_id)
            })
            .or_else(|| {
                let name = fallback_target?;
                self.sidebar_bots
                    .iter()
                    .find(|b| b.host == host && b.name.eq_ignore_ascii_case(name))
            });
        let target_name = target_bot
            .map(|b| b.name.clone())
            .or_else(|| fallback_target.map(str::to_owned))
            .or_else(|| {
                existing
                    .as_ref()
                    .map(|rec| rec.to_bot_id.as_str().to_owned())
            })
            .unwrap_or_else(|| ctext::DELEGATION_FALLBACK_TARGET.get().to_owned());
        let target_emoji = target_bot.and_then(|b| b.emoji.clone());
        let nav_bot_id = existing
            .as_ref()
            .map(|rec| rec.to_bot_id.clone())
            .or_else(|| target_bot.map(|b| b.id.clone()));
        let nav_session_id = existing.as_ref().and_then(|rec| rec.target_session_id);
        let nav_item_number = existing.as_ref().and_then(|rec| rec.target_item_number);
        let title = existing
            .as_ref()
            .and_then(|rec| rec.title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let t = item.title.trim();
                (!t.is_empty()).then_some(t)
            })
            .map_or_else(|| target_name.clone(), str::to_owned);
        let summary_text = existing
            .as_ref()
            .and_then(|rec| match rec.status {
                BotDelegationStatus::Failed => {
                    rec.error.as_deref().or(rec.result_summary.as_deref())
                }
                _ => rec.result_summary.as_deref().or(rec.error.as_deref()),
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| fallback_detail.map(str::to_owned));

        let p = ui::palette(cx);
        let (status_color, status_icon): (gpui::Hsla, &'static [u8]) = match status {
            BotDelegationStatus::Running => (p.warning, ui::icons::CIRCLE_SVG),
            BotDelegationStatus::NeedsYou => (p.agent_question, ui::icons::TRIANGLE_ALERT_SVG),
            BotDelegationStatus::Completed => (p.success, ui::icons::CIRCLE_CHECK_SVG),
            BotDelegationStatus::Failed => (p.destructive, ui::icons::CIRCLE_X_SVG),
            BotDelegationStatus::Canceled => (p.muted_foreground, ui::icons::CIRCLE_X_SVG),
        };
        let status_label = super::bot_rows::delegation_status_label(status);
        let lead = ctext::DELEGATION_TO_BOT.format(&[("bot", &target_name)]);
        let can_open = nav_bot_id.is_some();
        let target_label = if let Some(num) = nav_item_number {
            format!("{lead} · #{num}")
        } else {
            lead
        };
        let open_host = host.clone();
        let card_id = SharedString::from(format!("chat-delegation-card-{}-{abs_idx}", pane.get()));

        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .pb_2()
            .child(
                div()
                    .id(card_id)
                    .debug_selector(|| "chat-delegation-card".into())
                    .role(gpui::Role::Button)
                    .aria_label(format!("{title} · {status_label}"))
                    .tab_index(0)
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .rounded(ui::RADIUS_LG)
                    .border_1()
                    .border_color(if status == BotDelegationStatus::Failed {
                        p.destructive.opacity(0.35)
                    } else if status == BotDelegationStatus::NeedsYou {
                        p.agent_question.opacity(0.35)
                    } else {
                        p.chat_composer_border()
                    })
                    .bg(p.chat_composer_surface())
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .when(can_open, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(p.accent))
                            .focus_visible(|s| s.border_color(p.ring))
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(to_bot_id) = nav_bot_id.clone() else {
                                    return;
                                };
                                match resolve_delegation_navigation(
                                    &this.sidebar_bots,
                                    &open_host,
                                    &to_bot_id,
                                    nav_session_id,
                                ) {
                                    DelegationNavigation::NotFound => {
                                        this.notice = Some(
                                            ctext::DELEGATION_TARGET_NOT_FOUND.get().to_owned(),
                                        );
                                        cx.notify();
                                    }
                                    DelegationNavigation::OpenSession(sid) => {
                                        this.open_bot_session_on(&open_host, &to_bot_id, sid, cx);
                                    }
                                    DelegationNavigation::OpenHome => {
                                        this.open_bot_home_on(&open_host, to_bot_id, None, cx);
                                    }
                                }
                            }))
                    })
                    .child(
                        gpui_component::Icon::default()
                            .data(status_icon)
                            .with_size(ui::ICON_SM)
                            .flex_none()
                            .text_color(status_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ui::TEXT_SM)
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(p.foreground)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .debug_selector(|| "chat-delegation-status".into())
                                            .flex_none()
                                            .rounded_full()
                                            .bg(status_color.opacity(0.14))
                                            .px_2()
                                            .py_0p5()
                                            .text_size(ui::TEXT_2XS)
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(status_color)
                                            .child(status_label),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .when_some(target_emoji, gpui::ParentElement::child)
                                    .child(div().min_w_0().truncate().child(target_label)),
                            )
                            .when_some(summary_text, |d, summary| {
                                d.child(
                                    div()
                                        .debug_selector(|| "chat-delegation-summary".into())
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(if status == BotDelegationStatus::Failed {
                                            p.destructive
                                        } else {
                                            p.muted_foreground
                                        })
                                        .child(summary),
                                )
                            }),
                    )
                    .when(can_open, |d| {
                        d.child(
                            gpui_component::Icon::new(IconName::ChevronRight)
                                .with_size(ui::ICON_SM)
                                .flex_none()
                                .text_color(p.muted_foreground),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod delegation_tests {
    use super::*;
    use krill_proto::SessionId;
    use krill_proto::bots::{
        BotDelegation, BotDelegationStatus, BotEngineMode, BotId, BotSessionKind,
        BotSessionLifecycle, BotSessionSummary,
    };

    fn sample_delegation(
        id: &str,
        status: BotDelegationStatus,
        updated_at_ms: u64,
    ) -> BotDelegation {
        BotDelegation {
            delegation_id: id.to_owned(),
            from_bot_id: Some(BotId::new("orch").unwrap()),
            from_session_id: Some(SessionId(1)),
            to_bot_id: BotId::new("worker").unwrap(),
            target_session_id: Some(SessionId(2)),
            target_item_uid: None,
            target_item_number: None,
            title: Some("Task".to_owned()),
            prompt: "do it".to_owned(),
            depth: 1,
            chain: Vec::new(),
            status,
            result_summary: None,
            error: None,
            created_at_ms: 100,
            updated_at_ms,
            completed_at_ms: status.is_terminal().then_some(updated_at_ms),
        }
    }

    fn sample_bot(id: &str, sessions: &[u64]) -> krill_bots_ui::bots::SidebarBot {
        let bot_id = BotId::new(id).unwrap();
        krill_bots_ui::bots::SidebarBot {
            host: HostId::Local,
            id: bot_id.clone(),
            name: id.to_owned(),
            emoji: None,
            avatar: krill_bots_ui::bots::avatar::Avatar::Initial("W".to_owned()),
            avatar_color: None,
            description: String::new(),
            slug: id.to_owned(),
            paused: false,
            agent_id: "claude".to_owned(),
            permission: krill_proto::agent::Permission::Yolo,
            can_orchestrate_bots: false,
            workspace: None,
            attention: 0,
            items_open: 0,
            items_need_you: 0,
            access_requesters: Vec::new(),
            sessions: sessions
                .iter()
                .map(|sid| BotSessionSummary {
                    session_id: SessionId(*sid),
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 0,
                    live: true,
                    working: false,
                    label: String::new(),
                    created_at_ms: 0,
                    kind: BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: BotEngineMode::Structured,
                    lifecycle: BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                })
                .collect(),
            updated_at_ms: 0,
            schedules: Vec::new(),
        }
    }

    #[test]
    fn list_cache_prevents_missing_id_loop_and_backs_off_failures() {
        let base = Instant::now();
        assert!(should_fetch_delegation_list(None, true, base));

        let ok_cache = DelegationListCache {
            fetched_at: base,
            failed: false,
            items: Vec::new(),
        };
        assert!(!should_fetch_delegation_list(
            Some(&ok_cache),
            true,
            base + Duration::from_secs(1)
        ));
        assert!(should_fetch_delegation_list(
            Some(&ok_cache),
            true,
            base + DELEGATION_ACTIVE_TTL
        ));
        assert!(!should_fetch_delegation_list(
            Some(&ok_cache),
            false,
            base + Duration::from_secs(10)
        ));
        assert!(should_fetch_delegation_list(
            Some(&ok_cache),
            false,
            base + DELEGATION_LIST_IDLE_TTL
        ));

        let err_cache = DelegationListCache {
            fetched_at: base,
            failed: true,
            items: Vec::new(),
        };
        assert!(!should_fetch_delegation_list(
            Some(&err_cache),
            true,
            base + Duration::from_secs(10)
        ));
        assert!(should_fetch_delegation_list(
            Some(&err_cache),
            true,
            base + DELEGATION_ERROR_BACKOFF
        ));
    }

    #[test]
    fn by_id_cache_backs_off_errors_polls_active_and_stops_on_terminal() {
        let base = Instant::now();
        let failed_entry = DelegationEntryCache {
            fetched_at: base,
            record: None,
            failed: true,
        };
        assert!(!should_fetch_delegation_by_id(
            None,
            None,
            Some(&failed_entry),
            base + Duration::from_secs(5)
        ));
        assert!(should_fetch_delegation_by_id(
            None,
            None,
            Some(&failed_entry),
            base + DELEGATION_ERROR_BACKOFF
        ));

        let active_entry = DelegationEntryCache {
            fetched_at: base,
            record: Some(sample_delegation("d1", BotDelegationStatus::Running, 200)),
            failed: false,
        };
        assert!(!should_fetch_delegation_by_id(
            None,
            None,
            Some(&active_entry),
            base + Duration::from_secs(1)
        ));
        assert!(should_fetch_delegation_by_id(
            None,
            None,
            Some(&active_entry),
            base + DELEGATION_ACTIVE_TTL
        ));

        let terminal_entry = DelegationEntryCache {
            fetched_at: base,
            record: Some(sample_delegation("d1", BotDelegationStatus::Completed, 300)),
            failed: false,
        };
        assert!(!should_fetch_delegation_by_id(
            None,
            None,
            Some(&terminal_entry),
            base + Duration::from_secs(3600)
        ));

        let list_terminal = sample_delegation("d1", BotDelegationStatus::Completed, 400);
        assert!(!should_fetch_delegation_by_id(
            Some(&list_terminal),
            None,
            Some(&active_entry),
            base + Duration::from_secs(60)
        ));

        let list_running = sample_delegation("d1", BotDelegationStatus::Running, 200);
        let fresh_list = DelegationListCache {
            fetched_at: base,
            failed: false,
            items: vec![list_running.clone()],
        };
        assert!(!should_fetch_delegation_by_id(
            Some(&list_running),
            Some(&fresh_list),
            None,
            base + Duration::from_secs(1)
        ));
    }

    #[test]
    fn pick_newer_delegation_chooses_latest_updated_at_and_breaks_ties() {
        let older_list = sample_delegation("d1", BotDelegationStatus::Running, 100);
        let newer_by_id = sample_delegation("d1", BotDelegationStatus::Completed, 200);
        assert_eq!(
            pick_newer_delegation(Some(&older_list), Some(&newer_by_id))
                .unwrap()
                .status,
            BotDelegationStatus::Completed
        );

        let newer_list = sample_delegation("d1", BotDelegationStatus::Completed, 300);
        let older_by_id = sample_delegation("d1", BotDelegationStatus::Running, 200);
        assert_eq!(
            pick_newer_delegation(Some(&newer_list), Some(&older_by_id))
                .unwrap()
                .updated_at_ms,
            300
        );

        let tie_list_terminal = sample_delegation("d1", BotDelegationStatus::Failed, 500);
        let tie_by_id_running = sample_delegation("d1", BotDelegationStatus::Running, 500);
        assert_eq!(
            pick_newer_delegation(Some(&tie_list_terminal), Some(&tie_by_id_running))
                .unwrap()
                .status,
            BotDelegationStatus::Failed
        );
    }

    #[test]
    fn resolve_delegation_navigation_checks_bot_existence_and_session_ownership() {
        let bots = vec![sample_bot("worker", &[10, 11]), sample_bot("other", &[99])];
        let worker_id = BotId::new("worker").unwrap();
        let deleted_id = BotId::new("deleted").unwrap();

        assert_eq!(
            resolve_delegation_navigation(&bots, &HostId::Local, &deleted_id, Some(SessionId(10))),
            DelegationNavigation::NotFound
        );
        assert_eq!(
            resolve_delegation_navigation(&bots, &HostId::Local, &worker_id, Some(SessionId(10))),
            DelegationNavigation::OpenSession(SessionId(10))
        );
        assert_eq!(
            resolve_delegation_navigation(&bots, &HostId::Local, &worker_id, Some(SessionId(99))),
            DelegationNavigation::OpenHome
        );
        assert_eq!(
            resolve_delegation_navigation(&bots, &HostId::Local, &worker_id, Some(SessionId(0))),
            DelegationNavigation::OpenHome
        );
        assert_eq!(
            resolve_delegation_navigation(&bots, &HostId::Local, &worker_id, None),
            DelegationNavigation::OpenHome
        );
    }
}
