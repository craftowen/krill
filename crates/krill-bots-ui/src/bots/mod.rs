// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Krill Bots modal UI (Phases 1-3 + Orca v2 parity, STYLEGUIDE-compliant).
//!
//! Opens as a single modal over the main workspace window via `ui::modal_backdrop` +
//! `ui::page_modal_size`, matching `Automations` and `Artifacts`. Active bot chats open
//! as regular workspace `[Chat | Term]` tabs via [`OpenSession`].

pub mod avatar;
pub mod avatar_gen;
mod connector_logos;
mod connectors;
mod connectors_panel;
mod decision;
pub mod group_dialog;
pub mod group_faces;
pub mod group_panel;
mod home;
mod home_item;
mod home_item_parts;
mod home_needs;
mod home_select;
mod home_snooze;
mod home_time;
mod home_upcoming;
pub mod i18n;
mod import_dialog;
mod items;
pub mod new_bot;
mod panel;
pub mod pickers;
pub mod picture_picker;
pub mod rpc;
mod settings;
mod settings_pages;
mod settings_root;
mod settings_soul;
pub mod sidebar_view;
mod soul_memory;
pub mod templates;
mod tools_sharing;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui::{
    AnyWindowHandle, Context, Entity, EntityInputHandler as _, EventEmitter, FocusHandle,
    Focusable as _, FontWeight, KeyDownEvent, SharedString, Task, Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::InputState;
use gpui_component::{Disableable as _, IconName, Sizable as _};
use krill_proto::SessionId;
use krill_proto::bots::{
    BotAccessRequest, BotAccessRequestStatus, BotConfig, BotConnectorStatus, BotId, BotItem,
    BotItemStatus, BotRpcRequest, BotRpcResponse, BotSessionSummary, ConnectorHealthState,
    ExternalSource,
};

use crate::hosts::{HostId, HostTarget};
use crate::i18n::catalog::bot_settings_ux as ux;
use crate::i18n::catalog::bots as text;
use crate::ui;

pub use crate::terminal::path_link::sanitize_http_url;
pub use decision::{DecisionOption, PendingDecision};
pub use group_dialog::{BotGroupMembersDialog, GroupDialogHost};
pub use group_panel::{GroupChatScope, GroupItemsFilter};
pub use home::{HomeFilter, LiveCounts, LiveStatus};
pub use home_item_parts::LinkedDispatchRef;

pub use rpc::{
    BOT_RUNTIMES, BotRpcCall, BotRuntimeOption, BotSessionMeta, SidebarBot, SidebarFetchError,
    SidebarSnapshot, SidebarState, TakeoverTerminalOutcome, call_checked_batch_on, clear_bot_chat,
    daemon_bot_rpc, daemon_bot_rpc_for_host, fetch_sidebar_state,
    fetch_sidebar_state_detailed_with_rpc, fetch_sidebar_state_for_target, get_bot_chat_state,
    inferred_started_session_mode, interrupt_bot_turn, invalidate_host_connections,
    is_active_or_at_rest, is_at_rest_bot_session, is_ready_bot_session, is_structured_bot_session,
    is_takeover_busy_error, is_unsupported_structured_error, respond_bot_structured_prompt,
    supports_structured_engine_for_agent, switch_bot_session_agent, takeover_bot_terminal,
};
use rpc::{call_checked, decode_png_avatar, join_errors, unsupported_version};
pub use settings_root::{OpenSettingsPage, RequestDeleteBot};

/// Request the host `Shell` to close the Bots modal.
#[derive(Debug)]
pub struct Close;

/// Request the host `Shell` to open Settings > Remote, where an outdated computer's Krill updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenRemoteSettings;

/// Request the host `Shell` to open the New bot dialog (Orca's single creation path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestNewBot;

/// Request the host `Shell` to open the Import bot modal (used from Panel mode Settings > Sharing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestImport;

/// Request the host `Shell` to navigate to a specific bot's page and open its Connectors tab
/// (used when clicking a member bot's connector/access need from a Group panel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBotConnectors(pub BotId);

/// Request the host `Shell` to open/focus a bot's live session in a workspace `[Chat | Term]` tab.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_field_names,
    reason = "explicit *_id fields match existing OpenSession public API"
)]
pub struct OpenSession {
    pub bot_id: BotId,
    pub session_id: SessionId,
    /// When set (e.g. live conversation-preserving restart), rebinds panes displaying this old
    /// session in-place onto `session_id` without opening a duplicate tab or dropping view mode.
    pub replaced_session_id: Option<SessionId>,
}

/// Request the host `Shell` to close the right-side bot panel drawer from inside an open item pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosePanel;

/// Open the bot's Home Chat with `text` in its composer, to finish and send (Orca's "New
/// automation" draft).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftInHomeChat {
    pub bot_id: BotId,
    pub text: String,
}

/// A bot was just made (Import): close the Bots dialog and open its Home Chat, with `kickoff`
/// as its first turn (or as an editable composer draft when `as_draft` is `true`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBotHome {
    pub bot_id: BotId,
    pub kickoff: Option<String>,
    pub host: HostId,
    pub warning: Option<String>,
    /// Newly created or imported [`BotConfig`] so the host shell can optimistically insert the
    /// bot into `sidebar_bots` before async polling completes (`BOTS-2`).
    pub bot: Option<Box<BotConfig>>,
    /// When `true`, place `kickoff` in the composer as an editable draft rather than auto-sending
    /// it as a kickoff turn (`BOTS-2`).
    pub as_draft: bool,
}

/// Notify the host `Shell` when bots or their attention counts (`needs_you` + pending access) change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeChanged {
    pub host: HostId,
    pub attention_count: usize,
    /// Sidebar Bots section rows, built once per change.
    pub bots: Vec<SidebarBot>,
}

/// Notify the host `Shell` when a bot has been deleted from the Bots modal so open panes,
/// sidebar rows, and cached panel state for that bot are cleaned up immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotDeleted {
    pub host: HostId,
    pub bot_id: BotId,
}

/// Notify the host `Shell` when cached `SessionId -> BotSessionMeta` mappings update.
#[derive(Debug, Clone)]
pub struct SessionsChanged {
    pub host: HostId,
    pub sessions: BTreeMap<SessionId, BotSessionMeta>,
}

/// Notify the host `Shell` proactively before `UpdateBot` switches a bot's provider so any
/// legacy live PTY attachment on open panes of that bot is detached without closing panes or
/// the Settings modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotProviderSwitching {
    pub host: HostId,
    pub bot_id: BotId,
}

/// Active sub-tab inside a bot's detail view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Items,
    SoulMemory,
    Connectors,
    ToolsSharing,
    Settings,
}

/// Active right-pane screen inside the Bots modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Screen {
    #[default]
    Detail,
    Import,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectChoice {
    pub path: String,
    pub name: String,
}

#[derive(Default)]
struct ChatsState {
    expanded: bool,
    loading: bool,
    opening: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent view lifecycle and reload state flags"
)]
pub struct View {
    focus: FocusHandle,
    window_handle: Option<AnyWindowHandle>,
    rpc: BotRpcCall,
    rpc_is_mock: bool,
    host: HostId,
    target: Option<HostTarget>,
    available_hosts: Vec<(HostId, String, Option<HostTarget>)>,
    available_projects: Vec<ProjectChoice>,
    default_cwd: Option<PathBuf>,
    bots: Vec<BotConfig>,
    /// When `ListBots` last answered. Until then this view knows nothing about the bot list
    /// and must not report one (an empty list would wipe the sidebar's bots).
    bots_loaded_at_ms: Option<u64>,
    selected_bot_id: Option<BotId>,
    pending_switch_bot: Option<BotId>,
    screen: Screen,
    detail_tab: DetailTab,
    loading: bool,
    reload_needed: bool,
    busy: bool,
    chats: ChatsState,
    error: Option<SharedString>,
    /// This host's krilld predates bots: its version (`""` when it didn't say).
    unsupported: Option<SharedString>,
    notice: Option<SharedString>,
    armed_delete_bot: Option<BotId>,
    all_open_items: Vec<BotItem>,
    all_connector_statuses: Vec<BotConnectorStatus>,
    all_access_requests: Vec<BotAccessRequest>,
    bot_sessions: Vec<BotSessionSummary>,
    items: items::ItemsState,
    soul_memory: soul_memory::SoulMemoryState,
    connectors: connectors::ConnectorsState,
    tools: tools_sharing::ToolsState,
    import_state: tools_sharing::ImportState,
    import_dialog: import_dialog::ImportDialog,
    settings: settings::SettingsState,
    group_panel: group_panel::GroupPanelState,
    load_gen: u64,
    detail_gen: u64,
    host_gen: u64,
    detail_in_flight: Option<(BotId, u8)>,
    detail_loaded_scopes: Option<(BotId, u8)>,
    panel_switch_dismissed_for: Option<BotId>,
    load_task: Option<Task<()>>,
    detail_task: Option<Task<()>>,
    open_chat_task: Option<Task<()>>,
    tidy_task: Option<Task<()>>,
    look_tasks: std::collections::HashMap<BotId, Task<()>>,
    import_task: Option<Task<()>>,
    import_create_task: Option<Task<()>>,
    mutation_task: Option<Task<()>>,
    export_task: Option<Task<()>>,
    settings_save_task: Option<Task<()>>,
    patch_task: Option<Task<()>>,
    sessions_task: Option<Task<()>>,
    item_task: Option<Task<()>>,
    mark_items_seen_task: Option<Task<()>>,
    memory_task: Option<Task<()>>,
    topic_read_task: Option<Task<()>>,
    connector_task: Option<Task<()>>,
    oauth_file_task: Option<Task<()>>,
    tools_task: Option<Task<()>>,
    tools_status_task: Option<Task<()>>,
    oauth_check_tasks: std::collections::HashMap<(BotId, String), Task<()>>,
    oauth_cancel_tasks: std::collections::HashMap<(BotId, String), Task<()>>,
    oauth_poll_tasks: std::collections::HashMap<(BotId, String), Task<()>>,
    avatar_task: Option<Task<()>>,
    language: crate::i18n::Language,
    /// Drawn as the modal or as a bot page's right-sidebar body (see `panel.rs`).
    mode: Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Modal,
    Panel,
}

impl EventEmitter<Close> for View {}
impl EventEmitter<ClosePanel> for View {}
impl EventEmitter<RequestNewBot> for View {}
impl EventEmitter<RequestImport> for View {}
impl EventEmitter<OpenBotConnectors> for View {}
impl EventEmitter<OpenRemoteSettings> for View {}
impl EventEmitter<OpenSession> for View {}
impl EventEmitter<DraftInHomeChat> for View {}
impl EventEmitter<OpenBotHome> for View {}
impl EventEmitter<BadgeChanged> for View {}
impl EventEmitter<SessionsChanged> for View {}
impl EventEmitter<OpenSettingsPage> for View {}
impl EventEmitter<RequestDeleteBot> for View {}
impl EventEmitter<BotDeleted> for View {}
impl EventEmitter<BotProviderSwitching> for View {}

impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotsView")
            .field("host", &self.host)
            .field("bots", &self.bots.len())
            .field("selected_bot_id", &self.selected_bot_id)
            .field("screen", &self.screen)
            .field("detail_tab", &self.detail_tab)
            .finish_non_exhaustive()
    }
}

impl View {
    /// Creates a new Bots modal connected to the local Krill daemon (or custom target).
    pub fn new(
        target: Option<HostTarget>,
        default_cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_on_host(HostId::Local, target, default_cwd, cx)
    }

    /// Creates a new Bots modal bound to a specific [`HostId`] and [`HostTarget`].
    pub fn new_on_host(
        host: HostId,
        target: Option<HostTarget>,
        default_cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build_with_rpc(
            daemon_bot_rpc_for_host(&host, target.clone()),
            false,
            host,
            target,
            default_cwd,
            cx,
        );
        view.reload(cx);
        view
    }

    /// Creates a Bots modal backed by an injectable RPC handler (used by tests).
    pub fn with_rpc(rpc: BotRpcCall, default_cwd: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        Self::with_rpc_on_host(HostId::Local, rpc, default_cwd, cx)
    }

    /// Creates a Bots modal bound to `host` and backed by an injectable RPC handler (used by tests).
    pub fn with_rpc_on_host(
        host: HostId,
        rpc: BotRpcCall,
        default_cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build_with_rpc(rpc, true, host, None, default_cwd, cx);
        view.reload(cx);
        view
    }

    fn build_with_rpc(
        rpc: BotRpcCall,
        rpc_is_mock: bool,
        host: HostId,
        target: Option<HostTarget>,
        default_cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            window_handle: None,
            rpc,
            rpc_is_mock,
            host,
            target,
            available_hosts: Vec::new(),
            available_projects: Vec::new(),
            default_cwd,
            bots: Vec::new(),
            bots_loaded_at_ms: None,
            selected_bot_id: None,
            pending_switch_bot: None,
            screen: Screen::Detail,
            detail_tab: DetailTab::Items,
            loading: false,
            reload_needed: false,
            busy: false,
            chats: ChatsState::default(),
            error: None,
            unsupported: None,
            notice: None,
            armed_delete_bot: None,
            all_open_items: Vec::new(),
            all_connector_statuses: Vec::new(),
            all_access_requests: Vec::new(),
            bot_sessions: Vec::new(),
            items: items::ItemsState::default(),
            soul_memory: soul_memory::SoulMemoryState::default(),
            connectors: connectors::ConnectorsState::default(),
            tools: tools_sharing::ToolsState::default(),
            import_state: tools_sharing::ImportState::default(),
            import_dialog: import_dialog::ImportDialog::new(cx),
            settings: settings::SettingsState::default(),
            group_panel: group_panel::GroupPanelState::default(),
            load_gen: 0,
            detail_gen: 0,
            host_gen: 0,
            detail_in_flight: None,
            detail_loaded_scopes: None,
            panel_switch_dismissed_for: None,
            load_task: None,
            detail_task: None,
            open_chat_task: None,
            tidy_task: None,
            look_tasks: std::collections::HashMap::new(),
            import_task: None,
            import_create_task: None,
            mutation_task: None,
            export_task: None,
            settings_save_task: None,
            patch_task: None,
            sessions_task: None,
            item_task: None,
            mark_items_seen_task: None,
            memory_task: None,
            topic_read_task: None,
            connector_task: None,
            oauth_file_task: None,
            tools_task: None,
            tools_status_task: None,
            oauth_check_tasks: std::collections::HashMap::new(),
            oauth_cancel_tasks: std::collections::HashMap::new(),
            oauth_poll_tasks: std::collections::HashMap::new(),
            avatar_task: None,
            language: crate::i18n::language(),
            mode: Mode::Modal,
        }
    }

    #[must_use]
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    #[must_use]
    pub const fn screen(&self) -> Screen {
        self.screen
    }

    #[must_use]
    pub const fn detail_tab(&self) -> DetailTab {
        self.detail_tab
    }

    #[must_use]
    pub fn bots(&self) -> &[BotConfig] {
        &self.bots
    }

    #[must_use]
    pub fn host(&self) -> &HostId {
        &self.host
    }

    #[must_use]
    pub fn target(&self) -> Option<&HostTarget> {
        self.target.as_ref()
    }

    #[must_use]
    pub fn selected_bot(&self) -> Option<&BotConfig> {
        let id = self.selected_bot_id.as_ref()?;
        self.bots.iter().find(|b| &b.id == id)
    }

    #[must_use]
    pub fn selected_bot_id(&self) -> Option<&BotId> {
        self.selected_bot_id.as_ref()
    }

    /// Returns `true` when switching the panel view to `bot_id` is currently blocked by unsaved
    /// Soul/Memory edits (either awaiting confirmation or explicitly declined by the user).
    #[must_use]
    pub fn is_panel_switch_blocked(&self, bot_id: &BotId, cx: &gpui::App) -> bool {
        self.selected_bot_id.as_ref() != Some(bot_id)
            && self.soul_memory.has_unsaved_edits(cx)
            && (self.pending_switch_bot.as_ref() == Some(bot_id)
                || self.panel_switch_dismissed_for.as_ref() == Some(bot_id))
    }

    #[must_use]
    pub fn session_meta_for(&self, bot_id: &BotId) -> Option<BotSessionMeta> {
        self.bots
            .iter()
            .find(|b| &b.id == bot_id)
            .map(BotSessionMeta::from_bot)
    }

    /// Updates the selectable projects for the currently bound host.
    pub fn set_available_projects(&mut self, projects: Vec<ProjectChoice>, cx: &mut Context<Self>) {
        if self.available_projects != projects {
            self.available_projects = projects;
            cx.notify();
        }
    }

    /// Updates available hosts and switches the daemon RPC target when viewing a different host.
    pub fn set_host_target(
        &mut self,
        host: HostId,
        target: Option<HostTarget>,
        hosts: Vec<(HostId, String, Option<HostTarget>)>,
        cx: &mut Context<Self>,
    ) {
        self.available_hosts = hosts;
        if self.rpc_is_mock {
            cx.notify();
            return;
        }
        let target_changed =
            self.host != host || (target.is_some() && self.target.as_ref() != target.as_ref());
        self.host = host;
        self.target.clone_from(&target);
        if target_changed {
            self.host_gen = self.host_gen.wrapping_add(1);
            self.detail_gen = self.detail_gen.wrapping_add(1);
            self.panel_switch_dismissed_for = None;
            // Cancel in-flight per-host tasks and reset busy flags so stale host responses
            // cannot mutate the newly selected host's state.
            self.detail_task = None;
            self.detail_in_flight = None;
            self.detail_loaded_scopes = None;
            self.open_chat_task = None;
            self.tidy_task = None;
            self.look_tasks.clear();
            self.soul_memory.look_around_running.clear();
            self.import_task = None;
            self.import_state.scanning = false;
            self.import_create_task = None;
            self.import_dialog.creating = false;
            self.import_dialog.scan_task = None;
            self.import_dialog.scanning = false;
            self.mutation_task = None;
            self.export_task = None;
            self.settings_save_task = None;
            self.patch_task = None;
            self.settings.patch_queue.clear();
            self.settings.extras_queue.clear();
            self.settings.extras_retry_after.clear();
            self.settings.extras_task = None;
            self.settings.extras_task_is_write = false;
            self.settings.models_task = None;
            self.settings.models_loading_for = None;
            self.settings.models_retry_after.clear();
            self.settings.agent_models = None;
            self.settings.agent_models_fetched_at = None;
            self.settings.models_error = None;
            self.sessions_task = None;
            self.item_task = None;
            self.mark_items_seen_task = None;
            self.memory_task = None;
            self.topic_read_task = None;
            self.soul_memory.topic_loading = false;
            self.connector_task = None;
            self.oauth_file_task = None;
            self.tools_task = None;
            self.tools_status_task = None;
            self.oauth_check_tasks.clear();
            self.oauth_cancel_tasks.clear();
            self.oauth_poll_tasks.clear();
            self.avatar_task = None;
            self.busy = false;
            self.chats.opening = false;
            self.chats.loading = false;
            self.items.cancel_tasks_on_switch();
            self.items.stopping_sessions.clear();
            self.items.clear_all_seen();
            self.items.items_cache.clear();
            self.items.upcoming_cache.clear();
            self.soul_memory.suggestions_cache.clear();
            self.connectors.statuses_cache.clear();
            self.connectors.access_requests_cache.clear();
            self.settings.avatar_stamp_cache.clear();
            self.soul_memory.busy = false;
            self.soul_memory.tidy_running = false;
            self.settings.clear_saving();
            self.settings.runtime_change_notice = None;
            self.settings.sched_editing_id = None;
            self.connectors.busy = false;
            self.tools.busy = false;
            self.rpc = daemon_bot_rpc_for_host(&self.host, target);
            self.unsupported = None;
            self.selected_bot_id = None;
            self.pending_switch_bot = None;
            self.bots.clear();
            self.bots_loaded_at_ms = None;
            self.bot_sessions.clear();
            self.all_open_items.clear();
            self.all_connector_statuses.clear();
            self.all_access_requests.clear();
            self.items.clear_items();
            self.items.open_uid = None;
            self.items.editing_item_uid = None;
            self.items.expanded_item_uid = None;
            self.items.look_error = None;
            self.items.snooze_pick = None;
            self.items.cancel_ask = None;
            self.items.stale_confirm = None;
            self.items.selected.clear();
            self.items.upcoming = None;
            self.connectors.bot_statuses.clear();
            self.connectors.bot_access_requests.clear();
            self.connectors.composio_connections.clear();
            self.connectors.default_tracker_bots = krill_proto::bots::DefaultTrackerBots::default();
            self.tools.relay_status = None;
            self.tools.mcp_oauth_states.clear();
            self.reload_needed = false;
            self.connectors.page = None;
            self.connectors.adding = None;
            self.connectors.add_rail = 0;
            self.connectors.synced_bot_id = None;
            self.connectors.needs_sync_from_bot = true;
            clear_input_on_window(&mut self.connectors.add_search, self.window_handle, cx);
            self.clear_connector_inputs_on_bot_switch(cx);
            self.clear_tool_inputs_on_bot_switch(cx);
            self.soul_memory.set_loaded(String::new(), String::new());
            self.soul_memory.suggestions.clear();
            self.soul_memory.selected_topic = None;
            self.settings.synced_bot_id = None;
            self.settings.loaded_bot = None;
            self.settings.needs_sync_from_bot = true;
            self.settings.force_sync = false;
            self.settings.schedules.clear();
            for slot in [
                &mut self.settings.name_input,
                &mut self.settings.desc_input,
                &mut self.settings.emoji_input,
                &mut self.settings.model_input,
                &mut self.settings.workspace_input,
                &mut self.settings.sched_name_input,
                &mut self.settings.sched_cron_input,
                &mut self.settings.sched_prompt_input,
                &mut self.settings.sched_tz_input,
            ] {
                clear_input_on_window(slot, self.window_handle, cx);
            }
            self.settings.avatar_cache.clear();
            self.settings.extras.clear();
            self.settings.reset_pages();
            self.group_panel.all_items.clear();
            self.invalidate_group_panel_items();
            self.reload(cx);
        } else {
            cx.notify();
        }
    }

    /// The current host's name as the host list shows it.
    fn host_label(&self) -> String {
        self.available_hosts
            .iter()
            .find(|(id, _, _)| id == &self.host)
            .map(|(_, label, _)| label.clone())
            .or_else(|| self.host.remote_id().map(str::to_owned))
            .unwrap_or_else(|| {
                text::HOST_LOCAL
                    .mac_or(crate::i18n::catalog::other_os::HOST_LOCAL)
                    .get()
                    .to_owned()
            })
    }

    /// Banner text for failed loads: each message once, naming the host when there are several.
    fn load_error(&self, errors: &[String]) -> SharedString {
        let joined = join_errors(errors);
        if self.available_hosts.len() > 1 {
            format!("{}: {joined}", self.host_label()).into()
        } else {
            joined.into()
        }
    }

    #[must_use]
    pub fn attention_count(&self) -> usize {
        self.sidebar_snapshot().attention
    }

    pub fn on_hide(&mut self, cx: &mut Context<Self>) {
        self.armed_delete_bot = None;
        self.soul_memory.armed_forget = None;
        self.pending_switch_bot = None;
        self.panel_switch_dismissed_for = None;
        self.oauth_poll_tasks.clear();
        self.items.upcoming_poll = None;
        self.import_dialog.picture.cancel_running_generation();
        cx.notify();
    }

    #[must_use]
    pub fn has_upcoming_poll(&self) -> bool {
        self.items.upcoming_poll.is_some()
    }

    pub fn pause_upcoming_poll(&mut self) {
        self.items.upcoming_poll = None;
    }

    pub fn resume_upcoming_poll_if_needed(&mut self, cx: &mut Context<Self>) {
        if self.group_panel.active || self.detail_tab == DetailTab::Items {
            self.ensure_upcoming_poll(cx);
        }
    }

    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        self.armed_delete_bot = None;
        self.soul_memory.armed_forget = None;
        self.pending_switch_bot = None;
        self.panel_switch_dismissed_for = None;
        self.memory_task = None;
        self.tidy_task = None;
        self.look_tasks.clear();
        self.topic_read_task = None;
        self.soul_memory.topic_loading = false;
        self.soul_memory.busy = false;
        self.soul_memory.tidy_running = false;
        self.soul_memory.look_around_running.clear();
        self.error = None;
        self.notice = None;
        if !self.bots.is_empty() {
            self.screen = Screen::Detail;
        }
        self.reload(cx);
    }

    /// Rows and attention total for the main window sidebar's Bots section.
    #[must_use]
    pub fn sidebar_snapshot(&self) -> SidebarSnapshot {
        rpc::sidebar_snapshot_on(
            &self.host,
            &self.bots,
            &self.all_open_items,
            &self.all_access_requests,
            &self.bot_sessions,
        )
    }

    pub(super) fn emit_badge(&self, cx: &mut Context<Self>) {
        if self.bots_loaded_at_ms.is_none() {
            return;
        }
        let snapshot = self.sidebar_snapshot();
        cx.emit(BadgeChanged {
            host: self.host.clone(),
            attention_count: snapshot.attention,
            bots: snapshot.bots,
        });
    }

    pub(super) fn emit_sessions_changed(&self, cx: &mut Context<Self>) {
        if self.bots_loaded_at_ms.is_none() {
            return;
        }
        let mut sessions = BTreeMap::new();
        for summary in &self.bot_sessions {
            if let Some(bot) = self.bots.iter().find(|b| b.id == summary.bot_id)
                && krill_proto::bots::session_belongs_to_bot(
                    bot.created_at_ms,
                    summary.created_at_ms,
                )
            {
                sessions.insert(summary.session_id, BotSessionMeta::from_bot(bot));
            }
        }
        cx.emit(SessionsChanged {
            host: self.host.clone(),
            sessions,
        });
    }

    #[must_use]
    pub(super) fn sessions_for_bot(&self, bot_id: &BotId) -> Vec<&BotSessionSummary> {
        let bot_created = self
            .bots
            .iter()
            .find(|b| &b.id == bot_id)
            .map_or(0, |b| b.created_at_ms);
        self.bot_sessions
            .iter()
            .filter(|s| {
                &s.bot_id == bot_id
                    && krill_proto::bots::session_belongs_to_bot(bot_created, s.created_at_ms)
            })
            .collect()
    }

    /// Loads bots list, open items, connector statuses, access requests, tool relay status, and sessions.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_gen = self.load_gen.wrapping_add(1);
        let generation = self.load_gen;
        let req_host = self.host.clone();
        let rpc = self.rpc.clone();
        let target = (!self.rpc_is_mock)
            .then(|| {
                self.target.clone().or_else(|| {
                    self.host
                        .is_local()
                        .then(|| HostTarget::local_dev().ok())
                        .flatten()
                })
            })
            .flatten();
        let host_name = self.host_label();
        self.loading = true;
        self.reload_needed = false;
        self.settings.extras_retry_after.clear();
        self.settings.models_retry_after.clear();
        self.error = None;
        self.notice = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let reqs = [
                        BotRpcRequest::ListBots,
                        BotRpcRequest::ListItems {
                            bot_id: None,
                            include_closed: false,
                        },
                        BotRpcRequest::ConnectorStatus { bot_id: None },
                        BotRpcRequest::ListAccessRequests { bot_id: None },
                        BotRpcRequest::ToolRelayStatus,
                        BotRpcRequest::ListBotSessions { bot_id: None },
                    ];
                    let mut replies =
                        call_checked_batch_on(target.as_ref(), &rpc, &reqs, Some(&host_name))?
                            .into_iter();
                    let BotRpcResponse::Bots(bots) = replies
                        .next()
                        .unwrap_or_else(|| Err(rpc::unexpected_response_error()))?
                    else {
                        return Err(rpc::unexpected_response_error());
                    };
                    let mut warnings = Vec::new();
                    let open_items = match replies.next().unwrap_or(Ok(BotRpcResponse::Ok)) {
                        Ok(BotRpcResponse::Items(list)) => Some(list),
                        Ok(BotRpcResponse::Ok) => Some(Vec::new()),
                        Ok(_) => {
                            warnings.push(rpc::unexpected_response_error());
                            None
                        }
                        Err(e) => {
                            warnings.push(e);
                            None
                        }
                    };
                    let statuses = match replies.next().unwrap_or(Ok(BotRpcResponse::Ok)) {
                        Ok(BotRpcResponse::ConnectorStatuses(list)) => Some(list),
                        Ok(BotRpcResponse::Ok) => Some(Vec::new()),
                        Ok(_) => {
                            warnings.push(rpc::unexpected_response_error());
                            None
                        }
                        Err(e) => {
                            warnings.push(e);
                            None
                        }
                    };
                    let access = match replies.next().unwrap_or(Ok(BotRpcResponse::Ok)) {
                        Ok(BotRpcResponse::AccessRequests(list)) => Some(list),
                        Ok(BotRpcResponse::Ok) => Some(Vec::new()),
                        Ok(_) => {
                            warnings.push(rpc::unexpected_response_error());
                            None
                        }
                        Err(e) => {
                            warnings.push(e);
                            None
                        }
                    };
                    let relay = match replies.next().unwrap_or(Ok(BotRpcResponse::Ok)) {
                        Ok(BotRpcResponse::ToolRelayStatus(st)) => Some(st),
                        Ok(_) => None,
                        Err(e) => {
                            warnings.push(e);
                            None
                        }
                    };
                    let sessions = match replies.next().unwrap_or(Ok(BotRpcResponse::Ok)) {
                        Ok(BotRpcResponse::BotSessions(list)) => Some(list),
                        Ok(_) => None,
                        Err(e) => {
                            warnings.push(e);
                            None
                        }
                    };
                    Ok::<_, String>((
                        bots, open_items, statuses, access, relay, sessions, warnings,
                    ))
                })
                .await;

            this.update(cx, |this, cx| {
                if this.load_gen != generation || this.host != req_host {
                    return;
                }
                this.loading = false;
                match outcome {
                    Ok((bots, open_items, statuses, access, relay, sessions, warnings)) => {
                        let was_initial = this.bots_loaded_at_ms.is_none();
                        this.unsupported = None;
                        this.bots = bots;
                        this.bots_loaded_at_ms = Some(now_unix_ms());
                        if let Some(list) = open_items {
                            this.all_open_items = list;
                        }
                        if let Some(list) = statuses {
                            this.all_connector_statuses = list;
                        }
                        if let Some(list) = access {
                            this.all_access_requests = list;
                        }
                        if let Some(st) = relay {
                            this.tools.relay_status = Some(st);
                        }
                        if let Some(list) = sessions {
                            this.bot_sessions = list;
                        }
                        if !warnings.is_empty() {
                            this.error = Some(this.load_error(&warnings));
                        }
                        let still_valid = this
                            .selected_bot_id
                            .as_ref()
                            .is_some_and(|id| this.bots.iter().any(|b| &b.id == id));
                        // A bot page keeps its bot (an empty body beats another bot's).
                        if !still_valid && this.mode == Mode::Modal {
                            this.selected_bot_id = this.bots.first().map(|b| b.id.clone());
                        }
                        let effective_valid = this
                            .selected_bot_id
                            .as_ref()
                            .is_some_and(|id| this.bots.iter().any(|b| &b.id == id));
                        this.emit_badge(cx);
                        this.emit_sessions_changed(cx);
                        if this.group_panel.active {
                            this.refresh_group_panel_items(cx);
                        }
                        if effective_valid && let Some(bot_id) = this.selected_bot_id.clone() {
                            if let Some(cfg) = this.bots.iter().find(|b| b.id == bot_id).cloned() {
                                this.soul_memory.sync_config_from_bot_if_clean(&cfg, cx);
                                this.settings.sync_from_bot_if_clean(&cfg, cx);
                            }
                            let mut want = this.detail_scope_for_tab(this.detail_tab);
                            if (want & DETAIL_SCOPE_AVATAR) != 0
                                && !this.needs_avatar_fetch(&bot_id)
                            {
                                want &= !DETAIL_SCOPE_AVATAR;
                            }
                            let active_or_done = this
                                .detail_in_flight
                                .as_ref()
                                .filter(|(id, _)| id == &bot_id)
                                .map_or(0, |(_, s)| *s)
                                | this
                                    .detail_loaded_scopes
                                    .as_ref()
                                    .filter(|(id, _)| id == &bot_id)
                                    .map_or(0, |(_, s)| *s);
                            if was_initial && (active_or_done & (want & !DETAIL_SCOPE_AVATAR)) != 0
                            {
                                // Initial panel open already launched or completed the tab's core
                                // detail batch before ListBots returned; only fetch newly discovered
                                // avatar or missing scopes instead of duplicating the full batch.
                                let missing = want & !active_or_done;
                                if missing != 0 {
                                    let merged = missing
                                        | this
                                            .detail_in_flight
                                            .as_ref()
                                            .filter(|(id, _)| id == &bot_id)
                                            .map_or(0, |(_, s)| *s);
                                    this.load_selected_bot_detail_scope(bot_id, merged, cx);
                                }
                            } else {
                                this.detail_loaded_scopes = None;
                                this.load_selected_bot_detail(bot_id, cx);
                            }
                        } else if std::mem::take(&mut this.reload_needed)
                            && this.selected_bot_id.is_some()
                            && this.unsupported.is_none()
                        {
                            this.reload(cx);
                            return;
                        }
                    }
                    // An older krilld without bots is a state to explain, not an error.
                    Err(err) => {
                        this.reload_needed = false;
                        match unsupported_version(&err) {
                            Some(version) => {
                                this.unsupported = Some(version.to_owned().into());
                                this.bots.clear();
                            }
                            None => this.error = Some(this.load_error(&[err])),
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Edits a bot switch would drop: Soul/Memory/topic drafts, and in the modal the unsaved
    /// Bot Settings form too (the panel saves each setting as it changes) (DESK-5).
    pub(super) fn has_unsaved_switch_edits(&self, cx: &gpui::App) -> bool {
        self.soul_memory.has_unsaved_edits(cx)
            || (self.mode == Mode::Modal && self.settings.has_dirty_edits(cx))
    }

    pub fn select_bot(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.selected_bot_id.as_ref() != Some(&bot_id) && self.has_unsaved_switch_edits(cx) {
            self.panel_switch_dismissed_for = None;
            self.pending_switch_bot = Some(bot_id);
            cx.notify();
            return;
        }
        self.confirm_select_bot(bot_id, cx);
    }

    fn reset_per_bot_state_for_switch(
        &mut self,
        leaving: Option<&BotId>,
        entering: Option<&BotId>,
        cx: &mut Context<Self>,
    ) {
        self.armed_delete_bot = None;
        self.soul_memory.armed_forget = None;
        self.soul_memory.discard_unsaved_edits();
        self.soul_memory.selected_topic = None;
        self.soul_memory.reset_for_bot_switch();
        self.pending_switch_bot = None;
        self.panel_switch_dismissed_for = None;
        if let Some(prev_id) = leaving {
            self.items.clear_seen_for(prev_id);
        }
        if let Some(next_id) = entering {
            self.items.clear_seen_for(next_id);
        }
        // Cancel in-flight per-bot tasks so late responses from the previous bot cannot
        // overwrite the newly selected bot's state (UB-20, UB-29).
        self.memory_task = None;
        self.tidy_task = None;
        self.topic_read_task = None;
        self.settings_save_task = None;
        // Keep `self.patch_task` alive across bot switches so rapid queued patches in
        // `settings.patch_queue` still finish persisting (`start_patch_update` and
        // `start_remove_members` gate UI sync by `same_bot` and `req_host`).
        self.item_task = None;
        self.open_chat_task = None;
        self.sessions_task = None;
        self.mark_items_seen_task = None;
        self.connector_task = None;
        self.oauth_file_task = None;
        self.tools_task = None;
        self.avatar_task = None;
        self.chats.loading = false;
        self.chats.opening = false;
        self.soul_memory.busy = false;
        self.soul_memory.tidy_running = false;
        self.settings.clear_saving();
        self.settings.runtime_change_notice = None;
        self.settings.sched_editing_id = None;
        self.connectors.busy = false;
        self.tools.busy = false;
        self.items.cancel_tasks_on_switch();
        // Home's items, open item, filter, folds, dialogs and look error belong to the last bot.
        // Hydrate per-bot SWR caches immediately on switch; clear stale previous-bot data on cache miss.
        if let Some(next_id) = entering {
            if !self.items.restore_cached(next_id) {
                self.items.clear_items();
            }
            self.items.upcoming = self.items.upcoming_cache.get(next_id).cloned();
            self.soul_memory.suggestions = self
                .soul_memory
                .suggestions_cache
                .get(next_id)
                .cloned()
                .unwrap_or_default();
            self.connectors.bot_statuses = self
                .connectors
                .statuses_cache
                .get(next_id)
                .cloned()
                .unwrap_or_default();
            self.connectors.bot_access_requests = self
                .connectors
                .access_requests_cache
                .get(next_id)
                .cloned()
                .unwrap_or_default();
        } else {
            self.items.clear_items();
            self.items.upcoming = None;
            self.soul_memory.set_loaded(String::new(), String::new());
            self.soul_memory.suggestions.clear();
            self.connectors.bot_statuses.clear();
            self.connectors.bot_access_requests.clear();
        }
        self.connectors.composio_connections.clear();
        self.items.open_uid = None;
        self.items.editing_item_uid = None;
        self.items.expanded_item_uid = None;
        self.items.status_filter = None;
        self.items.folds.clear();
        self.items.group_shown.clear();
        self.items.look_error = None;
        self.items.snooze_pick = None;
        self.items.cancel_ask = None;
        self.items.stale_confirm = None;
        self.items.selected.clear();
        self.detail_in_flight = None;
        self.detail_loaded_scopes = None;
        self.connectors.page = None;
        self.connectors.adding = None;
        self.connectors.add_rail = 0;
        clear_input_on_window(&mut self.connectors.add_search, self.window_handle, cx);
        // Clear unsaved secret/credential inputs across bot switches (UB-47).
        self.clear_connector_inputs_on_bot_switch(cx);
        self.clear_tool_inputs_on_bot_switch(cx);
        // Reset per-bot settings pages, inline rename, and quick-add drafts so switching bots
        // never leaks previous-bot state or renames the new bot. Cancel read-only extras fetches
        // on switch, while keeping in-flight or queued `UpdateBotSettingsExtras` writes alive
        // (like `self.patch_task`) so mutations finish persisting instead of being silently aborted.
        self.settings.reset_pages();
        if !self.settings.extras_task_is_write && self.settings.extras_queue.is_empty() {
            self.settings.extras_task = None;
        }
    }

    pub fn confirm_select_bot(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        self.armed_delete_bot = None;
        self.soul_memory.armed_forget = None;
        self.soul_memory.discard_unsaved_edits();
        self.soul_memory.selected_topic = None;
        self.pending_switch_bot = None;
        self.panel_switch_dismissed_for = None;
        self.error = None;
        self.notice = None;
        if self.selected_bot_id.as_ref() != Some(&bot_id) {
            let prev_id = self.selected_bot_id.clone();
            self.reset_per_bot_state_for_switch(prev_id.as_ref(), Some(&bot_id), cx);
        }
        self.selected_bot_id = Some(bot_id.clone());
        self.screen = Screen::Detail;
        self.connectors.needs_sync_from_bot = true;
        self.settings.needs_sync_from_bot = true;
        self.load_selected_bot_detail(bot_id, cx);
        if self.detail_tab == DetailTab::ToolsSharing {
            self.resume_pending_mcp_oauth_polls(cx);
        }
        cx.notify();
    }

    pub fn set_detail_tab(&mut self, tab: DetailTab, cx: &mut Context<Self>) {
        self.armed_delete_bot = None;
        self.soul_memory.armed_forget = None;
        self.error = None;
        self.notice = None;
        self.screen = Screen::Detail;
        self.detail_tab = tab;
        if tab == DetailTab::Connectors {
            self.connectors.needs_sync_from_bot = true;
        }
        if tab == DetailTab::Settings {
            self.settings.needs_sync_from_bot = true;
        }
        if tab == DetailTab::ToolsSharing {
            self.refresh_tool_relay_status(cx);
        } else if let Some(bot_id) = self.selected_bot_id.clone() {
            let mut need = self.detail_scope_for_tab(tab);
            if (need & DETAIL_SCOPE_AVATAR) != 0 && !self.needs_avatar_fetch(&bot_id) {
                need &= !DETAIL_SCOPE_AVATAR;
            }
            let loaded = self
                .detail_loaded_scopes
                .as_ref()
                .filter(|(id, _)| id == &bot_id)
                .map_or(0, |(_, s)| *s);
            let in_flight = self
                .detail_in_flight
                .as_ref()
                .filter(|(id, _)| id == &bot_id)
                .map_or(0, |(_, s)| *s);
            let missing = need & !(loaded | in_flight);
            if missing != 0 {
                self.load_selected_bot_detail_scope(bot_id, missing | in_flight, cx);
            }
        }
        cx.notify();
    }

    /// New bot always opens Orca's dialog over the workspace.
    #[expect(
        clippy::unused_self,
        reason = "kept as a method for the modal's buttons"
    )]
    pub fn open_create(&mut self, cx: &mut Context<Self>) {
        cx.emit(RequestNewBot);
    }

    pub fn open_import(&mut self, cx: &mut Context<Self>) {
        if self.mode == Mode::Panel {
            cx.emit(RequestImport);
            return;
        }
        self.armed_delete_bot = None;
        self.pending_switch_bot = None;
        self.panel_switch_dismissed_for = None;
        self.memory_task = None;
        self.tidy_task = None;
        self.look_tasks.clear();
        self.topic_read_task = None;
        self.soul_memory.topic_loading = false;
        self.soul_memory.busy = false;
        self.soul_memory.tidy_running = false;
        self.soul_memory.look_around_running.clear();
        self.error = None;
        self.notice = None;
        self.screen = Screen::Import;
        self.reset_import_dialog(cx);
        cx.notify();
    }

    const fn detail_scope_for_tab(&self, tab: DetailTab) -> u8 {
        match (self.mode, tab) {
            (Mode::Panel, DetailTab::Items) => DETAIL_SCOPE_HOME | DETAIL_SCOPE_AVATAR,
            (Mode::Modal, DetailTab::Items) => {
                DETAIL_SCOPE_HOME | DETAIL_SCOPE_SOUL_MEMORY | DETAIL_SCOPE_AVATAR
            }
            (_, DetailTab::SoulMemory) => DETAIL_SCOPE_SOUL_MEMORY,
            (_, DetailTab::Connectors) => DETAIL_SCOPE_CONNECTORS,
            (_, DetailTab::ToolsSharing) => DETAIL_SCOPE_TOOLS,
            (_, DetailTab::Settings) => {
                DETAIL_SCOPE_SOUL_MEMORY | DETAIL_SCOPE_CONNECTORS | DETAIL_SCOPE_AVATAR
            }
        }
    }

    fn needs_avatar_fetch(&self, bot_id: &BotId) -> bool {
        let Some(cfg) = self.bots.iter().find(|b| &b.id == bot_id) else {
            return false;
        };
        if avatar::Avatar::of(cfg) != avatar::Avatar::Upload {
            return false;
        }
        !(self.settings.avatar_cache.contains_key(bot_id)
            && self.settings.avatar_stamp_cache.get(bot_id) == Some(&cfg.updated_at_ms))
    }

    pub(super) fn load_selected_bot_detail(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        let scope = self.detail_scope_for_tab(self.detail_tab);
        self.load_selected_bot_detail_scope(bot_id, scope, cx);
    }

    pub(super) fn load_selected_bot_detail_scope(
        &mut self,
        bot_id: BotId,
        scope: u8,
        cx: &mut Context<Self>,
    ) {
        if self.unsupported.is_some() {
            return;
        }
        let bot_cfg = self.bots.iter().find(|b| b.id == bot_id).cloned();
        let avatar_stamp = bot_cfg.as_ref().map(|b| b.updated_at_ms);
        let fetch_avatar = (scope & DETAIL_SCOPE_AVATAR) != 0 && self.needs_avatar_fetch(&bot_id);
        let composio_enabled = (scope & DETAIL_SCOPE_CONNECTORS) != 0
            && bot_cfg
                .as_ref()
                .is_some_and(|b| b.connectors.composio.enabled);
        let effective_scope =
            (scope & !DETAIL_SCOPE_AVATAR) | if fetch_avatar { DETAIL_SCOPE_AVATAR } else { 0 };
        if effective_scope == 0 {
            return;
        }
        self.detail_gen = self.detail_gen.wrapping_add(1);
        let generation = self.detail_gen;
        let req_host = self.host.clone();
        let rpc = self.rpc.clone();
        let target = (!self.rpc_is_mock)
            .then(|| {
                self.target.clone().or_else(|| {
                    self.host
                        .is_local()
                        .then(|| HostTarget::local_dev().ok())
                        .flatten()
                })
            })
            .flatten();
        let host_name = self.host_label();

        if let Some(cfg) = &bot_cfg {
            self.soul_memory.sync_config_from_bot_if_clean(cfg, cx);
            self.settings.sync_from_bot_if_clean(cfg, cx);
        }

        self.detail_in_flight = Some((bot_id.clone(), effective_scope));

        self.detail_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let mut reqs = Vec::new();
                    let push_req = |reqs: &mut Vec<BotRpcRequest>, req: BotRpcRequest| {
                        let idx = reqs.len();
                        reqs.push(req);
                        idx
                    };

                    let (items_idx, sessions_idx, suggestions_idx, upcoming_idx) =
                        if (effective_scope & DETAIL_SCOPE_HOME) != 0 {
                            (
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::ListItems {
                                        bot_id: Some(bot_id_bg.clone()),
                                        include_closed: true,
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::ListBotSessions { bot_id: None },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::ListSuggestions {
                                        bot_id: Some(bot_id_bg.clone()),
                                        include_dismissed: false,
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::GetBotUpcoming {
                                        bot_id: bot_id_bg.clone(),
                                    },
                                )),
                            )
                        } else {
                            (None, None, None, None)
                        };

                    let (soul_idx, memory_idx, history_idx, tidy_idx, topics_idx) =
                        if (effective_scope & DETAIL_SCOPE_SOUL_MEMORY) != 0 {
                            (
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::GetSoul {
                                        bot_id: bot_id_bg.clone(),
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::GetMemory {
                                        bot_id: bot_id_bg.clone(),
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::GetMemoryHistory {
                                        bot_id: bot_id_bg.clone(),
                                        limit: Some(25),
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::GetMemoryTidyStatus {
                                        bot_id: bot_id_bg.clone(),
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::ListMemoryTopics {
                                        bot_id: bot_id_bg.clone(),
                                    },
                                )),
                            )
                        } else {
                            (None, None, None, None, None)
                        };

                    let (statuses_idx, access_idx, tracker_idx, composio_idx) =
                        if (effective_scope & DETAIL_SCOPE_CONNECTORS) != 0 {
                            (
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::ConnectorStatus {
                                        bot_id: Some(bot_id_bg.clone()),
                                    },
                                )),
                                Some(push_req(
                                    &mut reqs,
                                    BotRpcRequest::ListAccessRequests {
                                        bot_id: Some(bot_id_bg.clone()),
                                    },
                                )),
                                Some(push_req(&mut reqs, BotRpcRequest::GetDefaultTrackerBots)),
                                composio_enabled.then(|| {
                                    push_req(
                                        &mut reqs,
                                        BotRpcRequest::ListComposioConnections {
                                            bot_id: bot_id_bg.clone(),
                                        },
                                    )
                                }),
                            )
                        } else {
                            (None, None, None, None)
                        };

                    let relay_idx = ((effective_scope & DETAIL_SCOPE_TOOLS) != 0)
                        .then(|| push_req(&mut reqs, BotRpcRequest::ToolRelayStatus));

                    let avatar_idx = fetch_avatar.then(|| {
                        push_req(&mut reqs, BotRpcRequest::GetBotAvatar { bot_id: bot_id_bg })
                    });

                    let mut slots: Vec<Result<BotRpcResponse, String>> =
                        match call_checked_batch_on(target.as_ref(), &rpc, &reqs, Some(&host_name))
                        {
                            Ok(list) => list,
                            Err(err) => vec![Err(err); reqs.len()],
                        };
                    let mut take = |idx: usize| -> Result<BotRpcResponse, String> {
                        slots.get_mut(idx).map_or_else(
                            || Err(rpc::unexpected_response_error()),
                            |slot| std::mem::replace(slot, Ok(BotRpcResponse::Ok)),
                        )
                    };

                    let items_res = items_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::Items(list)) => Ok(list),
                        Ok(BotRpcResponse::Ok) => Ok(Vec::new()),
                        Ok(_) => Err(rpc::unexpected_response_error()),
                        Err(e) => Err(e),
                    });
                    let soul_res = soul_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::Text(t)) => Ok(Some(t)),
                        Ok(BotRpcResponse::Ok) => Ok(None),
                        Ok(_) => Err(rpc::unexpected_response_error()),
                        Err(e) => Err(e),
                    });
                    let memory_res = memory_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::Text(t)) => Ok(Some(t)),
                        Ok(BotRpcResponse::Ok) => Ok(None),
                        Ok(_) => Err(rpc::unexpected_response_error()),
                        Err(e) => Err(e),
                    });
                    let statuses_res = statuses_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::ConnectorStatuses(list)) => Ok(list),
                        Ok(BotRpcResponse::Ok) => Ok(Vec::new()),
                        Ok(_) => Err(rpc::unexpected_response_error()),
                        Err(e) => Err(e),
                    });
                    let access_res = access_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::AccessRequests(list)) => Ok(list),
                        Ok(BotRpcResponse::Ok) => Ok(Vec::new()),
                        Ok(_) => Err(rpc::unexpected_response_error()),
                        Err(e) => Err(e),
                    });
                    let relay_res = relay_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::ToolRelayStatus(st)) => Ok(Some(st)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let sessions_res = sessions_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::BotSessions(list)) => Ok(Some(list)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let suggestions_res = suggestions_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::Suggestions(list)) => Ok(Some(list)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let history_res = history_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::MemoryHistory(list)) => Ok(Some(list)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let tidy_status_res = tidy_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::MemoryTidyStatus(st)) => Ok(Some(st)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let topics_res = topics_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::MemoryTopics(list)) => Ok(Some(list)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let tracker_res = tracker_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::DefaultTrackerBots(d)) => Ok(Some(d)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let upcoming = match upcoming_idx {
                        Some(idx) => match take(idx) {
                            Ok(BotRpcResponse::Upcoming(up)) => UpcomingFetch::Loaded(up),
                            _ => UpcomingFetch::Missing,
                        },
                        None => UpcomingFetch::Skipped,
                    };
                    let composio_res = composio_idx.map(|idx| match take(idx) {
                        Ok(BotRpcResponse::ComposioConnections(list)) => Ok(Some(list)),
                        Ok(_) => Ok(None),
                        Err(e) => Err(e),
                    });
                    let avatar_img = avatar_idx.and_then(|idx| match take(idx) {
                        Ok(BotRpcResponse::BotAvatar(data)) => decode_png_avatar(&data.png_bytes)
                            .ok()
                            .map(|img| (img, avatar_stamp.unwrap_or(0))),
                        _ => None,
                    });

                    DetailBundle {
                        items_res,
                        soul_res,
                        memory_res,
                        statuses_res,
                        access_res,
                        relay_res,
                        sessions_res,
                        suggestions_res,
                        history_res,
                        tidy_status_res,
                        topics_res,
                        tracker_res,
                        composio_res,
                        avatar_img,
                        upcoming,
                    }
                })
                .await;

            this.update(cx, |this, cx| {
                if this.detail_gen != generation
                    || this.host != req_host
                    || this.selected_bot_id.as_ref() != Some(&bot_id)
                {
                    return;
                }
                this.detail_in_flight = None;
                let prev_scopes = this
                    .detail_loaded_scopes
                    .as_ref()
                    .filter(|(id, _)| id == &bot_id)
                    .map_or(0, |(_, s)| *s);
                // Only record scope bits whose required RPCs succeeded so failed detail loads
                // retry when the user switches tabs away and back (`BOT-14`).
                let mut succeeded_scopes = 0u8;
                if (effective_scope & DETAIL_SCOPE_HOME) != 0
                    && loaded.items_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.sessions_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.suggestions_res.as_ref().is_none_or(Result::is_ok)
                {
                    succeeded_scopes |= DETAIL_SCOPE_HOME;
                }
                if (effective_scope & DETAIL_SCOPE_SOUL_MEMORY) != 0
                    && loaded.soul_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.memory_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.history_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.tidy_status_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.topics_res.as_ref().is_none_or(Result::is_ok)
                {
                    succeeded_scopes |= DETAIL_SCOPE_SOUL_MEMORY;
                }
                if (effective_scope & DETAIL_SCOPE_CONNECTORS) != 0
                    && loaded.statuses_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.access_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.tracker_res.as_ref().is_none_or(Result::is_ok)
                    && loaded.composio_res.as_ref().is_none_or(Result::is_ok)
                {
                    succeeded_scopes |= DETAIL_SCOPE_CONNECTORS;
                }
                if (effective_scope & DETAIL_SCOPE_TOOLS) != 0
                    && loaded.relay_res.as_ref().is_none_or(Result::is_ok)
                {
                    succeeded_scopes |= DETAIL_SCOPE_TOOLS;
                }
                if (effective_scope & DETAIL_SCOPE_AVATAR) != 0 && loaded.avatar_img.is_some() {
                    succeeded_scopes |= DETAIL_SCOPE_AVATAR;
                }
                this.detail_loaded_scopes = Some((bot_id.clone(), prev_scopes | succeeded_scopes));

                let mut errors = Vec::new();
                let items_ok = match loaded.items_res {
                    Some(Ok(items)) => {
                        this.items.set_items_for_bot(&bot_id, items);
                        true
                    }
                    Some(Err(e)) => {
                        errors.push(e);
                        false
                    }
                    None => false,
                };
                if loaded.soul_res.is_some() || loaded.memory_res.is_some() {
                    let soul_opt = match loaded.soul_res {
                        Some(Ok(val)) => val,
                        Some(Err(e)) => {
                            errors.push(e);
                            None
                        }
                        None => None,
                    };
                    let mem_opt = match loaded.memory_res {
                        Some(Ok(val)) => val,
                        Some(Err(e)) => {
                            errors.push(e);
                            None
                        }
                        None => None,
                    };
                    // Preserve existing SOUL/MEMORY text when either section failed to load.
                    this.soul_memory
                        .apply_loaded_sections(&bot_id, soul_opt, mem_opt, cx);
                }

                let mut statuses_ok = false;
                if let Some(res) = loaded.statuses_res {
                    match res {
                        Ok(statuses) => {
                            this.connectors
                                .statuses_cache
                                .insert(bot_id.clone(), statuses.clone());
                            this.connectors.bot_statuses = statuses;
                            statuses_ok = true;
                        }
                        Err(e) => errors.push(e),
                    }
                }
                let mut access_ok = false;
                if let Some(res) = loaded.access_res {
                    match res {
                        Ok(access) => {
                            this.connectors
                                .access_requests_cache
                                .insert(bot_id.clone(), access.clone());
                            this.connectors.bot_access_requests = access;
                            access_ok = true;
                        }
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.relay_res {
                    match res {
                        Ok(Some(st)) => this.tools.relay_status = Some(st),
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.sessions_res {
                    match res {
                        Ok(Some(list)) => {
                            this.bot_sessions = list;
                            this.emit_sessions_changed(cx);
                        }
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.suggestions_res {
                    match res {
                        Ok(Some(list)) => {
                            this.soul_memory
                                .suggestions_cache
                                .insert(bot_id.clone(), list.clone());
                            this.soul_memory.suggestions = list;
                        }
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.history_res {
                    match res {
                        Ok(Some(list)) => this.soul_memory.memory_history = list,
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.tidy_status_res {
                    match res {
                        Ok(Some(st)) => this.soul_memory.tidy_status = Some(st),
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.topics_res {
                    match res {
                        Ok(Some(list)) => this.soul_memory.memory_topics = list,
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.tracker_res {
                    match res {
                        Ok(Some(d)) => this.connectors.default_tracker_bots = d,
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some(res) = loaded.composio_res {
                    match res {
                        Ok(Some(c)) => this.connectors.composio_connections = c,
                        Ok(None) => {}
                        Err(e) => errors.push(e),
                    }
                }
                if let Some((img, stamp)) = loaded.avatar_img {
                    this.settings.avatar_cache.insert(bot_id.clone(), img);
                    this.settings
                        .avatar_stamp_cache
                        .insert(bot_id.clone(), stamp);
                }
                match loaded.upcoming {
                    UpcomingFetch::Loaded(up) => {
                        this.items.upcoming_cache.insert(bot_id.clone(), up.clone());
                        this.items.upcoming = Some(up);
                    }
                    UpcomingFetch::Missing => {
                        this.items.upcoming = None;
                    }
                    UpcomingFetch::Skipped => {}
                }

                this.connectors.needs_sync_from_bot = true;
                if let Some(version) = errors.iter().find_map(|e| unsupported_version(e)) {
                    this.unsupported = Some(version.to_owned().into());
                } else if !errors.is_empty() {
                    this.error = Some(this.load_error(&errors));
                }
                if items_ok {
                    this.sync_open_items_for_bot(&bot_id);
                }
                if statuses_ok {
                    this.sync_connector_statuses_for_bot(&bot_id);
                }
                if access_ok {
                    this.sync_access_requests_for_bot(&bot_id);
                }
                this.emit_badge(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn sync_open_items_for_bot(&mut self, bot_id: &BotId) {
        self.all_open_items.retain(|i| &i.owner_bot_id != bot_id);
        for item in &self.items.items {
            if &item.owner_bot_id == bot_id && item.status.is_open() {
                self.all_open_items.push(item.clone());
            }
        }
    }

    pub(super) fn sync_connector_statuses_for_bot(&mut self, bot_id: &BotId) {
        self.all_connector_statuses.retain(|s| &s.bot_id != bot_id);
        for status in &self.connectors.bot_statuses {
            if &status.bot_id == bot_id {
                self.all_connector_statuses.push(status.clone());
            }
        }
    }

    pub(super) fn sync_access_requests_for_bot(&mut self, bot_id: &BotId) {
        self.all_access_requests.retain(|r| &r.bot_id != bot_id);
        for req in &self.connectors.bot_access_requests {
            if &req.bot_id == bot_id {
                self.all_access_requests.push(req.clone());
            }
        }
    }

    pub(super) fn upsert_bot_config(&mut self, updated: BotConfig) {
        if let Some(slot) = self.bots.iter_mut().find(|b| b.id == updated.id) {
            *slot = updated;
        } else {
            self.bots.push(updated);
        }
    }

    /// Updates an existing bot entry in `self.bots` without re-inserting one that was deleted
    /// while an update/patch RPC was in flight. Returns `true` if the bot is still present.
    pub(super) fn update_existing_bot_config(&mut self, updated: BotConfig) -> bool {
        if let Some(slot) = self.bots.iter_mut().find(|b| b.id == updated.id) {
            *slot = updated;
            true
        } else {
            false
        }
    }

    /// Focuses an active live chat session if one already exists; otherwise spawns a new one.
    pub(super) fn start_bot_chat(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.chats.opening {
            return;
        }
        if self
            .selected_bot()
            .is_some_and(|b| b.id == bot_id && b.paused)
            || self.bots.iter().any(|b| b.id == bot_id && b.paused)
        {
            self.error = Some(SharedString::from(text::OPEN_CHAT_PAUSED_TOOLTIP.get()));
            cx.notify();
            return;
        }
        let bot_created = self
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .map_or(0, |b| b.created_at_ms);
        if let Some(live) = self
            .bot_sessions
            .iter()
            .filter(|s| {
                s.bot_id == bot_id
                    && rpc::is_active_or_at_rest(s)
                    && rpc::is_home_chat_session(s)
                    && krill_proto::bots::session_belongs_to_bot(bot_created, s.created_at_ms)
            })
            .max_by_key(|s| (s.created_at_ms, s.session_id.0))
        {
            cx.emit(OpenSession {
                bot_id,
                session_id: live.session_id,
                replaced_session_id: None,
            });
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let req_bot = bot_id.clone();
        let host_name = self.refusal_host_name();
        let origin_host_gen = self.host_gen;
        self.chats.opening = true;
        self.error = None;
        self.notice = None;
        self.open_chat_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    rpc::call_checked_with_capabilities_on(
                        &rpc,
                        &[
                            krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY,
                            krill_proto::bots::BOTS_STRUCTURED_CAPABILITY,
                        ],
                        &BotRpcRequest::StartBotSession {
                            bot_id: bot_id_bg,
                            cwd: None,
                            prompt: None,
                        },
                        host_name.as_deref(),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.chats.opening = false;
                let still_selected = this.selected_bot_id.as_ref() == Some(&req_bot);
                match res {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id,
                        session_id,
                        pid,
                    }) => {
                        let agent_id = this
                            .bots
                            .iter()
                            .find(|b| b.id == bot_id)
                            .map(|b| b.agent_id.clone())
                            .unwrap_or_default();
                        let (engine_mode, lifecycle) =
                            rpc::inferred_started_session_mode(&agent_id, pid);
                        if let Some(existing) = this
                            .bot_sessions
                            .iter_mut()
                            .find(|s| s.session_id == session_id)
                        {
                            existing.live = true;
                            existing.pid = pid;
                            existing.engine_mode = engine_mode;
                            existing.lifecycle = lifecycle;
                            existing.last_error = None;
                        } else {
                            this.bot_sessions.push(BotSessionSummary {
                                session_id,
                                bot_id: bot_id.clone(),
                                link_id: None,
                                pid,
                                live: true,
                                working: false,
                                label: this
                                    .session_meta_for(&bot_id)
                                    .map(|m| m.bot_name)
                                    .unwrap_or_default(),
                                created_at_ms: now_unix_ms(),
                                kind: krill_proto::bots::BotSessionKind::Home,
                                last_error: None,
                                last_message: None,
                                last_activity_at_ms: 0,
                                engine_mode,
                                lifecycle,
                                active_agent_id: (!agent_id.is_empty()).then_some(agent_id),
                                staged_agent_id: None,
                            });
                        }
                        this.emit_sessions_changed(cx);
                        if still_selected {
                            cx.emit(OpenSession {
                                bot_id,
                                session_id,
                                replaced_session_id: None,
                            });
                        }
                    }
                    Ok(_) => {
                        if still_selected {
                            this.error = Some(SharedString::from(rpc::unexpected_response_error()));
                        }
                    }
                    Err(err) => {
                        if still_selected {
                            this.error = Some(SharedString::from(err));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn refresh_bot_sessions(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.chats.loading {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.chats.loading = true;
        self.sessions_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(&rpc, &BotRpcRequest::ListBotSessions { bot_id: None })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.chats.loading = false;
                let still_selected = this.selected_bot_id.as_ref() == Some(&bot_id);
                match res {
                    Ok(BotRpcResponse::BotSessions(list)) => {
                        this.bot_sessions = list;
                        this.emit_sessions_changed(cx);
                    }
                    Ok(_) => {
                        if still_selected {
                            this.error = Some(SharedString::from(rpc::unexpected_response_error()));
                        }
                    }
                    Err(err) => {
                        if still_selected {
                            this.error = Some(SharedString::from(err));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn reset_bot_chat(
        &mut self,
        bot_id: BotId,
        session_id: Option<SessionId>,
        cx: &mut Context<Self>,
    ) {
        let is_non_home = session_id.is_some_and(|sid| {
            self.bot_sessions
                .iter()
                .find(|s| s.session_id == sid)
                .is_some_and(|s| !rpc::is_home_chat_session(s))
        });
        let paused = self
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .is_some_and(|b| b.paused);
        self.run_session_action(
            bot_id.clone(),
            BotRpcRequest::ResetBotChat { bot_id, session_id },
            !is_non_home && !paused,
            cx,
        );
    }

    pub fn restart_bot_session(
        &mut self,
        bot_id: BotId,
        session_id: Option<SessionId>,
        cx: &mut Context<Self>,
    ) {
        let paused = self
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .is_some_and(|b| b.paused);
        if paused {
            let refusal = krill_proto::bots::BotSessionRefusal::bot_paused(
                self.bots
                    .iter()
                    .find(|b| b.id == bot_id)
                    .map_or(bot_id.as_str(), |b| b.name.as_str()),
            );
            self.error = Some(SharedString::from(rpc::bot_refusal_text(
                &refusal,
                self.refusal_host_name().as_deref(),
            )));
            cx.notify();
            return;
        }
        self.run_session_action(
            bot_id.clone(),
            BotRpcRequest::RestartBotSession { bot_id, session_id },
            true,
            cx,
        );
    }

    pub fn stop_bot_session(
        &mut self,
        bot_id: BotId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(
            bot_id.clone(),
            BotRpcRequest::StopBotSession { bot_id, session_id },
            false,
            cx,
        );
    }

    pub fn retry_bot_kickoff(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        self.run_session_action(
            bot_id.clone(),
            BotRpcRequest::RetryBotKickoff { bot_id },
            true,
            cx,
        );
    }

    pub fn send_bot_run_again(
        &mut self,
        bot_id: BotId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(
            bot_id.clone(),
            BotRpcRequest::SendBotRunAgain { bot_id, session_id },
            true,
            cx,
        );
    }

    pub fn take_over_workspace(
        &mut self,
        bot_id: BotId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.run_session_action(
            bot_id.clone(),
            BotRpcRequest::TakeOverWorkspace { bot_id, session_id },
            false,
            cx,
        );
    }

    fn run_session_action(
        &mut self,
        bot_id: BotId,
        req: BotRpcRequest,
        focus_on_start: bool,
        cx: &mut Context<Self>,
    ) {
        if self.chats.loading {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let host_name = self.refusal_host_name();
        let origin_host_gen = self.host_gen;
        self.chats.loading = true;
        self.error = None;
        self.notice = None;
        let restart_home_after_reset =
            focus_on_start && matches!(&req, BotRpcRequest::ResetBotChat { .. });
        let is_restart_session = matches!(&req, BotRpcRequest::RestartBotSession { .. });
        let replaced_session_id = match &req {
            BotRpcRequest::RestartBotSession { session_id, .. } => session_id.or_else(|| {
                self.bot_sessions
                    .iter()
                    .find(|s| s.bot_id == bot_id && s.live && rpc::is_home_chat_session(s))
                    .map(|s| s.session_id)
            }),
            _ => None,
        };
        let replaced_meta = replaced_session_id.and_then(|old_sid| {
            self.bot_sessions
                .iter()
                .find(|s| s.session_id == old_sid)
                .map(|s| (s.kind, s.label.clone(), s.link_id.clone()))
        });
        let bot_id_bg = bot_id.clone();
        self.sessions_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut reply = rpc::call_checked_on(&rpc, &req, host_name.as_deref())?;
                    if restart_home_after_reset && matches!(reply, BotRpcResponse::Ok) {
                        reply = rpc::call_checked_with_capabilities_on(
                            &rpc,
                            &[
                                krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY,
                                krill_proto::bots::BOTS_STRUCTURED_CAPABILITY,
                            ],
                            &BotRpcRequest::StartBotSession {
                                bot_id: bot_id_bg,
                                cwd: None,
                                prompt: None,
                            },
                            host_name.as_deref(),
                        )?;
                    }
                    let sessions = match call_checked(
                        &rpc,
                        &BotRpcRequest::ListBotSessions { bot_id: None },
                    ) {
                        Ok(BotRpcResponse::BotSessions(list)) => Some(list),
                        _ => None,
                    };
                    Ok::<_, String>((reply, sessions))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.chats.loading = false;
                let still_selected = this.selected_bot_id.as_ref() == Some(&bot_id);
                match res {
                    Ok((reply, sessions)) => {
                        if let Some(list) = sessions {
                            this.bot_sessions = list;
                        } else if let BotRpcResponse::SessionStarted { ref bot_id, .. } = reply {
                            if is_restart_session {
                                if let Some(old_sid) = replaced_session_id {
                                    this.bot_sessions.retain(|s| s.session_id != old_sid);
                                }
                            } else {
                                this.bot_sessions.retain(|s| {
                                    !(s.bot_id == *bot_id && rpc::is_home_chat_session(s))
                                });
                            }
                        }
                        if let BotRpcResponse::SessionStarted {
                            ref bot_id,
                            session_id,
                            pid,
                        } = reply
                            && !this.bot_sessions.iter().any(|s| s.session_id == session_id)
                        {
                            let (kind, label, link_id) = replaced_meta.unwrap_or_else(|| {
                                (
                                    krill_proto::bots::BotSessionKind::Home,
                                    this.session_meta_for(bot_id)
                                        .map(|m| m.bot_name)
                                        .unwrap_or_default(),
                                    None,
                                )
                            });
                            let agent_id = this
                                .bots
                                .iter()
                                .find(|b| b.id == *bot_id)
                                .map(|b| b.agent_id.clone())
                                .unwrap_or_default();
                            let (engine_mode, lifecycle) =
                                rpc::inferred_started_session_mode(&agent_id, pid);
                            this.bot_sessions.push(BotSessionSummary {
                                session_id,
                                bot_id: bot_id.clone(),
                                link_id,
                                pid,
                                live: true,
                                working: false,
                                label,
                                created_at_ms: now_unix_ms(),
                                kind,
                                last_error: None,
                                last_message: None,
                                last_activity_at_ms: 0,
                                engine_mode,
                                lifecycle,
                                active_agent_id: (!agent_id.is_empty()).then_some(agent_id),
                                staged_agent_id: None,
                            });
                        }
                        this.emit_sessions_changed(cx);
                        if is_restart_session
                            && let BotRpcResponse::SessionStarted { ref bot_id, .. } = reply
                        {
                            this.settings.runtime_change_notice = Some((
                                bot_id.clone(),
                                settings::RuntimeChangeNotice::SessionRestarted,
                            ));
                        }
                        if still_selected {
                            if focus_on_start
                                && let BotRpcResponse::SessionStarted {
                                    bot_id: bid,
                                    session_id,
                                    ..
                                } = reply
                            {
                                cx.emit(OpenSession {
                                    bot_id: bid,
                                    session_id,
                                    replaced_session_id,
                                });
                            } else {
                                this.notice = Some(SharedString::from(if is_restart_session {
                                    i18n::RUNTIME_SESSION_RESTARTED_NOTICE.get()
                                } else {
                                    text::SAVED.get()
                                }));
                            }
                        }
                    }
                    Err(err) => {
                        if still_selected {
                            this.error = Some(SharedString::from(err));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn toggle_pause_bot(&mut self, bot_id: BotId, paused: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.busy = true;
        self.error = None;
        self.notice = None;
        self.mutation_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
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
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.busy = false;
                match res {
                    Ok(BotRpcResponse::Bot(updated)) => {
                        if this.update_existing_bot_config(*updated) {
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                            this.emit_badge(cx);
                        }
                    }
                    Ok(_) => {
                        this.error = Some(SharedString::from(rpc::unexpected_response_error()));
                    }
                    Err(err) => {
                        this.error = Some(SharedString::from(err));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn activate_delete_bot(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.armed_delete_bot.as_ref() == Some(&bot_id) {
            self.armed_delete_bot = None;
            self.delete_bot(bot_id, cx);
        } else {
            self.armed_delete_bot = Some(bot_id);
            cx.notify();
        }
    }

    pub(super) fn delete_bot(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.busy = true;
        self.error = None;
        self.notice = None;
        self.mutation_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::DeleteBot {
                            bot_id: bot_id_bg,
                            delete_home: false,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.busy = false;
                match res {
                    Ok(BotRpcResponse::Deleted { .. } | BotRpcResponse::Ok) => {
                        this.bots.retain(|b| b.id != bot_id);
                        this.all_open_items.retain(|i| i.owner_bot_id != bot_id);
                        this.all_access_requests.retain(|r| r.bot_id != bot_id);
                        this.all_connector_statuses.retain(|s| s.bot_id != bot_id);
                        this.bot_sessions.retain(|s| s.bot_id != bot_id);
                        this.items.items_cache.remove(&bot_id);
                        this.items.upcoming_cache.remove(&bot_id);
                        this.soul_memory.suggestions_cache.remove(&bot_id);
                        this.connectors.statuses_cache.remove(&bot_id);
                        this.connectors.access_requests_cache.remove(&bot_id);
                        this.settings.avatar_cache.remove(&bot_id);
                        this.settings.avatar_stamp_cache.remove(&bot_id);
                        this.settings.extras.remove(&bot_id);
                        this.settings.extras_retry_after.remove(&bot_id);
                        this.settings
                            .extras_queue
                            .retain(|(_, id, _)| id != &bot_id);
                        this.settings.patch_queue.retain(|p| p.bot_id() != &bot_id);
                        this.look_tasks.remove(&bot_id);
                        this.soul_memory.look_around_running.remove(&bot_id);
                        this.oauth_check_tasks.retain(|(id, _), _| id != &bot_id);
                        this.oauth_cancel_tasks.retain(|(id, _), _| id != &bot_id);
                        this.oauth_poll_tasks.retain(|(id, _), _| id != &bot_id);
                        this.tools
                            .mcp_oauth_states
                            .retain(|(id, _), _| id != &bot_id);
                        if this.selected_bot_id.as_ref() == Some(&bot_id) {
                            // In Mode::Panel a bot page keeps its own bot identity rather than
                            // silently switching the inspector to an unrelated bot.
                            let next_id = if this.mode == Mode::Panel {
                                None
                            } else {
                                this.bots.first().map(|b| b.id.clone())
                            };
                            this.reset_per_bot_state_for_switch(
                                Some(&bot_id),
                                next_id.as_ref(),
                                cx,
                            );
                            this.selected_bot_id.clone_from(&next_id);
                            this.connectors.needs_sync_from_bot = true;
                            this.settings.needs_sync_from_bot = true;
                            if let Some(next_id) = next_id {
                                this.load_selected_bot_detail(next_id, cx);
                            }
                        }
                        this.emit_badge(cx);
                        this.emit_sessions_changed(cx);
                        cx.emit(BotDeleted {
                            host: req_host.clone(),
                            bot_id: bot_id.clone(),
                        });
                    }
                    Ok(_) => {
                        this.error = Some(SharedString::from(rpc::unexpected_response_error()));
                    }
                    Err(err) => {
                        this.error = Some(SharedString::from(err));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(crate) fn input_is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let app: &mut gpui::App = cx;
        self.items.input_is_composing(window, app)
            || self.soul_memory.input_is_composing(window, app)
            || self.connectors.input_is_composing(window, app)
            || self.tools.input_is_composing(window, app)
            || self.import_state.input_is_composing(window, app)
            || self.import_dialog.input_is_composing(window, app)
            || self.settings.input_is_composing(window, app)
    }

    pub fn handle_escape(&mut self, cx: &mut Context<Self>) {
        if self.settings.tidy_review {
            self.settings.tidy_review = false;
            cx.notify();
            return;
        }
        if self.items.snooze_pick.take().is_some() {
            cx.notify();
            return;
        }
        if self.items.cancel_ask.take().is_some() {
            cx.notify();
            return;
        }
        if self.items.stale_confirm.take().is_some() {
            cx.notify();
            return;
        }
        if self.items.editing_item_uid.take().is_some() {
            cx.notify();
            return;
        }
        if !self.items.selected.is_empty() {
            self.items.selected.clear();
            cx.notify();
            return;
        }
        if self.soul_memory.editing_fact.take().is_some() {
            cx.notify();
            return;
        }
        if self.connectors.adding.take().is_some() {
            self.connectors.add_rail = 0;
            clear_input_on_window(&mut self.connectors.add_search, self.window_handle, cx);
            cx.notify();
            return;
        }
        if self.settings.inline_name_editing {
            self.cancel_inline_name_edit(cx);
            return;
        }
        if let Some(declined) = self.pending_switch_bot.take() {
            if self.mode == Mode::Panel {
                self.panel_switch_dismissed_for = Some(declined);
            }
            cx.notify();
            return;
        }
        if self.armed_delete_bot.take().is_some() {
            cx.notify();
            return;
        }
        if self.soul_memory.armed_forget.take().is_some() {
            cx.notify();
            return;
        }
        // Import is its own dialog (Orca): Esc goes back from its second step, else closes it.
        if self.screen == Screen::Import {
            if self.import_dialog.creating {
                return;
            }
            if self.import_dialog.view == import_dialog::ImportView::Export
                && !self.import_dialog.candidates.is_empty()
            {
                self.import_dialog.view = import_dialog::ImportView::Pick;
                self.import_dialog.typed = None;
                cx.notify();
                return;
            }
            self.import_dialog.picture.cancel_running_generation();
            cx.emit(Close);
            return;
        }
        cx.emit(Close);
    }

    fn connector_dot_color(state: ConnectorHealthState, p: &ui::Palette) -> gpui::Hsla {
        match state {
            ConnectorHealthState::Connected => p.success,
            ConnectorHealthState::Connecting => p.warning,
            ConnectorHealthState::Error => p.destructive,
            ConnectorHealthState::Disabled | ConnectorHealthState::Disconnected => {
                p.muted_foreground.opacity(0.45)
            }
        }
    }

    fn render_error_with_retry(
        &self,
        err: &str,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let selected = self.selected_bot_id.clone();
        div().px_5().pt_3().child(
            div()
                .px_3()
                .py_2()
                .rounded(ui::RADIUS_SM)
                .border_1()
                .border_color(p.destructive.opacity(0.3))
                .bg(p.destructive.opacity(0.1))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.destructive)
                        .child(crate::i18n::cached_notice(err)),
                )
                .child(
                    ui::secondary("bots-error-retry", text::RETRY.get())
                        .debug_selector(|| "bots-error-retry".into())
                        .disabled(self.loading)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.error = None;
                            if this.bots.is_empty() || this.bots_loaded_at_ms.is_none() {
                                this.reload(cx);
                            } else if this.group_panel.active {
                                this.retry_group_panel_items(cx);
                            } else if let Some(bid) = selected.clone() {
                                this.load_selected_bot_detail(bid, cx);
                            } else {
                                this.reload(cx);
                            }
                        })),
                ),
        )
    }

    fn render_left_rail(
        &self,
        rail_width: gpui::Pixels,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let now = now_unix_ms();
        let mut needs_by_bot: BTreeMap<&str, usize> = BTreeMap::new();
        for item in &self.all_open_items {
            if item.status == BotItemStatus::NeedsYou && !home::is_snoozed(item, now) {
                *needs_by_bot.entry(item.owner_bot_id.as_str()).or_insert(0) += 1;
            }
        }
        let mut access_by_bot: BTreeMap<&str, usize> = BTreeMap::new();
        for req in &self.all_access_requests {
            if req.status == BotAccessRequestStatus::Pending {
                *access_by_bot.entry(req.bot_id.as_str()).or_insert(0) += 1;
            }
        }

        let mut list = div()
            .id("bots-rail-list")
            .debug_selector(|| "bots-rail-list".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .py_2()
            .flex()
            .flex_col()
            .gap_1();

        for bot in &self.bots {
            let bot_id = bot.id.clone();
            let bot_id_sel = bot.id.as_str().to_owned();
            let is_selected =
                self.screen == Screen::Detail && self.selected_bot_id.as_ref() == Some(&bot.id);
            let needs_count = needs_by_bot.get(bot.id.as_str()).copied().unwrap_or(0);
            let pending_count = access_by_bot.get(bot.id.as_str()).copied().unwrap_or(0);
            let attention = needs_count.saturating_add(pending_count);
            let enabled_sources = bot.connectors.enabled_sources();
            let statuses_for_bot: Vec<ConnectorHealthState> = enabled_sources
                .iter()
                .map(|src| {
                    self.all_connector_statuses
                        .iter()
                        .find(|st| st.bot_id == bot.id && st.source == *src)
                        .map_or(ConnectorHealthState::Disconnected, |st| st.state)
                })
                .collect();
            let avatar_img = self.settings.avatar_cache.get(&bot.id).cloned();
            let runtime_label = rpc::runtime_display_label(&bot.agent_id);
            let row_id = format!("bots-rail-item-{bot_id_sel}");
            let row_sel = row_id.clone();

            list = list.child(
                div()
                    .id(SharedString::from(row_id))
                    .debug_selector(move || row_sel.clone())
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .focus_visible(|d| d.border_1().border_color(p.ring))
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .rounded(ui::RADIUS_MD)
                    .cursor_pointer()
                    .when(is_selected, |d| {
                        d.bg(p.sidebar_accent)
                            .text_color(p.sidebar_accent_foreground)
                    })
                    .when(!is_selected, |d| {
                        d.text_color(p.sidebar_foreground)
                            .hover(|s| s.bg(p.sidebar_accent.opacity(0.6)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_bot(bot_id.clone(), cx);
                    }))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    // Same face as the sidebar row (mascot, picture, emoji or initial).
                                    .child(avatar::render(
                                        &avatar::Avatar::of(bot),
                                        avatar_img,
                                        &bot.name,
                                        px(20.),
                                        ui::RADIUS_XS,
                                        p,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ui::TEXT_SM)
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(bot.name.clone()),
                                    ),
                            )
                            .when(attention > 0, |d| {
                                d.child(ui::badge(p, ui::BadgeTone::Warning, attention.to_string()))
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(ui::icons::agent_brand_icon(
                                        &bot.agent_id,
                                        ui::ICON_XS,
                                        p.muted_foreground,
                                    ))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(ui::TEXT_2XS)
                                            .text_color(p.muted_foreground)
                                            .child(runtime_label),
                                    )
                                    .when(bot.paused, |d| {
                                        d.child(ui::badge(
                                            p,
                                            ui::BadgeTone::Muted,
                                            text::PAUSED_BADGE.get(),
                                        ))
                                    })
                                    .when(!bot.paused && needs_count > 0, |d| {
                                        d.child(ui::badge(
                                            p,
                                            ui::BadgeTone::Warning,
                                            text::NEEDS_YOU_BADGE
                                                .format(&[("n", &needs_count.to_string())]),
                                        ))
                                    })
                                    .when(pending_count > 0, |d| {
                                        d.child(ui::badge(
                                            p,
                                            ui::BadgeTone::Neutral,
                                            text::PENDING_ACCESS_BADGE
                                                .format(&[("n", &pending_count.to_string())]),
                                        ))
                                    }),
                            )
                            .when(!statuses_for_bot.is_empty(), |d| {
                                let mut dots = div().flex_none().flex().items_center().gap_1();
                                for st in statuses_for_bot {
                                    dots = dots.child(
                                        div()
                                            .size(ui::STATE_DOT)
                                            .rounded_full()
                                            .bg(Self::connector_dot_color(st, p)),
                                    );
                                }
                                d.child(dots)
                            }),
                    ),
            );
        }

        div()
            .id("bots-left-rail")
            .debug_selector(|| "bots-left-rail".into())
            .w(rail_width)
            .flex_none()
            .h_full()
            .min_h_0()
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.sidebar_border)
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_3()
                    .border_b_1()
                    .border_color(p.sidebar_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(ui::icons::svg_icon(
                                ui::icons::CUSTOM_AGENT_SVG,
                                ui::ICON_MD,
                                p.sidebar_foreground,
                            ))
                            .child(
                                div()
                                    .text_size(ui::TEXT_LG)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.sidebar_foreground)
                                    .child(text::TITLE.get()),
                            )
                            .when(self.loading, |d| {
                                d.child(ui::badge(p, ui::BadgeTone::Muted, text::LOADING.get()))
                            }),
                    )
                    .child(ui::button_with_tooltip(
                        Button::new("bots-refresh")
                            .xsmall()
                            .ghost()
                            .debug_selector(|| "bots-refresh".into())
                            .icon(IconName::Undo2)
                            .disabled(self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                        "bots-refresh",
                        text::REFRESH.get(),
                    )),
            )
            .when(self.available_hosts.len() > 1, |d| {
                let mut host_pills = div()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(p.sidebar_border)
                    .flex()
                    .flex_wrap()
                    .gap_1();
                for (hidx, (hid, label, target)) in self.available_hosts.iter().enumerate() {
                    let h_active = &self.host == hid;
                    let hid_c = hid.clone();
                    let target_c = target.clone();
                    let all_c = self.available_hosts.clone();
                    host_pills = host_pills.child(
                        ui::segment(p, format!("bots-host-{hidx}"), label.clone(), h_active)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_host_target(
                                    hid_c.clone(),
                                    target_c.clone(),
                                    all_c.clone(),
                                    cx,
                                );
                            })),
                    );
                }
                d.child(host_pills)
            })
            .child(list)
            .child(
                div()
                    .flex_none()
                    .p_2p5()
                    .border_t_1()
                    .border_color(p.sidebar_border)
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        ui::primary("bots-new-btn", text::NEW_BOT.get())
                            .debug_selector(|| "bots-new-btn".into())
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| this.open_create(cx))),
                    )
                    .child(
                        ui::secondary("bots-import-btn", text::IMPORT.get())
                            .debug_selector(|| "bots-import-btn".into())
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| this.open_import(cx))),
                    ),
            )
    }

    fn render_compact_switcher(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::Div {
        let mut bar = div()
            .w_full()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(p.border)
            .bg(p.sidebar)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5();
        if self.available_hosts.len() > 1 {
            for (hidx, (hid, label, target)) in self.available_hosts.iter().enumerate() {
                let h_active = &self.host == hid;
                let hid_c = hid.clone();
                let target_c = target.clone();
                let all_c = self.available_hosts.clone();
                bar = bar.child(
                    ui::segment(
                        p,
                        format!("bots-compact-host-{hidx}"),
                        label.clone(),
                        h_active,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_host_target(hid_c.clone(), target_c.clone(), all_c.clone(), cx);
                    })),
                );
            }
        }
        for bot in &self.bots {
            let bid = bot.id.clone();
            let active =
                self.screen == Screen::Detail && self.selected_bot_id.as_ref() == Some(&bid);
            bar = bar.child(
                ui::segment(
                    p,
                    SharedString::from(format!("bots-compact-select-{}", bid.as_str())),
                    bot.name.clone(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_bot(bid.clone(), cx);
                })),
            );
        }
        bar.child(
            ui::primary("bots-new-btn", text::NEW_BOT.get())
                .debug_selector(|| "bots-new-btn".into())
                .on_click(cx.listener(|this, _, _, cx| this.open_create(cx))),
        )
        .child(
            ui::secondary("bots-import-btn", text::IMPORT.get())
                .debug_selector(|| "bots-import-btn".into())
                .on_click(cx.listener(|this, _, _, cx| this.open_import(cx))),
        )
    }

    /// This host's krilld predates bots: say so and point at the update instead of an error.
    fn render_unsupported(
        &self,
        version: &str,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let host = self.host_label();
        let desc = if version.is_empty() {
            text::UNSUPPORTED_DESC_NO_VERSION.format(&[("host", &host)])
        } else {
            text::UNSUPPORTED_DESC.format(&[("host", &host), ("version", version)])
        };
        div()
            .id("bots-unsupported")
            .debug_selector(|| "bots-unsupported".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .text_center()
            .child(ui::icons::svg_box(
                ui::icons::CUSTOM_AGENT_SVG,
                32.0,
                p.muted_foreground,
            ))
            .child(
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::UNSUPPORTED_TITLE.get()),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(desc),
            )
            .when(self.host.is_remote(), |d| {
                d.child(
                    ui::primary(
                        "bots-unsupported-update",
                        text::UNSUPPORTED_OPEN_UPDATE.get(),
                    )
                    .debug_selector(|| "bots-unsupported-update".into())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenRemoteSettings))),
                )
            })
    }

    fn render_empty_state(p: &ui::Palette, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id("bots-empty")
            .debug_selector(|| "bots-empty".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .text_center()
            .child(ui::icons::svg_box(
                ui::icons::CUSTOM_AGENT_SVG,
                32.0,
                p.muted_foreground,
            ))
            .child(
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::NO_BOTS_TITLE.get()),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::NO_BOTS_DESC.get()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::primary("bots-empty-create", text::CREATE_FIRST_BOT.get())
                            .debug_selector(|| "bots-empty-create".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_create(cx))),
                    )
                    .child(
                        ui::secondary("bots-empty-import", text::IMPORT.get())
                            .debug_selector(|| "bots-empty-import".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_import(cx))),
                    ),
            )
    }

    fn render_chats_panel(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let sessions: Vec<&BotSessionSummary> = self.sessions_for_bot(&bot.id);
        let heading = text::CHATS_HEADING.format(&[("n", &sessions.len().to_string())]);
        let bot_reset = bot.id.clone();
        let bot_kickoff = bot.id.clone();

        let mut panel = ui::card(p)
            .debug_selector(|| "bots-chats-panel".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(heading),
                    )
                    .child(
                        ui::controls()
                            .child(
                                ui::ghost("bots-chats-kickoff", text::CHAT_RETRY_KICKOFF_BTN.get())
                                    .disabled(self.chats.loading || bot.paused)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.retry_bot_kickoff(bot_kickoff.clone(), cx);
                                    })),
                            )
                            .child(
                                ui::secondary("bots-chats-reset", text::CHAT_RESET_BTN.get())
                                    .disabled(self.chats.loading || bot.paused)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.reset_bot_chat(bot_reset.clone(), None, cx);
                                    })),
                            ),
                    ),
            );

        if sessions.is_empty() {
            panel = panel.child(
                div()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::CHATS_EMPTY.get()),
            );
        } else {
            for (idx, sess) in sessions.into_iter().enumerate() {
                let sid = sess.session_id;
                let bid_focus = bot.id.clone();
                let bid_stop = bot.id.clone();
                let bid_again = bot.id.clone();
                let bid_take = bot.id.clone();
                let bid_reset = bot.id.clone();
                let label = if sess.label.trim().is_empty() {
                    text::SESSION_NUMBER.format(&[("id", &sid.0.to_string())])
                } else {
                    sess.label.clone()
                };
                panel = panel.child(
                    div()
                        .w_full()
                        .px_2p5()
                        .py_1p5()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(p.border)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child({
                                    let is_at_rest = rpc::is_at_rest_bot_session(sess, None);
                                    let is_ready = rpc::is_ready_bot_session(sess, None);
                                    let (tone, badge_label) = if is_at_rest {
                                        (ui::BadgeTone::Accent, text::CHAT_SESSION_READY.get())
                                    } else if is_ready {
                                        (ui::BadgeTone::Success, text::CHAT_SESSION_LIVE.get())
                                    } else {
                                        (ui::BadgeTone::Muted, text::CHAT_SESSION_STOPPED.get())
                                    };
                                    ui::badge(p, tone, badge_label)
                                })
                                .when(sess.working, |d| {
                                    d.child(ui::badge(
                                        p,
                                        ui::BadgeTone::Warning,
                                        text::CHAT_SESSION_WORKING.get(),
                                    ))
                                })
                                .when_some(
                                    sess.staged_agent_id
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|id| !id.is_empty()),
                                    |d, staged| {
                                        let target = rpc::runtime_display_label(staged);
                                        d.child(ui::badge(
                                            p,
                                            ui::BadgeTone::Accent,
                                            text::CHAT_STAGED_BADGE.format(&[("target", &target)]),
                                        ))
                                    },
                                )
                                .child(
                                    div()
                                        .text_size(ui::TEXT_XS)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.foreground)
                                        .child(label),
                                ),
                        )
                        .child(
                            ui::controls()
                                .child(
                                    ui::secondary(
                                        SharedString::from(format!("bots-chat-focus-{idx}")),
                                        text::CHAT_FOCUS_BTN.get(),
                                    )
                                    .disabled(
                                        !rpc::is_ready_bot_session(sess, None)
                                            && !rpc::is_home_chat_session(sess),
                                    )
                                    .on_click(cx.listener(
                                        move |_, _, _, cx| {
                                            cx.emit(OpenSession {
                                                bot_id: bid_focus.clone(),
                                                session_id: sid,
                                                replaced_session_id: None,
                                            });
                                        },
                                    )),
                                )
                                .when(rpc::is_ready_bot_session(sess, None), |d| {
                                    d.child(
                                        ui::ghost(
                                            SharedString::from(format!("bots-chat-stop-{idx}")),
                                            text::CHAT_STOP_BTN.get(),
                                        )
                                        .disabled(self.chats.loading)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.stop_bot_session(bid_stop.clone(), sid, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    ui::ghost(
                                        SharedString::from(format!("bots-chat-again-{idx}")),
                                        text::CHAT_RUN_AGAIN_BTN.get(),
                                    )
                                    .disabled(
                                        self.chats.loading
                                            || bot.paused
                                            || !rpc::is_ready_bot_session(sess, None),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.send_bot_run_again(bid_again.clone(), sid, cx);
                                        },
                                    )),
                                )
                                .child(
                                    ui::ghost(
                                        SharedString::from(format!("bots-chat-takeover-{idx}")),
                                        text::CHAT_TAKEOVER_BTN.get(),
                                    )
                                    .disabled(
                                        self.chats.loading
                                            || bot.paused
                                            || !rpc::is_ready_bot_session(sess, None),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.take_over_workspace(bid_take.clone(), sid, cx);
                                        },
                                    )),
                                )
                                .child(
                                    ui::ghost(
                                        SharedString::from(format!("bots-chat-reset-{idx}")),
                                        text::CHAT_RESET_BTN.get(),
                                    )
                                    .disabled(self.chats.loading)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.reset_bot_chat(bid_reset.clone(), Some(sid), cx);
                                        },
                                    )),
                                ),
                        ),
                );
            }
        }
        panel
    }

    fn render_bot_detail_header(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let bot_id_chat = bot.id.clone();
        let bot_id_export = bot.id.clone();
        let bot_id_pause = bot.id.clone();
        let bot_id_delete = bot.id.clone();
        let paused = bot.paused;
        let armed_delete = self.armed_delete_bot.as_ref() == Some(&bot.id);
        let runtime_label = rpc::runtime_display_label(&bot.agent_id);
        let avatar_img = self.settings.avatar_cache.get(&bot.id).cloned();
        let bot_session_count = self.sessions_for_bot(&bot.id).len();

        let tabs = [
            (DetailTab::Items, "bots-tab-items", text::TAB_ITEMS.get()),
            (
                DetailTab::SoulMemory,
                "bots-tab-soul-memory",
                text::TAB_SOUL_MEMORY.get(),
            ),
            (
                DetailTab::Connectors,
                "bots-tab-connectors",
                text::TAB_CONNECTORS.get(),
            ),
            (
                DetailTab::ToolsSharing,
                "bots-tab-tools-sharing",
                text::TAB_TOOLS_SHARING.get(),
            ),
            (
                DetailTab::Settings,
                "bots-tab-settings",
                text::TAB_SETTINGS.get(),
            ),
        ];

        div()
            .flex_none()
            .border_b_1()
            .border_color(p.border)
            .px_5()
            .pt_4()
            .pb_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(avatar::render(
                                        &avatar::Avatar::of(bot),
                                        avatar_img,
                                        &bot.name,
                                        px(36.),
                                        ui::RADIUS_SM,
                                        p,
                                    ))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ui::TEXT_LG)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.foreground)
                                            .child(bot.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(p.muted)
                                            .border_1()
                                            .border_color(p.border)
                                            .child(ui::icons::agent_brand_icon(
                                                &bot.agent_id,
                                                ui::ICON_XS,
                                                p.foreground,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(ui::TEXT_2XS)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.foreground)
                                                    .child(runtime_label),
                                            ),
                                    )
                                    .child(ui::badge(
                                        p,
                                        if paused {
                                            ui::BadgeTone::Muted
                                        } else {
                                            ui::BadgeTone::Success
                                        },
                                        if paused {
                                            text::PAUSED_BADGE.get()
                                        } else {
                                            text::ACTIVE_BADGE.get()
                                        },
                                    )),
                            )
                            .when(!bot.description.trim().is_empty(), |d| {
                                let desc = templates::localized_bot_description(&bot.description);
                                d.child(
                                    div()
                                        .min_w_0()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(p.muted_foreground)
                                        .child(desc),
                                )
                            }),
                    )
                    .child(
                        ui::controls()
                            .child(ui::button_with_tooltip_when(
                                paused,
                                ui::button_with_reserved_label(
                                    "bots-open-chat",
                                    text::OPEN_CHAT.get(),
                                    text::OPENING_CHAT.get(),
                                    self.chats.opening,
                                )
                                .small()
                                .primary()
                                .debug_selector(|| "bots-open-chat".into())
                                .disabled(self.chats.opening || paused)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.start_bot_chat(bot_id_chat.clone(), cx);
                                    },
                                )),
                                "bots-open-chat",
                                text::OPEN_CHAT_PAUSED_TOOLTIP.get(),
                            ))
                            .child(
                                ui::secondary(
                                    "bots-chats-toggle",
                                    text::CHAT_TOGGLE_BTN
                                        .format(&[("n", &bot_session_count.to_string())]),
                                )
                                .debug_selector(|| "bots-chats-toggle".into())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.chats.expanded = !this.chats.expanded;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                ui::button_with_reserved_label(
                                    "bots-toggle-pause",
                                    text::PAUSE_BOT.get(),
                                    text::RESUME_BOT.get(),
                                    paused,
                                )
                                .small()
                                .outline()
                                .debug_selector(|| "bots-toggle-pause".into())
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.toggle_pause_bot(bot_id_pause.clone(), !paused, cx);
                                    },
                                )),
                            )
                            .child(
                                ui::secondary("bots-export-zip-header", text::EXPORT_ZIP.get())
                                    .debug_selector(|| "bots-export-zip-header".into())
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.export_bot_zip(bot_id_export.clone(), cx);
                                    })),
                            )
                            .child(
                                ui::danger_confirm(
                                    "bots-delete-bot",
                                    text::DELETE_BOT.get(),
                                    text::DELETE_BOT_CONFIRM.get(),
                                    armed_delete,
                                )
                                .debug_selector(|| "bots-delete-bot".into())
                                .disabled(self.busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.activate_delete_bot(bot_id_delete.clone(), cx);
                                    },
                                )),
                            )
                            .child(ui::button_with_tooltip(
                                Button::new("bots-close")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .debug_selector(|| "bots-close".into())
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Close))),
                                "bots-close",
                                text::CLOSE.get(),
                            )),
                    ),
            )
            .when(self.chats.expanded, |d| {
                d.child(self.render_chats_panel(bot, p, cx))
            })
            .child(ui::segmented_control(
                p,
                tabs.into_iter().map(|(tab, id, label)| {
                    ui::segment(p, id, label, self.detail_tab == tab)
                        .debug_selector(move || id.into())
                        .on_click(cx.listener(move |this, _, _, cx| this.set_detail_tab(tab, cx)))
                }),
            ))
    }

    /// "Leave without saving?" while a bot switch waits on unsaved soul edits.
    pub(super) fn render_pending_switch(
        &self,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        self.pending_switch_bot.clone().map(|target_id| {
            div().px_5().pt_3().child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(ui::RADIUS_SM)
                    .border_1()
                    .border_color(p.warning.opacity(0.4))
                    .bg(p.warning.opacity(0.1))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.foreground)
                            .child(format!(
                                "{} — {}",
                                text::DIRTY_LEAVE_TITLE.get(),
                                ux::DIRTY_LEAVE_DESC.get()
                            )),
                    )
                    .child(
                        ui::controls()
                            .child(ui::ghost("bots-dirty-cancel", text::CANCEL.get()).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.panel_switch_dismissed_for =
                                        this.pending_switch_bot.take();
                                    cx.notify();
                                }),
                            ))
                            .child(
                                ui::primary("bots-dirty-discard", text::DIRTY_DISCARD_BTN.get())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.confirm_select_bot(target_id.clone(), cx);
                                    })),
                            ),
                    ),
            )
        })
    }

    pub(super) fn render_notice(&self, p: &ui::Palette) -> Option<gpui::Div> {
        self.notice.as_ref().map(|msg| {
            div().px_5().pt_3().child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(ui::RADIUS_SM)
                    .border_1()
                    .border_color(p.success.opacity(0.3))
                    .bg(p.success.opacity(0.1))
                    .text_size(ui::TEXT_XS)
                    .text_color(p.success)
                    .child(msg.clone()),
            )
        })
    }

    pub(super) fn source_label(source: ExternalSource) -> &'static str {
        match source {
            ExternalSource::Telegram => text::CONN_TELEGRAM.get(),
            ExternalSource::Slack => text::CONN_SLACK.get(),
            ExternalSource::Discord => text::CONN_DISCORD.get(),
            ExternalSource::Google => text::CONN_GOOGLE.get(),
            ExternalSource::GitHub => text::CONN_GITHUB.get(),
            ExternalSource::Linear => text::CONN_LINEAR.get(),
            ExternalSource::Composio => text::CONN_COMPOSIO.get(),
        }
    }
}

const DETAIL_SCOPE_HOME: u8 = 1 << 0;
const DETAIL_SCOPE_SOUL_MEMORY: u8 = 1 << 1;
const DETAIL_SCOPE_CONNECTORS: u8 = 1 << 2;
const DETAIL_SCOPE_TOOLS: u8 = 1 << 3;
const DETAIL_SCOPE_AVATAR: u8 = 1 << 4;

enum UpcomingFetch {
    Skipped,
    Missing,
    Loaded(krill_proto::bots::BotUpcoming),
}

struct DetailBundle {
    items_res: Option<Result<Vec<BotItem>, String>>,
    soul_res: Option<Result<Option<String>, String>>,
    memory_res: Option<Result<Option<String>, String>>,
    statuses_res: Option<Result<Vec<BotConnectorStatus>, String>>,
    access_res: Option<Result<Vec<BotAccessRequest>, String>>,
    relay_res: Option<Result<Option<krill_proto::bots::BotToolRelayStatus>, String>>,
    sessions_res: Option<Result<Option<Vec<BotSessionSummary>>, String>>,
    suggestions_res: Option<Result<Option<Vec<krill_proto::bots::BotSuggestion>>, String>>,
    history_res: Option<Result<Option<Vec<krill_proto::bots::BotMemoryHistoryEntry>>, String>>,
    tidy_status_res: Option<Result<Option<krill_proto::bots::BotMemoryTidyStatus>, String>>,
    topics_res: Option<Result<Option<Vec<krill_proto::bots::BotMemoryTopicInfo>>, String>>,
    tracker_res: Option<Result<Option<krill_proto::bots::DefaultTrackerBots>, String>>,
    composio_res: Option<Result<Option<Vec<krill_proto::bots::ComposioConnectionInfo>>, String>>,
    avatar_img: Option<(std::sync::Arc<gpui::Image>, u64)>,
    upcoming: UpcomingFetch,
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_handle = Some(window.window_handle());
        let p = ui::palette(cx);
        let lang_changed = self.language != crate::i18n::language();
        self.language = crate::i18n::language();
        if lang_changed {
            self.items.refresh_placeholders(window, cx);
            self.soul_memory.refresh_placeholders(window, cx);
            self.connectors.refresh_placeholders(window, cx);
            self.tools.refresh_placeholders(window, cx);
            self.import_state.refresh_placeholders(window, cx);
            self.settings.refresh_placeholders(window, cx);
        }

        let rem = window.rem_size();
        let modal = ui::page_modal_size(window.viewport_size());
        let compact = modal.width < rem * 42.5;
        let narrow = modal.width < rem * 60.;
        let rail_width = if narrow {
            ui::SETTINGS_NAV_WIDTH_NARROW.to_pixels(rem)
        } else {
            ui::SETTINGS_NAV_WIDTH
        };

        if self.mode == Mode::Panel {
            return self.render_panel(window, cx).into_any_element();
        }
        if self.screen == Screen::Import {
            let dialog = self.render_import_dialog(p, window, cx);
            // Fill the modal frame as a column so the dialog's own scroll area shrinks instead of
            // pushing its footer (Cancel/Create) below the frame on short windows (DESK-2).
            return div()
                .w_full()
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "tab"
                        && !ev.keystroke.modifiers.modified()
                        && this.try_accept_import_name_suggestion(window, cx)
                    {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                }))
                .child(ui::modal_focus_scope(
                    div()
                        .id("bots-page")
                        .debug_selector(|| "bots-page".into())
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape"
                                && !event.keystroke.modifiers.modified()
                                && !this.input_is_composing(window, cx)
                            {
                                this.handle_escape(cx);
                                cx.stop_propagation();
                            }
                        }))
                        .w_full()
                        .h_full()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .bg(p.background)
                        .font_family(ui::FONT_UI)
                        .text_size(ui::TEXT_MD)
                        .text_color(p.foreground)
                        .child(dialog),
                    &self.focus,
                ))
                .into_any_element();
        }
        let pending_switch_banner = self.render_pending_switch(p, cx);

        let selected_bot = self.selected_bot().cloned();
        let right_pane = match self.screen {
            Screen::Import => div().id("bots-import-unreachable"),
            Screen::Detail => {
                if let Some(bot) = selected_bot {
                    let tab_body = match self.detail_tab {
                        DetailTab::Items => self.render_items_tab(&bot, p, window, cx),
                        DetailTab::SoulMemory => self.render_soul_memory_tab(&bot, p, window, cx),
                        DetailTab::Connectors => self.render_connectors_tab(&bot, p, window, cx),
                        DetailTab::ToolsSharing => {
                            self.render_tools_sharing_tab(&bot, p, window, cx)
                        }
                        DetailTab::Settings => self.render_settings_tab(&bot, p, window, cx),
                    };
                    div()
                        .id("bots-detail-pane")
                        .debug_selector(|| "bots-detail-pane".into())
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(self.render_bot_detail_header(&bot, p, cx))
                        .children(pending_switch_banner)
                        .children(
                            self.error
                                .as_deref()
                                .map(|err| self.render_error_with_retry(err, p, cx)),
                        )
                        .children(self.render_notice(p))
                        .child(tab_body)
                } else {
                    div()
                        .id("bots-empty-pane")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_none()
                                .px_5()
                                .py_3()
                                .border_b_1()
                                .border_color(p.border)
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(p.muted_foreground)
                                        .child(text::SUBTITLE.get()),
                                )
                                .child(ui::button_with_tooltip(
                                    Button::new("bots-close")
                                        .small()
                                        .ghost()
                                        .icon(IconName::Close)
                                        .debug_selector(|| "bots-close".into())
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Close))),
                                    "bots-close",
                                    text::CLOSE.get(),
                                )),
                        )
                        .children(
                            self.error
                                .as_deref()
                                .map(|err| self.render_error_with_retry(err, p, cx)),
                        )
                        .map(|d| match self.unsupported.clone() {
                            Some(version) => d.child(self.render_unsupported(&version, p, cx)),
                            // While the first load runs, an empty pane instead of a "no bots" flash.
                            None => {
                                d.when(!self.loading, |d| d.child(Self::render_empty_state(p, cx)))
                            }
                        })
                }
            }
        };

        let layout = if compact {
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(self.render_compact_switcher(p, cx))
                .child(right_pane)
        } else {
            div()
                .size_full()
                .flex()
                .child(self.render_left_rail(rail_width, p, cx))
                .child(right_pane)
        };

        ui::modal_focus_scope(
            div()
                .id("bots-page")
                .debug_selector(|| "bots-page".into())
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape"
                        && !event.keystroke.modifiers.modified()
                        && !this.input_is_composing(window, cx)
                    {
                        this.handle_escape(cx);
                        cx.stop_propagation();
                    }
                }))
                .size_full()
                .bg(p.background)
                .font_family(ui::FONT_UI)
                .text_size(ui::TEXT_MD)
                .text_color(p.foreground)
                .child(layout),
            &self.focus,
        )
        .into_any_element()
    }
}

/// Clears an `InputState` inside `Ok(...)` completion handlers using the cached window handle.
pub(super) fn clear_input_on_window(
    slot: &mut Option<Entity<InputState>>,
    window_handle: Option<AnyWindowHandle>,
    cx: &mut gpui::App,
) {
    if let Some(input) = slot.as_ref() {
        if let Some(handle) = window_handle {
            let input_c = input.clone();
            if handle
                .update(cx, |_, window, cx| {
                    input_c.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                })
                .is_ok()
            {
                return;
            }
        }
        *slot = None;
    }
}

/// Clears a `TextareaState` inside its window when `window_handle` is available; falls back
/// to dropping `slot` when no window handle is present.
pub(super) fn clear_textarea_on_window(
    slot: &mut Option<Entity<gpui_component::input::TextareaState>>,
    window_handle: Option<AnyWindowHandle>,
    cx: &mut gpui::App,
) {
    if let Some(input) = slot.as_ref() {
        if let Some(handle) = window_handle {
            let input_c = input.clone();
            if handle
                .update(cx, |_, window, cx| {
                    input_c.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                })
                .is_ok()
            {
                return;
            }
        }
        *slot = None;
    }
}

/// Returns current Unix timestamp in milliseconds.
pub(super) fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Checks whether an `Option<Entity<InputState>>` is currently composing IME text.
pub(super) fn opt_input_composing(
    input: Option<&Entity<InputState>>,
    window: &mut Window,
    app: &mut gpui::App,
) -> bool {
    input.is_some_and(|i| crate::jump::entity_input_is_composing(i, window, app))
}

/// Checks whether an `Option<Entity<TextareaState>>` is currently composing IME text.
pub(super) fn opt_textarea_composing(
    input: Option<&Entity<gpui_component::input::TextareaState>>,
    window: &mut Window,
    app: &mut gpui::App,
) -> bool {
    input.is_some_and(|i| {
        i.update(app, |state, cx| {
            state.focus_handle(cx).is_focused(window)
                && state.marked_text_range(window, cx).is_some()
        })
    })
}

#[cfg(test)]
mod host_switch_tests {
    use std::sync::Arc;

    use gpui::TestAppContext;
    use krill_proto::bots::{ActsFor, BotConfig, BotId, BotRpcResponse};

    use super::*;

    #[gpui::test]
    fn host_switch_resets_synced_bot_state_and_clears_connector_allowlists(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_component::init);

        let mut host_a_bot =
            BotConfig::new(BotId::new("bot-1").unwrap(), "Host A Bot", "claude", 1_000).unwrap();
        host_a_bot.description = "Host A description".to_owned();
        host_a_bot.workspace = Some("/host-a/work".to_owned());
        host_a_bot.connectors.telegram.allowed_chat_ids = vec![111, 222];
        host_a_bot.connectors.telegram.allowed_user_ids = vec![333];
        host_a_bot.connectors.telegram.acts_for = ActsFor::Member("alice-a".to_owned());
        host_a_bot.connectors.slack.allowed_channel_ids = vec!["C_HOST_A".to_owned()];
        host_a_bot.connectors.discord.allowed_guild_ids = vec!["G_HOST_A".to_owned()];
        host_a_bot.connectors.github.repos = vec!["org-a/repo-a".to_owned()];
        host_a_bot.connectors.linear.team_keys = vec!["TEAMA".to_owned()];

        let mut host_b_bot =
            BotConfig::new(BotId::new("bot-1").unwrap(), "Host B Bot", "codex", 2_000).unwrap();
        host_b_bot.description = "Host B description".to_owned();
        host_b_bot.workspace = Some("/host-b/work".to_owned());
        host_b_bot.connectors.telegram.allowed_chat_ids = vec![999];
        host_b_bot.connectors.slack.allowed_channel_ids = vec!["C_HOST_B".to_owned()];
        host_b_bot.connectors.github.repos = vec!["org-b/repo-b".to_owned()];

        let noop_rpc: BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Bots(Vec::new())));
        let (view, vcx) =
            cx.add_window_view(|_, cx| View::with_rpc_on_host(HostId::Local, noop_rpc, None, cx));
        vcx.run_until_parked();

        // Sync Host A's `bot-1` into settings and connector inputs (including an unsaved dirty edit).
        let host_a_bot_c = host_a_bot.clone();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.window_handle = Some(window.window_handle());
                v.ensure_settings_inputs(&host_a_bot_c, window, cx);
                v.ensure_connector_inputs(&host_a_bot_c, window, cx);
                if let Some(tg_chats) = &v.connectors.tg_chats {
                    assert_eq!(tg_chats.read(cx).value().as_str(), "111, 222");
                    tg_chats.update(cx, |s, cx| {
                        s.set_value("111, 222, 777".to_owned(), window, cx);
                    });
                }
                if let Some(name_in) = &v.settings.name_input {
                    assert_eq!(name_in.read(cx).value().as_str(), "Host A Bot");
                    name_in.update(cx, |s, cx| {
                        s.set_value("Host A Unsaved Edit".to_owned(), window, cx);
                    });
                }
            });
        });

        // Switch to Host B: synced_bot_id, loaded_bot, and non-secret allowlist inputs must clear.
        let remote_b = HostId::Remote("host-b".to_owned());
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.rpc_is_mock = false;
                v.set_host_target(remote_b.clone(), None, Vec::new(), cx);
                assert!(v.settings.synced_bot_id.is_none());
                assert!(v.settings.loaded_bot.is_none());
                assert!(v.settings.needs_sync_from_bot);
                assert!(!v.settings.force_sync);
                assert!(v.connectors.synced_bot_id.is_none());
                assert!(v.connectors.needs_sync_from_bot);
                for slot in [
                    &v.connectors.tg_chats,
                    &v.connectors.tg_users,
                    &v.connectors.tg_member,
                    &v.connectors.slack_channels,
                    &v.connectors.discord_guilds,
                    &v.connectors.github_repos,
                    &v.connectors.linear_teams,
                ] {
                    assert!(
                        slot.as_ref()
                            .is_none_or(|i| i.read(cx).value().as_str().is_empty()),
                        "non-secret connector input must be cleared on host switch"
                    );
                }
            });
        });

        // Now Host B's `bot-1` (same BotId!) loads: Host B's values must populate cleanly
        // without Host A's `bot-1` blocking sync or leaking allowlists.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.ensure_settings_inputs(&host_b_bot, window, cx);
                v.ensure_connector_inputs(&host_b_bot, window, cx);
                assert_eq!(
                    v.settings
                        .name_input
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some("Host B Bot".to_owned())
                );
                assert_eq!(
                    v.settings
                        .workspace_input
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some("/host-b/work".to_owned())
                );
                assert_eq!(
                    v.connectors
                        .tg_chats
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some("999".to_owned())
                );
                assert_eq!(
                    v.connectors
                        .slack_channels
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some("C_HOST_B".to_owned())
                );
                assert_eq!(
                    v.connectors
                        .discord_guilds
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some(String::new())
                );
                assert_eq!(
                    v.connectors
                        .github_repos
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some("org-b/repo-b".to_owned())
                );
                assert_eq!(
                    v.connectors
                        .linear_teams
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some(String::new())
                );
            });
        });
    }

    #[gpui::test]
    fn linked_project_start_bot_chat_uses_none_cwd_and_reset_restarts_home_immediately(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Mutex;

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });

        let bot_id = BotId::new("linked-bot").unwrap();
        let mut linked_bot =
            BotConfig::new(bot_id.clone(), "Linked Bot", "claude", 1_700_000_000_000).unwrap();
        linked_bot.workspace = Some("/projects/linked-repo".to_owned());

        let recorded = Arc::new(Mutex::new(Vec::<BotRpcRequest>::new()));
        let sessions = Arc::new(Mutex::new(Vec::<BotSessionSummary>::new()));
        let next_sid = Arc::new(std::sync::atomic::AtomicU64::new(51));

        let rec_bg = Arc::clone(&recorded);
        let sess_bg = Arc::clone(&sessions);
        let sid_bg = Arc::clone(&next_sid);
        let bot_bg = linked_bot.clone();
        let rpc: BotRpcCall = Arc::new(move |req| {
            rec_bg.lock().unwrap().push(req.clone());
            let inner = match req {
                BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                other => other,
            };
            match inner {
                BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot_bg.clone()])),
                BotRpcRequest::ListBotSessions { .. } => {
                    Ok(BotRpcResponse::BotSessions(sess_bg.lock().unwrap().clone()))
                }
                BotRpcRequest::StartBotSession { bot_id, cwd, .. } => {
                    assert_eq!(
                        *cwd, None,
                        "Home session start must pass cwd: None even when bot.workspace is linked"
                    );
                    let sid = SessionId(sid_bg.fetch_add(1, std::sync::atomic::Ordering::AcqRel));
                    sess_bg.lock().unwrap().push(BotSessionSummary {
                        session_id: sid,
                        bot_id: bot_id.clone(),
                        link_id: None,
                        pid: 7000,
                        live: true,
                        working: false,
                        label: "Linked Bot".to_owned(),
                        created_at_ms: 1_700_000_000_000,
                        kind: krill_proto::bots::BotSessionKind::Home,
                        last_error: None,
                        last_message: None,
                        last_activity_at_ms: 0,
                        engine_mode: krill_proto::bots::BotEngineMode::Pty,
                        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                        active_agent_id: None,
                        staged_agent_id: None,
                    });
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id: bot_id.clone(),
                        session_id: sid,
                        pid: 7000,
                    })
                }
                BotRpcRequest::ResetBotChat { bot_id, session_id } => {
                    sess_bg.lock().unwrap().retain(|s| {
                        s.bot_id != *bot_id
                            || session_id.is_some_and(|target| s.session_id != target)
                    });
                    Ok(BotRpcResponse::Ok)
                }
                _ => Ok(BotRpcResponse::Ok),
            }
        });

        let (view, vcx) =
            cx.add_window_view(|_, cx| View::with_rpc_on_host(HostId::Local, rpc, None, cx));
        vcx.run_until_parked();

        let opened = Arc::new(Mutex::new(Vec::<(BotId, SessionId)>::new()));
        let opened_bg = Arc::clone(&opened);
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &OpenSession, _| {
                opened_bg
                    .lock()
                    .unwrap()
                    .push((ev.bot_id.clone(), ev.session_id));
            })
            .detach();
            view.update(cx, |v, cx| {
                v.bots = vec![linked_bot.clone()];
                v.selected_bot_id = Some(bot_id.clone());
                v.start_bot_chat(bot_id.clone(), cx);
            });
        });
        vcx.run_until_parked();

        assert_eq!(
            *opened.lock().unwrap(),
            vec![(bot_id.clone(), SessionId(51))],
            "start_bot_chat on linked-project bot must launch and emit Home SessionId(51)"
        );

        // Clicking "Apply to Home Chat now (restart)" calls `reset_bot_chat`, which must reset
        // `SessionId(51)`, immediately launch fresh Home `SessionId(52)` with `cwd: None`, and
        // emit `OpenSession` so open panes rebind to `SessionId(52)`.
        recorded.lock().unwrap().clear();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.reset_bot_chat(bot_id.clone(), Some(SessionId(51)), cx);
            });
        });
        vcx.run_until_parked();

        let calls = recorded.lock().unwrap().clone();
        assert!(
            matches!(
                calls.first(),
                Some(BotRpcRequest::ResetBotChat {
                    session_id: Some(SessionId(51)),
                    ..
                })
            ),
            "expected ResetBotChat first, got {calls:?}"
        );
        assert!(
            calls.iter().any(|r| matches!(
                r,
                BotRpcRequest::WithCapabilities {
                    capabilities,
                    request,
                } if capabilities.iter().any(|c| c == krill_proto::bots::BOTS_REUSE_HOME_CAPABILITY)
                    && capabilities.iter().any(|c| c == krill_proto::bots::BOTS_STRUCTURED_CAPABILITY)
                    && matches!(
                        request.as_ref(),
                        BotRpcRequest::StartBotSession {
                            cwd: None,
                            prompt: None,
                            ..
                        }
                    )
            )),
            "expected capability-wrapped StartBotSession(cwd: None) after ResetBotChat: {calls:?}"
        );
        assert_eq!(
            *opened.lock().unwrap(),
            vec![
                (bot_id.clone(), SessionId(51)),
                (bot_id.clone(), SessionId(52)),
            ],
            "reset_bot_chat must emit OpenSession for the newly started Home session"
        );
    }

    #[gpui::test]
    fn restart_bot_session_emits_replaced_session_id_and_preserves_kind(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Mutex;

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_id = BotId::new("bot-restart-ui").unwrap();
        let side_sid = SessionId(77);
        let new_sid = SessionId(78);
        let mut bot = BotConfig::new(bot_id.clone(), "Restart Bot", "claude", 1).unwrap();
        bot.model = Some("opus".to_owned());
        bot.effort = Some("high".to_owned());
        bot.first_run_completed = true;
        let recorded = Arc::new(Mutex::new(Vec::<BotRpcRequest>::new()));
        let rec = Arc::clone(&recorded);
        let bot_resp = bot.clone();
        let rpc: BotRpcCall = Arc::new(move |req| {
            rec.lock().unwrap().push(req.clone());
            match req {
                BotRpcRequest::RestartBotSession { bot_id, .. } => {
                    Ok(BotRpcResponse::SessionStarted {
                        bot_id: bot_id.clone(),
                        session_id: new_sid,
                        pid: 9001,
                    })
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Ok(BotRpcResponse::BotSessions(vec![BotSessionSummary {
                        session_id: new_sid,
                        bot_id: bot_resp.id.clone(),
                        link_id: None,
                        pid: 9001,
                        live: true,
                        working: false,
                        label: "Side topic".to_owned(),
                        created_at_ms: 2,
                        kind: krill_proto::bots::BotSessionKind::Chat,
                        last_error: None,
                        last_message: None,
                        last_activity_at_ms: 0,
                        engine_mode: krill_proto::bots::BotEngineMode::Pty,
                        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                        active_agent_id: None,
                        staged_agent_id: None,
                    }]))
                }
                _ => Ok(BotRpcResponse::Ok),
            }
        });
        let opened = Arc::new(Mutex::new(Vec::new()));
        let opened_sub = Arc::clone(&opened);
        let (view, vcx) =
            cx.add_window_view(|_, cx| View::with_rpc_on_host(HostId::Local, rpc, None, cx));
        vcx.update(|_, cx| {
            view.update(cx, |v, _| {
                v.bots = vec![bot];
                v.selected_bot_id = Some(bot_id.clone());
                v.bot_sessions = vec![BotSessionSummary {
                    session_id: side_sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 9000,
                    live: true,
                    working: false,
                    label: "Side topic".to_owned(),
                    created_at_ms: 2,
                    kind: krill_proto::bots::BotSessionKind::Chat,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: krill_proto::bots::BotEngineMode::Pty,
                    lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                }];
            });
        });
        let _sub = vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &OpenSession, _| {
                opened_sub.lock().unwrap().push((
                    ev.bot_id.clone(),
                    ev.session_id,
                    ev.replaced_session_id,
                ));
            })
        });
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.restart_bot_session(bot_id.clone(), Some(side_sid), cx);
            });
        });
        vcx.run_until_parked();
        assert!(
            recorded
                .lock()
                .unwrap()
                .contains(&BotRpcRequest::RestartBotSession {
                    bot_id: bot_id.clone(),
                    session_id: Some(side_sid),
                }),
            "expected RestartBotSession RPC, got {:?}",
            recorded.lock().unwrap()
        );
        assert_eq!(
            *opened.lock().unwrap(),
            vec![(bot_id, new_sid, Some(side_sid))],
            "restart_bot_session must emit replaced_session_id for in-place rebind"
        );
        vcx.update(|_, cx| {
            let v = view.read(cx);
            assert_eq!(
                v.settings.runtime_change_notice.as_ref().map(|(_, k)| *k),
                Some(settings::RuntimeChangeNotice::SessionRestarted)
            );
        });
    }
}
