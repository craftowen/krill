// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Orca's sidebar "Bots" section: a collapsible header with search and "+", one row per bot
//! (32 px avatar, name, age, activity line), its Home Chat and other live chats underneath,
//! a right-click menu, and the "Meet your AI teammate" card when there are no bots.
//! Also hosts the New bot and Bot templates dialogs, and opens a bot's Home Chat.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, Image, KeyDownEvent, MouseButton,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{IconName, Sizable as _};
use krill_app_core::hosts::{HostId, HostTarget};
use krill_app_core::i18n::catalog::bots as text;
use krill_app_core::ui;
use krill_bots_ui::bots::{SidebarBot, avatar, new_bot, templates};
use krill_proto::bots::{
    BotFolder, BotGroupSummary, BotId, BotRpcRequest, BotRpcResponse, BotTemplate,
};

use super::Shell;

mod chats;
mod folder_rows;
mod group_rows;
mod header;
mod rows;
#[cfg(test)]
#[cfg(unix)]
mod tests;

pub(in crate::shell) use rows::{render_attention_badge, render_remote_host_badge};

/// A right-click menu action on the Shell.
type ShellAction = Box<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;

/// Decoded `avatar.png` cache keyed by `(host, bot_id)`.
type BotAvatarCache = HashMap<(HostId, BotId), (u64, Option<Arc<Image>>)>;

/// A multi-bot group entry owned by a specific Krill host (`Local` or `Remote`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::shell) struct SidebarGroup {
    pub host: HostId,
    pub summary: BotGroupSummary,
}

impl Deref for SidebarGroup {
    type Target = BotGroupSummary;

    fn deref(&self) -> &Self::Target {
        &self.summary
    }
}

impl DerefMut for SidebarGroup {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.summary
    }
}

/// A persistent sidebar folder owned by a specific Krill host (`Local` or `Remote`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::shell) struct SidebarFolder {
    pub host: HostId,
    pub folder: BotFolder,
}

/// Optional bot/group to place inside a folder immediately upon creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FolderPendingMember {
    Bot(BotId),
    Group(String),
}

/// Per-host sidebar bots synchronization state (isolated retries, backoff, and capability cache).
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent host sync flags for in_flight, dirty, probed, groups_synced, and folders_synced"
)]
pub(super) struct HostBotsState {
    pub target: Option<HostTarget>,
    pub transport_epoch: u64,
    pub generation: u64,
    pub in_flight: bool,
    pub dirty: bool,
    pub probed: bool,
    /// True once a healthy daemon refresh has synced `groups` for this host (`S-13`).
    pub groups_synced: bool,
    /// True once a healthy daemon refresh has synced `folders` for this host.
    pub folders_synced: bool,
    /// Cached daemon version when it lacks `FEAT_BOTS`, plus timestamp of check.
    pub unsupported: Option<(String, std::time::Instant)>,
    pub consecutive_failures: u32,
    pub next_retry_at: Option<std::time::Instant>,
    pub snapshot: krill_bots_ui::bots::SidebarSnapshot,
    pub groups: Vec<BotGroupSummary>,
    pub folders: Vec<BotFolder>,
    pub last_error: Option<String>,
    pub retry_task: Option<Task<()>>,
}

#[cfg(test)]
pub(super) type ResumeBotSessionOverride = std::sync::Arc<
    dyn Fn(&HostId, krill_proto::SessionId) -> std::io::Result<krill_proto::SessionId>
        + Send
        + Sync,
>;

/// A dialog to build at the start of the next render (it needs the window).
#[derive(Debug, Clone)]
pub(super) enum BotDialogRequest {
    NewBot {
        template: Option<&'static BotTemplate>,
        purpose: Option<String>,
    },
    Templates,
}

/// Sidebar Bots section state that lives on the `Shell`.
#[derive(Default)]
pub(super) struct BotUi {
    pub collapsed: bool,
    /// Per-host fetched snapshots, backoff, and capability state.
    pub hosts: BTreeMap<HostId, HostBotsState>,
    /// Independent background poll task per host (no host cancels or starves another).
    pub host_tasks: HashMap<HostId, Task<()>>,
    /// Last observed list of connected non-suppressed remote hosts from `Sidebar`.
    pub last_observed_remotes: Vec<HostId>,
    /// Safety timer so an unreachable remote host never keeps `loaded == false` forever.
    pub loaded_fallback_task: Option<Task<()>>,
    /// Virtualized collapsed preview scroll offset (`BotCollapsedPreview` / `#47622`).
    pub preview_offset: usize,
    /// `Some` while the search field is open.
    pub search: Option<(Entity<InputState>, Subscription)>,
    /// Locale active when the search input was built, so language switches refresh its placeholder.
    pub search_lang: Option<krill_app_core::i18n::Language>,
    pub query: String,
    /// Session details are expanded by default (Orca parity); users can fold individual bots.
    pub folded_bots: HashSet<(HostId, BotId)>,
    /// Unseen Up Next suggestion counts per `(host, bot_id)` (`BotUpNextCount`).
    pub up_next_unseen: HashMap<(HostId, BotId), usize>,
    /// Snapshot key `(host, bot_id, paused)` for which unseen suggestion counts were requested.
    pub up_next_bots_key: Vec<(HostId, BotId, bool)>,
    /// Replaceable background fetch for `up_next_unseen` (cancels superseded requests).
    pub up_next_task: Option<Task<()>>,
    /// Generation counter guarding `up_next_unseen` async responses against stale writes.
    pub up_next_gen: u64,
    /// "Bot options" (sort and hide); read from settings on first use.
    pub view: Option<krill_bots_ui::bots::sidebar_view::BotSidebarView>,
    /// Chats whose workers the user explicitly folded (chats with workers start open).
    pub folded_chats: HashSet<(HostId, krill_proto::SessionId)>,
    /// "Show more" steps taken per chat.
    pub chat_steps: HashMap<(HostId, krill_proto::SessionId), usize>,
    /// The bot row being renamed in place.
    pub renaming: Option<(HostId, BotId, Entity<InputState>, Subscription)>,
    /// The group row being renamed in place.
    pub renaming_group: Option<(HostId, String, Entity<InputState>, Subscription)>,
    /// The folder row being renamed in place.
    pub renaming_folder: Option<(HostId, String, Entity<InputState>, Subscription)>,
    /// The non-home bot chat row being renamed in place (`in_panel` distinguishes the right
    /// bot panel from the left sidebar so only the originating view draws the inline input).
    pub renaming_chat: Option<(
        HostId,
        BotId,
        krill_proto::SessionId,
        Entity<InputState>,
        Subscription,
        bool,
    )>,
    /// Follow-up sidebar refresh tasks scheduled after `RegenerateBotChatTitle` so async
    /// CLI-generated titles appear promptly without waiting for the background poll interval.
    pub title_refresh_tasks: HashMap<(HostId, krill_proto::SessionId), Task<()>>,
    /// Decoded `avatar.png` per `(host, bot)` and the config time it belongs to (`None`: unreadable,
    /// so the poll doesn't fetch it again until the bot changes).
    pub avatars: BotAvatarCache,
    /// The bot list has arrived at least once (no "Meet your AI teammate" flash before it).
    pub loaded: bool,
    /// Bots whose Home Chat is being started, so a double click starts one, not two.
    pub opening: HashSet<(HostId, BotId)>,
    /// New bot came from the templates gallery: closing it goes back there, like Orca.
    pub back_to_templates: bool,
    pub pending: Option<BotDialogRequest>,
    pub new_bot: Option<(Entity<new_bot::NewBot>, Subscription)>,
    pub templates: Option<(Entity<templates::Templates>, Subscription)>,
    pub group_dialog: Option<(
        Entity<krill_bots_ui::bots::BotGroupMembersDialog>,
        Subscription,
    )>,
    /// Which host the currently open New/Manage group dialog targets.
    pub group_dialog_host: Option<HostId>,
    /// Bot waiting for "Delete bot" confirmation.
    pub delete: Option<SidebarBot>,
    /// Group waiting for "Delete group" confirmation.
    pub delete_group: Option<(HostId, krill_proto::bots::BotGroupChat)>,
    /// Folder waiting for "Delete folder" confirmation.
    pub delete_folder: Option<(HostId, BotFolder)>,
    /// Folder creation modal state: `(host, name_input, subscription, optional_pending_member)`.
    pub create_folder: Option<(
        HostId,
        Entity<InputState>,
        Subscription,
        Option<FolderPendingMember>,
    )>,
    pub delete_focus: Option<FocusHandle>,
    /// Test hook for resuming a specific dormant secondary bot session (`S-02`).
    #[cfg(test)]
    pub resume_bot_session_override: Option<ResumeBotSessionOverride>,
    /// Focus handle captured when a bot dialog opens; `Some` doubles as "dialog was open".
    pub dialog_restore_focus: Option<FocusHandle>,
    pub spinners: ui::status::SpinnerSlots,
    /// Memoized `render_bots_section` derived facts & arrangement keyed by input fingerprint.
    section_cache: std::cell::RefCell<Option<(u64, std::sync::Arc<rows::BotsSectionComputed>)>>,
    #[cfg(test)]
    pub section_cache_computations: std::cell::Cell<usize>,
    /// The right sidebar of a bot page.
    pub panel: super::bot_panel::BotPanel,
    /// Full workspace Group Chat page state.
    pub group_chat: super::bot_group_chat::BotGroupUiState,
}

/// Resolved daemon transport target for a host, distinguishing an offline remote host from a
/// local host whose target is `None` (default local socket).
#[derive(Debug, Clone)]
pub(super) enum ResolvedHostTarget {
    Offline,
    Local,
    Target(Box<krill_app_core::hosts::HostTarget>),
}

impl ResolvedHostTarget {
    pub(super) fn into_target(self) -> Option<krill_app_core::hosts::HostTarget> {
        match self {
            Self::Offline | Self::Local => None,
            Self::Target(target) => Some(*target),
        }
    }
}

/// Returns the bot's live Home Chat session (`CHAT-1`): delegates to [`SidebarBot::home_session`]
/// which enforces `s.live && s.link_id.is_none() && s.kind == BotSessionKind::Home` and excludes
/// group chat sessions.
pub(super) fn live_bot_home_session(
    bot: &SidebarBot,
) -> Option<&krill_proto::bots::BotSessionSummary> {
    bot.home_session()
}

/// Returns this bot's single Home Chat record for UI chrome (Home title, tab label,
/// Pin/Rename/Delete guards, Home banner, Home item notes). Prefers the live Home Chat
/// ([`live_bot_home_session`]) and falls back to the first dormant `BotSessionKind::Home` record
/// when none is live — strictly rejecting linked/group/chat/schedule/external sessions (`CHAT-1`)
/// and never misclassifying a secondary chat on older daemons (where `kind` defaults to `Home`).
pub(super) fn bot_home_session_record(
    bot: &SidebarBot,
) -> Option<&krill_proto::bots::BotSessionSummary> {
    bot.home_session().or_else(|| {
        bot.sessions
            .iter()
            .find(|s| krill_bots_ui::bots::rpc::is_home_chat_session(s))
    })
}

/// Convenience predicate checking whether `session_id` is this bot's Home Chat record (`CHAT-1`).
pub(super) fn is_bot_home_session_record(
    bot: &SidebarBot,
    session_id: krill_proto::SessionId,
) -> bool {
    bot_home_session_record(bot).is_some_and(|h| h.session_id == session_id)
}

impl Shell {
    /// Bot RPC to the host bots run on (the launch host).
    pub(super) fn bot_rpc(&self) -> Option<krill_bots_ui::bots::BotRpcCall> {
        self.bot_rpc_on(&self.launch_host)
    }

    /// Resolves the daemon target for `host`, returning [`ResolvedHostTarget::Offline`] when a
    /// remote host is disconnected so callers never silently fall back to the local Mac daemon.
    pub(super) fn resolved_target_for_host(&self, host: &HostId) -> ResolvedHostTarget {
        match self.target_for_host(host) {
            Some(target) => ResolvedHostTarget::Target(Box::new(target)),
            None if host.is_local() => ResolvedHostTarget::Local,
            None => ResolvedHostTarget::Offline,
        }
    }

    pub(super) fn bot_rpc_on(&self, host: &HostId) -> Option<krill_bots_ui::bots::BotRpcCall> {
        #[cfg(test)]
        {
            if let Some(rpc) = self.bot_rpc_overrides.get(host) {
                return Some(rpc.clone());
            }
            if !host.is_local() && self.target_for_host(host).is_none() {
                return None;
            }
            self.bot_rpc_override.clone()
        }
        #[cfg(not(test))]
        {
            match self.resolved_target_for_host(host) {
                ResolvedHostTarget::Offline => None,
                resolved => Some(krill_bots_ui::bots::daemon_bot_rpc_for_host(
                    host,
                    resolved.into_target(),
                )),
            }
        }
    }

    pub(super) fn host_display_label(&self, host: &HostId, cx: &App) -> SharedString {
        match host {
            HostId::Local => text::HOST_LOCAL
                .mac_or(krill_app_core::i18n::catalog::other_os::HOST_LOCAL)
                .get()
                .into(),
            HostId::Remote(id) => self.remote_host_name(id, cx).into(),
        }
    }

    pub(super) fn bot_host_label(&self, cx: &App) -> SharedString {
        self.host_display_label(&self.launch_host, cx)
    }

    /// `<state>/bots/<slug>` for bots on `bot.host` (local only).
    pub(super) fn bot_folder_on(host: &HostId, bot: &SidebarBot) -> Option<std::path::PathBuf> {
        host.is_local()
            .then(krill_proto::daemon::state_dir)
            .flatten()
            .map(|state| state.join("bots").join(&bot.slug))
    }

    /// `<state>/bots/<slug>` for `bot` (local only).
    #[expect(
        clippy::unused_self,
        reason = "keeps consistent shell method call sites across submodules"
    )]
    pub(super) fn bot_folder(&self, bot: &SidebarBot) -> Option<std::path::PathBuf> {
        Self::bot_folder_on(&bot.host, bot)
    }

    /// Active projects registered on `host`, ready for bot linked-project pickers.
    pub(super) fn project_choices_on(
        &self,
        host: &HostId,
        cx: &App,
    ) -> Vec<krill_bots_ui::bots::ProjectChoice> {
        self.sidebar
            .read(cx)
            .projects_on(host)
            .into_iter()
            .map(|(path, name)| krill_bots_ui::bots::ProjectChoice {
                path: path.to_string_lossy().into_owned(),
                name,
            })
            .collect()
    }

    /// Computers New bot offers: this one and every connected remote host, launch host first.
    fn new_bot_hosts(&self, cx: &App) -> Vec<new_bot::HostChoice> {
        let mut hosts: Vec<new_bot::HostChoice> = self
            .execution_locations(cx)
            .into_iter()
            .filter_map(|(id, label)| {
                Some(new_bot::HostChoice {
                    rpc: self.bot_rpc_on(&id)?,
                    id,
                    label: label.into(),
                })
            })
            .collect();
        if let Some(at) = hosts.iter().position(|h| h.id == self.launch_host) {
            let current = hosts.remove(at);
            hosts.insert(0, current);
        } else if let Some(rpc) = self.bot_rpc() {
            // The launch host isn't connected right now; it stays the default all the same.
            hosts.insert(
                0,
                new_bot::HostChoice {
                    id: self.launch_host.clone(),
                    label: self.bot_host_label(cx),
                    rpc,
                },
            );
        }
        hosts
    }

    /// Opens New bot (optionally from a template) on the next render.
    pub(super) fn request_new_bot(
        &mut self,
        template: Option<&'static BotTemplate>,
        purpose: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.bot_ui.templates = None;
        self.bot_ui.back_to_templates = false;
        self.bot_ui.pending = Some(BotDialogRequest::NewBot { template, purpose });
        cx.notify();
    }

    pub(super) fn request_bot_templates(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.new_bot = None;
        self.bot_ui.pending = Some(BotDialogRequest::Templates);
        cx.notify();
    }

    /// Builds a requested dialog. Called at the start of `render`, where the window exists.
    pub(super) fn open_pending_bot_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_bot_sidebar_ephemeral(window, cx);
        let Some(request) = self.bot_ui.pending.take() else {
            return;
        };
        match request {
            BotDialogRequest::NewBot { template, purpose } => {
                let hosts = self.new_bot_hosts(cx);
                if hosts.is_empty() {
                    // DESK-11: New bot (and a template's Use) with no daemon to make it on says
                    // so instead of doing nothing.
                    self.bot_ui.back_to_templates = false;
                    self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
                    cx.notify();
                    return;
                }
                // Dialogs open over the workspace like Orca's; the Bots modal makes room.
                self.close_settings(Some(window), cx);
                let taken: Vec<String> = self.sidebar_bots.iter().map(|b| b.name.clone()).collect();
                let projects_by_host: std::collections::HashMap<
                    HostId,
                    Vec<krill_bots_ui::bots::ProjectChoice>,
                > = hosts
                    .iter()
                    .map(|h| (h.id.clone(), self.project_choices_on(&h.id, cx)))
                    .collect();
                let dialog = cx.new(|cx| {
                    let mut d = new_bot::NewBot::new(hosts, taken, template, window, cx);
                    d.set_projects_by_host(projects_by_host, cx);
                    if let Some(purpose) = purpose {
                        d.set_purpose(purpose, window, cx);
                    }
                    d
                });
                let sub = cx.subscribe_in(&dialog, window, move |this, _, ev, window, cx| {
                    this.on_new_bot_event(ev, window, cx);
                });
                dialog.update(cx, |d, cx| d.focus_name(window, cx));
                self.bot_ui.new_bot = Some((dialog, sub));
            }
            BotDialogRequest::Templates => {
                // Templates are static built-in metadata and do not require the launch host RPC.
                self.close_settings(Some(window), cx);
                let dialog = cx.new(|cx| templates::Templates::new(window, cx));
                let sub = cx.subscribe_in(&dialog, window, |this, _, ev, _, cx| match ev {
                    templates::Event::Use(t) => {
                        this.request_new_bot(Some(*t), None, cx);
                        this.bot_ui.back_to_templates = true;
                    }
                    templates::Event::Blank(purpose) => {
                        this.request_new_bot(None, purpose.clone(), cx);
                        this.bot_ui.back_to_templates = true;
                    }
                    templates::Event::Close => {
                        this.bot_ui.templates = None;
                        cx.notify();
                    }
                });
                self.bot_ui.templates = Some((dialog, sub));
            }
        }
        Self::defer_notify(cx);
        cx.notify();
    }

    pub(super) fn on_new_bot_event(
        &mut self,
        ev: &new_bot::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            new_bot::Event::Close => {
                self.bot_ui.new_bot = None;
                if std::mem::take(&mut self.bot_ui.back_to_templates) {
                    self.request_bot_templates(cx);
                }
                cx.notify();
            }
            new_bot::Event::BrowseTemplates => self.request_bot_templates(cx),
            new_bot::Event::OpenImport => {
                self.bot_ui.new_bot = None;
                self.bot_ui.back_to_templates = false;
                self.open_bots_screen(BotsScreen::Import, Some(window), cx);
            }
            new_bot::Event::UpdateHost => {
                self.bot_ui.new_bot = None;
                self.bot_ui.back_to_templates = false;
                self.open_settings(krill_app_core::settings::AdminTab::Machines, None, cx);
            }
            new_bot::Event::Created {
                bot,
                warning,
                host,
                kickoff,
            } => {
                self.bot_ui.new_bot = None;
                self.bot_ui.back_to_templates = false;
                if *host != self.launch_host {
                    self.set_launch_host(host.clone(), cx);
                }
                if let Some(err) = warning {
                    self.notice = Some(err.clone());
                }
                self.prepare_sidebar_for_bot(host, &bot.id, cx);
                self.insert_optimistic_bot(host, bot.as_ref());
                // Start SOUL.md onboarding only when the owner typed or edited the description;
                // blank or unmodified template creations open empty with kickoff=None.
                self.open_bot_home_on(host, bot.id.clone(), kickoff.clone(), cx);
                // S-05: If `start_bot_session_in_on` is already in flight, let its post-start
                // refresh update the sidebar so a competing pre-start fetch cannot wipe bindings.
                if !self
                    .bot_ui
                    .opening
                    .contains(&(host.clone(), bot.id.clone()))
                {
                    self.refresh_bots_for_host(host, true, cx);
                }
                cx.notify();
            }
        }
    }

    /// Expands the Bots section, clears active bot filter exclusion, and marks the right panel
    /// stale so a newly created or imported bot is immediately visible (`BOTS-2`).
    pub(super) fn prepare_sidebar_for_bot(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_scope == super::SidebarScope::Projects {
            self.sidebar_scope = super::SidebarScope::All;
        }
        self.bot_ui.collapsed = false;
        self.bot_ui
            .folded_bots
            .remove(&(host.clone(), bot_id.clone()));
        let mut view = self.bot_view(cx);
        if view.has_bot_filter() && !view.is_bot_selected(host.as_key(), bot_id.as_str()) {
            view.toggle_bot(host.as_key(), bot_id.as_str());
            self.set_bot_view(view, cx);
        }
        self.bot_ui.panel.shown = None;
        self.bot_ui.panel.settings = None;
        self.bot_ui.panel.pending_draft = None;
        self.bot_ui.panel.stale = true;
    }

    /// Optimistically inserts a newly created or imported [`BotConfig`] into both `sidebar_bots`
    /// and `bot_ui.hosts` so immediate `open_bot_home_on` / `start_bot_session_in_on` has full
    /// bot metadata, folder, and paused status before the async poll completes (`CHAT-3`/`BOTS-2`).
    pub(super) fn insert_optimistic_bot(
        &mut self,
        host: &HostId,
        bot: &krill_proto::bots::BotConfig,
    ) {
        let row = krill_bots_ui::bots::rpc::sidebar_snapshot_on(
            host,
            std::slice::from_ref(bot),
            &[],
            &[],
            &[],
        )
        .bots;
        let entry = self.bot_ui.hosts.entry(host.clone()).or_default();
        entry.probed = true;
        // S-05: Invalidate any older in-flight snapshot fetch started before this bot existed so
        // its stale result cannot overwrite the optimistic bot entry.
        entry.generation = entry.generation.wrapping_add(1);
        entry.in_flight = false;
        entry.dirty = false;
        self.bot_ui.host_tasks.remove(host);
        for r in row {
            if !entry.snapshot.bots.iter().any(|b| b.id == r.id) {
                entry.snapshot.bots.insert(0, r.clone());
            }
            if !self
                .sidebar_bots
                .iter()
                .any(|b| &b.host == host && b.id == r.id)
            {
                self.sidebar_bots.insert(0, r);
            }
        }
    }

    /// Opens a bot's Home Chat on `host`: focuses its live session, or starts one (with `kickoff`
    /// as the first turn, or as an editable composer draft when `as_draft` is `true`).
    pub(super) fn open_bot_home_with_options_on(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        kickoff: Option<String>,
        as_draft: bool,
        cx: &mut Context<Self>,
    ) {
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && b.id == bot_id);
        if let Some(live) = bot.and_then(live_bot_home_session).filter(|s| {
            let key = (host.clone(), s.session_id);
            let ready_structured =
                krill_bots_ui::bots::is_at_rest_bot_session(s, self.bot_chat_state(&key))
                    || krill_bots_ui::bots::is_structured_bot_session(
                        Some(s),
                        self.bot_chat_state(&key),
                    );
            ready_structured
                || self.session_agent_state(host, s.session_id, cx)
                    != krill_proto::control::AgentState::Exited
        }) {
            let session = live.session_id;
            if let Some(draft) = kickoff {
                self.bot_ui.panel.pending_draft = Some((host.clone(), bot_id.clone(), draft));
            }
            self.open_bot_session_on(host, &bot_id, session, cx);
            return;
        }
        // BOTS-2 / CHAT-1: Never attempt to start a paused bot when no live Home session exists.
        if bot.is_some_and(|b| b.paused) {
            let home_sid = bot.and_then(bot_home_session_record).map(|s| s.session_id);
            self.clear_pending_draft_for(host, &bot_id);
            self.notice = Some(text::OPEN_CHAT_PAUSED_TOOLTIP.get().to_owned());
            // DESK-6: the paused bot's page still opens, without starting a session: a tab
            // already holding its Home Chat comes forward (the right panel follows it), else
            // its Bots page opens, where Resume and settings live.
            let home_tab =
                home_sid.and_then(|sid| self.tab_pane_for_machine_session(host, sid, cx));
            if let Some((tab, pane)) = home_tab {
                self.change(true, cx, |l| {
                    l.activate(tab);
                    l.focus(pane);
                });
            } else {
                self.open_bot_on(host, Some(bot_id), None, cx);
            }
            cx.notify();
            return;
        }
        let existing_home_pane = self
            .find_open_bot_home_pane(host, &bot_id, bot, None, cx)
            .map(|(_, pane)| pane);
        if as_draft {
            if let Some(draft) = kickoff {
                self.bot_ui.panel.pending_draft = Some((host.clone(), bot_id.clone(), draft));
            }
            self.start_bot_session_in_on(host, bot_id, None, existing_home_pane, cx);
            return;
        }
        self.start_bot_session_in_on(host, bot_id, kickoff, existing_home_pane, cx);
    }

    /// Opens a bot's Home Chat on `host`: focuses its live session, or starts one (with `kickoff`
    /// as the first turn for a bot that was just made).
    pub(super) fn open_bot_home_on(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        kickoff: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.open_bot_home_with_options_on(host, bot_id, kickoff, false, cx);
    }

    fn clear_pending_draft_for(&mut self, host: &HostId, bot_id: &BotId) {
        if self
            .bot_ui
            .panel
            .pending_draft
            .as_ref()
            .is_some_and(|(h, id, _)| h == host && id == bot_id)
        {
            self.bot_ui.panel.pending_draft = None;
        }
    }

    /// Opens or resumes Home for a bot on `host`, filling `target_pane` in place when present.
    pub(super) fn start_bot_session_in_on(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        kickoff: Option<String>,
        target_pane: Option<krill_app_core::layout::PaneId>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.clear_pending_draft_for(host, &bot_id);
            if let Some(pane) = target_pane {
                self.clear_split_launcher_launching(pane);
            }
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && b.id == bot_id);
        // krilld won't start a paused bot; say so in the app's words (S-19: even with kickoff).
        if bot.is_some_and(|b| b.paused) {
            self.clear_pending_draft_for(host, &bot_id);
            if let Some(pane) = target_pane {
                self.clear_split_launcher_launching(pane);
            }
            self.notice = Some(text::OPEN_CHAT_PAUSED_TOOLTIP.get().to_owned());
            cx.notify();
            return;
        }
        let mut target_pane = target_pane;
        let redirect_to_existing_home = if kickoff.is_none()
            && let Some(pane) = target_pane.filter(|p| self.is_split_launcher(*p))
            && let Some((_, home_pane)) = self.find_open_bot_home_pane(host, &bot_id, bot, None, cx)
            && home_pane != pane
        {
            Some((pane, home_pane))
        } else {
            None
        };
        if let Some((pane, home_pane)) = redirect_to_existing_home {
            self.clear_split_launcher_launching(pane);
            self.detach_pane_preserving_session(pane, Some(home_pane), cx);
            target_pane = Some(home_pane);
        }
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && b.id == bot_id);
        if redirect_to_existing_home.is_some()
            && let Some(live) = bot.and_then(live_bot_home_session)
            && self.session_agent_state(host, live.session_id, cx)
                != krill_proto::control::AgentState::Exited
        {
            let sid = live.session_id;
            self.open_bot_session_on(host, &bot_id, sid, cx);
            return;
        }
        if kickoff.is_none()
            && let Some(pane) = target_pane.filter(|p| self.is_split_launcher(*p))
            && let Some(live) = bot.and_then(live_bot_home_session)
            && self.session_agent_state(host, live.session_id, cx)
                != krill_proto::control::AgentState::Exited
        {
            let sid = live.session_id;
            self.clear_split_launcher_launching(pane);
            self.open_bot_session_in_pane_on(host, &bot_id, sid, pane, None, cx);
            return;
        }
        let opening_key = (host.clone(), bot_id.clone());
        if !self.bot_ui.opening.insert(opening_key.clone()) {
            if let Some(pane) = target_pane {
                self.clear_split_launcher_launching(pane);
            }
            return;
        }
        let name = bot.map(|b| b.name.clone()).unwrap_or_default();
        let bot_agent_id = bot.map(|b| b.agent_id.clone()).unwrap_or_default();
        let host = host.clone();
        let bot_meta = bot.map(SidebarBot::session_meta);
        let bot_folder = bot.and_then(|b| Self::bot_folder_on(&host, b));
        let host_name: Option<String> = match &host {
            HostId::Local => Some(krill_bots_ui::bots::rpc::local_host_label().to_owned()),
            HostId::Remote(id) => {
                let label = self.remote_host_name(id, cx);
                (!label.trim().is_empty() && label != *id).then_some(label)
            }
        };
        cx.spawn(async move |this, cx| {
            let started = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked_with_capabilities_on(
                        &rpc,
                        &[
                            krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY,
                            krill_proto::bots::BOTS_STRUCTURED_CAPABILITY,
                        ],
                        &BotRpcRequest::StartBotSession {
                            bot_id,
                            cwd: None,
                            prompt: kickoff,
                        },
                        host_name.as_deref(),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.bot_ui.opening.remove(&opening_key);
                if let Some(pane) = target_pane {
                    this.clear_split_launcher_launching(pane);
                }
                match started {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    }) => {
                        // Show the new chat under the bot now; the poll fills in the rest.
                        let has_live_home = this
                            .sidebar_bots
                            .iter()
                            .find(|b| b.host == host && b.id == bot_id)
                            .and_then(live_bot_home_session)
                            .is_some_and(|s| {
                                this.session_agent_state(&host, s.session_id, cx)
                                    != krill_proto::control::AgentState::Exited
                            });
                        let (engine_mode, lifecycle) =
                            krill_bots_ui::bots::inferred_started_session_mode(&bot_agent_id, pid);
                        let new_summary = krill_proto::bots::BotSessionSummary {
                            session_id,
                            bot_id: bot_id.clone(),
                            link_id: None,
                            pid,
                            live: true,
                            working: false,
                            label: String::new(),
                            created_at_ms: now_secs().saturating_mul(1000),
                            kind: if has_live_home {
                                krill_proto::bots::BotSessionKind::Chat
                            } else {
                                krill_proto::bots::BotSessionKind::Home
                            },
                            last_error: None,
                            last_message: None,
                            last_activity_at_ms: 0,
                            engine_mode,
                            lifecycle,
                            active_agent_id: (!bot_agent_id.is_empty())
                                .then(|| bot_agent_id.clone()),
                            staged_agent_id: None,
                        };
                        if let Some(row) = this
                            .sidebar_bots
                            .iter_mut()
                            .find(|b| b.host == host && b.id == bot_id)
                        {
                            if let Some(existing) =
                                row.sessions.iter_mut().find(|s| s.session_id == session_id)
                            {
                                existing.live = true;
                                existing.pid = pid;
                                existing.engine_mode = engine_mode;
                                existing.lifecycle = lifecycle;
                                existing.last_error = None;
                            } else {
                                // krilld lists the Home Chat first, then newest.
                                let at = usize::from(has_live_home);
                                row.sessions.insert(at, new_summary.clone());
                            }
                        }
                        if let Some(entry) = this.bot_ui.hosts.get_mut(&host) {
                            if let Some(row) =
                                entry.snapshot.bots.iter_mut().find(|b| b.id == bot_id)
                            {
                                if let Some(existing) =
                                    row.sessions.iter_mut().find(|s| s.session_id == session_id)
                                {
                                    existing.live = true;
                                    existing.pid = pid;
                                    existing.engine_mode = engine_mode;
                                    existing.lifecycle = lifecycle;
                                    existing.last_error = None;
                                } else {
                                    let at = usize::from(has_live_home);
                                    row.sessions.insert(at, new_summary);
                                }
                            }
                            // S-05: Bump generation & clear stale in-flight flag so any fetch
                            // started before `StartBotSession` completed is discarded instead of
                            // wiping the newly registered session binding.
                            entry.generation = entry.generation.wrapping_add(1);
                            entry.in_flight = false;
                            entry.dirty = false;
                        }
                        this.bot_ui.host_tasks.remove(&host);
                        let resolved_meta = bot_meta.or_else(|| {
                            this.sidebar_bots
                                .iter()
                                .find(|b| b.host == host && b.id == bot_id)
                                .map(SidebarBot::session_meta)
                        });
                        if let Some(meta) = resolved_meta {
                            this.sidebar.update(cx, |sb, cx| {
                                sb.register_bot_session(host.clone(), session_id, meta, cx);
                            });
                        }
                        let resolved_pane = target_pane
                            .filter(|p| this.layout.pane_exists(*p))
                            .or_else(|| {
                                let cur_bot = this
                                    .sidebar_bots
                                    .iter()
                                    .find(|b| b.host == host && b.id == bot_id);
                                this.find_open_bot_home_pane(
                                    &host,
                                    &bot_id,
                                    cur_bot,
                                    Some(session_id),
                                    cx,
                                )
                                .map(|(_, p)| p)
                            });
                        if let Some(pane) = resolved_pane {
                            this.open_bot_session_in_pane_on(
                                &host, &bot_id, session_id, pane, bot_folder, cx,
                            );
                        } else {
                            this.open_bot_session_on_inner(&host, &bot_id, session_id, false, cx);
                        }
                        this.refresh_bots_for_host(&host, true, cx);
                    }
                    Ok(_) => {
                        tracing::warn!(
                            host = %opening_key.0,
                            bot_id = %opening_key.1,
                            "start bot session returned unexpected daemon response"
                        );
                        this.clear_pending_draft_for(&opening_key.0, &opening_key.1);
                        this.notice = Some(text::NB_CREATED_NOT_OPENED.format(&[("name", &name)]));
                    }
                    Err(err) => {
                        tracing::warn!(
                            host = %opening_key.0,
                            bot_id = %opening_key.1,
                            error = %err,
                            "start bot session failed"
                        );
                        this.clear_pending_draft_for(&opening_key.0, &opening_key.1);
                        this.notice = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Resumes a specific dormant/exited non-Home bot chat session in place (`S-02`) without
    /// calling `StartBotSession` (which would hijack Home or spawn an unrelated empty chat).
    pub(super) fn resume_bot_chat_session_in_pane_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        old_session: krill_proto::SessionId,
        pane: krill_app_core::layout::PaneId,
        cx: &mut Context<Self>,
    ) {
        use krill_proto::os::ffi::OsStrExt as _;
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
            .cloned();
        if bot.as_ref().is_some_and(|b| b.paused) {
            self.notice = Some(text::OPEN_CHAT_PAUSED_TOOLTIP.get().to_owned());
            cx.notify();
            return;
        }
        #[cfg(test)]
        let test_override = self.bot_ui.resume_bot_session_override.clone();
        let target_opt = match self.resolved_target_for_host(host) {
            ResolvedHostTarget::Offline => None,
            ResolvedHostTarget::Target(t) => Some(*t),
            ResolvedHostTarget::Local => krill_app_core::hosts::HostTarget::local_dev().ok(),
        };
        #[cfg(test)]
        let has_transport = test_override.is_some() || target_opt.is_some();
        #[cfg(not(test))]
        let has_transport = target_opt.is_some();
        if !has_transport {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        }
        let opening_key = (host.clone(), bot_id.clone());
        if !self.bot_ui.opening.insert(opening_key.clone()) {
            return;
        }
        let folder = bot
            .as_ref()
            .and_then(|b| Self::bot_folder_on(host, b))
            .or_else(|| {
                self.sidebar
                    .read(cx)
                    .folder_on(host, old_session)
                    .map(std::path::Path::to_path_buf)
            })
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let create = krill_proto::control::Create {
            account: None,
            program: krill_proto::control::Program::Login,
            cwd: folder.as_os_str().as_bytes().to_vec(),
            cols: krill_app_core::pane::SIZE.0,
            rows: krill_app_core::pane::SIZE.1,
        };
        let host_owned = host.clone();
        let bot_id_owned = bot_id.clone();
        cx.spawn(async move |this, cx| {
            #[cfg(test)]
            let host_for_bg = host_owned.clone();
            let resumed = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    if let Some(override_fn) = test_override {
                        return override_fn(&host_for_bg, old_session);
                    }
                    let Some(target) = target_opt else {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::NotConnected,
                            text::DAEMON_UNAVAILABLE.get(),
                        ));
                    };
                    krill_app_core::pane::resume_session_with_launch(
                        &target,
                        Some(old_session),
                        &create,
                    )
                    .map(|(new_sid, _)| new_sid)
                })
                .await;
            this.update(cx, |this, cx| {
                this.bot_ui.opening.remove(&opening_key);
                match resumed {
                    Ok(new_sid) => {
                        if new_sid != old_session {
                            this.sidebar.update(cx, |sidebar, cx| {
                                sidebar.rebind_bot_session(&host_owned, old_session, new_sid, cx);
                            });
                            this.rebind_bot_session_ui(&host_owned, old_session, new_sid);
                            if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned) {
                                entry.generation = entry.generation.wrapping_add(1);
                                entry.in_flight = false;
                                entry.dirty = false;
                            }
                            this.bot_ui.host_tasks.remove(&host_owned);
                            this.change_with_policy_and_hook(
                                true,
                                super::close::Policy::Preserve,
                                cx,
                                |l| l.rebind_session(&host_owned, old_session, new_sid),
                                |this, rebound_panes| {
                                    this.rebind_chat_session(
                                        &host_owned,
                                        old_session,
                                        new_sid,
                                        &rebound_panes,
                                    );
                                },
                            );
                            this.on_chat_session_rebound(&host_owned, old_session, new_sid, cx);
                        } else if this.layout.pane_exists(pane) {
                            this.poll_session_chat(pane, new_sid, cx);
                        }
                        this.refresh_bots_for_host(&host_owned, true, cx);
                    }
                    Err(err) => {
                        tracing::warn!(
                            host = %host_owned,
                            bot_id = %bot_id_owned,
                            session = old_session.0,
                            error = %err,
                            "secondary bot chat resume failed"
                        );
                        this.notice = Some(
                            krill_app_core::i18n::catalog::bots::CHAT_RESUME_FAILED
                                .get()
                                .to_owned(),
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Replaces a launcher pane in place with a live bot chat session on `host`.
    fn open_bot_session_in_pane_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        session: krill_proto::SessionId,
        pane: krill_app_core::layout::PaneId,
        fallback_folder: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        use krill_proto::os::ffi::OsStrExt as _;
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
            .cloned();
        // CHAT-1: Opening an exited/dormant Home Chat resumes it cleanly through
        // `StartBotSession` (`DAEMON-10`) instead of attaching a cold dead pane or spawning a
        // bare `Program::Login` shell.
        let session_key = (host.clone(), session);
        if let Some(ref b) = bot
            && !b.paused
            && b.sessions.iter().any(|s| {
                s.session_id == session
                    && !krill_bots_ui::bots::is_ready_bot_session(
                        s,
                        self.bot_chat_state(&session_key),
                    )
                    && s.link_id.is_none()
                    && s.kind == krill_proto::bots::BotSessionKind::Home
            })
        {
            self.start_bot_session_in_on(host, bot_id.clone(), None, Some(pane), cx);
            return;
        }
        if let Some(meta) = bot.as_ref().map(SidebarBot::session_meta) {
            self.sidebar.update(cx, |sb, cx| {
                sb.register_bot_session(host.clone(), session, meta, cx);
            });
        }
        let folder = bot
            .as_ref()
            .and_then(|b| Self::bot_folder_on(host, b))
            .or(fallback_folder)
            .or_else(|| {
                self.sidebar
                    .read(cx)
                    .folder_on(host, session)
                    .map(std::path::Path::to_path_buf)
            });
        let prev_host = self.layout.host(pane).clone();
        let prev_session = self.layout.session(pane);
        let same_host =
            prev_host == *host || self.sidebar.read(cx).same_machine_host(&prev_host, host);
        // S-02: Only migrate transcript + bot UI session state when replacing the same bot's
        // Home session lineage (never graft an unrelated secondary chat's transcript onto a fresh
        // or different session). When split panes share `(host, old_sid)`, batch-rebind all of
        // them via `Layout::rebind_session` so no sibling split pane is stranded on `old_sid`.
        let replacing_old_sid = prev_session.filter(|&old_sid| {
            same_host
                && self.is_replaceable_bot_home_session(
                    host,
                    bot_id,
                    bot.as_ref(),
                    old_sid,
                    session,
                    cx,
                )
        });
        let is_home_target = bot
            .as_ref()
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == session))
            .is_none_or(krill_bots_ui::bots::rpc::is_home_chat_session);
        if is_home_target
            && replacing_old_sid.is_none()
            && let Some((_, existing_pane)) = self.tab_pane_for_machine_session(host, session, cx)
            && existing_pane != pane
        {
            self.detach_pane_preserving_session(pane, Some(existing_pane), cx);
            self.set_pane_chat_view(existing_pane, true, cx);
            self.files.refocus = true;
            return;
        }
        if let Some(old_sid) = replacing_old_sid {
            self.sidebar.update(cx, |sb, cx| {
                sb.rebind_bot_session(host, old_sid, session, cx);
                if prev_host != *host {
                    sb.rebind_bot_session(&prev_host, old_sid, session, cx);
                }
            });
            self.rebind_bot_session_ui(host, old_sid, session);
            self.gone_sessions.remove(&(host.clone(), old_sid));
            self.gone_sessions.remove(&(host.clone(), session));
            self.workspace_closing.remove(&(host.clone(), old_sid));
        } else if prev_session.is_some_and(|old| old != session || prev_host != *host) {
            self.live.remove(&pane);
            self.creations.remove(&pane);
        }
        self.split_launchers.remove(&pane);
        self.workspace_closing.remove(&(host.clone(), session));
        let mut chat_panes = vec![pane];
        self.change_with_policy_and_hook(
            true,
            super::close::Policy::Preserve,
            cx,
            |l| {
                let mut rebound = if let Some(old_sid) = replacing_old_sid {
                    let mut panes = l.rebind_session(host, old_sid, session);
                    if prev_host != *host {
                        for p in l.rebind_session(&prev_host, old_sid, session) {
                            l.set_host(p, host.clone());
                            if !panes.contains(&p) {
                                panes.push(p);
                            }
                        }
                    }
                    panes
                } else {
                    Vec::new()
                };
                if let Some(tab) = l.tab_of_pane(pane) {
                    l.activate(tab);
                }
                l.focus(pane);
                l.set_host(pane, host.clone());
                l.set_session(pane, session);
                l.set_chat_view(pane, true);
                l.set_bot_pane(pane, true);
                if replacing_old_sid.is_some() && !rebound.contains(&pane) {
                    rebound.push(pane);
                }
                for &p in &rebound {
                    l.set_chat_view(p, true);
                    l.set_bot_pane(p, true);
                }
                if let Some(folder) = folder {
                    let launch = krill_proto::control::Create {
                        account: None,
                        program: krill_proto::control::Program::Login,
                        cwd: folder.as_os_str().as_bytes().to_vec(),
                        cols: krill_app_core::pane::SIZE.0,
                        rows: krill_app_core::pane::SIZE.1,
                    };
                    l.set_launch(pane, launch.clone());
                    for &p in &rebound {
                        if p != pane {
                            l.set_launch(p, launch.clone());
                        }
                    }
                }
                rebound
            },
            |this, rebound| {
                if let Some(old_sid) = replacing_old_sid {
                    for &p in &rebound {
                        this.live.remove(&p);
                        this.creations.remove(&p);
                        this.split_launchers.remove(&p);
                        if !chat_panes.contains(&p) {
                            chat_panes.push(p);
                        }
                    }
                    this.rebind_chat_session(host, old_sid, session, &rebound);
                }
            },
        );
        if let Some(old_sid) = replacing_old_sid {
            self.on_chat_session_rebound(host, old_sid, session, cx);
        }
        for p in chat_panes {
            if self.layout.pane_exists(p) {
                self.set_pane_chat_view(p, true, cx);
            }
        }
        self.deduplicate_bot_home_panes(cx);
        self.files.refocus = true;
    }

    /// Detaches `pane` from `self.layout` without sending `Request::Close` to `krilld` or
    /// recording an entry in `closed_tabs`, optionally transferring focus to `focus_after`.
    pub(super) fn detach_pane_preserving_session(
        &mut self,
        pane: krill_app_core::layout::PaneId,
        focus_after: Option<krill_app_core::layout::PaneId>,
        cx: &mut Context<Self>,
    ) {
        if !self.layout.pane_exists(pane) {
            if let Some(target) = focus_after.filter(|p| self.layout.pane_exists(*p)) {
                self.change_with_policy_options(
                    true,
                    super::close::Policy::Preserve,
                    false,
                    cx,
                    |l| {
                        if let Some(tab_idx) = l.tab_of_pane(target) {
                            l.activate(tab_idx);
                        }
                        l.focus(target);
                    },
                );
            }
            return;
        }
        self.split_launchers.remove(&pane);
        self.live.remove(&pane);
        self.creations.remove(&pane);
        self.layout.set_zoomed_pane(None);
        self.close_with_policy_and_focus(
            super::close::Policy::Preserve,
            focus_after,
            false,
            cx,
            |l| {
                if let Some(tab_idx) = l.tab_of_pane(pane) {
                    l.activate(tab_idx);
                    l.focus(pane);
                    l.close_pane();
                }
            },
        );
    }

    /// Ensures each bot's Home Chat session is displayed in at most one pane across `self.layout`,
    /// auto-healing any duplicate Home tabs or splits persisted from earlier sessions without
    /// terminating the live daemon PTY.
    pub(super) fn deduplicate_bot_home_panes(&mut self, cx: &mut Context<Self>) {
        self.sync_open_bot_chat_composers(cx);
        if self.layout_loading || self.sidebar_bots.is_empty() {
            return;
        }
        let mut primaries: Vec<(
            HostId,
            krill_proto::SessionId,
            krill_app_core::layout::PaneId,
        )> = Vec::new();
        let mut duplicates: Vec<(
            krill_app_core::layout::PaneId,
            krill_app_core::layout::PaneId,
        )> = Vec::new();
        {
            let sb = self.sidebar.read(cx);
            for tab_idx in 0..self.layout.tabs().len() {
                for pane in self.layout.tab_panes(tab_idx) {
                    if self.is_split_launcher(pane)
                        || self.is_group_pane(pane)
                        || self.layout.file(pane).is_some()
                    {
                        continue;
                    }
                    let Some(sid) = self.layout.session(pane) else {
                        continue;
                    };
                    let pane_host = self.layout.host(pane);
                    let is_home = self.sidebar_bots.iter().any(|bot| {
                        (&bot.host == pane_host || sb.same_machine_host(&bot.host, pane_host))
                            && is_bot_home_session_record(bot, sid)
                    });
                    if !is_home {
                        continue;
                    }
                    if let Some((_, _, primary)) = primaries.iter().find(|(h, s, _)| {
                        *s == sid && (h == pane_host || sb.same_machine_host(h, pane_host))
                    }) {
                        duplicates.push((pane, *primary));
                    } else {
                        primaries.push((pane_host.clone(), sid, pane));
                    }
                }
            }
        }
        if duplicates.is_empty() {
            return;
        }
        let prev_focused = self.layout.focused();
        let redirect_focus = prev_focused.and_then(|fp| {
            duplicates
                .iter()
                .find_map(|(dup, primary)| (*dup == fp).then_some(*primary))
        });
        for &(dup, _) in &duplicates {
            self.split_launchers.remove(&dup);
            self.live.remove(&dup);
            self.creations.remove(&dup);
        }
        self.layout.set_zoomed_pane(None);
        self.close_with_policy_and_focus(
            super::close::Policy::Preserve,
            redirect_focus,
            false,
            cx,
            |l| {
                for &(dup, _) in &duplicates {
                    if let Some(tab_idx) = l.tab_of_pane(dup) {
                        l.activate(tab_idx);
                        l.focus(dup);
                        l.close_pane();
                    }
                }
            },
        );
    }

    /// Closes legacy persisted secondary bot chat panes (`BotSessionKind::Chat`,
    /// `link_id.is_none()`) from the local layout **once** for restored panes tracked in
    /// `restored_chat_panes_awaiting_bot_probe`, without calling any daemon delete/kill RPC.
    ///
    /// Safety guards (Must-Fix #1 & #2):
    /// - Only inspects panes present in `restored_chat_panes_awaiting_bot_probe` (newly opened
    ///   secondary/remote chats and approval chats are never touched on later sidebar polls).
    /// - Consumes each inspected restored pane once so it is never re-closed on future updates.
    /// - Never closes a pane that is working, awaiting approval/question (`pending_prompt` or
    ///   `Waiting`/`Blocked`), has an unsent draft, has staged attachments, or has queued/pending
    ///   outgoing messages or paste queue entries.
    /// - Daemon sessions and transcripts stay intact for the read-only archive drawer.
    /// - Group chats, project/worktree tabs, linked sessions, and regular terminals are untouched.
    pub(super) fn close_persisted_secondary_bot_chat_panes(&mut self, cx: &mut Context<Self>) {
        if self.layout_loading
            || self.sidebar_bots.is_empty()
            || self.restored_chat_panes_awaiting_bot_probe.is_empty()
        {
            return;
        }
        let candidates: Vec<krill_app_core::layout::PaneId> = self
            .restored_chat_panes_awaiting_bot_probe
            .iter()
            .copied()
            .collect();
        let mut secondary: Vec<(krill_app_core::layout::PaneId, HostId, BotId)> = Vec::new();
        let mut consumed: Vec<krill_app_core::layout::PaneId> = Vec::new();
        {
            let sb = self.sidebar.read(cx);
            for pane in candidates {
                if !self.layout.pane_exists(pane) {
                    consumed.push(pane);
                    continue;
                }
                if self.is_split_launcher(pane)
                    || self.is_group_pane(pane)
                    || self.layout.file(pane).is_some()
                {
                    consumed.push(pane);
                    continue;
                }
                let Some(sid) = self.layout.session(pane) else {
                    consumed.push(pane);
                    continue;
                };
                let pane_host = self.layout.host(pane);
                let host_ready = self.bot_ui.loaded
                    || self.bot_ui.hosts.get(pane_host).is_some_and(|h| h.probed);
                let matched = self.sidebar_bots.iter().find_map(|bot| {
                    if &bot.host != pane_host && !sb.same_machine_host(&bot.host, pane_host) {
                        return None;
                    }
                    if is_bot_home_session_record(bot, sid) {
                        return Some((bot.host.clone(), bot.id.clone(), None));
                    }
                    bot.sessions
                        .iter()
                        .find(|s| s.session_id == sid)
                        .map(|s| (bot.host.clone(), bot.id.clone(), Some(s)))
                });
                let Some((bot_host, bot_id, Some(summary))) = matched else {
                    if host_ready {
                        consumed.push(pane);
                    }
                    continue;
                };
                // Consumed once resolved for this restored pane regardless of close vs keep.
                consumed.push(pane);
                if summary.kind != krill_proto::bots::BotSessionKind::Chat
                    || summary.link_id.is_some()
                {
                    continue;
                }
                let key = (pane_host.clone(), sid);
                let agent_state = sb.session_on(pane_host, sid).map(|x| x.status.state);
                let live_state = self.chat.bot_chat_states.get(&key);
                let is_working = summary.working
                    || live_state.is_some_and(|st| st.working)
                    || agent_state == Some(krill_proto::control::AgentState::Working);
                let is_waiting = live_state.is_some_and(|st| st.pending_prompt.is_some())
                    || matches!(
                        agent_state,
                        Some(
                            krill_proto::control::AgentState::Waiting
                                | krill_proto::control::AgentState::Blocked
                        )
                    );
                let has_draft = self
                    .chat
                    .inputs
                    .get(&key)
                    .is_some_and(|(inp, _)| !inp.read(cx).value().trim().is_empty());
                let has_attachments = self
                    .chat
                    .draft_attachments
                    .get(&key)
                    .is_some_and(|a| !a.is_empty());
                let has_queued = self
                    .chat
                    .logs
                    .get(&key)
                    .is_some_and(|l| !l.queued_prompts.is_empty())
                    || self
                        .chat
                        .pending_prompts
                        .get(&key)
                        .is_some_and(|p| !p.is_empty())
                    || self.paste_queue.has_pending_for(pane);
                if is_working || is_waiting || has_draft || has_attachments || has_queued {
                    continue;
                }
                secondary.push((pane, bot_host, bot_id));
            }
        }
        for pane in consumed {
            self.restored_chat_panes_awaiting_bot_probe.remove(&pane);
        }
        if secondary.is_empty() {
            return;
        }
        let prev_focused = self.layout.focused();
        let focused_owner = prev_focused.and_then(|fp| {
            secondary
                .iter()
                .find(|(pane, _, _)| *pane == fp)
                .map(|(_, h, id)| (h.clone(), id.clone()))
        });
        let (redirect_focus, open_home_after) = if let Some((bot_host, bot_id)) = focused_owner {
            let bot = self
                .sidebar_bots
                .iter()
                .find(|b| b.host == bot_host && b.id == bot_id);
            if let Some((_, home_pane)) =
                self.find_open_bot_home_pane(&bot_host, &bot_id, bot, None, cx)
                && !secondary.iter().any(|(p, _, _)| *p == home_pane)
            {
                (Some(home_pane), None)
            } else {
                (None, Some((bot_host, bot_id)))
            }
        } else {
            (None, None)
        };
        for (pane, _, _) in &secondary {
            self.split_launchers.remove(pane);
            self.live.remove(pane);
            self.creations.remove(pane);
        }
        self.layout.set_zoomed_pane(None);
        self.close_with_policy_and_focus(
            super::close::Policy::Preserve,
            redirect_focus,
            false,
            cx,
            |l| {
                for (pane, _, _) in &secondary {
                    if let Some(tab_idx) = l.tab_of_pane(*pane) {
                        l.activate(tab_idx);
                        l.focus(*pane);
                        l.close_pane();
                    }
                }
            },
        );
        if let Some((bot_host, bot_id)) = open_home_after {
            self.open_bot_home_on(&bot_host, bot_id, None, cx);
        }
    }

    /// Returns whether `old_sid` (`old_sid != new_sid`) belongs to `(host, bot_id)`'s Home Chat
    /// lineage (either still listed as a `Home` record or removed by `ResetBotChat`, never an
    /// explicit secondary `Chat` / linked / group / schedule session).
    fn is_replaceable_bot_home_session(
        &self,
        host: &HostId,
        bot_id: &BotId,
        bot: Option<&SidebarBot>,
        old_sid: krill_proto::SessionId,
        new_sid: krill_proto::SessionId,
        cx: &App,
    ) -> bool {
        if old_sid == new_sid {
            return false;
        }
        if bot
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == new_sid))
            .is_some_and(|s| !krill_bots_ui::bots::rpc::is_home_chat_session(s))
        {
            return false;
        }
        if let Some(summary) = bot
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == old_sid))
            .or_else(|| self.chat_bot_session_summary(&(host.clone(), old_sid)))
        {
            return &summary.bot_id == bot_id
                && krill_bots_ui::bots::rpc::is_home_chat_session(summary);
        }
        self.bound_bot_id_for_chat(&(host.clone(), old_sid), cx)
            .as_ref()
            == Some(bot_id)
    }

    /// Finds an open pane in `self.layout` currently displaying a Home lineage session for
    /// `(host, bot_id)`, preferring the currently focused pane when it matches.
    pub(super) fn find_open_bot_home_pane(
        &self,
        host: &HostId,
        bot_id: &BotId,
        bot: Option<&SidebarBot>,
        exclude_sid: Option<krill_proto::SessionId>,
        cx: &App,
    ) -> Option<(krill_proto::SessionId, krill_app_core::layout::PaneId)> {
        if let Some(record) = bot.and_then(bot_home_session_record)
            && exclude_sid != Some(record.session_id)
            && let Some((_, pane)) = self.tab_pane_for_machine_session(host, record.session_id, cx)
        {
            let chosen = self
                .layout
                .focused()
                .filter(|&fp| {
                    self.layout.session(fp) == Some(record.session_id)
                        && self
                            .sidebar
                            .read(cx)
                            .same_machine_host(self.layout.host(fp), host)
                })
                .unwrap_or(pane);
            return Some((record.session_id, chosen));
        }
        let sidebar = self.sidebar.read(cx);
        let matches_pane = |layout: &krill_app_core::layout::Layout,
                            p: krill_app_core::layout::PaneId| {
            if layout.file(p).is_some() || !sidebar.same_machine_host(layout.host(p), host) {
                return None;
            }
            let sid = layout.session(p)?;
            if exclude_sid == Some(sid) {
                return None;
            }
            if let Some(summary) = bot
                .and_then(|b| b.sessions.iter().find(|s| s.session_id == sid))
                .or_else(|| self.chat_bot_session_summary(&(host.clone(), sid)))
            {
                (&summary.bot_id == bot_id
                    && krill_bots_ui::bots::rpc::is_home_chat_session(summary))
                .then_some((sid, p))
            } else {
                (self
                    .bound_bot_id_for_chat(&(layout.host(p).clone(), sid), cx)
                    .as_ref()
                    == Some(bot_id))
                .then_some((sid, p))
            }
        };
        if let Some(fp) = self.layout.focused()
            && let Some(hit) = matches_pane(&self.layout, fp)
        {
            return Some(hit);
        }
        for i in 0..self.layout.tabs().len() {
            let mut layout = self.layout.clone();
            layout.activate(i);
            for p in layout.visible() {
                if let Some(hit) = matches_pane(&layout, p) {
                    return Some(hit);
                }
            }
        }
        None
    }

    /// Shows one of a bot's sessions as a chat tab, labelled with the bot's identity.
    #[cfg(all(test, unix))]
    pub(super) fn open_bot_session(
        &mut self,
        bot_id: &BotId,
        session: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        let host = self.launch_host.clone();
        self.open_bot_session_on(&host, bot_id, session, cx);
    }

    pub(super) fn open_bot_session_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        session: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        self.open_bot_session_on_inner(host, bot_id, session, true, cx);
    }

    /// Rebinds any open pane(s) displaying `(host, old_sid)` onto `new_sid` in-place for both
    /// Home and Side chats, preserving Chat/Terminal view mode and avoiding duplicate tabs.
    /// Falls back to `open_bot_session_on` when no pane currently displays `old_sid`.
    pub(super) fn rebind_bot_session_in_place_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        old_sid: krill_proto::SessionId,
        new_sid: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        if old_sid == new_sid {
            self.open_bot_session_on(host, bot_id, new_sid, cx);
            return;
        }
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
            .cloned();
        if let Some(meta) = bot.as_ref().map(SidebarBot::session_meta) {
            self.sidebar.update(cx, |sb, cx| {
                sb.register_bot_session(host.clone(), new_sid, meta, cx);
            });
        }
        let has_old_pane = self
            .tab_pane_for_machine_session(host, old_sid, cx)
            .is_some();
        if !has_old_pane {
            self.sidebar.update(cx, |sb, cx| {
                sb.rebind_bot_session(host, old_sid, new_sid, cx);
            });
            self.rebind_bot_session_ui(host, old_sid, new_sid);
            self.gone_sessions.remove(&(host.clone(), old_sid));
            self.gone_sessions.remove(&(host.clone(), new_sid));
            self.workspace_closing.remove(&(host.clone(), old_sid));
            self.workspace_closing.remove(&(host.clone(), new_sid));
            self.open_bot_session_on(host, bot_id, new_sid, cx);
            return;
        }
        self.sidebar.update(cx, |sb, cx| {
            sb.rebind_bot_session(host, old_sid, new_sid, cx);
        });
        self.rebind_bot_session_ui(host, old_sid, new_sid);
        self.gone_sessions.remove(&(host.clone(), old_sid));
        self.gone_sessions.remove(&(host.clone(), new_sid));
        self.workspace_closing.remove(&(host.clone(), old_sid));
        self.workspace_closing.remove(&(host.clone(), new_sid));
        self.change_with_policy_and_hook(
            true,
            super::close::Policy::Preserve,
            cx,
            |l| l.rebind_session(host, old_sid, new_sid),
            |this, rebound| {
                for &p in &rebound {
                    this.live.remove(&p);
                    this.creations.remove(&p);
                    this.split_launchers.remove(&p);
                }
                this.rebind_chat_session(host, old_sid, new_sid, &rebound);
            },
        );
        self.on_chat_session_rebound(host, old_sid, new_sid, cx);
        self.files.refocus = true;
    }

    /// Gracefully restarts a bot session (`RestartBotSession`, preserving chat via `--resume`)
    /// and rebinds any open panes in-place onto the replacement session.
    pub(super) fn restart_bot_session_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        session_id: Option<krill_proto::SessionId>,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let old_sid = session_id.or_else(|| {
            self.sidebar_bots
                .iter()
                .find(|b| &b.host == host && b.id == *bot_id)
                .and_then(|b| {
                    b.sessions
                        .iter()
                        .find(|s| s.live && krill_bots_ui::bots::rpc::is_home_chat_session(s))
                        .map(|s| s.session_id)
                })
        });
        let host_owned = host.clone();
        let req = krill_proto::bots::BotRpcRequest::RestartBotSession {
            bot_id: bot_id.clone(),
            session_id,
        };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &req) })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id: started_bot,
                        session_id: new_sid,
                        ..
                    }) => {
                        if let Some(prev_sid) = old_sid {
                            this.rebind_bot_session_in_place_on(
                                &host_owned,
                                &started_bot,
                                prev_sid,
                                new_sid,
                                cx,
                            );
                        } else {
                            this.open_bot_session_on(&host_owned, &started_bot, new_sid, cx);
                        }
                        this.notice = Some(text::CHAT_SESSION_RESTARTED.get().to_owned());
                    }
                    Ok(_) => {
                        this.notice = Some(krill_bots_ui::bots::rpc::unexpected_response_error());
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                cx.notify();
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Saves `requested_model` onto the bot via `UpdateBot` (Orca `keepSessionPicksOnBot`: both
    /// Home and Side chats share the bot's model override so the restarted PTY launches with it)
    /// and gracefully restarts the bot session (`RestartBotSession`, preserving chat via
    /// `--resume`), rebinding the pane in-place. Used by the Chat Composer Model Picker when
    /// `restart_required == true`.
    pub(super) fn apply_model_and_restart_bot_session(
        &mut self,
        key: &super::chat::ChatKey,
        requested_model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (host, old_sid) = key.clone();
        let Some(bot_id) = self
            .sidebar_bots
            .iter()
            .find_map(|b| {
                if b.host != host || b.paused {
                    return None;
                }
                b.sessions
                    .iter()
                    .any(|s| s.session_id == old_sid)
                    .then(|| b.id.clone())
            })
            .or_else(|| {
                let bid = self.bound_bot_id_for_chat(&(host.clone(), old_sid), cx)?;
                let paused = self
                    .sidebar_bots
                    .iter()
                    .find(|b| b.host == host && b.id == bid)
                    .is_some_and(|b| b.paused);
                (!paused).then_some(bid)
            })
        else {
            return;
        };
        let Some(rpc) = self.bot_rpc_on(&host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        self.chat.composer_popover.remove(key);
        if let Some(log) = self.chat.logs.get_mut(key) {
            log.meta.apply_error = None;
            log.meta.restart_required = false;
            log.meta.requested_model = None;
        }
        let host_owned = host.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some(model_id) = requested_model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let update = krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                            krill_proto::bots::UpdateBotParams {
                                bot_id: bot_id.clone(),
                                name: None,
                                description: None,
                                emoji: krill_proto::bots::FieldPatch::Unchanged,
                                avatar: krill_proto::bots::FieldPatch::Unchanged,
                                agent_id: None,
                                model: krill_proto::bots::FieldPatch::Set(model_id.to_owned()),
                                effort: krill_proto::bots::FieldPatch::Unchanged,
                                permission_mode: None,
                                workspace: krill_proto::bots::FieldPatch::Unchanged,
                                paused: None,
                                first_run_completed: None,
                                notifications: None,
                                schedules: None,
                                look_around: None,
                                memory_tidy: None,
                                mcp_tools: None,
                                can_orchestrate_bots: None,
                            },
                        ));
                        krill_bots_ui::bots::rpc::call_checked(&rpc, &update)?;
                    }
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &krill_proto::bots::BotRpcRequest::RestartBotSession {
                            bot_id,
                            session_id: Some(old_sid),
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(krill_proto::bots::BotRpcResponse::SessionStarted {
                        bot_id: started_bot,
                        session_id: new_sid,
                        ..
                    }) => {
                        this.rebind_bot_session_in_place_on(
                            &host_owned,
                            &started_bot,
                            old_sid,
                            new_sid,
                            cx,
                        );
                        this.notice = Some(text::CHAT_SESSION_RESTARTED.get().to_owned());
                    }
                    Ok(_) => {
                        this.notice = Some(krill_bots_ui::bots::rpc::unexpected_response_error());
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                cx.notify();
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    fn open_bot_session_on_inner(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        session: krill_proto::SessionId,
        allow_resume: bool,
        cx: &mut Context<Self>,
    ) {
        let bot = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
            .cloned();
        // CHAT-1: Opening an exited/dormant Home Chat resumes it cleanly through
        // `StartBotSession` (`DAEMON-10`) instead of attaching a cold dead pane or spawning a
        // bare `Program::Login` shell. Also catch live bare-shell PTYs whose agent has already
        // exited (`AgentState::Exited`) before the next bot snapshot poll clears `s.live`.
        let open_key = (host.clone(), session);
        if allow_resume
            && let Some(ref b) = bot
            && !b.paused
            && is_bot_home_session_record(b, session)
            && b.sessions.iter().any(|s| {
                let state_opt = self.bot_chat_state(&open_key);
                let is_structured_or_at_rest =
                    krill_bots_ui::bots::is_at_rest_bot_session(s, state_opt)
                        || krill_bots_ui::bots::is_structured_bot_session(Some(s), state_opt);
                s.session_id == session
                    && (!krill_bots_ui::bots::is_ready_bot_session(s, state_opt)
                        || (!is_structured_or_at_rest
                            && self.session_agent_state(host, session, cx)
                                == krill_proto::control::AgentState::Exited))
            })
        {
            let existing_pane = self
                .tab_pane_for_machine_session(host, session, cx)
                .map(|(_, pane)| pane)
                .or_else(|| {
                    self.find_open_bot_home_pane(host, bot_id, bot.as_ref(), Some(session), cx)
                        .map(|(_, pane)| pane)
                });
            self.start_bot_session_in_on(host, bot_id.clone(), None, existing_pane, cx);
            return;
        }
        let is_home_target = bot
            .as_ref()
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == session))
            .is_none_or(krill_bots_ui::bots::rpc::is_home_chat_session);
        if is_home_target
            && !self.layout_loading
            && self
                .tab_pane_for_machine_session(host, session, cx)
                .is_none()
            && let Some((_, target_pane)) =
                self.find_open_bot_home_pane(host, bot_id, bot.as_ref(), Some(session), cx)
        {
            let bot_folder = bot
                .as_ref()
                .and_then(|b| Self::bot_folder_on(host, b))
                .or_else(|| {
                    bot.as_ref()
                        .and_then(|b| b.workspace.as_deref())
                        .map(std::path::PathBuf::from)
                });
            self.open_bot_session_in_pane_on(host, bot_id, session, target_pane, bot_folder, cx);
            return;
        }
        if let Some(meta) = bot.as_ref().map(SidebarBot::session_meta) {
            self.sidebar.update(cx, |sb, cx| {
                sb.register_bot_session(host.clone(), session, meta, cx);
            });
        }
        let known_folder = self
            .sidebar
            .read(cx)
            .folder_on(host, session)
            .map(std::path::Path::to_path_buf);
        let bot_folder = bot
            .as_ref()
            .and_then(|b| Self::bot_folder_on(host, b))
            .or_else(|| {
                bot.as_ref()
                    .and_then(|b| b.workspace.as_deref())
                    .map(std::path::PathBuf::from)
            });
        let deferred = self.layout_loading;
        let fallback_folder = known_folder.is_none().then_some(bot_folder).flatten();
        self.open_session_on_inner(host.clone(), session, true, true, fallback_folder, cx);
        if !deferred {
            self.deduplicate_bot_home_panes(cx);
        }
    }

    pub(super) fn set_bot_paused_on(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        paused: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        // Optimistic, like the rest of the sidebar; the poll below corrects a refusal.
        if let Some(b) = self
            .sidebar_bots
            .iter_mut()
            .find(|b| b.host == host_owned && b.id == bot_id)
        {
            b.paused = paused;
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(&host_owned)
            && let Some(b) = entry.snapshot.bots.iter_mut().find(|b| b.id == bot_id)
        {
            b.paused = paused;
        }
        self.set_cached_bot_paused(&host_owned, &bot_id, paused);
        if !paused && self.notice.as_deref() == Some(text::OPEN_CHAT_PAUSED_TOOLTIP.get()) {
            self.notice = None;
        }
        cx.notify();
        let revert_id = bot_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &BotRpcRequest::UpdateBot(Box::new(krill_proto::bots::UpdateBotParams {
                            bot_id,
                            name: None,
                            description: None,
                            emoji: krill_proto::bots::FieldPatch::Unchanged,
                            avatar: krill_proto::bots::FieldPatch::Unchanged,
                            agent_id: None,
                            model: krill_proto::bots::FieldPatch::Unchanged,
                            effort: krill_proto::bots::FieldPatch::Unchanged,
                            permission_mode: None,
                            workspace: krill_proto::bots::FieldPatch::Unchanged,
                            paused: Some(paused),
                            first_run_completed: None,
                            notifications: None,
                            schedules: None,
                            look_around: None,
                            memory_tidy: None,
                            mcp_tools: None,
                            can_orchestrate_bots: None,
                        })),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(BotRpcResponse::Bot(updated)) => {
                        this.set_cached_bot_paused(&host_owned, &revert_id, updated.paused);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        // S-17: Roll back optimistic `paused` across sidebar_bots, host snapshot,
                        // and chat.cached_bots so a failed toggle never sticks stale UI state.
                        if let Some(b) = this
                            .sidebar_bots
                            .iter_mut()
                            .find(|b| b.host == host_owned && b.id == revert_id)
                        {
                            b.paused = !paused;
                        }
                        if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned)
                            && let Some(b) =
                                entry.snapshot.bots.iter_mut().find(|b| b.id == revert_id)
                        {
                            b.paused = !paused;
                        }
                        this.set_cached_bot_paused(&host_owned, &revert_id, !paused);
                        this.notice = Some(err);
                    }
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn close_panes_for_bot(
        &mut self,
        host: &HostId,
        sessions: &HashSet<krill_proto::SessionId>,
        cx: &mut Context<Self>,
    ) {
        if sessions.is_empty() {
            return;
        }
        let matching: Vec<krill_app_core::layout::PaneId> = self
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
                        .session(*p)
                        .is_some_and(|sid| sessions.contains(&sid))
            })
            .collect();
        if matching.is_empty() {
            return;
        }
        self.close_matching_panes(matching, cx);
    }

    pub(super) fn close_matching_panes(
        &mut self,
        matching: Vec<krill_app_core::layout::PaneId>,
        cx: &mut Context<Self>,
    ) {
        if matching.is_empty() {
            return;
        }
        self.close_with_policy_clearing_workspace(super::close::Policy::Preserve, false, cx, |l| {
            for pane in matching {
                if let Some(tab_idx) = l.tab_of_pane(pane) {
                    if l.tab_panes(tab_idx).len() <= 1 {
                        l.close_tab(tab_idx);
                    } else {
                        l.activate(tab_idx);
                        let tab_prior_focus = l.focused();
                        l.focus(pane);
                        l.close_pane();
                        if let Some(prev) = tab_prior_focus
                            && prev != pane
                            && l.tab_of_pane(prev) == Some(tab_idx)
                        {
                            l.focus(prev);
                        }
                    }
                }
            }
        });
    }

    /// Cleans up sidebar, cached panes, panel state, and open tabs for a bot that was just deleted
    /// (from either the sidebar confirmation modal or the Bots modal).
    pub(super) fn cleanup_deleted_bot_on(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        cx: &mut Context<Self>,
    ) {
        let mut sessions: HashSet<krill_proto::SessionId> = self
            .sidebar_bots
            .iter()
            .filter(|b| &b.host == host && &b.id == bot_id)
            .flat_map(|b| b.sessions.iter().map(|s| s.session_id))
            .collect();
        for ((h, sid), cached) in &self.chat.cached_bots {
            if h == host && &cached.id == bot_id {
                sessions.insert(*sid);
            }
        }
        let deleted_folder = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
            .and_then(|b| Self::bot_folder_on(host, b));
        let focused_deleted = self.layout.focused().is_some_and(|pane| {
            self.layout.host(pane) == host
                && self
                    .layout
                    .session(pane)
                    .is_some_and(|sid| sessions.contains(&sid))
        });

        self.bot_ui.delete = None;
        self.sidebar_bots
            .retain(|b| !(&b.host == host && &b.id == bot_id));
        if let Some(entry) = self.bot_ui.hosts.get_mut(host) {
            entry.snapshot.bots.retain(|b| &b.id != bot_id);
        }
        self.chat
            .cached_bots
            .retain(|(h, sid), b| !(h == host && (&b.id == bot_id || sessions.contains(sid))));
        let key = (host.clone(), bot_id.clone());
        self.bot_ui.avatars.remove(&key);
        self.bot_ui.folded_bots.remove(&key);
        self.bot_ui.up_next_unseen.remove(&key);
        // S-13: Purge per-bot chat notes/souls/tasks and prune deleted bot from group caches,
        // closing any group tabs whose last member was deleted.
        self.chat.bot_notes.remove(&key);
        self.chat.bot_souls.remove(&key);
        self.chat.bot_notes_tasks.remove(&key);
        self.chat.bot_work.remove(&key);
        self.chat
            .decision_drafts
            .retain(|(owner, _), _| owner != &key);
        let mut emptied_groups: Vec<String> = Vec::new();
        for g in &mut self.sidebar_groups {
            if &g.host == host {
                let had_member = g.group.bot_ids.iter().any(|id| id == bot_id);
                g.group.bot_ids.retain(|id| id != bot_id);
                if had_member && g.group.bot_ids.is_empty() {
                    emptied_groups.push(g.group.id.clone());
                }
            }
        }
        self.sidebar_groups
            .retain(|g| !(&g.host == host && emptied_groups.contains(&g.group.id)));
        if let Some(entry) = self.bot_ui.hosts.get_mut(host) {
            for g in &mut entry.groups {
                let had_member = g.group.bot_ids.iter().any(|id| id == bot_id);
                g.group.bot_ids.retain(|id| id != bot_id);
                if had_member && g.group.bot_ids.is_empty() && !emptied_groups.contains(&g.group.id)
                {
                    emptied_groups.push(g.group.id.clone());
                }
            }
            entry
                .groups
                .retain(|g| !emptied_groups.contains(&g.group.id));
        }
        for gid in &emptied_groups {
            self.close_panes_for_group(host, gid, cx);
        }
        self.invalidate_group_rooms(Some(host), None);
        if self
            .bot_ui
            .renaming
            .as_ref()
            .is_some_and(|(h, id, _, _)| h == host && id == bot_id)
        {
            self.bot_ui.renaming = None;
        }
        if self
            .bot_ui
            .renaming_chat
            .as_ref()
            .is_some_and(|(h, id, _, _, _, _)| h == host && id == bot_id)
        {
            self.bot_ui.renaming_chat = None;
        }
        if focused_deleted
            || self
                .bot_ui
                .panel
                .shown
                .as_ref()
                .is_some_and(|(h, id, _)| h == host && id == bot_id)
        {
            self.bot_ui.panel.shown = None;
            self.bot_ui.panel.settings = None;
        }
        if self.bot_ui.panel.home_chrome.host.as_ref() == Some(host)
            && self.bot_ui.panel.home_chrome.bot_id.as_ref() == Some(bot_id)
        {
            self.bot_ui.panel.home_chrome = super::bot_panel::HomeChrome::default();
        }
        if let Some(folder) = deleted_folder
            && self.active_workspace.as_ref().is_some_and(|ws| {
                &ws.host == host && krill_proto::path::equivalent(&ws.folder, &folder)
            })
        {
            self.active_workspace = None;
        }
        self.clear_pending_draft_for(host, bot_id);
        self.bot_ui.panel.stale = true;
        self.close_panes_for_bot(host, &sessions, cx);
        cx.notify();
    }

    /// Orca's "Delete bot": removes the bot and keeps its folder (soul and memory stay).
    pub(super) fn delete_bot_keep_folder_on(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.bot_ui.delete = None;
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        self.bot_ui.delete = None;
        cx.notify();
        // DESK-30: clean up sidebar state and close open tabs only after `DeleteBot` succeeds so
        // an RPC failure never discards the user's open tabs.
        let done_id = bot_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &BotRpcRequest::DeleteBot {
                            bot_id,
                            delete_home: false,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(_) => {
                        this.cleanup_deleted_bot_on(&host_owned, &done_id, cx);
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        cx.notify();
                    }
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn toggle_bot_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((prev_input, _)) = self.bot_ui.search.take() {
            let had_focus =
                gpui::Focusable::focus_handle(prev_input.read(cx), cx).is_focused(window);
            self.bot_ui.query.clear();
            self.bot_ui.search_lang = None;
            if had_focus {
                window.focus(&self.focus, cx);
            }
        } else {
            let lang = krill_app_core::i18n::language();
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(text::SB_SEARCH.get()));
            let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.bot_ui.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            input.update(cx, |s, cx| s.focus(window, cx));
            self.bot_ui.search = Some((input, sub));
            self.bot_ui.search_lang = Some(lang);
        }
        cx.notify();
    }

    /// Keeps the sidebar's search placeholder in sync after a live language switch (Orca #46226)
    /// and triggers a lightweight suggestion-count fetch for `BotUpNextCount`.
    pub(super) fn sync_bot_sidebar_ephemeral(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = krill_app_core::i18n::language();
        if let Some((input, _)) = &self.bot_ui.search
            && self.bot_ui.search_lang != Some(lang)
        {
            input.update(cx, |s, cx| {
                s.set_placeholder(text::SB_SEARCH.get(), window, cx);
            });
            self.bot_ui.search_lang = Some(lang);
        }
        let bots_changed = self.sidebar_bots.len() != self.bot_ui.up_next_bots_key.len()
            || self
                .sidebar_bots
                .iter()
                .zip(self.bot_ui.up_next_bots_key.iter())
                .any(|(b, (kh, kid, paused))| &b.host != kh || &b.id != kid || b.paused != *paused);
        if bots_changed {
            let state_key: Vec<(HostId, BotId, bool)> = self
                .sidebar_bots
                .iter()
                .map(|b| (b.host.clone(), b.id.clone(), b.paused))
                .collect();
            self.bot_ui.up_next_unseen.retain(|(h, id), _| {
                state_key
                    .iter()
                    .any(|(kh, kid, paused)| kh == h && kid == id && !paused)
            });
            self.bot_ui.up_next_bots_key = state_key;
            self.refresh_bot_up_next(cx);
        }
    }

    /// Reads non-dismissed suggestions newer than `up_next_seen_ms` per bot (`BotUpNextCount`).
    pub(super) fn refresh_bot_up_next(&mut self, cx: &mut Context<Self>) {
        self.bot_ui.up_next_gen = self.bot_ui.up_next_gen.wrapping_add(1);
        let generation = self.bot_ui.up_next_gen;
        let mut by_host: Vec<(
            HostId,
            Option<krill_app_core::hosts::HostTarget>,
            krill_bots_ui::bots::BotRpcCall,
            Vec<BotId>,
        )> = Vec::new();
        for b in self.sidebar_bots.iter().filter(|b| !b.paused) {
            if let Some((_, _, _, ids)) = by_host.iter_mut().find(|(h, _, _, _)| h == &b.host) {
                ids.push(b.id.clone());
            } else if let Some(rpc) = self.bot_rpc_on(&b.host) {
                #[cfg(test)]
                let target: Option<krill_app_core::hosts::HostTarget> = None;
                #[cfg(not(test))]
                let target = self.target_for_host(&b.host).or_else(|| {
                    b.host
                        .is_local()
                        .then(|| krill_app_core::hosts::HostTarget::local_dev().ok())
                        .flatten()
                });
                by_host.push((b.host.clone(), target, rpc, vec![b.id.clone()]));
            }
        }
        if by_host.is_empty() {
            self.bot_ui.up_next_task = None;
            let active_unpaused: HashSet<(&HostId, &BotId)> = self
                .sidebar_bots
                .iter()
                .filter(|b| !b.paused)
                .map(|b| (&b.host, &b.id))
                .collect();
            let before = self.bot_ui.up_next_unseen.len();
            self.bot_ui
                .up_next_unseen
                .retain(|(h, id), _| active_unpaused.contains(&(h, id)));
            if self.bot_ui.up_next_unseen.len() != before {
                cx.notify();
            }
            return;
        }
        self.bot_ui.up_next_task = Some(cx.spawn(async move |this, cx| {
            let counts: Vec<((HostId, BotId), Option<usize>)> = cx
                .background_executor()
                .spawn(async move {
                    let mut out = Vec::new();
                    for (host, target, rpc, bot_ids) in by_host {
                        // Pipeline 1× ListSuggestions(None) + N× GetBotUpcoming in a single batch/RTT
                        // instead of 2N sequential round-trips.
                        let mut reqs = Vec::with_capacity(1 + bot_ids.len());
                        reqs.push(BotRpcRequest::ListSuggestions {
                            bot_id: None,
                            include_dismissed: false,
                        });
                        for bot_id in &bot_ids {
                            reqs.push(BotRpcRequest::GetBotUpcoming {
                                bot_id: bot_id.clone(),
                            });
                        }
                        let Ok(list) = krill_bots_ui::bots::rpc::call_checked_batch_on(
                            target.as_ref(),
                            &rpc,
                            &reqs,
                            None,
                        ) else {
                            for bot_id in bot_ids {
                                out.push(((host.clone(), bot_id), None));
                            }
                            continue;
                        };
                        let mut slots = list.into_iter();
                        let all_suggestions = match slots.next() {
                            Some(Ok(BotRpcResponse::Suggestions(rows))) => Some(rows),
                            _ => None,
                        };
                        let mut by_bot: HashMap<BotId, Vec<u64>> = HashMap::new();
                        if let Some(rows) = &all_suggestions {
                            for s in rows {
                                if !s.dismissed {
                                    by_bot
                                        .entry(s.bot_id.clone())
                                        .or_default()
                                        .push(s.created_at_ms);
                                }
                            }
                        }
                        for bot_id in bot_ids {
                            let seen_ms = match slots.next() {
                                Some(Ok(BotRpcResponse::Upcoming(u))) => u.up_next_seen_ms,
                                _ => 0,
                            };
                            let unseen = all_suggestions.as_ref().map(|_| {
                                by_bot.get(&bot_id).map_or(0, |times| {
                                    times.iter().filter(|&&ts| ts > seen_ms).count()
                                })
                            });
                            out.push(((host.clone(), bot_id), unseen));
                        }
                    }
                    out
                })
                .await;
            this.update(cx, |this, cx| {
                if this.bot_ui.up_next_gen != generation {
                    return;
                }
                this.bot_ui.up_next_task = None;
                let mut changed = false;
                for (key, count) in counts {
                    let live_unpaused = this
                        .sidebar_bots
                        .iter()
                        .any(|b| b.host == key.0 && b.id == key.1 && !b.paused);
                    if !live_unpaused {
                        if this.bot_ui.up_next_unseen.remove(&key).is_some() {
                            changed = true;
                        }
                        continue;
                    }
                    let Some(count) = count else {
                        continue;
                    };
                    if count == 0 {
                        if this.bot_ui.up_next_unseen.remove(&key).is_some() {
                            changed = true;
                        }
                    } else if this.bot_ui.up_next_unseen.insert(key, count) != Some(count) {
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Decodes newly read `avatar.png` files for `host` (empty = unreadable; remembered so the
    /// poll doesn't fetch it again until the bot changes) and drops pictures of deleted bots.
    pub(super) fn store_bot_avatars_for_host(
        &mut self,
        host: &HostId,
        avatars: Vec<(BotId, u64, Vec<u8>)>,
    ) {
        for (id, at, png) in avatars {
            let img = krill_bots_ui::bots::rpc::decode_png_avatar(&png).ok();
            self.bot_ui.avatars.insert((host.clone(), id), (at, img));
        }
        let live_uploads: HashSet<&BotId> = self
            .bot_ui
            .hosts
            .get(host)
            .into_iter()
            .flat_map(|h| {
                h.snapshot
                    .bots
                    .iter()
                    .filter(|b| b.avatar == avatar::Avatar::Upload)
                    .map(|b| &b.id)
            })
            .collect();
        self.bot_ui
            .avatars
            .retain(|(h, id), _| h != host || live_uploads.contains(id));
    }

    pub(super) fn known_bot_avatars_for_host(&self, host: &HostId) -> HashMap<BotId, u64> {
        self.bot_ui
            .avatars
            .iter()
            .filter(|((h, _), _)| h == host)
            .map(|((_, id), (at, _))| (id.clone(), *at))
            .collect()
    }

    pub(super) fn bot_avatar(
        &self,
        bot: &SidebarBot,
        size: f32,
        radius: gpui::Pixels,
        p: &ui::Palette,
    ) -> AnyElement {
        let upload = self
            .bot_ui
            .avatars
            .get(&(bot.host.clone(), bot.id.clone()))
            .and_then(|(_, img)| img.clone());
        avatar::render(&bot.avatar, upload, &bot.name, px(size), radius, p)
    }

    /// Orca's activity line: paused, then needs you, then working, then the bot's job.
    pub(super) fn bot_activity(bot: &SidebarBot) -> (String, bool) {
        if bot.paused {
            return (text::PAUSED_BADGE.get().to_owned(), false);
        }
        if bot.attention > 0 {
            let n = bot.attention.to_string();
            let msg = if bot.attention == 1 {
                text::SB_NEEDS_YOU_ONE.format(&[("n", &n)])
            } else {
                text::SB_NEEDS_YOU_MANY.format(&[("n", &n)])
            };
            return (msg, true);
        }
        let working = bot.working();
        if working > 0 {
            return (
                text::SB_WORKING.format(&[("n", &working.to_string())]),
                false,
            );
        }
        (bot.description.clone(), false)
    }

    pub(super) fn render_bots_empty(
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let mut faces = div().flex().items_center();
        for (i, id) in ["A1", "E1", "M1"].into_iter().enumerate() {
            let face = avatar::Avatar::from_fields(Some(id), None, None, id);
            faces = faces.child(
                div()
                    .when(i > 0, |d| d.ml(px(-6.)))
                    .rounded(ui::RADIUS_SM)
                    .border_2()
                    // DESK-30: match worktree sidebar surface.
                    .border_color(p.worktree_sidebar)
                    .child(avatar::render(&face, None, id, px(24.), ui::RADIUS_SM, p)),
            );
        }
        div()
            .id("bots-empty-card")
            .debug_selector(|| "bots-empty-card".into())
            .mx_2()
            .p_3()
            .rounded(ui::RADIUS_LG)
            .border_1()
            .border_color(p.border.opacity(0.7))
            .bg(p.muted.opacity(0.4))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().items_center().gap_2().child(faces).child(
                    div()
                        .text_size(ui::TEXT_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.sidebar_foreground)
                        .child(text::SB_EMPTY_TITLE.get()),
                ),
            )
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(text::SB_EMPTY_BODY.get()),
            )
            .child(
                div()
                    .flex()
                    .gap_1p5()
                    .child(
                        div().flex_1().child(
                            ui::primary("bots-empty-create", text::SB_CREATE_A_BOT.get())
                                .icon(IconName::Plus)
                                .w_full()
                                .debug_selector(|| "bots-empty-create".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_new_bot(None, None, cx);
                                })),
                        ),
                    )
                    .child(
                        div().flex_1().child(
                            ui::secondary("bots-empty-templates", text::SB_TEMPLATES.get())
                                .icon(
                                    gpui_component::Icon::default()
                                        .data(ui::icons::LAYOUT_TEMPLATE_SVG),
                                )
                                .w_full()
                                .debug_selector(|| "bots-empty-templates".into())
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.request_bot_templates(cx)),
                                ),
                        ),
                    ),
            )
    }

    /// Open New bot / Bot templates dialogs, and the delete confirmation.
    pub(super) fn bot_dialogs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = Vec::new();
        if let Some((d, _)) = &self.bot_ui.new_bot {
            out.push(d.clone().into_any_element());
        }
        if let Some((d, _)) = &self.bot_ui.templates {
            out.push(d.clone().into_any_element());
        }
        if let Some((d, _)) = &self.bot_ui.group_dialog {
            out.push(d.clone().into_any_element());
        }
        if let Some(bot) = self.bot_ui.delete.clone() {
            out.push(self.render_bot_delete(&bot, window, cx));
        }
        if let Some((host, group)) = self.bot_ui.delete_group.clone() {
            out.push(self.render_group_delete(&host, &group, window, cx));
        }
        if let Some(input) = self
            .bot_ui
            .create_folder
            .as_ref()
            .map(|(_, input, _, _)| input.clone())
        {
            out.push(self.render_folder_create(&input, window, cx));
        }
        if let Some((host, folder)) = self.bot_ui.delete_folder.clone() {
            out.push(self.render_folder_delete(&host, &folder, window, cx));
        }
        out
    }

    fn render_bot_delete(
        &mut self,
        bot: &SidebarBot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let focus = self
            .bot_ui
            .delete_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        if !focus.contains_focused(window, cx) {
            window.focus(&focus, cx);
        }
        let path = self.bot_folder(bot).map_or_else(
            || {
                if bot.host.is_local() {
                    bot.slug.clone()
                } else {
                    format!("{} · {}", self.host_display_label(&bot.host, cx), bot.slug)
                }
            },
            |p| p.to_string_lossy().into_owned(),
        );
        let host = bot.host.clone();
        let id = bot.id.clone();
        let card = div()
            .id("bot-delete-dialog")
            .debug_selector(|| "bot-delete-dialog".into())
            .role(gpui::Role::AlertDialog)
            .aria_label(text::SB_DELETE_TITLE.format(&[("name", &bot.name)]))
            .occlude()
            .w(ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - ui::SPACE_4 * 2.).max(px(0.)))
            .max_h((window.viewport_size().height - ui::SPACE_4 * 2.).max(px(0.)))
            .p_6()
            .rounded(ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_4()
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.bot_ui.delete = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text::SB_DELETE_TITLE.format(&[("name", &bot.name)])),
            )
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(text::SB_DELETE_BODY.format(&[("path", &path)])),
            )
            .child(
                ui::controls()
                    .justify_end()
                    .child(ui::ghost("bot-delete-cancel", text::CANCEL.get()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.bot_ui.delete = None;
                            cx.notify();
                        }),
                    ))
                    .child(
                        Button::new("bot-delete-confirm")
                            .small()
                            .danger()
                            .label(text::SB_DELETE.get())
                            .debug_selector(|| "bot-delete-confirm".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.delete_bot_keep_folder_on(&host, id.clone(), cx);
                            })),
                    ),
            );
        ui::modal_backdrop(
            window.viewport_size(),
            div()
                .id("bot-delete-backdrop")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.bot_ui.delete = None;
                        cx.notify();
                    }),
                )
                .child(ui::modal_focus_scope(card, &focus)),
        )
        .into_any_element()
    }
}

/// Bots modal screens the sidebar menu jumps to.
#[derive(Debug, Clone, Copy)]
pub(super) enum BotsScreen {
    Import,
}

impl Shell {
    pub(super) fn open_bots_screen(
        &mut self,
        screen: BotsScreen,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.open_bots(window, cx);
        if let Some(view) = self.bots_cache.clone() {
            view.update(cx, |v, cx| match screen {
                BotsScreen::Import => v.open_import(cx),
            });
        }
    }
}

pub(super) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[cfg(unix)]
mod split_rebind_tests {
    use super::*;
    use krill_proto::SessionId;
    use krill_proto::bots::{BotConfig, BotSessionKind, BotSessionSummary};

    fn mk_bot(id: &str, sessions: Vec<BotSessionSummary>) -> SidebarBot {
        let cfg = BotConfig::new(
            BotId::new(id).unwrap(),
            "Split Bot",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
            .bots
            .remove(0);
        row.host = HostId::Local;
        row.sessions = sessions;
        row
    }

    fn mk_sess(bot_id: &BotId, sid: u64, kind: BotSessionKind, live: bool) -> BotSessionSummary {
        BotSessionSummary {
            session_id: SessionId(sid),
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 4000 + u32::try_from(sid).unwrap_or(0),
            live,
            working: false,
            label: String::new(),
            created_at_ms: 1_700_000_000_000,
            kind,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        }
    }

    #[gpui::test]
    fn split_bot_home_panes_rebind_together_on_pane_resume_and_target_none_restart(
        cx: &mut gpui::TestAppContext,
    ) {
        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("bot-split-batch-rebind"),
        );
        let bot_id = BotId::new("split-bot").unwrap();
        let old_home = SessionId(801);
        let resumed_home = SessionId(802);
        let restarted_home = SessionId(803);
        let secondary_chat = SessionId(899);

        let rpc_step = Arc::new(std::sync::atomic::AtomicU64::new(resumed_home.0));
        let rpc_step_bg = Arc::clone(&rpc_step);
        let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
            let inner = match req {
                BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                other => other,
            };
            match inner {
                BotRpcRequest::StartBotSession { bot_id, .. } => {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id: bot_id.clone(),
                        session_id: SessionId(
                            rpc_step_bg.load(std::sync::atomic::Ordering::Acquire),
                        ),
                        pid: 5150,
                    })
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Ok(BotRpcResponse::BotSessions(Vec::new()))
                }
                _ => Ok(BotRpcResponse::Ok),
            }
        });

        let (pane_1, pane_2, pane_secondary) = cx.update(|window, cx| {
            shell.update(cx, |s, cx| {
                s.bot_rpc_override = Some(rpc.clone());
                let bot = mk_bot(
                    "split-bot",
                    vec![
                        mk_sess(&bot_id, old_home.0, BotSessionKind::Home, false),
                        mk_sess(&bot_id, secondary_chat.0, BotSessionKind::Chat, true),
                    ],
                );
                let meta = bot.session_meta();
                s.sidebar_bots = vec![bot.clone()];
                s.chat
                    .cached_bots
                    .insert((HostId::Local, old_home), bot.clone());
                s.chat
                    .cached_bots
                    .insert((HostId::Local, secondary_chat), bot);
                s.sidebar.update(cx, |sb, cx| {
                    sb.register_bot_session(HostId::Local, old_home, meta.clone(), cx);
                    sb.register_bot_session(HostId::Local, secondary_chat, meta, cx);
                });

                let p1 = s.layout.focused().unwrap();
                s.layout.set_session(p1, old_home);
                s.layout.set_chat_view(p1, true);
                s.layout.split(krill_app_core::layout::Axis::Horizontal);
                let p2 = s.layout.focused().unwrap();
                s.layout.set_session(p2, old_home);
                s.layout.set_chat_view(p2, true);
                s.layout.split(krill_app_core::layout::Axis::Vertical);
                let p3 = s.layout.focused().unwrap();
                s.layout.set_session(p3, secondary_chat);
                s.layout.set_chat_view(p3, true);

                let input = s.ensure_chat_input((HostId::Local, old_home), window, cx);
                input.update(cx, |state, cx| {
                    state.set_value("유지될 홈 드래프트".to_owned(), window, cx);
                });

                // 1. Resume from `Some(p1)` must rebind `p1` to `802`, auto-deduplicate
                // duplicate Home split `p2`, and leave secondary chat `p3` on `899`.
                s.start_bot_session_in_on(&HostId::Local, bot_id.clone(), None, Some(p1), cx);
                (p1, p2, p3)
            })
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            let s = shell.read(cx);
            assert_eq!(s.layout.session(pane_1), Some(resumed_home));
            assert!(
                !s.layout.pane_exists(pane_2),
                "duplicate Home split pane must be auto-deduplicated while preserving primary Home"
            );
            assert_eq!(
                s.layout.session(pane_secondary),
                Some(secondary_chat),
                "secondary Chat pane must never be hijacked during Home rebind"
            );
            assert_eq!(
                s.chat
                    .inputs
                    .get(&(HostId::Local, resumed_home))
                    .map(|(inp, _)| inp.read(cx).value().to_string()),
                Some("유지될 홈 드래프트".to_owned())
            );
        });

        // 2. Simulate `ResetBotChat` having removed `802` from `bot.sessions` and a `target_pane == None`
        // restart (`open_bot_session_on` / `start_bot_session_in_on(..., None, ...)`) arriving with `803`:
        // the single open Home pane (`pane_1`) must rebind in place to `803` without opening a new tab.
        let tabs_before = cx.update(|_, cx| shell.read(cx).layout.tabs().len());
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let bot_after_reset = mk_bot(
                    "split-bot",
                    vec![
                        mk_sess(&bot_id, restarted_home.0, BotSessionKind::Home, true),
                        mk_sess(&bot_id, secondary_chat.0, BotSessionKind::Chat, true),
                    ],
                );
                s.sidebar_bots = vec![bot_after_reset];
                s.open_bot_session_on(&HostId::Local, &bot_id, restarted_home, cx);
            });
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            let s = shell.read(cx);
            assert_eq!(
                s.layout.tabs().len(),
                tabs_before,
                "target_pane == None restart must rebind open Home pane in place instead of opening a duplicate tab"
            );
            assert_eq!(s.layout.session(pane_1), Some(restarted_home));
            assert!(!s.layout.pane_exists(pane_2));
            assert_eq!(s.layout.session(pane_secondary), Some(secondary_chat));
        });
    }
}
