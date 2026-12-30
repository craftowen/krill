// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Orca's bot page right sidebar. While the focused chat runs in a bot's folder, the right
//! panel trades Changes, Files, Search and Checks for the bot's own tabs:
//! Home (header, then its items; Bot settings opens over it), Connectors, Chats and Files
//! (the usual file explorer, rooted at the bot folder).

use gpui::{
    AnyElement, Context, Entity, FontWeight, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_component::{Icon, IconName, Sizable as _};
use krill_app_core::hosts::HostId;
use krill_app_core::i18n::catalog::{bot_home as hm, bots as text, chat as ctext};
use krill_app_core::ui;
use krill_bots_ui::bots::{DetailTab, SidebarBot};
use krill_proto::bots::{BotId, BotRpcRequest, BotSessionSummary};

use super::Shell;
use super::chat::selection_quote::{ActiveReplyTarget, render_reply_quote};

/// Compact Chats threshold (Orca `@max-[240px]`): hides New chat text label and shortens badges.
const COMPACT_CHATS_WIDTH: f32 = 240.;
/// Default worker rows per chat before "Show N more" (Orca `BotChatTreeGroup`).
const DEFAULT_CHAT_WORKERS: usize = 5;
/// Default older chats shown after Home Chat before "Show N older" (Orca `BotChatsPanel`).
const DEFAULT_OLDER_CHATS: usize = 8;

fn chat_origin_icon(home: bool, link_id: Option<&str>, color: gpui::Hsla) -> AnyElement {
    if home {
        return ui::icons::svg_icon(ui::icons::BOT_HOME_SVG, ui::ICON_XS, color).into_any_element();
    }
    let link = link_id.unwrap_or_default().to_ascii_lowercase();
    if link.starts_with("schedule:") || link.starts_with("cron:") || link.starts_with("automation:")
    {
        return Icon::new(gpui_kit_assets::IconName::CalendarClock)
            .size(px(ui::ICON_XS))
            .text_color(color)
            .into_any_element();
    }
    if link.starts_with("github:") || link.starts_with("pr:") {
        return Icon::new(gpui_kit_assets::IconName::GitPullRequest)
            .size(px(ui::ICON_XS))
            .text_color(color)
            .into_any_element();
    }
    if link.starts_with("webhook:") || link.starts_with("linear:") || link.starts_with("slack:") {
        return Icon::new(gpui_kit_assets::IconName::Plug)
            .size(px(ui::ICON_XS))
            .text_color(color)
            .into_any_element();
    }
    ui::icons::svg_icon(ui::icons::MESSAGE_SQUARE_SVG, ui::ICON_XS, color).into_any_element()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum BotPanelTab {
    #[default]
    Home,
    Connectors,
    Chats,
    Files,
}

impl BotPanelTab {
    const ALL: [Self; 4] = [Self::Home, Self::Connectors, Self::Chats, Self::Files];

    fn label(self) -> &'static str {
        match self {
            Self::Home => text::BP_HOME.get(),
            Self::Connectors => text::BP_CONNECTORS.get(),
            Self::Chats => text::BP_CHATS.get(),
            Self::Files => text::BP_FILES.get(),
        }
    }

    fn icon(self) -> gpui_kit_assets::IconName {
        match self {
            Self::Home => gpui_kit_assets::IconName::House,
            Self::Connectors => gpui_kit_assets::IconName::Plug,
            Self::Chats => gpui_kit_assets::IconName::MessagesSquare,
            Self::Files => gpui_kit_assets::IconName::Files,
        }
    }

    const fn selector(self) -> &'static str {
        match self {
            Self::Home => "bot-panel-tab-home",
            Self::Connectors => "bot-panel-tab-connectors",
            Self::Chats => "bot-panel-tab-chats",
            Self::Files => "bot-panel-tab-files",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Home => 0,
            Self::Connectors => 1,
            Self::Chats => 2,
            Self::Files => 3,
        }
    }

    /// The tab `delta` places along the tab list, wrapping at either end (arrow keys).
    pub(super) fn step(self, delta: isize) -> Self {
        let n = Self::ALL.len().cast_signed();
        let at = (self.index().cast_signed() + delta).rem_euclid(n);
        Self::ALL[at.cast_unsigned()]
    }
}

/// At or below this panel width the tab list shows icons only (DESK-8).
const COMPACT_TABS_WIDTH: f32 = 260.;

pub(super) fn compact_panel_tabs(width: f32) -> bool {
    width <= COMPACT_TABS_WIDTH
}

/// At or below this width the header says the short "Next 8:00 PM" (Orca `@max-[284px]`).
const NARROW_HEADER_WIDTH: f32 = 284.;

/// Right-sidebar state for bot pages.
#[derive(Default)]
pub(super) struct BotPanel {
    pub tab: BotPanelTab,
    /// Bot settings is open over Home, on this page.
    pub settings: Option<DetailTab>,
    /// The Bots view drawn as the Home, Connectors and settings bodies.
    pub view: Option<Entity<krill_bots_ui::bots::View>>,
    /// What `view` was last told to show, so a render doesn't repeat it.
    pub shown: Option<(HostId, BotId, DetailTab)>,
    /// The bot list changed since `view` last loaded it.
    pub stale: bool,
    pub chat_search: Option<(Entity<InputState>, Subscription)>,
    pub chat_search_lang: Option<krill_app_core::i18n::Language>,
    pub chat_query: String,
    /// Chats the user explicitly folded (chats with workers start open).
    pub chat_folded:
        std::collections::BTreeSet<(krill_app_core::hosts::HostId, krill_proto::SessionId)>,
    /// Per-chat visible worker cap (Orca `BotChatTreeGroup` "Show N more" / "Show fewer").
    pub chat_worker_limits:
        std::collections::HashMap<(krill_app_core::hosts::HostId, krill_proto::SessionId), usize>,
    /// Older chats visible cap beyond Home Chat (`0` = `DEFAULT_OLDER_CHATS`).
    pub older_chats_limit: usize,
    /// Chats deleted locally via `#47339` until the next sidebar poll confirms removal.
    pub deleted_chats:
        std::collections::HashSet<(krill_app_core::hosts::HostId, krill_proto::SessionId)>,
    /// What the header last drew from `view`: its filter, whether an item is open, the
    /// automations' line ("Idle · next 8:00 PM · Look around", with its narrow form), the
    /// settings subpage crumb, and the group panel filter state/counts.
    pub home_chrome: HomeChrome,
    /// A draft for this bot's Home Chat composer, put in once its chat is on screen.
    pub pending_draft: Option<(HostId, BotId, String)>,
    /// One focus handle per tab, so arrow keys move focus along the tab list (DESK-8).
    pub tab_focus: Vec<gpui::FocusHandle>,
    /// Read-only past chat archive currently open inside the Chats tab.
    pub archived_chat_view: Option<(HostId, BotId, krill_proto::SessionId)>,
    /// In-flight transcript fetch for an archived chat.
    pub archived_chat_loading: Option<(HostId, krill_proto::SessionId)>,
    /// Last load failure for an archived chat transcript.
    pub archived_chat_error: Option<((HostId, krill_proto::SessionId), String)>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct HomeChrome {
    pub host: Option<HostId>,
    pub bot_id: Option<BotId>,
    pub filter: Option<krill_bots_ui::bots::HomeFilter>,
    pub item_open: bool,
    pub quiet_line: Option<(String, Option<String>, bool)>,
    pub settings_subpage: Option<&'static str>,
    pub group_filter: krill_bots_ui::bots::GroupItemsFilter,
    pub group_filter_counts: (Vec<(BotId, usize)>, usize),
}

/// Prefer the session's live activity timestamp (`since_unix_ns`) over its creation timestamp
/// (`created_at_ms`), matching the left sidebar's `ChatFacts.at_ms` (DESK-24).
pub(super) fn chat_activity_secs(since_unix_ns: Option<u64>, created_at_ms: u64) -> u64 {
    let at_ms = since_unix_ns
        .map(|ns| ns / 1_000_000)
        .filter(|&at| at > 0)
        .unwrap_or(created_at_ms);
    at_ms / 1000
}

/// Right-panel `Rerun` and `Take over workspace` only apply to non-Home chats of unpaused bots
/// (DESK-24).
pub(super) const fn chat_allows_rerun_or_takeover(is_home: bool, bot_paused: bool) -> bool {
    !is_home && !bot_paused
}

/// How a bot chat is named: Home Chat for the Home Chat (krilld lists it first), else its own
/// label (krilld's default label is just the bot's name), else its thread, else Orca's "New chat".
pub(super) fn chat_title(bot: &SidebarBot, s: &BotSessionSummary) -> SharedString {
    if super::bot_section::is_bot_home_session_record(bot, s.session_id) {
        return hm::CHAT_HOME_TITLE.get().into();
    }
    let label = s.label.trim();
    if !label.is_empty() && label != bot.name.trim() {
        return label.to_owned().into();
    }
    match &s.link_id {
        Some(link) => link.clone().into(),
        None => text::BP_NEW_CHAT.get().into(),
    }
}

const CANONICAL_PATH_CACHE_MAX: usize = 512;

type CanonicalPathMap =
    std::collections::HashMap<std::path::PathBuf, std::sync::Arc<std::path::Path>>;

thread_local! {
    /// Pre-canonicalized bot folder paths populated off the render path (on bot load/refresh),
    /// so `same_bot_folder` and `path_within_bot_folder` NEVER invoke synchronous `std::fs::canonicalize`
    /// during `Shell::render`.
    static PRECANONICALIZED_PATHS: std::cell::RefCell<CanonicalPathMap> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Resolves canonical paths on a background thread for insertion into [`register_canonical_paths`].
pub(super) fn pre_canonicalize_paths(
    paths: Vec<std::path::PathBuf>,
) -> Vec<(std::path::PathBuf, std::sync::Arc<std::path::Path>)> {
    paths
        .into_iter()
        .filter_map(|path| {
            std::fs::canonicalize(&path)
                .ok()
                .map(|canon| (path, std::sync::Arc::<std::path::Path>::from(canon)))
        })
        .collect()
}

/// Inserts pre-resolved canonical paths into the render-side lookup map (zero disk I/O).
pub(super) fn register_canonical_paths(
    pairs: impl IntoIterator<Item = (std::path::PathBuf, std::sync::Arc<std::path::Path>)>,
) {
    PRECANONICALIZED_PATHS.with(|cell| {
        let mut map = cell.borrow_mut();
        for (raw, canon) in pairs {
            if map.len() >= CANONICAL_PATH_CACHE_MAX && !map.contains_key(&raw) {
                map.clear();
            }
            map.insert(raw, canon);
        }
    });
}

fn lookup_cached_canonical(path: &std::path::Path) -> Option<std::sync::Arc<std::path::Path>> {
    PRECANONICALIZED_PATHS.with(|cell| cell.borrow().get(path).cloned())
}

/// Pure lexical normalization for macOS `/private/{tmp,var,etc}` symlink prefixes (zero disk I/O).
fn strip_macos_private_prefix(path: &std::path::Path) -> Option<&std::path::Path> {
    let rel = path
        .strip_prefix("/private")
        .or_else(|_| path.strip_prefix("/"))
        .ok()?;
    (rel.starts_with("tmp") || rel.starts_with("var") || rel.starts_with("etc")).then_some(rel)
}

fn same_bot_folder(bot_dir: &std::path::Path, candidate: &std::path::Path) -> bool {
    if krill_proto::path::equivalent(bot_dir, candidate) {
        return true;
    }
    if let (Some(a), Some(b)) = (
        strip_macos_private_prefix(bot_dir),
        strip_macos_private_prefix(candidate),
    ) && krill_proto::path::equivalent(a, b)
    {
        return true;
    }
    let a = lookup_cached_canonical(bot_dir);
    let b = lookup_cached_canonical(candidate);
    let a_ref = a.as_deref().unwrap_or(bot_dir);
    let b_ref = b.as_deref().unwrap_or(candidate);
    if (a.is_some() || b.is_some()) && krill_proto::path::equivalent(a_ref, b_ref) {
        return true;
    }
    matches!(
        (strip_macos_private_prefix(a_ref), strip_macos_private_prefix(b_ref)),
        (Some(ra), Some(rb)) if krill_proto::path::equivalent(ra, rb)
    )
}

fn path_within_bot_folder(file: &std::path::Path, bot_dir: &std::path::Path) -> bool {
    if file.starts_with(bot_dir) {
        return true;
    }
    if let (Some(rf), Some(rb)) = (
        strip_macos_private_prefix(file),
        strip_macos_private_prefix(bot_dir),
    ) && rf.starts_with(rb)
    {
        return true;
    }
    let f = lookup_cached_canonical(file);
    let b = lookup_cached_canonical(bot_dir);
    let f_ref = f.as_deref().unwrap_or(file);
    let b_ref = b.as_deref().unwrap_or(bot_dir);
    if (f.is_some() || b.is_some()) && f_ref.starts_with(b_ref) {
        return true;
    }
    matches!(
        (strip_macos_private_prefix(f_ref), strip_macos_private_prefix(b_ref)),
        (Some(rf), Some(rb)) if rf.starts_with(rb)
    )
}

impl Shell {
    /// The bot owning `pane`: its explicit split launcher binding, one of its live chats,
    /// a session/terminal running in its folder, or a file inside its folder.
    pub(super) fn bot_for_pane(&self, pane: krill_app_core::layout::PaneId) -> Option<&SidebarBot> {
        let pane_host = self.layout.host(pane);
        if let Some(bot_id) = self
            .split_launchers
            .get(&pane)
            .and_then(|l| l.bot_id.as_ref())
        {
            return self
                .sidebar_bots
                .iter()
                .find(|b| &b.host == pane_host && &b.id == bot_id);
        }
        if let Some(file) = self.layout.file(pane) {
            return self.sidebar_bots.iter().find(|b| {
                &b.host == pane_host
                    && self
                        .bot_folder(b)
                        .is_some_and(|f| path_within_bot_folder(file, &f))
            });
        }
        let session = self.layout.session(pane);
        // Session ownership takes precedence over `launch.cwd`: a newly opened bot chat tab may
        // briefly carry the previous tab's inherited `cwd`, and a bot may run in a shared
        // workspace, so another bot earlier in `sidebar_bots` must never steal the right panel.
        if let Some(session_id) = session
            && let Some(bot) = self.sidebar_bots.iter().find(|b| {
                &b.host == pane_host && b.sessions.iter().any(|x| x.session_id == session_id)
            })
        {
            return Some(bot);
        }
        let cwd = {
            use krill_proto::os::ffi::OsStringExt as _;
            std::path::PathBuf::from(std::ffi::OsString::from_vec(self.launch_for(pane).cwd))
        };
        self.sidebar_bots.iter().find(|b| {
            &b.host == pane_host
                && self
                    .bot_folder(b)
                    .is_some_and(|f| same_bot_folder(&f, &cwd))
        })
    }

    /// The bot whose page is on screen: the focused chat is one of its chats or runs in its
    /// folder, or the focused file is in its folder (Orca's bot workspace).
    pub(super) fn focused_bot(&self) -> Option<&SidebarBot> {
        let pane = self.layout.focused()?;
        self.bot_for_pane(pane)
    }

    /// Opens Bot settings in the right sidebar when `(host, bot_id)` is the bot page on screen.
    pub(super) fn open_bot_settings_in_panel_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .focused_bot()
            .is_none_or(|b| &b.host != host || &b.id != bot_id)
        {
            return false;
        }
        if self.panel_collapsed {
            self.toggle_panel(cx);
        }
        self.bot_ui.panel.tab = BotPanelTab::Home;
        self.bot_ui.panel.settings = Some(DetailTab::Settings);
        cx.notify();
        true
    }

    /// The Bots view behind the panel bodies on `launch_host`.
    #[cfg(all(test, unix))]
    pub(super) fn bot_panel_view(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Entity<krill_bots_ui::bots::View>> {
        let host = self.launch_host.clone();
        self.bot_panel_view_on(&host, cx)
    }

    /// The Bots view behind the panel bodies, built once per host (once its connection is up).
    pub(super) fn bot_panel_view_on(
        &mut self,
        host: &HostId,
        cx: &mut Context<Self>,
    ) -> Option<Entity<krill_bots_ui::bots::View>> {
        #[cfg(not(test))]
        let target = {
            let target = self.target_for_host(host);
            // A remote host still connecting has no target yet; don't fall back to this Mac.
            if !host.is_local() && target.is_none() {
                return None;
            }
            target
        };
        let projects = self.project_choices_on(host, cx);
        if let Some(view) = &self.bot_ui.panel.view
            && view.read(cx).host() == host
        {
            #[cfg(not(test))]
            if view.read(cx).target() == target.as_ref() {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_available_projects(projects, cx));
                return Some(view);
            }
            #[cfg(test)]
            {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_available_projects(projects, cx));
                return Some(view);
            }
        }
        if let Some(prev) = &self.bot_ui.panel.view {
            // Flush unsaved SOUL edits before swapping panel views across hosts (`BOT-41`).
            prev.update(cx, krill_bots_ui::bots::View::flush_unsaved_soul_edits);
        }
        let host_label = self.host_display_label(host, cx).to_string();
        #[cfg(test)]
        let view = {
            let rpc = self.bot_rpc_on(host)?;
            let host_owned = host.clone();
            let host_choices = vec![(host_owned.clone(), host_label, None)];
            cx.new(|cx| {
                let mut v =
                    krill_bots_ui::bots::View::with_rpc_on_host(host_owned.clone(), rpc, None, cx)
                        .into_panel();
                v.set_host_target(host_owned, None, host_choices, cx);
                v.set_available_projects(projects, cx);
                v
            })
        };
        #[cfg(not(test))]
        let view = {
            let host_owned = host.clone();
            let host_choices = vec![(host_owned.clone(), host_label, target.clone())];
            cx.new(|cx| {
                let mut v = krill_bots_ui::bots::View::new_on_host(
                    host_owned.clone(),
                    target.clone(),
                    None,
                    cx,
                )
                .into_panel();
                v.set_host_target(host_owned, target, host_choices, cx);
                v.set_available_projects(projects, cx);
                v
            })
        };
        Self::subscribe_bots_view(&view, false, cx);
        // The header (drawn here) shows the view's filter and hides over an open item: redraw
        // when those change, not on every change inside the view.
        cx.subscribe(
            &view,
            |this, view, ev: &krill_bots_ui::bots::DraftInHomeChat, cx| {
                let host = view.read(cx).host().clone();
                this.bot_ui.panel.pending_draft =
                    Some((host.clone(), ev.bot_id.clone(), ev.text.clone()));
                this.open_bot_home_on(&host, ev.bot_id.clone(), None, cx);
            },
        )
        .detach();
        cx.subscribe(&view, |this, _, _: &krill_bots_ui::bots::ClosePanel, cx| {
            if !this.panel_collapsed {
                this.toggle_panel(cx);
            }
        })
        .detach();
        cx.observe(&view, |this, view, cx| {
            let v = view.read(cx);
            let chrome = HomeChrome {
                host: Some(v.host().clone()),
                bot_id: v.selected_bot_id().cloned(),
                filter: v.home_filter(),
                item_open: v.home_item_open(),
                quiet_line: v.home_quiet_line(),
                settings_subpage: v.settings_subpage(),
                group_filter: v.group_items_filter(),
                group_filter_counts: v.group_filter_counts(),
            };
            if this.bot_ui.panel.home_chrome != chrome {
                this.bot_ui.panel.home_chrome = chrome;
                cx.notify();
            }
        })
        .detach();
        self.bot_ui.panel.view = Some(view.clone());
        self.bot_ui.panel.shown = None;
        self.bot_ui.panel.stale = false;
        self.bot_ui.panel.home_chrome = HomeChrome::default();
        Some(view)
    }

    /// While a bot page shows Files, the diff panel is its file explorer and nothing else:
    /// its own tab bar hidden and its tab held on Files.
    pub(super) fn sync_bot_files_chrome(&self, bot_page: bool, cx: &mut Context<Self>) {
        let embedded = bot_page && self.bot_ui.panel.tab == BotPanelTab::Files;
        let off_files = self.diff.read(cx).active_tab() != krill_app_core::diff::PanelTab::Files;
        if self.diff.read(cx).is_embedded() != embedded || (embedded && off_files) {
            self.diff.update(cx, |d, cx| {
                d.set_embedded(embedded, cx);
                if embedded && off_files {
                    d.set_tab(krill_app_core::diff::PanelTab::Files, cx);
                    d.ensure_explorer_loaded_async(cx);
                }
            });
        }
    }

    fn set_bot_panel_tab(&mut self, tab: BotPanelTab, window: &mut Window, cx: &mut Context<Self>) {
        // DESK-8: Home again from inside Settings or an open item goes back to Home's root.
        if tab == BotPanelTab::Home && self.bot_ui.panel.tab == BotPanelTab::Home {
            self.bot_ui.panel.settings = None;
            if let Some(view) = &self.bot_ui.panel.view {
                view.update(cx, krill_bots_ui::bots::View::close_home_item);
            }
        }
        self.bot_ui.panel.tab = tab;
        match tab {
            BotPanelTab::Files => self.diff.update(cx, |d, cx| d.show_files(window, cx)),
            BotPanelTab::Home | BotPanelTab::Connectors | BotPanelTab::Chats => {}
        }
        cx.notify();
    }

    /// Puts a pending draft in the bot's Home Chat composer once that chat is the focused pane.
    pub(super) fn apply_pending_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((host, bot_id, _)) = &self.bot_ui.panel.pending_draft else {
            return;
        };
        let Some(pane) = self.layout.focused() else {
            return;
        };
        if self.layout.host(pane) != host {
            return;
        }
        let home = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
            .and_then(SidebarBot::home_session)
            .map(|h| h.session_id);
        if home.is_none() || self.layout.session(pane) != home {
            return;
        }
        let Some(key) = self.chat_key(pane) else {
            return;
        };
        let Some((_, _, draft)) = self.bot_ui.panel.pending_draft.take() else {
            return;
        };
        let input = self.ensure_chat_input(key, window, cx);
        input.update(cx, |state, cx| {
            state.set_value(draft, window, cx);
            state.focus(window, cx);
        });
    }

    pub(super) fn render_bot_panel(
        &mut self,
        bot: &SidebarBot,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        self.apply_pending_draft(window, cx);
        let tab = self.bot_ui.panel.tab;
        if tab == BotPanelTab::Chats {
            self.ensure_bot_chat_search(window, cx);
        }
        let host = bot.host.clone();
        self.bot_ui.panel.deleted_chats.retain(|(h, sid)| {
            h != &host
                || self
                    .sidebar_bots
                    .iter()
                    .any(|b| b.host == host && b.sessions.iter().any(|s| s.session_id == *sid))
        });
        let switched_bot = self
            .bot_ui
            .panel
            .shown
            .as_ref()
            .is_some_and(|(h, id, _)| h != &host || id != &bot.id);
        let switch_blocked = switched_bot
            && self.bot_ui.panel.view.as_ref().is_some_and(|v| {
                let view = v.read(cx);
                view.host() == &host && view.is_panel_switch_blocked(&bot.id, cx)
            });
        if switched_bot && !switch_blocked {
            self.bot_ui.panel.older_chats_limit = 0;
            self.bot_ui.panel.archived_chat_view = None;
            self.bot_ui.panel.archived_chat_loading = None;
            self.bot_ui.panel.archived_chat_error = None;
            // DESK-8 / S-16: another bot opens on its Home, never inside the last bot's settings,
            // but preserve current settings chrome while unsaved Soul edits block the switch.
            self.bot_ui.panel.settings = None;
            if !self.bot_ui.panel.chat_query.is_empty() {
                self.bot_ui.panel.chat_query.clear();
                if let Some((input, _)) = &self.bot_ui.panel.chat_search {
                    input.update(cx, |s, cx| s.set_value("", window, cx));
                }
            }
        }
        let detail = match (tab, self.bot_ui.panel.settings) {
            (BotPanelTab::Home, Some(page)) => Some(page),
            (BotPanelTab::Home, None) => Some(DetailTab::Items),
            (BotPanelTab::Connectors, _) => Some(DetailTab::Connectors),
            _ => None,
        };
        let view = detail.and_then(|page| {
            let view = self.bot_panel_view_on(&host, cx)?;
            if std::mem::take(&mut self.bot_ui.panel.stale) {
                view.update(cx, krill_bots_ui::bots::View::reload);
            }
            // The bot's chats waiting on the owner are Home's asks.
            let states: std::collections::BTreeMap<_, _> = bot
                .sessions
                .iter()
                .filter_map(|s| {
                    self.sidebar
                        .read(cx)
                        .session_on(&host, s.session_id)
                        .map(|x| (s.session_id, x.status.state))
                })
                .collect();
            view.update(cx, |v, cx| v.set_session_states(states, cx));
            let (activity, attention) = Self::bot_activity(bot);
            view.update(cx, |v, cx| {
                v.set_home_header_meta(
                    bot.id.clone(),
                    width <= NARROW_HEADER_WIDTH,
                    activity,
                    attention,
                    bot.working(),
                    bot.attention,
                    None,
                    cx,
                );
            });
            let want = (host.clone(), bot.id.clone(), page);
            if self.bot_ui.panel.shown.as_ref() != Some(&want)
                && !view.read(cx).is_panel_switch_blocked(&bot.id, cx)
            {
                // Orca `#47162`: show cached items immediately before the daemon refresh finishes.
                if self.bot_ui.panel.shown.as_ref().map(|(h, id, _)| (h, id))
                    != Some((&host, &bot.id))
                {
                    view.update(cx, |v, cx| v.hydrate_cached_items(&bot.id, cx));
                }
                // Held back by unsaved Soul edits: ask again next time instead of showing the
                // other bot under this one's page.
                if view.update(cx, |v, cx| v.show_in_panel(&bot.id, page, cx)) {
                    self.bot_ui.panel.shown = Some(want);
                }
            }
            Some(view)
        });
        // Switching bots while on the Chats tab still needs `view` synced so `chat_workers(&bot.id)`
        // reflects the focused bot rather than a previous bot or group panel.
        if tab == BotPanelTab::Chats
            && let Some(view) = self.bot_panel_view_on(&host, cx)
        {
            if std::mem::take(&mut self.bot_ui.panel.stale) {
                view.update(cx, krill_bots_ui::bots::View::reload);
            }
            let same_bot = self
                .bot_ui
                .panel
                .shown
                .as_ref()
                .is_some_and(|(h, id, _)| h == &host && id == &bot.id);
            if !same_bot
                && !view.read(cx).is_panel_switch_blocked(&bot.id, cx)
                && view.update(cx, |v, cx| v.show_in_panel(&bot.id, DetailTab::Items, cx))
            {
                self.bot_ui.panel.shown = Some((host, bot.id.clone(), DetailTab::Items));
            }
        }
        let body: AnyElement = match tab {
            BotPanelTab::Files => {
                let translucent = krill_app_core::settings::chrome_translucent(cx);
                div()
                    .size_full()
                    .when(!translucent, |d| d.bg(p.sidebar))
                    .child(self.diff.clone())
                    .into_any_element()
            }
            BotPanelTab::Chats => self.render_bot_chats(bot, width, p, cx).into_any_element(),
            BotPanelTab::Connectors => div().size_full().children(view).into_any_element(),
            BotPanelTab::Home => {
                let display_bot: &SidebarBot = view
                    .as_ref()
                    .and_then(|v| v.read(cx).selected_bot_id().cloned())
                    .filter(|shown_id| shown_id != &bot.id)
                    .and_then(|shown_id| {
                        self.sidebar_bots
                            .iter()
                            .find(|b| b.host == bot.host && b.id == shown_id)
                    })
                    .unwrap_or(bot);
                if let Some(page) = self.bot_ui.panel.settings {
                    Self::render_bot_settings_page(display_bot, page, view, p, cx)
                        .into_any_element()
                } else {
                    // An open item takes Home's place, header and all (Orca's item pane).
                    // Once `view` has loaded the bot, `BotPanelHeader` renders inside Home's
                    // scroller (`BotActivityPanel.tsx` L188); keep shell's fallback header only
                    // while loading.
                    let item_open = view.as_ref().is_some_and(|v| v.read(cx).home_item_open());
                    let view_renders_header = view
                        .as_ref()
                        .is_some_and(|v| v.read(cx).home_renders_header(&display_bot.id));
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .when(!item_open && !view_renders_header, |d| {
                            d.child(self.render_bot_panel_header(
                                display_bot,
                                view.as_ref(),
                                width <= NARROW_HEADER_WIDTH,
                                p,
                                cx,
                            ))
                        })
                        .child(div().flex_1().min_h_0().children(view))
                        .into_any_element()
                }
            }
        };
        if self.bot_ui.panel.tab_focus.len() != BotPanelTab::ALL.len() {
            self.bot_ui.panel.tab_focus =
                BotPanelTab::ALL.iter().map(|_| cx.focus_handle()).collect();
        }
        div()
            .id("bot-panel")
            .debug_selector(|| "bot-panel".into())
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .when(!krill_app_core::settings::chrome_translucent(cx), |d| {
                d.bg(p.sidebar)
            })
            .font_family(ui::FONT_UI)
            .text_size(ui::TEXT_SM)
            .text_color(p.sidebar_foreground)
            .child(self.render_bot_panel_tabs(bot, compact_panel_tabs(width), p, window, cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// Orca's labelled bot tabs (`activity-bar-buttons.tsx` + `BotActivityPanel.tsx`),
    /// always showing icon + text label on all 4 tabs, with the white needs-you circle on Home.
    fn render_bot_panel_tabs(
        &self,
        bot: &SidebarBot,
        compact: bool,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let current = self.bot_ui.panel.tab;
        let handles = self.bot_ui.panel.tab_focus.clone();
        let mut tabs = div()
            .id("bot-panel-tabs")
            .role(gpui::Role::TabList)
            .aria_label(text::BP_TABS.get())
            .tab_group()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_0p5()
            .overflow_x_hidden();
        for tab in BotPanelTab::ALL {
            let active = tab == current;
            let selector = tab.selector();
            // Orca's count pill: 16px filled white circle with dark count text.
            let badge = (tab == BotPanelTab::Home && bot.attention > 0).then(|| {
                div()
                    .debug_selector(|| "bot-panel-home-badge".into())
                    .h(px(16.))
                    .min_w(px(16.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_1()
                    .rounded_full()
                    .bg(p.foreground)
                    .text_size(ui::TEXT_3XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.background)
                    .child(bot.attention.to_string())
            });
            let fg = if active {
                p.foreground
            } else {
                p.muted_foreground
            };
            let key_handles = handles.clone();
            tabs = tabs.child(
                div()
                    .id(selector)
                    .debug_selector(move || selector.into())
                    .role(gpui::Role::Tab)
                    .aria_label(tab.label())
                    .aria_selected(active)
                    .when_some(
                        handles.get(tab.index()),
                        gpui::InteractiveElement::track_focus,
                    )
                    .tab_index(0)
                    .tab_stop(active)
                    .block_mouse_except_scroll()
                    .focus_visible(|d| d.border_1().border_color(p.ring))
                    .relative()
                    .h(px(26.))
                    .map(|d| if compact { d.px_1() } else { d.px_1p5() })
                    .min_w_0()
                    .flex_shrink_1()
                    .rounded(ui::RADIUS_SM)
                    .cursor_pointer()
                    .when(active, |d| d.bg(p.foreground.opacity(0.10)))
                    .when(!active, |d| {
                        d.hover(|d| d.bg(p.foreground.opacity(0.05)).text_color(p.foreground))
                    })
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child(
                        Icon::new(tab.icon())
                            .size(px(ui::ICON_SM))
                            .flex_none()
                            .text_color(fg),
                    )
                    // DESK-8: a narrow panel shows icons only (the tooltip names each tab).
                    .when(!compact, |d| {
                        d.child(div().min_w_0().truncate().child(tab.label()))
                    })
                    .children(badge)
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tab.label()).build(window, cx)
                    })
                    .on_key_down(
                        cx.listener(move |this, e: &gpui::KeyDownEvent, window, cx| {
                            if e.keystroke.modifiers.modified() {
                                return;
                            }
                            let next = match e.keystroke.key.as_str() {
                                "left" => tab.step(-1),
                                "right" => tab.step(1),
                                "home" => BotPanelTab::Home,
                                "end" => BotPanelTab::Files,
                                "enter" | "space" => tab,
                                _ => return,
                            };
                            cx.stop_propagation();
                            window.prevent_default();
                            this.set_bot_panel_tab(next, window, cx);
                            if let Some(h) = key_handles.get(next.index()) {
                                window.focus(h, cx);
                            }
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_bot_panel_tab(tab, window, cx);
                    })),
            );
        }
        let top_bar = div()
            .id("bot-panel-top-bar")
            .debug_selector(|| "bot-panel-top-bar".into())
            .h(ui::TAB_BAR_HEIGHT)
            .px_1p5()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .border_b_1()
            .border_color(p.sidebar_border)
            .window_control_area(gpui::WindowControlArea::Drag)
            .child(tabs)
            .child(
                div().flex_none().block_mouse_except_scroll().child(
                    Button::new("bot-panel-collapse")
                        .debug_selector(|| "bot-panel-collapse".into())
                        .ghost()
                        .xsmall()
                        .icon(IconName::PanelRightClose)
                        .tooltip(krill_app_core::i18n::catalog::diff::COLLAPSE.get())
                        .accessibility_label(krill_app_core::i18n::catalog::diff::COLLAPSE.get())
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))),
                ),
            );
        ui::titlebar_chrome(top_bar, "bot-panel-titlebar-chrome", window, cx)
    }

    /// Orca's `BotPanelHeader`: face (with its state in the corner), name and what it is doing,
    /// the Items filter, Bot settings and More.
    fn render_bot_panel_header(
        &self,
        bot: &SidebarBot,
        view: Option<&Entity<krill_bots_ui::bots::View>>,
        narrow: bool,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (activity, attention) = Self::bot_activity(bot);
        // Orca says what its automations do while nothing waits or runs ("Running …", "Idle ·
        // next 8:00 PM · Look around"); the bot's job is the sidebar's line only.
        let quiet = !bot.paused && bot.attention == 0 && bot.working() == 0;
        let quiet_line = match view {
            Some(v) => {
                let v = v.read(cx);
                if v.host() == &bot.host && v.selected_bot_id() == Some(&bot.id) {
                    v.home_quiet_line()
                } else {
                    None
                }
            }
            None => (self.bot_ui.panel.home_chrome.host.as_ref() == Some(&bot.host)
                && self.bot_ui.panel.home_chrome.bot_id.as_ref() == Some(&bot.id))
            .then(|| self.bot_ui.panel.home_chrome.quiet_line.clone())
            .flatten(),
        };
        let automation_running = quiet_line.as_ref().is_some_and(|q| q.2);
        let status = if quiet || activity.trim().is_empty() {
            match quiet_line {
                Some((_, Some(short), _)) if narrow => short,
                Some((line, ..)) => line,
                None => text::BP_IDLE.get().to_owned(),
            }
        } else {
            activity
        };
        let state = if bot.attention > 0 {
            krill_proto::control::AgentState::Waiting
        } else if bot.working() > 0 || (quiet && automation_running) {
            krill_proto::control::AgentState::Working
        } else {
            krill_proto::control::AgentState::Exited
        };
        let face = div()
            .relative()
            .flex_none()
            .child(self.bot_avatar(bot, 36., px(9.), p))
            .when(!bot.paused, |d| {
                d.child(
                    div()
                        .debug_selector(|| "bot-panel-header-state".into())
                        .absolute()
                        .bottom(px(-4.))
                        .right(px(-4.))
                        .size(px(14.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(p.sidebar)
                        // The chat's live turn and each running row below spin for themselves.
                        .child(ui::status::still_status_glyph(
                            state,
                            ui::status::Size::Sm,
                            cx,
                        )),
                )
            });
        let filter = view.and_then(|v| {
            let f = v.read(cx).home_filter()?;
            let v = v.clone();
            Some(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        Button::new("bot-panel-filter")
                            .debug_selector(|| "bot-panel-filter".into())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(gpui_kit_assets::IconName::ListFilter))
                            .tooltip(text::HM_FILTER_LABEL.get())
                            .accessibility_label(text::HM_FILTER_LABEL.get())
                            .dropdown_menu(move |menu, _, _| {
                                let v = v.clone();
                                let count = f.needs_you.to_string();
                                menu.item(
                                    PopupMenuItem::element(move |_, cx| {
                                        let p = ui::palette(cx);
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(text::HM_FILTER_NEEDS_YOU.get()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(ui::TEXT_XS)
                                                    .text_color(p.muted_foreground)
                                                    .child(count.clone()),
                                            )
                                    })
                                    .checked(f.needs_you_only)
                                    .on_click(
                                        move |_, _, cx| {
                                            v.update(cx, |v, cx| {
                                                v.set_needs_you_only(!f.needs_you_only, cx);
                                            });
                                        },
                                    ),
                                )
                            }),
                    )
                    // Orca's dot on the icon while a filter is on.
                    .when(f.needs_you_only, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(4.))
                                .right(px(4.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(p.foreground),
                        )
                    }),
            )
        });
        let paused = bot.paused;
        let pause_host = bot.host.clone();
        let pause_id = bot.id.clone();
        let folder = self.bot_folder(bot);
        let this = cx.weak_entity();
        let share = view.cloned().map(|v| (v, bot.id.clone()));
        let remote_host_badge = (!bot.host.is_local()).then(|| {
            let label = self.host_display_label(&bot.host, cx);
            super::bot_section::render_remote_host_badge(
                format!("bot-panel-host-{}-{}", bot.host.as_key(), bot.id.as_str()),
                "bot-panel-host".to_owned(),
                label,
                p,
            )
        });
        div()
            .id("bot-panel-header")
            .debug_selector(|| "bot-panel-header".into())
            .flex_none()
            // Orca's panel padding (pl-3.5 pr-2 pt-3) plus the header's own (px-2 pt-1 pb-1).
            .pl(px(22.))
            .pr(px(16.))
            .pt(px(16.))
            .pb_1()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(face)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::TEXT_SM)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.sidebar_foreground)
                                    .child(bot.name.clone()),
                            )
                            .children(remote_host_badge),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(ui::TEXT_XS)
                            .text_color(if attention {
                                p.sidebar_foreground
                            } else {
                                p.muted_foreground
                            })
                            .child(status),
                    ),
            )
            .children(filter)
            .child(
                Button::new("bot-panel-settings")
                    .debug_selector(|| "bot-panel-settings".into())
                    .ghost()
                    .xsmall()
                    .icon(IconName::Settings)
                    .tooltip(text::SB_BOT_SETTINGS.get())
                    .accessibility_label(text::SB_BOT_SETTINGS.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bot_ui.panel.settings = Some(DetailTab::Settings);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("bot-panel-more")
                    .debug_selector(|| "bot-panel-more".into())
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tooltip(text::BP_MORE.get())
                    .accessibility_label(text::BP_MORE.get())
                    .dropdown_menu(move |menu, _, _| {
                        let this = this.clone();
                        let host = pause_host.clone();
                        let id = pause_id.clone();
                        let menu = menu.item(
                            PopupMenuItem::new(if paused {
                                text::SB_RESUME.get()
                            } else {
                                text::SB_PAUSE.get()
                            })
                            .icon(if paused {
                                IconName::Play
                            } else {
                                IconName::Pause
                            })
                            .on_click(move |_, _, cx| {
                                this.update(cx, |s, cx| {
                                    s.set_bot_paused_on(&host, id.clone(), !paused, cx);
                                })
                                .ok();
                            }),
                        );
                        // Orca's Share bot… publishes a link through its cloud; Krill shares the
                        // bot as its package file.
                        let menu = match share.clone() {
                            Some((view, id)) => menu.item(
                                PopupMenuItem::new(text::BP_SHARE_BOT.get())
                                    .icon(Icon::new(gpui_kit_assets::IconName::Share2))
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |v, cx| v.export_bot_zip(id.clone(), cx));
                                    }),
                            ),
                            None => menu,
                        };
                        match folder.clone() {
                            Some(path) => menu.separator().item(
                                PopupMenuItem::new(text::SB_COPY_PATH.get())
                                    .icon(IconName::Copy)
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            path.to_string_lossy().into_owned(),
                                        ));
                                    }),
                            ),
                            None => menu,
                        }
                    }),
            )
    }

    /// Bot settings over Home: back to Home, the three settings pages, Delete bot at the end.
    /// A settings row opened another page: Connectors is its own tab, the rest open over Home.
    pub(super) fn open_bot_settings_page(&mut self, page: DetailTab, cx: &mut Context<Self>) {
        if page == DetailTab::Connectors {
            self.bot_ui.panel.tab = BotPanelTab::Connectors;
            self.bot_ui.panel.settings = None;
        } else {
            self.bot_ui.panel.tab = BotPanelTab::Home;
            self.bot_ui.panel.settings = Some(page);
        }
        cx.notify();
    }

    /// Orca's settings view crumb: `< {bot} / Settings` over the list, `< {bot} / Settings /
    /// {page}` over a page it opened. Back climbs one level; the bot's name leaves Settings.
    fn render_bot_settings_page(
        bot: &SidebarBot,
        page: DetailTab,
        view: Option<Entity<krill_bots_ui::bots::View>>,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let subpage = match page {
            DetailTab::Settings => view.as_ref().and_then(|v| v.read(cx).settings_subpage()),
            DetailTab::SoulMemory => Some(text::SV_SOUL_MEMORY.get()),
            DetailTab::ToolsSharing => Some(text::TAB_TOOLS_SHARING.get()),
            _ => None,
        };
        let crumb = |id: &'static str, label: SharedString| {
            // DESK-9: crumbs give way (with an ellipsis) before the current page's title does.
            div()
                .id(id)
                .debug_selector(move || id.into())
                .min_w_0()
                .flex_shrink_1()
                .truncate()
                .px_1()
                .rounded(ui::RADIUS_XS)
                .text_color(p.muted_foreground)
                .cursor_pointer()
                .hover(|d| d.text_color(p.sidebar_foreground))
                .child(label)
        };
        let to_root = view.clone();
        let back_view = view.clone();
        let back_label = if subpage.is_some() {
            text::SV_BACK_SETTINGS.get()
        } else {
            text::BACK.get()
        };
        let sep = || div().flex_none().text_color(p.muted_foreground).child("/");
        div()
            .id("bot-settings-page")
            .debug_selector(|| "bot-settings-page".into())
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("bot-settings-crumbs")
                    .debug_selector(|| "bot-settings-crumbs".into())
                    .flex_none()
                    .min_w_0()
                    .overflow_hidden()
                    .h(px(44.))
                    .pl(px(6.))
                    .pr(px(10.))
                    .border_b_1()
                    .border_color(p.border)
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(ui::TEXT_MD)
                    .child(
                        Button::new("bot-settings-back")
                            .debug_selector(|| "bot-settings-back".into())
                            .ghost()
                            .small()
                            .icon(IconName::ChevronLeft)
                            .tooltip(back_label)
                            .accessibility_label(back_label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match (page, subpage) {
                                    (DetailTab::Settings, Some(_)) => {
                                        if let Some(v) = &back_view {
                                            v.update(
                                                cx,
                                                krill_bots_ui::bots::View::close_settings_subpage,
                                            );
                                        }
                                    }
                                    (DetailTab::Settings, None) => {
                                        this.bot_ui.panel.settings = None;
                                    }
                                    _ => this.bot_ui.panel.settings = Some(DetailTab::Settings),
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        crumb("bot-settings-crumb-bot", bot.name.clone().into()).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.bot_ui.panel.settings = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(sep())
                    .map(|d| match subpage {
                        Some(sub) => d
                            .child(
                                crumb(
                                    "bot-settings-crumb-settings",
                                    text::SV_SETTINGS.get().into(),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        match (&to_root, page) {
                                            (Some(v), DetailTab::Settings) => v.update(
                                                cx,
                                                krill_bots_ui::bots::View::close_settings_subpage,
                                            ),
                                            _ => {
                                                this.bot_ui.panel.settings =
                                                    Some(DetailTab::Settings);
                                            }
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(sep())
                            .child(
                                div()
                                    .debug_selector(|| "bot-settings-crumb-page".into())
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.sidebar_foreground)
                                    .child(sub),
                            ),
                        None => d.child(
                            div()
                                .debug_selector(|| "bot-settings-crumb-page".into())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.sidebar_foreground)
                                .child(text::SV_SETTINGS.get()),
                        ),
                    }),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().children(view))
    }

    /// Orca's Chats tab: search, New chat, then the bot's live chats (newest first after the
    /// Home Chat). Right-click a chat to stop it, run it again or take over its workspace.
    /// Orca's `BotChatTreeGroup` row: its source icon (the fold chevron on hover while it has
    /// workers), the title, its age (⋯ in its place on hover), then a preview line ending in
    /// what it is doing and "N running".
    #[expect(
        clippy::too_many_arguments,
        reason = "a render helper over the chat's shared state"
    )]
    fn render_bot_chat_row(
        &self,
        bot: &SidebarBot,
        s: &BotSessionSummary,
        title: &SharedString,
        state: Option<krill_proto::control::AgentState>,
        waiting_workers: usize,
        running: usize,
        foldable: bool,
        open: bool,
        compact: bool,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use krill_proto::control::AgentState;
        let focused = self
            .layout
            .focused()
            .and_then(|pane| Some((self.layout.host(pane), self.layout.session(pane)?)));
        let active = focused == Some((&bot.host, s.session_id));
        let session = s.session_id;
        let live = s.live;
        let home = super::bot_section::is_bot_home_session_record(bot, s.session_id);
        let allow_rerun_or_takeover = chat_allows_rerun_or_takeover(home, bot.paused);
        let can_regenerate =
            !home && s.kind == krill_proto::bots::BotSessionKind::Chat && s.link_id.is_none();
        let id = SharedString::from(format!("bot-panel-chat-{}", s.session_id.0));
        let group: SharedString = format!("bot-chat-{}", s.session_id.0).into();
        let open_host = bot.host.clone();
        let fold_host = bot.host.clone();
        let open_id = bot.id.clone();
        let menu = {
            let this = cx.weak_entity();
            let menu_host = bot.host.clone();
            let menu_bot = bot.id.clone();
            let menu_title = title.clone();
            let bot_paused = bot.paused;
            move |menu: gpui_component::menu::PopupMenu| {
                let action = |req: fn(BotId, krill_proto::SessionId) -> BotRpcRequest| {
                    let this = this.clone();
                    let host = menu_host.clone();
                    let bot = menu_bot.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                        this.update(cx, |s, cx| {
                            s.run_bot_chat_action_on(&host, req(bot.clone(), session), cx);
                        })
                        .ok();
                    }
                };
                let open_this = this.clone();
                let open_host = menu_host.clone();
                let open_bot = menu_bot.clone();
                let menu = if home {
                    menu.item(
                        PopupMenuItem::new(hm::CHAT_OPEN.get())
                            .icon(Icon::new(gpui_kit_assets::IconName::ArrowUpRight))
                            .on_click(move |_, _, cx| {
                                open_this
                                    .update(cx, |s, cx| {
                                        s.open_bot_session_on(&open_host, &open_bot, session, cx);
                                    })
                                    .ok();
                            }),
                    )
                } else {
                    menu.item(
                        PopupMenuItem::new(krill_bots_ui::bots::i18n::ARCHIVE_OPEN_READ_ONLY.get())
                            .icon(Icon::new(gpui_kit_assets::IconName::FileText))
                            .on_click(move |_, _, cx| {
                                open_this
                                    .update(cx, |s, cx| {
                                        s.open_bot_chat_archive(
                                            &open_host,
                                            open_bot.clone(),
                                            session,
                                            cx,
                                        );
                                    })
                                    .ok();
                            }),
                    )
                };
                let menu = if home && !bot_paused {
                    menu.item(
                        PopupMenuItem::new(text::SB_RESTART_SESSION.get())
                            .icon(Icon::default().data(ui::icons::ROTATE_CCW_SVG))
                            .on_click(action(|bot_id, session_id| {
                                BotRpcRequest::RestartBotSession {
                                    bot_id,
                                    session_id: Some(session_id),
                                }
                            })),
                    )
                } else {
                    menu
                };
                let menu = if home && live {
                    menu.item(
                        PopupMenuItem::new(text::CHAT_STOP_BTN.get())
                            .icon(IconName::CircleX)
                            .on_click(action(|bot_id, session_id| BotRpcRequest::StopBotSession {
                                bot_id,
                                session_id,
                            })),
                    )
                } else {
                    menu
                };
                let menu = {
                    let _ = allow_rerun_or_takeover;
                    menu
                };
                // Orca `#47339`: Rename, Regenerate title, and Delete chat for non-Home chats.
                if home {
                    menu
                } else {
                    let rename_this = this.clone();
                    let rename_host = menu_host.clone();
                    let rename_bot = menu_bot.clone();
                    let rename_title = menu_title.clone();
                    let regen_this = this.clone();
                    let regen_host = menu_host.clone();
                    let regen_bot = menu_bot.clone();
                    let del_this = this.clone();
                    let del_host = menu_host.clone();
                    let del_bot = menu_bot.clone();
                    let menu = menu.separator().item(
                        PopupMenuItem::new(text::SB_RENAME_CHAT.get())
                            .icon(Icon::default().data(ui::icons::PENCIL_SVG))
                            .on_click(move |_, window, cx| {
                                rename_this
                                    .update(cx, |s, cx| {
                                        s.begin_rename_bot_chat(
                                            &rename_host,
                                            rename_bot.clone(),
                                            session,
                                            &rename_title,
                                            true,
                                            window,
                                            cx,
                                        );
                                    })
                                    .ok();
                            }),
                    );
                    let menu = if can_regenerate {
                        menu.item(
                            PopupMenuItem::new(text::SB_REGENERATE_CHAT_TITLE.get())
                                .icon(Icon::default().data(ui::icons::ROTATE_CCW_SVG))
                                .on_click(move |_, _, cx| {
                                    regen_this
                                        .update(cx, |s, cx| {
                                            s.regenerate_bot_chat_title(
                                                &regen_host,
                                                regen_bot.clone(),
                                                session,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }),
                        )
                    } else {
                        menu
                    };
                    menu.separator().item(
                        PopupMenuItem::new(hm::CHAT_DELETE.get())
                            .icon(Icon::new(gpui_kit_assets::IconName::Trash))
                            .on_click(move |_, _, cx| {
                                del_this
                                    .update(cx, |s, cx| {
                                        s.delete_bot_chat_on(
                                            &del_host,
                                            del_bot.clone(),
                                            session,
                                            cx,
                                        );
                                    })
                                    .ok();
                            }),
                    )
                }
            }
        };
        let menu2 = menu.clone();
        let is_waiting = matches!(state, Some(AgentState::Waiting | AgentState::Blocked));
        let is_working = !is_waiting && (s.working || state == Some(AgentState::Working));
        let (live_text, live_strong) = if is_waiting {
            (Some(text::BP_WAITING.get()), true)
        } else if is_working {
            (Some(text::BP_REPLYING.get()), false)
        } else {
            (None, false)
        };
        let is_new = !home && now.saturating_sub(s.created_at_ms / 1000) < 600;
        let preview: SharedString = s
            .last_message
            .as_deref()
            .map(krill_bots_ui::bots::sidebar_view::strip_inline_markdown)
            .filter(|t| !t.is_empty())
            .map_or_else(
                || {
                    if home {
                        text::BP_SAY_HI.format(&[("name", &bot.name)]).into()
                    } else {
                        s.link_id.clone().unwrap_or_default().into()
                    }
                },
                SharedString::from,
            );
        let since_unix_ns = self
            .sidebar
            .read(cx)
            .session_on(&bot.host, s.session_id)
            .map(|x| x.status.since_unix_ns);
        let age = ui::format_short_time_ago_secs(
            chat_activity_secs(since_unix_ns, s.created_at_ms.max(s.last_activity_at_ms)),
            now,
        );
        let status_dot: Option<AnyElement> = if is_waiting || waiting_workers > 0 {
            Some(
                div()
                    .size(px(7.))
                    .rounded_full()
                    .bg(p.agent_question)
                    .into_any_element(),
            )
        } else if is_working {
            let (working, size) = (AgentState::Working, ui::status::Size::Sm);
            // The open chat's live turn already spins right beside this list.
            let glyph = if active {
                ui::status::still_status_glyph(working, size, cx)
            } else {
                ui::status::status_glyph(working, false, size, cx)
            };
            Some(glyph.into_any_element())
        } else if s.live && !home {
            Some(
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(p.success)
                    .into_any_element(),
            )
        } else {
            None
        };
        let renaming = self
            .bot_ui
            .renaming_chat
            .as_ref()
            .filter(|(h, b, sid, _, _, in_panel)| {
                *in_panel && *h == bot.host && *b == bot.id && *sid == session
            })
            .map(|(_, _, _, input, _, _)| input.clone());
        let is_renaming = renaming.is_some();
        let title_slot: AnyElement = match renaming {
            Some(input) => {
                let esc_input = input.clone();
                let rename_sel = format!("bot-panel-chat-rename-{}", session.0);
                div()
                    .id(SharedString::from(rename_sel.clone()))
                    .debug_selector(move || rename_sel.clone())
                    .flex_1()
                    .min_w_0()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(
                        move |this, e: &gpui::KeyDownEvent, window, cx| {
                            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                                let composing = esc_input.update(cx, |s, cx| {
                                    gpui::EntityInputHandler::marked_text_range(s, window, cx)
                                        .is_some()
                                });
                                if !composing {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    this.cancel_rename_bot_chat(cx);
                                    this.focus.focus(window, cx);
                                }
                            }
                        },
                    ))
                    .child(Input::new(&input).xsmall().appearance(false))
                    .into_any_element()
            }
            None => div()
                .min_w_0()
                .truncate()
                .text_size(ui::TEXT_MD)
                .font_weight(if live_strong || waiting_workers > 0 {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(p.sidebar_foreground)
                .child(title.clone())
                .into_any_element(),
        };
        div()
            .id(id.clone())
            .debug_selector(move || id.to_string())
            .group(group.clone())
            .role(gpui::Role::Button)
            .tab_index(0)
            .focus_visible(|d| d.border_1().border_color(p.ring))
            .aria_label(title.clone())
            .when(foldable, |d| d.aria_expanded(open))
            .relative()
            .w_full()
            .min_w_0()
            .flex()
            .items_start()
            .gap_1()
            .rounded(ui::RADIUS_SM)
            .py_1p5()
            .px_2()
            .cursor_pointer()
            .when(active, |d| d.bg(p.sidebar_accent))
            .hover(|d| d.bg(p.sidebar_accent))
            .on_click(cx.listener(move |this, _, _, cx| {
                if home {
                    this.open_bot_session_on(&open_host, &open_id, session, cx);
                } else {
                    this.open_bot_chat_archive(&open_host, open_id.clone(), session, cx);
                }
            }))
            .context_menu(move |m, _, _| menu(m))
            .child(
                div()
                    .relative()
                    .h(px(20.))
                    .w(px(16.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .when(open, gpui::Styled::invisible)
                            .when(foldable, |d| {
                                d.group_hover(group.clone(), gpui::Styled::invisible)
                            })
                            .child(chat_origin_icon(
                                home,
                                s.link_id.as_deref(),
                                p.muted_foreground,
                            )),
                    )
                    .when(!open, |d| {
                        d.when_some(status_dot, |d, dot| {
                            d.child(
                                div()
                                    .absolute()
                                    .bottom(px(0.))
                                    .left(px(-1.))
                                    .size(px(10.))
                                    .rounded_full()
                                    .bg(p.sidebar)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(foldable, |d| {
                                        d.group_hover(group.clone(), gpui::Styled::invisible)
                                    })
                                    .child(dot),
                            )
                        })
                    })
                    .when(foldable, |d| {
                        d.child(
                            div()
                                .id(SharedString::from(format!(
                                    "bot-panel-chat-fold-{}",
                                    session.0
                                )))
                                .debug_selector(move || {
                                    format!("bot-panel-chat-fold-{}", session.0)
                                })
                                .role(gpui::Role::Button)
                                .aria_expanded(open)
                                .aria_label(if open {
                                    text::BP_FOLD.format(&[("name", title)])
                                } else {
                                    text::BP_UNFOLD.format(&[("name", title)])
                                })
                                .absolute()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(ui::RADIUS_XS)
                                .hover(|d| d.bg(p.sidebar_accent.opacity(0.7)))
                                .when(!open, |d| {
                                    d.invisible()
                                        .group_hover(group.clone(), gpui::Styled::visible)
                                })
                                .child(
                                    Icon::new(if open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(px(14.))
                                    .text_color(p.muted_foreground),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let key = (fold_host.clone(), session);
                                    if !this.bot_ui.panel.chat_folded.remove(&key) {
                                        this.bot_ui.panel.chat_folded.insert(key);
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(title_slot)
                            .when(is_new && !is_renaming, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .rounded(ui::RADIUS_XS)
                                        .border_1()
                                        .border_color(p.input)
                                        .px_1()
                                        .text_size(ui::TEXT_3XS)
                                        .text_color(p.muted_foreground)
                                        .child(hm::CHAT_NEW_TAG.get()),
                                )
                            })
                            .when(!is_renaming, |d| {
                                d.child(div().flex_1()).child(
                                    div()
                                        .relative()
                                        .h(px(20.))
                                        .min_w(px(24.))
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .child(
                                            div()
                                                .text_size(ui::TEXT_2XS)
                                                .text_color(p.muted_foreground)
                                                .group_hover(group.clone(), gpui::Styled::invisible)
                                                .child(age),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "bot-panel-chat-more-wrap-{}-{}",
                                                    bot.host.as_key(),
                                                    session.0
                                                )))
                                                .absolute()
                                                .right_0()
                                                .invisible()
                                                .group_hover(group.clone(), gpui::Styled::visible)
                                                .on_mouse_down(
                                                    gpui::MouseButton::Left,
                                                    |_, _, cx| {
                                                        cx.stop_propagation();
                                                    },
                                                )
                                                .on_click(|_, _, cx| cx.stop_propagation())
                                                .child(
                                                    Button::new(SharedString::from(format!(
                                                        "bot-panel-chat-more-{}-{}",
                                                        bot.host.as_key(),
                                                        session.0
                                                    )))
                                                    .debug_selector(move || {
                                                        format!("bot-panel-chat-more-{}", session.0)
                                                    })
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Ellipsis)
                                                    .accessibility_label(text::BP_MORE.get())
                                                    .dropdown_menu(move |m, _, _| menu2(m)),
                                                ),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(div().flex_1().min_w_0().truncate().child(preview))
                            .children(live_text.map(|t| {
                                div()
                                    .flex_none()
                                    .when(live_strong, |d| d.text_color(p.sidebar_foreground))
                                    .child(t)
                            }))
                            .when(waiting_workers > 0, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_color(p.agent_question)
                                        .child(
                                            div().size(px(7.)).rounded_full().bg(p.agent_question),
                                        )
                                        .child(if compact {
                                            waiting_workers.to_string()
                                        } else {
                                            hm::CHAT_WAITING_COUNT
                                                .format(&[("n", &waiting_workers.to_string())])
                                        }),
                                )
                            })
                            .when(running > 0, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        // The working chat and each worker row spin for themselves.
                                        .child(ui::status::still_status_glyph(
                                            AgentState::Working,
                                            ui::status::Size::Sm,
                                            cx,
                                        ))
                                        .child(if compact {
                                            running.to_string()
                                        } else {
                                            text::BP_RUNNING_COUNT
                                                .format(&[("n", &running.to_string())])
                                        }),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Orca's `BotChatTreeWorkerRow`: the worker's state, its title and live elapsed / waiting
    /// / age meta; a click opens it.
    #[expect(clippy::too_many_arguments, reason = "worker row render inputs")]
    fn render_bot_chat_worker(
        &self,
        id_prefix: &str,
        host: &HostId,
        worker: krill_proto::SessionId,
        fallback_name: Option<String>,
        at_ms: u64,
        now: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use krill_proto::control::AgentState;
        let host = host.clone();
        let sidebar = self.sidebar.read(cx);
        let session = sidebar.session_on(&host, worker);
        let state = session.map_or(AgentState::Exited, |s| s.status.state);
        let is_waiting = matches!(state, AgentState::Waiting | AgentState::Blocked);
        let is_running = session.is_some_and(|s| !s.is_exited() && state == AgentState::Working);
        let title = session
            .and_then(|s| s.status.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or(fallback_name)
            .unwrap_or_else(|| format!("#{}", worker.0));
        let meta = if is_waiting {
            (text::HM_STATUS_NEEDS_YOU.get().to_owned(), true)
        } else if is_running {
            let started_secs = session
                .map(|s| s.status.since_unix_ns / 1_000_000_000)
                .filter(|&s| s > 0)
                .unwrap_or(at_ms / 1000);
            (
                super::chat::work_run::format_elapsed_secs(now.saturating_sub(started_secs)),
                false,
            )
        } else {
            (ui::format_short_time_ago_secs(at_ms / 1000, now), false)
        };
        let state_glyph: AnyElement = if is_waiting {
            div()
                .size(px(7.))
                .rounded_full()
                .bg(p.agent_question)
                .into_any_element()
        } else if let Some(s) = session {
            ui::status::status_glyph_for(&s.status, false, ui::status::Size::Sm, None, cx)
                .into_any_element()
        } else {
            ui::status::status_glyph(state, false, ui::status::Size::Sm, cx).into_any_element()
        };
        let id = SharedString::from(format!("{id_prefix}-{}", worker.0));
        div()
            .id(id.clone())
            .debug_selector(move || id.to_string())
            .role(gpui::Role::Button)
            .tab_index(0)
            .h(px(28.))
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .rounded(ui::RADIUS_SM)
            .px_2()
            .cursor_pointer()
            .hover(|d| d.bg(p.sidebar_accent))
            .child(
                div()
                    .w(px(16.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child(state_glyph),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.sidebar_foreground)
                    .child(title),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(ui::TEXT_2XS)
                    .text_color(if meta.1 {
                        p.agent_question
                    } else {
                        p.muted_foreground
                    })
                    .child(meta.0),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_session_on(host.clone(), worker, cx);
            }))
    }

    /// Opens an archived non-Home bot chat inside the right panel's read-only viewer without
    /// spawning tabs or new daemon sessions.
    pub(super) fn open_bot_chat_archive(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        session_id: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        let key = (host.clone(), session_id);
        self.bot_ui.panel.archived_chat_view = Some((host.clone(), bot_id, session_id));
        self.bot_ui.panel.archived_chat_error = None;
        let has_items = self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| !log.items.is_empty());
        if has_items {
            self.bot_ui.panel.archived_chat_loading = None;
            cx.notify();
            return;
        }
        let load_failed = krill_bots_ui::bots::i18n::ARCHIVE_LOAD_FAILED.get();
        let Some(call) = self.workflow_call_for_key(&key) else {
            // The host is out of reach: that is not the same as a chat with nothing in it.
            self.bot_ui.panel.archived_chat_loading = None;
            self.bot_ui.panel.archived_chat_error = Some((key, load_failed.to_owned()));
            cx.notify();
            return;
        };
        if self.bot_ui.panel.archived_chat_loading.as_ref() == Some(&key) {
            cx.notify();
            return;
        }
        self.bot_ui.panel.archived_chat_loading = Some(key.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_executor()
                .spawn(async move { super::chat::fetch_chat_tail(&call, session_id) })
                .await;
            this.update(cx, |this, cx| {
                if this.bot_ui.panel.archived_chat_loading.as_ref() == Some(&key) {
                    this.bot_ui.panel.archived_chat_loading = None;
                }
                match fetched {
                    Some(snapshot) => {
                        this.bot_ui.panel.archived_chat_error = None;
                        this.apply_chat_poll_for_host_with_state(
                            key.1,
                            key.0.clone(),
                            snapshot,
                            None,
                            krill_proto::control::AgentState::Unknown,
                            std::time::Instant::now(),
                        );
                    }
                    None => {
                        this.bot_ui.panel.archived_chat_error =
                            Some((key.clone(), load_failed.to_owned()));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_bot_chat_archive_viewer(
        &self,
        bot: &SidebarBot,
        session_id: krill_proto::SessionId,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let key = (bot.host.clone(), session_id);
        let summary = bot.sessions.iter().find(|s| s.session_id == session_id);
        let title: SharedString =
            summary.map_or_else(|| text::BP_CHATS.get().into(), |s| chat_title(bot, s));
        let loading = self.bot_ui.panel.archived_chat_loading.as_ref() == Some(&key);
        let load_error = self
            .bot_ui
            .panel
            .archived_chat_error
            .as_ref()
            .filter(|(k, _)| k == &key)
            .map(|(_, msg)| msg.clone());
        let items = self
            .chat
            .logs
            .get(&key)
            .map_or(&[][..], |l| l.items.as_slice());
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .pb_2()
            .border_b_1()
            .border_color(p.sidebar_border)
            .child(
                Button::new("bot-chat-archive-back")
                    .debug_selector(|| "bot-chat-archive-back".into())
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(gpui_kit_assets::IconName::ArrowLeft))
                    .accessibility_label(krill_bots_ui::bots::i18n::ARCHIVE_BACK_BTN.get())
                    .tooltip(krill_bots_ui::bots::i18n::ARCHIVE_BACK_BTN.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bot_ui.panel.archived_chat_view = None;
                        this.bot_ui.panel.archived_chat_loading = None;
                        this.bot_ui.panel.archived_chat_error = None;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.sidebar_foreground)
                    .child(title),
            )
            .child(
                div()
                    .debug_selector(|| "bot-chat-archive-badge".into())
                    .flex_none()
                    .px_1p5()
                    .py_0p5()
                    .rounded(ui::RADIUS_XS)
                    .bg(p.muted)
                    .text_size(ui::TEXT_2XS)
                    .text_color(p.muted_foreground)
                    .child(krill_bots_ui::bots::i18n::ARCHIVE_READ_ONLY_BADGE.get()),
            );

        let mut body = div()
            .id("bot-chat-archive-body")
            .debug_selector(|| "bot-chat-archive-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pt_2()
            .flex()
            .flex_col()
            .gap_2();

        if loading && items.is_empty() {
            body = body.child(
                div()
                    .px_2()
                    .py_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(krill_bots_ui::bots::i18n::ARCHIVE_LOADING.get()),
            );
        } else if let Some(err) = load_error
            && items.is_empty()
        {
            let (host, bot_id) = (bot.host.clone(), bot.id.clone());
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(ui::error_banner(p, err).flex_1().min_w(px(160.)))
                    .child(
                        ui::secondary("bot-chat-archive-retry", text::RETRY.get())
                            .debug_selector(|| "bot-chat-archive-retry".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_bot_chat_archive(&host, bot_id.clone(), session_id, cx);
                            })),
                    ),
            );
        } else if items.is_empty() {
            body = body.child(
                div()
                    .px_2()
                    .py_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(krill_bots_ui::bots::i18n::ARCHIVE_NO_MESSAGES.get()),
            );
        } else {
            for (idx, item) in items.iter().enumerate() {
                if let Some(kind) = super::chat::work_run::divider_kind(item) {
                    let label = super::chat::work_run::divider_label(item, kind);
                    body = body.child(
                        div()
                            .id(SharedString::from(format!(
                                "bot-chat-archive-divider-{idx}"
                            )))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .py_1()
                            .child(div().flex_1().h_px().bg(p.border))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::TEXT_2XS)
                                    .text_color(p.muted_foreground)
                                    .child(label),
                            )
                            .child(div().flex_1().h_px().bg(p.border)),
                    );
                    continue;
                }
                let Some(item) = super::chat::work_run::spoken_item(item) else {
                    continue;
                };
                let (reply, words) = match ActiveReplyTarget::split(item.text.trim()) {
                    Some((reply, words)) => (Some(reply), words),
                    None => (None, item.text.trim()),
                };
                let images = match item.kind {
                    krill_proto::agent_history::ChatItemKind::User => item
                        .file_path
                        .lines()
                        .filter(|path| !path.trim().is_empty())
                        .count(),
                    _ => 0,
                };
                if words.is_empty() && reply.is_none() && images == 0 {
                    continue;
                }
                let (role_label, bg) = match item.kind {
                    krill_proto::agent_history::ChatItemKind::User => (
                        krill_bots_ui::bots::i18n::ARCHIVE_YOU_LABEL.get(),
                        p.muted.opacity(0.65),
                    ),
                    krill_proto::agent_history::ChatItemKind::Assistant => {
                        (bot.name.as_str(), ui::transparent())
                    }
                    _ => continue,
                };
                body = body.child(
                    div()
                        .id(SharedString::from(format!("bot-chat-archive-msg-{idx}")))
                        .debug_selector(move || format!("bot-chat-archive-msg-{idx}"))
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .py_1p5()
                        .rounded(ui::RADIUS_SM)
                        .bg(bg)
                        .border_1()
                        .border_color(p.border.opacity(0.6))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(ui::TEXT_2XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.muted_foreground)
                                .child(role_label.to_owned()),
                        )
                        .children(reply.map(|r| render_reply_quote(&r, p)))
                        .children((!words.is_empty()).then(|| {
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(ui::TEXT_SM)
                                .text_color(p.sidebar_foreground)
                                .child({
                                    let shell = cx.weak_entity();
                                    let host = bot.host.clone();
                                    gpui_component::text::TextView::markdown(
                                        SharedString::from(format!(
                                            "bot-chat-archive-md-{}-{idx}",
                                            session_id.0
                                        )),
                                        words.to_owned(),
                                    )
                                    .scrollable(false)
                                    .selectable(true)
                                    .on_link_click(
                                        move |url, event, _, cx| {
                                            shell
                                                .update(cx, |this, cx| {
                                                    this.open_chat_markdown_link(
                                                        None,
                                                        host.clone(),
                                                        None,
                                                        url,
                                                        event,
                                                        cx,
                                                    );
                                                })
                                                .ok();
                                        },
                                    )
                                })
                        }))
                        .children((images > 0).then(|| {
                            let label = if images == 1 {
                                ctext::QUEUED_ATTACHMENT_ONE
                            } else {
                                ctext::QUEUED_ATTACHMENT_MANY
                            };
                            div()
                                .text_size(ui::TEXT_XS)
                                .text_color(p.muted_foreground)
                                .child(label.format(&[("n", &images.to_string())]))
                        })),
                );
            }
        }

        div()
            .id("bot-chat-archive-viewer")
            .debug_selector(|| "bot-chat-archive-viewer".into())
            .size_full()
            .px_2()
            .pt(px(10.))
            .pb_3()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }

    fn render_bot_chats(
        &self,
        bot: &SidebarBot,
        width: f32,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if let Some((ref ah, ref ab, sid)) = self.bot_ui.panel.archived_chat_view
            && *ah == bot.host
            && *ab == bot.id
        {
            return self.render_bot_chat_archive_viewer(bot, sid, p, cx);
        }
        let compact = width <= COMPACT_CHATS_WIDTH;
        let q = self.bot_ui.panel.chat_query.trim().to_lowercase();
        let search = self.bot_ui.panel.chat_search.as_ref().map(|(input, _)| {
            div().flex_1().min_w_0().child(
                Input::new(input).small().cleanable(true).prefix(
                    Icon::new(gpui_kit_assets::IconName::Search)
                        .size(px(14.))
                        .text_color(p.muted_foreground),
                ),
            )
        });
        // Single-chat-per-bot: side-chat creation button removed; past side chats stay accessible
        // as a read-only archive below.
        let toolbar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .px_0p5()
            .pb_2()
            .children(search);
        let now = super::bot_section::now_secs();
        let host = bot.host.clone();
        let orch = self.orch_snapshot_for(&host);
        let linked_workers = self
            .bot_ui
            .panel
            .view
            .as_ref()
            .filter(|v| v.read(cx).host() == &host)
            .map(|v| v.read(cx).chat_worker_links(&bot.id))
            .unwrap_or_default();
        let mut list = div()
            .id("bot-chats-list")
            .debug_selector(|| "bot-chats-list".into())
            .role(gpui::Role::List)
            .flex()
            .flex_col();
        let mut shown = 0;
        let mut matched_workers: Vec<(krill_proto::SessionId, u64, Option<String>)> = Vec::new();
        let mut rendered_workers: std::collections::HashSet<krill_proto::SessionId> =
            std::collections::HashSet::new();
        let visible_sessions: Vec<&BotSessionSummary> = bot
            .sessions
            .iter()
            .filter(|s| {
                !self
                    .bot_ui
                    .panel
                    .deleted_chats
                    .contains(&(host.clone(), s.session_id))
            })
            .collect();
        let older_cap = if self.bot_ui.panel.older_chats_limit == 0 {
            DEFAULT_OLDER_CHATS
        } else {
            self.bot_ui.panel.older_chats_limit
        };
        let mut older_rendered = 0usize;
        let mut older_total = 0usize;
        let mut archive_heading_drawn = false;
        let has_archive_chats = visible_sessions
            .iter()
            .any(|s| !super::bot_section::is_bot_home_session_record(bot, s.session_id));
        if !q.is_empty() {
            let has_chat_match = visible_sessions
                .iter()
                .any(|s| chat_title(bot, s).to_lowercase().contains(&q));
            if has_chat_match {
                list = list.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_size(ui::TEXT_2XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted_foreground)
                        .child(krill_bots_ui::bots::i18n::ARCHIVE_CHATS_HEADING.get()),
                );
                archive_heading_drawn = true;
            }
        }
        for s in visible_sessions {
            let title = chat_title(bot, s);
            let is_home = super::bot_section::is_bot_home_session_record(bot, s.session_id);
            let session = s.session_id;
            let state = self
                .sidebar
                .read(cx)
                .session_on(&host, session)
                .map(|x| x.status.state);
            let mut by_session: std::collections::HashMap<
                krill_proto::SessionId,
                (u64, Option<String>),
            > = std::collections::HashMap::new();
            let mut record = |worker: krill_proto::SessionId, at: u64, name: Option<String>| {
                by_session
                    .entry(worker)
                    .and_modify(|(prev_at, prev_name)| {
                        *prev_at = (*prev_at).max(at);
                        if prev_name.is_none() {
                            prev_name.clone_from(&name);
                        }
                    })
                    .or_insert((at, name));
            };
            if let Some(orch) = orch {
                for run in orch
                    .runs
                    .iter()
                    .filter(|r| r.coordinator_session_id == Some(session.0))
                {
                    for d in orch.dispatches.iter().filter(|d| d.run_id == run.id) {
                        let Some(wsid) = d.session_id.map(krill_proto::SessionId) else {
                            continue;
                        };
                        let at_ms = self
                            .sidebar
                            .read(cx)
                            .session_on(&host, wsid)
                            .map(|x| x.status.since_unix_ns / 1_000_000)
                            .filter(|&at| at > 0)
                            .unwrap_or_else(|| d.ended_at_ms.unwrap_or(d.started_at_ms));
                        let name =
                            (!d.worker_name.trim().is_empty()).then(|| d.worker_name.clone());
                        record(wsid, at_ms, name);
                    }
                }
            }
            for (chat, target, at) in &linked_workers {
                if *chat != session {
                    continue;
                }
                match target {
                    krill_bots_ui::bots::LinkedDispatchRef::Session(wsid) => {
                        record(*wsid, *at, None);
                    }
                    krill_bots_ui::bots::LinkedDispatchRef::Dispatch(disp_id) => {
                        if let Some(d) =
                            orch.and_then(|o| o.dispatches.iter().find(|d| d.id == *disp_id))
                            && let Some(wsid) = d.session_id.map(krill_proto::SessionId)
                        {
                            let at_ms = (*at).max(d.ended_at_ms.unwrap_or(d.started_at_ms));
                            let name =
                                (!d.worker_name.trim().is_empty()).then(|| d.worker_name.clone());
                            record(wsid, at_ms, name);
                        }
                    }
                }
            }
            let mut mine: Vec<(krill_proto::SessionId, u64, Option<String>)> = by_session
                .into_iter()
                .map(|(wsid, (at, name))| (wsid, at, name))
                .collect();
            mine.sort_by_key(|(wsid, at, _)| (std::cmp::Reverse(*at), std::cmp::Reverse(wsid.0)));
            if !q.is_empty() {
                for (wsid, at, name) in &mine {
                    let wtitle = self
                        .sidebar
                        .read(cx)
                        .session_on(&host, *wsid)
                        .and_then(|x| x.status.title.clone())
                        .or_else(|| name.clone())
                        .unwrap_or_else(|| format!("#{}", wsid.0));
                    if wtitle.to_lowercase().contains(&q)
                        && !matched_workers.iter().any(|(id, ..)| id == wsid)
                    {
                        matched_workers.push((*wsid, *at, name.clone()));
                    }
                }
                if !title.to_lowercase().contains(&q) {
                    continue;
                }
            } else if !is_home {
                older_total += 1;
                if older_rendered >= older_cap {
                    continue;
                }
                older_rendered += 1;
            }
            shown += 1;
            if !is_home && !archive_heading_drawn && has_archive_chats {
                archive_heading_drawn = true;
                list = list.child(
                    div()
                        .id("bot-chats-archive-heading")
                        .debug_selector(|| "bot-chats-archive-heading".into())
                        .px_2()
                        .pt_2()
                        .pb_1()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            div()
                                .text_size(ui::TEXT_2XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.muted_foreground)
                                .child(krill_bots_ui::bots::i18n::ARCHIVE_CHATS_HEADING.get()),
                        )
                        .child(
                            div()
                                .px_1()
                                .rounded(ui::RADIUS_XS)
                                .bg(p.muted)
                                .text_size(ui::TEXT_3XS)
                                .text_color(p.muted_foreground)
                                .child(krill_bots_ui::bots::i18n::ARCHIVE_READ_ONLY_BADGE.get()),
                        ),
                );
            }
            let running = mine
                .iter()
                .filter(|(w, ..)| {
                    self.sidebar
                        .read(cx)
                        .session_on(&host, *w)
                        .is_some_and(|x| {
                            !x.is_exited()
                                && matches!(
                                    x.status.state,
                                    krill_proto::control::AgentState::Working
                                )
                        })
                })
                .count();
            let waiting_workers = mine
                .iter()
                .filter(|(w, ..)| {
                    self.sidebar
                        .read(cx)
                        .session_on(&host, *w)
                        .is_some_and(|x| {
                            !x.is_exited()
                                && matches!(
                                    x.status.state,
                                    krill_proto::control::AgentState::Waiting
                                        | krill_proto::control::AgentState::Blocked
                                )
                        })
                })
                .count();
            let foldable = !mine.is_empty();
            let open = foldable
                && !self
                    .bot_ui
                    .panel
                    .chat_folded
                    .contains(&(host.clone(), session));
            list = list.child(self.render_bot_chat_row(
                bot,
                s,
                &title,
                state,
                waiting_workers,
                running,
                foldable,
                open,
                compact,
                now,
                p,
                cx,
            ));
            if open {
                let wcap = self
                    .bot_ui
                    .panel
                    .chat_worker_limits
                    .get(&(host.clone(), session))
                    .copied()
                    .unwrap_or(DEFAULT_CHAT_WORKERS);
                let total_workers = mine.len();
                let mut tree = div().mb_1().ml_6().flex().flex_col();
                for (worker, at, name) in mine.into_iter().take(wcap) {
                    rendered_workers.insert(worker);
                    tree = tree.child(self.render_bot_chat_worker(
                        "bot-chat-worker",
                        &host,
                        worker,
                        name,
                        at,
                        now,
                        p,
                        cx,
                    ));
                }
                if total_workers > wcap {
                    let rem = total_workers - wcap;
                    let key = (host.clone(), session);
                    tree = tree.child(
                        div()
                            .id(SharedString::from(format!(
                                "bot-chat-workers-more-{}",
                                session.0
                            )))
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .hover(|d| d.text_color(p.sidebar_foreground))
                            .child(hm::CHAT_SHOW_MORE_WORKERS.format(&[("n", &rem.to_string())]))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.bot_ui
                                    .panel
                                    .chat_worker_limits
                                    .insert(key.clone(), wcap + 10);
                                cx.notify();
                            })),
                    );
                } else if wcap > DEFAULT_CHAT_WORKERS && total_workers > DEFAULT_CHAT_WORKERS {
                    let key = (host.clone(), session);
                    tree = tree.child(
                        div()
                            .id(SharedString::from(format!(
                                "bot-chat-workers-less-{}",
                                session.0
                            )))
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .hover(|d| d.text_color(p.sidebar_foreground))
                            .child(hm::CHAT_SHOW_FEWER.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.bot_ui.panel.chat_worker_limits.remove(&key);
                                cx.notify();
                            })),
                    );
                }
                list = list.child(tree);
            }
        }
        if q.is_empty() && older_total > older_rendered {
            let rem = older_total - older_rendered;
            list = list.child(
                div()
                    .id("bot-chats-show-older")
                    .debug_selector(|| "bot-chats-show-older".into())
                    .px_2()
                    .py_1p5()
                    .cursor_pointer()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .hover(|d| d.text_color(p.sidebar_foreground))
                    .child(hm::CHAT_SHOW_OLDER.format(&[("n", &rem.to_string())]))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let base = if this.bot_ui.panel.older_chats_limit == 0 {
                            DEFAULT_OLDER_CHATS
                        } else {
                            this.bot_ui.panel.older_chats_limit
                        };
                        this.bot_ui.panel.older_chats_limit = base + 12;
                        cx.notify();
                    })),
            );
        } else if q.is_empty()
            && older_cap > DEFAULT_OLDER_CHATS
            && older_total > DEFAULT_OLDER_CHATS
        {
            list = list.child(
                div()
                    .id("bot-chats-show-fewer")
                    .px_2()
                    .py_1p5()
                    .cursor_pointer()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .hover(|d| d.text_color(p.sidebar_foreground))
                    .child(hm::CHAT_SHOW_FEWER.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bot_ui.panel.older_chats_limit = 0;
                        cx.notify();
                    })),
            );
        }
        if !q.is_empty() {
            matched_workers.retain(|(w, ..)| !rendered_workers.contains(w));
        }
        if !q.is_empty() && !matched_workers.is_empty() {
            shown += matched_workers.len();
            list = list.child(
                div()
                    .px_2()
                    .pt_2()
                    .pb_1()
                    .text_size(ui::TEXT_2XS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.muted_foreground)
                    .child(hm::CHAT_WORKERS_HEADING.get()),
            );
            for (worker, at, name) in matched_workers {
                list = list.child(self.render_bot_chat_worker(
                    "bot-chat-search-worker",
                    &host,
                    worker,
                    name,
                    at,
                    now,
                    p,
                    cx,
                ));
            }
        }
        if shown == 0 {
            list = list.child(
                div()
                    .px_1p5()
                    .py_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(if q.is_empty() {
                        krill_bots_ui::bots::i18n::ARCHIVE_EMPTY.get()
                    } else {
                        text::BP_NO_CHAT_MATCH.get()
                    }),
            );
        }
        div()
            .id("bot-chats")
            .debug_selector(|| "bot-chats".into())
            .size_full()
            .overflow_y_scroll()
            .px_2()
            .pt(px(10.))
            .pb_3()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(list)
    }

    /// Orca `#47339`: closes any open tabs for the chat and stops/removes the bot session.
    pub(super) fn delete_bot_chat_on(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        session_id: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        if self.bot_rpc_on(host).is_none() {
            // DESK-11: say why nothing happened.
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        }
        if self
            .bot_ui
            .renaming_chat
            .as_ref()
            .is_some_and(|(h, _, sid, _, _, _)| h == host && *sid == session_id)
        {
            self.bot_ui.renaming_chat = None;
        }
        self.bot_ui
            .panel
            .deleted_chats
            .insert((host.clone(), session_id));
        self.close_session_panes(host, session_id, super::close::Policy::Preserve, cx);
        self.run_bot_chat_action_on(
            host,
            BotRpcRequest::StopBotSession { bot_id, session_id },
            cx,
        );
        cx.notify();
    }

    fn ensure_bot_chat_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = krill_app_core::i18n::language();
        if let Some((input, _)) = &self.bot_ui.panel.chat_search {
            if self.bot_ui.panel.chat_search_lang != Some(lang) {
                input.update(cx, |s, cx| {
                    s.set_placeholder(text::BP_SEARCH_CHATS.get(), window, cx);
                });
                self.bot_ui.panel.chat_search_lang = Some(lang);
            }
            return;
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(text::BP_SEARCH_CHATS.get()));
        let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.bot_ui.panel.chat_query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        self.bot_ui.panel.chat_search = Some((input, sub));
        self.bot_ui.panel.chat_search_lang = Some(lang);
    }

    /// Stop, run again or take over: one krilld call, then the sidebar poll catches up.
    fn run_bot_chat_action_on(
        &mut self,
        host: &HostId,
        request: BotRpcRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            // DESK-11: Stop / Run again / Take over with the daemon away say so.
            self.set_error_notice(text::DAEMON_UNAVAILABLE.get());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        let launch_tab = self.layout.active();
        let launch_pane = self.layout.focused();
        let rollback_deleted = match &request {
            BotRpcRequest::StopBotSession { session_id, .. } => Some(*session_id),
            _ => None,
        };
        let restart_info = match &request {
            BotRpcRequest::RestartBotSession { bot_id, session_id } => {
                Some((bot_id.clone(), *session_id))
            }
            _ => None,
        };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &request) })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id: new_sid,
                        ..
                    }) if restart_info.is_some() => {
                        if let Some((_, Some(old_sid))) = restart_info {
                            this.rebind_bot_session_in_place_on(
                                &host_owned,
                                &bot_id,
                                old_sid,
                                new_sid,
                                cx,
                            );
                        } else {
                            let same_context = !this.has_blocking_overlay()
                                && this.dashboard.is_none()
                                && this.layout.active() == launch_tab
                                && this.layout.focused() == launch_pane;
                            if same_context {
                                this.open_bot_session_on(&host_owned, &bot_id, new_sid, cx);
                            }
                        }
                        this.set_notice_with_severity(
                            text::CHAT_SESSION_RESTARTED.get(),
                            super::notifications::NoticeSeverity::Info,
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        if let Some(sid) = rollback_deleted {
                            this.bot_ui
                                .panel
                                .deleted_chats
                                .remove(&(host_owned.clone(), sid));
                        }
                        this.set_error_notice(err);
                    }
                }
                cx.notify();
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod perf_tests {
    use super::*;

    #[test]
    fn perf_bench_same_bot_folder_calls() {
        let root = std::env::temp_dir().join(format!(
            "krill-perf-bot-folder-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut bot_dirs = Vec::new();
        let mut ws_dirs = Vec::new();
        for i in 0..10 {
            let bd = root.join("bots").join(format!("bot-{i}"));
            let wd = root.join("workspaces").join(format!("ws-{i}"));
            std::fs::create_dir_all(&bd).unwrap();
            std::fs::create_dir_all(&wd).unwrap();
            bot_dirs.push(bd);
            ws_dirs.push(wd);
        }
        let t0 = std::time::Instant::now();
        let mut hits = 0usize;
        for _ in 0..20 {
            for wd in &ws_dirs {
                for bd in &bot_dirs {
                    if same_bot_folder(bd, wd) {
                        hits += 1;
                    }
                }
            }
        }
        let elapsed = t0.elapsed();
        assert_eq!(hits, 0);
        eprintln!(
            "[BENCH] same_bot_folder x2000 (10 bots x 10 non-bot panes x 20 frames): {:.3} ms ({:.2} us/call)",
            elapsed.as_secs_f64() * 1000.0,
            elapsed.as_secs_f64() * 1_000_000.0 / 2000.0
        );
        std::fs::remove_dir_all(&root).ok();
    }
}
