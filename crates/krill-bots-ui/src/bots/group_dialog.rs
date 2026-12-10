// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! New/Manage multi-bot group dialog (`BotGroupMembersDialog`, `BotPickList`,
//! `BotNameSuggestion`, `bot-group-pick`, `bot-group-members-dialog-roster`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Image,
    KeyDownEvent, MouseButton, Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _};
use krill_app_core::hosts::HostId;
use krill_proto::bots::{
    BOT_NAME_MAX_BYTES, BotGroupChat, BotGroupReplyAudience, BotId, validate_bot_name,
};

use super::{SidebarBot, avatar, group_faces};
use crate::i18n::catalog::bots as text;
use crate::ui;

/// One host choice offered in [`BotGroupMembersDialog`] when multiple hosts have `>= 2` bots (`BOT-39`).
#[derive(Debug, Clone)]
pub struct GroupDialogHost {
    pub host: HostId,
    pub label: String,
    pub bots: Vec<SidebarBot>,
    pub avatars: HashMap<BotId, Option<Arc<Image>>>,
}

const HERO_CLUSTER_SIZE: f32 = 112.;
const FILTER_MIN_BOTS: usize = 10;

/// Minimum bots required when creating vs editing a group (`Orca BotGroupMembersDialog`).
#[must_use]
pub const fn min_members(is_create: bool) -> usize {
    if is_create { 2 } else { 1 }
}

/// Truncates `s` to at most `max_bytes` UTF-8 bytes on a character boundary, trimming trailing whitespace.
fn clip_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or(s).trim_end()
}

/// Caps a candidate group name so it stays within `BOT_NAME_MAX_BYTES` on UTF-8 char boundaries.
fn cap_group_name(candidate: String) -> String {
    if candidate.len() <= BOT_NAME_MAX_BYTES {
        return candidate;
    }
    let ellipsis = "…";
    let budget = BOT_NAME_MAX_BYTES.saturating_sub(ellipsis.len());
    let prefix = clip_utf8_bytes(&candidate, budget);
    if prefix.is_empty() {
        clip_utf8_bytes(&candidate, BOT_NAME_MAX_BYTES).to_owned()
    } else {
        format!("{prefix}{ellipsis}")
    }
}

/// Suggests a readable group title once 2 or more bots are picked (`bot-group-pick.ts`),
/// always capped to `<= BOT_NAME_MAX_BYTES` UTF-8 bytes so daemon validation accepts it.
#[must_use]
pub fn suggested_group_name(picked_names: &[&str]) -> Option<String> {
    let raw = match picked_names {
        [] | [_] => return None,
        [a, b] => text::GRP_NAME_TWO.format(&[("a", a), ("b", b)]),
        [a, b, c] => {
            let three = text::GRP_NAME_THREE.format(&[("a", a), ("b", b), ("c", c)]);
            if three.len() <= BOT_NAME_MAX_BYTES {
                three
            } else {
                text::GRP_NAME_MANY.format(&[("a", a), ("b", b), ("n", "1")])
            }
        }
        [a, b, rest @ ..] => {
            let n = rest.len().to_string();
            text::GRP_NAME_MANY.format(&[("a", a), ("b", b), ("n", &n)])
        }
    };
    let capped = cap_group_name(raw.trim().to_owned());
    (!capped.is_empty()).then_some(capped)
}

/// Orders bots with existing members first (preserving group member order) then remaining bots,
/// and applies optional case-insensitive search filtering.
#[must_use]
pub fn filtered_roster<'a>(
    bots: &'a [SidebarBot],
    initial_members: &[BotId],
    query: &str,
) -> Vec<&'a SidebarBot> {
    let mut ordered: Vec<&'a SidebarBot> = Vec::with_capacity(bots.len());
    let mut seen: HashSet<&BotId> = HashSet::new();
    for id in initial_members {
        if let Some(bot) = bots.iter().find(|b| &b.id == id)
            && seen.insert(&bot.id)
        {
            ordered.push(bot);
        }
    }
    for bot in bots {
        if seen.insert(&bot.id) {
            ordered.push(bot);
        }
    }
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return ordered;
    }
    ordered
        .into_iter()
        .filter(|bot| {
            bot.name.to_lowercase().contains(&needle)
                || bot.description.to_lowercase().contains(&needle)
        })
        .collect()
}

/// Events emitted by [`BotGroupMembersDialog`] to the host `Shell`.
#[derive(Debug, Clone)]
pub enum Event {
    Close,
    Create {
        name: String,
        bot_ids: Vec<BotId>,
    },
    Save {
        group_id: String,
        name: String,
        bot_ids: Vec<BotId>,
        reset_reply_audience: bool,
    },
    RequestDelete(BotGroupChat),
}

#[derive(Debug, Clone)]
enum Mode {
    Create,
    Edit {
        group: BotGroupChat,
        reply_audience: BotGroupReplyAudience,
        initial_members: Vec<BotId>,
    },
}

/// Workspace modal for creating a new group (`>= 2` bots) or managing an existing group's
/// name and members (`BotGroupMembersDialog`).
pub struct BotGroupMembersDialog {
    mode: Mode,
    host: HostId,
    host_label: Option<String>,
    host_choices: Vec<GroupDialogHost>,
    bots: Vec<SidebarBot>,
    avatars: HashMap<BotId, Option<Arc<Image>>>,
    picked: Vec<BotId>,
    pub(super) name_input: Entity<InputState>,
    name_value: String,
    filter_input: Entity<InputState>,
    filter_sync_clear: bool,
    error: Option<SharedString>,
    submitting: bool,
    _subs: Vec<Subscription>,
    focus: FocusHandle,
}

impl std::fmt::Debug for BotGroupMembersDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotGroupMembersDialog")
            .field("bots", &self.bots.len())
            .field("picked", &self.picked.len())
            .finish_non_exhaustive()
    }
}

impl EventEmitter<Event> for BotGroupMembersDialog {}

impl Focusable for BotGroupMembersDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BotGroupMembersDialog {
    #[must_use]
    pub fn new_group(
        bots: Vec<SidebarBot>,
        avatars: HashMap<BotId, Option<Arc<Image>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            Mode::Create,
            bots,
            avatars,
            Vec::new(),
            String::new(),
            window,
            cx,
        )
    }

    #[must_use]
    pub fn manage_members(
        group: BotGroupChat,
        reply_audience: BotGroupReplyAudience,
        bots: Vec<SidebarBot>,
        avatars: HashMap<BotId, Option<Arc<Image>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_name = group.name.clone();
        let known: HashSet<&BotId> = bots.iter().map(|b| &b.id).collect();
        let picked: Vec<BotId> = group
            .bot_ids
            .iter()
            .filter(|id| known.contains(id))
            .cloned()
            .collect();
        let initial_members = picked.clone();
        Self::build(
            Mode::Edit {
                group,
                reply_audience,
                initial_members,
            },
            bots,
            avatars,
            picked,
            initial_name,
            window,
            cx,
        )
    }

    fn build(
        mode: Mode,
        bots: Vec<SidebarBot>,
        avatars: HashMap<BotId, Option<Arc<Image>>>,
        picked: Vec<BotId>,
        initial_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(text::GRP_NAME_PLACEHOLDER.get());
            if !initial_name.is_empty() {
                s.set_value(initial_name.clone(), window, cx);
            }
            s
        });
        let filter_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(text::GRP_FILTER_PLACEHOLDER.get()));
        let sub_name = cx.subscribe_in(
            &name_input,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let mut val = input.read(cx).value().to_string();
                    if !crate::jump::entity_input_is_composing(input, window, cx)
                        && val.len() > BOT_NAME_MAX_BYTES
                    {
                        let capped = clip_utf8_bytes(&val, BOT_NAME_MAX_BYTES).to_owned();
                        val = capped;
                        input.update(cx, |s, cx| s.set_value(val.clone(), window, cx));
                    }
                    this.name_value = val;
                    this.error = None;
                    this.submitting = false;
                    cx.notify();
                }
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } if !crate::jump::entity_input_is_composing(input, window, cx) => {
                    this.submit(cx);
                }
                _ => {}
            },
        );
        let obs_name = cx.observe(&name_input, |_, _, cx| cx.notify());
        let obs_filter = cx.observe(&filter_input, |_, _, cx| cx.notify());
        name_input.update(cx, |s, cx| s.focus(window, cx));
        Self {
            mode,
            host: HostId::Local,
            host_label: None,
            host_choices: Vec::new(),
            bots,
            avatars,
            picked,
            name_input,
            name_value: initial_name,
            filter_input,
            filter_sync_clear: false,
            error: None,
            submitting: false,
            _subs: vec![sub_name, obs_name, obs_filter],
            focus: cx.focus_handle(),
        }
    }

    pub fn set_submitting(&mut self, submitting: bool, cx: &mut Context<Self>) {
        self.submitting = submitting;
        cx.notify();
    }

    pub fn set_error(&mut self, error: Option<SharedString>, cx: &mut Context<Self>) {
        self.error = error;
        self.submitting = false;
        cx.notify();
    }

    /// Attaches a target host and optional display label for remote host badging (`BOT-39`).
    #[must_use]
    pub fn with_host_label(mut self, host: HostId, label: Option<String>) -> Self {
        self.host = host;
        self.host_label = label;
        self
    }

    /// Attaches selectable hosts (each with `>= 2` bots) in New Group mode (`BOT-39`).
    #[must_use]
    pub fn with_hosts(mut self, selected: HostId, choices: Vec<GroupDialogHost>) -> Self {
        if let Some(found) = choices
            .iter()
            .find(|c| c.host == selected)
            .or_else(|| choices.first())
        {
            self.host.clone_from(&found.host);
            self.host_label = Some(found.label.clone());
            self.bots.clone_from(&found.bots);
            self.avatars.clone_from(&found.avatars);
            let known: HashSet<&BotId> = self.bots.iter().map(|b| &b.id).collect();
            self.picked.retain(|id| known.contains(id));
        } else {
            self.host = selected;
            self.host_label = None;
            self.bots.clear();
            self.avatars.clear();
            self.picked.clear();
        }
        self.host_choices = choices;
        self
    }

    #[must_use]
    pub fn selected_host(&self) -> &HostId {
        &self.host
    }

    pub fn select_host(&mut self, host: &HostId, cx: &mut Context<Self>) {
        self.select_host_in(host, None, cx);
    }

    fn select_host_in(
        &mut self,
        host: &HostId,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if &self.host == host {
            return;
        }
        if let Some(found) = self.host_choices.iter().find(|c| &c.host == host) {
            self.host.clone_from(&found.host);
            self.host_label = Some(found.label.clone());
            self.bots.clone_from(&found.bots);
            self.avatars.clone_from(&found.avatars);
            self.picked.clear();
            if let Some(window) = window {
                self.filter_sync_clear = false;
                self.filter_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
            } else {
                self.filter_sync_clear = true;
            }
            cx.notify();
        }
    }

    #[must_use]
    pub fn is_create(&self) -> bool {
        matches!(self.mode, Mode::Create)
    }

    #[must_use]
    pub fn picked_ids(&self) -> &[BotId] {
        &self.picked
    }

    fn suggested_name(&self) -> Option<String> {
        let names: Vec<&str> = self
            .picked
            .iter()
            .filter_map(|id| self.bots.iter().find(|b| &b.id == id))
            .map(|b| b.name.as_str())
            .collect();
        suggested_group_name(&names)
    }

    fn live_name(&self, cx: &gpui::App) -> String {
        self.name_input.read(cx).value().to_string()
    }

    fn live_filter(&self, cx: &gpui::App) -> String {
        self.filter_input.read(cx).value().to_string()
    }

    fn effective_name(&self, cx: &gpui::App) -> Option<String> {
        let live = self.live_name(cx);
        let trimmed = live.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
        self.suggested_name()
    }

    pub fn toggle_bot(&mut self, bot_id: &BotId, cx: &mut Context<Self>) {
        if let Some(pos) = self.picked.iter().position(|id| id == bot_id) {
            self.picked.remove(pos);
        } else {
            self.picked.push(bot_id.clone());
        }
        self.error = None;
        self.submitting = false;
        cx.notify();
    }

    pub fn apply_suggested_name(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.live_name(cx).trim().is_empty() {
            return false;
        }
        let Some(sug) = self.suggested_name() else {
            return false;
        };
        self.name_value.clone_from(&sug);
        self.name_input.update(cx, |s, cx| {
            s.set_value(sug, window, cx);
        });
        cx.notify();
        true
    }

    fn removing_default_reply_bot(&self) -> Option<&SidebarBot> {
        let Mode::Edit {
            reply_audience: BotGroupReplyAudience::Bot { bot_id },
            ..
        } = &self.mode
        else {
            return None;
        };
        if self.picked.contains(bot_id) {
            return None;
        }
        self.bots.iter().find(|b| &b.id == bot_id)
    }

    fn can_submit(&self, cx: &gpui::App) -> bool {
        !self.submitting
            && self.picked.len() >= min_members(self.is_create())
            && self.effective_name(cx).is_some()
    }

    fn input_is_composing(&self, window: &mut Window, cx: &mut gpui::App) -> bool {
        crate::jump::entity_input_is_composing(&self.name_input, window, cx)
            || crate::jump::entity_input_is_composing(&self.filter_input, window, cx)
    }

    pub fn submit_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_input.update(cx, |s, cx| {
            gpui::EntityInputHandler::unmark_text(s, window, cx);
        });
        self.submit(cx);
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        self.name_value = self.live_name(cx);
        if !self.can_submit(cx) {
            return;
        }
        let Some(name) = self.effective_name(cx) else {
            return;
        };
        if let Err(err) = validate_bot_name(&name) {
            self.error = Some(SharedString::from(err.to_string()));
            cx.notify();
            return;
        }
        self.error = None;
        self.submitting = true;
        let bot_ids = self.picked.clone();
        match &self.mode {
            Mode::Create => cx.emit(Event::Create { name, bot_ids }),
            Mode::Edit {
                group,
                reply_audience,
                ..
            } => {
                let reset_reply_audience = matches!(
                    reply_audience,
                    BotGroupReplyAudience::Bot { bot_id } if !bot_ids.contains(bot_id)
                );
                cx.emit(Event::Save {
                    group_id: group.id.clone(),
                    name,
                    bot_ids,
                    reset_reply_audience,
                });
            }
        }
        cx.notify();
    }
}

impl Render for BotGroupMembersDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::i18n::sync_input_placeholder(
            &self.name_input,
            text::GRP_NAME_PLACEHOLDER.get(),
            window,
            cx,
        );
        crate::i18n::sync_input_placeholder(
            &self.filter_input,
            text::GRP_FILTER_PLACEHOLDER.get(),
            window,
            cx,
        );
        if self.filter_sync_clear {
            self.filter_sync_clear = false;
            self.filter_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        let p = ui::palette(cx);
        let is_create = self.is_create();
        let min_req = min_members(is_create);
        let title = if is_create {
            text::GRP_NEW_TITLE.get()
        } else {
            text::GRP_MANAGE_MEMBERS.get()
        };
        let submit_label = if is_create {
            text::GRP_CREATE_BTN.get()
        } else {
            text::GRP_SAVE_BTN.get()
        };
        let initial_members: &[BotId] = match &self.mode {
            Mode::Create => &[],
            Mode::Edit {
                initial_members, ..
            } => initial_members,
        };
        let picked_members = group_faces::resolve_members(&self.picked, &self.bots, &|id| {
            self.avatars.get(id).and_then(Clone::clone)
        });
        let cluster =
            group_faces::render_group_faces(&picked_members, HERO_CLUSTER_SIZE, p.popover, p);
        let live_name = self.live_name(cx);
        let live_filter = self.live_filter(cx);
        let suggestion = live_name
            .trim()
            .is_empty()
            .then(|| self.suggested_name())
            .flatten();
        let active_filter = if self.bots.len() > FILTER_MIN_BOTS {
            live_filter.as_str()
        } else {
            ""
        };
        let roster = filtered_roster(&self.bots, initial_members, active_filter);
        let can_submit = self.can_submit(cx);
        let picked_count_label =
            text::GRP_PICKED_COUNT.format(&[("n", &self.picked.len().to_string())]);
        let need_more_label = (self.picked.len() < min_req).then(|| {
            if is_create {
                text::GRP_PICK_TWO.get()
            } else {
                text::GRP_PICK_ONE.get()
            }
        });
        let single_name_hint =
            (!is_create && self.picked.len() == 1 && live_name.trim().is_empty())
                .then(|| text::GRP_SINGLE_NAME_REQUIRED.get());
        let removal_warn = self
            .removing_default_reply_bot()
            .map(|b| text::GRP_REMOVE_REPLY_WARN.format(&[("name", &b.name)]));
        let edit_group = match &self.mode {
            Mode::Create => None,
            Mode::Edit { group, .. } => Some(group.clone()),
        };

        let viewport = window.viewport_size();
        let max_w = (viewport.width - ui::SPACE_4 * 2.).max(px(0.));
        let max_h = (viewport.height - ui::SPACE_4 * 2.).max(px(0.));

        let body = div()
            .id("group-dialog-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4()
            .when(is_create && self.host_choices.len() > 1, |d| {
                let mut pills = div()
                    .debug_selector(|| "group-dialog-host-picker".into())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1();
                for (hidx, choice) in self.host_choices.iter().enumerate() {
                    let active = choice.host == self.host;
                    let hid = choice.host.clone();
                    pills = pills.child(
                        ui::segment(
                            p,
                            format!("group-dialog-host-{hidx}"),
                            choice.label.clone(),
                            active,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.select_host_in(&hid, Some(window), cx);
                            },
                        )),
                    );
                }
                d.child(pills)
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .child(cluster)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(Input::new(&self.name_input))
                            .child(super::pickers::render_bot_name_suggestion(
                                "group-name-suggestion",
                                suggestion,
                                None,
                                |this, _, window, cx| {
                                    let _ = this.apply_suggested_name(window, cx);
                                },
                                p,
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(text::GRP_MEMBERS_LABEL.get()),
                            )
                            .child(picked_count_label),
                    )
                    .when(self.bots.len() > FILTER_MIN_BOTS, |d| {
                        d.child(
                            Input::new(&self.filter_input)
                                .small()
                                .prefix(Icon::new(IconName::Search)),
                        )
                    })
                    .child(self.render_roster(roster, active_filter, p, cx)),
            )
            .children(need_more_label.map(|msg| {
                div()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(msg)
            }))
            .children(single_name_hint.map(|msg| {
                div()
                    .debug_selector(|| "group-dialog-single-name-hint".into())
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(msg)
            }))
            .children(removal_warn.map(|msg| {
                div()
                    .px_3()
                    .py_2()
                    .rounded(ui::RADIUS_MD)
                    .bg(p.warning.opacity(0.12))
                    .text_size(ui::TEXT_SM)
                    .text_color(p.warning)
                    .child(msg)
            }))
            .children(self.error.clone().map(|msg| {
                div()
                    .id("group-dialog-error")
                    .debug_selector(|| "group-dialog-error".into())
                    .role(gpui::Role::Alert)
                    .px_3()
                    .py_2()
                    .rounded(ui::RADIUS_MD)
                    .bg(p.destructive.opacity(0.12))
                    .text_size(ui::TEXT_SM)
                    .text_color(p.destructive)
                    .child(msg)
            }));

        let mut card = div()
            .id("bot-group-members-dialog")
            .debug_selector(|| "bot-group-members-dialog".into())
            .role(gpui::Role::Dialog)
            .aria_label(title)
            .occlude()
            .w(px(460.).min(max_w))
            .max_w(ui::DIALOG_WIDTH.min(max_w))
            .max_h(max_h)
            .overflow_hidden()
            .p_6()
            .rounded(ui::RADIUS_XL)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(ui::FONT_UI)
            .flex()
            .flex_col()
            .gap_4()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.input_is_composing(window, cx) {
                    return;
                }
                if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    cx.emit(Event::Close);
                }
            }))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(ui::TEXT_LG)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(title),
                                    )
                                    .when_some(
                                        (!self.host.is_local() && self.host_choices.len() <= 1)
                                            .then(|| self.host_label.clone())
                                            .flatten(),
                                        |d, label| {
                                            d.child(
                                                div()
                                                    .debug_selector(|| {
                                                        "group-dialog-host-badge".into()
                                                    })
                                                    .child(ui::badge(
                                                        p,
                                                        ui::BadgeTone::Neutral,
                                                        label,
                                                    )),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui::TEXT_SM)
                                    .text_color(p.muted_foreground)
                                    .child(text::GRP_SHARED_ROOM_DESC.get()),
                            ),
                    )
                    .child(
                        Button::new("group-dialog-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .accessibility_label(text::CLOSE.get())
                            .tooltip(text::CLOSE.get())
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Event::Close))),
                    ),
            )
            .child(body);

        let footer = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().children(edit_group.map(|g| {
                Button::new("group-dialog-delete")
                    .debug_selector(|| "group-dialog-delete".into())
                    .ghost()
                    .small()
                    .label(text::GRP_DELETE_BTN.get())
                    .text_color(p.destructive)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(Event::RequestDelete(g.clone()));
                    }))
            })))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("group-dialog-cancel")
                            .debug_selector(|| "group-dialog-cancel".into())
                            .ghost()
                            .small()
                            .label(text::CANCEL.get())
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Event::Close))),
                    )
                    .child(
                        Button::new("group-dialog-submit")
                            .debug_selector(|| "group-dialog-submit".into())
                            .primary()
                            .small()
                            .disabled(!can_submit)
                            .label(submit_label)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_in(window, cx)),
                            ),
                    ),
            );
        card = card.child(footer);

        ui::modal_backdrop(
            window.viewport_size(),
            div()
                .id("group-dialog-backdrop")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "tab"
                        && !ev.keystroke.modifiers.modified()
                        && !this.input_is_composing(window, cx)
                        && this.name_input.read(cx).focus_handle(cx).is_focused(window)
                        && this.apply_suggested_name(window, cx)
                    {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.emit(Event::Close)),
                )
                .child(ui::modal_focus_scope(card, &self.focus)),
        )
        .into_any_element()
    }
}

impl BotGroupMembersDialog {
    fn render_roster(
        &self,
        roster: Vec<&SidebarBot>,
        // The query the roster was filtered by (live, so a marked IME syllable counts too);
        // a stored copy would lag behind preedit and print an empty query (DESK-29).
        query: &str,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut box_div = div()
            .id("group-members-roster")
            .debug_selector(|| "group-members-roster".into())
            .w_full()
            .max_h(px(248.))
            .overflow_y_scroll()
            .rounded(ui::RADIUS_MD)
            .border_1()
            .border_color(p.border)
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5();

        if roster.is_empty() {
            return box_div
                .child(
                    div()
                        .py_6()
                        .px_3()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .flex()
                        .justify_center()
                        .child(text::GRP_NO_BOTS_FOUND.format(&[("query", query.trim())])),
                )
                .into_any_element();
        }

        for bot in roster {
            let selected = self.picked.contains(&bot.id);
            let bot_id = bot.id.clone();
            let upload = self.avatars.get(&bot.id).and_then(Clone::clone);
            let avatar_el = avatar::render(&bot.avatar, upload, &bot.name, px(24.), px(7.), p);
            let check = div()
                .flex_none()
                .size(px(18.))
                .rounded_full()
                .border_1()
                .border_color(if selected { p.primary } else { p.border })
                .when(selected, |d| d.bg(p.primary))
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| {
                    d.child(
                        Icon::new(IconName::Check)
                            .with_size(ui::ICON_XS)
                            .text_color(p.primary_foreground),
                    )
                });
            let row = div()
                .id(SharedString::from(format!(
                    "group-member-pick-{}",
                    bot.id.as_str()
                )))
                .debug_selector({
                    let id = bot.id.as_str().to_owned();
                    move || format!("group-member-pick-{id}")
                })
                .role(gpui::Role::Button)
                .aria_selected(selected)
                .tab_index(0)
                .focus_visible(|d| d.border_1().border_color(p.ring))
                .w_full()
                .px_2p5()
                .py_1p5()
                .rounded(ui::RADIUS_SM)
                .cursor_pointer()
                .when(selected, |d| d.bg(p.accent.opacity(0.45)))
                .hover(|d| d.bg(p.accent.opacity(0.65)))
                .flex()
                .items_center()
                .gap_2p5()
                .child(avatar_el)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_size(ui::TEXT_SM)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.popover_foreground)
                                .child(bot.name.clone()),
                        )
                        .when(!bot.description.trim().is_empty(), |d| {
                            let desc =
                                super::templates::localized_bot_description(&bot.description);
                            d.child(
                                div()
                                    .truncate()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(desc),
                            )
                        }),
                )
                .child(check)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_bot(&bot_id, cx);
                }));
            box_div = box_div.child(row);
        }
        box_div.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn suggested_name_formats_two_three_and_overflow() {
        assert_eq!(suggested_group_name(&[]), None);
        assert_eq!(suggested_group_name(&["Alice"]), None);
        assert_eq!(
            suggested_group_name(&["Alice", "Bob"]),
            Some("Alice & Bob".to_owned())
        );
        assert_eq!(
            suggested_group_name(&["Alice", "Bob", "Carol"]),
            Some("Alice, Bob & Carol".to_owned())
        );
        assert_eq!(
            suggested_group_name(&["Alice", "Bob", "Carol", "Dave"]),
            Some(
                text::GRP_NAME_MANY
                    .in_language(crate::i18n::language())
                    .replace("{a}", "Alice")
                    .replace("{b}", "Bob")
                    .replace("{n}", "2")
            )
        );
        let en = text::GRP_NAME_MANY
            .format_in(Language::En, &[("a", "Alice"), ("b", "Bob"), ("n", "2")]);
        assert_eq!(en, "Alice, Bob & 2 more");
    }

    #[gpui::test]
    fn modal_focus_scope_traps_tab_within_group_dialog(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_a = krill_proto::bots::BotConfig::new(
            BotId::new("bot-a").unwrap(),
            "Alice",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let bot_b = krill_proto::bots::BotConfig::new(
            BotId::new("bot-b").unwrap(),
            "Bob",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let bots = super::super::rpc::sidebar_snapshot(&[bot_a, bot_b], &[], &[], &[]).bots;
        let (dialog, vcx) = cx.add_window_view(|window, cx| {
            BotGroupMembersDialog::new_group(bots, HashMap::new(), window, cx)
        });
        vcx.run_until_parked();

        // Tab cycles focus inside the modal focus scope without escaping the dialog.
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                dialog.read(cx).focus.contains_focused(window, cx),
                "Tab must keep focus inside BotGroupMembersDialog's modal_focus_scope"
            );
        });
    }

    #[gpui::test]
    fn switching_host_clears_filter_and_small_host_ignores_hidden_filter(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let mk_bots = |prefix: &str, count: usize| {
            let configs: Vec<krill_proto::bots::BotConfig> = (0..count)
                .map(|i| {
                    krill_proto::bots::BotConfig::new(
                        BotId::new(format!("{prefix}-{i}")).unwrap(),
                        format!("{prefix}-{i}"),
                        "claude",
                        1_700_000_000_000,
                    )
                    .unwrap()
                })
                .collect();
            super::super::rpc::sidebar_snapshot(&configs, &[], &[], &[]).bots
        };
        let local_bots = mk_bots("alpha", 12);
        let remote_bots = mk_bots("beta", 2);
        let remote_host = HostId::Remote("studio".into());
        let choices = vec![
            GroupDialogHost {
                host: HostId::Local,
                label: "Local".to_owned(),
                bots: local_bots.clone(),
                avatars: HashMap::new(),
            },
            GroupDialogHost {
                host: remote_host.clone(),
                label: "Studio".to_owned(),
                bots: remote_bots,
                avatars: HashMap::new(),
            },
        ];

        let (dialog, vcx) = cx.add_window_view(|window, cx| {
            BotGroupMembersDialog::new_group(local_bots, HashMap::new(), window, cx)
                .with_hosts(HostId::Local, choices)
        });
        vcx.run_until_parked();

        // Filter down to alpha-11 on the 12-bot local host via real input typing.
        vcx.update(|window, cx| {
            let filter_input = dialog.read(cx).filter_input.clone();
            filter_input.update(cx, |s, cx| s.focus(window, cx));
        });
        vcx.simulate_input("alpha-11");
        vcx.run_until_parked();
        vcx.read_entity(&dialog, |d, cx| {
            assert_eq!(d.live_filter(cx), "alpha-11");
        });
        assert!(vcx.debug_bounds("group-member-pick-alpha-11").is_some());
        assert!(vcx.debug_bounds("group-member-pick-alpha-0").is_none());

        // Switch to the 2-bot remote host: filter must clear and both remote bots must appear.
        vcx.update(|_, cx| {
            dialog.update(cx, |d, cx| d.select_host(&remote_host, cx));
        });
        vcx.run_until_parked();
        vcx.read_entity(&dialog, |d, cx| {
            assert!(d.filter_input.read(cx).value().is_empty());
        });
        assert!(vcx.debug_bounds("group-member-pick-beta-0").is_some());
        assert!(vcx.debug_bounds("group-member-pick-beta-1").is_some());

        // Defensive guard: even if the filter holds text while bots <= FILTER_MIN_BOTS
        // (search box hidden), all bots remain visible.
        vcx.update(|window, cx| {
            let filter_input = dialog.read(cx).filter_input.clone();
            filter_input.update(cx, |s, cx| s.set_value("does-not-match", window, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("group-member-pick-beta-0").is_some());
        assert!(vcx.debug_bounds("group-member-pick-beta-1").is_some());
    }

    #[gpui::test]
    fn bui_4_korean_ime_preedit_updates_can_submit_and_commits_on_click(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_a = krill_proto::bots::BotConfig::new(
            BotId::new("alice").unwrap(),
            "Alice",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let bots = super::super::rpc::sidebar_snapshot(&[bot_a], &[], &[], &[]).bots;
        let alice = bots[0].clone();
        let group = BotGroupChat {
            id: "grp-ime".into(),
            name: String::new(),
            bot_ids: vec![alice.id.clone()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let (dialog, vcx) = cx.add_window_view(|window, cx| {
            BotGroupMembersDialog::manage_members(
                group,
                BotGroupReplyAudience::Mentions,
                vec![alice],
                HashMap::new(),
                window,
                cx,
            )
        });
        vcx.run_until_parked();

        // Single-member edit with empty name cannot submit yet.
        vcx.read_entity(&dialog, |d, cx| {
            assert!(!d.can_submit(cx));
        });

        let saved_name: std::sync::Arc<std::sync::Mutex<Option<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let saved_c = saved_name.clone();
        vcx.update(|window, cx| {
            cx.subscribe(&dialog, move |_, ev: &Event, _| {
                if let Event::Save { name, .. } = ev {
                    *saved_c.lock().unwrap() = Some(name.clone());
                }
            })
            .detach();
            // Simulate Korean IME preedit ("한") without emitting InputEvent::Change.
            let name_input = dialog.read(cx).name_input.clone();
            name_input.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, "한", None, window, cx);
            });
        });
        vcx.run_until_parked();

        vcx.read_entity(&dialog, |d, cx| {
            assert!(
                d.can_submit(cx),
                "Korean IME preedit must enable Save button immediately (BUI-4)"
            );
        });

        vcx.update(|window, cx| {
            dialog.update(cx, |d, cx| d.submit_in(window, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            *saved_name.lock().unwrap(),
            Some("한".to_owned()),
            "submit_in must commit Korean IME preedit and emit Save with the composed name (BUI-4)"
        );
    }

    #[test]
    fn u04_suggested_group_name_always_within_utf8_byte_limit() {
        let long_a = "프로젝트매니저봇매우긴이름입니다"; // 51 UTF-8 bytes
        let long_b = "코드리뷰어봇매우긴이름입니다"; // 45 UTF-8 bytes
        let long_c = "배포자동화봇매우긴이름입니다"; // 45 UTF-8 bytes
        for names in [
            vec![long_a, long_b],
            vec![long_a, long_b, long_c],
            vec![long_a, long_b, long_c, "Extra"],
        ] {
            let sug = suggested_group_name(&names).expect("suggested name");
            assert!(
                sug.len() <= BOT_NAME_MAX_BYTES,
                "suggested name {sug:?} ({} bytes) exceeded {BOT_NAME_MAX_BYTES}",
                sug.len()
            );
            assert!(
                validate_bot_name(&sug).is_ok(),
                "suggested name {sug:?} must pass validate_bot_name"
            );
        }
    }

    #[gpui::test]
    fn u04_u05_u19_stale_members_filtered_host_fallback_validation_and_double_submit_guard(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let mk_bot = |id: &str, name: &str| {
            krill_proto::bots::BotConfig::new(
                BotId::new(id).unwrap(),
                name,
                "claude",
                1_700_000_000_000,
            )
            .unwrap()
        };
        let bots = super::super::rpc::sidebar_snapshot(
            &[mk_bot("alice", "Alice"), mk_bot("bob", "Bob")],
            &[],
            &[],
            &[],
        )
        .bots;

        // U-05 (part 1): manage_members drops stale/deleted BotIds not in `bots`.
        let ghost_id = BotId::new("deleted-bot").unwrap();
        let group = BotGroupChat {
            id: "grp-stale".into(),
            name: "Team".into(),
            bot_ids: vec![bots[0].id.clone(), ghost_id.clone()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let (edit_dlg, vcx) = cx.add_window_view(|window, cx| {
            BotGroupMembersDialog::manage_members(
                group,
                BotGroupReplyAudience::Bot { bot_id: ghost_id },
                bots.clone(),
                HashMap::new(),
                window,
                cx,
            )
        });
        vcx.run_until_parked();
        vcx.read_entity(&edit_dlg, |d, _| {
            assert_eq!(d.picked_ids(), &[bots[0].id.clone()]);
        });

        // U-05 (part 2): with_hosts falls back to choices.first() when `selected` is absent.
        let remote = HostId::Remote("macmini".into());
        let missing = HostId::Remote("gone".into());
        let choices = vec![GroupDialogHost {
            host: remote.clone(),
            label: "Mac Mini".into(),
            bots: bots.clone(),
            avatars: HashMap::new(),
        }];
        let (create_dlg, vcx2) = cx.add_window_view(|window, cx| {
            BotGroupMembersDialog::new_group(Vec::new(), HashMap::new(), window, cx)
                .with_hosts(missing, choices)
        });
        vcx2.run_until_parked();
        let emitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let emitted_cb = emitted.clone();
        vcx2.update(|window, cx| {
            cx.subscribe(&create_dlg, move |_, ev: &Event, _| {
                if matches!(ev, Event::Create { .. }) {
                    emitted_cb.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                }
            })
            .detach();
            create_dlg.update(cx, |d, cx| {
                assert_eq!(d.selected_host(), &remote);
                assert_eq!(d.bots.len(), 2);
                d.toggle_bot(&bots[0].id, cx);
                d.toggle_bot(&bots[1].id, cx);
                // U-04: invalid control-char / overlong name shows inline error and blocks emit.
                d.name_input
                    .update(cx, |s, cx| s.set_value("a".repeat(80), window, cx));
                d.submit(cx);
                assert!(d.error.is_some(), "overlong name must set inline error");
                assert_eq!(emitted.load(std::sync::atomic::Ordering::Acquire), 0);

                // Valid name emits once; immediate second submit is blocked by submitting guard (U-19).
                d.name_input
                    .update(cx, |s, cx| s.set_value("Core Team", window, cx));
                d.submit(cx);
                d.submit(cx);
            });
        });
        vcx2.run_until_parked();
        assert_eq!(
            emitted.load(std::sync::atomic::Ordering::Acquire),
            1,
            "submitting guard must prevent duplicate Event::Create"
        );
    }
}
